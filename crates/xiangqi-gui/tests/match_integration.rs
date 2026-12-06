//! Real subprocess matches driven only by the production MatchGame coordinator.
//! The harness supplies wake/tick/stop like the GUI; it never schedules a turn or
//! applies an engine move itself. Every wait and OS process query is bounded.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use xiangqi_core::{Color, DrawReason, GameOutcome, Position, STARTPOS_FEN};
use xiangqi_engine::{EngineConfig, LogDir, ManagerSettings, ProtocolKind};
use xiangqi_gui::match_game::{MatchConfig, MatchGame, MatchPhase, MatchUpdate};
use xiangqi_gui::state::{GameMode, GameState, GameStatus, MatchOutcome, MoveFeedback};

const WAIT: Duration = Duration::from_secs(15);
const MOVE_TIME_MS: u64 = 25;
const SIDES: [Color; 2] = [Color::Red, Color::Black];
const CYCLE: [&str; 4] = ["b0c2", "b9c7", "c2b0", "c7b9"];
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1001);

fn settings() -> ManagerSettings {
    ManagerSettings {
        uci_probe_timeout: Duration::from_millis(150),
        handshake_timeout: Duration::from_secs(2),
        ready_timeout: Duration::from_secs(2),
        stop_timeout: Duration::from_millis(800),
        quit_timeout: Duration::from_secs(1),
        write_timeout: Duration::from_millis(800),
        ..ManagerSettings::default()
    }
}

fn engine(side: Color, protocol: ProtocolKind) -> EngineConfig {
    // Deliberately use the same catalog identity and executable for both roles.
    let mut config = EngineConfig::new("match-mock", env!("CARGO_BIN_EXE_gui-mock-engine"));
    config.protocol = protocol;
    config.args.push("--mode=match".into());
    if protocol == ProtocolKind::Ucci {
        config.args.push("--protocol=ucci".into());
        config.args.push("--advertise-usemillisec".into());
    }
    let (threads, hash, tag) = match side {
        Color::Red => ("2", "64", "red argv with spaces"),
        Color::Black => ("5", "128", "black argv with spaces"),
    };
    config.options.insert("Threads".into(), threads.into());
    config.options.insert("Hash".into(), hash.into());
    config.args.push(format!("--match-tag={tag}"));
    config
}

fn config(red: ProtocolKind, black: ProtocolKind, max_plies: usize) -> MatchConfig {
    MatchConfig {
        red: engine(Color::Red, red),
        black: engine(Color::Black, black),
        move_time_ms: MOVE_TIME_MS,
        max_plies,
    }
}

struct Harness {
    coordinator: MatchGame,
    game: GameState,
    wake: mpsc::Receiver<()>,
    trace: Vec<MatchUpdate>,
}

impl Harness {
    fn new(config: MatchConfig, settings: ManagerSettings) -> Self {
        Self::with_game(config, settings, GameState::default())
    }

    fn with_game(config: MatchConfig, settings: ManagerSettings, mut game: GameState) -> Self {
        let first = NEXT_SESSION.fetch_add(2, Ordering::Relaxed);
        let sessions = [first, first + 1];
        let (sender, wake) = mpsc::sync_channel(1);
        let coordinator = MatchGame::start_with_settings(
            config,
            sessions,
            Arc::new(move || {
                let _ = sender.try_send(());
            }),
            settings,
        )
        .expect("start production match without a runtime on the calling thread");
        assert!(game.start_match(sessions));
        assert_eq!(game.take_move_feedback(), None);
        assert_eq!(game.mode, GameMode::Match);
        assert_eq!(game.engine_control(), [true, true]);
        assert!(SIDES
            .iter()
            .all(|side| !coordinator.participant(*side).shutdown_complete));
        Self {
            coordinator,
            game,
            wake,
            trace: Vec::new(),
        }
    }

    fn tick(&mut self) {
        let updates = self.coordinator.tick(&mut self.game);
        if updates
            .iter()
            .any(|update| matches!(update, MatchUpdate::PositionChanged(..)))
        {
            assert_eq!(self.game.take_move_feedback(), None);
        }
        if updates
            .iter()
            .any(|update| matches!(update, MatchUpdate::ShutdownComplete { .. }))
            || !self.coordinator.busy()
        {
            assert!(
                SIDES
                    .iter()
                    .all(|side| self.coordinator.participant(*side).shutdown_complete),
                "aggregate completion must follow both reliable bridge completions"
            );
        }
        self.trace.extend(updates);
    }

