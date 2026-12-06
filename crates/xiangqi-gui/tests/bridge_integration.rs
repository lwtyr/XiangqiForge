//! Real mock subprocesses behind the synchronous GUI-facing bridge API.
//! No test requires a Tokio runtime on the thread submitting GUI commands.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use xiangqi_engine::{
    EngineConfig, EngineEvent, EngineHandle, EngineState, LogDir, ManagerSettings, ProtocolKind,
    SearchLimits, SearchRequest,
};
use xiangqi_gui::engine_bridge::{BridgeCommand, BridgeEvent, EngineBridge, SearchTicket};

const WAIT: Duration = Duration::from_secs(15);
const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";

fn settings() -> ManagerSettings {
    ManagerSettings {
        uci_probe_timeout: Duration::from_millis(150),
        handshake_timeout: Duration::from_secs(2),
        ready_timeout: Duration::from_secs(2),
        stop_timeout: Duration::from_millis(800),
        quit_timeout: Duration::from_millis(200),
        write_timeout: Duration::from_millis(800),
        ..ManagerSettings::default()
    }
}

fn config(mode: &str) -> EngineConfig {
    let mut config = EngineConfig::new(
        "gui-integration-mock",
        env!("CARGO_BIN_EXE_gui-mock-engine"),
    );
    config.protocol = ProtocolKind::Uci;
    config.args.push(format!("--mode={mode}"));
    config
}

fn request(limits: SearchLimits) -> SearchRequest {
    SearchRequest {
        fen: START_FEN.into(),
        moves: Vec::new(),
        limits,
        ban_moves: Vec::new(),
    }
}

fn ticket(session: u64, revision: u64, request: u64) -> SearchTicket {
    SearchTicket {
        session,
        revision,
        request,
    }
}

struct Harness {
    bridge: EngineBridge,
    wake: mpsc::Receiver<()>,
    wake_count: Arc<AtomicUsize>,
    trace: Vec<BridgeEvent>,
}

impl Harness {
    fn new(settings: ManagerSettings) -> Self {
        let (sender, wake) = mpsc::sync_channel(1);
        let wake_count = Arc::new(AtomicUsize::new(0));
        let count = wake_count.clone();
        let bridge = EngineBridge::spawn_with_settings(
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
                let _ = sender.try_send(());
            }),
            settings,
        )
        .expect("spawn GUI bridge without a caller runtime");
        Self {
            bridge,
            wake,
            wake_count,
            trace: Vec::new(),
        }
    }

    fn send(&self, command: BridgeCommand) {
        self.bridge
            .send(command)
            .expect("enqueue GUI command without waiting for engine I/O");
    }

    fn drain(&mut self) {
        let batch = self.bridge.drain_events();
        assert!(
            batch
                .iter()
                .filter(|event| matches!(
                    event,
                    BridgeEvent::Engine {
                        event: EngineEvent::RawLog { .. },
                        ..
                    }
                ))
                .count()
                <= 256
        );
        assert!(
            batch
                .iter()
                .filter(|event| matches!(
                    event,
                    BridgeEvent::Engine {
                        event: EngineEvent::SearchInfo { .. },
                        ..
                    }
                ))
                .count()
                <= 32
        );
        for event in &batch {
            if let BridgeEvent::Engine {
                event: EngineEvent::RawLog { line, .. },
                ..
            } = event
            {
                assert!(line.len() <= 4096, "a displayed line exceeded 4 KiB");
            }
        }
        self.trace.extend(batch);
    }

    fn until(&mut self, context: &str, predicate: impl Fn(&[BridgeEvent]) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.drain();
            if predicate(&self.trace) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for {context}: {:?}",
                self.trace
            );
            self.wake.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("no wake before {context}: {error}; trace: {:?}", self.trace)
            });
        }
    }

    fn connect(&mut self, session: u64, config: EngineConfig) -> (u32, EngineHandle) {
        self.send(BridgeCommand::Connect { session, config });
        self.until("configured Ready", |events| events.iter().any(|event| {
            matches!(event, BridgeEvent::Engine { session: id, event: EngineEvent::Ready { .. } } if *id == session)
        }));
        self.connected(session)
    }

    fn connected(&self, session: u64) -> (u32, EngineHandle) {
        self.trace
            .iter()
            .find_map(|event| match event {
                BridgeEvent::Connected {
                    session: id,
                    process_id,
                    handle,
                } if *id == session => Some((*process_id, handle.clone())),
                _ => None,
            })
            .expect("Connected precedes Ready")
    }

    fn accepted(&mut self, ticket: SearchTicket) -> u64 {
        self.until("search acknowledgement", |events| {
            events.iter().any(|event| {
            matches!(event, BridgeEvent::SearchAccepted { ticket: actual, .. } if *actual == ticket)
        })
        });
        self.trace
            .iter()
            .find_map(|event| match event {
                BridgeEvent::SearchAccepted {
                    ticket: actual,
                    generation,
                } if *actual == ticket => Some(*generation),
                _ => None,
            })
            .unwrap()
    }

    fn search(&mut self, ticket: SearchTicket, limits: SearchLimits) -> u64 {
        self.search_multipv(ticket, limits, 1)
    }

    fn search_multipv(&mut self, ticket: SearchTicket, limits: SearchLimits, multipv: u32) -> u64 {
        self.send(BridgeCommand::Search {
            ticket,
            request: request(limits),
            multipv,
        });
        self.accepted(ticket)
    }

    fn failed(&mut self, ticket: SearchTicket) -> &str {
        self.until("ticket-specific failure", |events| events.iter().any(|event| {
            matches!(event, BridgeEvent::CommandFailed { ticket: Some(actual), .. } if *actual == ticket)
        }));
        self.trace
            .iter()
            .find_map(|event| match event {
                BridgeEvent::CommandFailed {
                    ticket: Some(actual),
                    error,
                    ..
                } if *actual == ticket => Some(error.as_str()),
                _ => None,
            })
            .unwrap()
    }

    fn all_pvs(&mut self, session: u64, generation: u64, count: u32) {
        self.until("all MultiPV lines", |events| (1..=count).all(|pv| events.iter().any(|event| {
            matches!(event, BridgeEvent::Engine { session: actual, event: EngineEvent::SearchInfo { generation: actual_generation, info } }
                if *actual == session && *actual_generation == generation && info.multipv == pv && !info.pv.is_empty())
        })));
    }

    fn partial_burst_finished(&mut self, session: u64, generation: u64, count: u32, from: usize) {
        // In --partial-info mode the mock emits one finite burst, ending with
        // this marker, then waits for stop. Receiving the first full PV does
        // not mean its subsequent statistics have reached the GUI yet.
        let marker = format!("info string mock partial pv={count}");
        self.until("complete MultiPV statistics burst", |events| {
            let events = &events[from..];
            events.iter().any(|event| matches!(event,
                BridgeEvent::Engine { session: actual, event: EngineEvent::RawLog { direction: LogDir::Received, line } }
                    if *actual == session && line == &marker
            )) && (1..=count).all(|pv| events.iter().any(|event| matches!(event,
                BridgeEvent::Engine { session: actual, event: EngineEvent::SearchInfo { generation: actual_generation, info } }
                    if *actual == session && *actual_generation == generation && info.multipv == pv
                        && info.nodes == Some(2468) && info.hashfull == Some(7)
            )))
        });
    }

    fn bestmove(&mut self, session: u64, generation: u64) {
        self.until("current bestmove", |events| events.iter().any(|event| {
            matches!(event, BridgeEvent::Engine { session: id, event: EngineEvent::BestMove { generation: actual, .. } }
                if *id == session && *actual == generation)
        }));
    }

    fn thinking(&mut self, session: u64, generation: u64) {
        self.until("held search info", |events| events.iter().any(|event| {
            matches!(event, BridgeEvent::Engine { session: id, event: EngineEvent::SearchInfo { generation: actual, info } }
                if *id == session && *actual == generation && info.depth == Some(1))
        }));
    }

    fn shutdown(&mut self) {
        self.send(BridgeCommand::Shutdown);
        self.until("ShutdownComplete", |events| {
            events
                .iter()
                .any(|event| matches!(event, BridgeEvent::ShutdownComplete { .. }))
        });
    }

    fn clean_shutdown(&mut self, session: u64, pid: u32) {
        self.shutdown();
        assert_clean_close(&self.trace, session);
        assert_process_gone(pid);
    }

    // Simulate a paused GUI without reading its event queue. EngineHandle's
    // state is only a test observation, not the bridge's cleanup confirmation.
    fn pause_until_stopped(&self, handle: &EngineHandle) {
        let deadline = Instant::now() + WAIT;
        while !matches!(handle.state(), EngineState::Stopped | EngineState::Crashed) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "mock did not stop while UI was paused"
            );
            self.wake
                .recv_timeout(remaining)
                .expect("wake while UI is paused");
        }
    }
}

