use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::{timeout, timeout_at, Instant};
use xiangqi_core::{Move, Position};

use crate::config::EngineConfig;
use crate::protocol::{
    new_game_commands, parse_line, search_commands, search_commands_with_ucci_time_unit,
    setoption_command, EngineCommand, EngineEvent, EngineOptionKind, EngineOptionMeta, EngineState,
    LogDir, ParsedLine, ProtocolKind, SearchLimits, SearchRequest, UcciTimeUnit,
};

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone)]
pub struct ManagerSettings {
    pub uci_probe_timeout: Duration,
    pub handshake_timeout: Duration,
    pub ready_timeout: Duration,
    pub stop_timeout: Duration,
    pub quit_timeout: Duration,
    pub write_timeout: Duration,
    /// Overrides the total search deadline for every search kind. When absent,
    /// MoveTimeMs gets its requested duration plus five seconds; other kinds,
    /// including Infinite, have no automatic deadline.
    pub search_timeout: Option<Duration>,
    pub command_capacity: usize,
}

impl Default for ManagerSettings {
    fn default() -> Self {
        Self {
            uci_probe_timeout: Duration::from_millis(1500),
            handshake_timeout: Duration::from_secs(3),
            ready_timeout: Duration::from_secs(3),
            stop_timeout: Duration::from_millis(1500),
            quit_timeout: Duration::from_millis(500),
            write_timeout: Duration::from_secs(1),
            search_timeout: None,
            command_capacity: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    Configuration(String),
    Spawn(String),
    Io(String),
    Protocol(String),
    InvalidRequest(String),
    Timeout(&'static str),
    Exited(Option<i32>),
    OutputLimit,
    Closed,
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(text) => write!(f, "invalid engine configuration: {text}"),
            Self::Spawn(text) => write!(f, "cannot start engine: {text}"),
            Self::Io(text) => write!(f, "engine I/O failed: {text}"),
            Self::Protocol(text) => write!(f, "engine protocol error: {text}"),
            Self::InvalidRequest(text) => write!(f, "invalid engine request: {text}"),
            Self::Timeout(phase) => write!(f, "engine timed out during {phase}"),
            Self::Exited(code) => write!(f, "engine output closed or process exited: {code:?}"),
            Self::OutputLimit => f.write_str("engine output line exceeds 64 KiB"),
            Self::Closed => f.write_str("engine session is closed"),
        }
    }
}

impl Error for EngineError {}

impl From<std::io::Error> for EngineError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl From<crate::protocol::ProtocolError> for EngineError {
    fn from(error: crate::protocol::ProtocolError) -> Self {
        Self::Protocol(error.to_string())
    }
}

struct Request {
    command: EngineCommand,
    generation: u64,
    reply: oneshot::Sender<Result<Option<u64>, EngineError>>,
}

#[derive(Debug, Clone, Copy)]
struct SessionProtocol {
    kind: ProtocolKind,
    ucci_time_unit: UcciTimeUnit,
}

#[derive(Clone)]
pub struct EngineHandle {
    requests: mpsc::Sender<Request>,
    generation: Arc<AtomicU64>,
    submission: Arc<Mutex<()>>,
    protocol: Arc<OnceLock<SessionProtocol>>,
    search_timeout: Option<Duration>,
    state: watch::Receiver<EngineState>,
}

impl EngineHandle {
    pub fn latest_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn state(&self) -> EngineState {
        let state = *self.state.borrow();
        if self.requests.is_closed()
            && !matches!(state, EngineState::Stopped | EngineState::Crashed)
        {
            EngineState::Stopped
        } else {
            state
        }
    }