    fn until(&mut self, context: &str, predicate: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.tick();
            if predicate(self) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {context}; phase={:?}, result={:?}, trace={:?}",
                self.coordinator.phase(),
                self.coordinator.outcome(),
                self.trace
            );
            match self
                .wake
                .recv_timeout(remaining.min(Duration::from_millis(25)))
            {
                Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => panic!("wake channel closed before {context}: {error}"),
            }
        }
    }

    fn finish(&mut self) -> [u32; 2] {
        let pids = self.finish_cleanup();
        assert!(self.game.pending.is_none());
        assert_eq!(self.game.match_outcome(), self.coordinator.outcome());
        assert_eq!(self.game.engine_control(), [false, false]);
        assert_eq!(self.game.match_sessions(), None);
        pids
    }

    fn finish_cleanup(&mut self) -> [u32; 2] {
        self.until("both match workers to finish", |ui| !ui.coordinator.busy());
        assert_eq!(self.coordinator.phase(), MatchPhase::Finished);
        let pids = SIDES.map(|side| {
            let participant = self.coordinator.participant(side);
            assert!(
                participant.shutdown_complete,
                "missing {side:?} ShutdownComplete"
            );
            participant
                .process_id
                .expect("each mock was actually spawned")
        });
        assert_ne!(
            pids[0], pids[1],
            "same executable must have two independent processes"
        );
        assert_processes_gone(pids);

        let ended: Vec<_> = self
            .trace
            .iter()
            .enumerate()
            .filter_map(|(index, update)| matches!(update, MatchUpdate::Ended(_)).then_some(index))
            .collect();
        let completed: Vec<_> = self
            .trace
            .iter()
            .enumerate()
            .filter_map(|(index, update)| match update {
                MatchUpdate::ShutdownComplete { error } => Some((index, error.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(ended.len(), 1, "one latched match result: {:?}", self.trace);
        assert_eq!(
            completed.len(),
            1,
            "one aggregate shutdown: {:?}",
            self.trace
        );
        assert!(ended[0] < completed[0].0);
        assert_eq!(completed[0].1, self.coordinator.cleanup_error());
        let moves: Vec<_> = self
            .trace
            .iter()
            .enumerate()
            .filter_map(|(index, update)| match update {
                MatchUpdate::PositionChanged(feedback) => Some((index, *feedback)),
                _ => None,
            })
            .collect();
        for (index, feedback) in &moves {
            assert!(*index < ended[0], "no move may follow the latched result");
            if feedback.outcome != GameOutcome::Ongoing {
                assert_eq!(
                    *index + 1,
                    ended[0],
                    "terminal move must immediately precede Ended"
                );
                assert!(matches!(&self.trace[ended[0]],
                    MatchUpdate::Ended(MatchOutcome::Rules(outcome)) if *outcome == feedback.outcome
                ));
            }
        }
        if let (Some(MatchOutcome::Rules(outcome)), Some((_, feedback))) =
            (self.coordinator.outcome(), moves.last())
        {
            assert_eq!(feedback.outcome, *outcome);
        }
        assert_eq!(self.game.take_move_feedback(), None);
        pids
    }
}

fn wire(trace: &[MatchUpdate], side: Color, direction: LogDir) -> Vec<&str> {
    trace
        .iter()
        .filter_map(|update| match update {
            MatchUpdate::Log {
                side: actual,
                direction: Some(actual_direction),
                text,
            } if *actual == side && *actual_direction == direction => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn commands(trace: &[MatchUpdate], side: Color) -> Vec<&str> {
    wire(trace, side, LogDir::Received)
        .into_iter()
        .filter_map(|line| line.strip_prefix("info string mock received="))
        .collect()
}

fn assert_order(actual: &[&str], expected: &[&str]) {
    let mut start = 0;
    for expected in expected {
        start += actual[start..]
            .iter()
            .position(|actual| actual == expected)
            .unwrap_or_else(|| panic!("missing ordered {expected:?} in {actual:?}"))
            + 1;
    }
}

fn expected_position(plies: usize) -> Position {
    let mut position = Position::startpos();
    let root_hash = position.zobrist_hash();
    for (index, text) in CYCLE.iter().cycle().take(plies).enumerate() {
        assert_eq!(
            position.outcome(),
            GameOutcome::Ongoing,
            "before ply {index}"
        );
        position
            .make_move(text.parse().unwrap())
            .expect("legal core horse cycle");
        assert!(
            !position.is_in_check(position.side_to_move()),
            "cycle never checks"
        );
        if index % 4 == 3 {
            assert_eq!(position.zobrist_hash(), root_hash);
        }
        assert_eq!(
            position.outcome(),
            if index == 7 {
                GameOutcome::Draw(DrawReason::ThreefoldRepetition)
            } else {
                GameOutcome::Ongoing
            },
            "core repetition result after ply {}",
            index + 1
        );
    }
    position
}

fn assert_history(game: &GameState, plies: usize) {
    let expected: Vec<_> = CYCLE.iter().cycle().take(plies).copied().collect();
    let actual: Vec<_> = game.history().iter().map(|ply| ply.mv.to_iccs()).collect();
    assert_eq!(actual, expected);
    assert_eq!(game.cursor(), plies);
    // Position equality includes the actual repetition/check history and clocks.
    assert_eq!(game.position, expected_position(plies));
    assert_eq!(game.position.history_hashes().len(), plies + 1);
}

fn assert_cycle_feedback(trace: &[MatchUpdate], start_ply: usize, plies: usize) {
    let feedback: Vec<_> = trace
        .iter()
        .filter_map(|update| match update {
            MatchUpdate::PositionChanged(feedback) => Some(*feedback),
            _ => None,
        })
        .collect();
    let expected: Vec<_> = (start_ply..start_ply + plies)
        .map(|ply| MoveFeedback {
            captured: false,
            gives_check: false,
            outcome: if ply == 7 {
                GameOutcome::Draw(DrawReason::ThreefoldRepetition)
            } else {
                GameOutcome::Ongoing
            },
        })
        .collect();
    assert_eq!(feedback, expected);
}

fn assert_manual_continuation(game: &mut GameState) {
    assert_eq!(game.engine_control(), [false, false]);
    assert!(game.can_move());
    let outcome = game.match_outcome().cloned();
    let history = game.history().to_vec();
    let cursor = game.cursor();
    let variation = game.in_variation();
    let mut expected = game.position.clone();
    let mv = expected.legal_moves()[0];
    let captured = expected.piece_at(mv.to).is_some();
    expected.make_move(mv).unwrap();
    game.play_user(mv).unwrap();
    assert_eq!(
        game.take_move_feedback(),
        Some(MoveFeedback {
            captured,
            gives_check: expected.is_in_check(expected.side_to_move()),
            outcome: expected.outcome(),
        })
    );
    assert_eq!(game.take_move_feedback(), None);
    assert_eq!(game.position, expected);
    assert_eq!(game.cursor(), cursor + 1);
    assert_eq!(&game.history()[..cursor], &history[..cursor]);
    assert_eq!(game.in_variation(), variation || cursor < history.len());
    assert_eq!(game.match_outcome(), outcome.as_ref());
}

fn assert_attached_search_wire(
    ui: &Harness,
    root: &str,
    start_cursor: usize,
    generated: usize,
    protocols: [ProtocolKind; 2],
) {
    let begins: Vec<_> = ui
        .trace
        .iter()
        .filter_map(|update| match update {
            MatchUpdate::AnalysisBegin(position) => Some(position),
            _ => None,
        })
        .collect();
    assert_eq!(begins.len(), generated);
    let feedback: Vec<_> = ui
        .trace
        .iter()
        .filter_map(|update| match update {
            MatchUpdate::PositionChanged(feedback) => Some(*feedback),
            _ => None,
        })
        .collect();
    assert_eq!(feedback.len(), generated);
    for (offset, (root, feedback)) in begins.iter().zip(feedback).enumerate() {
        let mut position = (*root).clone();
        let mv = ui.game.history()[start_cursor + offset].mv;
        let captured = position.piece_at(mv.to).is_some();
        position.make_move(mv).unwrap();
        assert_eq!(
            feedback,
            MoveFeedback {
                captured,
                gives_check: position.is_in_check(position.side_to_move()),
                outcome: position.outcome(),
            }
        );
    }
    for (side, protocol) in SIDES.into_iter().zip(protocols) {
        let mut expected = Vec::new();
        for (offset, position) in begins.iter().enumerate() {
            if position.side_to_move() != side {
                continue;
            }
            let moves: Vec<_> = ui.game.history()[..start_cursor + offset]
                .iter()
                .map(|ply| ply.mv.to_iccs())
                .collect();
            let mut replay = Position::from_fen(root).unwrap();
            for text in &moves {
                replay.make_move(text.parse().unwrap()).unwrap();
            }
            assert_eq!(&replay, *position);
            let mut request = format!("position fen {root}");
            if !moves.is_empty() {
                request.push_str(&format!(" moves {}", moves.join(" ")));
            }
            expected.push(request);
            expected.push(match protocol {
                ProtocolKind::Uci => format!("go movetime {MOVE_TIME_MS}"),
                ProtocolKind::Ucci => format!("go time {MOVE_TIME_MS} movestogo 1"),
                ProtocolKind::AutoDetect => unreachable!(),
            });
        }
        for actual in [
            wire(&ui.trace, side, LogDir::Sent),
            commands(&ui.trace, side),
        ] {
            let actual: Vec<_> = actual
                .into_iter()
                .filter(|line| line.starts_with("position ") || line.starts_with("go "))
                .collect();
            assert_eq!(actual, expected);
        }
    }
}

fn assert_search_wire(trace: &[MatchUpdate], side: Color, protocol: ProtocolKind, searches: usize) {
    let mut expected = Vec::new();
    for ply in 0..searches {
        let turn = if ply % 2 == 0 {
            Color::Red
        } else {
            Color::Black
        };
        if turn != side {
            continue;
        }
        let mut position = format!("position fen {STARTPOS_FEN}");
        if ply != 0 {
            let prefix: Vec<_> = CYCLE.iter().cycle().take(ply).copied().collect();
            position.push_str(&format!(" moves {}", prefix.join(" ")));
        }
        expected.push(position);
        expected.push(match protocol {
            ProtocolKind::Uci => format!("go movetime {MOVE_TIME_MS}"),
            ProtocolKind::Ucci => format!("go time {MOVE_TIME_MS} movestogo 1"),
            ProtocolKind::AutoDetect => panic!("tests choose an explicit wire protocol"),
        });
    }
    for actual in [wire(trace, side, LogDir::Sent), commands(trace, side)] {
        let actual: Vec<_> = actual
            .into_iter()
            .filter(|line| line.starts_with("position ") || line.starts_with("go "))
            .collect();
        assert_eq!(
            actual, expected,
            "complete root + applied prefix on {side:?} wire"
        );
    }
}

fn assert_participant_wire(ui: &Harness, side: Color, expected: &EngineConfig) {
    let participant = ui.coordinator.participant(side);
    assert_eq!(participant.config.executable, expected.executable);
    assert_eq!(participant.config.args, expected.args);
    assert_eq!(participant.config.options, expected.options);
    assert_eq!(participant.protocol, Some(expected.protocol));
    assert_eq!(participant.name.as_deref(), Some("XiangqiForge Mock"));
    let pid = participant.process_id.unwrap();
    let received = wire(&ui.trace, side, LogDir::Received);
    assert!(received.contains(&format!("info string mock match pid={pid}").as_str()));
    let (tag, other_tag) = match side {
        Color::Red => ("red argv with spaces", "black argv with spaces"),
        Color::Black => ("black argv with spaces", "red argv with spaces"),
    };
    assert!(received.contains(&format!("info string mock match tag={tag}").as_str()));
    assert!(!received.contains(&format!("info string mock match tag={other_tag}").as_str()));

    let (handshake, other, new_game) = match expected.protocol {
        ProtocolKind::Uci => ("uci", "ucci", "ucinewgame"),
        ProtocolKind::Ucci => ("ucci", "uci", "setoption newgame"),
        ProtocolKind::AutoDetect => unreachable!(),
    };
    for actual in [
        wire(&ui.trace, side, LogDir::Sent),
        commands(&ui.trace, side),
    ] {
        assert_order(&actual, &[handshake, "isready", new_game, "isready"]);
        assert!(!actual.contains(&other));
        assert_eq!(actual.iter().filter(|line| **line == new_game).count(), 1);
        for name in ["Threads", "Hash"] {
            let prefix = if expected.protocol == ProtocolKind::Uci {
                format!("setoption name {name} value ")
            } else {
                format!("setoption {name} ")
            };
            let options: Vec<_> = actual
                .iter()
                .copied()
                .filter(|line| line.starts_with(&prefix))
                .collect();
            assert_eq!(options, [format!("{prefix}{}", expected.options[name])]);
        }
        if expected.protocol == ProtocolKind::Ucci {
            assert_order(&actual, &["ucci", "setoption usemillisec true", "isready"]);
        }
        assert!(actual.contains(&"quit"));
    }
}

#[cfg(windows)]
async fn process_exists(pid: u32) -> bool {
    let mut command = tokio::process::Command::new("tasklist");
    command
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(0x0800_0000)
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(4), command.output())
        .await
        .expect("bounded tasklist query")
        .expect("query this test's mock PID");
    assert!(output.status.success());
    let expected = pid.to_string();
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',')
            .nth(1)
            .is_some_and(|field| field.trim().trim_matches('"') == expected)
    })
}

#[cfg(unix)]
async fn process_exists(pid: u32) -> bool {
    tokio::time::timeout(
        Duration::from_secs(4),
        tokio::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("bounded PID query")
    .expect("query this test's mock PID")
    .status
    .success()
}

fn assert_processes_gone(pids: [u32; 2]) {
    // Only the post-shutdown OS query needs a caller runtime; all match control
    // above uses exactly the synchronous API used by the GUI.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(WAIT, async {
                for pid in pids {
                    while process_exists(pid).await {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                }
            })
            .await
            .expect("both of this match's mock processes must exit");
        });
}

