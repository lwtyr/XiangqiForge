//! Synchronous GUI facade for an engine owned by a dedicated background thread.
//!
//! Session IDs identify connections and must not be reused by the caller. Search
//! acknowledgements contain the manager's actual generation, never a prediction.
//! The UI must still check its ticket/revision and `handle.latest_generation()`:
//! an event already drained by the UI cannot be retracted after a later command.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant as StdInstant};

use tokio::sync::{mpsc, Notify};
use tokio::time::{sleep_until, Instant};
use xiangqi_engine::{
    EngineConfig, EngineError, EngineEvent, EngineHandle, EngineManager, EngineOptionKind,
    EngineOptionMeta, EngineSession, EngineState, ManagerSettings, SearchInfo, SearchRequest,
};

pub use xiangqi_engine::WakeCallback;

const CLOSE_LIMIT: Duration = Duration::from_secs(10);
const LOG_CAPACITY: usize = 256;
const INFO_CAPACITY: usize = 32;
const LOG_BYTES: usize = 4 * 1024;
const PV_MOVES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchTicket {
    pub session: u64,
    pub revision: u64,
    pub request: u64,
}

#[derive(Debug)]
pub enum BridgeCommand {
    Connect {
        session: u64,
        config: EngineConfig,
    },
    NewGame {
        session: u64,
    },
    /// Applies the desired MultiPV count before starting this request. The
    /// manager's acknowledged generation includes any required option barrier.
    Search {
        ticket: SearchTicket,
        request: SearchRequest,
        multipv: u32,
    },
    Stop {
        session: u64,
    },
    Disconnect {
        session: u64,
    },
    Shutdown,
}

pub enum BridgeEvent {
    Connected {
        session: u64,
        handle: EngineHandle,
        process_id: u32,
    },
    Engine {
        session: u64,
        event: EngineEvent,
    },
    SearchAccepted {
        ticket: SearchTicket,
        generation: u64,
    },
    CommandFailed {
        session: u64,
        ticket: Option<SearchTicket>,
        error: String,
    },
    Disconnected {
        session: u64,
        error: Option<String>,
    },
    /// Reliable worker completion. Engine failures already reported through
    /// Engine/Disconnected do not become cleanup errors merely because the UI
    /// requested shutdown in response to them.
    ShutdownComplete {
        error: Option<String>,
    },
}

// EngineHandle deliberately has no Debug implementation in xiangqi-engine.
impl fmt::Debug for BridgeEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connected {
                session,
                process_id,
                ..
            } => f
                .debug_struct("Connected")
                .field("session", session)
                .field("process_id", process_id)
                .finish_non_exhaustive(),
            Self::Engine { session, event } => f
                .debug_struct("Engine")
                .field("session", session)
                .field("event", event)
                .finish(),
            Self::SearchAccepted { ticket, generation } => f
                .debug_struct("SearchAccepted")
                .field("ticket", ticket)
                .field("generation", generation)
                .finish(),
            Self::CommandFailed {
                session,
                ticket,
                error,
            } => f
                .debug_struct("CommandFailed")
                .field("session", session)
                .field("ticket", ticket)
                .field("error", error)
                .finish(),
            Self::Disconnected { session, error } => f
                .debug_struct("Disconnected")
                .field("session", session)
                .field("error", error)
                .finish(),
            Self::ShutdownComplete { error } => f
                .debug_struct("ShutdownComplete")
                .field("error", error)
                .finish(),
        }
    }
}

/// Owns no runtime or join handle on the UI thread. Sending and draining never
/// wait for engine I/O. A full command queue returns an error; Shutdown bypasses
/// that queue and is idempotent. A successful send only acknowledges enqueueing.
pub struct EngineBridge {
    commands: mpsc::Sender<BridgeCommand>,
    events: Arc<EventQueue>,
    closing: Arc<Closing>,
    latest_search: Arc<Mutex<Option<SearchTicket>>>,
}

impl EngineBridge {
    pub fn spawn(wake: WakeCallback) -> Result<Self, String> {
        Self::spawn_with_settings(wake, ManagerSettings::default())
    }

    /// Uses the manager's existing timeout/capacity settings, including in tests.
    /// Runtime initialization failures are reported through ShutdownComplete;
    /// thread creation failures are returned directly.
    pub fn spawn_with_settings(
        wake: WakeCallback,
        settings: ManagerSettings,
    ) -> Result<Self, String> {
        if settings.command_capacity == 0 {
            return Err("engine command capacity must be positive".into());
        }
        let (commands, receiver) = mpsc::channel(settings.command_capacity);
        let events = Arc::new(EventQueue::new(wake));
        let closing = Arc::new(Closing::default());
        let latest_search = Arc::new(Mutex::new(None));
        let intent = latest_search.clone();
        let output = events.clone();
        let shutdown = closing.clone();
        std::thread::Builder::new()
            .name("xiangqi-engine-bridge".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        shutdown.request();
                        output.push(BridgeEvent::ShutdownComplete {
                            error: Some(format!("cannot initialize engine runtime: {error}")),
                        });
                        return;
                    }
                };
                let worker = Worker {
                    commands: receiver,
                    output: output.clone(),
                    closing: shutdown.clone(),
                    latest_search: intent,
                    settings,
                    connection: None,
                    shutdown_error: None,
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.block_on(worker.run());
                }));
                if result.is_err() {
                    shutdown.request();
                    output.push(BridgeEvent::ShutdownComplete {
                        error: Some(
                            "engine bridge worker panicked; process cleanup is not confirmed"
                                .into(),
                        ),
                    });
                }
                // Runtime destruction and any abort/kill_on_drop fallback stay
                // on this thread, including when the UI has already gone away.
            })
            .map_err(|error| format!("cannot start engine bridge thread: {error}"))?;
        Ok(Self {
            commands,
            events,
            closing,
            latest_search,
        })
    }

    pub fn send(&self, command: BridgeCommand) -> Result<(), String> {
        if matches!(command, BridgeCommand::Shutdown) {
            self.closing.request();
            return Ok(());
        }
        if self.closing.deadline().is_some() {
            return Err("engine bridge is shutting down".into());
        }
        let ticket = match &command {
            BridgeCommand::Search { ticket, .. } => Some(*ticket),
            _ => None,
        };
        // Publish intent only after enqueueing succeeds. Holding this short
        // mutex across try_send prevents the worker from observing a search
        // before its intent is recorded; no engine I/O runs under the lock.
        let mut latest = ticket.map(|_| lock(&self.latest_search));
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    "engine bridge command queue is full".to_owned()
                }
                mpsc::error::TrySendError::Closed(_) => "engine bridge is closed".to_owned(),
            })?;
        if let (Some(ticket), Some(latest)) = (ticket, latest.as_mut()) {
            **latest = Some(ticket);
        }
        Ok(())
    }

    pub fn drain_events(&self) -> Vec<BridgeEvent> {
        let pending = {
            let mut events = lock(&self.events.pending);
            std::mem::take(&mut *events)
        };
        pending.into_iter().collect()
    }
}