fn sent(events: &[BridgeEvent], session: u64) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            BridgeEvent::Engine {
                session: id,
                event:
                    EngineEvent::RawLog {
                        direction: LogDir::Sent,
                        line,
                    },
            } if *id == session => Some(line.as_str()),
            _ => None,
        })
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

fn assert_ack_before_bestmove(events: &[BridgeEvent], ticket: SearchTicket, generation: u64) {
    let accepted = events
        .iter()
        .position(|event| {
            matches!(event,
                BridgeEvent::SearchAccepted { ticket: actual, generation: actual_generation }
                if *actual == ticket && *actual_generation == generation
            )
        })
        .unwrap();
    let best = events.iter().position(|event| matches!(event,
        BridgeEvent::Engine { session, event: EngineEvent::BestMove { generation: actual, .. } }
        if *session == ticket.session && *actual == generation
    )).unwrap();
    assert!(
        accepted < best,
        "BestMove was exposed before its acknowledgement: {events:?}"
    );
    assert_ack_before_results(events, ticket, generation);
}

fn assert_ack_before_results(events: &[BridgeEvent], ticket: SearchTicket, generation: u64) {
    let accepted = events
        .iter()
        .position(|event| {
            matches!(event,
                BridgeEvent::SearchAccepted { ticket: actual, generation: actual_generation }
                    if *actual == ticket && *actual_generation == generation
            )
        })
        .expect("actual search acknowledgement");
    for (index, event) in events.iter().enumerate() {
        if matches!(event, BridgeEvent::Engine { session, event:
            EngineEvent::SearchInfo { generation: actual, .. } | EngineEvent::BestMove { generation: actual, .. }
        } if *session == ticket.session && *actual == generation)
        {
            assert!(
                index > accepted,
                "search output preceded its actual acknowledgement: {events:?}"
            );
        }
    }
}

