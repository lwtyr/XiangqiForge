//! Isolated subprocess tests: no global environment or working-directory changes.
//! Every asynchronous operation is bounded, including process cleanup and queries.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::timeout;
use xiangqi_engine::{
    EngineCommand, EngineConfig, EngineEvent, EngineManager, EngineOptionKind, EngineSession,
    EngineState, LogDir, ManagerSettings, ProtocolKind, Score, SearchLimits, SearchRequest,
};

const WAIT: Duration = Duration::from_secs(8);
const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";
const RECEIVED_PREFIX: &str = "info string mock received=";

async fn bounded<T>(context: &str, future: impl Future<Output = T>) -> T {
    timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {context}"))
}

fn settings() -> ManagerSettings {
    ManagerSettings {
        uci_probe_timeout: Duration::from_millis(150),
        handshake_timeout: Duration::from_millis(1000),
        ready_timeout: Duration::from_millis(800),
        stop_timeout: Duration::from_millis(600),
        quit_timeout: Duration::from_millis(200),
        write_timeout: Duration::from_millis(800),
        ..ManagerSettings::default()
    }
}

fn config(mode: &str) -> EngineConfig {
    let mut config = EngineConfig::new("integration-mock", env!("CARGO_BIN_EXE_mock-engine"));
    config.protocol = ProtocolKind::Uci;
    config.args = vec![format!("--mode={mode}")];
    config
}

fn request(limits: SearchLimits) -> SearchRequest {
    SearchRequest {
        fen: START_FEN.to_owned(),
        moves: Vec::new(),
        limits,
        ban_moves: Vec::new(),
    }
}

async fn launch(config: EngineConfig, settings: ManagerSettings) -> EngineSession {
    bounded("launch", EngineManager::launch(config, settings, None))
        .await
        .expect("spawn mock engine")
}

async fn until(
    session: &mut EngineSession,
    trace: &mut Vec<EngineEvent>,
    context: &str,
    predicate: impl Fn(&EngineEvent) -> bool,
) {
    bounded(context, async {
        loop {
            let event = session.events.recv().await.unwrap_or_else(|| {
                panic!("event stream closed before {context}; trace: {trace:?}")
            });
            let matched = predicate(&event);
            trace.push(event);
            if matched {
                return;
            }
        }
    })
    .await;
}

async fn ready(session: &mut EngineSession, trace: &mut Vec<EngineEvent>) {
    until(session, trace, "Ready event", |event| {
        matches!(event, EngineEvent::Ready { .. })
    })
    .await;
}

async fn terminated(session: &mut EngineSession, trace: &mut Vec<EngineEvent>) {
    until(session, trace, "Terminated event", |event| {
        matches!(event, EngineEvent::Terminated(_))
    })
    .await;
}

fn sent(trace: &[EngineEvent]) -> Vec<&str> {
    trace
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RawLog {
                direction: LogDir::Sent,
                line,
            } => Some(line.as_str()),
            _ => None,
        })
        .collect()
}

fn received_commands(trace: &[EngineEvent]) -> Vec<&str> {
    trace
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RawLog {
                direction: LogDir::Received,
                line,
            } => line.strip_prefix(RECEIVED_PREFIX),
            _ => None,
        })
        .collect()
}

fn has_log(trace: &[EngineEvent], expected_direction: LogDir, expected: &str) -> bool {
    trace.iter().any(|event| {
        matches!(event, EngineEvent::RawLog { direction, line }
            if *direction == expected_direction && line == expected)
    })
}

fn assert_order(actual: &[&str], expected: &[&str]) {
    let mut start = 0;
    for expected in expected {
        let offset = actual[start..]
            .iter()
            .position(|actual| actual == expected)
            .unwrap_or_else(|| panic!("missing ordered command {expected:?} in {actual:?}"));
        start += offset + 1;
    }
}

fn assert_wire_order(trace: &[EngineEvent], expected: &[(LogDir, &str)]) {
    let actual: Vec<_> = trace
        .iter()
        .filter_map(|event| match event {
            EngineEvent::RawLog { direction, line } => Some((*direction, line.as_str())),
            _ => None,
        })
        .collect();
    let mut start = 0;
    for expected in expected {
        let offset = actual[start..]
            .iter()
            .position(|actual| actual == expected)
            .unwrap_or_else(|| panic!("missing ordered wire event {expected:?} in {actual:?}"));
        start += offset + 1;
    }
}

fn assert_failure(trace: &[EngineEvent], phase: &str) {
    assert!(
        trace.iter().any(|event| {
            matches!(event, EngineEvent::Error(message) if message.contains(phase))
        }),
        "missing {phase:?} error in {trace:?}"
    );
    assert!(trace.contains(&EngineEvent::StateChanged(EngineState::Crashed)));
    assert_eq!(
        trace
            .iter()
            .filter(|event| matches!(event, EngineEvent::Terminated(_)))
            .count(),
        1
    );
}

// Keep receiving while shutdown consumes the session, then drain to channel
// closure. This includes the terminal events and every wake callback.
async fn finish(mut session: EngineSession, trace: &mut Vec<EngineEvent>, success: bool) {
    let (_, replacement) = mpsc::unbounded_channel();
    let mut events = std::mem::replace(&mut session.events, replacement);
    let result = bounded("shutdown", session.shutdown()).await;
    if success {
        result.expect("healthy shutdown, including forced quit cleanup");
    } else {
        assert!(result.is_err(), "a failed worker must retain its error");
    }
    bounded("event stream closure", async {
        while let Some(event) = events.recv().await {
            trace.push(event);
        }
    })
    .await;
    assert_eq!(
        trace
            .iter()
            .filter(|event| matches!(event, EngineEvent::Terminated(_)))
            .count(),
        1,
        "exactly one terminal event: {trace:?}"
    );
    if success {
        assert!(
            !trace
                .iter()
                .any(|event| matches!(event, EngineEvent::Error(_))),
            "unexpected engine error: {trace:?}"
        );
    }
}

