//! One engine-versus-engine game. All process I/O belongs to the two existing
//! EngineBridge workers; this coordinator only enqueues commands and drains events.
//!
//! Call GameState::start_match(sessions) after start succeeds and before tick.
//! Keep ticking while busy(), including after stop or an Ended update: only both
//! reliable ShutdownComplete events finish retirement. Dropping is a fallback,
//! not confirmation that either process has been reaped.

use std::time::{Duration, Instant};

use xiangqi_core::{Color, GameOutcome, Position};
use xiangqi_engine::{
    EngineConfig, EngineEvent, EngineHandle, EngineState, LogDir, ManagerSettings, ProtocolKind,
    SearchInfo,
};

use crate::engine_bridge::{BridgeCommand, BridgeEvent, EngineBridge, SearchTicket, WakeCallback};
use crate::state::{color_name, GameMode, GameState, MatchOutcome, MoveFeedback, SearchPurpose};

#[derive(Clone, Debug)]
pub struct MatchConfig {
    pub red: EngineConfig,
    pub black: EngineConfig,
    pub move_time_ms: u64,
    pub max_plies: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchPhase {
    Starting,
    Playing,
    Retiring,
    Finished,
}

/// Read-only participant snapshot, including the complete launch configuration.
/// `ready` records successful initialization, not whether this side is thinking.
#[derive(Clone, Debug)]
pub struct MatchParticipant {
    pub config: EngineConfig,
    pub session: u64,
    pub process_id: Option<u32>,
    pub name: Option<String>,
    pub protocol: Option<ProtocolKind>,
    pub ready: bool,
    pub state: Option<EngineState>,
    pub shutdown_complete: bool,
}

#[derive(Clone, Debug)]
pub enum MatchUpdate {
    AnalysisBegin(Position),
    AnalysisInfo(SearchInfo),
    PositionChanged(MoveFeedback),
    Log {
        side: Color,
        direction: Option<LogDir>,
        text: String,
    },
    PhaseChanged(MatchPhase),
    Ended(MatchOutcome),
    /// Emitted once, after BOTH bridges finish. Errors include both sides.
    ShutdownComplete {
        error: Option<String>,
    },
}

struct Participant {
    snapshot: MatchParticipant,
    bridge: Option<EngineBridge>,
    handle: Option<EngineHandle>,
    new_game_queued: bool,
}

impl Participant {
    fn new(config: EngineConfig, session: u64) -> Self {
        Self {
            snapshot: MatchParticipant {
                config,
                session,
                process_id: None,
                name: None,
                protocol: None,
                ready: false,
                state: None,
                // No worker exists yet. A successful spawn makes this false;
                // only its reliable ShutdownComplete makes it true again.
                shutdown_complete: true,
            },
            bridge: None,
            handle: None,
            new_game_queued: false,
        }
    }