fn assert_clean_close(events: &[BridgeEvent], session: u64) {
    let terminated: Vec<_> = events.iter().enumerate().filter_map(|(index, event)| {
        matches!(event, BridgeEvent::Engine { session: id, event: EngineEvent::Terminated(_) } if *id == session).then_some(index)
    }).collect();
    assert_eq!(terminated.len(), 1, "one terminal event: {events:?}");
    let disconnected = events
        .iter()
        .position(|event| {
            matches!(event,
                BridgeEvent::Disconnected { session: id, error: None } if *id == session
            )
        })
        .expect("session shutdown confirmed before Disconnected");
    let complete = events
        .iter()
        .position(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None }))
        .expect("whole bridge shut down successfully");
    assert!(terminated[0] < disconnected && disconnected < complete);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, BridgeEvent::ShutdownComplete { .. }))
            .count(),
        1
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            BridgeEvent::Engine {
                event: EngineEvent::Error(_),
                ..
            } | BridgeEvent::CommandFailed { .. }
        )),
        "unexpected failure: {events:?}"
    );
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
        .expect("run tasklist");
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
    .expect("run kill -0")
    .status
    .success()
}

fn assert_process_gone(pid: u32) {
    // This runtime is only for a bounded OS query, after synchronous UI calls.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(WAIT, async {
                while process_exists(pid).await {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .expect("only this test's mock process must exit");
        });
}

#[test]
fn immediate_results_follow_actual_acknowledgements_even_before_initial_ready() {
    let mut ui = Harness::new(settings());
    let mut mock = config("normal");
    mock.args.push("--handshake-delay-ms=100".into());
    ui.send(BridgeCommand::Connect {
        session: 11,
        config: mock,
    });
    let first = ticket(11, 1, 1);
    ui.send(BridgeCommand::Search {
        ticket: first,
        request: request(SearchLimits::Depth(3)),
        multipv: 1,
    });
    let generation = ui.accepted(first);
    ui.bestmove(11, generation);
    let (pid, handle) = ui.connected(11);
    assert_eq!(generation, handle.latest_generation());
    assert_ack_before_bestmove(&ui.trace, first, generation);
    let mut last = generation;
    for request_id in 2..=12 {
        let next = ticket(11, request_id, request_id);
        let generation = ui.search(next, SearchLimits::Depth(request_id as u32));
        ui.bestmove(11, generation);
        assert!(generation > last);
        assert_eq!(generation, handle.latest_generation());
        assert_ack_before_bestmove(&ui.trace, next, generation);
        last = generation;
    }
    let commands = sent(&ui.trace, 11);
    assert_order(
        &commands,
        &[
            "setoption name Threads value 1",
            "isready",
            "setoption name Hash value 32",
            "isready",
            "go depth 3",
        ],
    );
    assert_eq!(
        commands
            .iter()
            .filter(|line| **line == "setoption name Threads value 1")
            .count(),
        1
    );
    assert_eq!(
        commands
            .iter()
            .filter(|line| **line == "setoption name Hash value 32")
            .count(),
        1
    );
    assert_eq!(
        ui.trace
            .iter()
            .filter(|event| matches!(
                event,
                BridgeEvent::Engine {
                    event: EngineEvent::Ready { .. },
                    ..
                }
            ))
            .count(),
        1
    );
    assert!(ui.wake_count.load(Ordering::Relaxed) >= ui.trace.len());
    ui.clean_shutdown(11, pid);
}

#[test]
fn explicit_startup_options_are_preserved_and_only_applied_once() {
    let mut ui = Harness::new(settings());
    let mut mock = config("normal");
    mock.options.insert("Threads".into(), "3".into());
    mock.options.insert("Hash".into(), "64".into());
    let (pid, _) = ui.connect(4, mock);
    let generation = ui.search(ticket(4, 1, 1), SearchLimits::Depth(1));
    ui.bestmove(4, generation);
    let commands = sent(&ui.trace, 4);
    for expected in [
        "setoption name Threads value 3",
        "setoption name Hash value 64",
    ] {
        assert_eq!(commands.iter().filter(|line| **line == expected).count(), 1);
    }
    assert!(!commands.contains(&"setoption name Threads value 1"));
    assert!(!commands.contains(&"setoption name Hash value 32"));
    ui.clean_shutdown(4, pid);
}