#[test]
fn same_executable_runs_isolated_uci_processes_to_a_real_threefold_draw() {
    let config = config(ProtocolKind::Uci, ProtocolKind::Uci, 32);
    assert_eq!(config.red.executable, config.black.executable);
    assert_eq!(config.red.id, config.black.id);
    let mut ui = Harness::new(config.clone(), settings());
    ui.finish();
    let expected = MatchOutcome::Rules(GameOutcome::Draw(DrawReason::ThreefoldRepetition));
    assert_eq!(ui.coordinator.outcome(), Some(&expected));
    assert_eq!(
        ui.game.status,
        GameStatus::Finished(GameOutcome::Draw(DrawReason::ThreefoldRepetition))
    );
    assert!(ui.coordinator.cleanup_error().is_none());
    assert_history(&ui.game, 8);
    assert_cycle_feedback(&ui.trace, 0, 8);
    assert_ne!(
        ui.coordinator.participant(Color::Red).session,
        ui.coordinator.participant(Color::Black).session
    );
    assert_participant_wire(&ui, Color::Red, &config.red);
    assert_participant_wire(&ui, Color::Black, &config.black);
    for side in SIDES {
        assert_search_wire(&ui.trace, side, ProtocolKind::Uci, 8);
    }
    assert_eq!(
        ui.trace
            .iter()
            .filter(|update| matches!(update, MatchUpdate::PositionChanged(..)))
            .count(),
        8
    );
}