#[cfg(windows)]
async fn process_exists(pid: u32) -> bool {
    let mut command = Command::new("tasklist");
    command
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(0x0800_0000)
        .kill_on_drop(true);
    let output = bounded("tasklist for the mock PID", command.output())
        .await
        .expect("run the Windows system tasklist tool");
    assert!(output.status.success(), "tasklist failed: {output:?}");
    let expected = pid.to_string();
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',')
            .nth(1)
            .is_some_and(|field| field.trim().trim_matches('"') == expected)
    })
}

#[cfg(unix)]
async fn process_exists(pid: u32) -> bool {
    let output = bounded(
        "kill -0 for the mock PID",
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("query only this test's mock process");
    output.status.success()
}

async fn assert_process_gone(pid: u32) {
    // Dropping a session aborts its task; give the runtime a chance to perform
    // that cancellation before asserting that kill_on_drop took effect.
    bounded("mock process to exit", async {
        while process_exists(pid).await {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn uci_handshake_metadata_and_serialized_commands() {
    let mut session = launch(config("normal"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert_eq!(session.state(), EngineState::Ready);
    assert_eq!(session.handle.state(), EngineState::Ready);

    let (protocol, name, author, options) = trace
        .iter()
        .find_map(|event| match event {
            EngineEvent::Ready {
                protocol,
                name,
                author,
                options,
            } => Some((*protocol, name, author, options)),
            _ => None,
        })
        .unwrap();
    assert_eq!(protocol, ProtocolKind::Uci);
    assert_eq!(name, "XiangqiForge Mock");
    assert_eq!(author, "Integration Tests");
    assert_eq!(options.len(), 7);
    let option = |name: &str| {
        &options
            .iter()
            .find(|option| option.name == name)
            .unwrap()
            .kind
    };
    assert_eq!(
        option("Hash"),
        &EngineOptionKind::Spin {
            default: 16,
            min: 1,
            max: 1024
        }
    );
    assert_eq!(
        option("Ponder"),
        &EngineOptionKind::Check { default: false }
    );
    assert_eq!(
        option("Style"),
        &EngineOptionKind::Combo {
            default: "Balanced".to_owned(),
            vars: vec!["Balanced".to_owned(), "Very Aggressive".to_owned()],
        }
    );
    assert_eq!(
        option("EvalFile"),
        &EngineOptionKind::String {
            default: "mock.nnue".to_owned()
        }
    );
    assert_eq!(option("Clear Hash"), &EngineOptionKind::Button);
    assert!(has_log(&trace, LogDir::Received, "uciok"));
    assert!(has_log(&trace, LogDir::Received, "readyok"));

    let reply = bounded(
        "set option",
        session.handle.send(EngineCommand::SetOption {
            name: "Threads".to_owned(),
            value: "2".to_owned(),
        }),
    )
    .await
    .expect("set option succeeds");
    assert_eq!(reply, None);
    bounded("new game", session.handle.new_game())
        .await
        .expect("new game succeeds");
    bounded("quit", session.handle.quit())
        .await
        .expect("quit succeeds");
    finish(session, &mut trace, true).await;
    assert_order(
        &sent(&trace),
        &[
            "uci",
            "isready",
            "setoption name Threads value 2",
            "isready",
            "ucinewgame",
            "isready",
            "quit",
        ],
    );
    assert_order(
        &received_commands(&trace),
        &[
            "uci",
            "isready",
            "setoption name Threads value 2",
            "isready",
            "ucinewgame",
            "isready",
        ],
    );
}

#[tokio::test]
async fn explicit_ucci_uses_native_options_newgame_banmoves_and_clock() {
    let mut config = config("normal");
    config.protocol = ProtocolKind::Ucci;
    config.args.push("--protocol=ucci".to_owned());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert!(trace.iter().any(|event| {
        matches!(event, EngineEvent::Ready { protocol: ProtocolKind::Ucci, options, .. }
            if options.iter().any(|option| option.name == "Hash"))
    }));
    bounded("UCCI option", session.handle.set_option("Hash", "64"))
        .await
        .unwrap();
    bounded("UCCI new game", session.handle.new_game())
        .await
        .unwrap();
    let mut search = request(SearchLimits::Clock {
        wtime_ms: 10_000,
        btime_ms: 20_000,
        winc_ms: 100,
        binc_ms: 200,
    });
    search.ban_moves.push("a0a1".to_owned());
    let generation = bounded("UCCI search", session.handle.start_search(search))
        .await
        .unwrap();
    until(&mut session, &mut trace, "UCCI bestmove", |event| {
        matches!(event, EngineEvent::BestMove { generation: current, best: Some(best), .. }
            if *current == generation && best == "h2e2")
    })
    .await;
    finish(session, &mut trace, true).await;
    let position = format!("position fen {START_FEN}");
    assert_order(
        &received_commands(&trace),
        &[
            "ucci",
            "setoption Hash 64",
            "setoption newgame",
            &position,
            "banmoves a0a1",
            "go time 10 increment 1 opptime 20 oppincrement 1",
        ],
    );
    assert!(!sent(&trace).contains(&"uci"));
}

#[tokio::test]
async fn auto_detection_falls_back_to_ucci_in_the_same_process() {
    let mut config = config("normal");
    config.protocol = ProtocolKind::AutoDetect;
    config.args.push("--protocol=ucci".to_owned());
    let mut session = launch(config, settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert!(trace.iter().any(|event| {
        matches!(
            event,
            EngineEvent::Ready {
                protocol: ProtocolKind::Ucci,
                ..
            }
        )
    }));
    assert_eq!(session.process_id, pid);
    assert_order(&received_commands(&trace), &["uci", "ucci", "isready"]);
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn working_directory_defaults_to_executable_parent_and_honors_override() {
    let executable_parent = Path::new(env!("CARGO_BIN_EXE_mock-engine"))
        .parent()
        .unwrap()
        .to_path_buf();
    for override_dir in [None, Some(std::env::temp_dir())] {
        let expected = override_dir
            .clone()
            .unwrap_or_else(|| executable_parent.clone());
        let mut config = config("normal");
        config.working_dir = override_dir;
        let mut session = launch(config, settings()).await;
        let mut trace = Vec::new();
        ready(&mut session, &mut trace).await;
        let actual = trace
            .iter()
            .find_map(|event| match event {
                EngineEvent::RawLog {
                    direction: LogDir::Received,
                    line,
                } => line
                    .strip_prefix("info string mock cwd=")
                    .map(PathBuf::from),
                _ => None,
            })
            .expect("mock reports its actual working directory");
        assert_eq!(
            std::fs::canonicalize(actual).unwrap(),
            std::fs::canonicalize(expected).unwrap()
        );
        finish(session, &mut trace, true).await;
    }
}

#[tokio::test]
async fn configured_options_are_applied_in_order_before_the_ready_barrier() {
    let mut config = config("normal");
    // Intentionally insert in a different order from the BTreeMap wire order.
    config.options.insert("Threads".to_owned(), "4".to_owned());
    config
        .options
        .insert("Style".to_owned(), "Very Aggressive".to_owned());
    config.options.insert("Hash".to_owned(), "64".to_owned());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let actual = received_commands(&trace);
    let first_ready = actual.iter().position(|line| *line == "isready").unwrap();
    let options: Vec<_> = actual[..first_ready]
        .iter()
        .copied()
        .filter(|line| line.starts_with("setoption "))
        .collect();
    assert_eq!(
        options,
        [
            "setoption name Hash value 64",
            "setoption name Style value Very Aggressive",
            "setoption name Threads value 4",
        ]
    );
    assert!(has_log(&trace, LogDir::Received, "readyok"));
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn search_reports_typed_info_bestmove_and_its_generation() {
    let mut session = launch(config("normal"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let before = session.handle.latest_generation();
    let generation = bounded(
        "search command",
        session
            .handle
            .send(EngineCommand::StartSearch(request(SearchLimits::Depth(12)))),
    )
    .await
    .unwrap()
    .expect("StartSearch returns Some(generation)");
    assert!(generation > before);
    assert_eq!(session.handle.latest_generation(), generation);
    until(&mut session, &mut trace, "bestmove", |event| {
        matches!(event, EngineEvent::BestMove { generation: current, .. } if *current == generation)
    }).await;
    let info = trace
        .iter()
        .find_map(|event| match event {
            EngineEvent::SearchInfo {
                generation: current,
                info,
            } if *current == generation && info.depth == Some(12) => Some(info),
            _ => None,
        })
        .expect("typed search info");
    assert_eq!(info.score, Some(Score::Cp(34)));
    assert_eq!(info.seldepth, Some(18));
    assert_eq!(info.nodes, Some(1234));
    assert_eq!(info.nps, Some(24680));
    assert_eq!(info.time_ms, Some(50));
    assert_eq!(info.pv, ["h2e2", "h7e7"]);
    assert!(trace.contains(&EngineEvent::BestMove {
        generation,
        best: Some("h2e2".to_owned()),
        ponder: Some("h7e7".to_owned()),
    }));
    assert!(trace.contains(&EngineEvent::StateChanged(EngineState::Searching)));
    assert_eq!(session.state(), EngineState::Ready);
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn rapid_search_replacement_filters_old_output_and_waits_for_stop_barrier() {
    let mut session = launch(config("hold"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let old = bounded(
        "initial infinite search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "initial search info", |event| {
        matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == old && info.depth == Some(1))
    })
    .await;
    let boundary = trace.len();
    let handle = session.handle.clone();
    // On this current-thread runtime, join polls all submissions before the
    // worker resumes. Awaiting them one by one would test serialized searches,
    // not the queue's superseded-search behavior.
    let generations = bounded("rapid replacement acknowledgements", async {
        let results = tokio::join!(biased;
            handle.start_search(request(SearchLimits::Infinite)),
            handle.start_search(request(SearchLimits::Infinite)),
            handle.start_search(request(SearchLimits::Infinite)),
            handle.start_search(request(SearchLimits::Infinite)),
            handle.start_search(request(SearchLimits::Depth(22))),
        );
        [
            results.0.unwrap(),
            results.1.unwrap(),
            results.2.unwrap(),
            results.3.unwrap(),
            results.4.unwrap(),
        ]
    })
    .await;
    assert!(generations[0] > old);
    assert!(generations.windows(2).all(|pair| pair[0] < pair[1]));
    let latest = *generations.last().unwrap();
    assert_eq!(handle.latest_generation(), latest);
    until(
        &mut session,
        &mut trace,
        "latest bestmove",
        |event| matches!(event, EngineEvent::BestMove { generation, .. } if *generation == latest),
    )
    .await;
    for event in &trace[boundary..] {
        match event {
            EngineEvent::SearchInfo { generation, info } => {
                assert_eq!(*generation, latest, "stale search info: {event:?}");
                assert_ne!(info.depth, Some(99));
            }
            EngineEvent::BestMove {
                generation, best, ..
            } => {
                assert_eq!(*generation, latest, "stale bestmove: {event:?}");
                assert_eq!(best.as_deref(), Some("b0c2"));
            }
            _ => {}
        }
    }
    assert!(has_log(
        &trace[boundary..],
        LogDir::Received,
        "info depth 99 score cp -999 pv h2e2"
    ));
    assert!(has_log(
        &trace[boundary..],
        LogDir::Received,
        "bestmove h2e2 ponder h7e7"
    ));
    let position = format!("position fen {START_FEN}");
    assert_order(
        &received_commands(&trace),
        &["go infinite", "stop", "isready", &position, "go depth 22"],
    );
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn stop_invalidates_generation_without_applying_the_cancelled_bestmove() {
    let mut session = launch(config("hold"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let old = bounded(
        "infinite search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "initial search info", |event| {
        matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == old && info.depth == Some(1))
    })
    .await;
    let boundary = trace.len();
    let (stopped, cancelled_generation) = bounded("stop acknowledgement", async {
        tokio::join!(biased;
            session.handle.stop(),
            async {
                // stop's first poll enqueues the command, but the mock has not
                // returned its delayed bestmove or acknowledged the stop yet.
                let generation = session.handle.latest_generation();
                assert!(generation > old, "cancellation must invalidate on submission");
                generation
            },
        )
    })
    .await;
    stopped.unwrap();
    assert_eq!(session.handle.latest_generation(), cancelled_generation);
    until(&mut session, &mut trace, "Ready after stop", |event| {
        matches!(event, EngineEvent::StateChanged(EngineState::Ready))
    })
    .await;
    assert_eq!(session.state(), EngineState::Ready);
    assert!(has_log(
        &trace[boundary..],
        LogDir::Received,
        "bestmove h2e2 ponder h7e7"
    ));
    assert!(has_log(&trace[boundary..], LogDir::Received, "readyok"));
    assert!(!trace[boundary..].iter().any(|event| {
        matches!(
            event,
            EngineEvent::SearchInfo { .. } | EngineEvent::BestMove { .. }
        )
    }));
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn silent_handshake_times_out_asynchronously_and_reaps_the_process() {
    let mut config = config("silent");
    config.protocol = ProtocolKind::AutoDetect;
    let mut session = launch(config, settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "handshake");
    assert!(!trace
        .iter()
        .any(|event| matches!(event, EngineEvent::Ready { .. })));
    assert_order(&sent(&trace), &["uci", "ucci"]);
    assert_eq!(session.state(), EngineState::Crashed);
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn missing_readyok_times_out_without_reporting_ready() {
    let mut session = launch(config("ready-timeout"), settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "readiness");
    assert!(has_log(&trace, LogDir::Received, "uciok"));
    assert!(sent(&trace).contains(&"isready"));
    assert!(!trace
        .iter()
        .any(|event| matches!(event, EngineEvent::Ready { .. })));
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn ignored_stop_times_out_and_forces_process_cleanup() {
    let mut session = launch(config("ignore-stop"), settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    bounded(
        "infinite search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    let result = bounded("ignored stop", session.handle.stop()).await;
    assert!(
        result.is_err(),
        "ignored stop must fail its acknowledgement"
    );
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "stop");
    assert_order(&sent(&trace), &["go infinite", "stop", "quit"]);
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn ignored_quit_is_killed_and_shutdown_still_succeeds() {
    let mut session = launch(config("ignore-quit"), settings()).await;
    let pid = session.process_id;
    let handle = session.handle.clone();
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    finish(session, &mut trace, true).await;
    assert!(sent(&trace).contains(&"quit"));
    assert_eq!(handle.state(), EngineState::Stopped);
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn exit_code_seven_reports_error_and_terminal_status() {
    let mut session = launch(config("exit7"), settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    bounded(
        "crashing search",
        session
            .handle
            .start_search(request(SearchLimits::Depth(12))),
    )
    .await
    .unwrap();
    terminated(&mut session, &mut trace).await;
    assert!(
        trace.contains(&EngineEvent::Terminated(Some(7))),
        "trace: {trace:?}"
    );
    assert!(trace
        .iter()
        .any(|event| matches!(event, EngineEvent::Error(_))));
    assert_eq!(session.state(), EngineState::Crashed);
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn stderr_and_unicode_stdout_are_preserved_as_distinct_raw_logs() {
    let mut session = launch(config("normal"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    if !has_log(&trace, LogDir::Stderr, "mock stderr: 象棋引擎已启动") {
        until(&mut session, &mut trace, "Unicode stderr", |event| {
            matches!(event, EngineEvent::RawLog { direction: LogDir::Stderr, line }
                if line == "mock stderr: 象棋引擎已启动")
        })
        .await;
    }
    assert!(has_log(
        &trace,
        LogDir::Received,
        "info string mock unicode=象棋引擎，红先黑后"
    ));
    assert!(!has_log(
        &trace,
        LogDir::Received,
        "mock stderr: 象棋引擎已启动"
    ));
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn wake_callback_runs_once_for_every_delivered_event() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let mut session = bounded(
        "launch with wake callback",
        EngineManager::launch(config("normal"), settings(), Some(callback)),
    )
    .await
    .unwrap();
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let generation = bounded(
        "search with wake callback",
        session
            .handle
            .start_search(request(SearchLimits::Depth(12))),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "wake search result", |event| {
        matches!(event, EngineEvent::BestMove { generation: current, .. } if *current == generation)
    }).await;
    finish(session, &mut trace, true).await;
    assert!(trace.len() > 10);
    assert_eq!(calls.load(Ordering::SeqCst), trace.len());
}

#[tokio::test]
async fn injection_invalid_fen_and_illegal_moves_are_rejected_before_writing() {
    let mut session = launch(config("normal"), settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let initial_generation = session.handle.latest_generation();
    let boundary = trace.len();
    for (name, value) in [
        ("Hash\nquit", "16"),
        ("Hash", "16\rquit"),
        ("Hash", "16\0quit"),
        ("", "16"),
    ] {
        assert!(bounded(
            "reject option injection",
            session.handle.set_option(name, value)
        )
        .await
        .is_err());
    }
    let mut bad_fen = request(SearchLimits::Depth(12));
    bad_fen.fen = "9/9/9/9/9/9/9/9/9/9 w - - 0 1".to_owned();
    let mut injected_fen = request(SearchLimits::Depth(12));
    injected_fen.fen.push_str("\ngo infinite");
    let mut illegal_move = request(SearchLimits::Depth(12));
    illegal_move.moves.push("a0a9".to_owned());
    let mut injected_move = request(SearchLimits::Depth(12));
    injected_move.moves.push("h2e2\nquit".to_owned());
    let mut malformed_move = request(SearchLimits::Depth(12));
    malformed_move.moves.push("z0a1".to_owned());
    for search in [
        bad_fen,
        injected_fen,
        illegal_move,
        injected_move,
        malformed_move,
        request(SearchLimits::Depth(0)),
        request(SearchLimits::MoveTimeMs(0)),
    ] {
        assert!(
            bounded("reject invalid search", session.handle.start_search(search))
                .await
                .is_err()
        );
    }
    assert_eq!(session.handle.latest_generation(), initial_generation);
    // A valid command supplies a protocol barrier after every rejected call.
    bounded(
        "valid command after invalid input",
        session.handle.set_option("Hash", "32"),
    )
    .await
    .unwrap();
    finish(session, &mut trace, true).await;
    let actual = sent(&trace[boundary..]);
    assert_eq!(actual, ["setoption name Hash value 32", "isready", "quit"]);
    assert!(!received_commands(&trace)
        .iter()
        .any(|line| line.starts_with("position ") || line.starts_with("go ")));
}

#[tokio::test]
async fn dropping_session_kills_the_process_even_when_a_handle_survives() {
    let mut session = launch(config("ignore-quit"), settings()).await;
    let pid = session.process_id;
    let handle = session.handle.clone();
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    drop(session);
    bounded("surviving handle to observe Stopped", async {
        while handle.state() != EngineState::Stopped {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_process_gone(pid).await;
    assert!(
        bounded("closed handle after session drop", handle.new_game())
            .await
            .is_err()
    );
    assert_eq!(handle.state(), EngineState::Stopped);
}

#[tokio::test]
async fn rejected_uci_banmoves_preserve_the_active_search_and_generation() {
    for protocol in [ProtocolKind::Uci, ProtocolKind::AutoDetect] {
        let mut config = config("hold");
        config.protocol = protocol;
        let mut session = launch(config, settings()).await;
        let mut trace = Vec::new();
        ready(&mut session, &mut trace).await;
        let active = bounded(
            "active UCI search",
            session.handle.start_search(request(SearchLimits::Infinite)),
        )
        .await
        .unwrap();
        until(&mut session, &mut trace, "active search info", |event| {
            matches!(event, EngineEvent::SearchInfo { generation, info }
                if *generation == active && info.depth == Some(1))
        })
        .await;
        let boundary = trace.len();
        let mut invalid = request(SearchLimits::Depth(22));
        // This is a legal ICCS move; only UCI's lack of banmoves should reject it.
        invalid.ban_moves.push("a0a1".to_owned());
        let error = bounded("reject UCI banmoves", session.handle.start_search(invalid))
            .await
            .expect_err("UCI cannot encode banmoves");
        assert!(error.to_string().contains("banmoves"), "{error}");
        assert_eq!(session.handle.latest_generation(), active);
        assert_eq!(session.state(), EngineState::Searching);
        bounded("stop preserved UCI search", session.handle.stop())
            .await
            .unwrap();
        assert_eq!(session.state(), EngineState::Ready);
        finish(session, &mut trace, true).await;
        assert_eq!(sent(&trace[boundary..]), ["stop", "isready", "quit"]);
        assert!(has_log(
            &trace[boundary..],
            LogDir::Received,
            "bestmove h2e2 ponder h7e7"
        ));
    }
}

#[tokio::test]
async fn concurrent_pre_ready_invalid_search_does_not_supersede_a_valid_search() {
    let mut config = config("hold");
    config.args.push("--handshake-delay-ms=200".to_owned());
    let mut session = launch(config, settings()).await;
    let handle = session.handle.clone();
    assert_eq!(handle.latest_generation(), 0);
    assert_ne!(session.state(), EngineState::Ready);
    let mut invalid = request(SearchLimits::Depth(22));
    invalid.ban_moves.push("a0a1".to_owned());
    let (valid_result, invalid_result) = bounded("pre-Ready concurrent submissions", async {
        tokio::join!(biased;
            handle.start_search(request(SearchLimits::Infinite)),
            handle.start_search(invalid),
        )
    })
    .await;
    let active = valid_result.expect("valid request must start after handshake");
    let error = invalid_result.expect_err("invalid request must fail after protocol detection");
    assert!(error.to_string().contains("banmoves"), "{error}");
    assert_eq!(active, 1, "only the valid request may claim a generation");
    assert_eq!(handle.latest_generation(), active);
    let mut trace = Vec::new();
    until(
        &mut session,
        &mut trace,
        "pre-Ready submitted search info",
        |event| {
            matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == active && info.depth == Some(1))
        },
    )
    .await;
    assert!(trace
        .iter()
        .any(|event| matches!(event, EngineEvent::Ready { .. })));
    assert_eq!(session.state(), EngineState::Searching);
    bounded("stop pre-Ready submitted search", handle.stop())
        .await
        .unwrap();
    finish(session, &mut trace, true).await;
    assert_eq!(
        sent(&trace)
            .iter()
            .filter(|line| **line == "go infinite")
            .count(),
        1
    );
    assert!(!sent(&trace)
        .iter()
        .any(|line| line.starts_with("banmoves ") || *line == "go depth 22"));
}

#[tokio::test]
async fn explicit_eval_file_requires_an_advertised_option_during_handshake() {
    let mut config = config("normal");
    config.args.push("--no-evalfile".to_owned());
    // Resolution requires an existing file. The mock never reads weights, so
    // reuse its binary to exercise metadata rejection rather than missing-file validation.
    config.options.insert(
        "EvalFile".to_owned(),
        env!("CARGO_BIN_EXE_mock-engine").to_owned(),
    );
    let mut session = launch(config, settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "EvalFile");
    assert!(has_log(&trace, LogDir::Received, "uciok"));
    assert!(!trace
        .iter()
        .any(|event| matches!(event, EngineEvent::Ready { .. })));
    assert!(!sent(&trace)
        .iter()
        .any(|line| line.starts_with("setoption name EvalFile")));
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn ucci_timing_uses_default_seconds_or_startup_enabled_milliseconds() {
    for (advertised, explicit) in [(false, None), (true, None), (false, Some("1"))] {
        let mut config = config("normal");
        config.protocol = ProtocolKind::AutoDetect;
        config.args.push("--protocol=ucci".into());
        if advertised {
            config.args.push("--advertise-usemillisec".into());
        }
        if let Some(value) = explicit {
            config.options.insert(" useMilliSec ".into(), value.into());
        }
        let milliseconds = advertised || explicit.is_some();
        let mut session = launch(config, settings()).await;
        let mut trace = Vec::new();
        ready(&mut session, &mut trace).await;
        for limits in [
            SearchLimits::MoveTimeMs(1501),
            SearchLimits::Clock {
                wtime_ms: 1001,
                btime_ms: 2500,
                winc_ms: 0,
                binc_ms: 10,
            },
        ] {
            let mut search = request(limits);
            search.moves.push("h2e2".into());
            let generation = bounded("UCCI timed search", session.handle.start_search(search))
                .await
                .unwrap();
            until(&mut session, &mut trace, "UCCI timed result", |event| {
                matches!(event, EngineEvent::BestMove { generation: current, .. }
                    if *current == generation)
            })
            .await;
        }
        finish(session, &mut trace, true).await;
        if milliseconds {
            assert_order(
                &received_commands(&trace),
                &[
                    "setoption usemillisec true",
                    "isready",
                    "go time 1501 movestogo 1",
                    "go time 2500 increment 10 opptime 1001 oppincrement 0",
                ],
            );
        } else {
            assert!(!sent(&trace)
                .iter()
                .any(|line| line.starts_with("setoption usemillisec")));
            assert_order(
                &received_commands(&trace),
                &[
                    "go time 2 movestogo 1",
                    "go time 3 increment 1 opptime 2 oppincrement 0",
                ],
            );
        }
    }
}

#[tokio::test]
async fn ucci_seconds_reject_enabling_milliseconds_without_stopping_active_search() {
    let mut config = config("hold");
    config.protocol = ProtocolKind::Ucci;
    config.args.push("--protocol=ucci".into());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let active = bounded(
        "UCCI seconds active search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(
        &mut session,
        &mut trace,
        "UCCI seconds search info",
        |event| {
            matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == active && info.depth == Some(1))
        },
    )
    .await;
    let boundary = trace.len();
    for value in ["true", "1"] {
        let error = bounded(
            "reject UCCI unit change",
            session.handle.set_option("usemillisec", value),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("fixed at startup"));
        assert_eq!(session.handle.latest_generation(), active);
        assert_eq!(session.state(), EngineState::Searching);
    }
    bounded("stop UCCI seconds search", session.handle.stop())
        .await
        .unwrap();
    finish(session, &mut trace, true).await;
    assert_eq!(sent(&trace[boundary..]), ["stop", "isready", "quit"]);
}

#[tokio::test]
async fn ucci_startup_config_rejects_disabling_millisecond_units() {
    for protocol in [ProtocolKind::Ucci, ProtocolKind::AutoDetect] {
        for value in ["false", "0"] {
            let mut config = config("normal");
            config.protocol = protocol;
            config.args.extend([
                "--protocol=ucci".to_owned(),
                "--advertise-usemillisec".to_owned(),
            ]);
            config
                .options
                .insert("usemillisec".to_owned(), value.to_owned());
            let result = bounded(
                "launch with invalid UCCI time units",
                EngineManager::launch(config, settings(), None),
            )
            .await;
            match result {
                Err(error) => assert!(
                    error
                        .to_string()
                        .to_ascii_lowercase()
                        .contains("usemillisec"),
                    "unexpected startup rejection for {protocol:?}/{value}: {error}",
                ),
                Ok(mut session) => {
                    let pid = session.process_id;
                    let mut trace = Vec::new();
                    terminated(&mut session, &mut trace).await;
                    assert_failure(&trace, "usemillisec");
                    assert!(!trace
                        .iter()
                        .any(|event| matches!(event, EngineEvent::Ready { .. })));
                    assert!(!sent(&trace)
                        .iter()
                        .any(|line| line.starts_with("setoption usemillisec")));
                    finish(session, &mut trace, false).await;
                    assert_process_gone(pid).await;
                }
            }
        }
    }
}

#[tokio::test]
async fn ucci_runtime_rejection_preserves_generation_and_accepts_true_or_one() {
    for protocol in [ProtocolKind::Ucci, ProtocolKind::AutoDetect] {
        let mut config = config("hold");
        config.protocol = protocol;
        config.args.extend([
            "--protocol=ucci".to_owned(),
            "--advertise-usemillisec".to_owned(),
        ]);
        let mut session = launch(config, settings()).await;
        let mut trace = Vec::new();
        ready(&mut session, &mut trace).await;
        let option_boundary = trace.len();
        for value in ["true", "1"] {
            bounded(
                "enable UCCI milliseconds",
                session.handle.set_option("usemillisec", value),
            )
            .await
            .expect("true and 1 are supported");
        }
        let active = bounded(
            "active UCCI search",
            session.handle.start_search(request(SearchLimits::Infinite)),
        )
        .await
        .unwrap();
        until(
            &mut session,
            &mut trace,
            "active UCCI search info",
            |event| {
                matches!(event, EngineEvent::SearchInfo { generation, info }
                if *generation == active && info.depth == Some(1))
            },
        )
        .await;
        let boundary = trace.len();
        for value in ["false", "0"] {
            let error = bounded(
                "reject disabling UCCI milliseconds",
                session.handle.set_option("usemillisec", value),
            )
            .await
            .expect_err("UCCI clock commands require millisecond units");
            assert!(
                error
                    .to_string()
                    .to_ascii_lowercase()
                    .contains("usemillisec"),
                "{error}"
            );
            assert_eq!(session.handle.latest_generation(), active, "value={value}");
            assert_eq!(session.state(), EngineState::Searching);
        }
        bounded("stop preserved UCCI search", session.handle.stop())
            .await
            .unwrap();
        assert_eq!(session.state(), EngineState::Ready);
        finish(session, &mut trace, true).await;
        let unit_commands: Vec<_> = received_commands(&trace[option_boundary..])
            .into_iter()
            .filter(|line| line.starts_with("setoption usemillisec "))
            .collect();
        assert_eq!(unit_commands.len(), 2);
        // The public API accepts both spellings; the wire codec may normalize
        // numeric 1 to true before sending it to the engine.
        assert!(unit_commands.iter().all(|line| {
            matches!(
                *line,
                "setoption usemillisec true" | "setoption usemillisec 1"
            )
        }));
        assert_eq!(sent(&trace[boundary..]), ["stop", "isready", "quit"]);
    }
}

#[tokio::test]
async fn automatic_movetime_watchdog_terminates_an_unfinished_search() {
    let limits = settings();
    assert!(limits.search_timeout.is_none());
    let mut session = launch(config("ignore-stop"), limits).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let started = tokio::time::Instant::now();
    bounded(
        "default guarded finite search",
        session
            .handle
            .start_search(request(SearchLimits::MoveTimeMs(100))),
    )
    .await
    .unwrap();
    terminated(&mut session, &mut trace).await;
    assert!(started.elapsed() >= Duration::from_millis(5100));
    assert_failure(&trace, "search");
    assert!(sent(&trace).contains(&"go movetime 100"));
    assert!(!trace
        .iter()
        .any(|event| matches!(event, EngineEvent::BestMove { .. })));
    assert_eq!(session.state(), EngineState::Crashed);
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn explicit_search_timeout_overrides_the_automatic_movetime_watchdog() {
    let mut limits = settings();
    limits.search_timeout = Some(Duration::from_millis(100));
    let mut session = launch(config("ignore-stop"), limits).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    bounded(
        "explicitly guarded finite search",
        session
            .handle
            .start_search(request(SearchLimits::MoveTimeMs(30_000))),
    )
    .await
    .unwrap();
    // WAIT is eight seconds, well below the automatic 35-second deadline.
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "search");
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn configured_search_timeout_terminates_an_unfinished_search() {
    let mut settings = settings();
    settings.search_timeout = Some(Duration::from_millis(600));
    let mut session = launch(config("hold"), settings).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let generation = bounded(
        "guarded infinite search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "guarded search info", |event| {
        matches!(event, EngineEvent::SearchInfo { generation: current, info }
            if *current == generation && info.depth == Some(1))
    })
    .await;
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "search");
    assert!(!trace
        .iter()
        .any(|event| matches!(event, EngineEvent::BestMove { .. })));
    assert_eq!(session.state(), EngineState::Crashed);
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn quit_drains_large_output_and_preserves_the_successful_exit_code() {
    let mut settings = settings();
    settings.quit_timeout = Duration::from_secs(2);
    let mut session = launch(config("quit-burst"), settings).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    finish(session, &mut trace, true).await;
    assert!(
        trace.contains(&EngineEvent::Terminated(Some(0))),
        "the mock must finish all 512 output lines and exit normally, without forced termination"
    );
    assert!(trace.iter().any(|event| {
        matches!(event, EngineEvent::RawLog { direction: LogDir::Received, line }
            if line.starts_with("info string mock quit-burst 000 ") && line.len() == 8192)
    }));
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn replacement_search_waits_for_the_delayed_second_readyok() {
    let mut config = config("hold");
    config.args.push("--second-ready-delay-ms=200".to_owned());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let old = bounded(
        "original infinite search",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "original search info", |event| {
        matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == old && info.depth == Some(1))
    })
    .await;
    let boundary = trace.len();
    let new = bounded(
        "replacement with delayed ready barrier",
        session
            .handle
            .start_search(request(SearchLimits::Depth(22))),
    )
    .await
    .unwrap();
    until(
        &mut session,
        &mut trace,
        "replacement bestmove",
        |event| matches!(event, EngineEvent::BestMove { generation, .. } if *generation == new),
    )
    .await;
    let position = format!("position fen {START_FEN}");
    assert_wire_order(
        &trace[boundary..],
        &[
            (LogDir::Sent, "stop"),
            (LogDir::Received, "bestmove h2e2 ponder h7e7"),
            (LogDir::Sent, "isready"),
            (LogDir::Received, "readyok"),
            (LogDir::Sent, &position),
            (LogDir::Sent, "go depth 22"),
            (LogDir::Received, "bestmove b0c2 ponder b9c7"),
        ],
    );
    for event in &trace[boundary..] {
        if let EngineEvent::SearchInfo { generation, .. }
        | EngineEvent::BestMove { generation, .. } = event
        {
            assert_eq!(*generation, new);
        }
    }
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn missing_second_readyok_blocks_replacement_and_times_out_cleanly() {
    let mut config = config("hold");
    config.args.push("--ignore-second-ready".to_owned());
    let mut session = launch(config, settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    let old = bounded(
        "original search before missing barrier",
        session.handle.start_search(request(SearchLimits::Infinite)),
    )
    .await
    .unwrap();
    until(&mut session, &mut trace, "original search info", |event| {
        matches!(event, EngineEvent::SearchInfo { generation, info }
            if *generation == old && info.depth == Some(1))
    })
    .await;
    let boundary = trace.len();
    let error = bounded(
        "replacement with missing readyok",
        session
            .handle
            .start_search(request(SearchLimits::Depth(22))),
    )
    .await
    .expect_err("missing readyok must fail the replacement");
    assert!(error.to_string().contains("readiness"), "{error}");
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "readiness");
    assert!(has_log(
        &trace[boundary..],
        LogDir::Received,
        "bestmove h2e2 ponder h7e7"
    ));
    assert!(!has_log(&trace[boundary..], LogDir::Received, "readyok"));
    assert_eq!(sent(&trace[boundary..]), ["stop", "isready", "quit"]);
    assert!(!trace[boundary..].iter().any(|event| {
        matches!(
            event,
            EngineEvent::SearchInfo { .. } | EngineEvent::BestMove { .. }
        )
    }));
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}

#[tokio::test]
async fn advertised_xiangqi_variant_is_enabled_before_initial_readiness() {
    let mut config = config("normal");
    config.protocol = ProtocolKind::AutoDetect;
    config.args.push("--advertise-variant".to_owned());
    assert!(config.options.is_empty());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert!(trace.iter().any(|event| {
        matches!(event, EngineEvent::Ready { options, .. }
            if options.iter().any(|option| option.name == "UCI_Variant"))
    }));
    assert_wire_order(
        &trace,
        &[
            (LogDir::Received, "uciok"),
            (LogDir::Sent, "setoption name UCI_Variant value xiangqi"),
            (LogDir::Sent, "isready"),
            (LogDir::Received, "readyok"),
        ],
    );
    assert_order(
        &received_commands(&trace),
        &["setoption name UCI_Variant value xiangqi", "isready"],
    );
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn advertised_ucci_milliseconds_are_enabled_before_initial_readiness() {
    let mut config = config("normal");
    config.protocol = ProtocolKind::AutoDetect;
    config.args.extend([
        "--protocol=ucci".to_owned(),
        "--advertise-usemillisec".to_owned(),
    ]);
    assert!(config.options.is_empty());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert!(trace.iter().any(|event| {
        matches!(event, EngineEvent::Ready { protocol: ProtocolKind::Ucci, options, .. }
            if options.iter().any(|option| option.name == "usemillisec"))
    }));
    assert_wire_order(
        &trace,
        &[
            (LogDir::Received, "ucciok"),
            (LogDir::Sent, "setoption usemillisec true"),
            (LogDir::Sent, "isready"),
            (LogDir::Received, "readyok"),
        ],
    );
    assert_order(
        &received_commands(&trace),
        &["setoption usemillisec true", "isready"],
    );
    finish(session, &mut trace, true).await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_engine_process_has_no_console_window() {
    let mut config = config("normal");
    config.args.push("--check-console".to_owned());
    let mut session = launch(config, settings()).await;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    assert!(
        has_log(&trace, LogDir::Received, "info string mock console=none"),
        "CREATE_NO_WINDOW must leave GetConsoleWindow null in the engine process"
    );
    finish(session, &mut trace, true).await;
}

#[tokio::test]
async fn oversized_unicode_line_reports_error_and_cleans_up_without_panicking() {
    let mut session = launch(config("long-line"), settings()).await;
    let pid = session.process_id;
    let mut trace = Vec::new();
    ready(&mut session, &mut trace).await;
    bounded(
        "oversized output search",
        session
            .handle
            .start_search(request(SearchLimits::Depth(12))),
    )
    .await
    .unwrap();
    terminated(&mut session, &mut trace).await;
    assert_failure(&trace, "line");
    finish(session, &mut trace, false).await;
    assert_process_gone(pid).await;
}