impl Drop for EngineBridge {
    fn drop(&mut self) {
        let _ = self.send(BridgeCommand::Shutdown);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct Closing {
    deadline: Mutex<Option<StdInstant>>,
    notify: Notify,
}

impl Closing {
    fn request(&self) {
        lock(&self.deadline).get_or_insert_with(|| StdInstant::now() + CLOSE_LIMIT);
        self.notify.notify_one();
    }

    fn deadline(&self) -> Option<Instant> {
        (*lock(&self.deadline)).map(Instant::from_std)
    }

    async fn requested(&self) {
        loop {
            let notified = self.notify.notified();
            if self.deadline().is_some() {
                return;
            }
            notified.await;
        }
    }
}

/// Telemetry is bounded independently of reliable events. Lifecycle, failures,
/// acknowledgements and current best moves are never evicted for log pressure.
/// Thus memory for *reliable* events still depends on the number of UI commands
/// submitted without draining; the caller must drain them regularly.
struct EventQueue {
    pending: Mutex<VecDeque<BridgeEvent>>,
    wake: WakeCallback,
}

impl EventQueue {
    fn new(wake: WakeCallback) -> Self {
        Self {
            pending: Mutex::new(VecDeque::new()),
            wake,
        }
    }

    fn push(&self, mut event: BridgeEvent) {
        if let BridgeEvent::Engine { event, .. } = &mut event {
            bound_telemetry(event);
            if matches!(event, EngineEvent::SearchInfo { info, .. } if info_is_empty(info)) {
                return;
            }
        }
        {
            let mut pending = lock(&self.pending);
            match &mut event {
                BridgeEvent::Engine {
                    event: EngineEvent::RawLog { .. },
                    ..
                } => {
                    evict_oldest_at_capacity(&mut pending, LOG_CAPACITY, is_log);
                }
                BridgeEvent::Engine {
                    session,
                    event: EngineEvent::SearchInfo { generation, info },
                } => {
                    if let Some(index) = pending.iter().position(|old| {
                        matches!(old, BridgeEvent::Engine {
                            session: old_session,
                            event: EngineEvent::SearchInfo { generation: old_generation, info: old_info },
                        } if old_session == session && old_generation == generation && old_info.multipv == info.multipv)
                    }) {
                        if let Some(BridgeEvent::Engine {
                            event: EngineEvent::SearchInfo { info: mut previous, .. },
                            ..
                        }) = pending.remove(index)
                        {
                            merge_info(&mut previous, info);
                            *info = previous;
                        }
                    }
                    evict_oldest_at_capacity(&mut pending, INFO_CAPACITY, is_info);
                }
                _ => {}
            }
            pending.push_back(event);
        }
        // Never call application code while holding the queue mutex.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.wake)()));
    }

    fn invalidate_results(&self, session: u64) {
        lock(&self.pending).retain(|event| {
            !matches!(event, BridgeEvent::Engine {
                session: old_session,
                event: EngineEvent::SearchInfo { .. } | EngineEvent::BestMove { .. },
            } if *old_session == session)
        });
    }
}

fn is_log(event: &BridgeEvent) -> bool {
    matches!(
        event,
        BridgeEvent::Engine {
            event: EngineEvent::RawLog { .. },
            ..
        }
    )
}

fn is_info(event: &BridgeEvent) -> bool {
    matches!(
        event,
        BridgeEvent::Engine {
            event: EngineEvent::SearchInfo { .. },
            ..
        }
    )
}

fn evict_oldest_at_capacity<T>(
    queue: &mut VecDeque<T>,
    capacity: usize,
    matches: impl Fn(&T) -> bool,
) {
    if queue.iter().filter(|event| matches(event)).count() >= capacity {
        if let Some(index) = queue.iter().position(matches) {
            queue.remove(index);
        }
    }
}

fn info_is_empty(info: &SearchInfo) -> bool {
    info.depth.is_none()
        && info.seldepth.is_none()
        && info.score.is_none()
        && info.nodes.is_none()
        && info.nps.is_none()
        && info.time_ms.is_none()
        && info.hashfull.is_none()
        && info.pv.is_empty()
}

/// Merges partial telemetry for one PV. Callers must match session, generation
/// and PV identity first. Missing fields and an empty PV do not erase payloads.
/// SearchInfo has only one depth: clear it when retained payloads have differing
/// or unknown provenance, rather than crediting an old score/PV with new depth.
pub(crate) fn merge_info(current: &mut SearchInfo, update: &SearchInfo) {
    if current.multipv != update.multipv || info_is_empty(update) {
        return;
    }
    let retains_payload = (current.score.is_some() && update.score.is_none())
        || (!current.pv.is_empty() && update.pv.is_empty());
    let incoming_payload = update.score.is_some() || !update.pv.is_empty();
    let uncertain_depth = (retains_payload
        && (current.depth.is_none() || update.depth.is_none() || current.depth != update.depth))
        || (incoming_payload && update.depth.is_none());
    current.depth = update.depth.or(current.depth);
    current.seldepth = update.seldepth.or(current.seldepth);
    current.nodes = update.nodes.or(current.nodes);
    current.nps = update.nps.or(current.nps);
    current.time_ms = update.time_ms.or(current.time_ms);
    current.hashfull = update.hashfull.or(current.hashfull);
    if let Some(score) = update.score {
        current.score = Some(score);
        current.bound = update.bound;
    }
    if !update.pv.is_empty() {
        current.pv.clone_from(&update.pv);
    }
    if uncertain_depth {
        current.depth = None;
        current.seldepth = None;
    }
}

// This queue belongs to one connection, so session identity is implicit.
fn hold_result(held: &mut VecDeque<EngineEvent>, mut event: EngineEvent) {
    bound_telemetry(&mut event);
    match &mut event {
        EngineEvent::SearchInfo { generation, info } => {
            if info_is_empty(info) {
                return;
            }
            if let Some(index) = held.iter().position(|old| {
                matches!(old, EngineEvent::SearchInfo { generation: old_generation, info: old_info }
                    if old_generation == generation && old_info.multipv == info.multipv)
            }) {
                if let Some(EngineEvent::SearchInfo {
                    info: mut previous, ..
                }) = held.remove(index)
                {
                    merge_info(&mut previous, info);
                    *info = previous;
                }
            }
            evict_oldest_at_capacity(held, INFO_CAPACITY, |event| {
                matches!(event, EngineEvent::SearchInfo { .. })
            });
        }
        EngineEvent::BestMove { .. } => {
            held.retain(|old| !matches!(old, EngineEvent::BestMove { .. }));
        }
        _ => unreachable!("only search results are held before acknowledgement"),
    }
    held.push_back(event);
}

fn bound_telemetry(event: &mut EngineEvent) {
    match event {
        EngineEvent::RawLog { line, .. } if line.len() > LOG_BYTES => {
            let mut end = LOG_BYTES - '…'.len_utf8();
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
            line.push('…');
            // Truncation alone would retain the engine's original allocation.
            line.shrink_to_fit();
        }
        EngineEvent::SearchInfo { info, .. } if info.pv.len() > PV_MOVES => {
            info.pv.truncate(PV_MOVES);
            info.pv.shrink_to_fit();
        }
        _ => {}
    }
}

enum WaitError {
    Closing,
    Engine(String),
}

impl WaitError {
    fn message(self) -> String {
        match self {
            Self::Closing => "engine bridge is shutting down".into(),
            Self::Engine(error) => error,
        }
    }
}

fn multipv_metadata(option: &EngineOptionMeta) -> Result<(i64, i64, i64), String> {
    match option.kind {
        EngineOptionKind::Spin { default, min, max }
            if min > 0 && max >= min && (min..=max).contains(&default) =>
        {
            Ok((default, min, max))
        }
        _ => Err(
            "MultiPV must advertise a Spin option with a positive range and valid default".into(),
        ),
    }
}

fn validate_multipv(option: &EngineOptionMeta, value: u32) -> Result<(), String> {
    let (_, min, max) = multipv_metadata(option)?;
    if !(min..=max).contains(&i64::from(value)) {
        return Err(format!(
            "MultiPV {value} is outside the advertised range {min}..={max}"
        ));
    }
    Ok(())
}

fn configured_multipv(option: &EngineOptionMeta, value: &str) -> Result<u32, String> {
    let count = value
        .trim()
        .parse::<u32>()
        .map_err(|_| "explicit MultiPV must be a positive integer".to_owned())?;
    validate_multipv(option, count)?;
    Ok(count)
}

struct Connection {
    session: u64,
    engine: Option<EngineSession>,
    handle: EngineHandle,
    events: mpsc::UnboundedReceiver<EngineEvent>,
    events_open: bool,
    ready: bool,
    terminated: bool,
    last_error: Option<String>,
    generation: Option<u64>,
    awaiting_search: bool,
    held_results: VecDeque<EngineEvent>,
    multipv_option: Option<EngineOptionMeta>,
    applied_multipv: Option<u32>,
}

impl Connection {
    fn new(session: u64, mut engine: EngineSession) -> Self {
        let (_, placeholder) = mpsc::unbounded_channel();
        let events = std::mem::replace(&mut engine.events, placeholder);
        Self {
            session,
            handle: engine.handle.clone(),
            engine: Some(engine),
            events,
            events_open: true,
            ready: false,
            terminated: false,
            last_error: None,
            generation: None,
            awaiting_search: false,
            held_results: VecDeque::new(),
            multipv_option: None,
            applied_multipv: None,
        }
    }

    fn receive(&mut self, event: Option<EngineEvent>, output: &EventQueue) {
        let Some(event) = event else {
            self.events_open = false;
            self.terminated = true;
            return;
        };
        match &event {
            // initialize() alone publishes Ready, after startup configuration.
            EngineEvent::Ready { .. } => return,
            EngineEvent::StateChanged(EngineState::Ready) if !self.ready => return,
            EngineEvent::SearchInfo { generation, .. }
            | EngineEvent::BestMove { generation, .. } => {
                if !self.ready || *generation != self.handle.latest_generation() {
                    return;
                }
                if self.awaiting_search {
                    hold_result(&mut self.held_results, event);
                    return;
                }
                if self.generation != Some(*generation) {
                    return;
                }
            }
            EngineEvent::Error(error) => self.last_error = Some(error.clone()),
            EngineEvent::Terminated(_) => self.terminated = true,
            _ => {}
        }
        output.push(BridgeEvent::Engine {
            session: self.session,
            event,
        });
    }

    /// Pumps the public unbounded engine stream during every manager operation.
    /// Shutdown wins over a ready response or a continuously ready event stream.
    async fn wait<T>(
        &mut self,
        operation: impl Future<Output = Result<T, EngineError>>,
        output: &EventQueue,
        closing: &Closing,
    ) -> Result<T, WaitError> {
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                _ = closing.requested() => return Err(WaitError::Closing),
                result = &mut operation => return result.map_err(|error| WaitError::Engine(error.to_string())),
                event = self.events.recv(), if self.events_open => self.receive(event, output),
            }
        }
    }