#[test]
fn mixed_uci_ucci_matches_send_the_full_root_and_prefix_on_every_turn() {
    for protocols in [
        [ProtocolKind::Uci, ProtocolKind::Ucci],
        [ProtocolKind::Ucci, ProtocolKind::Uci],
    ] {
        // The eighth ply is both the cap and a rule draw; core adjudication wins.
        let config = config(protocols[0], protocols[1], 8);
        let mut ui = Harness::new(config.clone(), settings());
        ui.finish();
        assert_eq!(
            ui.coordinator.outcome(),
            Some(&MatchOutcome::Rules(GameOutcome::Draw(
                DrawReason::ThreefoldRepetition
            )))
        );
        assert!(ui.coordinator.cleanup_error().is_none());
        assert_history(&ui.game, 8);
        assert_cycle_feedback(&ui.trace, 0, 8);
        assert_participant_wire(&ui, Color::Red, &config.red);
        assert_participant_wire(&ui, Color::Black, &config.black);
        for (side, protocol) in SIDES.into_iter().zip(protocols) {
            assert_search_wire(&ui.trace, side, protocol, 8);
        }
    }
}

#[test]
fn ply_cap_stops_at_the_saved_prefix_without_claiming_a_rule_draw() {
    let mut ui = Harness::new(config(ProtocolKind::Uci, ProtocolKind::Ucci, 5), settings());
    ui.finish();
    assert_eq!(ui.coordinator.outcome(), Some(&MatchOutcome::PlyLimit));
    assert_eq!(ui.game.position.outcome(), GameOutcome::Ongoing);
    assert_eq!(ui.game.status, GameStatus::Playing);
    assert!(ui.coordinator.cleanup_error().is_none());
    assert_history(&ui.game, 5);
    assert_cycle_feedback(&ui.trace, 0, 5);
    assert_search_wire(&ui.trace, Color::Red, ProtocolKind::Uci, 5);
    assert_search_wire(&ui.trace, Color::Black, ProtocolKind::Ucci, 5);
    assert_manual_continuation(&mut ui.game);
}