#[test]
fn reconnect_reaps_old_session_and_rejects_its_late_commands_with_their_tickets() {
    let mut ui = Harness::new(settings());
    let (old_pid, _) = ui.connect(21, config("hold"));
    let old_generation = ui.search(ticket(21, 1, 1), SearchLimits::Infinite);
    ui.thinking(21, old_generation);
    let (new_pid, new_handle) = ui.connect(22, config("normal"));
    let before_stale_commands = new_handle.latest_generation();
    let stale = ticket(21, 2, 2);
    ui.send(BridgeCommand::Stop { session: 21 });
    ui.send(BridgeCommand::NewGame { session: 21 });
    ui.send(BridgeCommand::Disconnect { session: 21 });
    ui.send(BridgeCommand::Search {
        ticket: stale,
        request: request(SearchLimits::Depth(1)),
        multipv: 1,
    });
    ui.until("all stale session rejections", |events| {
        events
            .iter()
            .filter(|event| matches!(event, BridgeEvent::CommandFailed { session: 21, .. }))
            .count()
            == 4
    });
    assert_eq!(new_handle.latest_generation(), before_stale_commands);
    assert!(ui.trace.iter().any(|event| matches!(event,
        BridgeEvent::CommandFailed { session: 21, ticket: Some(actual), .. } if *actual == stale
    )));
    let current = ticket(22, 2, 3);
    let generation = ui.search(current, SearchLimits::Depth(8));
    ui.bestmove(22, generation);
    assert_ack_before_bestmove(&ui.trace, current, generation);
    let boundary = ui
        .trace
        .iter()
        .position(|event| matches!(event, BridgeEvent::Connected { session: 22, .. }))
        .unwrap();
    assert!(
        !ui.trace[boundary..]
            .iter()
            .any(|event| matches!(event, BridgeEvent::Engine { session: 21, .. })),
        "old process stream must be drained under its old session before reconnect"
    );
    assert!(!ui.trace.iter().any(|event| matches!(
        event,
        BridgeEvent::Engine {
            session: 21,
            event: EngineEvent::BestMove { .. }
        }
    )));
    assert_process_gone(old_pid);
    ui.shutdown();
    assert!(ui.trace.iter().any(|event| matches!(
        event,
        BridgeEvent::Disconnected {
            session: 22,
            error: None
        }
    )));
    assert!(ui
        .trace
        .iter()
        .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
    assert_process_gone(new_pid);
}

#[test]
fn newgame_and_stop_keep_wire_order_and_never_release_cancelled_results() {
    let mut ui = Harness::new(settings());
    let (pid, _) = ui.connect(31, config("hold"));
    for (index, new_game) in [(0, true), (1, false)] {
        let old = ticket(31, index * 2 + 1, index * 2 + 1);
        let old_generation = ui.search(old, SearchLimits::Infinite);
        ui.thinking(31, old_generation);
        let boundary = ui.trace.len();
        ui.send(if new_game {
            BridgeCommand::NewGame { session: 31 }
        } else {
            BridgeCommand::Stop { session: 31 }
        });
        let next = ticket(31, index * 2 + 2, index * 2 + 2);
        let generation = ui.search(next, SearchLimits::Depth(9));
        ui.bestmove(31, generation);
        assert_ack_before_bestmove(&ui.trace, next, generation);
        assert!(!ui.trace[boundary..].iter().any(|event| matches!(event,
            BridgeEvent::Engine { event: EngineEvent::BestMove { generation, .. } | EngineEvent::SearchInfo { generation, .. }, .. }
                if *generation == old_generation
        )), "cancelled search must not enter the new position");
        let commands = sent(&ui.trace[boundary..], 31);
        if new_game {
            assert_order(
                &commands,
                &["stop", "isready", "ucinewgame", "isready", "go depth 9"],
            );
        } else {
            assert_order(&commands, &["stop", "isready", "go depth 9"]);
        }
        assert!(ui.trace[boundary..].iter().any(|event| matches!(event,
            BridgeEvent::Engine { event: EngineEvent::BestMove { best: Some(best), .. }, .. } if best == "b0c2"
        )));
    }
    ui.clean_shutdown(31, pid);
}

#[test]
fn invalid_search_failure_keeps_its_ticket_and_does_not_predict_a_generation() {
    let mut ui = Harness::new(settings());
    let (pid, handle) = ui.connect(41, config("hold"));
    let generation = ui.search(ticket(41, 1, 1), SearchLimits::Infinite);
    ui.thinking(41, generation);
    let invalid = ticket(41, 2, 2);
    let mut bad_request = request(SearchLimits::Depth(0));
    bad_request.fen = "invalid position".into();
    ui.send(BridgeCommand::Search {
        ticket: invalid,
        request: bad_request,
        multipv: 1,
    });
    ui.until("invalid request failure with ticket", |events| {
        events.iter().any(|event| matches!(event,
        BridgeEvent::CommandFailed { session: 41, ticket: Some(actual), .. } if *actual == invalid
    ))
    });
    assert_eq!(handle.latest_generation(), generation);
    assert!(!ui.trace.iter().any(|event| matches!(event,
        BridgeEvent::SearchAccepted { ticket: actual, .. } if *actual == invalid
    )));
    ui.send(BridgeCommand::Stop { session: 41 });
    let next = ticket(41, 3, 3);
    let generation = ui.search(next, SearchLimits::Depth(2));
    ui.bestmove(41, generation);
    assert_ack_before_bestmove(&ui.trace, next, generation);
    ui.shutdown();
    assert!(ui
        .trace
        .iter()
        .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
    assert_process_gone(pid);
}

#[test]
fn normal_ignored_quit_and_large_exit_logs_close_with_the_ui_paused() {
    for mode in ["normal", "ignore-quit", "quit-burst"] {
        let mut limits = settings();
        if mode == "quit-burst" {
            limits.quit_timeout = Duration::from_secs(2);
        }
        let mut ui = Harness::new(limits);
        let (pid, handle) = ui.connect(51, config(mode));
        ui.trace.clear();
        ui.send(BridgeCommand::Shutdown);
        assert!(ui
            .bridge
            .send(BridgeCommand::NewGame { session: 51 })
            .is_err());
        ui.pause_until_stopped(&handle);
        ui.until("shutdown after paused UI", |events| {
            events
                .iter()
                .any(|event| matches!(event, BridgeEvent::ShutdownComplete { .. }))
        });
        assert_clean_close(&ui.trace, 51);
        if mode == "quit-burst" {
            assert!(
                ui.trace.iter().any(|event| matches!(event,
                    BridgeEvent::Engine { event: EngineEvent::RawLog { line, .. }, .. }
                        if line == "info string mock quit-burst complete"
                )),
                "closing must continue draining the manager's public receiver"
            );
            assert!(ui.trace.iter().any(|event| matches!(event,
                BridgeEvent::Engine { event: EngineEvent::RawLog { line, .. }, .. }
                    if line.starts_with("info string mock quit-burst ") && line.len() == 4096
            )));
            assert!(
                ui.trace.iter().any(|event| matches!(
                    event,
                    BridgeEvent::Engine {
                        event: EngineEvent::Terminated(Some(0)),
                        ..
                    }
                )),
                "mock must finish its burst and exit normally"
            );
        }
        assert_process_gone(pid);
    }
}

#[test]
fn shutdown_bypasses_full_command_queue_and_reports_unconfirmed_cleanup_at_ten_seconds() {
    let mut limits = settings();
    limits.command_capacity = 8;
    limits.stop_timeout = Duration::from_secs(30);
    let mut ui = Harness::new(limits);
    let (pid, _) = ui.connect(61, config("ignore-stop"));
    let generation = ui.search(ticket(61, 1, 1), SearchLimits::Infinite);
    ui.thinking(61, generation);
    ui.send(BridgeCommand::Stop { session: 61 });
    ui.until("in-flight stop", |events| {
        sent(events, 61).contains(&"stop")
    });
    for request_id in 2..=9 {
        ui.send(BridgeCommand::Search {
            ticket: ticket(61, 2, request_id),
            request: request(SearchLimits::Depth(2)),
            multipv: 1,
        });
    }
    assert!(
        ui.bridge
            .send(BridgeCommand::NewGame { session: 61 })
            .is_err(),
        "bounded command queue must reject overflow"
    );
    let started = Instant::now();
    ui.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(13),
        "bridge must not await the manager's 30-second stop timeout"
    );
    assert!(ui.trace.iter().any(|event| matches!(event,
        BridgeEvent::ShutdownComplete { error: Some(error) }
            if error.contains("10-second") && error.contains("not confirmed")
    )));
    assert!(ui.trace.iter().any(|event| matches!(event,
        BridgeEvent::Disconnected { session: 61, error: Some(error) } if error.contains("not confirmed")
    )));
    for request_id in 2..=9 {
        let expected = ticket(61, 2, request_id);
        assert!(ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::CommandFailed { session: 61, ticket: Some(actual), .. } if *actual == expected
        )));
        assert!(!ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::SearchAccepted { ticket: actual, .. } if *actual == expected
        )));
    }
    // The bridge truthfully left cleanup unconfirmed at its deadline. The test
    // separately verifies that the session Drop fallback ultimately killed it.
    assert_process_gone(pid);
}