    /// Acknowledges commands after their protocol boundary completes. A search
    /// is acknowledged once `go` has been written, not after thinking finishes.
    /// Queued searches superseded before starting are acknowledged but skipped.
    pub async fn send(&self, command: EngineCommand) -> Result<Option<u64>, EngineError> {
        validate_command(&command)?;
        let (reply, response) = oneshot::channel();
        {
            // Serialize submissions even while initial readiness is pending.
            // Generation order must match enqueue order across cloned handles.
            let _submission = self.submission.lock().await;
            let protocol = if matches!(&command, EngineCommand::Quit) {
                None
            } else {
                Some(self.wait_for_protocol().await?)
            };
            let permit = self
                .requests
                .reserve()
                .await
                .map_err(|_| EngineError::Closed)?;
            if let (Some(protocol), EngineCommand::StartSearch(search)) = (protocol, &command) {
                search_commands_with_ucci_time_unit(
                    protocol.kind,
                    search,
                    protocol.ucci_time_unit,
                )?;
                search_deadline(&search.limits, self.search_timeout, Instant::now())?;
            }
            if let (Some(protocol), EngineCommand::SetOption { name, value }) = (protocol, &command)
            {
                validate_runtime_option(protocol, name, value)?;
            }
            let generation = self
                .generation
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    value.checked_add(1)
                })
                .map_err(|_| {
                    EngineError::InvalidRequest("search generation overflow".to_owned())
                })?
                + 1;
            permit.send(Request {
                command,
                generation,
                reply,
            });
        }
        response.await.map_err(|_| EngineError::Closed)?
    }

    async fn wait_for_protocol(&self) -> Result<SessionProtocol, EngineError> {
        let mut state = self.state.clone();
        loop {
            let current = *state.borrow_and_update();
            if let Some(protocol) = self.protocol.get() {
                return Ok(*protocol);
            }
            if matches!(current, EngineState::Stopped | EngineState::Crashed) {
                return Err(EngineError::Closed);
            }
            state.changed().await.map_err(|_| EngineError::Closed)?;
        }
    }

    pub async fn start_search(&self, request: SearchRequest) -> Result<u64, EngineError> {
        self.send(EngineCommand::StartSearch(request))
            .await?
            .ok_or_else(|| EngineError::Protocol("search was not assigned a generation".to_owned()))
    }

    pub async fn stop(&self) -> Result<(), EngineError> {
        self.send(EngineCommand::Stop).await.map(|_| ())
    }

    pub async fn set_option(&self, name: &str, value: &str) -> Result<(), EngineError> {
        self.send(EngineCommand::SetOption {
            name: name.to_owned(),
            value: value.to_owned(),
        })
        .await
        .map(|_| ())
    }

    pub async fn new_game(&self) -> Result<(), EngineError> {
        self.send(EngineCommand::NewGame).await.map(|_| ())
    }

    pub async fn quit(&self) -> Result<(), EngineError> {
        self.send(EngineCommand::Quit).await.map(|_| ())
    }
}

/// Owns a process task. Prefer `shutdown().await` for graceful termination.
/// Dropping a session aborts the task; `kill_on_drop` remains the final safeguard.
pub struct EngineSession {
    pub handle: EngineHandle,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
    pub process_id: u32,
    task: Option<JoinHandle<Result<(), EngineError>>>,
}

impl EngineSession {
    pub fn state(&self) -> EngineState {
        self.handle.state()
    }

    /// Waits for the process worker and cleanup. A cleanup failure takes
    /// precedence over an earlier engine failure; both are reported as events.
    /// An engine failure can still be returned after successful process reaping.
    pub async fn shutdown(mut self) -> Result<(), EngineError> {
        let _ = self.handle.quit().await;
        let result = self
            .task
            .as_mut()
            .expect("session owns its process task")
            .await;
        self.task.take();
        result.map_err(|error| EngineError::Io(error.to_string()))?
    }
}