#[test]
fn edited_black_root_and_visible_prefixes_are_attached_without_resetting_or_consuming_run_cap() {
    let root = STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23");
    for view in 0..3 {
        let mut game = GameState::default();
        game.replace_position(Position::from_fen(&root).unwrap())
            .unwrap();
        let mut saved_tip = game.position.clone();
        let mut saved_line = Vec::new();
        if view > 0 {
            for text in ["h7e7", "h2e2", "h9g7", "h0g2"] {
                game.play_user(text.parse().unwrap()).unwrap();
            }
            saved_tip = game.position.clone();
            saved_line = game.history().to_vec();
            assert!(game.navigate(1));
        }
        if view == 2 {
            game.play_user("b2e2".parse().unwrap()).unwrap();
            game.play_user("b9c7".parse().unwrap()).unwrap();
            assert!(game.navigate(2));
        }
        let attached = game.position.clone();
        let history = game.history().to_vec();
        let cursor = game.cursor();
        let variation = game.in_variation();
        let protocols = [ProtocolKind::Uci, ProtocolKind::Ucci];
        let config = config(protocols[0], protocols[1], 2);
        let mut ui = Harness::with_game(config.clone(), settings(), game);
        assert_eq!(ui.game.position, attached);
        assert_eq!(ui.game.history(), history);
        assert_eq!(ui.game.cursor(), cursor);
        assert_eq!(ui.game.in_variation(), variation);
        ui.finish();
        assert_eq!(ui.coordinator.outcome(), Some(&MatchOutcome::PlyLimit));
        assert_eq!(ui.game.cursor(), cursor + 2);
        assert_eq!(&ui.game.history()[..cursor], &history[..cursor]);
        assert_attached_search_wire(&ui, &root, cursor, 2, protocols);
        assert_participant_wire(&ui, Color::Red, &config.red);
        assert_participant_wire(&ui, Color::Black, &config.black);
        assert_eq!(ui.game.history()[0].mover, Color::Black);
        assert_eq!(ui.game.history()[0].fullmove_number, 23);
        assert_eq!(ui.game.history()[1].mover, Color::Red);
        assert_eq!(ui.game.history()[1].fullmove_number, 24);
        assert_eq!(ui.game.position.history_hashes().len(), cursor + 3);
        assert_eq!(ui.game.in_variation(), view > 0);
        assert!(!ui.game.status_text().contains("主线结果"));
        let finished = ui.game.position.clone();
        assert!(ui.game.navigate(cursor));
        assert_eq!(ui.game.position, attached);
        assert!(ui.game.navigate(cursor + 2));
        assert_eq!(ui.game.position, finished);
        assert_manual_continuation(&mut ui.game);
        if view > 0 {
            assert!(ui.game.return_to_mainline());
            assert_eq!(ui.game.position, saved_tip);
            assert_eq!(ui.game.history(), saved_line);
            assert_eq!(ui.game.match_outcome(), Some(&MatchOutcome::PlyLimit));
        }
    }
}