#[test]
fn dropping_bridge_never_waits_for_quit_or_for_a_surviving_handle() {
    let mut limits = settings();
    limits.quit_timeout = Duration::from_secs(2);
    let mut ui = Harness::new(limits);
    let (pid, handle) = ui.connect(71, config("ignore-quit"));
    let started = Instant::now();
    drop(ui);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "Drop must only request Shutdown"
    );
    assert_process_gone(pid);
    assert_eq!(handle.state(), EngineState::Stopped);
}

#[test]
fn multipv_tracks_explicit_configuration_and_serializes_stop_option_start_barriers() {
    let mut ui = Harness::new(settings());
    let mut mock = config("multipv");
    mock.args
        .push("--multipv-option=  mUlTiPv  type spin default 1 min 1 max 3".into());
    mock.args.push("--partial-info".into());
    mock.options.insert(" mUlTiPv ".into(), "3".into());
    let (pid, handle) = ui.connect(81, mock);
    // Ready confirms successful option operations, but their RawLog events
    // travel separately from the operation replies. Wait for the final Hash
    // barrier's received readyok before examining the complete wire trace.
    ui.until("Hash startup readiness trace", |events| {
        let Some(hash) = events.iter().position(|event| matches!(event,
            BridgeEvent::Engine { session: 81, event: EngineEvent::RawLog { direction: LogDir::Sent, line } }
                if line == "setoption name Hash value 32"
        )) else {
            return false;
        };
        events[hash + 1..].iter().any(|event| matches!(event,
            BridgeEvent::Engine { session: 81, event: EngineEvent::RawLog { direction: LogDir::Received, line } }
                if line == "readyok"
        ))
    });
    assert_order(
        &sent(&ui.trace, 81),
        &[
            "isready",
            "setoption name mUlTiPv value 3",
            "isready",
            "setoption name Threads value 1",
            "isready",
            "setoption name Hash value 32",
            "isready",
        ],
    );

    let first_output = ui.trace.len();
    let first = ticket(81, 1, 1);
    let first_generation = ui.search_multipv(first, SearchLimits::Infinite, 1);
    ui.all_pvs(81, first_generation, 1);
    ui.partial_burst_finished(81, first_generation, 1, first_output);
    assert_eq!(first_generation, handle.latest_generation());
    assert_ack_before_results(&ui.trace, first, first_generation);
    assert_order(
        &sent(&ui.trace, 81),
        &["setoption name mUlTiPv value 1", "isready", "go infinite"],
    );

    let boundary = ui.trace.len();
    let second = ticket(81, 2, 2);
    let second_generation = ui.search_multipv(second, SearchLimits::Infinite, 3);
    ui.all_pvs(81, second_generation, 3);
    ui.partial_burst_finished(81, second_generation, 3, boundary);
    assert!(second_generation > first_generation);
    assert_eq!(second_generation, handle.latest_generation());
    assert_ack_before_results(&ui.trace, second, second_generation);
    assert_order(
        &sent(&ui.trace[boundary..], 81),
        &[
            "stop",
            "isready",
            "setoption name mUlTiPv value 3",
            "isready",
            "go infinite",
        ],
    );
    assert!(!ui.trace[boundary..].iter().any(|event| matches!(event,
        BridgeEvent::Engine { event: EngineEvent::SearchInfo { generation, .. } | EngineEvent::BestMove { generation, .. }, .. }
            if *generation == first_generation
    )));

    let boundary = ui.trace.len();
    let third = ticket(81, 3, 3);
    let third_generation = ui.search_multipv(third, SearchLimits::Infinite, 3);
    ui.all_pvs(81, third_generation, 3);
    ui.partial_burst_finished(81, third_generation, 3, boundary);
    assert_ack_before_results(&ui.trace, third, third_generation);
    let commands = sent(&ui.trace[boundary..], 81);
    assert_order(&commands, &["stop", "isready", "go infinite"]);
    assert!(!commands
        .iter()
        .any(|line| line.to_ascii_lowercase().contains("setoption name multipv")));

    let boundary = ui.trace.len();
    ui.send(BridgeCommand::Stop { session: 81 });
    let play = ticket(81, 4, 4);
    let play_generation = ui.search_multipv(play, SearchLimits::Depth(7), 1);
    ui.bestmove(81, play_generation);
    ui.all_pvs(81, play_generation, 1);
    assert_ack_before_bestmove(&ui.trace, play, play_generation);
    assert_order(
        &sent(&ui.trace[boundary..], 81),
        &[
            "stop",
            "isready",
            "setoption name mUlTiPv value 1",
            "isready",
            "go depth 7",
        ],
    );
    assert_eq!(play_generation, handle.latest_generation());
    assert!(!ui.trace[boundary..].iter().any(|event| matches!(event,
        BridgeEvent::Engine { event: EngineEvent::SearchInfo { generation, info }, .. }
            if *generation == play_generation && info.multipv != 1
    )));
    ui.clean_shutdown(81, pid);
}