    async fn initialize(
        &mut self,
        output: &EventQueue,
        closing: &Closing,
        mut configured: Vec<(String, String)>,
    ) -> Result<(), WaitError> {
        let ready = loop {
            tokio::select! {
                biased;
                _ = closing.requested() => return Err(WaitError::Closing),
                event = self.events.recv() => {
                    if let Some(event @ EngineEvent::Ready { .. }) = event {
                        break event;
                    }
                    self.receive(event, output);
                    if self.terminated {
                        return Err(WaitError::Engine(self.last_error.clone().unwrap_or_else(|| {
                            "engine terminated before initial readiness".into()
                        })));
                    }
                }
            }
        };
        if let EngineEvent::Ready { options, .. } = &ready {
            self.multipv_option = options
                .iter()
                .find(|option| option.name.trim().eq_ignore_ascii_case("MultiPV"))
                .cloned();
            // A fresh engine begins at its advertised default; successful
            // explicit startup writes below replace this actual applied value.
            self.applied_multipv = self
                .multipv_option
                .as_ref()
                .and_then(|option| multipv_metadata(option).ok())
                .and_then(|(default, _, _)| u32::try_from(default).ok());
            for (name, value) in &configured {
                let option = options
                    .iter()
                    .find(|option| option.name.trim().eq_ignore_ascii_case(name.trim()))
                    .ok_or_else(|| {
                        WaitError::Engine(format!(
                            "explicit {name} requires an engine advertising that option"
                        ))
                    })?;
                if name.trim().eq_ignore_ascii_case("MultiPV") {
                    configured_multipv(option, value).map_err(WaitError::Engine)?;
                }
            }
            for (name, value) in [("Threads", "1"), ("Hash", "32")] {
                if configured
                    .iter()
                    .any(|(key, _)| key.trim().eq_ignore_ascii_case(name))
                {
                    continue;
                }
                if let Some(option) = options
                    .iter()
                    .find(|option| option.name.trim().eq_ignore_ascii_case(name))
                {
                    configured.push((option.name.clone(), value.into()));
                }
            }
            for (name, value) in configured {
                let handle = self.handle.clone();
                self.wait(handle.set_option(&name, &value), output, closing)
                    .await?;
                if name.trim().eq_ignore_ascii_case("MultiPV") {
                    self.applied_multipv = value.trim().parse().ok();
                }
            }
        }
        if closing.deadline().is_some() {
            return Err(WaitError::Closing);
        }
        self.ready = true;
        output.push(BridgeEvent::Engine {
            session: self.session,
            event: EngineEvent::StateChanged(EngineState::Ready),
        });
        output.push(BridgeEvent::Engine {
            session: self.session,
            event: ready,
        });
        Ok(())
    }