impl Drop for EngineSession {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub struct EngineManager;

impl EngineManager {
    /// Starts one isolated engine. Multiple sessions can run independently on
    /// the same Tokio runtime. Handshake completion is reported by `Ready`.
    pub async fn launch(
        config: EngineConfig,
        settings: ManagerSettings,
        wake: Option<WakeCallback>,
    ) -> Result<EngineSession, EngineError> {
        if settings.command_capacity == 0
            || [
                settings.uci_probe_timeout,
                settings.handshake_timeout,
                settings.ready_timeout,
                settings.stop_timeout,
                settings.quit_timeout,
                settings.write_timeout,
            ]
            .into_iter()
            .any(|duration| duration.is_zero() || Instant::now().checked_add(duration).is_none())
            || settings.search_timeout.is_some_and(|duration| {
                duration.is_zero() || Instant::now().checked_add(duration).is_none()
            })
        {
            return Err(EngineError::Configuration(
                "timeouts and command capacity must be positive and finite".to_owned(),
            ));
        }
        let resolved = config
            .resolve()
            .map_err(|error| EngineError::Configuration(error.to_string()))?;
        let mut command = Command::new(&resolved.executable);
        command
            .args(&resolved.args)
            .current_dir(&resolved.working_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command
            .spawn()
            .map_err(|error| EngineError::Spawn(error.to_string()))?;
        let process_id = child
            .id()
            .ok_or_else(|| EngineError::Spawn("process has no ID".to_owned()))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (wire_tx, wire_rx) = mpsc::channel(128);
        let readers = Readers(vec![
            tokio::spawn(read_lines(stdout, wire_tx.clone(), false)),
            tokio::spawn(read_lines(stderr, wire_tx, true)),
        ]);
        let (events_tx, events) = mpsc::unbounded_channel();
        let (requests_tx, requests_rx) = mpsc::channel(settings.command_capacity);
        let (state_tx, state_rx) = watch::channel(EngineState::Starting);
        let generation = Arc::new(AtomicU64::new(0));
        let detected_protocol = Arc::new(OnceLock::new());
        let handle = EngineHandle {
            requests: requests_tx,
            generation: generation.clone(),
            submission: Arc::new(Mutex::new(())),
            protocol: detected_protocol.clone(),
            search_timeout: settings.search_timeout,
            state: state_rx,
        };
        let mut worker = Worker {
            child,
            stdin,
            wire: wire_rx,
            _readers: readers,
            requests: requests_rx,
            sink: EventSink {
                events: events_tx,
                wake,
            },
            state: state_tx,
            latest_generation: generation,
            settings,
            protocol: config.protocol,
            ucci_time_unit: UcciTimeUnit::Seconds,
            detected_protocol,
            explicit_eval_file: config
                .options
                .keys()
                .any(|name| name.trim().eq_ignore_ascii_case("EvalFile")),
            options: resolved.options,
            name: config.name,
            author: String::new(),
            metadata: Vec::new(),
            active_generation: None,
            search_deadline: None,
        };
        let task = tokio::spawn(async move { worker.run().await });
        Ok(EngineSession {
            handle,
            events,
            process_id,
            task: Some(task),
        })
    }
}

fn validate_millisecond_option(name: &str, value: &str) -> Result<(), EngineError> {
    if name.trim().eq_ignore_ascii_case("usemillisec")
        && !matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1")
    {
        return Err(EngineError::InvalidRequest(
            "explicit UCCI usemillisec must be true; omit it to use the engine's default units"
                .to_owned(),
        ));
    }
    Ok(())
}

fn validate_runtime_option(
    protocol: SessionProtocol,
    name: &str,
    value: &str,
) -> Result<(), EngineError> {
    if protocol.kind == ProtocolKind::Ucci {
        validate_millisecond_option(name, value)?;
        if name.trim().eq_ignore_ascii_case("usemillisec")
            && protocol.ucci_time_unit != UcciTimeUnit::Milliseconds
        {
            return Err(EngineError::InvalidRequest(
                "UCCI usemillisec is fixed at startup; configure it before launching the engine"
                    .to_owned(),
            ));
        }
    }
    Ok(())
}

fn search_deadline(
    limits: &SearchLimits,
    override_timeout: Option<Duration>,
    now: Instant,
) -> Result<Option<Instant>, EngineError> {
    let duration = override_timeout.or_else(|| match limits {
        // A u64 millisecond duration plus five seconds fits within Duration.
        SearchLimits::MoveTimeMs(ms) => Some(Duration::from_millis(*ms) + Duration::from_secs(5)),
        _ => None,
    });
    duration
        .map(|duration| {
            now.checked_add(duration).ok_or_else(|| {
                EngineError::InvalidRequest(
                    "search deadline exceeds the supported clock range".into(),
                )
            })
        })
        .transpose()
}

fn option_command(protocol: ProtocolKind, name: &str, value: &str) -> Result<String, EngineError> {
    if protocol == ProtocolKind::Ucci {
        validate_millisecond_option(name, value)?;
        if name.trim().eq_ignore_ascii_case("usemillisec") {
            return Ok(setoption_command(protocol, "usemillisec", "true")?);
        }
    }
    Ok(setoption_command(protocol, name, value)?)
}

fn validate_command(command: &EngineCommand) -> Result<(), EngineError> {
    match command {
        EngineCommand::StartSearch(request) => {
            // This also rejects protocol injection and malformed limits before
            // invalidating an existing search. UCCI can represent banmoves.
            search_commands(ProtocolKind::Ucci, request)?;
            let mut position = Position::from_fen(&request.fen)
                .map_err(|error| EngineError::InvalidRequest(error.to_string()))?;
            for text in &request.moves {
                let mv = text
                    .parse::<Move>()
                    .map_err(|error| EngineError::InvalidRequest(error.to_string()))?;
                position
                    .make_move(mv)
                    .map_err(|error| EngineError::InvalidRequest(format!("{text}: {error}")))?;
            }
            for text in &request.ban_moves {
                let mv = text
                    .parse::<Move>()
                    .map_err(|error| EngineError::InvalidRequest(error.to_string()))?;
                if !position.is_legal_move(mv) {
                    return Err(EngineError::InvalidRequest(format!(
                        "illegal banned move: {text}"
                    )));
                }
            }
        }
        EngineCommand::SetOption { name, value } => {
            setoption_command(ProtocolKind::Uci, name, value)?;
        }
        _ => {}
    }
    Ok(())
}

struct EventSink {
    events: mpsc::UnboundedSender<EngineEvent>,
    wake: Option<WakeCallback>,
}

impl EventSink {
    /// A prior run failure must never hide a subsequent failure to reap the
    /// child. Keep both diagnostics, while returning cleanup's error first.
    fn finish_run(
        &self,
        run: Result<(), EngineError>,
        cleanup: Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        if let Err(error) = &run {
            self.emit(EngineEvent::Error(error.to_string()));
        }
        if let Err(error) = &cleanup {
            self.emit(EngineEvent::Error(error.to_string()));
        }
        cleanup.and(run)
    }