#[test]
fn every_immediate_pv_and_bestmove_follows_the_actual_search_ack() {
    let mut ui = Harness::new(settings());
    let mut mock = config("multipv");
    mock.args.push("--partial-info".into());
    let (pid, handle) = ui.connect(82, mock);
    for id in 1..=8 {
        let current = ticket(82, id, id);
        let generation = ui.search_multipv(current, SearchLimits::Depth(id as u32), 3);
        ui.bestmove(82, generation);
        ui.all_pvs(82, generation, 3);
        assert_eq!(generation, handle.latest_generation());
        assert_ack_before_bestmove(&ui.trace, current, generation);
    }
    assert_eq!(
        sent(&ui.trace, 82)
            .iter()
            .filter(|line| **line == "setoption name MultiPV value 3")
            .count(),
        1
    );
    ui.clean_shutdown(82, pid);
}

#[test]
fn unsupported_single_pv_needs_no_option_but_larger_and_zero_counts_fail_with_tickets() {
    let mut ui = Harness::new(settings());
    let mut mock = config("multipv");
    mock.args.push("--no-multipv".into());
    let (pid, handle) = ui.connect(83, mock);
    let generation = ui.search(ticket(83, 1, 1), SearchLimits::Depth(1));
    ui.bestmove(83, generation);
    for count in [0, 2, 3] {
        let invalid = ticket(83, 2, u64::from(count) + 2);
        ui.send(BridgeCommand::Search {
            ticket: invalid,
            request: request(SearchLimits::Depth(9)),
            multipv: count,
        });
        assert!(ui.failed(invalid).contains("MultiPV"));
        assert_eq!(handle.latest_generation(), generation);
        assert!(!ui.trace.iter().any(|event| matches!(event, BridgeEvent::SearchAccepted { ticket, .. } if *ticket == invalid)));
    }
    let commands = sent(&ui.trace, 83);
    assert!(!commands
        .iter()
        .any(|line| line.to_ascii_lowercase().contains("setoption name multipv")));
    assert!(!commands.contains(&"go depth 9"));
    ui.shutdown();
    assert!(ui
        .trace
        .iter()
        .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
    assert_process_gone(pid);
}

#[test]
fn advertised_multipv_type_positive_range_and_requested_count_are_validated() {
    for (metadata, count) in [
        ("MultiPV type spin default 1 min 1 max 2", 3),
        ("MultiPV type check default false", 1),
        ("MultiPV type spin default 1 min 0 max 3", 1),
    ] {
        let mut ui = Harness::new(settings());
        let mut mock = config("multipv");
        mock.args.push(format!("--multipv-option={metadata}"));
        let (pid, handle) = ui.connect(84, mock);
        assert!(ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::Engine { session: 84, event: EngineEvent::Ready { options, .. } }
                if options.iter().any(|option| option.name.trim().eq_ignore_ascii_case("MultiPV"))
        )), "this case must reach the bridge as advertised metadata: {metadata}");
        let before = handle.latest_generation();
        let invalid = ticket(84, 1, 1);
        ui.send(BridgeCommand::Search {
            ticket: invalid,
            request: request(SearchLimits::Depth(9)),
            multipv: count,
        });
        assert!(ui.failed(invalid).contains("MultiPV"));
        assert_eq!(handle.latest_generation(), before);
        let commands = sent(&ui.trace, 84);
        assert!(!commands
            .iter()
            .any(|line| line.contains("setoption name MultiPV")));
        assert!(!commands.contains(&"go depth 9"));
        ui.shutdown();
        assert_process_gone(pid);
    }
}