    fn multipv_change(&self, count: u32) -> Result<Option<String>, String> {
        if count == 0 {
            return Err("MultiPV must be positive".into());
        }
        let Some(option) = &self.multipv_option else {
            return if count == 1 {
                Ok(None)
            } else {
                Err(format!(
                    "MultiPV {count} requires an engine advertising MultiPV"
                ))
            };
        };
        validate_multipv(option, count)?;
        Ok((self.applied_multipv != Some(count)).then(|| option.name.clone()))
    }

    fn invalidate(&mut self, output: &EventQueue) {
        self.generation = None;
        self.awaiting_search = false;
        self.held_results.clear();
        output.invalidate_results(self.session);
    }

    fn finish_search(
        &mut self,
        ticket: SearchTicket,
        result: Result<u64, WaitError>,
        output: &EventQueue,
    ) {
        self.awaiting_search = false;
        match result {
            Ok(generation) => {
                output.invalidate_results(self.session);
                self.generation = Some(generation);
                output.push(BridgeEvent::SearchAccepted { ticket, generation });
            }
            Err(WaitError::Closing) => {
                self.invalidate(output);
                failed(
                    output,
                    self.session,
                    Some(ticket),
                    WaitError::Closing.message(),
                );
            }
            Err(error) => failed(output, self.session, Some(ticket), error.message()),
        }
        // Invalid requests leave the manager's previous generation intact. Its
        // held output is released too, but only if it is still current.
        while let Some(event) = self.held_results.pop_front() {
            self.receive(Some(event), output);
        }
    }

    async fn close(
        mut self,
        output: &EventQueue,
        closing: &Closing,
    ) -> (CloseOutcome, Option<String>) {
        self.invalidate(output);
        self.ready = false;
        let mut deadline = Instant::now() + CLOSE_LIMIT;
        let mut noticed_shutdown = false;
        let mut result = None;
        let mut timed_out = false;
        let engine = self.engine.take().expect("connection owns its session");
        // The receiver was detached at construction, so consuming the session
        // here cannot stop draining the final stdout/stderr/terminal events.
        let mut shutdown = Box::pin(engine.shutdown());
        while result.is_none() || self.events_open {
            if let Some(requested_deadline) = closing.deadline() {
                deadline = deadline.min(requested_deadline);
                noticed_shutdown = true;
            }
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    timed_out = true;
                    break;
                }
                _ = closing.requested(), if !noticed_shutdown => {},
                outcome = &mut shutdown, if result.is_none() => result = Some(outcome),
                event = self.events.recv(), if self.events_open => self.receive(event, output),
            }
        }
        // Canceling this future drops EngineSession and aborts its worker. Give
        // that cancellation a turn before the runtime itself is destroyed.
        drop(shutdown);
        if timed_out {
            tokio::task::yield_now().await;
            return (
                CloseOutcome::Unconfirmed("engine shutdown/event drain exceeded the 10-second bridge deadline; process cleanup is not confirmed; session Drop fallback requested".into()),
                self.last_error,
            );
        }
        completed_close(
            result.expect("completed shutdown owns its result"),
            self.last_error,
        )
    }
}

// Completed means the shutdown future and event drain finished. Its optional
// error is an actual or conservatively classified shutdown failure; ordinary
// engine failures are returned separately as Disconnected diagnostics.
#[derive(Debug, PartialEq, Eq)]
enum CloseOutcome {
    Completed(Option<String>),
    Unconfirmed(String),
}