    fn emit(&self, event: EngineEvent) {
        if self.events.send(event).is_ok() {
            if let Some(wake) = &self.wake {
                // A consumer's callback must not unwind through process cleanup.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake()));
            }
        }
    }
}

enum Wire {
    Line { stderr: bool, line: String },
    Eof,
    Error(EngineError),
}

struct Readers(Vec<JoinHandle<()>>);

impl Drop for Readers {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

async fn read_lines(reader: impl AsyncRead + Unpin, tx: mpsc::Sender<Wire>, stderr: bool) {
    const MAX_LINE: usize = 64 * 1024;
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) => chunk,
            Err(error) => {
                let _ = tx.send(Wire::Error(error.into())).await;
                return;
            }
        };
        if chunk.is_empty() {
            if !line.is_empty() {
                let text = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_owned();
                if tx.send(Wire::Line { stderr, line: text }).await.is_err() {
                    return;
                }
            }
            if !stderr {
                let _ = tx.send(Wire::Eof).await;
            }
            return;
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(chunk.len(), |index| index + 1);
        if line.len() + count > MAX_LINE {
            let _ = tx.send(Wire::Error(EngineError::OutputLimit)).await;
            return;
        }
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            let text = String::from_utf8_lossy(&line)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            line.clear();
            if tx.send(Wire::Line { stderr, line: text }).await.is_err() {
                return;
            }
        }
    }
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    wire: mpsc::Receiver<Wire>,
    _readers: Readers,
    requests: mpsc::Receiver<Request>,
    sink: EventSink,
    state: watch::Sender<EngineState>,
    latest_generation: Arc<AtomicU64>,
    settings: ManagerSettings,
    protocol: ProtocolKind,
    ucci_time_unit: UcciTimeUnit,
    detected_protocol: Arc<OnceLock<SessionProtocol>>,
    explicit_eval_file: bool,
    options: BTreeMap<String, String>,
    name: String,
    author: String,
    metadata: Vec<EngineOptionMeta>,
    active_generation: Option<u64>,
    search_deadline: Option<Instant>,
}

impl Worker {
    fn set_state(&self, state: EngineState) {
        self.state.send_replace(state);
        self.sink.emit(EngineEvent::StateChanged(state));
    }

    async fn write(&mut self, line: &str) -> Result<(), EngineError> {
        if line.contains(['\r', '\n', '\0']) {
            return Err(EngineError::Protocol(
                "command contains a line separator".to_owned(),
            ));
        }
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        timeout(self.settings.write_timeout, self.stdin.write_all(&bytes))
            .await
            .map_err(|_| EngineError::Timeout("stdin write"))??;
        self.sink.emit(EngineEvent::RawLog {
            direction: LogDir::Sent,
            line: line.to_owned(),
        });
        Ok(())
    }

    async fn read_until(
        &mut self,
        deadline: Instant,
        phase: &'static str,
    ) -> Result<ParsedLine, EngineError> {
        loop {
            let wire = timeout_at(deadline, self.wire.recv())
                .await
                .map_err(|_| EngineError::Timeout(phase))?;
            if let Some(parsed) = self.decode(wire)? {
                return Ok(parsed);
            }
        }
    }

    fn decode(&mut self, wire: Option<Wire>) -> Result<Option<ParsedLine>, EngineError> {
        match wire {
            Some(Wire::Line { stderr, line }) => {
                self.sink.emit(EngineEvent::RawLog {
                    direction: if stderr {
                        LogDir::Stderr
                    } else {
                        LogDir::Received
                    },
                    line: line.clone(),
                });
                if stderr {
                    Ok(None)
                } else {
                    Ok(Some(parse_line(self.protocol, &line)))
                }
            }
            Some(Wire::Error(error)) => Err(error),
            Some(Wire::Eof) | None => Err(EngineError::Exited(
                self.child.try_wait()?.and_then(|status| status.code()),
            )),
        }
    }