#[test]
fn discarded_multipv_metadata_allows_single_pv_but_rejects_multiple_pvs() {
    for metadata in [
        "MultiPV type spin default 1 min 3 max 1",
        "MultiPV type spin default 9 min 1 max 3",
    ] {
        let mut ui = Harness::new(settings());
        // The ordinary mock searches with one PV, while advertising malformed
        // metadata. Do not derive its actual count from an invalid default.
        let mut mock = config("normal");
        mock.args.push(format!("--multipv-option={metadata}"));
        let (pid, handle) = ui.connect(87, mock);
        let advertised = format!("option name {metadata}");
        assert!(ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::Engine { session: 87, event: EngineEvent::RawLog { direction: LogDir::Received, line } }
                if line == &advertised
        )), "the mock must emit the malformed declaration");
        assert!(ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::Engine { session: 87, event: EngineEvent::Ready { options, .. } }
                if !options.iter().any(|option| option.name.trim().eq_ignore_ascii_case("MultiPV"))
        )), "the parser must discard invalid Spin metadata: {metadata}");

        let single = ticket(87, 1, 1);
        let generation = ui.search_multipv(single, SearchLimits::Depth(1), 1);
        ui.bestmove(87, generation);
        ui.all_pvs(87, generation, 1);
        assert_eq!(generation, handle.latest_generation());
        assert_ack_before_bestmove(&ui.trace, single, generation);
        assert!(!ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::Engine { session: 87, event: EngineEvent::SearchInfo { generation: actual, info } }
                if *actual == generation && info.multipv != 1
        )));

        for count in [2, 3] {
            let invalid = ticket(87, 2, u64::from(count));
            ui.send(BridgeCommand::Search {
                ticket: invalid,
                request: request(SearchLimits::Depth(9)),
                multipv: count,
            });
            assert_eq!(
                ui.failed(invalid),
                format!("MultiPV {count} requires an engine advertising MultiPV")
            );
            assert_eq!(handle.latest_generation(), generation);
        }
        // Shutdown drains every remaining log before negative wire assertions.
        ui.shutdown();
        let commands = sent(&ui.trace, 87);
        assert_eq!(
            commands
                .iter()
                .filter(|line| line.starts_with("go "))
                .count(),
            1
        );
        assert!(commands.contains(&"go depth 1"));
        assert!(!commands
            .iter()
            .any(|line| line.to_ascii_lowercase().contains("setoption name multipv")));
        assert_eq!(
            ui.trace
                .iter()
                .filter(|event| matches!(event,
                    BridgeEvent::SearchAccepted { ticket, .. } if ticket.session == 87
                ))
                .count(),
            1
        );
        assert_eq!(
            ui.trace
                .iter()
                .filter(|event| matches!(event, BridgeEvent::CommandFailed { session: 87, .. }))
                .count(),
            2
        );
        assert!(ui.trace.iter().any(|event| matches!(
            event,
            BridgeEvent::Disconnected {
                session: 87,
                error: None
            }
        )));
        assert!(ui
            .trace
            .iter()
            .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
        assert_process_gone(pid);
    }
}

#[test]
fn explicit_multipv_requires_valid_metadata_before_any_option_write() {
    for (argument, value) in [
        ("--no-multipv", "1"),
        (
            "--multipv-option=MultiPV type spin default 1 min 1 max 2",
            "3",
        ),
        (
            "--multipv-option=MultiPV type spin default 1 min 1 max 3",
            "zero",
        ),
        ("--multipv-option=MultiPV type string default one", "1"),
        (
            "--multipv-option=MultiPV type spin default 1 min 3 max 1",
            "1",
        ),
        (
            "--multipv-option=MultiPV type spin default 9 min 1 max 3",
            "1",
        ),
    ] {
        let mut ui = Harness::new(settings());
        let mut mock = config("multipv");
        mock.args.push(argument.into());
        mock.options.insert(" MultiPV ".into(), value.into());
        ui.send(BridgeCommand::Connect {
            session: 85,
            config: mock,
        });
        ui.until("explicit MultiPV configuration rejection", |events| {
            events.iter().any(|event| {
                matches!(
                    event,
                    BridgeEvent::Disconnected {
                        session: 85,
                        error: Some(_)
                    }
                )
            })
        });
        let (pid, _) = ui.connected(85);
        assert!(ui.trace.iter().any(|event| matches!(event,
            BridgeEvent::CommandFailed { session: 85, ticket: None, error } if error.contains("MultiPV")
        )));
        assert!(!ui.trace.iter().any(|event| matches!(
            event,
            BridgeEvent::Engine {
                session: 85,
                event: EngineEvent::Ready { .. }
            }
        )));
        assert!(sent(&ui.trace, 85).contains(&"isready"));
        assert!(!sent(&ui.trace, 85)
            .iter()
            .any(|line| line.contains("setoption name MultiPV")));
        ui.shutdown();
        assert_process_gone(pid);
    }
}

#[test]
fn failed_multipv_option_barrier_reports_the_ticket_and_never_starts_its_search() {
    let mut limits = settings();
    limits.ready_timeout = Duration::from_millis(250);
    let mut ui = Harness::new(limits);
    let mut mock = config("multipv");
    mock.args.push("--ignore-multipv-ready".into());
    let (pid, _) = ui.connect(86, mock);
    let initial = ui.search(ticket(86, 1, 1), SearchLimits::Infinite);
    ui.all_pvs(86, initial, 1);
    let boundary = ui.trace.len();
    let failing = ticket(86, 2, 2);
    ui.send(BridgeCommand::Search {
        ticket: failing,
        request: request(SearchLimits::Depth(9)),
        multipv: 3,
    });
    assert!(ui.failed(failing).contains("readiness"));
    ui.shutdown();
    let commands = sent(&ui.trace[boundary..], 86);
    assert_order(
        &commands,
        &[
            "stop",
            "isready",
            "setoption name MultiPV value 3",
            "isready",
        ],
    );
    assert!(!commands.contains(&"go depth 9"));
    assert!(!ui.trace.iter().any(
        |event| matches!(event, BridgeEvent::SearchAccepted { ticket, .. } if *ticket == failing)
    ));
    assert!(!ui.trace[boundary..].iter().any(|event| matches!(event,
        BridgeEvent::Engine { event: EngineEvent::SearchInfo { generation, .. } | EngineEvent::BestMove { generation, .. }, .. }
            if *generation == initial
    )));
    assert_process_gone(pid);
}