    fn send(&self, command: BridgeCommand) -> Result<(), String> {
        self.bridge
            .as_ref()
            .ok_or_else(|| "engine bridge is unavailable".to_owned())?
            .send(command)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveSearch {
    side: Color,
    ticket: SearchTicket,
}

pub struct MatchGame {
    participants: [Participant; 2],
    move_time_ms: u64,
    max_plies: usize,
    // Only successful moves committed by this coordinator consume its budget.
    generated_plies: usize,
    phase: MatchPhase,
    outcome: Option<MatchOutcome>,
    active: Option<ActiveSearch>,
    updates: Vec<MatchUpdate>,
    cleanup_errors: Vec<String>,
    cleanup_error: Option<String>,
}

impl MatchGame {
    /// Production search watchdog is always movetime + five seconds. Errors
    /// returned directly occur before any worker exists. A partial startup
    /// failure instead returns an already retiring coordinator, so the caller
    /// can still observe reliable cleanup of every worker that was created.
    pub fn start(
        config: MatchConfig,
        sessions: [u64; 2],
        wake: WakeCallback,
    ) -> Result<Self, String> {
        Self::start_with_settings(config, sessions, wake, ManagerSettings::default())
    }

    /// Explicit timing seam for integration tests. None uses the production
    /// watchdog; a supplied nonzero search_timeout overrides it for both roles.
    /// Settings are copied into the workers and cannot change during the game.
    /// The bridge's independent ten-second shutdown ceiling remains unchanged.
    pub fn start_with_settings(
        config: MatchConfig,
        sessions: [u64; 2],
        wake: WakeCallback,
        mut settings: ManagerSettings,
    ) -> Result<Self, String> {
        if sessions[0] == sessions[1] {
            return Err("match participants require distinct session IDs".into());
        }
        if config.move_time_ms == 0 || config.max_plies == 0 {
            return Err("match move time and maximum plies must be positive".into());
        }
        for (side, engine) in [(Color::Red, &config.red), (Color::Black, &config.black)] {
            engine
                .validate()
                .map_err(|error| format!("{}：{error}", color_name(side)))?;
        }
        let watchdog = settings.search_timeout.unwrap_or(
            Duration::from_millis(config.move_time_ms)
                .checked_add(Duration::from_secs(5))
                .ok_or_else(|| "match search watchdog overflow".to_owned())?,
        );
        settings.search_timeout = Some(watchdog);
        if settings.command_capacity == 0
            || [
                settings.uci_probe_timeout,
                settings.handshake_timeout,
                settings.ready_timeout,
                settings.stop_timeout,
                settings.quit_timeout,
                settings.write_timeout,
                watchdog,
            ]
            .into_iter()
            .any(|duration| duration.is_zero() || Instant::now().checked_add(duration).is_none())
        {
            return Err("match timeouts and command capacity must be positive and finite".into());
        }
        let mut this = Self::new(config, sessions);
        // Create both bridges before asking either to launch a process. A later
        // spawn/send failure retains the earlier workers until they report done.
        for side in SIDES {
            match EngineBridge::spawn_with_settings(wake.clone(), settings.clone()) {
                Ok(bridge) => {
                    let slot = this.slot_mut(side);
                    slot.bridge = Some(bridge);
                    slot.snapshot.shutdown_complete = false;
                    slot.snapshot.state = Some(EngineState::Starting);
                }
                Err(reason) => {
                    this.fail(side, reason);
                    return Ok(this);
                }
            }
        }
        for side in SIDES {
            let participant = this.participant(side);
            let command = BridgeCommand::Connect {
                session: participant.session,
                config: participant.config.clone(),
            };
            if let Err(reason) = this.slot(side).send(command) {
                this.fail(side, reason);
                break;
            }
        }
        Ok(this)
    }

    fn new(config: MatchConfig, sessions: [u64; 2]) -> Self {
        Self {
            participants: [
                Participant::new(config.red, sessions[0]),
                Participant::new(config.black, sessions[1]),
            ],
            move_time_ms: config.move_time_ms,
            max_plies: config.max_plies,
            generated_plies: 0,
            phase: MatchPhase::Starting,
            outcome: None,
            active: None,
            updates: vec![MatchUpdate::PhaseChanged(MatchPhase::Starting)],
            cleanup_errors: Vec::new(),
            cleanup_error: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_retiring(config: MatchConfig, sessions: [u64; 2]) -> Self {
        let mut coordinator = Self::new(config, sessions);
        for participant in &mut coordinator.participants {
            participant.snapshot.shutdown_complete = false;
        }
        coordinator.end(MatchOutcome::Stopped);
        coordinator.updates.clear();
        coordinator
    }

    #[cfg(test)]
    pub(crate) fn test_shutdown_complete(
        &mut self,
        side: Color,
        error: Option<String>,
        game: &mut GameState,
    ) {
        self.event(side, BridgeEvent::ShutdownComplete { error }, game);
        self.finish_retirement();
    }

    pub fn busy(&self) -> bool {
        self.phase != MatchPhase::Finished
    }

    pub fn phase(&self) -> MatchPhase {
        self.phase
    }

    pub fn participant(&self, side: Color) -> &MatchParticipant {
        &self.slot(side).snapshot
    }

    pub fn outcome(&self) -> Option<&MatchOutcome> {
        self.outcome.as_ref()
    }

    /// Shutdown-send failures and reliable per-bridge ShutdownComplete errors.
    /// Earlier engine/disconnect diagnostics may describe an already reaped
    /// startup or search failure; they do not establish a cleanup failure.
    pub fn cleanup_error(&self) -> Option<&str> {
        self.cleanup_error.as_deref()
    }

    /// Immediately invalidates the game's pending search and requests shutdown
    /// of both bridges. Result/log updates are returned by the next tick.
    pub fn stop(&mut self, game: &mut GameState) {
        if self.outcome.is_none() {
            let outcome = if self.owns_game(game) {
                game.match_outcome()
                    .cloned()
                    .or_else(|| self.position_result(game))
                    .unwrap_or(MatchOutcome::Stopped)
            } else {
                MatchOutcome::Stopped
            };
            self.end(outcome);
        }
        self.save_result(game);
    }

    /// Drains each bridge once, processes events in their delivered order, then
    /// schedules at most one next turn. AnalysisBegin precedes that search's
    /// info; accepted info precedes PositionChanged and the next AnalysisBegin.
    pub fn tick(&mut self, game: &mut GameState) -> Vec<MatchUpdate> {
        if self.outcome.is_none() {
            if !self.owns_game(game) {
                self.end(MatchOutcome::Stopped);
            } else if let Some(outcome) = game.match_outcome().cloned() {
                self.end(outcome);
            } else if game.mode != GameMode::Match
                || self.active.is_some_and(|active| {
                    !game.pending.is_some_and(|pending| {
                        pending.purpose == SearchPurpose::Match && pending.ticket == active.ticket
                    })
                })
            {
                self.end(MatchOutcome::Stopped);
            }
        }
        self.save_result(game);
        for side in SIDES {
            let events = self
                .slot(side)
                .bridge
                .as_ref()
                .map(EngineBridge::drain_events)
                .unwrap_or_default();
            for event in events {
                self.event(side, event, game);
            }
        }
        if self.outcome.is_none() {
            if let Some(outcome) = self.position_result(game) {
                self.end(outcome);
            } else {
                self.advance(game);
            }
        }
        self.save_result(game);
        self.finish_retirement();
        std::mem::take(&mut self.updates)
    }

    fn slot(&self, side: Color) -> &Participant {
        &self.participants[index(side)]
    }

    fn slot_mut(&mut self, side: Color) -> &mut Participant {
        &mut self.participants[index(side)]
    }

    fn owns_game(&self, game: &GameState) -> bool {
        game.engine_control() == [true, true]
            && game.match_sessions()
                == Some([
                    self.participant(Color::Red).session,
                    self.participant(Color::Black).session,
                ])
    }

    fn save_result(&self, game: &mut GameState) {
        if self.owns_game(game) {
            if let Some(outcome) = &self.outcome {
                game.finish_match(outcome.clone());
            }
        }
    }

    fn set_phase(&mut self, phase: MatchPhase) {
        if self.phase != phase {
            self.phase = phase;
            self.updates.push(MatchUpdate::PhaseChanged(phase));
        }
    }

    fn log(&mut self, side: Color, direction: Option<LogDir>, text: String) {
        self.updates.push(MatchUpdate::Log {
            side,
            direction,
            text,
        });
    }

    fn cleanup_failed(&mut self, side: Color, reason: String) {
        let reason = format!("{}：{reason}", color_name(side));
        if !self.cleanup_errors.contains(&reason) {
            self.cleanup_errors.push(reason);
            self.cleanup_error = Some(self.cleanup_errors.join("\n"));
        }
    }

    fn fail(&mut self, side: Color, reason: String) {
        self.log(side, None, reason.clone());
        let outcome = if self.phase == MatchPhase::Starting {
            MatchOutcome::StartupFailure {
                side: Some(side),
                reason,
            }
        } else {
            MatchOutcome::EngineFailure { side, reason }
        };
        self.end(outcome);
    }

    fn end(&mut self, outcome: MatchOutcome) {
        if self.outcome.is_some() {
            return;
        }
        self.outcome = Some(outcome.clone());
        self.active = None;
        self.updates.push(MatchUpdate::Ended(outcome));
        self.set_phase(MatchPhase::Retiring);
        for side in SIDES {
            if let Some(bridge) = &self.slot(side).bridge {
                if let Err(error) = bridge.send(BridgeCommand::Shutdown) {
                    self.cleanup_failed(side, error);
                }
            }
        }
    }

    fn finish_retirement(&mut self) {
        if self.phase == MatchPhase::Retiring
            && self
                .participants
                .iter()
                .all(|slot| slot.snapshot.shutdown_complete)
        {
            self.set_phase(MatchPhase::Finished);
            self.updates.push(MatchUpdate::ShutdownComplete {
                error: self.cleanup_error.clone(),
            });
        }
    }

    fn position_result(&self, game: &GameState) -> Option<MatchOutcome> {
        // Rule adjudication takes priority when the final allowed move also
        // mates, stalemates, repeats, or reaches the sixty-move rule.
        let outcome = game.position.outcome();
        if outcome != GameOutcome::Ongoing {
            Some(MatchOutcome::Rules(outcome))
        } else if self.generated_plies >= self.max_plies {
            Some(MatchOutcome::PlyLimit)
        } else {
            None
        }
    }

    fn advance(&mut self, game: &mut GameState) {
        if self.phase == MatchPhase::Starting {
            if !self.participants.iter().all(|slot| slot.snapshot.ready) {
                return;
            }
            // Both NewGame commands are enqueued before ANY Search. Each
            // bridge serializes its own readiness barrier ahead of its Search.
            for side in SIDES {
                let session = self.participant(side).session;
                if let Err(reason) = self.slot(side).send(BridgeCommand::NewGame { session }) {
                    self.fail(side, reason);
                    return;
                }
                self.slot_mut(side).new_game_queued = true;
            }
            self.set_phase(MatchPhase::Playing);
        }
        if self.phase != MatchPhase::Playing || self.active.is_some() {
            return;
        }
        if !self.participants.iter().all(|slot| slot.new_game_queued) {
            return;
        }
        let side = game.position.side_to_move();
        let session = self.participant(side).session;
        let Some((ticket, request)) = game.prepare_match_search(side, session, self.move_time_ms)
        else {
            self.end(MatchOutcome::Stopped);
            return;
        };
        match self.slot(side).send(BridgeCommand::Search {
            ticket,
            request,
            multipv: 1,
        }) {
            Ok(()) => {
                self.active = Some(ActiveSearch { side, ticket });
                self.updates
                    .push(MatchUpdate::AnalysisBegin(game.position.clone()));
            }
            Err(reason) => {
                game.fail_search(ticket);
                self.fail(side, reason);
            }
        }
    }

    fn accepts_result(
        &self,
        side: Color,
        generation: u64,
        latest: Option<u64>,
        game: &GameState,
    ) -> bool {
        self.phase == MatchPhase::Playing
            && self.outcome.is_none()
            && self.active.is_some_and(|active| {
                active.side == side
                    && active.ticket.session == self.participant(side).session
                    && game.pending.is_some_and(|pending| {
                        pending.ticket == active.ticket && pending.purpose == SearchPurpose::Match
                    })
                    && latest.is_some_and(|latest| {
                        game.accepts_generation(active.ticket.session, generation, latest)
                    })
            })
    }

    fn acknowledge(
        &mut self,
        side: Color,
        ticket: SearchTicket,
        generation: u64,
        latest: Option<u64>,
        game: &mut GameState,
    ) -> bool {
        self.phase == MatchPhase::Playing
            && self.outcome.is_none()
            && ticket.session == self.participant(side).session
            && self.active == Some(ActiveSearch { side, ticket })
            && latest == Some(generation)
            && game.acknowledge_search(ticket, generation)
    }

    fn event(&mut self, side: Color, event: BridgeEvent, game: &mut GameState) {
        let expected_session = self.participant(side).session;
        match event {
            BridgeEvent::ShutdownComplete { error } => {
                if self.participant(side).shutdown_complete {
                    return;
                }
                let reason = error
                    .clone()
                    .unwrap_or_else(|| "engine bridge shut down unexpectedly".into());
                if let Some(error) = error {
                    self.cleanup_failed(side, error);
                }
                let slot = self.slot_mut(side);
                slot.snapshot.shutdown_complete = true;
                slot.snapshot.ready = false;
                slot.bridge = None;
                slot.handle = None;
                if self.outcome.is_none() {
                    self.fail(side, reason);
                }
            }
            BridgeEvent::Connected {
                session,
                handle,
                process_id,
            } if session == expected_session => {
                let slot = self.slot_mut(side);
                slot.snapshot.process_id = Some(process_id);
                slot.handle = Some(handle);
                self.log(side, None, format!("引擎进程已启动 · PID {process_id}"));
            }
            BridgeEvent::SearchAccepted { ticket, generation }
                if ticket.session == expected_session =>
            {
                let latest = self
                    .slot(side)
                    .handle
                    .as_ref()
                    .map(EngineHandle::latest_generation);
                self.acknowledge(side, ticket, generation, latest, game);
            }
            BridgeEvent::Engine { session, event } if session == expected_session => {
                let latest = self
                    .slot(side)
                    .handle
                    .as_ref()
                    .map(EngineHandle::latest_generation);
                self.engine_event(side, event, latest, game);
            }
            BridgeEvent::CommandFailed {
                session,
                ticket,
                error,
            } if session == expected_session => {
                if self.outcome.is_some() {
                    // Shutdown rejects queued commands as expected. Only
                    // reliable ShutdownComplete errors describe final cleanup.
                    self.log(side, None, error);
                } else if ticket.is_none()
                    || ticket.is_some_and(|ticket| {
                        self.active == Some(ActiveSearch { side, ticket })
                            && game.fail_search(ticket)
                    })
                {
                    self.fail(side, error);
                }
            }
            BridgeEvent::Disconnected { session, error } if session == expected_session => {
                let slot = self.slot_mut(side);
                slot.snapshot.ready = false;
                slot.handle = None;
                if self.outcome.is_none() {
                    self.fail(
                        side,
                        error.unwrap_or_else(|| "engine disconnected unexpectedly".into()),
                    );
                } else if let Some(error) = error {
                    self.log(side, None, error);
                }
                // Disconnected.error can be an earlier engine failure after
                // successful process reaping. Only reliable ShutdownComplete
                // establishes this bridge's final cleanup result.
            }
            _ => {}
        }
        self.save_result(game);
    }

    fn engine_event(
        &mut self,
        side: Color,
        event: EngineEvent,
        latest: Option<u64>,
        game: &mut GameState,
    ) {
        match event {
            EngineEvent::RawLog { direction, line } => self.log(side, Some(direction), line),
            EngineEvent::StateChanged(state) => self.slot_mut(side).snapshot.state = Some(state),
            EngineEvent::Ready { protocol, name, .. } => {
                let participant = &mut self.slot_mut(side).snapshot;
                participant.name = Some(name);
                participant.protocol = Some(protocol);
                if self.outcome.is_none() {
                    self.slot_mut(side).snapshot.ready = true;
                }
            }
            EngineEvent::SearchInfo { generation, info } => {
                if info.multipv == 1 && self.accepts_result(side, generation, latest, game) {
                    self.updates.push(MatchUpdate::AnalysisInfo(info));
                }
            }
            EngineEvent::BestMove {
                generation, best, ..
            } => {
                if !self.accepts_result(side, generation, latest, game) {
                    return;
                }
                let session = self.participant(side).session;
                match game.accept_match_move(
                    side,
                    session,
                    generation,
                    latest.expect("accepted result has a current engine handle"),
                    best.as_deref(),
                ) {
                    Ok(true) => {
                        let feedback = game
                            .take_move_feedback()
                            .expect("an accepted match move produces feedback");
                        self.generated_plies += 1;
                        self.active = None;
                        self.updates.push(MatchUpdate::PositionChanged(feedback));
                        if let Some(outcome) = self.position_result(game) {
                            self.end(outcome);
                        }
                    }
                    Ok(false) => {}
                    Err(reason) => self.fail(side, reason),
                }
            }
            EngineEvent::Error(reason) => {
                if self.outcome.is_some() {
                    self.log(side, None, reason);
                } else {
                    self.fail(side, reason);
                }
            }
            EngineEvent::Terminated(code) => {
                self.slot_mut(side).snapshot.ready = false;
                if self.outcome.is_none() {
                    self.fail(side, format!("engine terminated unexpectedly: {code:?}"));
                }
            }
        }
        self.save_result(game);
    }
}

const SIDES: [Color; 2] = [Color::Red, Color::Black];

fn index(side: Color) -> usize {
    match side {
        Color::Red => 0,
        Color::Black => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use xiangqi_core::{DrawReason, WinReason, STARTPOS_FEN};
    use xiangqi_engine::{Score, SearchLimits};

    fn config(max_plies: usize) -> MatchConfig {
        let mut red = EngineConfig::new("same-engine", "engine with spaces.exe");
        red.name = "红方配置".into();
        red.protocol = ProtocolKind::Uci;
        red.working_dir = Some("working directory".into());
        red.args = vec!["--variant=xiangqi".into(), "two words".into()];
        red.options.insert("Threads".into(), "2".into());
        red.options.insert("Hash".into(), "64".into());
        red.options.insert("EvalFile".into(), "weights.nnue".into());
        red.options.insert("MultiPV".into(), "3".into());
        let mut black = red.clone();
        black.name = "黑方配置".into();
        black.protocol = ProtocolKind::Ucci;
        black.options.insert("Hash".into(), "32".into());
        MatchConfig {
            red,
            black,
            move_time_ms: 150,
            max_plies,
        }
    }

    // No threads or processes are created by these unit tests. Inject events
    // through the same coordinator paths used after a real bridge drains them.
    fn fixture(max_plies: usize) -> (MatchGame, GameState) {
        let mut coordinator = MatchGame::new(config(max_plies), [11, 22]);
        for side in SIDES {
            let slot = coordinator.slot_mut(side);
            slot.snapshot.ready = true;
            slot.snapshot.shutdown_complete = false;
            slot.new_game_queued = true;
        }
        coordinator.set_phase(MatchPhase::Playing);
        coordinator.updates.clear();
        let mut game = GameState::default();
        assert!(game.start_match([11, 22]));
        (coordinator, game)
    }

    fn arm(coordinator: &mut MatchGame, game: &mut GameState, generation: u64) -> SearchTicket {
        let side = game.position.side_to_move();
        let session = coordinator.participant(side).session;
        let (ticket, request) = game.prepare_match_search(side, session, 150).unwrap();
        assert_eq!(request.limits, SearchLimits::MoveTimeMs(150));
        let mut position = Position::from_fen(&request.fen).unwrap();
        for text in request.moves {
            position.make_move(text.parse().unwrap()).unwrap();
        }
        assert_eq!(position, game.position);
        coordinator.active = Some(ActiveSearch { side, ticket });
        coordinator
            .updates
            .push(MatchUpdate::AnalysisBegin(game.position.clone()));
        assert!(coordinator.acknowledge(side, ticket, generation, Some(generation), game));
        ticket
    }

    fn best(
        coordinator: &mut MatchGame,
        game: &mut GameState,
        generation: u64,
        text: Option<&str>,
    ) {
        coordinator.engine_event(
            game.position.side_to_move(),
            EngineEvent::BestMove {
                generation,
                best: text.map(str::to_owned),
                ponder: None,
            },
            Some(generation),
            game,
        );
    }

    fn complete(
        coordinator: &mut MatchGame,
        game: &mut GameState,
        side: Color,
        error: Option<&str>,
    ) {
        coordinator.event(
            side,
            BridgeEvent::ShutdownComplete {
                error: error.map(str::to_owned),
            },
            game,
        );
    }

    #[test]
    fn participant_snapshots_keep_full_independent_configs_even_for_the_same_catalog_id() {
        let supplied = config(100);
        let coordinator = MatchGame::new(supplied.clone(), [31, 32]);
        for (side, expected) in [(Color::Red, supplied.red), (Color::Black, supplied.black)] {
            let participant = coordinator.participant(side);
            let actual = &participant.config;
            assert_eq!(actual.id, expected.id);
            assert_eq!(actual.name, expected.name);
            assert_eq!(actual.executable, expected.executable);
            assert_eq!(actual.protocol, expected.protocol);
            assert_eq!(actual.working_dir, expected.working_dir);
            assert_eq!(actual.args, expected.args);
            assert_eq!(actual.options, expected.options);
            assert_eq!(actual.options["MultiPV"], "3"); // Search override does not edit the snapshot.
        }
        assert_eq!(coordinator.participant(Color::Red).session, 31);
        assert_eq!(coordinator.participant(Color::Black).session, 32);
        assert_eq!(
            coordinator.participant(Color::Red).config.options["Hash"],
            "64"
        );
        assert_eq!(
            coordinator.participant(Color::Black).config.options["Hash"],
            "32"
        );
    }

    #[test]
    fn invalid_launch_settings_return_before_creating_workers() {
        let wake: WakeCallback = Arc::new(|| {});
        assert!(MatchGame::start(config(100), [1, 1], wake.clone()).is_err());
        assert!(MatchGame::start(config(0), [1, 2], wake.clone()).is_err());
        let mut zero_time = config(100);
        zero_time.move_time_ms = 0;
        assert!(MatchGame::start(zero_time, [1, 2], wake.clone()).is_err());
        let mut malformed = config(100);
        malformed.black.args.push("bad\nargument".into());
        assert!(MatchGame::start(malformed, [1, 2], wake.clone()).is_err());
        for settings in [
            ManagerSettings {
                search_timeout: Some(Duration::ZERO),
                ..ManagerSettings::default()
            },
            ManagerSettings {
                quit_timeout: Duration::ZERO,
                ..ManagerSettings::default()
            },
            ManagerSettings {
                command_capacity: 0,
                ..ManagerSettings::default()
            },
        ] {
            assert!(
                MatchGame::start_with_settings(config(100), [1, 2], wake.clone(), settings)
                    .is_err()
            );
        }
    }

    #[test]
    fn analysis_updates_are_ordered_and_only_current_role_results_can_commit() {
        let (mut coordinator, mut game) = fixture(100);
        let first = arm(&mut coordinator, &mut game, 17);
        assert!(!coordinator.acknowledge(Color::Black, first, 17, Some(17), &mut game));
        assert!(!coordinator.acknowledge(Color::Red, first, 18, Some(18), &mut game));
        assert!(!coordinator.acknowledge(Color::Red, first, 17, Some(18), &mut game));
        for (side, generation, latest, multipv) in [
            (Color::Black, 17, Some(17), 1),
            (Color::Red, 16, Some(17), 1),
            (Color::Red, 17, Some(18), 1),
            (Color::Red, 17, None, 1),
            (Color::Red, 17, Some(17), 2),
        ] {
            coordinator.engine_event(
                side,
                EngineEvent::SearchInfo {
                    generation,
                    info: SearchInfo {
                        multipv,
                        score: Some(Score::Cp(25)),
                        ..SearchInfo::default()
                    },
                },
                latest,
                &mut game,
            );
        }
        assert_eq!(coordinator.updates.len(), 1);
        for (side, generation, latest) in [
            (Color::Black, 17, Some(17)),
            (Color::Red, 16, Some(17)),
            (Color::Red, 17, Some(18)),
            (Color::Red, 17, None),
        ] {
            coordinator.engine_event(
                side,
                EngineEvent::BestMove {
                    generation,
                    best: Some("h2e2".into()),
                    ponder: None,
                },
                latest,
                &mut game,
            );
            assert!(game.history().is_empty());
            assert_eq!(game.take_move_feedback(), None);
        }
        coordinator.engine_event(
            Color::Red,
            EngineEvent::SearchInfo {
                generation: 17,
                info: SearchInfo {
                    score: Some(Score::Cp(25)),
                    ..SearchInfo::default()
                },
            },
            Some(17),
            &mut game,
        );
        best(&mut coordinator, &mut game, 17, Some("h2e2"));
        assert_eq!(game.cursor(), 1);
        let second = arm(&mut coordinator, &mut game, 17); // Generations are local to each engine.
        assert_ne!(first, second);
        coordinator.engine_event(
            Color::Red,
            EngineEvent::BestMove {
                generation: 17,
                best: Some("h7e7".into()),
                ponder: None,
            },
            Some(17),
            &mut game,
        );
        assert_eq!(game.cursor(), 1);
        assert_eq!(game.pending.unwrap().ticket, second);
        best(&mut coordinator, &mut game, 17, Some("h7e7"));
        assert_eq!(game.cursor(), 2);
        assert!(matches!(coordinator.updates.as_slice(), [
            MatchUpdate::AnalysisBegin(red),
            MatchUpdate::AnalysisInfo(_),
            MatchUpdate::PositionChanged(..),
            MatchUpdate::AnalysisBegin(black),
            MatchUpdate::PositionChanged(..),
        ] if red.side_to_move() == Color::Red && black.side_to_move() == Color::Black));
    }

    #[test]
    fn buffered_move_feedback_survives_later_moves_and_operational_endings() {
        for max_plies in [3, 100] {
            let (mut coordinator, mut game) = fixture(max_plies);
            game.position = Position::from_fen("5k3/4Rp3/9/9/9/9/9/9/9/3K5 w - - 0 1").unwrap();
            for (ply, text) in ["e8f8", "f9e9", "f8f7"].into_iter().enumerate() {
                let generation = ply as u64 + 1;
                arm(&mut coordinator, &mut game, generation);
                best(&mut coordinator, &mut game, generation, Some(text));
                assert_eq!(game.take_move_feedback(), None);
            }
            coordinator.stop(&mut game);
            let expected = if max_plies == 3 {
                MatchOutcome::PlyLimit
            } else {
                MatchOutcome::Stopped
            };
            assert_eq!(coordinator.outcome(), Some(&expected));
            assert_eq!(game.position.outcome(), GameOutcome::Ongoing);
            assert!(!game.position.is_in_check(game.position.side_to_move()));
            // Review and late duplicate output cannot alter already buffered facts.
            assert!(game.navigate(0));
            best(&mut coordinator, &mut game, 1, Some("e8f8"));
            coordinator.stop(&mut game);
            assert_eq!(game.take_move_feedback(), None);
            let updates = coordinator.tick(&mut game);
            let feedback: Vec<_> = updates
                .iter()
                .filter_map(|update| match update {
                    MatchUpdate::PositionChanged(feedback) => Some(*feedback),
                    _ => None,
                })
                .collect();
            assert_eq!(
                feedback,
                [
                    MoveFeedback {
                        captured: true,
                        gives_check: true,
                        outcome: GameOutcome::Ongoing,
                    },
                    MoveFeedback {
                        captured: false,
                        gives_check: false,
                        outcome: GameOutcome::Ongoing,
                    },
                    MoveFeedback {
                        captured: false,
                        gives_check: false,
                        outcome: GameOutcome::Ongoing,
                    },
                ]
            );
            let endings: Vec<_> = updates
                .iter()
                .filter_map(|update| match update {
                    MatchUpdate::Ended(outcome) => Some(outcome),
                    _ => None,
                })
                .collect();
            assert_eq!(endings, [&expected]);
            assert!(coordinator.tick(&mut game).is_empty());
        }
    }

    #[test]
    fn canceled_request_and_other_session_events_cannot_steal_the_current_turn() {
        let (mut coordinator, mut game) = fixture(100);
        let first = arm(&mut coordinator, &mut game, 15);
        game.cancel_search();
        let replacement = arm(&mut coordinator, &mut game, 18);
        assert_eq!(first.revision, replacement.revision);
        assert_ne!(first.request, replacement.request);
        assert!(!coordinator.acknowledge(Color::Red, first, 15, Some(15), &mut game));
        coordinator.event(
            Color::Red,
            BridgeEvent::CommandFailed {
                session: 11,
                ticket: Some(first),
                error: "obsolete request".into(),
            },
            &mut game,
        );
        coordinator.event(
            Color::Red,
            BridgeEvent::CommandFailed {
                session: 22,
                ticket: None,
                error: "other session".into(),
            },
            &mut game,
        );
        coordinator.event(
            Color::Red,
            BridgeEvent::Disconnected {
                session: 22,
                error: Some("other session".into()),
            },
            &mut game,
        );
        coordinator.event(
            Color::Red,
            BridgeEvent::Engine {
                session: 22,
                event: EngineEvent::Error("other session".into()),
            },
            &mut game,
        );
        assert!(coordinator.outcome().is_none());
        assert!(coordinator.cleanup_error().is_none());
        assert_eq!(game.pending.unwrap().ticket, replacement);
        assert!(game.navigate(0));
        assert!(!coordinator.accepts_result(Color::Red, 18, Some(18), &game));
        let updates = coordinator.tick(&mut game);
        assert_eq!(coordinator.outcome(), Some(&MatchOutcome::Stopped));
        assert_eq!(game.match_outcome(), None);
        assert_eq!(game.engine_control(), [false, false]);
        assert_eq!(game.cursor(), 0);
        assert!(updates
            .iter()
            .any(|event| matches!(event, MatchUpdate::Ended(MatchOutcome::Stopped))));
    }

    #[test]
    fn illegal_missing_and_malformed_moves_latch_failure_without_board_changes() {
        for text in [None, Some("0000"), Some("a0b1")] {
            let (mut coordinator, mut game) = fixture(100);
            arm(&mut coordinator, &mut game, 19);
            let before = game.position.clone();
            best(&mut coordinator, &mut game, 19, text);
            let result = coordinator.outcome().cloned().unwrap();
            assert!(matches!(
                &result,
                MatchOutcome::EngineFailure {
                    side: Color::Red,
                    ..
                }
            ));
            assert_eq!(game.match_outcome(), Some(&result));
            assert_eq!(game.position, before);
            assert!(game.history().is_empty());
            assert!(game.pending.is_none());
            assert_eq!(game.take_move_feedback(), None);
            assert!(!coordinator
                .updates
                .iter()
                .any(|update| matches!(update, MatchUpdate::PositionChanged(..))));
            coordinator.stop(&mut game);
            coordinator.engine_event(
                Color::Black,
                EngineEvent::Error("later failure".into()),
                None,
                &mut game,
            );
            assert_eq!(coordinator.outcome(), Some(&result));
            assert_eq!(game.match_outcome(), Some(&result));
            assert_eq!(
                coordinator
                    .updates
                    .iter()
                    .filter(|event| matches!(event, MatchUpdate::Ended(_)))
                    .count(),
                1
            );
            assert!(game.navigate(0));
            assert!(game.return_to_mainline());
            assert_eq!(game.match_outcome(), Some(&result));
            assert_eq!(coordinator.phase(), MatchPhase::Retiring);
            assert_eq!(game.engine_control(), [false, false]);
            assert!(game.can_move());
            game.play_user("h2e2".parse().unwrap()).unwrap();
            let continued = game.position.clone();
            coordinator.tick(&mut game);
            coordinator.stop(&mut game);
            assert_eq!(game.position, continued);
            assert_eq!(game.cursor(), 1);
            assert_eq!(game.match_outcome(), Some(&result));
        }
    }

    #[test]
    fn terminal_rules_take_priority_over_the_ply_limit() {
        for (fen, text, captured, gives_check, expected) in [
            (
                "4k4/3P1R3/3R5/9/9/4P4/9/9/9/4K4 w - - 0 1",
                "d7e7",
                false,
                true,
                MatchOutcome::Rules(GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Checkmate,
                }),
            ),
            (
                "4k4/3P1R3/3Rp4/9/9/4P4/9/9/9/4K4 w - - 0 1",
                "d7e7",
                true,
                true,
                MatchOutcome::Rules(GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Checkmate,
                }),
            ),
            (
                "3k5/9/9/9/9/9/P8/9/9/4K4 w - - 119 40",
                "a3a4",
                false,
                false,
                MatchOutcome::Rules(GameOutcome::Draw(DrawReason::SixtyMoveRule)),
            ),
            (STARTPOS_FEN, "h2e2", false, false, MatchOutcome::PlyLimit),
        ] {
            let (mut coordinator, mut game) = fixture(1);
            game.position = Position::from_fen(fen).unwrap();
            arm(&mut coordinator, &mut game, 23);
            best(&mut coordinator, &mut game, 23, Some(text));
            assert_eq!(coordinator.outcome(), Some(&expected));
            assert_eq!(game.match_outcome(), Some(&expected));
            assert_eq!(game.cursor(), 1);
            assert!(game.pending.is_none());
            assert_eq!(game.take_move_feedback(), None);
            let end = coordinator
                .updates
                .iter()
                .position(|update| matches!(update, MatchUpdate::Ended(_)))
                .unwrap();
            let expected_feedback = MoveFeedback {
                captured,
                gives_check,
                outcome: match &expected {
                    MatchOutcome::Rules(outcome) => *outcome,
                    _ => GameOutcome::Ongoing,
                },
            };
            assert!(matches!(
                coordinator.updates[end - 1],
                MatchUpdate::PositionChanged(feedback) if feedback == expected_feedback
            ));
            best(&mut coordinator, &mut game, 23, Some(text));
            coordinator.stop(&mut game);
            assert_eq!(coordinator.outcome(), Some(&expected));
            assert_eq!(
                coordinator
                    .updates
                    .iter()
                    .filter(|update| matches!(update, MatchUpdate::PositionChanged(..)))
                    .count(),
                1
            );
            assert_eq!(
                coordinator
                    .updates
                    .iter()
                    .filter(|update| matches!(update, MatchUpdate::Ended(_)))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn repetition_from_full_match_history_beats_the_cap_and_survives_review() {
        let (mut coordinator, mut game) = fixture(8);
        game.position = Position::from_fen("5k3/8r/9/9/9/9/9/9/R8/3K5 w - - 0 1").unwrap();
        for (ply, text) in ["a1a2", "i8i7", "a2a1", "i7i8"]
            .into_iter()
            .cycle()
            .take(8)
            .enumerate()
        {
            let generation = ply as u64 + 1;
            arm(&mut coordinator, &mut game, generation);
            best(&mut coordinator, &mut game, generation, Some(text));
            assert_eq!(game.take_move_feedback(), None);
        }
        let outcome = GameOutcome::Draw(DrawReason::ThreefoldRepetition);
        let expected = MatchOutcome::Rules(outcome);
        assert_eq!(coordinator.outcome(), Some(&expected));
        assert_eq!(game.match_outcome(), Some(&expected));
        assert_eq!(game.position.history_hashes().len(), 9);
        let tip = game.position.clone();
        assert!(game.navigate(0));
        assert_eq!(game.match_outcome(), Some(&expected));
        // Drain all eight moves after the visible position has changed again.
        let updates = coordinator.tick(&mut game);
        let feedback: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                MatchUpdate::PositionChanged(feedback) => Some(*feedback),
                _ => None,
            })
            .collect();
        assert_eq!(feedback.len(), 8);
        for (ply, feedback) in feedback.iter().enumerate() {
            assert_eq!(
                *feedback,
                MoveFeedback {
                    captured: false,
                    gives_check: false,
                    outcome: if ply == 7 {
                        outcome
                    } else {
                        GameOutcome::Ongoing
                    },
                }
            );
        }
        let end = updates
            .iter()
            .position(|update| matches!(update, MatchUpdate::Ended(_)))
            .unwrap();
        assert!(
            matches!(updates[end - 1], MatchUpdate::PositionChanged(feedback)
            if feedback.outcome == outcome)
        );
        assert_eq!(
            updates
                .iter()
                .filter(|update| matches!(update, MatchUpdate::Ended(_)))
                .count(),
            1
        );
        assert!(game.return_to_mainline());
        assert_eq!(game.take_move_feedback(), None);
        assert_eq!(game.position, tip);
        assert_eq!(game.match_outcome(), Some(&expected));
        best(&mut coordinator, &mut game, 8, Some("i7i8"));
        coordinator.stop(&mut game);
        assert!(coordinator.tick(&mut game).is_empty());
    }

    #[test]
    fn cap_counts_only_successful_plies_from_attached_history_or_variation() {
        for variation in [false, true] {
            let (mut coordinator, mut game) = fixture(2);
            game.set_engine_control([false, false]);
            let mut positions = vec![game.position.clone()];
            for text in ["h2e2", "h7e7", "h0g2", "h9g7", "a3a4", "a6a5"] {
                game.play_user(text.parse().unwrap()).unwrap();
                positions.push(game.position.clone());
            }
            let mainline = game.history().to_vec();
            assert!(game.navigate(3));
            let moves = if variation {
                game.play_user("b9c7".parse().unwrap()).unwrap();
                ["c3c4", "h9g7"]
            } else {
                ["b9c7", "c3c4"]
            };
            let attached = game.position.clone();
            let prefix = game.history().to_vec();
            let cursor = game.cursor();
            assert!(game.start_match([11, 22]));
            assert_eq!(game.position, attached);
            assert_eq!(game.history(), prefix);
            assert_eq!(coordinator.position_result(&game), None);
            for (index, text) in moves.into_iter().enumerate() {
                let generation = 50 + index as u64;
                arm(&mut coordinator, &mut game, generation);
                best(&mut coordinator, &mut game, generation, Some(text));
                assert_eq!(coordinator.generated_plies, index + 1);
                assert_eq!(game.cursor(), cursor + index + 1);
                if index == 0 {
                    assert_eq!(coordinator.outcome(), None);
                }
            }
            assert_eq!(coordinator.outcome(), Some(&MatchOutcome::PlyLimit));
            assert_eq!(game.match_outcome(), Some(&MatchOutcome::PlyLimit));
            assert_eq!(game.engine_control(), [false, false]);
            assert!(game.in_variation());
            assert!(game.can_move());
            assert!(!game.status_text().contains("主线结果"));
            assert!(game.return_to_mainline());
            assert_eq!(game.history(), mainline);
            assert_eq!(&game.position, positions.last().unwrap());
        }
    }

    #[test]
    fn attached_repetition_prefix_survives_switches_and_adjudicates_this_run() {
        let (mut coordinator, mut game) = fixture(4);
        game.set_engine_control([false, false]);
        let cycle = ["b0c2", "b9c7", "c2b0", "c7b9"];
        for text in cycle {
            game.play_user(text.parse().unwrap()).unwrap();
        }
        let prefix = game.position.clone();
        game.set_engine_control([true, false]);
        game.set_engine_control([false, true]);
        assert_eq!(game.position, prefix);
        assert!(game.start_match([11, 22]));
        assert_eq!(game.position, prefix);
        for (index, text) in cycle.into_iter().enumerate() {
            let generation = 60 + index as u64;
            arm(&mut coordinator, &mut game, generation);
            best(&mut coordinator, &mut game, generation, Some(text));
        }
        let expected = MatchOutcome::Rules(GameOutcome::Draw(DrawReason::ThreefoldRepetition));
        assert_eq!(coordinator.generated_plies, 4);
        assert_eq!(coordinator.outcome(), Some(&expected));
        assert_eq!(game.match_outcome(), Some(&expected));
        assert_eq!(game.position.history_hashes().len(), 9);
        assert!(!game.can_move());
        let terminal = game.position.clone();
        assert!(game.navigate(4));
        assert_eq!(game.position, prefix);
        assert!(game.return_to_mainline());
        assert_eq!(game.position, terminal);
    }

    #[test]
    fn attached_edited_black_root_preserves_counters_and_terminal_root_never_searches() {
        let (mut coordinator, mut game) = fixture(1);
        let root = Position::from_fen(&STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23")).unwrap();
        game.replace_position(root.clone()).unwrap();
        assert!(game.start_match([11, 22]));
        assert_eq!(game.position, root);
        arm(&mut coordinator, &mut game, 77);
        assert_eq!(coordinator.active.unwrap().side, Color::Black);
        best(&mut coordinator, &mut game, 77, Some("h7e7"));
        assert_eq!(game.history()[0].mover, Color::Black);
        assert_eq!(game.history()[0].fullmove_number, 23);
        assert_eq!(coordinator.generated_plies, 1);
        assert_eq!(coordinator.outcome(), Some(&MatchOutcome::PlyLimit));
        assert!(game.navigate(0));
        assert_eq!(game.position, root);

        let (mut coordinator, mut game) = fixture(1);
        game.replace_position(Position::from_fen(&STARTPOS_FEN.replace("0 1", "120 23")).unwrap())
            .unwrap();
        let terminal = game.position.clone();
        assert!(game.start_match([11, 22]));
        let updates = coordinator.tick(&mut game);
        assert_eq!(coordinator.generated_plies, 0);
        assert_eq!(game.position, terminal);
        assert_eq!(
            coordinator.outcome(),
            Some(&MatchOutcome::Rules(GameOutcome::Draw(
                DrawReason::SixtyMoveRule
            )))
        );
        assert!(!updates.iter().any(|update| matches!(
            update,
            MatchUpdate::AnalysisBegin(_) | MatchUpdate::PositionChanged(..)
        )));
        assert!(!game.can_move());
    }

    #[test]
    fn detach_retires_old_run_without_touching_manual_analysis_single_or_replacement_match() {
        for control in [[false, false], [true, false], [false, true], [true, true]] {
            let (mut coordinator, mut game) = fixture(100);
            let old = arm(&mut coordinator, &mut game, 31);
            game.detach_match();
            assert_eq!(game.engine_control(), [true, true]);
            game.set_engine_control(control);
            let next = match control {
                [false, false] => Some(game.prepare_analysis(99).unwrap().0),
                [true, false] => Some(game.prepare_search(99, 150).unwrap().0),
                [true, true] => {
                    assert!(game.start_match([99, 100]));
                    Some(game.prepare_match_search(Color::Red, 99, 150).unwrap().0)
                }
                _ => None,
            };
            if let Some(next) = next {
                assert!(game.acknowledge_search(next, 5));
            }
            let position = game.position.clone();
            let revision = game.revision();
            let pending = game.pending;
            let sessions = game.match_sessions();
            coordinator.tick(&mut game);
            assert_eq!(coordinator.outcome(), Some(&MatchOutcome::Stopped));
            assert!(!coordinator.acknowledge(Color::Red, old, 31, Some(31), &mut game));
            coordinator.engine_event(
                Color::Red,
                EngineEvent::BestMove {
                    generation: 31,
                    best: Some("h2e2".into()),
                    ponder: None,
                },
                Some(31),
                &mut game,
            );
            coordinator.event(
                Color::Red,
                BridgeEvent::CommandFailed {
                    session: 11,
                    ticket: Some(old),
                    error: "late failure".into(),
                },
                &mut game,
            );
            coordinator.stop(&mut game);
            complete(&mut coordinator, &mut game, Color::Red, Some("red cleanup"));
            complete(
                &mut coordinator,
                &mut game,
                Color::Black,
                Some("black cleanup"),
            );
            let updates = coordinator.tick(&mut game);
            assert!(!coordinator.busy());
            assert!(updates
                .iter()
                .any(|update| matches!(update, MatchUpdate::ShutdownComplete { error: Some(_) })));
            assert_eq!(game.position, position);
            assert!(game.history().is_empty());
            assert_eq!(game.revision(), revision);
            assert_eq!(game.engine_control(), control);
            assert_eq!(game.match_sessions(), sessions);
            assert_eq!(game.pending, pending);
            assert_eq!(game.match_outcome(), None);
            if let Some(next) = next {
                assert!(game.accepts_generation(next.session, 5, 5));
            }
        }
    }

    #[test]
    fn stopped_run_can_continue_manually_while_both_workers_are_retiring() {
        let (mut coordinator, mut game) = fixture(100);
        arm(&mut coordinator, &mut game, 31);
        coordinator.stop(&mut game);
        assert_eq!(game.engine_control(), [false, false]);
        assert_eq!(game.match_sessions(), None);
        assert!(game.can_move());
        game.play_user("h2e2".parse().unwrap()).unwrap();
        game.play_user("h7e7".parse().unwrap()).unwrap();
        let next = game.prepare_analysis(99).unwrap().0;
        assert!(game.acknowledge_search(next, 5));
        let position = game.position.clone();
        let revision = game.revision();
        best(&mut coordinator, &mut game, 31, Some("h0g2"));
        coordinator.stop(&mut game);
        complete(&mut coordinator, &mut game, Color::Red, None);
        complete(&mut coordinator, &mut game, Color::Black, None);
        coordinator.tick(&mut game);
        assert!(!coordinator.busy());
        assert_eq!(game.position, position);
        assert_eq!(game.revision(), revision);
        assert_eq!(game.pending.unwrap().ticket, next);
        assert_eq!(game.history().len(), 2);
        assert!(!game.in_variation());
        assert_eq!(game.match_outcome(), Some(&MatchOutcome::Stopped));
    }

    #[test]
    fn reaped_startup_and_search_failures_do_not_become_cleanup_failures() {
        for starting in [true, false] {
            for source in 0..3 {
                let (mut coordinator, mut game) = fixture(100);
                let ticket = if starting {
                    coordinator.set_phase(MatchPhase::Starting);
                    None
                } else {
                    Some(arm(&mut coordinator, &mut game, 29))
                };
                let reason = if starting {
                    "handshake failed"
                } else {
                    "search failed"
                };
                let expected = if starting {
                    MatchOutcome::StartupFailure {
                        side: Some(Color::Red),
                        reason: reason.into(),
                    }
                } else {
                    MatchOutcome::EngineFailure {
                        side: Color::Red,
                        reason: reason.into(),
                    }
                };
                let first = match source {
                    0 => BridgeEvent::CommandFailed {
                        session: 11,
                        ticket,
                        error: reason.into(),
                    },
                    1 => BridgeEvent::Engine {
                        session: 11,
                        event: EngineEvent::Error(reason.into()),
                    },
                    _ => BridgeEvent::Disconnected {
                        session: 11,
                        error: Some(reason.into()),
                    },
                };
                coordinator.event(Color::Red, first, &mut game);
                assert_eq!(coordinator.outcome(), Some(&expected));
                assert_eq!(game.match_outcome(), Some(&expected));
                // These reliable diagnostics may arrive after Ended, even
                // though the bridge has already reaped both engine processes.
                for side in SIDES {
                    let session = coordinator.participant(side).session;
                    coordinator.event(
                        side,
                        BridgeEvent::Engine {
                            session,
                            event: EngineEvent::Error("late engine diagnostic".into()),
                        },
                        &mut game,
                    );
                    coordinator.event(
                        side,
                        BridgeEvent::Disconnected {
                            session,
                            error: Some("reaped engine failure".into()),
                        },
                        &mut game,
                    );
                }
                let updates = coordinator.tick(&mut game);
                assert!(coordinator.busy());
                assert_eq!(coordinator.cleanup_error(), None);
                assert_eq!(
                    updates
                        .iter()
                        .filter(|update| matches!(update, MatchUpdate::Ended(_)))
                        .count(),
                    1
                );
                for side in SIDES {
                    for reason in ["late engine diagnostic", "reaped engine failure"] {
                        assert!(updates.iter().any(|update| matches!(update,
                            MatchUpdate::Log { side: actual_side, direction: None, text }
                                if *actual_side == side && text == reason
                        )));
                    }
                }
                complete(&mut coordinator, &mut game, Color::Black, None);
                let middle = coordinator.tick(&mut game);
                assert!(coordinator.busy());
                assert_eq!(coordinator.cleanup_error(), None);
                assert!(!middle
                    .iter()
                    .any(|update| matches!(update, MatchUpdate::ShutdownComplete { .. })));
                complete(&mut coordinator, &mut game, Color::Red, None);
                let final_updates = coordinator.tick(&mut game);
                assert!(!coordinator.busy());
                assert_eq!(coordinator.cleanup_error(), None);
                assert_eq!(coordinator.outcome(), Some(&expected));
                assert_eq!(game.match_outcome(), Some(&expected));
                assert!(matches!(
                    final_updates.as_slice(),
                    [
                        MatchUpdate::PhaseChanged(MatchPhase::Finished),
                        MatchUpdate::ShutdownComplete { error: None },
                    ]
                ));
            }
        }
    }

    #[test]
    fn cleanup_waits_for_both_shutdowns_and_aggregates_errors_in_any_order() {
        for order in [[Color::Red, Color::Black], [Color::Black, Color::Red]] {
            for errors in [
                [
                    Some("red shutdown deadline"),
                    Some("black shutdown deadline"),
                ],
                [Some("red shutdown deadline"), None],
                [None, Some("black shutdown deadline")],
            ] {
                let (mut coordinator, mut game) = fixture(100);
                arm(&mut coordinator, &mut game, 29);
                coordinator.stop(&mut game);
                assert_eq!(game.match_outcome(), Some(&MatchOutcome::Stopped));
                assert!(game.pending.is_none());
                for side in SIDES {
                    let session = coordinator.participant(side).session;
                    coordinator.event(
                        side,
                        BridgeEvent::Disconnected {
                            session,
                            error: Some("earlier engine failure".into()),
                        },
                        &mut game,
                    );
                }
                let early = coordinator.tick(&mut game);
                assert!(coordinator.busy());
                assert_eq!(coordinator.cleanup_error(), None);
                assert!(!early
                    .iter()
                    .any(|update| matches!(update, MatchUpdate::ShutdownComplete { .. })));
                complete(
                    &mut coordinator,
                    &mut game,
                    order[0],
                    errors[index(order[0])],
                );
                let middle = coordinator.tick(&mut game);
                assert!(coordinator.busy());
                assert_eq!(coordinator.phase(), MatchPhase::Retiring);
                assert!(coordinator.participant(order[0]).shutdown_complete);
                assert!(!coordinator.participant(order[1]).shutdown_complete);
                assert_eq!(
                    coordinator.cleanup_error().is_some(),
                    errors[index(order[0])].is_some()
                );
                assert!(!middle
                    .iter()
                    .any(|update| matches!(update, MatchUpdate::ShutdownComplete { .. })));
                complete(
                    &mut coordinator,
                    &mut game,
                    order[1],
                    errors[index(order[1])],
                );
                let final_updates = coordinator.tick(&mut game);
                assert!(!coordinator.busy());
                assert_eq!(coordinator.phase(), MatchPhase::Finished);
                assert_eq!(coordinator.outcome(), Some(&MatchOutcome::Stopped));
                let expected = order
                    .into_iter()
                    .filter_map(|side| {
                        errors[index(side)].map(|error| format!("{}：{error}", color_name(side)))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert_eq!(coordinator.cleanup_error(), Some(expected.as_str()));
                assert!(matches!(final_updates.as_slice(), [
                    MatchUpdate::PhaseChanged(MatchPhase::Finished),
                    MatchUpdate::ShutdownComplete { error: Some(final_error) },
                ] if final_error == &expected));
                assert!(coordinator.tick(&mut game).is_empty());
                coordinator.stop(&mut game);
                assert!(coordinator.tick(&mut game).is_empty());
            }
        }
    }

    #[test]
    fn partial_startup_failure_waits_for_the_created_peer_and_does_not_restart() {
        let mut coordinator = MatchGame::new(config(100), [11, 22]);
        coordinator.slot_mut(Color::Red).snapshot.shutdown_complete = false;
        // The black worker could not be created; red's worker still exists.
        coordinator.fail(Color::Black, "cannot create worker".into());
        let mut game = GameState::default();
        assert!(game.start_match([11, 22]));
        let result = MatchOutcome::StartupFailure {
            side: Some(Color::Black),
            reason: "cannot create worker".into(),
        };
        coordinator.tick(&mut game);
        assert!(coordinator.busy());
        assert_eq!(game.match_outcome(), Some(&result));
        assert!(game.pending.is_none());
        complete(&mut coordinator, &mut game, Color::Red, None);
        let updates = coordinator.tick(&mut game);
        assert!(!coordinator.busy());
        assert!(updates
            .iter()
            .any(|update| matches!(update, MatchUpdate::ShutdownComplete { error: None })));
        assert!(game.navigate(0));
        game.set_mode(GameMode::Match);
        assert!(coordinator.tick(&mut game).is_empty());
        assert!(game.prepare_match_search(Color::Red, 11, 150).is_none());
        assert_eq!(game.match_outcome(), Some(&result));
    }

    #[test]
    fn unexpected_worker_shutdown_is_a_failure_and_still_waits_for_the_peer() {
        let (mut coordinator, mut game) = fixture(100);
        complete(
            &mut coordinator,
            &mut game,
            Color::Red,
            Some("runtime failed"),
        );
        assert!(matches!(
            coordinator.outcome(),
            Some(MatchOutcome::EngineFailure {
                side: Color::Red,
                ..
            })
        ));
        coordinator.tick(&mut game);
        assert!(coordinator.busy());
        complete(&mut coordinator, &mut game, Color::Black, None);
        coordinator.tick(&mut game);
        assert!(!coordinator.busy());
        assert!(coordinator
            .cleanup_error()
            .unwrap()
            .contains("runtime failed"));
    }

    #[test]
    fn late_match_events_do_not_cancel_a_replacement_game_search() {
        let (mut coordinator, mut game) = fixture(100);
        arm(&mut coordinator, &mut game, 31);
        game.new_game(Color::Black);
        let next = game.prepare_search(99, 150).unwrap().0;
        assert!(game.acknowledge_search(next, 5));
        coordinator.tick(&mut game);
        assert_eq!(coordinator.outcome(), Some(&MatchOutcome::Stopped));
        assert_eq!(game.match_outcome(), None);
        assert_eq!(game.pending.unwrap().ticket, next);
        coordinator.engine_event(
            Color::Red,
            EngineEvent::BestMove {
                generation: 31,
                best: Some("h2e2".into()),
                ponder: None,
            },
            Some(31),
            &mut game,
        );
        coordinator.stop(&mut game);
        assert_eq!(game.position, Position::startpos());
        assert_eq!(game.pending.unwrap().ticket, next);
        assert!(game.accept_engine_move(99, 5, 5, Some("h2e2")).unwrap());
    }

    #[test]
    fn participant_metadata_and_side_tagged_logs_remain_available_during_retirement() {
        let (mut coordinator, mut game) = fixture(100);
        coordinator.engine_event(
            Color::Black,
            EngineEvent::Ready {
                protocol: ProtocolKind::Ucci,
                name: "Actual UCCI engine".into(),
                author: "author".into(),
                options: Vec::new(),
            },
            None,
            &mut game,
        );
        coordinator.stop(&mut game);
        coordinator.engine_event(
            Color::Black,
            EngineEvent::RawLog {
                direction: LogDir::Stderr,
                line: "closing black".into(),
            },
            None,
            &mut game,
        );
        coordinator.engine_event(
            Color::Red,
            EngineEvent::RawLog {
                direction: LogDir::Sent,
                line: "quit".into(),
            },
            None,
            &mut game,
        );
        assert_eq!(
            coordinator.participant(Color::Black).name.as_deref(),
            Some("Actual UCCI engine")
        );
        assert_eq!(
            coordinator.participant(Color::Black).protocol,
            Some(ProtocolKind::Ucci)
        );
        assert!(coordinator
            .updates
            .iter()
            .any(|update| matches!(update, MatchUpdate::Log {
            side: Color::Black, direction: Some(LogDir::Stderr), text,
        } if text == "closing black")));
        assert!(coordinator
            .updates
            .iter()
            .any(|update| matches!(update, MatchUpdate::Log {
            side: Color::Red, direction: Some(LogDir::Sent), text,
        } if text == "quit")));
    }
}