    async fn handshake(&mut self) -> Result<(), EngineError> {
        self.set_state(EngineState::Starting);
        self.set_state(EngineState::Handshaking);
        let started = Instant::now();
        let total_deadline = started + self.settings.handshake_timeout;
        let auto = self.protocol == ProtocolKind::AutoDetect;
        if auto {
            self.protocol = ProtocolKind::Uci;
        }
        self.write(if self.protocol == ProtocolKind::Uci {
            "uci"
        } else {
            "ucci"
        })
        .await?;
        let mut deadline = if auto {
            (started + self.settings.uci_probe_timeout).min(total_deadline)
        } else {
            total_deadline
        };
        let mut fallback = false;
        loop {
            let parsed = match self.read_until(deadline, "handshake").await {
                Err(EngineError::Timeout(_))
                    if auto && !fallback && Instant::now() < total_deadline =>
                {
                    fallback = true;
                    self.protocol = ProtocolKind::Ucci;
                    self.name.clear();
                    self.author.clear();
                    self.metadata.clear();
                    self.write("ucci").await?;
                    deadline = total_deadline;
                    continue;
                }
                result => result?,
            };
            match parsed {
                ParsedLine::IdName(name) => self.name = name,
                ParsedLine::IdAuthor(author) => self.author = author,
                ParsedLine::Option(option) => {
                    self.metadata.retain(|old| old.name != option.name);
                    self.metadata.push(option);
                }
                ParsedLine::HandshakeOk(protocol) if protocol == self.protocol => break,
                _ => {}
            }
        }
        // Fairy-Stockfish must be switched to Xiangqi before supplying FEN.
        if self.protocol == ProtocolKind::Uci
            && !self.options.contains_key("UCI_Variant")
            && self.metadata.iter().any(|option| {
                option.name == "UCI_Variant"
                    && matches!(&option.kind, EngineOptionKind::Combo { vars, .. }
                        if vars.iter().any(|value| value == "xiangqi"))
            })
        {
            self.options
                .insert("UCI_Variant".to_owned(), "xiangqi".to_owned());
        }
        if self.protocol == ProtocolKind::Ucci {
            for (name, value) in &self.options {
                validate_millisecond_option(name, value)?;
            }
            if let Some(option) = self
                .metadata
                .iter()
                .find(|option| option.name.trim().eq_ignore_ascii_case("usemillisec"))
            {
                if !self
                    .options
                    .keys()
                    .any(|name| name.trim().eq_ignore_ascii_case("usemillisec"))
                {
                    self.options.insert(option.name.clone(), "true".to_owned());
                }
            }
        }
        for (name, value) in self.options.clone() {
            // Only automatic discovery may be ignored by an unrelated engine.
            if name.trim().eq_ignore_ascii_case("EvalFile")
                && !self
                    .metadata
                    .iter()
                    .any(|option| option.name.trim().eq_ignore_ascii_case("EvalFile"))
            {
                if self.explicit_eval_file {
                    return Err(EngineError::Configuration(
                        "explicit EvalFile requires an engine advertising the EvalFile option"
                            .to_owned(),
                    ));
                }
                continue;
            }
            self.write(&option_command(self.protocol, &name, &value)?)
                .await?;
            if self.protocol == ProtocolKind::Ucci
                && name.trim().eq_ignore_ascii_case("usemillisec")
            {
                self.ucci_time_unit = UcciTimeUnit::Milliseconds;
            }
        }
        self.ready_barrier().await?;
        // Publish the unit only after its startup writes and readiness barrier
        // complete. It remains fixed so every queued search uses the same unit.
        let _ = self.detected_protocol.set(SessionProtocol {
            kind: self.protocol,
            ucci_time_unit: self.ucci_time_unit,
        });
        self.set_state(EngineState::Ready);
        self.sink.emit(EngineEvent::Ready {
            protocol: self.protocol,
            name: self.name.clone(),
            author: self.author.clone(),
            options: self.metadata.clone(),
        });
        Ok(())
    }

    async fn ready_barrier(&mut self) -> Result<(), EngineError> {
        self.write("isready").await?;
        let deadline = Instant::now() + self.settings.ready_timeout;
        loop {
            if matches!(
                self.read_until(deadline, "readiness").await?,
                ParsedLine::ReadyOk
            ) {
                return Ok(());
            }
        }
    }

    async fn stop_search(&mut self) -> Result<(), EngineError> {
        if self.active_generation.is_none() {
            return Ok(());
        }
        self.set_state(EngineState::Stopping);
        self.write("stop").await?;
        let deadline = Instant::now() + self.settings.stop_timeout;
        loop {
            if matches!(
                self.read_until(deadline, "stop").await?,
                ParsedLine::BestMove { .. }
            ) {
                break;
            }
        }
        self.active_generation = None;
        self.search_deadline = None;
        // Drain stop-related output through a readiness boundary before allowing
        // a new search to claim output from the untagged text protocol.
        self.ready_barrier().await?;
        self.set_state(EngineState::Ready);
        Ok(())
    }

    async fn command(
        &mut self,
        command: EngineCommand,
        generation: u64,
    ) -> Result<bool, EngineError> {
        match command {
            EngineCommand::Quit => return Ok(true),
            EngineCommand::StartSearch(request) => {
                let commands = search_commands_with_ucci_time_unit(
                    self.protocol,
                    &request,
                    self.ucci_time_unit,
                )?;
                if generation != self.latest_generation.load(Ordering::Acquire) {
                    return Ok(false);
                }
                self.stop_search().await?;
                if generation != self.latest_generation.load(Ordering::Acquire) {
                    return Ok(false);
                }
                // Start the watchdog at transmission of this position/go pair,
                // after any previous stop/readiness barrier has completed.
                let deadline = search_deadline(
                    &request.limits,
                    self.settings.search_timeout,
                    Instant::now(),
                )?;
                for command in commands {
                    self.write(&command).await?;
                }
                self.active_generation = Some(generation);
                self.search_deadline = deadline;
                self.set_state(EngineState::Searching);
            }
            EngineCommand::Stop => self.stop_search().await?,
            EngineCommand::SetOption { name, value } => {
                validate_runtime_option(
                    SessionProtocol {
                        kind: self.protocol,
                        ucci_time_unit: self.ucci_time_unit,
                    },
                    &name,
                    &value,
                )?;
                let command = option_command(self.protocol, &name, &value)?;
                self.stop_search().await?;
                self.write(&command).await?;
                self.ready_barrier().await?;
            }
            EngineCommand::NewGame => {
                self.stop_search().await?;
                for command in new_game_commands(self.protocol)? {
                    self.write(&command).await?;
                }
                self.ready_barrier().await?;
            }
        }
        Ok(false)
    }