#[test]
fn queued_searches_coalesce_and_rejected_send_does_not_replace_latest_intent() {
    let mut limits = settings();
    limits.command_capacity = 4;
    let mut ui = Harness::new(limits);
    let mut mock = config("normal");
    mock.args.push("--handshake-delay-ms=700".into());
    ui.send(BridgeCommand::Connect {
        session: 91,
        config: mock,
    });
    ui.until("in-flight handshake", |events| {
        sent(events, 91).contains(&"uci")
    });
    let obsolete = ticket(91, 1, 1);
    let latest = ticket(91, 2, 2);
    let rejected = ticket(91, 3, 3);
    ui.send(BridgeCommand::Search {
        ticket: obsolete,
        request: request(SearchLimits::Depth(13)),
        multipv: 1,
    });
    ui.send(BridgeCommand::Stop { session: 91 });
    ui.send(BridgeCommand::NewGame { session: 91 });
    ui.send(BridgeCommand::Search {
        ticket: latest,
        request: request(SearchLimits::Depth(17)),
        multipv: 1,
    });
    assert!(ui
        .bridge
        .send(BridgeCommand::Search {
            ticket: rejected,
            request: request(SearchLimits::Depth(19)),
            multipv: 1,
        })
        .unwrap_err()
        .contains("full"));
    assert!(ui.failed(obsolete).contains("superseded"));
    let generation = ui.accepted(latest);
    ui.bestmove(91, generation);
    let (pid, handle) = ui.connected(91);
    assert_eq!(generation, handle.latest_generation());
    assert_ack_before_bestmove(&ui.trace, latest, generation);
    let commands = sent(&ui.trace, 91);
    assert_order(&commands, &["ucinewgame", "isready", "go depth 17"]);
    assert!(!commands.contains(&"go depth 13") && !commands.contains(&"go depth 19"));
    assert!(!ui.trace.iter().any(|event| matches!(event,
        BridgeEvent::SearchAccepted { ticket, .. } if *ticket == obsolete || *ticket == rejected
    )));
    ui.shutdown();
    assert!(ui
        .trace
        .iter()
        .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
    assert_process_gone(pid);
}

#[test]
fn superseded_search_during_option_wait_does_not_start_and_controls_keep_order() {
    let mut ui = Harness::new(settings());
    let mut mock = config("multipv");
    mock.args.push("--multipv-ready-delay-ms=500".into());
    let (pid, handle) = ui.connect(92, mock);
    let first_generation = ui.search(ticket(92, 1, 1), SearchLimits::Infinite);
    ui.all_pvs(92, first_generation, 1);
    let boundary = ui.trace.len();
    let waiting = ticket(92, 2, 2);
    let queued = ticket(92, 3, 3);
    let current = ticket(92, 4, 4);
    ui.send(BridgeCommand::Search {
        ticket: waiting,
        request: request(SearchLimits::Depth(2)),
        multipv: 3,
    });
    ui.until("in-flight MultiPV barrier", |events| {
        sent(events, 92).contains(&"setoption name MultiPV value 3")
    });
    ui.send(BridgeCommand::Search {
        ticket: queued,
        request: request(SearchLimits::Depth(3)),
        multipv: 2,
    });
    ui.send(BridgeCommand::Stop { session: 92 });
    ui.send(BridgeCommand::NewGame { session: 92 });
    ui.send(BridgeCommand::Search {
        ticket: current,
        request: request(SearchLimits::Depth(4)),
        multipv: 3,
    });
    assert!(ui.failed(waiting).contains("superseded"));
    assert!(ui.failed(queued).contains("superseded"));
    let generation = ui.accepted(current);
    ui.bestmove(92, generation);
    ui.all_pvs(92, generation, 3);
    assert_eq!(generation, handle.latest_generation());
    assert_ack_before_bestmove(&ui.trace, current, generation);
    let commands = sent(&ui.trace[boundary..], 92);
    assert_order(
        &commands,
        &[
            "stop",
            "isready",
            "setoption name MultiPV value 3",
            "isready",
            "ucinewgame",
            "isready",
            "go depth 4",
        ],
    );
    assert_eq!(
        commands
            .iter()
            .filter(|line| **line == "setoption name MultiPV value 3")
            .count(),
        1
    );
    assert!(!commands.contains(&"setoption name MultiPV value 2"));
    assert!(!commands.contains(&"go depth 2") && !commands.contains(&"go depth 3"));
    assert!(!ui.trace[boundary..].iter().any(|event| matches!(event,
        BridgeEvent::Engine { event: EngineEvent::SearchInfo { generation, .. } | EngineEvent::BestMove { generation, .. }, .. }
            if *generation == first_generation
    )));
    ui.shutdown();
    assert!(ui
        .trace
        .iter()
        .any(|event| matches!(event, BridgeEvent::ShutdownComplete { error: None })));
    assert_process_gone(pid);
}

#[test]
fn shutdown_without_a_connection_is_idempotent() {
    let (sender, wake) = mpsc::sync_channel(1);
    let bridge = EngineBridge::spawn(Arc::new(move || {
        let _ = sender.try_send(());
    }))
    .unwrap();
    bridge.send(BridgeCommand::Shutdown).unwrap();
    bridge.send(BridgeCommand::Shutdown).unwrap();
    wake.recv_timeout(WAIT).expect("idle shutdown wakes the UI");
    let events = bridge.drain_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        BridgeEvent::ShutdownComplete { error: None }
    ));
    assert!(bridge.send(BridgeCommand::Stop { session: 1 }).is_err());
}