#[test]
fn prior_repetition_history_counts_for_rules_but_not_for_the_new_run_cap() {
    let mut game = GameState::default();
    for text in CYCLE {
        game.play_user(text.parse().unwrap()).unwrap();
    }
    let attached = game.position.clone();
    game.set_engine_control([true, false]);
    game.set_engine_control([false, true]);
    assert_eq!(game.position, attached);
    let protocols = [ProtocolKind::Uci, ProtocolKind::Ucci];
    let mut ui = Harness::with_game(config(protocols[0], protocols[1], 4), settings(), game);
    assert_eq!(ui.game.position, attached);
    ui.finish();
    assert_eq!(
        ui.coordinator.outcome(),
        Some(&MatchOutcome::Rules(GameOutcome::Draw(
            DrawReason::ThreefoldRepetition
        )))
    );
    assert_history(&ui.game, 8);
    assert_cycle_feedback(&ui.trace, 4, 4);
    assert_attached_search_wire(&ui, STARTPOS_FEN, 4, 4, protocols);
    assert!(ui.game.navigate(4));
    assert_eq!(ui.game.position, attached);
    assert!(ui.game.return_to_mainline());
    assert_history(&ui.game, 8);
    assert!(!ui.game.can_move());
}

#[test]
fn detached_delayed_results_and_cleanup_preserve_replacement_search_and_intent() {
    for control in [[false, false], [true, false], [false, true], [true, true]] {
        let mut config = config(ProtocolKind::Uci, ProtocolKind::Ucci, 32);
        config
            .red
            .args
            .extend(["--match-hold".into(), "--stop-delay-ms=150".into()]);
        let mut ui = Harness::new(config, settings());
        ui.until("acknowledged old held search", |ui| {
            ui.game
                .pending
                .is_some_and(|pending| pending.generation.is_some())
                && wire(&ui.trace, Color::Red, LogDir::Received)
                    .contains(&"info string mock match searching")
                && ui
                    .coordinator
                    .participant(Color::Black)
                    .process_id
                    .is_some()
        });
        let old = ui.game.pending.unwrap();
        let position = ui.game.position.clone();
        ui.game.detach_match();
        assert_eq!(ui.game.engine_control(), [true, true]);
        ui.game.set_engine_control(control);
        let next_session = NEXT_SESSION.fetch_add(2, Ordering::Relaxed);
        let replacement = match control {
            [false, false] => Some(ui.game.prepare_analysis(next_session).unwrap().0),
            [true, false] => Some(ui.game.prepare_search(next_session, 150).unwrap().0),
            [true, true] => {
                assert!(ui.game.start_match([next_session, next_session + 1]));
                Some(
                    ui.game
                        .prepare_match_search(Color::Red, next_session, 150)
                        .unwrap()
                        .0,
                )
            }
            _ => None,
        };
        if let Some(ticket) = replacement {
            assert!(ui.game.acknowledge_search(ticket, 73));
        }
        let pending = ui.game.pending;
        let sessions = ui.game.match_sessions();
        let revision = ui.game.revision();
        let boundary = ui.trace.len();
        ui.finish_cleanup();
        assert_eq!(ui.coordinator.outcome(), Some(&MatchOutcome::Stopped));
        assert_eq!(ui.game.position, position);
        assert!(ui.game.history().is_empty());
        assert_eq!(ui.game.engine_control(), control);
        assert_eq!(ui.game.match_sessions(), sessions);
        assert_eq!(ui.game.pending, pending);
        assert_eq!(ui.game.revision(), revision);
        assert_eq!(ui.game.match_outcome(), None);
        assert!(!ui
            .game
            .acknowledge_search(old.ticket, old.generation.unwrap()));
        let tail = &ui.trace[boundary..];
        assert!(wire(tail, Color::Red, LogDir::Received).contains(&"bestmove b0c2"));
        assert!(!tail.iter().any(|update| matches!(
            update,
            MatchUpdate::AnalysisBegin(_)
                | MatchUpdate::AnalysisInfo(_)
                | MatchUpdate::PositionChanged(..)
        )));
        assert!(ui.coordinator.cleanup_error().is_none());
        if let Some(ticket) = replacement {
            assert!(ui.game.accepts_generation(ticket.session, 73, 73));
        }
    }
}