    fn search_output(&mut self, parsed: ParsedLine) {
        let Some(generation) = self.active_generation else {
            return;
        };
        let current = generation == self.latest_generation.load(Ordering::Acquire);
        match parsed {
            ParsedLine::Info(info) if current => {
                self.sink.emit(EngineEvent::SearchInfo { generation, info })
            }
            ParsedLine::BestMove { best, ponder } => {
                self.active_generation = None;
                self.search_deadline = None;
                self.set_state(EngineState::Ready);
                if current {
                    self.sink.emit(EngineEvent::BestMove {
                        generation,
                        best,
                        ponder,
                    });
                }
            }
            _ => {}
        }
    }

    async fn run_inner(&mut self) -> Result<(), EngineError> {
        self.handshake().await?;
        loop {
            let deadline = self.search_deadline;
            tokio::select! {
                request = self.requests.recv() => {
                    let Some(request) = request else { return Ok(()); };
                    let is_search = matches!(request.command, EngineCommand::StartSearch(_));
                    let result = self.command(request.command, request.generation).await;
                    let reply = result.as_ref().map(|_| is_search.then_some(request.generation)).map_err(Clone::clone);
                    let _ = request.reply.send(reply);
                    match result {
                        Ok(true) => return Ok(()),
                        // User-level encoding errors do not crash a healthy engine.
                        Err(EngineError::Protocol(_)) | Err(EngineError::InvalidRequest(_)) => {},
                        Err(error) => return Err(error),
                        Ok(false) => {},
                    }
                }
                wire = self.wire.recv() => {
                    if let Some(parsed) = self.decode(wire)? { self.search_output(parsed); }
                }
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending::<()>().await,
                    }
                } => return Err(EngineError::Timeout("search")),
            }
        }
    }

    async fn cleanup(&mut self) -> Result<Option<i32>, EngineError> {
        let mut exit = self.child.try_wait()?;
        if exit.is_none() {
            let _ = self.write("quit").await;
        }
        let deadline = Instant::now() + self.settings.quit_timeout;
        let mut output_closed = false;
        loop {
            if output_closed {
                if let Some(status) = exit {
                    return Ok(status.code());
                }
            }
            tokio::select! {
                status = self.child.wait(), if exit.is_none() => {
                    exit = Some(status?);
                }
                wire = self.wire.recv(), if !output_closed => {
                    output_closed = wire.is_none();
                    // Keep both readers moving, including after the process exits,
                    // so shutdown logs cannot fill their bounded channel.
                    let _ = self.decode(wire);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    if let Some(status) = exit {
                        return Ok(status.code());
                    }
                    self.child.kill().await?;
                    return Ok(self.child.wait().await?.code());
                }
            }
        }
    }

    async fn run(&mut self) -> Result<(), EngineError> {
        let result = self.run_inner().await;
        let cleanup = self.cleanup().await;
        let code = cleanup.as_ref().ok().copied().flatten();
        let result = self.sink.finish_run(result, cleanup.map(|_| ()));
        self.set_state(if result.is_ok() {
            EngineState::Stopped
        } else {
            EngineState::Crashed
        });
        self.sink.emit(EngineEvent::Terminated(code));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SearchLimits;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll, Wake, Waker};

    struct NoopWake;

    impl Wake for NoopWake {
        fn wake(self: Arc<Self>) {}
    }

    // Drive only the chosen sender, without a runtime, sleeps, or scheduler races.
    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        let waker = Waker::from(Arc::new(NoopWake));
        future.poll(&mut Context::from_waker(&waker))
    }

    fn handle_without_process(
        capacity: usize,
    ) -> (
        EngineHandle,
        mpsc::Receiver<Request>,
        watch::Sender<EngineState>,
    ) {
        let (requests, receiver) = mpsc::channel(capacity);
        let (state, state_receiver) = watch::channel(EngineState::Starting);
        (
            EngineHandle {
                requests,
                generation: Arc::new(AtomicU64::new(0)),
                submission: Arc::new(Mutex::new(())),
                protocol: Arc::new(OnceLock::new()),
                search_timeout: None,
                state: state_receiver,
            },
            receiver,
            state,
        )
    }

    fn signal_ready(handle: &EngineHandle, state: &watch::Sender<EngineState>) {
        handle
            .protocol
            .set(SessionProtocol {
                kind: ProtocolKind::Uci,
                ucci_time_unit: UcciTimeUnit::Seconds,
            })
            .unwrap();
        state.send_replace(EngineState::Ready);
    }

    fn search_request() -> SearchRequest {
        SearchRequest {
            fen: Position::startpos().to_fen(),
            moves: Vec::new(),
            limits: SearchLimits::Depth(1),
            ban_moves: Vec::new(),
        }
    }

    #[test]
    fn automatic_search_deadline_only_bounds_movetime_and_explicit_timeout_wins() {
        let now = Instant::now();
        assert_eq!(
            search_deadline(&SearchLimits::MoveTimeMs(100), None, now).unwrap(),
            now.checked_add(Duration::from_millis(5100))
        );
        let limits = [
            SearchLimits::MoveTimeMs(100),
            SearchLimits::Infinite,
            SearchLimits::Depth(8),
            SearchLimits::Clock {
                wtime_ms: 1000,
                btime_ms: 2000,
                winc_ms: 0,
                binc_ms: 0,
            },
        ];
        for limit in &limits {
            for timeout in [Duration::from_millis(100), Duration::from_secs(30)] {
                assert_eq!(
                    search_deadline(limit, Some(timeout), now).unwrap(),
                    now.checked_add(timeout),
                    "explicit override for {limit:?}"
                );
            }
            if !matches!(limit, SearchLimits::MoveTimeMs(_)) {
                assert_eq!(search_deadline(limit, None, now).unwrap(), None);
            }
        }
        assert!(search_deadline(&SearchLimits::Infinite, Some(Duration::MAX), now).is_err());
    }

    #[test]
    fn ucci_seconds_reject_runtime_unit_changes_before_invalidating_search() {
        let (handle, mut requests, state) = handle_without_process(2);
        handle
            .protocol
            .set(SessionProtocol {
                kind: ProtocolKind::Ucci,
                ucci_time_unit: UcciTimeUnit::Seconds,
            })
            .unwrap();
        state.send_replace(EngineState::Ready);
        let mut search = Box::pin(handle.start_search(search_request()));
        assert!(poll_once(search.as_mut()).is_pending());
        for value in ["true", "1", "false", "0"] {
            let mut change = Box::pin(handle.set_option(" usemillisec ", value));
            assert!(matches!(
                poll_once(change.as_mut()),
                Poll::Ready(Err(EngineError::InvalidRequest(_)))
            ));
            assert_eq!(handle.latest_generation(), 1);
        }
        let request = requests.try_recv().unwrap();
        assert!(matches!(request.command, EngineCommand::StartSearch(_)));
        request.reply.send(Ok(Some(1))).unwrap();
        assert_eq!(poll_once(search.as_mut()), Poll::Ready(Ok(1)));
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn cleanup_failure_takes_precedence_without_losing_the_run_diagnostic() {
        for run in [
            Ok(()),
            Err(EngineError::Exited(None)),
            Err(EngineError::Timeout("search")),
            Err(EngineError::Io("engine pipe failed".into())),
        ] {
            let (events, mut receiver) = mpsc::unbounded_channel();
            let sink = EventSink { events, wake: None };
            let cleanup_error = EngineError::Io("cannot reap engine process".into());
            let result = sink.finish_run(run.clone(), Err(cleanup_error.clone()));
            assert_eq!(result, Err(cleanup_error.clone()));
            if let Err(run_error) = run {
                assert_eq!(
                    receiver.try_recv().unwrap(),
                    EngineEvent::Error(run_error.to_string())
                );
            }
            assert_eq!(
                receiver.try_recv().unwrap(),
                EngineEvent::Error(cleanup_error.to_string())
            );
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn successful_cleanup_preserves_only_the_original_run_result() {
        for run in [
            Ok(()),
            Err(EngineError::Exited(Some(7))),
            Err(EngineError::Timeout("handshake")),
            Err(EngineError::Timeout("search")),
        ] {
            let (events, mut receiver) = mpsc::unbounded_channel();
            let sink = EventSink { events, wake: None };
            assert_eq!(sink.finish_run(run.clone(), Ok(())), run);
            if let Err(run_error) = run {
                assert_eq!(
                    receiver.try_recv().unwrap(),
                    EngineEvent::Error(run_error.to_string())
                );
            }
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn pre_ready_search_and_stop_keep_order_when_polled_in_reverse() {
        let (handle, mut requests, state) = handle_without_process(2);
        let other = handle.clone();
        let mut search = Box::pin(handle.start_search(search_request()));
        let mut stop = Box::pin(other.stop());
        assert!(poll_once(search.as_mut()).is_pending());
        assert!(poll_once(stop.as_mut()).is_pending());
        assert_eq!(handle.latest_generation(), 0);
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        signal_ready(&handle, &state);
        // Readiness wakes both senders. The later Stop must not overtake Search.
        assert!(poll_once(stop.as_mut()).is_pending());
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(poll_once(search.as_mut()).is_pending());
        assert!(poll_once(stop.as_mut()).is_pending());
        let first = requests.try_recv().unwrap();
        let second = requests.try_recv().unwrap();
        assert!(matches!(&first.command, EngineCommand::StartSearch(_)));
        assert!(matches!(&second.command, EngineCommand::Stop));
        assert_eq!((first.generation, second.generation), (1, 2));
        assert_eq!(handle.latest_generation(), 2);

        // Both requests are queued before either reply, so the submission lock
        // must already be released while each caller waits for acknowledgement.
        first.reply.send(Ok(Some(first.generation))).unwrap();
        second.reply.send(Ok(None)).unwrap();
        assert_eq!(poll_once(search.as_mut()), Poll::Ready(Ok(1)));
        assert_eq!(poll_once(stop.as_mut()), Poll::Ready(Ok(())));
    }

    #[test]
    fn cancelling_readiness_wait_releases_next_sender_without_a_generation_gap() {
        let (handle, mut requests, state) = handle_without_process(1);
        let mut search = Box::pin(handle.start_search(search_request()));
        let mut stop = Box::pin(handle.stop());
        assert!(poll_once(search.as_mut()).is_pending());
        assert!(poll_once(stop.as_mut()).is_pending());
        drop(search);
        assert!(poll_once(stop.as_mut()).is_pending());
        assert_eq!(handle.latest_generation(), 0);

        signal_ready(&handle, &state);
        assert!(poll_once(stop.as_mut()).is_pending());
        let request = requests.try_recv().unwrap();
        assert!(matches!(&request.command, EngineCommand::Stop));
        assert_eq!(request.generation, 1);
        request.reply.send(Ok(None)).unwrap();
        assert_eq!(poll_once(stop.as_mut()), Poll::Ready(Ok(())));
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn cancelling_capacity_wait_releases_next_sender_without_a_generation_gap() {
        let (handle, mut requests, state) = handle_without_process(1);
        signal_ready(&handle, &state);
        let mut first = Box::pin(handle.new_game());
        assert!(poll_once(first.as_mut()).is_pending());
        let mut search = Box::pin(handle.start_search(search_request()));
        let mut stop = Box::pin(handle.stop());
        assert!(poll_once(search.as_mut()).is_pending());
        assert!(poll_once(stop.as_mut()).is_pending());
        assert_eq!(handle.latest_generation(), 1);
        drop(search);

        let request = requests.try_recv().unwrap();
        assert!(matches!(&request.command, EngineCommand::NewGame));
        request.reply.send(Ok(None)).unwrap();
        assert!(poll_once(stop.as_mut()).is_pending());
        let request = requests.try_recv().unwrap();
        assert!(matches!(&request.command, EngineCommand::Stop));
        assert_eq!(request.generation, 2);
        request.reply.send(Ok(None)).unwrap();
        assert_eq!(poll_once(first.as_mut()), Poll::Ready(Ok(())));
        assert_eq!(poll_once(stop.as_mut()), Poll::Ready(Ok(())));
        assert_eq!(handle.latest_generation(), 2);
    }

    #[test]
    fn closing_before_readiness_releases_all_waiting_senders() {
        let (handle, requests, state) = handle_without_process(2);
        let mut search = Box::pin(handle.start_search(search_request()));
        let mut stop = Box::pin(handle.stop());
        assert!(poll_once(search.as_mut()).is_pending());
        assert!(poll_once(stop.as_mut()).is_pending());
        // Worker destruction closes both channels without publishing a protocol.
        drop(requests);
        drop(state);
        assert_eq!(
            poll_once(search.as_mut()),
            Poll::Ready(Err(EngineError::Closed))
        );
        assert_eq!(
            poll_once(stop.as_mut()),
            Poll::Ready(Err(EngineError::Closed))
        );
        assert_eq!(handle.latest_generation(), 0);
    }

    #[test]
    fn closed_ready_queue_rejects_submissions_without_advancing_generation() {
        let (handle, requests, state) = handle_without_process(1);
        signal_ready(&handle, &state);
        drop(requests);
        let mut search = Box::pin(handle.start_search(search_request()));
        assert_eq!(
            poll_once(search.as_mut()),
            Poll::Ready(Err(EngineError::Closed))
        );
        let mut stop = Box::pin(handle.stop());
        assert_eq!(
            poll_once(stop.as_mut()),
            Poll::Ready(Err(EngineError::Closed))
        );
        assert_eq!(handle.latest_generation(), 0);
    }

    #[test]
    fn protocol_rejection_does_not_invalidate_search_or_hold_submission_lock() {
        let (handle, mut requests, state) = handle_without_process(2);
        signal_ready(&handle, &state);
        let mut first = Box::pin(handle.start_search(search_request()));
        assert!(poll_once(first.as_mut()).is_pending());
        let mut banned = search_request();
        banned.ban_moves.push("a0a1".into());
        let mut rejected = Box::pin(handle.start_search(banned));
        assert!(matches!(
            poll_once(rejected.as_mut()),
            Poll::Ready(Err(EngineError::Protocol(_)))
        ));
        assert_eq!(handle.latest_generation(), 1);
        let request = requests.try_recv().unwrap();
        assert_eq!(request.generation, 1);
        request.reply.send(Ok(Some(1))).unwrap();
        assert_eq!(poll_once(first.as_mut()), Poll::Ready(Ok(1)));
        assert!(matches!(
            requests.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        let mut stop = Box::pin(handle.stop());
        assert!(poll_once(stop.as_mut()).is_pending());
        let request = requests.try_recv().unwrap();
        assert!(matches!(&request.command, EngineCommand::Stop));
        assert_eq!(request.generation, 2);
        request.reply.send(Ok(None)).unwrap();
        assert_eq!(poll_once(stop.as_mut()), Poll::Ready(Ok(())));
    }
}