fn completed_close(
    result: Result<(), EngineError>,
    diagnostic: Option<String>,
) -> (CloseOutcome, Option<String>) {
    match result {
        Ok(()) => (CloseOutcome::Completed(None), diagnostic),
        // EngineSession::shutdown returns the worker's result, not just the
        // cleanup result. Manager cleanup errors and task JoinErrors are Io;
        // manager gives cleanup errors precedence over run failures. Keep ALL
        // Io errors conservatively, since the API cannot distinguish a runtime
        // pipe failure from failure to kill/wait or join the process worker.
        Err(error @ EngineError::Io(_)) => {
            (CloseOutcome::Completed(Some(error.to_string())), diagnostic)
        }
        Err(
            error @ (EngineError::Configuration(_)
            | EngineError::Spawn(_)
            | EngineError::Protocol(_)
            | EngineError::InvalidRequest(_)
            | EngineError::Timeout(_)
            | EngineError::Exited(_)
            | EngineError::OutputLimit
            | EngineError::Closed),
        ) => (CloseOutcome::Completed(None), Some(error.to_string())),
    }
}

fn failed(output: &EventQueue, session: u64, ticket: Option<SearchTicket>, error: String) {
    output.push(BridgeEvent::CommandFailed {
        session,
        ticket,
        error,
    });
}

fn command_identity(command: &BridgeCommand) -> Option<(u64, Option<SearchTicket>)> {
    match command {
        BridgeCommand::Connect { session, .. }
        | BridgeCommand::NewGame { session }
        | BridgeCommand::Stop { session }
        | BridgeCommand::Disconnect { session } => Some((*session, None)),
        BridgeCommand::Search { ticket, .. } => Some((ticket.session, Some(*ticket))),
        BridgeCommand::Shutdown => None,
    }
}

struct Worker {
    commands: mpsc::Receiver<BridgeCommand>,
    output: Arc<EventQueue>,
    closing: Arc<Closing>,
    latest_search: Arc<Mutex<Option<SearchTicket>>>,
    settings: ManagerSettings,
    connection: Option<Connection>,
    shutdown_error: Option<String>,
}

impl Worker {
    async fn disconnect(&mut self, reason: Option<String>) {
        if let Some(connection) = self.connection.take() {
            let session = connection.session;
            let (outcome, diagnostic) = connection.close(&self.output, &self.closing).await;
            self.record_disconnected(session, outcome, diagnostic.or(reason));
        }
    }

    fn record_disconnected(&mut self, session: u64, outcome: CloseOutcome, reason: Option<String>) {
        let (cleanup_error, unconfirmed) = match outcome {
            CloseOutcome::Completed(error) => (error, false),
            CloseOutcome::Unconfirmed(error) => (Some(error), true),
        };
        // Persist actual cleanup failures even if they preceded Shutdown. A
        // later successful session cannot erase them; an unconfirmed deadline
        // takes precedence over a completed-but-failed shutdown.
        if (unconfirmed || self.shutdown_error.is_none()) && cleanup_error.is_some() {
            self.shutdown_error = cleanup_error.clone();
        }
        // Keep crash/handshake/search diagnostics visible, without changing the
        // final cleanup result if Shutdown raced with an already reaped error.
        let error = cleanup_error.or(reason);
        self.output
            .push(BridgeEvent::Disconnected { session, error });
    }

    async fn execute(&mut self, command: BridgeCommand) {
        if self.closing.deadline().is_some() {
            if let Some((session, ticket)) = command_identity(&command) {
                failed(&self.output, session, ticket, WaitError::Closing.message());
            }
            return;
        }
        if let BridgeCommand::Connect {
            session,
            mut config,
        } = command
        {
            self.disconnect(None).await;
            if self.closing.deadline().is_some() {
                failed(&self.output, session, None, WaitError::Closing.message());
                return;
            }
            // Validate before deferring options, preserving the manager's
            // rejection of malformed configuration before process creation.
            if let Err(error) = config.validate() {
                let error = error.to_string();
                failed(&self.output, session, None, error.clone());
                self.output.push(BridgeEvent::Disconnected {
                    session,
                    error: Some(error),
                });
                return;
            }
            // Defer Threads/Hash/MultiPV until advertised metadata is available.
            // Keep explicit names and values; safe defaults only fill missing keys.
            // Other configuration options retain the manager's startup semantics.
            let mut startup_options = Vec::new();
            config.options.retain(|name, value| {
                if name.trim().eq_ignore_ascii_case("Threads")
                    || name.trim().eq_ignore_ascii_case("Hash")
                    || name.trim().eq_ignore_ascii_case("MultiPV")
                {
                    startup_options.push((name.clone(), value.clone()));
                    false
                } else {
                    true
                }
            });
            match EngineManager::launch(config, self.settings.clone(), None).await {
                Ok(engine) => {
                    self.output.push(BridgeEvent::Connected {
                        session,
                        handle: engine.handle.clone(),
                        process_id: engine.process_id,
                    });
                    self.connection = Some(Connection::new(session, engine));
                    let result = self
                        .connection
                        .as_mut()
                        .expect("just connected")
                        .initialize(&self.output, &self.closing, startup_options)
                        .await;
                    if let Err(error) = result {
                        let interrupted = matches!(error, WaitError::Closing);
                        let error = error.message();
                        failed(&self.output, session, None, error.clone());
                        if !interrupted {
                            self.disconnect(Some(error)).await;
                        }
                    }
                }
                Err(error) => {
                    let error = error.to_string();
                    failed(&self.output, session, None, error.clone());
                    self.output.push(BridgeEvent::Disconnected {
                        session,
                        error: Some(error),
                    });
                }
            }
            return;
        }
        if matches!(command, BridgeCommand::Shutdown) {
            self.closing.request();
            return;
        }
        let (session, ticket) = command_identity(&command).expect("session command");
        let Some(connection) = self
            .connection
            .as_mut()
            .filter(|connection| connection.session == session)
        else {
            failed(
                &self.output,
                session,
                ticket,
                "command does not target the active engine session".into(),
            );
            return;
        };
        let handle = connection.handle.clone();
        match command {
            BridgeCommand::Search {
                ticket,
                request,
                multipv,
            } => {
                if *lock(&self.latest_search) != Some(ticket) {
                    failed(
                        &self.output,
                        session,
                        Some(ticket),
                        "search request superseded by a newer accepted search".into(),
                    );
                    return;
                }
                let option = match connection.multipv_change(multipv) {
                    Ok(option) => option,
                    Err(error) => {
                        failed(&self.output, session, Some(ticket), error);
                        return;
                    }
                };
                if let Some(name) = option {
                    // Option commands can stop an active search and increment
                    // the manager's generation. Never publish its old results
                    // while waiting for this option/readiness barrier.
                    connection.invalidate(&self.output);
                    let value = multipv.to_string();
                    if let Err(error) = connection
                        .wait(
                            handle.set_option(&name, &value),
                            &self.output,
                            &self.closing,
                        )
                        .await
                    {
                        failed(&self.output, session, Some(ticket), error.message());
                        return;
                    }
                    connection.applied_multipv = Some(multipv);
                }
                // The option may have waited for stop/ready while newer GUI
                // intent arrived. Complete that reliable control operation,
                // but do not start an obsolete search after its barrier.
                if *lock(&self.latest_search) != Some(ticket) {
                    failed(
                        &self.output,
                        session,
                        Some(ticket),
                        "search request superseded by a newer accepted search".into(),
                    );
                    return;
                }
                connection.awaiting_search = true;
                let result = connection
                    .wait(handle.start_search(request), &self.output, &self.closing)
                    .await;
                connection.finish_search(ticket, result, &self.output);
            }
            BridgeCommand::NewGame { .. } | BridgeCommand::Stop { .. } => {
                connection.invalidate(&self.output);
                let result = if matches!(command, BridgeCommand::NewGame { .. }) {
                    connection
                        .wait(handle.new_game(), &self.output, &self.closing)
                        .await
                } else {
                    connection
                        .wait(handle.stop(), &self.output, &self.closing)
                        .await
                };
                if let Err(error) = result {
                    failed(&self.output, session, None, error.message());
                }
            }
            BridgeCommand::Disconnect { .. } => self.disconnect(None).await,
            BridgeCommand::Connect { .. } | BridgeCommand::Shutdown => unreachable!(),
        }
    }