#[test]
fn startup_failure_retires_the_other_live_process_without_starting_a_search() {
    for failed_side in SIDES {
        let mut config = config(ProtocolKind::Uci, ProtocolKind::Uci, 32);
        let failed = if failed_side == Color::Red {
            &mut config.red
        } else {
            &mut config.black
        };
        failed.args[0] = "--mode=silent".into();
        let mut ui = Harness::new(config, settings());
        ui.until(
            "healthy peer Ready while failed peer is still handshaking",
            |ui| {
                ui.coordinator.participant(failed_side.opposite()).ready
                    && ui.coordinator.participant(failed_side).process_id.is_some()
            },
        );
        assert!(ui.coordinator.busy());
        ui.finish();
        assert!(
            matches!(ui.coordinator.outcome(),
                Some(MatchOutcome::StartupFailure { side: Some(side), reason })
                    if *side == failed_side && reason.contains("handshake")
            ),
            "unexpected startup result: {:?}",
            ui.coordinator.outcome()
        );
        assert_history(&ui.game, 0);
        assert!(!ui.trace.iter().any(|update| matches!(
            update,
            MatchUpdate::AnalysisBegin(_) | MatchUpdate::PositionChanged(..)
        )));
        for side in SIDES {
            assert_search_wire(&ui.trace, side, ProtocolKind::Uci, 0);
        }
        assert!(commands(&ui.trace, failed_side.opposite()).contains(&"quit"));
        assert_manual_continuation(&mut ui.game);
    }
}

#[test]
fn illegal_and_missing_bestmoves_end_the_match_without_mutating_that_turn() {
    for failed_side in SIDES {
        for result in ["illegal", "none"] {
            let mut config = config(ProtocolKind::Uci, ProtocolKind::Ucci, 32);
            let failed = if failed_side == Color::Red {
                &mut config.red
            } else {
                &mut config.black
            };
            failed.args.push(format!("--match-result={result}"));
            let mut ui = Harness::new(config, settings());
            ui.finish();
            let plies = usize::from(failed_side == Color::Black);
            assert!(
                matches!(ui.coordinator.outcome(),
                    Some(MatchOutcome::EngineFailure { side, reason }) if *side == failed_side && !reason.is_empty()
                ),
                "unexpected {result} result: {:?}",
                ui.coordinator.outcome()
            );
            assert!(ui.coordinator.cleanup_error().is_none());
            assert_history(&ui.game, plies);
            assert_cycle_feedback(&ui.trace, 0, plies);
            assert_eq!(ui.game.position.outcome(), GameOutcome::Ongoing);
            assert!(!ui.game.position.is_legal_move("a0b1".parse().unwrap()));
            let reply = if result == "illegal" {
                "bestmove a0b1"
            } else {
                "bestmove (none)"
            };
            assert!(wire(&ui.trace, failed_side, LogDir::Received).contains(&reply));
            // There is one failed search after the successfully committed prefix.
            assert_search_wire(&ui.trace, Color::Red, ProtocolKind::Uci, plies + 1);
            assert_search_wire(&ui.trace, Color::Black, ProtocolKind::Ucci, plies + 1);
            assert_eq!(
                ui.trace
                    .iter()
                    .filter(|update| matches!(update, MatchUpdate::PositionChanged(..)))
                    .count(),
                plies
            );
            assert_manual_continuation(&mut ui.game);
        }
    }
}

#[test]
fn crashed_search_preserves_prefix_and_confirms_both_processes_reaped() {
    for failed_side in SIDES {
        let mut config = config(ProtocolKind::Uci, ProtocolKind::Ucci, 32);
        let failed = if failed_side == Color::Red {
            &mut config.red
        } else {
            &mut config.black
        };
        failed.args[0] = "--mode=exit7".into();
        let mut ui = Harness::new(config, settings());
        // This waits for both reliable bridge completions and checks that both
        // PIDs are gone, including the normally running opponent's process.
        ui.finish();
        let plies = usize::from(failed_side == Color::Black);
        assert!(
            matches!(ui.coordinator.outcome(),
                Some(MatchOutcome::EngineFailure { side, reason })
                    if *side == failed_side && !reason.is_empty()
            ),
            "unexpected crash result for {failed_side:?}: {:?}",
            ui.coordinator.outcome()
        );
        assert_eq!(
            ui.coordinator.cleanup_error(),
            None,
            "a reaped engine crash must not be reported as unconfirmed cleanup"
        );
        assert!(ui
            .trace
            .iter()
            .any(|update| matches!(update, MatchUpdate::ShutdownComplete { error: None })));
        assert_history(&ui.game, plies);
        assert_cycle_feedback(&ui.trace, 0, plies);
        assert_eq!(ui.game.position.outcome(), GameOutcome::Ongoing);
        assert!(wire(&ui.trace, failed_side, LogDir::Stderr).contains(&"mock deliberate exit 7"));
        assert!(!wire(&ui.trace, failed_side, LogDir::Received)
            .iter()
            .any(|line| line.starts_with("bestmove ")));
        assert!(commands(&ui.trace, failed_side.opposite()).contains(&"quit"));
        // Exactly the committed prefix plus the crashing turn reached go; no
        // later turn may be scheduled after the failure is latched.
        assert_search_wire(&ui.trace, Color::Red, ProtocolKind::Uci, plies + 1);
        assert_search_wire(&ui.trace, Color::Black, ProtocolKind::Ucci, plies + 1);
        assert_eq!(
            ui.trace
                .iter()
                .filter(|update| matches!(update, MatchUpdate::PositionChanged(..)))
                .count(),
            plies
        );
        assert_manual_continuation(&mut ui.game);
    }
}

#[test]
fn bounded_search_watchdog_reaps_a_hung_engine_and_its_peer() {
    let mut config = config(ProtocolKind::Uci, ProtocolKind::Uci, 32);
    config.black.args[0] = "--mode=ignore-stop".into();
    let mut limits = settings();
    limits.search_timeout = Some(Duration::from_millis(350));
    limits.quit_timeout = Duration::from_millis(150);
    let mut ui = Harness::new(config, limits);
    ui.until("Black's bounded search is running", |ui| {
        wire(&ui.trace, Color::Black, LogDir::Received)
            .contains(&"info depth 1 score cp 11 pv h2e2")
    });
    let started = Instant::now();
    ui.until("short search watchdog and forced cleanup", |ui| {
        !ui.coordinator.busy()
    });
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "explicit test watchdog must override movetime + five seconds"
    );
    ui.finish();
    assert!(
        matches!(ui.coordinator.outcome(),
            Some(MatchOutcome::EngineFailure { side: Color::Black, reason }) if reason.contains("search")
        ),
        "unexpected watchdog result: {:?}",
        ui.coordinator.outcome()
    );
    assert_history(&ui.game, 1);
    for side in SIDES {
        assert_search_wire(&ui.trace, side, ProtocolKind::Uci, 2);
        assert!(wire(&ui.trace, side, LogDir::Sent).contains(&"quit"));
    }
    assert!(!wire(&ui.trace, Color::Black, LogDir::Received)
        .iter()
        .any(|line| line.starts_with("bestmove ")));
    assert_manual_continuation(&mut ui.game);
}

#[test]
fn stopped_delayed_results_cannot_mutate_history_or_restart_either_engine() {
    let mut config = config(ProtocolKind::Uci, ProtocolKind::Ucci, 32);
    config
        .red
        .args
        .extend(["--match-hold".into(), "--stop-delay-ms=250".into()]);
    let mut ui = Harness::new(config, settings());
    ui.until("acknowledged held search", |ui| {
        ui.game
            .pending
            .is_some_and(|pending| pending.generation.is_some())
            && wire(&ui.trace, Color::Red, LogDir::Received)
                .contains(&"info string mock match searching")
    });
    let position = ui.game.position.clone();
    let history = ui.game.history().to_vec();
    let boundary = ui.trace.len();
    let started = Instant::now();
    ui.coordinator.stop(&mut ui.game);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "GUI Stop cannot wait for delayed engine I/O"
    );
    let stopped_revision = ui.game.revision();
    assert_eq!(ui.coordinator.outcome(), Some(&MatchOutcome::Stopped));
    assert_eq!(ui.coordinator.phase(), MatchPhase::Retiring);
    assert!(
        ui.coordinator.busy(),
        "Stop is not reliable cleanup confirmation"
    );
    assert!(ui.game.pending.is_none());
    ui.coordinator.stop(&mut ui.game);
    ui.finish();
    assert!(ui.coordinator.cleanup_error().is_none());
    assert_eq!(ui.coordinator.outcome(), Some(&MatchOutcome::Stopped));
    assert_eq!(ui.game.position, position);
    assert_eq!(ui.game.history(), history);
    assert_eq!(ui.game.revision(), stopped_revision);
    assert_history(&ui.game, 0);
    assert_cycle_feedback(&ui.trace, 0, 0);
    let tail = &ui.trace[boundary..];
    assert!(
        wire(tail, Color::Red, LogDir::Received).contains(&"bestmove b0c2"),
        "the cancelled legal result must actually arrive during shutdown"
    );
    assert!(
        !tail.iter().any(|update| matches!(
            update,
            MatchUpdate::AnalysisBegin(_)
                | MatchUpdate::AnalysisInfo(_)
                | MatchUpdate::PositionChanged(..)
        )),
        "cancelled output must never enter the game or start another search: {tail:?}"
    );
    assert_search_wire(&ui.trace, Color::Red, ProtocolKind::Uci, 1);
    assert_search_wire(&ui.trace, Color::Black, ProtocolKind::Ucci, 1);
    for side in SIDES {
        assert!(wire(tail, side, LogDir::Sent).contains(&"quit"));
        assert!(!wire(tail, side, LogDir::Sent)
            .iter()
            .any(|line| line.starts_with("go ")));
    }
    ui.coordinator.stop(&mut ui.game);
    assert!(ui.coordinator.tick(&mut ui.game).is_empty());
    assert!(ui.coordinator.tick(&mut ui.game).is_empty());
    assert_eq!(ui.game.position, position);
    assert_manual_continuation(&mut ui.game);
    let continued = ui.game.position.clone();
    ui.coordinator.stop(&mut ui.game);
    assert!(ui.coordinator.tick(&mut ui.game).is_empty());
    assert_eq!(ui.game.position, continued);
}