    async fn run(mut self) {
        loop {
            if self.closing.deadline().is_some() {
                break;
            }
            if self
                .connection
                .as_ref()
                .is_some_and(|connection| connection.terminated)
            {
                self.disconnect(None).await;
                continue;
            }
            // Fair selection avoids starving the public engine stream with a
            // stream of commands, or starving controls with a log flood. The
            // explicit check above prevents shutdown starvation in either case.
            tokio::select! {
                _ = self.closing.requested() => break,
                command = self.commands.recv() => match command {
                    Some(command) => self.execute(command).await,
                    None => {
                        self.closing.request();
                        break;
                    }
                },
                event = async {
                    match &mut self.connection {
                        Some(connection) => connection.events.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let Some(connection) = &mut self.connection {
                        connection.receive(event, &self.output);
                    }
                }
            }
        }
        // No queued operation starts after shutdown. Rejections are bounded by
        // command_capacity, and Shutdown itself never needs a free queue slot.
        self.commands.close();
        while let Ok(command) = self.commands.try_recv() {
            if let Some((session, ticket)) = command_identity(&command) {
                failed(&self.output, session, ticket, WaitError::Closing.message());
            }
        }
        self.disconnect(None).await;
        self.output.push(BridgeEvent::ShutdownComplete {
            error: self.shutdown_error,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiangqi_engine::{LogDir, SearchInfo};

    #[test]
    fn telemetry_is_bounded_without_evicting_reliable_events() {
        let output = EventQueue::new(Arc::new(|| {}));
        output.push(BridgeEvent::Engine {
            session: 7,
            event: EngineEvent::Error("preserved".into()),
        });
        output.push(BridgeEvent::Engine {
            session: 7,
            event: EngineEvent::BestMove {
                generation: 3,
                best: Some("h2e2".into()),
                ponder: None,
            },
        });
        for index in 0..1024 {
            output.push(BridgeEvent::Engine {
                session: 7,
                event: EngineEvent::RawLog {
                    direction: LogDir::Received,
                    line: format!("{index}:{}", "象".repeat(3000)),
                },
            });
            output.push(BridgeEvent::Engine {
                session: 7,
                event: EngineEvent::SearchInfo {
                    generation: 3,
                    info: SearchInfo {
                        multipv: index % 64 + 1,
                        pv: vec!["h2e2".into(); 256],
                        ..SearchInfo::default()
                    },
                },
            });
        }
        let queue = lock(&output.pending);
        assert_eq!(
            queue.iter().filter(|event| is_log(event)).count(),
            LOG_CAPACITY
        );
        assert_eq!(
            queue.iter().filter(|event| is_info(event)).count(),
            INFO_CAPACITY
        );
        assert_eq!(queue.len(), LOG_CAPACITY + INFO_CAPACITY + 2);
        for event in queue.iter() {
            match event {
                BridgeEvent::Engine {
                    event: EngineEvent::RawLog { line, .. },
                    ..
                } => {
                    assert!(line.len() <= LOG_BYTES);
                    assert!(line.capacity() <= LOG_BYTES);
                    assert!(line.ends_with('…'));
                }
                BridgeEvent::Engine {
                    event: EngineEvent::SearchInfo { info, .. },
                    ..
                } => assert_eq!(info.pv.len(), PV_MOVES),
                _ => {}
            }
        }
    }

    fn worker_without_connection() -> Worker {
        let (_, commands) = mpsc::channel(1);
        Worker {
            commands,
            output: Arc::new(EventQueue::new(Arc::new(|| {}))),
            closing: Arc::new(Closing::default()),
            latest_search: Arc::new(Mutex::new(None)),
            settings: ManagerSettings::default(),
            connection: None,
            shutdown_error: None,
        }
    }

    #[test]
    fn completed_close_separates_run_diagnostics_and_keeps_ambiguous_io_errors() {
        for error in [
            EngineError::Configuration("invalid startup option".into()),
            EngineError::Spawn("cannot start process".into()),
            EngineError::Protocol("malformed handshake".into()),
            EngineError::InvalidRequest("invalid search".into()),
            EngineError::Timeout("handshake"),
            EngineError::Timeout("search"),
            EngineError::Exited(None),
            EngineError::Exited(Some(7)),
            EngineError::OutputLimit,
            EngineError::Closed,
        ] {
            let diagnostic = error.to_string();
            assert_eq!(
                completed_close(Err(error), Some("earlier engine diagnostic".into())),
                (CloseOutcome::Completed(None), Some(diagnostic)),
            );
        }
        assert_eq!(
            completed_close(Ok(()), Some("already reported engine failure".into())),
            (
                CloseOutcome::Completed(None),
                Some("already reported engine failure".into())
            ),
        );
        assert_eq!(
            completed_close(Ok(()), None),
            (CloseOutcome::Completed(None), None)
        );
        // The public manager error does not distinguish wait/kill/JoinError
        // failures from pipe I/O failures. Keep every Io conservatively.
        for text in [
            "cannot wait for child",
            "worker join failed",
            "engine pipe failed",
        ] {
            let error = EngineError::Io(text.into());
            let message = error.to_string();
            assert_eq!(
                completed_close(Err(error), Some("earlier engine crash".into())),
                (
                    CloseOutcome::Completed(Some(message)),
                    Some("earlier engine crash".into())
                ),
            );
        }
    }

    #[test]
    fn shutdown_request_does_not_promote_reaped_crash_reasons_to_cleanup_errors() {
        let mut worker = worker_without_connection();
        let output = worker.output.clone();
        worker.closing.request();
        assert!(worker.closing.deadline().is_some());
        // A launch/command failure can supply the separate reason even when
        // shutdown itself succeeds, while the UI has already requested close.
        let reason = EngineError::Exited(None).to_string();
        worker.record_disconnected(1, CloseOutcome::Completed(None), Some(reason.clone()));
        // The same crash also reaches close() as the manager's run result.
        let (outcome, diagnostic) = completed_close(Err(EngineError::Exited(None)), None);
        worker.record_disconnected(2, outcome, diagnostic);
        assert!(worker.shutdown_error.is_none());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(worker.run());
        let events = lock(&output.pending);
        assert!(
            matches!(&events[0], BridgeEvent::Disconnected { session: 1, error: Some(error) } if error == &reason)
        );
        assert!(
            matches!(&events[1], BridgeEvent::Disconnected { session: 2, error: Some(error) } if error == &reason)
        );
        assert!(matches!(
            events.back(),
            Some(BridgeEvent::ShutdownComplete { error: None })
        ));
    }

    #[test]
    fn final_shutdown_retains_unconfirmed_disconnect_but_not_reaped_handshake_errors() {
        for unconfirmed in [false, true] {
            for shutdown_requested in [false, true] {
                let mut worker = worker_without_connection();
                let output = worker.output.clone();
                if shutdown_requested {
                    worker.closing.request();
                }
                let (outcome, diagnostic) = if unconfirmed {
                    (
                        CloseOutcome::Unconfirmed("cleanup not confirmed after deadline".into()),
                        None,
                    )
                } else {
                    completed_close(Err(EngineError::Timeout("handshake")), None)
                };
                // The session is already detached by an ordinary Disconnect.
                // Later successful sessions must not erase unresolved cleanup.
                worker.record_disconnected(1, outcome, diagnostic);
                worker.record_disconnected(
                    2,
                    CloseOutcome::Completed(None),
                    Some("another handshake failure".into()),
                );
                worker.record_disconnected(3, CloseOutcome::Completed(None), None);
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(worker.run());
                let events = lock(&output.pending);
                match events.back().unwrap() {
                    BridgeEvent::ShutdownComplete { error } => {
                        assert_eq!(
                            error.as_deref(),
                            unconfirmed.then_some("cleanup not confirmed after deadline")
                        );
                    }
                    event => panic!("missing final shutdown confirmation: {event:?}"),
                }
                assert_eq!(
                    events
                        .iter()
                        .filter(|event| matches!(event, BridgeEvent::Disconnected { .. }))
                        .count(),
                    3
                );
            }
        }
    }

    #[test]
    fn actual_close_failures_survive_later_diagnostics_and_successful_sessions() {
        for shutdown_requested in [false, true] {
            for unconfirmed in [false, true] {
                let mut worker = worker_without_connection();
                let output = worker.output.clone();
                if shutdown_requested {
                    worker.closing.request();
                }
                let error = EngineError::Io("cannot reap engine process".into());
                let message = error.to_string();
                let (outcome, diagnostic) =
                    completed_close(Err(error), Some("engine crashed".into()));
                worker.record_disconnected(1, outcome, diagnostic);
                assert_eq!(worker.shutdown_error.as_deref(), Some(message.as_str()));
                let expected = if unconfirmed {
                    let deadline = "cleanup not confirmed after deadline";
                    worker.record_disconnected(2, CloseOutcome::Unconfirmed(deadline.into()), None);
                    deadline.to_owned()
                } else {
                    message.clone()
                };
                worker.record_disconnected(
                    3,
                    CloseOutcome::Completed(Some("another close error".into())),
                    None,
                );
                worker.record_disconnected(
                    4,
                    CloseOutcome::Completed(None),
                    Some("later business failure".into()),
                );
                worker.record_disconnected(5, CloseOutcome::Completed(None), None);
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(worker.run());
                let events = lock(&output.pending);
                assert!(
                    matches!(&events[0], BridgeEvent::Disconnected { session: 1, error: Some(error) } if error == &message)
                );
                assert!(
                    matches!(events.back(), Some(BridgeEvent::ShutdownComplete { error: Some(error) }) if error == &expected)
                );
            }
        }
    }

    #[test]
    fn partial_info_preserves_payloads_and_bounds_without_inventing_depth() {
        use xiangqi_engine::{Score, ScoreBound};
        let mut current = SearchInfo {
            depth: Some(8),
            seldepth: Some(12),
            score: Some(Score::Cp(34)),
            bound: ScoreBound::Lower,
            nodes: Some(100),
            pv: vec!["h2e2".into(), "h7e7".into()],
            ..SearchInfo::default()
        };
        let original = current.clone();
        merge_info(&mut current, &SearchInfo::default());
        assert_eq!(current, original, "empty diagnostic info is a no-op");
        merge_info(
            &mut current,
            &SearchInfo {
                depth: Some(9),
                nodes: Some(200),
                nps: Some(0),
                hashfull: Some(0),
                bound: ScoreBound::Upper,
                ..SearchInfo::default()
            },
        );
        assert_eq!(current.score, original.score);
        assert_eq!(current.bound, ScoreBound::Lower);
        assert_eq!(current.pv, original.pv);
        assert_eq!(current.nodes, Some(200));
        assert_eq!(current.nps, Some(0));
        assert_eq!(current.hashfull, Some(0));
        assert_eq!(current.depth, None);
        assert_eq!(current.seldepth, None);
        merge_info(
            &mut current,
            &SearchInfo {
                score: Some(Score::Mate(3)),
                bound: ScoreBound::Upper,
                ..SearchInfo::default()
            },
        );
        assert_eq!(current.score, Some(Score::Mate(3)));
        assert_eq!(current.bound, ScoreBound::Upper);
        assert_eq!(current.pv, original.pv);
        let before_other_pv = current.clone();
        merge_info(
            &mut current,
            &SearchInfo {
                multipv: 2,
                depth: Some(100),
                ..SearchInfo::default()
            },
        );
        assert_eq!(current, before_other_pv);
    }

    #[test]
    fn event_queue_merges_only_matching_session_generation_and_pv() {
        use xiangqi_engine::{Score, ScoreBound};
        let output = EventQueue::new(Arc::new(|| {}));
        for (session, generation, multipv) in [(1, 5, 1), (2, 5, 1), (1, 6, 1), (1, 5, 2)] {
            output.push(BridgeEvent::Engine {
                session,
                event: EngineEvent::SearchInfo {
                    generation,
                    info: SearchInfo {
                        depth: Some(8),
                        score: Some(Score::Cp(34)),
                        bound: ScoreBound::Lower,
                        multipv,
                        pv: vec!["h2e2".into(); 256],
                        ..SearchInfo::default()
                    },
                },
            });
        }
        output.push(BridgeEvent::Engine {
            session: 1,
            event: EngineEvent::SearchInfo {
                generation: 5,
                info: SearchInfo {
                    depth: Some(8),
                    nodes: Some(200),
                    ..SearchInfo::default()
                },
            },
        });
        output.push(BridgeEvent::Engine {
            session: 1,
            event: EngineEvent::SearchInfo {
                generation: 5,
                info: SearchInfo::default(),
            },
        });
        let pending = lock(&output.pending);
        assert_eq!(pending.len(), 4);
        for event in pending.iter() {
            if let BridgeEvent::Engine {
                session,
                event: EngineEvent::SearchInfo { generation, info },
            } = event
            {
                assert_eq!(info.depth, Some(8));
                assert_eq!(info.score, Some(Score::Cp(34)));
                assert_eq!(info.bound, ScoreBound::Lower);
                assert_eq!(info.pv.len(), PV_MOVES);
                assert!(info.pv.capacity() <= PV_MOVES);
                assert_eq!(
                    info.nodes,
                    (*session == 1 && *generation == 5 && info.multipv == 1).then_some(200)
                );
            }
        }
    }

    #[test]
    fn pre_ack_results_merge_every_pv_and_bound_memory() {
        use xiangqi_engine::{Score, ScoreBound};
        let mut held = VecDeque::new();
        for multipv in 1..=3 {
            hold_result(
                &mut held,
                EngineEvent::SearchInfo {
                    generation: 9,
                    info: SearchInfo {
                        multipv,
                        depth: Some(7),
                        score: Some(Score::Cp(40)),
                        bound: ScoreBound::Lower,
                        pv: vec!["h2e2".into(); 256],
                        ..SearchInfo::default()
                    },
                },
            );
            hold_result(
                &mut held,
                EngineEvent::SearchInfo {
                    generation: 9,
                    info: SearchInfo {
                        multipv,
                        depth: Some(7),
                        nodes: Some(200),
                        ..SearchInfo::default()
                    },
                },
            );
        }
        hold_result(
            &mut held,
            EngineEvent::SearchInfo {
                generation: 9,
                info: SearchInfo::default(),
            },
        );
        hold_result(
            &mut held,
            EngineEvent::BestMove {
                generation: 9,
                best: Some("h2e2".into()),
                ponder: None,
            },
        );
        assert_eq!(held.len(), 4);
        for event in &held {
            if let EngineEvent::SearchInfo { info, .. } = event {
                assert_eq!(info.depth, Some(7));
                assert_eq!(info.score, Some(Score::Cp(40)));
                assert_eq!(info.bound, ScoreBound::Lower);
                assert_eq!(info.nodes, Some(200));
                assert_eq!(info.pv.len(), PV_MOVES);
                assert!(info.pv.capacity() <= PV_MOVES);
            }
        }
        // Another generation of the same PV must not borrow its old payload.
        hold_result(
            &mut held,
            EngineEvent::SearchInfo {
                generation: 10,
                info: SearchInfo {
                    depth: Some(1),
                    ..SearchInfo::default()
                },
            },
        );
        assert!(
            matches!(held.back(), Some(EngineEvent::SearchInfo { generation: 10, info }) if info.score.is_none() && info.pv.is_empty())
        );
        for multipv in 1..=128 {
            hold_result(
                &mut held,
                EngineEvent::SearchInfo {
                    generation: 10,
                    info: SearchInfo {
                        multipv,
                        pv: vec!["h2e2".into(); 256],
                        ..SearchInfo::default()
                    },
                },
            );
        }
        assert_eq!(held.len(), INFO_CAPACITY + 1);
        assert!(held
            .iter()
            .any(|event| matches!(event, EngineEvent::BestMove { .. })));
        assert!(held.iter().all(|event| !matches!(event, EngineEvent::SearchInfo { info, .. } if info.pv.len() > PV_MOVES)));
    }

    #[test]
    fn coalescing_info_keeps_only_the_latest_update_for_each_pv() {
        let output = EventQueue::new(Arc::new(|| {}));
        for depth in 1..100 {
            output.push(BridgeEvent::Engine {
                session: 1,
                event: EngineEvent::SearchInfo {
                    generation: 5,
                    info: SearchInfo {
                        depth: Some(depth),
                        ..SearchInfo::default()
                    },
                },
            });
        }
        let queue = lock(&output.pending);
        assert_eq!(queue.len(), 1);
        assert!(
            matches!(&queue[0], BridgeEvent::Engine { event: EngineEvent::SearchInfo { info, .. }, .. }
            if info.depth == Some(99))
        );
    }
}
