use super::*;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use xiangqi_core::{DrawReason, GameOutcome, Piece, PieceKind, Position, WinReason, STARTPOS_FEN};
use xiangqi_engine::{EngineConfig, EngineOptionMeta, Score, SearchInfo};

use crate::engine_bridge::SearchTicket;
use crate::state::{GameStatus, HistoryPly, MatchOutcome};

fn app() -> XiangqiApp {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir()
        .join(format!(
            "xiangqiforge-app-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ))
        .join("engines.toml");
    assert!(!path.parent().unwrap().exists());
    // An explicit missing path prevents loading the user's normal catalog or
    // UI preferences. Construct the sidecar before EngineSettings takes path.
    let ui_settings = UiSettings::new(Some(&path));
    let audio = AudioPlayer::silent();
    audio.set_settings(
        ui_settings.values.sound_enabled,
        ui_settings.values.sound_volume,
    );
    // Nothing in this fixture writes settings or starts an audio device,
    // bridge, or process. Explicit preference-change tests clean up their files.
    XiangqiApp {
        game: GameState::default(),
        bridge: None,
        session: 7,
        handle: None,
        connection: ConnectionState::Disconnected,
        engine_state: None,
        engine_ready: false,
        ready_received: false,
        engine_name: None,
        engine_author: String::new(),
        engine_protocol: None,
        process_id: None,
        settings: EngineSettings::new(Some(path), None),
        ui_settings,
        audio,
        audio_notice: None,
        engine_file_picker: None,
        move_time_ms: 1000,
        flipped: false,
        auto_search: false,
        analysis_running: false,
        multipv: 3,
        multipv_range: None,
        analysis: AnalysisState::default(),
        error: None,
        font_warning: None,
        logs: LogStore::default(),
        follow_logs: true,
        logs_expanded: false,
        close_state: CloseState::Open,
        match_game: None,
        match_setup: MatchSetup::default(),
        desired_run: None,
        restarting: false,
        run_sequence: 0,
        active_run_sequence: None,
        deferred_action: None,
        interactive_retiring: false,
        interactive_shutdown: None,
        editor: None,
        editor_sequence: 0,
    }
}

fn fixture_config(app: &XiangqiApp, id: &str) -> EngineConfig {
    let directory = app.settings.path.as_ref().unwrap().parent().unwrap();
    assert!(!directory.exists());
    // Valid configuration data with a deliberately absent absolute executable.
    // Reconciliation is blocked separately; even a broken guard cannot run a
    // user's executable or resolve a command from PATH.
    EngineConfig::new(id, directory.join(format!("{id}.exe")))
}

fn configure_draft(app: &mut XiangqiApp) -> EngineConfig {
    let config = fixture_config(app, "draft");
    app.settings.draft.set_executable(config.executable);
    app.settings.draft.name = "unsaved draft".into();
    app.settings.draft.protocol = ProtocolKind::Ucci;
    app.settings.draft.threads = "2".into();
    app.settings.connection_config().unwrap()
}

fn match_config(app: &XiangqiApp) -> MatchConfig {
    MatchConfig {
        red: fixture_config(app, "red"),
        black: fixture_config(app, "black"),
        move_time_ms: 100,
        max_plies: 20,
    }
}

fn hold_retirement(app: &mut XiangqiApp) {
    // A lifecycle marker prevents request_run from launching any replacement.
    app.interactive_retiring = true;
    app.connection = ConnectionState::Disconnecting;
}

fn install_idle_bridge(app: &mut XiangqiApp) {
    // Never send Connect. This provides a real command queue but no process or
    // EngineHandle. Rendering frames deliberately do not drain its async errors.
    app.bridge = Some(EngineBridge::spawn(Arc::new(|| {})).unwrap());
    assert!(app.handle.is_none());
    assert!(app.process_id.is_none());
}

fn install_running_single_engine(app: &mut XiangqiApp, side: Color) {
    let config = configure_draft(app);
    install_idle_bridge(app);
    app.game
        .set_engine_control([side == Color::Red, side == Color::Black]);
    app.desired_run = Some(RunRequest::Play { side, config });
    app.run_sequence = 1;
    app.active_run_sequence = Some(1);
    app.connection = ConnectionState::Connected;
    app.engine_ready = true;
    app.ready_received = true;
    app.auto_search = true;
}

fn install_retiring_match(app: &mut XiangqiApp) {
    let config = match_config(app);
    let sessions = [app.session + 1, app.session + 2];
    app.session = sessions[1];
    assert!(app.game.start_match(sessions));
    app.desired_run = Some(RunRequest::Match(config.clone()));
    app.run_sequence = 1;
    app.active_run_sequence = Some(1);
    app.match_game = Some(MatchGame::test_retiring(config, sessions));
    assert!(app.match_game.as_ref().unwrap().busy());
    assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
}

fn complete_match_side(
    app: &mut XiangqiApp,
    side: Color,
    error: Option<&str>,
    ctx: &egui::Context,
) {
    app.match_game.as_mut().unwrap().test_shutdown_complete(
        side,
        error.map(str::to_owned),
        &mut app.game,
    );
    app.drain_match_events(ctx);
    app.reconcile_control(ctx);
}

fn complete_retirement(app: &mut XiangqiApp, ctx: &egui::Context) {
    // Same callback as BridgeEvent::ShutdownComplete, followed by the normal
    // reconciliation step. Tests call this only for a marker/no-process bridge.
    app.complete_interactive_shutdown(None);
    app.reconcile_control(ctx);
}

fn assert_no_executor(app: &XiangqiApp) {
    assert!(app.bridge.is_none());
    assert!(app.match_game.is_none());
    assert!(app.handle.is_none());
    assert!(app.process_id.is_none());
    assert!(!app
        .settings
        .path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .exists());
}

fn mainline(app: &mut XiangqiApp) -> Vec<Position> {
    assert_eq!(app.game.engine_control(), [false, false]);
    let mut positions = vec![app.game.position.clone()];
    for text in ["h2e2", "h7e7", "h0g2", "h9g7"] {
        app.game.play_user(text.parse().unwrap()).unwrap();
        // Setup commits are not app events; consume their feedback so a later
        // action cannot accidentally inherit an unreported fixture move.
        assert!(app.game.take_move_feedback().is_some());
        positions.push(app.game.position.clone());
    }
    positions
}

fn seed_analysis(app: &mut XiangqiApp) -> SearchTicket {
    let (ticket, _) = app.game.prepare_analysis(app.session).unwrap();
    assert!(app.game.acknowledge_search(ticket, ticket.request));
    let mv = app.game.position.legal_moves()[0];
    app.analysis.begin(&app.game.position);
    app.analysis.update(&SearchInfo {
        depth: Some(12),
        seldepth: Some(19),
        score: Some(Score::Cp(987)),
        nps: Some(123_456),
        hashfull: Some(250),
        pv: vec![mv.to_iccs()],
        ..SearchInfo::default()
    });
    assert!(app.analysis.primary_score().is_some());
    assert_eq!(app.analysis.arrows().len(), 1);
    ticket
}

fn assert_cleared(app: &XiangqiApp) {
    assert!(app.game.pending.is_none());
    assert!(app.analysis.lines().is_empty());
    assert!(app.analysis.primary_score().is_none());
    assert!(app.analysis.arrows().is_empty());
    assert_eq!((app.analysis.depth, app.analysis.seldepth), (None, None));
    assert_eq!((app.analysis.nps, app.analysis.hashfull), (None, None));
}

fn assert_paused(app: &XiangqiApp) {
    assert_eq!(app.game.engine_control(), [false, false]);
    assert!(app.desired_run.is_none());
    assert!(!app.auto_search);
    assert!(!app.analysis_running);
    assert_cleared(app);
}

// Deliberately excludes ownership, revision, and attached worker sessions:
// changing intent invalidates tickets, but must preserve all chess state.
#[derive(Debug, PartialEq, Eq)]
struct LiveGameSnapshot {
    position: Position,
    repetition: Vec<u64>,
    history: Vec<HistoryPly>,
    cursor: usize,
    in_variation: bool,
    last_move: Option<xiangqi_core::Move>,
    last_notation: Option<String>,
    status: GameStatus,
    match_outcome: Option<MatchOutcome>,
}

fn live_snapshot(app: &XiangqiApp) -> LiveGameSnapshot {
    LiveGameSnapshot {
        position: app.game.position.clone(),
        repetition: app.game.position.history_hashes().to_vec(),
        history: app.game.history().to_vec(),
        cursor: app.game.cursor(),
        in_variation: app.game.in_variation(),
        last_move: app.game.last_move,
        last_notation: app.game.last_notation.clone(),
        status: app.game.status,
        match_outcome: app.game.match_outcome().cloned(),
    }
}

fn request_snapshot(request: &Option<RunRequest>) -> Option<String> {
    request.as_ref().map(|request| match request {
        RunRequest::Connected(config) => format!("connected {config:?}"),
        RunRequest::Play { side, config } => format!("play {side:?} {config:?}"),
        RunRequest::Analysis(config) => format!("analysis {config:?}"),
        RunRequest::Match(config) => format!("match {config:?}"),
    })
}

fn frame(app: &mut XiangqiApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    frame_at_size(app, ctx, egui::vec2(1200.0, 1200.0), events)
}

fn frame_at_size(
    app: &mut XiangqiApp,
    ctx: &egui::Context,
    size: egui::Vec2,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ctx| {
            // Match production paint order. This is a rendering-only frame:
            // never drain workers, reconcile, or prepare an engine search here.
            app.top_panel(ctx);
            app.log_panel(ctx);
            app.control_panel(ctx);
            app.board_panel(ctx);
        },
    )
}

fn settled_frame(app: &mut XiangqiApp, ctx: &egui::Context) -> egui::FullOutput {
    // TopBottomPanel starts with a one-row clip until its first layout records
    // the actual height. Let that layout finish before inspecting or targeting
    // the one-row toolbar. Both frames are paint-only; input frames stay single
    // so same-frame board/analysis assertions still observe the release frame.
    frame(app, ctx, vec![]);
    frame(app, ctx, vec![])
}

fn text_centers(output: &egui::FullOutput, expected: &str) -> Vec<egui::Pos2> {
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == expected => {
                Some(text.pos + text.galley.size() / 2.0)
            }
            _ => None,
        })
        .collect()
}

fn text_center(output: &egui::FullOutput, expected: &str) -> Option<egui::Pos2> {
    text_centers(output, expected).into_iter().next()
}

fn click_control(app: &mut XiangqiApp, ctx: &egui::Context, label: &str) -> egui::FullOutput {
    let output = settled_frame(app, ctx);
    let centers = text_centers(&output, label);
    assert_eq!(centers.len(), 1, "expected one visible {label} control");
    let at = centers[0];
    let event = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    };
    frame(app, ctx, vec![egui::Event::PointerMoved(at), event(true)]);
    frame(app, ctx, vec![egui::Event::PointerMoved(at), event(false)])
}

fn production_context() -> egui::Context {
    let ctx = egui::Context::default();
    install_style(&ctx);
    // Match real Chinese text metrics where a supported system font exists;
    // fontless platforms keep the same fallback as production.
    let _ = fonts::install(&ctx);
    ctx
}

fn settled_frame_at_size(
    app: &mut XiangqiApp,
    ctx: &egui::Context,
    size: egui::Vec2,
) -> egui::FullOutput {
    // Finish panel measurement and the production collapsing-header animation.
    // Every frame remains render-only, including when the pointer is held.
    for _ in 0..12 {
        frame_at_size(app, ctx, size, vec![]);
    }
    frame_at_size(app, ctx, size, vec![])
}

fn pointer_button(at: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::default(),
    }
}

fn visible_text_rect(output: &egui::FullOutput, expected: &str) -> egui::Rect {
    let matches: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == expected => {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                shape.clip_rect.contains_rect(rect).then_some(rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly one unclipped {expected}"
    );
    matches[0]
}

fn painted_button(output: &egui::FullOutput, label: &str) -> (egui::Rect, Color32) {
    let text = visible_text_rect(output, label);
    output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect)
                if rect.rect.contains_rect(text) && shape.clip_rect.contains_rect(rect.rect) =>
            {
                Some((rect.rect, rect.fill))
            }
            _ => None,
        })
        .min_by(|a, b| a.0.area().total_cmp(&b.0.area()))
        .unwrap_or_else(|| panic!("missing visible button background for {label}"))
}

fn click_control_at_size(
    app: &mut XiangqiApp,
    ctx: &egui::Context,
    size: egui::Vec2,
    label: &str,
) -> egui::FullOutput {
    let output = settled_frame_at_size(app, ctx, size);
    let at = visible_text_rect(&output, label).center();
    frame_at_size(
        app,
        ctx,
        size,
        vec![egui::Event::PointerMoved(at), pointer_button(at, true)],
    );
    frame_at_size(
        app,
        ctx,
        size,
        vec![egui::Event::PointerMoved(at), pointer_button(at, false)],
    )
}

fn ready_event() -> EngineEvent {
    EngineEvent::Ready {
        protocol: ProtocolKind::Ucci,
        name: "ready fixture".into(),
        author: "fixture author".into(),
        options: vec![EngineOptionMeta {
            name: " MultiPV ".into(),
            kind: EngineOptionKind::Spin {
                default: 1,
                min: 1,
                max: 8,
            },
        }],
    }
}

fn saved_match(app: &mut XiangqiApp) {
    mainline(app);
    assert!(app.game.start_match([app.session + 1, app.session + 2]));
    assert!(app.game.finish_match(MatchOutcome::Stopped));
    assert_eq!(app.game.engine_control(), [false, false]);
}

fn pending_file_picker(app: &mut XiangqiApp) -> mpsc::Sender<Option<PathBuf>> {
    let (sender, receiver) = mpsc::channel();
    app.engine_file_picker = Some(receiver);
    sender
}

fn finish_close_frame(app: &mut XiangqiApp, ctx: &egui::Context) -> egui::FullOutput {
    ctx.run(egui::RawInput::default(), |ctx| app.finish_close(ctx))
}

fn request_close_frame(app: &mut XiangqiApp, ctx: &egui::Context) -> egui::FullOutput {
    let mut input = egui::RawInput::default();
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    ctx.run(input, |ctx| app.handle_close_request(ctx))
}

fn requests_close(output: &egui::FullOutput) -> bool {
    output.viewport_output.values().any(|viewport| {
        viewport
            .commands
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::Close))
    })
}

#[test]
fn manual_start_needs_no_engine_and_toolbar_owns_all_four_control_states() {
    let mut app = app();
    let ctx = egui::Context::default();
    assert_eq!(app.game.engine_control(), [false, false]);
    assert!(app.can_move());
    mainline(&mut app);
    let live = live_snapshot(&app);
    configure_draft(&mut app);
    hold_retirement(&mut app);
    for (label, expected) in [
        ("引擎持红", [true, false]),
        ("引擎持黑", [true, true]),
        ("引擎持红", [false, true]),
        ("引擎持黑", [false, false]),
    ] {
        let sequence = app.run_sequence;
        click_control(&mut app, &ctx, label);
        assert_eq!(app.game.engine_control(), expected);
        assert_eq!(app.run_sequence, sequence + 1);
        assert!(app.restarting);
        assert_eq!(live_snapshot(&app), live);
        assert_eq!(app.session, 7);
        assert!(app.error.is_none());
        assert_no_executor(&app);
    }
    complete_retirement(&mut app, &ctx);
    assert!(!app.restarting);
    assert!(app.active_run_sequence.is_none());
    assert_paused(&app);
    assert!(app.can_move());
    assert_eq!(live_snapshot(&app), live);
    assert_no_executor(&app);
}

#[test]
fn top_toolbar_has_one_undo_flip_and_editor_and_no_mode_buttons() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    for controls in [[false, false], [true, false], [false, true], [true, true]] {
        app.game.set_engine_control(controls);
        let output = settled_frame(&mut app, &ctx);
        for label in ["引擎持红", "引擎持黑", "悔棋", "翻转棋盘", "编辑局面"] {
            let centers = text_centers(&output, label);
            assert_eq!(centers.len(), 1, "duplicate or missing {label}");
            assert!(
                centers[0].y < 160.0,
                "{label} must remain in the top toolbar"
            );
        }
        for label in [
            "人机对弈",
            "复盘分析",
            "机机对战",
            "开始对战",
            "停止对战",
            "棋盘翻转",
            "翻转",
        ] {
            assert!(
                text_center(&output, label).is_none(),
                "obsolete control {label}"
            );
        }
    }
    app.game.set_engine_control([false, false]);
    let before = live_snapshot(&app);
    click_control(&mut app, &ctx, "翻转棋盘");
    assert!(app.flipped);
    assert_eq!(live_snapshot(&app), before);
    click_control(&mut app, &ctx, "编辑局面");
    assert!(app.editor.is_some());
    let output = frame(&mut app, &ctx, vec![]);
    for label in ["悔棋", "翻转棋盘", "编辑局面"] {
        assert_eq!(text_centers(&output, label).len(), 1);
    }
    assert!(text_center(&output, "翻转").is_none());
    assert_eq!(live_snapshot(&app), before);
}

#[test]
fn each_side_uses_its_saved_config_or_current_draft_snapshot() {
    for saved_side in [None, Some(Color::Red), Some(Color::Black)] {
        let mut app = app();
        let ctx = egui::Context::default();
        let draft = configure_draft(&mut app);
        let mut saved = fixture_config(&app, "saved");
        saved.protocol = ProtocolKind::Uci;
        saved.args = vec!["--fixture".into()];
        saved.options.insert("Hash".into(), "64".into());
        app.settings.catalog.engines.push(saved.clone());
        if let Some(side) = saved_side {
            match side {
                Color::Red => app.match_setup.red = Some(saved.id.clone()),
                Color::Black => app.match_setup.black = Some(saved.id.clone()),
            }
        }
        app.move_time_ms = 1234;
        app.match_setup.max_plies = 77;
        hold_retirement(&mut app);
        app.set_engine_control(Color::Red, true, &ctx);
        let Some(RunRequest::Play { side, config }) = &app.desired_run else {
            panic!("red ownership must request a single engine");
        };
        assert_eq!(*side, Color::Red);
        let expected = if saved_side == Some(Color::Red) {
            &saved
        } else {
            &draft
        };
        assert_eq!(format!("{config:?}"), format!("{expected:?}"));
        app.set_engine_control(Color::Black, true, &ctx);
        let Some(RunRequest::Match(config)) = &app.desired_run else {
            panic!("both sides must request a coordinated run");
        };
        assert_eq!(config.move_time_ms, 1234);
        assert_eq!(config.max_plies, 77);
        for (side, actual) in [(Color::Red, &config.red), (Color::Black, &config.black)] {
            let expected = if saved_side == Some(side) {
                &saved
            } else {
                &draft
            };
            assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
        }
        let queued = request_snapshot(&app.desired_run);
        app.settings.draft.name = "later unsaved edit".into();
        app.settings.catalog.engines[0]
            .options
            .insert("Hash".into(), "128".into());
        assert_eq!(request_snapshot(&app.desired_run), queued);
        assert!(app.settings.selected_id().is_none());
        assert_no_executor(&app);
    }
}

#[test]
fn invalid_ownership_preflight_is_atomic_except_for_the_error() {
    for invalid in 0..6 {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        let valid = configure_draft(&mut app);
        let saved = fixture_config(&app, "saved");
        app.settings.catalog.engines.push(saved);
        let side = match invalid {
            0 => {
                app.settings.draft.executable.clear();
                Color::Red
            }
            1 => {
                app.settings.draft.threads = "invalid".into();
                Color::Black
            }
            2 => {
                app.match_setup.red = Some("missing".into());
                Color::Red
            }
            3 => {
                app.match_setup.black = Some("SAVED".into());
                Color::Black
            }
            4 => {
                app.match_setup.red = Some("saved".into());
                app.settings.catalog.engines[0].executable.clear();
                Color::Red
            }
            _ => {
                app.match_setup.black = Some("saved".into());
                app.settings.catalog.engines[0]
                    .options
                    .insert("Threads".into(), "2".into());
                app.settings.catalog.engines[0]
                    .options
                    .insert(" threads ".into(), "4".into());
                Color::Black
            }
        };
        let ticket = seed_analysis(&mut app);
        app.desired_run = Some(RunRequest::Analysis(valid));
        app.run_sequence = 19;
        app.active_run_sequence = Some(19);
        app.engine_ready = true;
        app.ready_received = true;
        app.analysis_running = true;
        app.connection = ConnectionState::Connected;
        let live = live_snapshot(&app);
        let revision = app.game.revision();
        let pending = app.game.pending;
        let request = request_snapshot(&app.desired_run);
        let draft = format!("{:?}", app.settings.draft);
        let catalog = format!("{:?}", app.settings.catalog);
        let selected = (app.match_setup.red.clone(), app.match_setup.black.clone());
        app.set_engine_control(side, true, &ctx);
        assert!(app.error.is_some());
        assert_eq!(live_snapshot(&app), live);
        assert_eq!(app.game.revision(), revision);
        assert_eq!(app.game.pending, pending);
        assert!(app
            .game
            .accepts_generation(app.session, ticket.request, ticket.request));
        assert_eq!(app.game.engine_control(), [false, false]);
        assert_eq!(request_snapshot(&app.desired_run), request);
        assert_eq!((app.run_sequence, app.active_run_sequence), (19, Some(19)));
        assert_eq!(app.deferred_action, None);
        assert!(!app.restarting);
        assert!(!app.interactive_retiring);
        assert!(app.interactive_shutdown.is_none());
        assert!(app.engine_ready && app.ready_received && app.analysis_running);
        assert!(!app.auto_search);
        assert!(app.connection == ConnectionState::Connected);
        assert_eq!(app.analysis.depth, Some(12));
        assert_eq!(app.analysis.arrows().len(), 1);
        assert!(app.analysis.primary_score().is_some());
        assert_eq!(format!("{:?}", app.settings.draft), draft);
        assert_eq!(format!("{:?}", app.settings.catalog), catalog);
        assert_eq!(
            (app.match_setup.red.clone(), app.match_setup.black.clone()),
            selected
        );
        assert_eq!(app.session, 7);
        assert_no_executor(&app);
    }
}

#[test]
fn enabling_second_side_preflights_both_configs_before_retiring_current_run() {
    for active_side in [Color::Red, Color::Black] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        let config = configure_draft(&mut app);
        let mut controls = [false, false];
        controls[usize::from(active_side == Color::Black)] = true;
        app.game.set_engine_control(controls);
        app.desired_run = Some(RunRequest::Play {
            side: active_side,
            config,
        });
        app.active_run_sequence = Some(4);
        app.run_sequence = 4;
        install_idle_bridge(&mut app);
        app.connection = ConnectionState::Connected;
        app.engine_ready = true;
        app.auto_search = true;
        // Even a previously enabled side must be validated for the next run.
        match active_side {
            Color::Red => app.match_setup.red = Some("missing".into()),
            Color::Black => app.match_setup.black = Some("missing".into()),
        }
        let live = live_snapshot(&app);
        let revision = app.game.revision();
        let request = request_snapshot(&app.desired_run);
        app.set_engine_control(active_side.opposite(), true, &ctx);
        assert!(app.error.as_deref().unwrap().contains("missing"));
        assert_eq!(app.game.engine_control(), controls);
        assert_eq!(live_snapshot(&app), live);
        assert_eq!(app.game.revision(), revision);
        assert_eq!(request_snapshot(&app.desired_run), request);
        assert_eq!(app.run_sequence, 4);
        assert_eq!(app.active_run_sequence, Some(4));
        assert!(!app.interactive_retiring && !app.restarting);
        assert!(app.engine_ready && app.auto_search);
        assert!(app.connection == ConnectionState::Connected);
        // The old queue is still usable: failed preflight did not send Shutdown.
        assert!(app
            .send(BridgeCommand::Stop {
                session: app.session
            })
            .is_ok());
        assert!(app.match_game.is_none());
        assert!(app.handle.is_none() && app.process_id.is_none());
    }
}

#[test]
fn toggles_and_handoffs_preserve_current_prefix_variation_and_repetition() {
    for view in 0..3 {
        let mut app = app();
        let ctx = egui::Context::default();
        // Returning the horses adds repeated hashes to the live Position.
        for text in ["b0c2", "b9c7", "c2b0", "c7b9", "h2e2", "h7e7"] {
            app.game.play_user(text.parse().unwrap()).unwrap();
        }
        let tip = app.game.position.clone();
        let history = app.game.history().to_vec();
        if view > 0 {
            app.navigate(4, &ctx);
        }
        if view == 2 {
            app.handle_board_action(BoardAction::Move("a3a4".parse().unwrap()));
            assert!(app.game.in_variation());
        }
        let live = live_snapshot(&app);
        assert!(live.repetition.len() > 1);
        configure_draft(&mut app);
        hold_retirement(&mut app);
        for (side, enabled, expected) in [
            (Color::Red, true, [true, false]),
            (Color::Black, true, [true, true]),
            (Color::Red, false, [false, true]),
            (Color::Red, true, [true, true]),
            (Color::Black, false, [true, false]),
            (Color::Red, false, [false, false]),
        ] {
            app.set_engine_control(side, enabled, &ctx);
            assert_eq!(app.game.engine_control(), expected);
            assert_eq!(live_snapshot(&app), live);
            assert!(app.game.match_sessions().is_none());
            assert_cleared(&app);
            assert_no_executor(&app);
        }
        complete_retirement(&mut app, &ctx);
        assert_eq!(live_snapshot(&app), live);
        assert!(app.game.return_to_mainline());
        assert_eq!(app.game.position, tip);
        assert_eq!(app.game.history(), history);
        assert_eq!(app.game.position.history_hashes(), tip.history_hashes());
    }
}

#[test]
fn rapid_both_red_manual_intent_never_launches_a_stale_run() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    configure_draft(&mut app);
    install_idle_bridge(&mut app);
    let live = live_snapshot(&app);
    app.set_engine_control(Color::Red, true, &ctx);
    app.set_engine_control(Color::Black, true, &ctx);
    assert!(matches!(app.desired_run, Some(RunRequest::Match(_))));
    app.set_engine_control(Color::Black, false, &ctx);
    assert!(matches!(
        app.desired_run,
        Some(RunRequest::Play {
            side: Color::Red,
            ..
        })
    ));
    app.set_engine_control(Color::Red, false, &ctx);
    assert_eq!(app.run_sequence, 4);
    assert_paused(&app);
    assert!(app.bridge.is_some() && app.interactive_retiring);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
        app.reconcile_control(&ctx);
        assert!(
            app.bridge.is_some(),
            "paint must not drain worker completion"
        );
        assert!(app.restarting);
        assert_eq!(app.session, 7);
        assert!(app.active_run_sequence.is_none());
        assert_eq!(live_snapshot(&app), live);
    }
    complete_retirement(&mut app, &ctx);
    app.reconcile_control(&ctx);
    assert!(!app.restarting && !app.interactive_retiring);
    assert!(app.active_run_sequence.is_none());
    assert_eq!(app.session, 7);
    assert_eq!(live_snapshot(&app), live);
    assert_paused(&app);
    assert_no_executor(&app);
}

#[test]
fn replacing_both_engines_waits_for_both_shutdowns_and_uses_latest_manual_intent() {
    for first in [Color::Red, Color::Black] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        configure_draft(&mut app);
        install_retiring_match(&mut app);
        let live = live_snapshot(&app);
        let session = app.session;
        app.set_engine_control(Color::Black, false, &ctx);
        assert_eq!(app.game.engine_control(), [true, false]);
        assert!(matches!(
            app.desired_run,
            Some(RunRequest::Play {
                side: Color::Red,
                ..
            })
        ));
        assert_eq!(app.run_sequence, 2);
        assert!(app.game.match_sessions().is_none());
        complete_match_side(&mut app, first, None, &ctx);
        let coordinator = app.match_game.as_ref().unwrap();
        assert!(coordinator.busy());
        assert!(coordinator.participant(first).shutdown_complete);
        assert!(!coordinator.participant(first.opposite()).shutdown_complete);
        assert!(app.restarting);
        assert!(app.bridge.is_none());
        assert_eq!(app.session, session);
        assert_eq!(app.active_run_sequence, Some(1));
        assert_eq!(live_snapshot(&app), live);
        // Replace the queued single-engine run while the other old side exits.
        app.set_engine_control(Color::Red, false, &ctx);
        assert_eq!(app.run_sequence, 3);
        assert_paused(&app);
        complete_match_side(&mut app, first.opposite(), None, &ctx);
        assert!(!app.restarting && !app.match_locked());
        assert!(!app.match_game.as_ref().unwrap().busy());
        assert!(app.active_run_sequence.is_none());
        assert!(app.bridge.is_none());
        assert!(app.handle.is_none() && app.process_id.is_none());
        assert_eq!(app.session, session, "no obsolete replacement was launched");
        assert_eq!(live_snapshot(&app), live);
        assert_paused(&app);
        assert!(app.can_move());
        assert!(app.error.is_none());
    }
}

#[test]
fn quiet_edit_waits_for_both_match_workers_and_the_interactive_bridge_in_any_order() {
    for interactive_first in [false, true] {
        for first in [Color::Red, Color::Black] {
            let mut app = app();
            let ctx = egui::Context::default();
            mainline(&mut app);
            install_retiring_match(&mut app);
            install_idle_bridge(&mut app);
            let live = live_snapshot(&app);
            let session = app.session;
            app.begin_editor(&ctx);
            assert_eq!(app.deferred_action, Some(DeferredAction::Edit));
            assert!(app.interactive_retiring && app.restarting);
            assert!(app.editor.is_none());
            assert_paused(&app);
            if interactive_first {
                complete_retirement(&mut app, &ctx);
                assert!(app.editor.is_none());
                assert!(app.restarting);
            }
            complete_match_side(&mut app, first, None, &ctx);
            assert!(app.editor.is_none());
            assert!(app.restarting);
            assert_eq!(live_snapshot(&app), live);
            complete_match_side(&mut app, first.opposite(), None, &ctx);
            if !interactive_first {
                assert!(app.editor.is_none());
                assert!(app.restarting);
                assert!(app.bridge.is_some());
                complete_retirement(&mut app, &ctx);
            }
            assert!(app.editor.is_some());
            assert!(!app.restarting && !app.match_locked());
            assert_eq!(app.deferred_action, None);
            assert_eq!(
                app.editor.as_ref().unwrap().draft.squares(),
                live.position.squares()
            );
            assert_eq!(live_snapshot(&app), live);
            assert_eq!(app.session, session);
            assert!(app.bridge.is_none());
            assert!(app.active_run_sequence.is_none());
            assert_paused(&app);
        }
    }
}

#[test]
fn match_cleanup_failure_survives_quiet_editor_and_blocks_a_queued_replacement() {
    for failed in [Color::Red, Color::Black] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        configure_draft(&mut app);
        install_retiring_match(&mut app);
        let live = live_snapshot(&app);
        let session = app.session;
        app.set_engine_control(Color::Black, false, &ctx);
        complete_match_side(&mut app, failed, Some("side cleanup fixture"), &ctx);
        assert!(app.restarting && app.bridge.is_none());
        complete_match_side(&mut app, failed.opposite(), None, &ctx);
        assert!(!app.restarting);
        assert!(app
            .cleanup_problem()
            .unwrap()
            .contains("side cleanup fixture"));
        assert!(app
            .error
            .as_deref()
            .unwrap()
            .contains("side cleanup fixture"));
        assert_paused(&app);
        let sequence = app.run_sequence;
        app.set_engine_control(Color::Red, true, &ctx);
        assert_eq!(app.run_sequence, sequence);
        assert_paused(&app);
        app.begin_editor(&ctx);
        assert!(app.editor.is_some());
        app.cancel_editor(&ctx);
        app.begin_editor(&ctx);
        app.apply_editor(&ctx);
        assert!(app.editor.is_none());
        assert!(app
            .cleanup_problem()
            .unwrap()
            .contains("side cleanup fixture"));
        assert!(
            app.match_game.is_some(),
            "keep failed cleanup diagnostics after apply"
        );
        assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
        assert_eq!(app.session, session);
        // Apply intentionally creates a root; its visible board remains the same.
        assert_eq!(app.game.position.to_fen(), live.position.to_fen());
        assert_paused(&app);
    }
}

#[test]
fn quiet_undo_waits_for_shutdown_then_moves_one_ply_and_keeps_future() {
    let mut app = app();
    let ctx = egui::Context::default();
    let positions = mainline(&mut app);
    let history = app.game.history().to_vec();
    let config = configure_draft(&mut app);
    install_idle_bridge(&mut app);
    app.game.set_engine_control([true, false]);
    app.desired_run = Some(RunRequest::Play {
        side: Color::Red,
        config,
    });
    app.active_run_sequence = Some(1);
    app.run_sequence = 1;
    app.connection = ConnectionState::Connected;
    app.engine_ready = true;
    app.auto_search = true;
    let (old, _) = app.game.prepare_search(app.session, 100).unwrap();
    assert!(app.game.acknowledge_search(old, 42));
    click_control(&mut app, &ctx, "悔棋");
    assert!(
        app.audio.take_played().is_empty(),
        "queued undo has not changed the board"
    );
    assert_paused(&app);
    assert!(app.interactive_retiring && app.restarting);
    assert_eq!(app.deferred_action, Some(DeferredAction::Undo(3)));
    assert_eq!(app.game.cursor(), 4);
    assert_eq!(app.game.position, positions[4]);
    assert_eq!(app.game.history(), history);
    assert!(!app.can_move());
    assert!(!app.game.acknowledge_search(old, 42));
    assert!(!app
        .game
        .accept_engine_move(app.session, 42, 42, Some("a3a4"))
        .unwrap());
    app.undo_one(&ctx);
    assert_eq!(app.deferred_action, Some(DeferredAction::Undo(3)));
    complete_retirement(&mut app, &ctx);
    assert_eq!(app.deferred_action, None);
    assert_eq!(app.game.cursor(), 3);
    assert_eq!(app.game.position, positions[3]);
    assert_eq!(app.game.history(), history);
    assert_eq!(app.audio.take_played(), vec![SoundCue::Undo]);
    assert!(app.can_move());
    app.engine_event(ready_event());
    app.prepare_engine_search(&ctx);
    assert_paused(&app);
    app.navigate(4, &ctx);
    assert_eq!(app.game.position, positions[4]);
    assert_eq!(app.game.history(), history);
    assert!(
        app.audio.take_played().is_empty(),
        "ordinary history navigation is silent"
    );
    assert_no_executor(&app);
}

#[test]
fn pure_analysis_bestmove_completes_without_moving_or_owning_either_side() {
    let mut app = app();
    mainline(&mut app);
    let config = configure_draft(&mut app);
    app.desired_run = Some(RunRequest::Analysis(config));
    app.active_run_sequence = Some(1);
    app.run_sequence = 1;
    app.engine_ready = true;
    app.connection = ConnectionState::Connected;
    app.analysis_running = true;
    let old = seed_analysis(&mut app);
    let pending = app.game.pending;
    let live = live_snapshot(&app);
    app.handle_best_move(old.request, Some("a3a4"), old.request + 1);
    assert_eq!(app.game.pending, pending);
    assert!(app.analysis_running);
    app.handle_best_move(old.request, Some("a3a4"), old.request);
    assert_eq!(live_snapshot(&app), live);
    assert_eq!(app.game.engine_control(), [false, false]);
    assert!(app.game.pending.is_none());
    assert!(!app.analysis_running);
    assert!(!app.auto_search);
    app.handle_best_move(old.request, Some("a3a4"), old.request);
    assert_eq!(live_snapshot(&app), live);
    assert_no_executor(&app);
}

#[test]
fn analysis_toggle_is_separate_from_side_ownership_and_pauses_on_stop() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    configure_draft(&mut app);
    hold_retirement(&mut app);
    let live = live_snapshot(&app);
    click_control(&mut app, &ctx, "开始分析");
    assert!(matches!(app.desired_run, Some(RunRequest::Analysis(_))));
    assert_eq!(app.game.engine_control(), [false, false]);
    click_control(&mut app, &ctx, "停止分析");
    assert_paused(&app);
    app.set_engine_control(Color::Red, true, &ctx);
    let request = request_snapshot(&app.desired_run);
    let sequence = app.run_sequence;
    app.toggle_analysis(&ctx);
    assert_eq!(request_snapshot(&app.desired_run), request);
    assert_eq!(app.run_sequence, sequence);
    assert_eq!(app.game.engine_control(), [true, false]);
    app.set_engine_control(Color::Red, false, &ctx);
    complete_retirement(&mut app, &ctx);
    assert_eq!(live_snapshot(&app), live);
    assert_paused(&app);
    assert_no_executor(&app);
}

#[test]
fn a_single_engine_rules_finish_or_unexpected_exit_releases_ownership_and_retires() {
    for ending in 0..3 {
        let mut app = app();
        let ctx = egui::Context::default();
        if ending < 2 {
            app.game
                .replace_position(
                    Position::from_fen("4k4/3P1R3/3R5/9/9/4P4/9/9/9/4K4 w - - 0 1").unwrap(),
                )
                .unwrap();
        } else {
            mainline(&mut app);
        }
        let side = if ending == 1 {
            Color::Black
        } else {
            Color::Red
        };
        install_running_single_engine(&mut app, side);
        let before = live_snapshot(&app);
        match ending {
            0 => {
                let (ticket, _) = app.game.prepare_search(app.session, 100).unwrap();
                assert!(app.game.acknowledge_search(ticket, 41));
                app.handle_best_move(41, Some("d7e7"), 41);
            }
            1 => app.handle_board_action(BoardAction::Move("d7e7".parse().unwrap())),
            _ => app.engine_event(EngineEvent::Terminated(Some(17))),
        }
        if ending < 2 {
            assert_eq!(
                app.game.status,
                GameStatus::Finished(GameOutcome::Win {
                    winner: Color::Red,
                    reason: WinReason::Checkmate,
                })
            );
            assert_eq!(app.game.cursor(), 1);
            assert_eq!(app.game.history()[0].mv, "d7e7".parse().unwrap());
            assert!(app.error.is_none());
        } else {
            assert_eq!(live_snapshot(&app), before);
            assert!(app.error.as_deref().unwrap().contains("17"));
        }
        assert_paused(&app);
        assert!(app.restarting && app.interactive_retiring);
        assert!(
            app.bridge.is_some(),
            "keep the old slot until confirmed shutdown"
        );
        assert!(app.connection == ConnectionState::Disconnecting);
        assert!(!app.engine_ready);
        let stopped = live_snapshot(&app);
        complete_retirement(&mut app, &ctx);
        app.engine_event(ready_event());
        app.prepare_engine_search(&ctx);
        assert_eq!(live_snapshot(&app), stopped);
        assert_paused(&app);
        assert!(!app.restarting && !app.interactive_retiring);
        assert!(app.active_run_sequence.is_none());
        assert_eq!(app.session, 7);
        assert_no_executor(&app);
    }
}

#[test]
fn a_retiring_engines_terminated_event_cannot_erase_the_latest_handoff() {
    for connection in [
        ConnectionState::Disconnecting,
        ConnectionState::Disconnected,
    ] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        install_running_single_engine(&mut app, Color::Red);
        let (old, _) = app.game.prepare_search(app.session, 100).unwrap();
        assert!(app.game.acknowledge_search(old, 31));
        let live = live_snapshot(&app);
        app.set_engine_control(Color::Black, true, &ctx);
        assert!(matches!(app.desired_run, Some(RunRequest::Match(_))));
        assert_eq!(app.game.engine_control(), [true, true]);
        assert!(app.restarting && app.interactive_retiring);
        let latest = request_snapshot(&app.desired_run);
        let sequence = app.run_sequence;
        // A Disconnected notification may have preceded this old Terminated.
        app.connection = connection;
        app.engine_event(EngineEvent::Terminated(Some(0)));
        app.handle_best_move(31, Some("a3a4"), 31);
        app.reconcile_control(&ctx);
        assert_eq!(request_snapshot(&app.desired_run), latest);
        assert_eq!(app.game.engine_control(), [true, true]);
        assert_eq!(app.run_sequence, sequence);
        assert_eq!(app.active_run_sequence, Some(1));
        assert_eq!(live_snapshot(&app), live);
        assert_cleared(&app);
        assert!(app.restarting && app.interactive_retiring && app.bridge.is_some());
        assert!(app.match_game.is_none());
        assert_eq!(app.session, 7);
        assert!(!app.auto_search && !app.analysis_running && !app.engine_ready);
        // Cancel the latest request before completing the no-process bridge.
        app.set_engine_control(Color::Black, false, &ctx);
        app.set_engine_control(Color::Red, false, &ctx);
        complete_retirement(&mut app, &ctx);
        assert_paused(&app);
        assert_no_executor(&app);
    }
}

#[test]
fn ticketless_command_failures_only_pause_active_runs_and_preserve_retiring_or_closing_intent() {
    for lifecycle in ["retiring", "closing", "active"] {
        for cleanup_error in [None, Some("previous cleanup unconfirmed")] {
            let mut app = app();
            let ctx = egui::Context::default();
            mainline(&mut app);
            install_running_single_engine(&mut app, Color::Red);
            let (old, _) = app.game.prepare_search(app.session, 100).unwrap();
            assert!(app.game.acknowledge_search(old, 41));
            match lifecycle {
                "retiring" => {
                    app.set_engine_control(Color::Black, true, &ctx);
                    assert!(matches!(app.desired_run, Some(RunRequest::Match(_))));
                    assert_eq!(app.game.engine_control(), [true, true]);
                    assert!(app.interactive_retiring && app.restarting);
                }
                "closing" => {
                    request_close_frame(&mut app, &ctx);
                    app.complete_interactive_shutdown(None);
                    // Test the closing guard independently of retirement: the
                    // worker has exited, but finish_close has not run yet.
                    assert!(matches!(app.close_state, CloseState::Waiting));
                    assert!(!app.interactive_retiring);
                    assert!(app.bridge.is_none());
                    assert!(app.desired_run.is_none());
                }
                _ => assert!(!app.interactive_retiring && !app.closing()),
            }
            if let Some(error) = cleanup_error {
                app.interactive_shutdown = Some(Err(error.into()));
                app.error = Some(format!("回收未确认：{error}"));
            }
            let live = live_snapshot(&app);
            let revision = app.game.revision();
            let pending = app.game.pending;
            let controls = app.game.engine_control();
            let latest = request_snapshot(&app.desired_run);
            let sequences = (app.run_sequence, app.active_run_sequence);
            let action = app.deferred_action;
            let restarting = app.restarting;
            let retiring = app.interactive_retiring;
            let connection = app.connection;
            let notice = app.error.clone();
            let shutdown = app.interactive_shutdown.clone();
            let cleanup = app.cleanup_problem();
            let failure = "engine bridge is shutting down";

            app.command_failed(None, failure.into());

            assert_eq!(live_snapshot(&app), live);
            assert_eq!((app.run_sequence, app.active_run_sequence), sequences);
            assert_eq!(app.deferred_action, action);
            assert_eq!(app.interactive_shutdown, shutdown);
            assert_eq!(app.cleanup_problem(), cleanup);
            assert_eq!(app.session, 7);
            assert!(app.match_game.is_none());
            assert!(app.handle.is_none() && app.process_id.is_none());
            if lifecycle == "active" {
                assert_eq!(app.error.as_deref(), Some(failure));
                assert_paused(&app);
                assert!(app.restarting && app.interactive_retiring);
                assert!(app.bridge.is_some());
                assert!(!app.engine_ready);
                assert!(app.connection == ConnectionState::Disconnecting);
                assert!(!app.game.acknowledge_search(old, 41));
            } else {
                // No new banner, no overwritten cleanup notice, and no loss
                // of the latest 11 handoff (or the cleared closing intent).
                assert_eq!(app.error, notice);
                assert_eq!(request_snapshot(&app.desired_run), latest);
                assert_eq!(app.game.engine_control(), controls);
                assert_eq!(app.game.revision(), revision);
                assert_eq!(app.game.pending, pending);
                assert_eq!(app.restarting, restarting);
                assert_eq!(app.interactive_retiring, retiring);
                assert!(app.connection == connection);
                assert_eq!(
                    app.logs.entries.back().unwrap().line,
                    format!("旧引擎命令已结束：{failure}")
                );
            }
        }
    }
}

#[test]
fn resignation_only_changes_a_single_engine_game_at_the_saved_mainline_tip() {
    for view in 0..3 {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        if view > 0 {
            app.navigate(1, &ctx);
        }
        if view == 2 {
            app.handle_board_action(BoardAction::Move("b7e7".parse().unwrap()));
            assert!(app.game.in_variation());
        }
        install_running_single_engine(&mut app, Color::Black);
        let live = live_snapshot(&app);
        let revision = app.game.revision();
        let request = request_snapshot(&app.desired_run);
        assert_eq!(app.can_resign(), view == 0);
        app.resign(&ctx);
        assert_eq!(app.game.position, live.position);
        assert_eq!(app.game.history(), live.history);
        assert_eq!(app.game.cursor(), live.cursor);
        if view == 0 {
            assert_eq!(
                app.game.status,
                GameStatus::Resigned {
                    winner: Color::Black
                }
            );
            assert_paused(&app);
            assert!(app.restarting && app.interactive_retiring);
            assert!(app.connection == ConnectionState::Disconnecting);
            complete_retirement(&mut app, &ctx);
            assert_eq!(
                app.game.status,
                GameStatus::Resigned {
                    winner: Color::Black
                }
            );
            assert_no_executor(&app);
        } else {
            assert_eq!(live_snapshot(&app), live);
            assert_eq!(app.game.revision(), revision);
            assert_eq!(request_snapshot(&app.desired_run), request);
            assert_eq!(app.game.engine_control(), [false, true]);
            assert_eq!((app.run_sequence, app.active_run_sequence), (1, Some(1)));
            assert!(!app.restarting && !app.interactive_retiring);
            assert!(app.engine_ready && app.auto_search);
            assert!(app.connection == ConnectionState::Connected);
            assert!(app
                .send(BridgeCommand::Stop {
                    session: app.session
                })
                .is_ok());
            assert!(app.bridge.is_some() && app.match_game.is_none());
        }
        assert!(app.error.is_none());
        assert!(app.handle.is_none() && app.process_id.is_none());
    }
}

#[test]
fn chosen_engine_file_only_changes_the_unsaved_draft() {
    let ctx = egui::Context::default();
    let mut app = app();
    app.settings.draft.name = "自定义引擎".into();
    app.settings.draft.protocol = ProtocolKind::Ucci;
    app.settings.draft.hash = "64".into();
    let original_game = live_snapshot(&app);
    let path = std::env::temp_dir().join("象棋 引擎").join("engine.exe");
    let sender = pending_file_picker(&mut app);
    app.poll_engine_file(&ctx);
    assert!(app.engine_file_picker.is_some());
    sender.send(Some(path.clone())).unwrap();
    app.poll_engine_file(&ctx);
    assert!(app.engine_file_picker.is_none());
    assert_eq!(app.settings.connection_config().unwrap().executable, path);
    assert_eq!(app.settings.draft.name, "自定义引擎");
    assert_eq!(app.settings.draft.protocol, ProtocolKind::Ucci);
    assert_eq!(app.settings.draft.hash, "64");
    assert_eq!(live_snapshot(&app), original_game);
    assert!(app.connection == ConnectionState::Disconnected);
    assert!(app.settings.catalog.engines.is_empty());
    assert!(app.can_choose_engine_file());
    assert_no_executor(&app);
}

#[test]
fn cancelling_or_losing_the_file_picker_preserves_the_old_path() {
    let ctx = egui::Context::default();
    for cancel in [true, false] {
        let mut app = app();
        app.settings.draft.executable = "original engine.exe".into();
        let notice = app.settings.notice.clone();
        let sender = pending_file_picker(&mut app);
        if cancel {
            sender.send(None).unwrap();
        }
        drop(sender);
        app.poll_engine_file(&ctx);
        assert!(app.engine_file_picker.is_none());
        assert_eq!(app.settings.draft.executable, "original engine.exe");
        assert_eq!(app.settings.notice, notice);
        assert_eq!(app.error.is_some(), !cancel);
        assert!(app.can_choose_engine_file());
        assert_no_executor(&app);
    }
}

#[test]
fn an_open_file_picker_locks_catalog_connection_and_ownership() {
    let ctx = egui::Context::default();
    let mut app = app();
    configure_draft(&mut app);
    let draft = format!("{:?}", app.settings.draft);
    // Catalog actions intentionally live in the collapsed advanced section.
    // A configured engine also starts with its connection card collapsed.
    // Open both before the picker disables editing and before testing buttons.
    click_control(&mut app, &ctx, "引擎配置与连接");
    for _ in 0..10 {
        frame(&mut app, &ctx, vec![]);
    }
    click_control(&mut app, &ctx, "高级引擎设置");
    for _ in 0..10 {
        frame(&mut app, &ctx, vec![]);
    }
    let sender = pending_file_picker(&mut app);
    assert!(!app.can_choose_engine_file());
    app.choose_engine_file(&ctx);
    app.connect(&ctx);
    app.set_engine_control(Color::Red, true, &ctx);
    app.toggle_analysis(&ctx);
    // Rendered buttons must share the direct-method guards.
    for label in [
        "新增",
        "保存配置",
        "重新加载",
        "选择…",
        "连接",
        "引擎持红",
        "引擎持黑",
    ] {
        click_control(&mut app, &ctx, label);
    }
    assert!(app.engine_file_picker.is_some());
    assert!(app.connection == ConnectionState::Disconnected);
    assert!(app.error.is_none());
    assert_eq!(format!("{:?}", app.settings.draft), draft);
    assert_eq!(app.run_sequence, 0);
    assert_paused(&app);
    assert_no_executor(&app);
    sender.send(None).unwrap();
    app.poll_engine_file(&ctx);
    assert!(app.can_choose_engine_file());
}

#[test]
fn file_picker_results_respect_editor_retirement_connection_and_close_guards() {
    let ctx = egui::Context::default();
    for blocked in 0..5 {
        let mut app = app();
        app.settings.draft.executable = "original engine.exe".into();
        let sender = pending_file_picker(&mut app);
        match blocked {
            0 => app.begin_editor(&ctx),
            1 => app.restarting = true,
            2 => app.interactive_retiring = true,
            3 => app.connection = ConnectionState::Connecting,
            _ => app.close_state = CloseState::Waiting,
        }
        sender
            .send(Some(PathBuf::from("chosen engine.exe")))
            .unwrap();
        app.poll_engine_file(&ctx);
        assert!(app.engine_file_picker.is_none());
        assert_eq!(app.settings.draft.executable, "original engine.exe");
        assert!(!app.can_choose_engine_file());
        app.choose_engine_file(&ctx);
        assert!(app.engine_file_picker.is_none());
        assert!(app.error.is_none());
        assert_no_executor(&app);
    }
}

#[test]
fn closing_does_not_wait_for_an_outstanding_file_picker() {
    let ctx = egui::Context::default();
    let mut app = app();
    let sender = pending_file_picker(&mut app);
    app.close_state = CloseState::Waiting;
    app.poll_engine_file(&ctx);
    assert!(app.engine_file_picker.is_none());
    assert!(sender.send(Some(PathBuf::from("late.exe"))).is_err());
    assert!(requests_close(&finish_close_frame(&mut app, &ctx)));
    assert!(matches!(app.close_state, CloseState::Confirmed));
}

#[test]
fn editor_cancel_preserves_saved_history_variations_resignation_and_match_results() {
    for result in 0..3 {
        for view in 0..3 {
            let mut app = app();
            let ctx = egui::Context::default();
            if result == 2 {
                saved_match(&mut app);
            } else {
                mainline(&mut app);
                if result == 1 {
                    app.game.set_engine_control([false, true]);
                    app.resign(&ctx);
                }
            }
            let saved_tip = app.game.position.clone();
            let saved_history = app.game.history().to_vec();
            let saved_status = app.game.status;
            let saved_outcome = app.game.match_outcome().cloned();
            if view > 0 {
                app.navigate(1, &ctx);
            }
            if view == 2 {
                app.handle_board_action(BoardAction::Move("b7e7".parse().unwrap()));
                assert!(app.game.in_variation());
            }
            let old = seed_analysis(&mut app);
            let live = live_snapshot(&app);
            app.game.selected = Some(0);
            app.auto_search = true;
            app.analysis_running = true;
            app.begin_editor(&ctx);
            assert!(app.editor.is_some());
            assert_eq!(live_snapshot(&app), live);
            assert!(app.game.selected.is_none());
            assert_paused(&app);
            let session = app.editor.as_ref().unwrap().draft.session();
            app.handle_editor_action(EditorBoardAction::Move("a0e4".parse().unwrap()));
            app.handle_editor_action(EditorBoardAction::Erase(85));
            app.editor.as_mut().unwrap().draft.set_counts(91, 23);
            assert_eq!(live_snapshot(&app), live);
            app.cancel_editor(&ctx);
            assert!(app.editor.is_none());
            assert_paused(&app);
            assert_eq!(live_snapshot(&app), live);
            assert!(!app.game.acknowledge_search(old, old.request));
            assert!(!app.game.fail_search(old));
            app.begin_editor(&ctx);
            assert!(app.editor.as_ref().unwrap().draft.session() > session);
            assert_eq!(
                app.editor.as_ref().unwrap().draft.squares(),
                live.position.squares()
            );
            app.cancel_editor(&ctx);
            assert_eq!(live_snapshot(&app), live);
            assert!(app.game.return_to_mainline());
            assert_eq!(app.game.position, saved_tip);
            assert_eq!(app.game.history(), saved_history);
            assert_eq!(app.game.status, saved_status);
            assert_eq!(app.game.match_outcome(), saved_outcome.as_ref());
            assert!(app.game.navigate(0));
            assert_eq!(app.game.position, Position::startpos());
            assert!(app.game.navigate(saved_history.len()));
            assert_eq!(app.game.position, saved_tip);
            assert_eq!(app.game.status, saved_status);
        }
    }
}

#[test]
fn editor_actions_change_only_the_draft_and_flip_clears_selection() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    app.navigate(1, &ctx);
    let live = live_snapshot(&app);
    app.begin_editor(&ctx);
    app.handle_editor_action(EditorBoardAction::Click(0));
    assert_eq!(app.editor.as_ref().unwrap().draft.selected(), Some(0));
    let revision = app.editor.as_ref().unwrap().draft.revision();
    let squares = *app.editor.as_ref().unwrap().draft.squares();
    app.flip_board(&ctx);
    assert!(app.flipped);
    assert_eq!(app.editor.as_ref().unwrap().draft.selected(), None);
    assert_eq!(app.editor.as_ref().unwrap().draft.revision(), revision);
    assert_eq!(*app.editor.as_ref().unwrap().draft.squares(), squares);
    app.handle_editor_action(EditorBoardAction::Move("a9a0".parse().unwrap()));
    let rook = Piece {
        color: Color::Black,
        kind: PieceKind::Rook,
    };
    assert_eq!(app.editor.as_ref().unwrap().draft.squares()[0], Some(rook));
    assert!(app.editor.as_ref().unwrap().draft.squares()[81].is_none());
    app.editor
        .as_mut()
        .unwrap()
        .draft
        .set_tool(EditorTool::Place(rook));
    for square in [40, 41] {
        app.handle_editor_action(EditorBoardAction::Click(square));
        assert_eq!(
            app.editor.as_ref().unwrap().draft.squares()[usize::from(square)],
            Some(rook)
        );
    }
    app.handle_editor_action(EditorBoardAction::Erase(40));
    assert!(app.editor.as_ref().unwrap().draft.squares()[40].is_none());
    app.handle_editor_action(EditorBoardAction::ClearSelection);
    assert_eq!(live_snapshot(&app), live);
    assert_paused(&app);
}

#[test]
fn editor_invalid_import_and_apply_are_atomic_and_keep_local_errors() {
    let mut app = app();
    let ctx = egui::Context::default();
    saved_match(&mut app);
    app.navigate(1, &ctx);
    app.handle_board_action(BoardAction::Move("b7e7".parse().unwrap()));
    let live = live_snapshot(&app);
    app.begin_editor(&ctx);
    app.error = Some("saved application notice".into());
    app.handle_editor_action(EditorBoardAction::Click(0));
    for fen in [
        "not a fen",
        "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1",
        "4k4/9/9/9/4R4/9/9/9/9/3K5 w - - 0 1",
        "4k4/9/9/9/RRR6/9/9/9/9/3K5 w - - 0 1",
    ] {
        let draft = app.editor.as_ref().unwrap().draft.clone();
        app.editor.as_mut().unwrap().fen = fen.into();
        app.import_editor_fen();
        let editor = app.editor.as_ref().unwrap();
        assert_eq!(editor.draft, draft);
        assert_eq!(editor.fen, fen);
        assert!(editor.error.as_deref().unwrap().starts_with("FEN 导入失败"));
        assert!(editor.notice.is_none());
        assert_eq!(live_snapshot(&app), live);
        assert_eq!(app.error.as_deref(), Some("saved application notice"));
        assert_paused(&app);
    }
    for invalid in 0..3 {
        let editor = app.editor.as_mut().unwrap();
        editor.draft.restore();
        match invalid {
            0 => editor.draft.empty(),
            1 => editor.draft.kings_only(),
            _ => editor.draft.set_fullmove_number(0),
        }
        let draft = editor.draft.clone();
        app.apply_editor(&ctx);
        assert_eq!(app.editor.as_ref().unwrap().draft, draft);
        assert!(app.editor.as_ref().unwrap().error.is_some());
        assert!(app.editor.as_ref().unwrap().notice.is_none());
        assert_eq!(live_snapshot(&app), live);
        assert_paused(&app);
    }
    app.editor.as_mut().unwrap().fen = format!("  {}\n", STARTPOS_FEN.replace("0 1", "17 23"));
    app.import_editor_fen();
    let editor = app.editor.as_ref().unwrap();
    assert!(editor.error.is_none());
    assert!(editor.notice.is_some());
    assert_eq!(editor.draft.fullmove_number(), 23);
    assert_eq!(editor.draft.halfmove_clock(), 17);
    assert_eq!(live_snapshot(&app), live);
}

#[test]
fn editor_apply_creates_a_paused_fresh_root_and_invalidates_old_searches() {
    for same_fen in [true, false] {
        let mut app = app();
        let ctx = egui::Context::default();
        saved_match(&mut app);
        app.navigate(1, &ctx);
        app.handle_board_action(BoardAction::Move("b7e7".parse().unwrap()));
        let old = seed_analysis(&mut app);
        let source = app.game.position.clone();
        let revision = app.game.revision();
        app.begin_editor(&ctx);
        let expected = if same_fen {
            Position::from_fen(&source.to_fen()).unwrap()
        } else {
            let fen = STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23");
            app.editor.as_mut().unwrap().fen = fen.clone();
            app.import_editor_fen();
            Position::from_fen(&fen).unwrap()
        };
        app.apply_editor(&ctx);
        assert!(app.editor.is_none());
        assert_paused(&app);
        assert_eq!(app.game.position, expected);
        assert_eq!(
            app.game.position.history_hashes(),
            &[expected.zobrist_hash()]
        );
        assert!(app.game.revision() > revision);
        assert_eq!(app.game.cursor(), 0);
        assert!(app.game.history().is_empty());
        assert!(!app.game.in_variation());
        assert!(app.game.match_sessions().is_none());
        assert!(app.game.match_outcome().is_none());
        assert!(app.game.last_move.is_none());
        assert!(app.game.last_notation.is_none());
        if same_fen {
            assert_eq!(app.game.position.to_fen(), source.to_fen());
            assert_eq!(app.game.position.zobrist_hash(), source.zobrist_hash());
            assert_ne!(app.game.position, source);
        }
        assert!(!app.game.acknowledge_search(old, old.request));
        assert!(!app
            .game
            .accepts_generation(app.session, old.request, old.request));
        assert!(!app
            .game
            .finish_analysis(app.session, old.request, old.request));
        assert!(!app.game.fail_search(old));
        app.prepare_engine_search(&ctx);
        assert_paused(&app);
        let (next, request) = app.game.prepare_analysis(app.session).unwrap();
        assert!(next.request > old.request);
        assert!(next.revision > old.revision);
        assert_eq!(request.fen, expected.to_fen());
        assert!(request.moves.is_empty());
        assert!(!app.game.acknowledge_search(old, old.request));
        assert!(!app.game.fail_search(old));
        assert!(app.game.acknowledge_search(next, 97));
        assert!(!app.game.finish_analysis(app.session, old.request, 97));
        assert_eq!(app.game.pending.unwrap().ticket, next);
        assert!(app.game.finish_analysis(app.session, 97, 97));
        app.game.return_to_mainline();
        assert_eq!(app.game.position, expected);
        assert!(app.game.history().is_empty());
    }
}

#[test]
fn editor_apply_black_root_uses_fullmove_23_history_labels() {
    let mut app = app();
    let ctx = egui::Context::default();
    app.begin_editor(&ctx);
    app.editor.as_mut().unwrap().fen = STARTPOS_FEN.replace("w - - 0 1", "b - - 17 23");
    app.import_editor_fen();
    app.apply_editor(&ctx);
    for text in ["h7e7", "h2e2", "h9g7"] {
        app.handle_board_action(BoardAction::Move(text.parse().unwrap()));
    }
    assert_eq!(app.game.history().len(), 3);
    let expected = [
        (Color::Black, 23, "黑"),
        (Color::Red, 24, "红"),
        (Color::Black, 24, "黑"),
    ];
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 500.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.history_controls(ui));
        },
    );
    for (ply, (color, fullmove, side)) in app.game.history().iter().zip(expected) {
        assert_eq!((ply.mover, ply.fullmove_number), (color, fullmove));
        let label = format!("{fullmove:>2}. {side}  {}", ply.notation);
        assert!(
            text_center(&output, &label).is_some(),
            "missing history label {label}"
        );
    }
    let wrong = format!(" 1. 红  {}", app.game.history()[0].notation);
    assert!(text_center(&output, &wrong).is_none());
}

#[test]
fn editor_copy_emits_canonical_draft_fen_and_invalid_copy_emits_nothing() {
    let mut app = app();
    let ctx = egui::Context::default();
    app.begin_editor(&ctx);
    let canonical = STARTPOS_FEN.replace("0 1", "17 23");
    app.editor.as_mut().unwrap().fen = canonical
        .replace('N', "H")
        .replace('B', "E")
        .replace(" w ", " r ");
    app.import_editor_fen();
    let live = live_snapshot(&app);
    app.editor.as_mut().unwrap().fen = "unimported text is not the draft".into();
    let output = ctx.run(egui::RawInput::default(), |ctx| app.copy_editor_fen(ctx));
    assert_eq!(output.platform_output.copied_text, canonical);
    let editor = app.editor.as_ref().unwrap();
    assert_eq!(editor.fen, canonical);
    assert!(editor.error.is_none());
    assert!(editor.notice.as_deref().unwrap().contains("已复制"));
    assert_eq!(live_snapshot(&app), live);
    app.handle_editor_action(EditorBoardAction::Erase(4));
    let draft = app.editor.as_ref().unwrap().draft.clone();
    let output = ctx.run(egui::RawInput::default(), |ctx| app.copy_editor_fen(ctx));
    assert!(output.platform_output.copied_text.is_empty());
    assert_eq!(app.editor.as_ref().unwrap().draft, draft);
    assert_eq!(app.editor.as_ref().unwrap().fen, canonical);
    assert!(app
        .editor
        .as_ref()
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .starts_with("无法复制 FEN"));
    assert!(app.editor.as_ref().unwrap().notice.is_none());
    assert_eq!(live_snapshot(&app), live);
}

#[test]
fn editor_requests_quiet_retirement_and_cancel_or_apply_never_resumes_late_ready() {
    for controls in [[true, false], [false, true], [true, true]] {
        for finish in 0..3 {
            let mut app = app();
            let ctx = egui::Context::default();
            mainline(&mut app);
            let config = configure_draft(&mut app);
            app.game.set_engine_control(controls);
            app.desired_run = Some(if controls == [true, true] {
                RunRequest::Match(match_config(&app))
            } else {
                RunRequest::Play {
                    side: if controls[0] {
                        Color::Red
                    } else {
                        Color::Black
                    },
                    config,
                }
            });
            install_idle_bridge(&mut app);
            app.connection = ConnectionState::Connected;
            app.engine_ready = true;
            app.auto_search = true;
            let live = live_snapshot(&app);
            app.begin_editor(&ctx);
            assert!(app.editor.is_none());
            assert_eq!(app.deferred_action, Some(DeferredAction::Edit));
            assert!(app.interactive_retiring && app.restarting);
            assert_paused(&app);
            assert_eq!(live_snapshot(&app), live);
            app.engine_event(EngineEvent::StateChanged(EngineState::Ready));
            app.engine_event(ready_event());
            app.prepare_engine_search(&ctx);
            assert!(app.editor.is_none());
            assert!(!app.ready_received && !app.engine_ready);
            assert_paused(&app);
            complete_retirement(&mut app, &ctx);
            assert!(app.editor.is_some());
            assert_eq!(
                app.editor.as_ref().unwrap().draft.squares(),
                live.position.squares()
            );
            assert_eq!(live_snapshot(&app), live);
            match finish {
                1 => app.cancel_editor(&ctx),
                2 => {
                    app.editor.as_mut().unwrap().fen = STARTPOS_FEN.replace("0 1", "17 23");
                    app.import_editor_fen();
                    app.apply_editor(&ctx);
                    assert_eq!(app.game.position.fullmove_number(), 23);
                    assert!(app.game.history().is_empty());
                }
                _ => {}
            }
            let after = live_snapshot(&app);
            for _ in 0..2 {
                app.engine_event(EngineEvent::StateChanged(EngineState::Ready));
                app.engine_event(ready_event());
                app.prepare_engine_search(&ctx);
                app.reconcile_control(&ctx);
                assert_eq!(live_snapshot(&app), after);
                assert_paused(&app);
                assert!(
                    app.error.is_none(),
                    "a queue error must not cause the pause under test"
                );
                assert_no_executor(&app);
            }
        }
    }
}

#[test]
fn editor_locks_game_controls_connection_and_search_preparation() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    configure_draft(&mut app);
    app.navigate(1, &ctx);
    app.begin_editor(&ctx);
    let live = live_snapshot(&app);
    let draft = app.editor.as_ref().unwrap().draft.clone();
    let sequence = app.editor_sequence;
    let run_sequence = app.run_sequence;
    assert!(!app.can_move());
    app.begin_editor(&ctx);
    app.new_game(&ctx);
    app.resign(&ctx);
    app.undo_one(&ctx);
    app.navigate(0, &ctx);
    app.connect(&ctx);
    app.toggle_analysis(&ctx);
    for side in [Color::Red, Color::Black] {
        app.set_engine_control(side, true, &ctx);
    }
    for action in [
        BoardAction::Select(64),
        BoardAction::Move("b7e7".parse().unwrap()),
        BoardAction::ClearSelection,
    ] {
        app.handle_board_action(action);
    }
    assert_eq!(live_snapshot(&app), live);
    assert_eq!(app.editor.as_ref().unwrap().draft, draft);
    assert_eq!(app.editor_sequence, sequence);
    assert_eq!(app.run_sequence, run_sequence);
    assert_eq!(app.session, 7);
    assert!(app.error.is_none());
    assert_paused(&app);
    assert_no_executor(&app);
    // Stale scheduling flags cannot enqueue any work while the draft is open.
    app.engine_ready = true;
    app.auto_search = true;
    app.analysis_running = true;
    app.prepare_engine_search(&ctx);
    assert_cleared(&app);
    assert!(app.error.is_none());
    assert_eq!(live_snapshot(&app), live);
    assert!(app.auto_search && app.analysis_running);
    app.cancel_editor(&ctx);
    assert_paused(&app);
}

#[test]
fn closing_blocks_editor_apply_cancel_import_copy_and_mutations() {
    for close_state in [
        CloseState::Waiting,
        CloseState::Unconfirmed("cleanup still pending".into()),
        CloseState::Confirmed,
    ] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        app.begin_editor(&ctx);
        app.editor.as_mut().unwrap().draft.set_counts(17, 23);
        app.editor.as_mut().unwrap().fen = STARTPOS_FEN.into();
        let draft = app.editor.as_ref().unwrap().draft.clone();
        let live = live_snapshot(&app);
        let sequence = app.editor_sequence;
        app.close_state = close_state;
        app.begin_editor(&ctx);
        app.apply_editor(&ctx);
        app.cancel_editor(&ctx);
        app.import_editor_fen();
        app.handle_editor_action(EditorBoardAction::Erase(4));
        let output = ctx.run(egui::RawInput::default(), |ctx| app.copy_editor_fen(ctx));
        assert!(output.platform_output.copied_text.is_empty());
        assert_eq!(app.editor.as_ref().unwrap().draft, draft);
        assert_eq!(app.editor.as_ref().unwrap().fen, STARTPOS_FEN);
        assert!(app.editor.as_ref().unwrap().error.is_none());
        assert_eq!(app.editor_sequence, sequence);
        assert_eq!(live_snapshot(&app), live);
        assert_paused(&app);
    }
}

#[test]
fn ready_resumes_only_the_current_play_or_analysis_intent() {
    for kind in 0..3 {
        let mut app = app();
        let config = configure_draft(&mut app);
        install_idle_bridge(&mut app);
        if kind == 1 {
            app.game.set_engine_control([true, false]);
        }
        app.desired_run = Some(match kind {
            0 => RunRequest::Connected(config),
            1 => RunRequest::Play {
                side: Color::Red,
                config,
            },
            _ => RunRequest::Analysis(config),
        });
        app.run_sequence = 5;
        app.active_run_sequence = Some(5);
        app.connection = ConnectionState::Connected;
        app.settings.draft.multipv = "2".into();
        app.engine_event(ready_event());
        assert!(app.engine_ready && app.ready_received);
        assert_eq!(app.engine_name.as_deref(), Some("ready fixture"));
        assert_eq!(app.engine_author, "fixture author");
        assert_eq!(app.engine_protocol, Some(ProtocolKind::Ucci));
        assert_eq!(app.multipv_range, Some((1, 3)));
        assert_eq!(app.multipv, 2);
        assert_eq!(app.auto_search, kind == 1);
        assert_eq!(app.analysis_running, kind == 2);
        app.prepare_engine_search(&egui::Context::default());
        assert_eq!(app.game.pending.is_some(), kind != 0);
        assert!(
            app.error.is_none(),
            "NewGame/Search must enqueue on the no-process bridge"
        );
        assert!(app.handle.is_none() && app.process_id.is_none());
        let pending = app.game.pending;
        app.engine_event(EngineEvent::Ready {
            protocol: ProtocolKind::Uci,
            name: "duplicate".into(),
            author: "stale".into(),
            options: vec![],
        });
        assert_eq!(app.engine_name.as_deref(), Some("ready fixture"));
        assert_eq!(app.game.pending, pending);
    }
}

#[test]
fn cleanup_failure_stays_visible_and_prevents_replacement_after_quiet_actions() {
    let mut app = app();
    let ctx = egui::Context::default();
    mainline(&mut app);
    configure_draft(&mut app);
    hold_retirement(&mut app);
    app.set_engine_control(Color::Red, true, &ctx);
    app.complete_interactive_shutdown(Some("shutdown fixture".into()));
    app.reconcile_control(&ctx);
    let expected = "回收未确认：普通引擎：shutdown fixture";
    assert_eq!(
        app.cleanup_problem().as_deref(),
        Some("普通引擎：shutdown fixture")
    );
    assert_paused(&app);
    assert_no_executor(&app);
    assert!(text_center(&frame(&mut app, &ctx, vec![]), expected).is_some());
    for action in 0..3 {
        let sequence = app.run_sequence;
        match action {
            0 => app.set_engine_control(Color::Red, true, &ctx),
            1 => app.toggle_analysis(&ctx),
            _ => app.connect(&ctx),
        }
        assert_eq!(app.run_sequence, sequence);
        assert!(app.error.as_deref().unwrap().contains("shutdown fixture"));
        assert_paused(&app);
        assert_no_executor(&app);
    }
    app.undo_one(&ctx);
    assert_eq!(app.game.cursor(), 3);
    app.begin_editor(&ctx);
    assert!(app.editor.is_some());
    assert!(text_center(&frame(&mut app, &ctx, vec![]), expected).is_some());
    app.cancel_editor(&ctx);
    app.begin_editor(&ctx);
    app.editor.as_mut().unwrap().draft.set_counts(17, 23);
    app.apply_editor(&ctx);
    assert!(app.editor.is_none());
    assert_eq!(app.game.position.fullmove_number(), 23);
    assert_eq!(
        app.interactive_shutdown,
        Some(Err("shutdown fixture".into()))
    );
    assert!(text_center(&frame(&mut app, &ctx, vec![]), expected).is_some());
    assert_paused(&app);
    assert_no_executor(&app);
}

#[test]
fn close_clears_queued_run_and_quiet_action_and_waits_for_cleanup() {
    for edit_queued in [false, true] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        configure_draft(&mut app);
        install_idle_bridge(&mut app);
        app.set_engine_control(Color::Red, true, &ctx);
        app.set_engine_control(Color::Black, true, &ctx);
        if edit_queued {
            app.begin_editor(&ctx);
            assert_eq!(app.deferred_action, Some(DeferredAction::Edit));
        }
        let live = live_snapshot(&app);
        let output = request_close_frame(&mut app, &ctx);
        assert!(matches!(app.close_state, CloseState::Waiting));
        assert!(!requests_close(&output));
        assert!(app.desired_run.is_none());
        assert!(app.deferred_action.is_none());
        assert!(app.interactive_retiring);
        app.reconcile_control(&ctx);
        assert!(app.editor.is_none());
        assert_eq!(app.session, 7);
        assert_eq!(live_snapshot(&app), live);
        assert!(!requests_close(&finish_close_frame(&mut app, &ctx)));
        app.complete_interactive_shutdown(None);
        let output = finish_close_frame(&mut app, &ctx);
        assert!(matches!(app.close_state, CloseState::Confirmed));
        assert!(requests_close(&output));
        assert!(!requests_close(&finish_close_frame(&mut app, &ctx)));
        app.reconcile_control(&ctx);
        assert!(app.editor.is_none());
        assert!(app.desired_run.is_none() && app.deferred_action.is_none());
        assert_eq!(live_snapshot(&app), live);
        assert_no_executor(&app);
    }
}

#[test]
fn closing_a_match_waits_for_both_participants_in_either_exit_order() {
    for first in [Color::Red, Color::Black] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        configure_draft(&mut app);
        install_retiring_match(&mut app);
        app.set_engine_control(Color::Black, false, &ctx);
        let live = live_snapshot(&app);
        let session = app.session;
        let output = request_close_frame(&mut app, &ctx);
        assert!(matches!(app.close_state, CloseState::Waiting));
        assert!(!requests_close(&output));
        assert_paused(&app);
        assert!(app.deferred_action.is_none());
        app.match_game
            .as_mut()
            .unwrap()
            .test_shutdown_complete(first, None, &mut app.game);
        app.drain_match_events(&ctx);
        assert!(matches!(app.close_state, CloseState::Waiting));
        assert!(!requests_close(&finish_close_frame(&mut app, &ctx)));
        app.match_game.as_mut().unwrap().test_shutdown_complete(
            first.opposite(),
            None,
            &mut app.game,
        );
        let output = ctx.run(egui::RawInput::default(), |ctx| app.drain_match_events(ctx));
        assert!(matches!(app.close_state, CloseState::Confirmed));
        assert!(requests_close(&output));
        assert!(!requests_close(&finish_close_frame(&mut app, &ctx)));
        app.reconcile_control(&ctx);
        assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
        assert!(app.active_run_sequence != Some(app.run_sequence));
        assert_eq!(app.session, session);
        assert_eq!(live_snapshot(&app), live);
        assert_paused(&app);
    }
}

#[test]
fn finish_close_reports_cleanup_failure_without_claiming_success() {
    let mut app = app();
    let ctx = egui::Context::default();
    hold_retirement(&mut app);
    request_close_frame(&mut app, &ctx);
    assert!(matches!(app.close_state, CloseState::Waiting));
    app.complete_interactive_shutdown(Some("interactive cleanup not confirmed".into()));
    let output = finish_close_frame(&mut app, &ctx);
    let expected = "普通引擎：interactive cleanup not confirmed";
    assert!(matches!(&app.close_state, CloseState::Unconfirmed(error) if error == expected));
    assert_eq!(app.cleanup_problem().as_deref(), Some(expected));
    assert!(app
        .error
        .as_ref()
        .unwrap()
        .contains("interactive cleanup not confirmed"));
    assert!(!requests_close(&output));
    assert!(!requests_close(&finish_close_frame(&mut app, &ctx)));
    assert!(app.desired_run.is_none() && app.deferred_action.is_none());
    assert_no_executor(&app);
}

#[test]
fn rapid_navigation_clears_display_and_pauses_analysis_without_losing_future() {
    let mut app = app();
    let ctx = egui::Context::default();
    let positions = mainline(&mut app);
    let saved = app.game.history().to_vec();
    for cursor in [3, 1, 0, 4, 4, 2] {
        let old = seed_analysis(&mut app);
        let revision = app.game.revision();
        app.analysis_running = true;
        app.navigate(cursor, &ctx);
        assert_paused(&app);
        assert!(app.game.revision() > revision);
        assert_eq!(app.game.position, positions[cursor]);
        assert_eq!(app.game.history(), saved);
        assert!(!app.game.acknowledge_search(old, old.request));
        assert!(!app.game.fail_search(old));
    }
}

#[test]
fn new_game_clears_analysis_at_same_hash_and_keeps_both_sides_manual() {
    for at_root in [true, false] {
        let mut app = app();
        let ctx = egui::Context::default();
        if !at_root {
            mainline(&mut app);
        }
        seed_analysis(&mut app);
        let revision = app.game.revision();
        let hash = app.game.position.zobrist_hash();
        app.analysis_running = true;
        app.flipped = true;
        app.new_game(&ctx);
        assert_paused(&app);
        assert_eq!(app.game.position, Position::startpos());
        assert!(app.game.revision() > revision);
        if at_root {
            assert_eq!(app.game.position.zobrist_hash(), hash);
        }
        assert!(app.game.history().is_empty());
        assert_eq!(app.game.cursor(), 0);
        assert!(
            app.flipped,
            "ownership/new game must not choose board orientation"
        );
        assert_no_executor(&app);
    }
}

#[test]
fn saved_run_outcome_survives_history_and_trials_until_explicit_new_game() {
    for outcome in [
        MatchOutcome::Stopped,
        MatchOutcome::PlyLimit,
        MatchOutcome::EngineFailure {
            side: Color::Black,
            reason: "search timeout".into(),
        },
    ] {
        let mut app = app();
        let ctx = egui::Context::default();
        mainline(&mut app);
        assert!(app.game.start_match([8, 9]));
        assert!(app.game.finish_match(outcome.clone()));
        let position = app.game.position.clone();
        let history = app.game.history().to_vec();
        assert!(app.can_move());
        click_control(&mut app, &ctx, "开局");
        assert_eq!(app.game.position, Position::startpos());
        assert_eq!(app.game.history(), history);
        assert_eq!(app.game.match_outcome(), Some(&outcome));
        app.handle_board_action(BoardAction::Move("a3a4".parse().unwrap()));
        assert!(app.game.in_variation());
        assert_eq!(app.game.match_outcome(), Some(&outcome));
        click_control(&mut app, &ctx, "返回主线");
        assert!(!app.game.in_variation());
        assert_eq!(app.game.position, position);
        assert_eq!(app.game.history(), history);
        assert_eq!(app.game.match_outcome(), Some(&outcome));
        app.new_game(&ctx);
        assert_eq!(app.game.position, Position::startpos());
        assert!(app.game.match_outcome().is_none());
        assert!(app.game.match_sessions().is_none());
        assert!(app.game.history().is_empty());
        assert_paused(&app);
        assert_no_executor(&app);
    }
}

#[test]
fn board_uses_the_available_panel_height_without_an_eval_bar() {
    let mut app = app();
    seed_analysis(&mut app);
    let ctx = egui::Context::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 900.0),
            )),
            ..Default::default()
        },
        |ctx| app.board_panel(ctx),
    );
    assert!(
        output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Circle(circle) if circle.radius > 15.0)
        }),
        "the board must contain full-sized pieces"
    );
    assert!(text_center(&output, "+9.87").is_none());
    assert!(text_center(&output, "启发式").is_none());
}

#[test]
fn history_click_clears_analysis_card_and_eval_bar_in_the_same_render_frame() {
    let mut app = app();
    mainline(&mut app);
    let saved = app.game.history().to_vec();
    seed_analysis(&mut app);
    app.analysis_running = true;
    // Collapsing settings keeps history and analysis on screen. No worker exists.
    app.connection = ConnectionState::Connected;
    let ctx = egui::Context::default();
    let before = frame(&mut app, &ctx, vec![]);
    assert!(text_center(&before, "PV 1  +9.87").is_some());
    let after = click_control(&mut app, &ctx, "开局");
    assert_eq!(app.game.cursor(), 0);
    assert_eq!(app.game.position, Position::startpos());
    assert_eq!(app.game.history(), saved);
    assert_paused(&app);
    assert!(text_center(&after, "PV 1  +9.87").is_none());
    assert!(text_center(&after, "暂无当前局面的评分与推荐着法").is_some());
}

fn board_square(output: &egui::FullOutput, square: u8, flipped: bool) -> egui::Pos2 {
    // Recover the rendered grid from the two generals, rather than duplicate
    // panel margins, evaluation width, board scaling, or font measurements.
    let red = text_center(output, "帥").expect("red general on the rendered board");
    let black = text_center(output, "將").expect("black general on the rendered board");
    let cell = (red.y - black.y).abs() / 9.0;
    let file_offset = f32::from(square % 9) - 4.0;
    let rank = f32::from(square / 9);
    let direction = if flipped { -1.0 } else { 1.0 };
    red + egui::vec2(direction * file_offset * cell, -direction * rank * cell)
}

fn assert_visible_board(output: &egui::FullOutput, size: egui::Vec2) -> egui::Rect {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let frames: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.fill == crate::theme::BOARD_FRAME => {
                // Geometry::fit rebuilds a left-aligned frame using f32 arithmetic.
                // At 880x680 its top can be 118.999985 against a 119.0 canvas
                // edge. Permit only 0.001 point of rounding in this comparison;
                // screen containment and every piece-face check stay exact.
                const FRAME_FIT_EPSILON: f32 = 0.001;
                assert!(
                    shape.clip_rect.expand(FRAME_FIT_EPSILON).contains_rect(rect.rect),
                    "board frame clipped: window={size:?}, expanded_logs={}, pixels_per_point={}, clip={:?}, frame={:?}, overflow_left_top_right_bottom={:?}, stroke={:?}",
                    text_center(output, "收起日志").is_some(),
                    output.pixels_per_point,
                    [shape.clip_rect.min.x, shape.clip_rect.min.y, shape.clip_rect.max.x, shape.clip_rect.max.y],
                    [rect.rect.min.x, rect.rect.min.y, rect.rect.max.x, rect.rect.max.y],
                    [
                        (shape.clip_rect.min.x - rect.rect.min.x).max(0.0),
                        (shape.clip_rect.min.y - rect.rect.min.y).max(0.0),
                        (rect.rect.max.x - shape.clip_rect.max.x).max(0.0),
                        (rect.rect.max.y - shape.clip_rect.max.y).max(0.0),
                    ],
                    rect.stroke,
                );
                assert!(
                    screen.contains_rect(rect.rect),
                    "board frame outside window: window={size:?}, frame={:?}",
                    [rect.rect.min.x, rect.rect.min.y, rect.rect.max.x, rect.rect.max.y],
                );
                Some(rect.rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "one complete board frame must be visible");
    let pieces: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Circle(circle) if circle.fill == crate::theme::PIECE_FACE => {
                let face = egui::Rect::from_center_size(
                    circle.center,
                    egui::Vec2::splat(circle.radius * 2.0),
                );
                assert!(shape.clip_rect.contains_rect(face));
                assert!(frames[0].contains_rect(face));
                assert!(
                    circle.radius >= 10.0,
                    "minimum window must retain usable piece size"
                );
                Some(circle)
            }
            _ => None,
        })
        .collect();
    assert_eq!(pieces.len(), 32, "all starting pieces must remain visible");
    frames[0]
}

#[test]
fn production_style_toolbar_and_board_fit_both_window_sizes_and_log_states() {
    for size in [egui::vec2(1120.0, 820.0), egui::vec2(880.0, 680.0)] {
        let mut app = app();
        let ctx = production_context();
        for expanded in [false, true] {
            app.set_logs_expanded(expanded, &ctx);
            for controls in [[false, false], [true, false], [false, true], [true, true]] {
                app.game.set_engine_control(controls);
                let before = live_snapshot(&app);
                let output = settled_frame_at_size(&mut app, &ctx, size);
                let mut buttons = Vec::new();
                for (label, width) in [
                    ("引擎持红", 92.0),
                    ("引擎持黑", 92.0),
                    ("悔棋", 66.0),
                    ("翻转棋盘", 90.0),
                    ("编辑局面", 90.0),
                    ("音效已开", 90.0),
                ] {
                    let (rect, _) = painted_button(&output, label);
                    assert!(
                        rect.height() >= 36.0 && rect.width() >= width,
                        "{label} must be a full-sized button"
                    );
                    assert!(rect.bottom() < 160.0, "{label} must remain in the toolbar");
                    assert!(egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(rect));
                    assert!(
                        buttons
                            .iter()
                            .all(|previous: &egui::Rect| !previous.intersects(rect)),
                        "toolbar buttons overlap"
                    );
                    buttons.push(rect);
                }
                for (label, selected, color) in [
                    ("引擎持红", controls[0], crate::theme::CONTROL_RED),
                    ("引擎持黑", controls[1], crate::theme::CONTROL_BLACK),
                ] {
                    assert_eq!(
                        painted_button(&output, label).1,
                        if selected { color } else { SURFACE }
                    );
                }
                let board = assert_visible_board(&output, size);
                let log_label = if expanded {
                    "收起日志"
                } else {
                    "展开日志"
                };
                let logs = visible_text_rect(&output, log_label);
                assert!(board.bottom() < logs.top(), "logs must not cover the board");
                assert_eq!(text_center(&output, "实时引擎日志").is_some(), expanded);
                assert!(text_center(
                    &output,
                    if expanded {
                        "展开日志"
                    } else {
                        "收起日志"
                    }
                )
                .is_none());
                // Empty engine path remains actionable in the initial view,
                // including the minimum window with expanded logs.
                visible_text_rect(&output, "选择…");
                visible_text_rect(&output, "高级引擎设置");
                for advanced in ["保存配置", "NNUE 网络（可选）", "线程", "Hash MiB"] {
                    assert!(
                        text_center(&output, advanced).is_none(),
                        "advanced field {advanced} must start collapsed"
                    );
                }
                assert_eq!(live_snapshot(&app), before);
                assert!(app.audio.take_played().is_empty());
                assert_no_executor(&app);
            }
        }
    }
}

#[test]
fn log_toggle_reclaims_board_space_without_changing_game_or_discarding_logs() {
    for size in [egui::vec2(1120.0, 820.0), egui::vec2(880.0, 680.0)] {
        let mut app = app();
        let ctx = production_context();
        app.logs.push(None, "log retention fixture");
        let before = live_snapshot(&app);
        let revision = app.game.revision();
        let collapsed = settled_frame_at_size(&mut app, &ctx, size);
        let original_board = assert_visible_board(&collapsed, size);
        assert!(text_center(&collapsed, "实时引擎日志").is_none());
        click_control_at_size(&mut app, &ctx, size, "展开日志");
        assert!(app.logs_expanded);
        let expanded = settled_frame_at_size(&mut app, &ctx, size);
        let expanded_board = assert_visible_board(&expanded, size);
        assert!(original_board.height() - expanded_board.height() > 50.0);
        visible_text_rect(&expanded, "实时引擎日志");
        assert!(expanded.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains("log retention fixture"))));
        click_control_at_size(&mut app, &ctx, size, "收起日志");
        assert!(!app.logs_expanded);
        let restored = settled_frame_at_size(&mut app, &ctx, size);
        let restored_board = assert_visible_board(&restored, size);
        assert!((restored_board.height() - original_board.height()).abs() < 1.0);
        assert_eq!(live_snapshot(&app), before);
        assert_eq!(app.game.revision(), revision);
        assert_eq!(app.logs.entries.len(), 1);
        assert_eq!(app.logs.entries[0].line, "log retention fixture");
        assert!(app.audio.take_played().is_empty());
        assert_no_executor(&app);
    }
}

#[test]
fn layout_changes_cancel_held_live_and_editor_drags_without_blocking_a_fresh_drag() {
    for editor in [false, true] {
        for change in ["expand logs", "collapse logs", "resize window"] {
            let mut app = app();
            let ctx = production_context();
            let mut size = egui::vec2(1120.0, 820.0);
            if editor {
                app.begin_editor(&ctx);
            }
            if change == "collapse logs" {
                app.set_logs_expanded(true, &ctx);
            }
            let output = settled_frame_at_size(&mut app, &ctx, size);
            let from = board_square(&output, 27, false); // a3 pawn, legal a3a4.
            let to = board_square(&output, 36, false);
            frame_at_size(
                &mut app,
                &ctx,
                size,
                vec![egui::Event::PointerMoved(from), pointer_button(from, true)],
            );
            let dragging = frame_at_size(&mut app, &ctx, size, vec![egui::Event::PointerMoved(to)]);
            assert_eq!(
                dragging.platform_output.cursor_icon,
                egui::CursorIcon::Grabbing
            );
            let before = live_snapshot(&app);
            let revision = app.game.revision();
            let draft = app.editor.as_ref().map(|session| session.draft.clone());
            match change {
                "expand logs" => app.set_logs_expanded(true, &ctx),
                "collapse logs" => app.set_logs_expanded(false, &ctx),
                _ => size = egui::vec2(880.0, 680.0),
            }
            let shifted = settled_frame_at_size(&mut app, &ctx, size);
            let release = board_square(&shifted, 36, false);
            frame_at_size(
                &mut app,
                &ctx,
                size,
                vec![
                    egui::Event::PointerMoved(release),
                    pointer_button(release, false),
                ],
            );
            assert_eq!(live_snapshot(&app), before, "{change}, editor={editor}");
            assert_eq!(app.game.revision(), revision);
            assert_eq!(
                app.editor.as_ref().map(|session| &session.draft),
                draft.as_ref()
            );
            assert!(app.audio.take_played().is_empty());
            assert!(app.error.is_none());

            let output = settled_frame_at_size(&mut app, &ctx, size);
            let from = board_square(&output, 27, false);
            let to = board_square(&output, 36, false);
            frame_at_size(
                &mut app,
                &ctx,
                size,
                vec![egui::Event::PointerMoved(from), pointer_button(from, true)],
            );
            frame_at_size(&mut app, &ctx, size, vec![egui::Event::PointerMoved(to)]);
            frame_at_size(
                &mut app,
                &ctx,
                size,
                vec![egui::Event::PointerMoved(to), pointer_button(to, false)],
            );
            if editor {
                let edited = &app.editor.as_ref().unwrap().draft;
                assert_eq!(edited.squares()[36], draft.as_ref().unwrap().squares()[27]);
                assert!(edited.squares()[27].is_none());
                assert!(edited.revision() > draft.as_ref().unwrap().revision());
                assert_eq!(live_snapshot(&app), before);
                assert!(app.audio.take_played().is_empty());
            } else {
                assert_eq!(app.game.cursor(), 1, "fresh drag after {change}");
                assert_eq!(app.game.history()[0].mv, "a3a4".parse().unwrap());
                assert_eq!(app.audio.take_played(), vec![SoundCue::Move]);
            }
            assert_no_executor(&app);
        }
    }
}

// Only explicit preference edits create this one isolated sidecar. Cleanup
// removes that file and its empty directory, never a user settings directory.
struct PreferenceFile(PathBuf);

impl Drop for PreferenceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(parent) = self.0.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

#[test]
fn default_sound_and_layout_rendering_never_write_preferences() {
    let mut app = app();
    let ctx = production_context();
    let config = app.settings.path.clone().unwrap();
    let sidecar = app.ui_settings.path.clone().unwrap();
    assert_eq!(sidecar, config.with_file_name("engines.toml.ui.toml"));
    assert!(app.ui_settings.values.sound_enabled);
    assert_eq!(app.ui_settings.values.sound_volume, 35);
    assert!(app.audio_notice.is_none());
    assert!(!app.logs_expanded);
    for size in [egui::vec2(1120.0, 820.0), egui::vec2(880.0, 680.0)] {
        for expanded in [false, true, false] {
            app.set_logs_expanded(expanded, &ctx);
            settled_frame_at_size(&mut app, &ctx, size);
            app.poll_audio_notice();
            app.set_sound_enabled(true); // Unchanged preference is not a save.
            assert!(!sidecar.exists());
            assert!(!config.parent().unwrap().exists());
            assert!(app.audio.take_played().is_empty());
        }
    }
    assert_no_executor(&app);
}

#[test]
fn mute_consumes_move_feedback_and_silent_undo_without_replaying_after_unmute() {
    let mut app = app();
    let ctx = egui::Context::default();
    let config = app.settings.path.clone().unwrap();
    let sidecar = app.ui_settings.path.clone().unwrap();
    let _cleanup = PreferenceFile(sidecar.clone());
    app.set_sound_enabled(false);
    assert!(!app.ui_settings.values.sound_enabled);
    assert!(!UiSettings::new(Some(&config)).values.sound_enabled);
    assert!(
        !config.exists(),
        "audio preferences never write the engine catalog"
    );
    for text in ["h2e2", "h7e7"] {
        app.handle_board_action(BoardAction::Move(text.parse().unwrap()));
        assert!(app.audio.take_played().is_empty());
        assert_eq!(app.game.take_move_feedback(), None);
    }
    assert_eq!(app.game.cursor(), 2);
    app.undo_one(&ctx);
    assert_eq!(app.game.cursor(), 1);
    assert!(app.audio.take_played().is_empty());
    app.set_sound_enabled(true);
    assert!(UiSettings::new(Some(&config)).values.sound_enabled);
    app.log_move("after unmute");
    assert!(
        app.audio.take_played().is_empty(),
        "muted moves never queue for replay"
    );
    app.handle_board_action(BoardAction::Move("h7e7".parse().unwrap()));
    assert_eq!(app.game.cursor(), 2);
    assert_eq!(app.audio.take_played(), vec![SoundCue::Move]);
    assert_eq!(app.game.take_move_feedback(), None);
    assert_eq!(
        std::fs::read_dir(sidecar.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
}

#[test]
fn toolbar_mute_label_roundtrips_without_touching_chess_or_engine_state() {
    let mut app = app();
    let ctx = production_context();
    let size = egui::vec2(880.0, 680.0);
    let _cleanup = PreferenceFile(app.ui_settings.path.clone().unwrap());
    let before = live_snapshot(&app);
    let revision = app.game.revision();
    let sequences = (app.run_sequence, app.active_run_sequence);
    let output = settled_frame_at_size(&mut app, &ctx, size);
    let (button, _) = painted_button(&output, "音效已开");
    assert!(button.height() >= 36.0);
    click_control_at_size(&mut app, &ctx, size, "音效已开");
    if AudioPlayer::supported() {
        assert!(!app.ui_settings.values.sound_enabled);
        let output = settled_frame_at_size(&mut app, &ctx, size);
        visible_text_rect(&output, "音效已关");
        assert!(text_center(&output, "音效已开").is_none());
        click_control_at_size(&mut app, &ctx, size, "音效已关");
        assert!(app.ui_settings.values.sound_enabled);
    } else {
        assert!(app.ui_settings.values.sound_enabled);
        assert!(!app.ui_settings.path.as_ref().unwrap().exists());
    }
    assert_eq!(live_snapshot(&app), before);
    assert_eq!(app.game.revision(), revision);
    assert_eq!((app.run_sequence, app.active_run_sequence), sequences);
    assert!(app.audio.take_played().is_empty());
    assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
}

#[test]
fn close_shuts_audio_down_before_engine_cleanup_and_ignores_late_feedback() {
    let mut app = app();
    let ctx = egui::Context::default();
    let feedback = MoveFeedback {
        captured: true,
        gives_check: true,
        outcome: GameOutcome::Ongoing,
    };
    app.play_move_feedback(feedback);
    assert_eq!(app.audio.take_played(), vec![SoundCue::Check]);
    app.game.set_engine_control([true, false]);
    app.engine_ready = true;
    let (old, _) = app.game.prepare_search(app.session, 100).unwrap();
    assert!(app.game.acknowledge_search(old, 41));
    hold_retirement(&mut app);
    let before = live_snapshot(&app);
    let output = request_close_frame(&mut app, &ctx);
    assert!(!requests_close(&output));
    assert!(matches!(app.close_state, CloseState::Waiting));
    app.handle_best_move(41, Some("h2e2"), 41);
    app.handle_board_action(BoardAction::Move("h2e2".parse().unwrap()));
    app.play_move_feedback(feedback);
    // Bypass app guards to verify close actually shut down the player, rather
    // than merely hiding the sound controls until the worker exits.
    app.audio.play(SoundCue::Move);
    app.audio.set_settings(true, 100);
    app.audio.play(SoundCue::Undo);
    app.set_sound_enabled(false);
    assert!(app.ui_settings.values.sound_enabled);
    assert!(app.audio.take_played().is_empty());
    assert_eq!(live_snapshot(&app), before);
    assert_no_executor(&app);
    app.complete_interactive_shutdown(None);
    assert!(requests_close(&finish_close_frame(&mut app, &ctx)));
    app.play_move_feedback(feedback);
    app.audio.play(SoundCue::Finish);
    assert!(app.audio.take_played().is_empty());
}

#[test]
fn audio_failure_notice_is_logged_once_without_pausing_chess_or_engines() {
    let mut app = app();
    let config = configure_draft(&mut app);
    app.game.set_engine_control([true, false]);
    app.desired_run = Some(RunRequest::Play {
        side: Color::Red,
        config,
    });
    app.engine_ready = true;
    app.auto_search = true;
    let (ticket, _) = app.game.prepare_search(app.session, 100).unwrap();
    assert!(app.game.acknowledge_search(ticket, 41));
    let before = live_snapshot(&app);
    let pending = app.game.pending;
    let requested = request_snapshot(&app.desired_run);
    let previous_logs = app.logs.entries.len();
    app.audio.fail_for_test("app audio device fixture");
    app.poll_audio_notice();
    let notice = app.audio_notice.clone().unwrap();
    assert!(notice.contains("app audio device fixture"));
    assert_eq!(app.logs.entries.len(), previous_logs + 1);
    assert_eq!(app.logs.entries.back().unwrap().line, notice);
    app.audio.fail_for_test("duplicate failure");
    app.poll_audio_notice();
    app.poll_audio_notice();
    assert_eq!(app.logs.entries.len(), previous_logs + 1);
    assert_eq!(app.audio_notice.as_deref(), Some(notice.as_str()));
    assert_eq!(live_snapshot(&app), before);
    assert_eq!(app.game.pending, pending);
    assert_eq!(request_snapshot(&app.desired_run), requested);
    assert_eq!(app.game.engine_control(), [true, false]);
    assert!(app.auto_search && app.engine_ready && !app.restarting);
    assert!(app.error.is_none());
    app.handle_best_move(41, Some("h2e2"), 41);
    assert_eq!(
        app.game.cursor(),
        1,
        "audio failure cannot block a legal move"
    );
    assert!(app.audio.take_played().is_empty());
    assert_eq!(app.game.take_move_feedback(), None);
    assert_no_executor(&app);
}

#[test]
fn manual_and_engine_commits_play_one_cue_with_finish_check_capture_move_priority() {
    for (fen, text, captured, gives_check, outcome, cue) in [
        (
            STARTPOS_FEN,
            "h2e2",
            false,
            false,
            GameOutcome::Ongoing,
            SoundCue::Move,
        ),
        (
            "3k5/9/9/9/9/9/p8/R8/9/4K4 w - - 119 40",
            "a2a3",
            true,
            false,
            GameOutcome::Ongoing,
            SoundCue::Capture,
        ),
        (
            "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 0 1",
            "e8f8",
            false,
            true,
            GameOutcome::Ongoing,
            SoundCue::Check,
        ),
        (
            "5k3/4Rr3/9/9/9/9/9/9/9/3K5 w - - 0 1",
            "e8f8",
            true,
            true,
            GameOutcome::Ongoing,
            SoundCue::Check,
        ),
        (
            "4k4/3P1R3/3Rr4/9/9/4P4/9/9/9/4K4 w - - 0 1",
            "d7e7",
            true,
            true,
            GameOutcome::Win {
                winner: Color::Red,
                reason: WinReason::Checkmate,
            },
            SoundCue::Finish,
        ),
        (
            "4k4/9/3R5/9/9/4P4/9/9/5R3/4K4 w - - 0 1",
            "d7d8",
            false,
            false,
            GameOutcome::Win {
                winner: Color::Red,
                reason: WinReason::Stalemate,
            },
            SoundCue::Finish,
        ),
        (
            "5k3/4R4/9/9/9/9/9/9/9/3K5 w - - 119 40",
            "e8f8",
            false,
            true,
            GameOutcome::Draw(DrawReason::SixtyMoveRule),
            SoundCue::Finish,
        ),
    ] {
        for engine in [false, true] {
            let mut app = app();
            app.game
                .replace_position(Position::from_fen(fen).unwrap())
                .unwrap();
            let mv: xiangqi_core::Move = text.parse().unwrap();
            assert_eq!(app.game.position.piece_at(mv.to).is_some(), captured);
            assert_eq!(app.game.position.outcome(), GameOutcome::Ongoing);
            if engine {
                // An acknowledged ticket is enough for this boundary. No
                // EngineHandle, worker, executable or audio device is needed.
                app.game.set_engine_control([true, false]);
                app.engine_ready = true;
                let (ticket, _) = app.game.prepare_search(app.session, 100).unwrap();
                assert!(app.game.acknowledge_search(ticket, 41));
                app.handle_best_move(41, Some(text), 41);
            } else {
                // Both-manual play uses Analysis routing; committed trial moves
                // still get feedback, unlike an engine's analysis-only result.
                assert_eq!(app.game.mode, GameMode::Analysis);
                app.handle_board_action(BoardAction::Move(mv));
            }
            assert_eq!(app.game.cursor(), 1, "{fen}: {text}, engine={engine}");
            assert_eq!(app.game.history()[0].mv, mv);
            assert_eq!(app.game.position.outcome(), outcome);
            assert_eq!(app.game.position.is_in_check(Color::Black), gives_check);
            assert_eq!(
                app.audio.take_played(),
                vec![cue],
                "{fen}: {text}, engine={engine}"
            );
            assert_eq!(
                app.game.take_move_feedback(),
                None,
                "log_move must consume feedback"
            );
            let committed = live_snapshot(&app);
            if engine {
                app.handle_best_move(41, Some(text), 41);
            } else {
                app.handle_board_action(BoardAction::ClearSelection);
            }
            app.log_move("duplicate notification");
            app.log_move("duplicate notification");
            assert_eq!(live_snapshot(&app), committed);
            assert!(
                app.audio.take_played().is_empty(),
                "a consumed move cannot replay"
            );
            assert_no_executor(&app);
        }
    }
}

#[test]
fn stale_invalid_and_analysis_bestmoves_never_produce_a_move_sound() {
    for rejected in [
        "generation",
        "latest",
        "session",
        "invalid move",
        "cancelled",
    ] {
        let mut app = app();
        let ctx = egui::Context::default();
        app.game.set_engine_control([true, false]);
        app.engine_ready = true;
        let session = if rejected == "session" {
            app.session - 1
        } else {
            app.session
        };
        let (ticket, _) = app.game.prepare_search(session, 100).unwrap();
        assert!(app.game.acknowledge_search(ticket, 41));
        if rejected == "cancelled" {
            app.request_run(None, None, &ctx);
        }
        let before = live_snapshot(&app);
        app.handle_best_move(
            if rejected == "generation" { 40 } else { 41 },
            Some(if rejected == "invalid move" {
                "a0b1"
            } else {
                "h2e2"
            }),
            if rejected == "latest" { 42 } else { 41 },
        );
        assert_eq!(live_snapshot(&app), before, "{rejected}");
        assert_eq!(app.game.take_move_feedback(), None);
        assert!(app.audio.take_played().is_empty(), "{rejected}");
        assert_eq!(app.error.is_some(), rejected == "invalid move");
        assert_no_executor(&app);
    }

    let mut app = app();
    let old = seed_analysis(&mut app);
    app.engine_ready = true;
    app.analysis_running = true;
    let before = live_snapshot(&app);
    for (generation, latest) in [
        (old.request, old.request + 1),
        (old.request, old.request),
        (old.request, old.request),
    ] {
        app.handle_best_move(generation, Some("h2e2"), latest);
        assert_eq!(live_snapshot(&app), before);
        assert_eq!(app.game.take_move_feedback(), None);
        assert!(app.audio.take_played().is_empty());
    }
    assert!(!app.analysis_running);
    assert!(app.game.pending.is_none());
    assert_no_executor(&app);
}

#[test]
fn selections_invalid_moves_history_replay_and_editor_changes_are_silent() {
    let mut app = app();
    let ctx = egui::Context::default();
    app.handle_board_action(BoardAction::Select(25));
    assert_eq!(app.game.selected, Some(25));
    assert!(app.audio.take_played().is_empty());
    app.handle_board_action(BoardAction::Move("h2e2".parse().unwrap()));
    assert_eq!(app.audio.take_played(), vec![SoundCue::Move]);
    let tip = live_snapshot(&app);
    app.handle_board_action(BoardAction::Select(64));
    app.handle_board_action(BoardAction::ClearSelection);
    app.handle_board_action(BoardAction::Move("a9b8".parse().unwrap()));
    assert!(app.error.is_some());
    assert_eq!(live_snapshot(&app), tip);
    assert!(app.audio.take_played().is_empty());

    for cursor in [0, 1, 1, 0, 1] {
        app.navigate(cursor, &ctx);
        app.log_move("history repaint");
        assert_eq!(app.game.cursor(), cursor);
        assert!(app.audio.take_played().is_empty());
    }
    assert_eq!(live_snapshot(&app), tip);
    app.flip_board(&ctx);
    app.begin_editor(&ctx);
    app.handle_editor_action(EditorBoardAction::Move("a0e4".parse().unwrap()));
    app.handle_editor_action(EditorBoardAction::Erase(85));
    app.editor.as_mut().unwrap().fen = STARTPOS_FEN.into();
    app.import_editor_fen();
    app.cancel_editor(&ctx);
    assert_eq!(live_snapshot(&app), tip);
    app.begin_editor(&ctx);
    app.editor.as_mut().unwrap().fen = STARTPOS_FEN.replace("0 1", "17 23");
    app.import_editor_fen();
    app.apply_editor(&ctx);
    assert_eq!(app.game.position.fullmove_number(), 23);
    app.log_move("editor repaint");
    app.new_game(&ctx);
    app.log_move("new game repaint");
    assert_eq!(app.game.position, Position::startpos());
    assert_eq!(app.game.take_move_feedback(), None);
    assert!(app.audio.take_played().is_empty());
    assert_no_executor(&app);
}

#[test]
fn deferred_undo_sounds_only_after_successful_navigation_and_never_after_close() {
    for completion in ["success", "invalid target", "superseded", "closed"] {
        let mut app = app();
        let ctx = egui::Context::default();
        let positions = mainline(&mut app);
        let history = app.game.history().to_vec();
        hold_retirement(&mut app);
        app.undo_one(&ctx);
        assert_eq!(app.deferred_action, Some(DeferredAction::Undo(3)));
        for _ in 0..3 {
            app.reconcile_control(&ctx);
            app.undo_one(&ctx);
            assert_eq!(app.game.cursor(), 4);
            assert_eq!(app.game.position, positions[4]);
            assert!(app.audio.take_played().is_empty());
        }
        match completion {
            // Exercise the reconciliation success check even if the target
            // becomes invalid while retirement is pending.
            "invalid target" => app.deferred_action = Some(DeferredAction::Undo(99)),
            "superseded" => app.request_run(None, Some(DeferredAction::Navigate(1)), &ctx),
            "closed" => {
                request_close_frame(&mut app, &ctx);
                assert!(app.deferred_action.is_none());
            }
            _ => {}
        }
        complete_retirement(&mut app, &ctx);
        assert_eq!(app.deferred_action, None);
        let expected_cursor = match completion {
            "success" => 3,
            "superseded" => 1,
            _ => 4,
        };
        assert_eq!(app.game.cursor(), expected_cursor);
        assert_eq!(app.game.position, positions[expected_cursor]);
        assert_eq!(app.game.history(), history);
        assert_eq!(
            app.audio.take_played(),
            if completion == "success" {
                vec![SoundCue::Undo]
            } else {
                vec![]
            }
        );
        app.reconcile_control(&ctx);
        app.reconcile_control(&ctx);
        assert!(app.audio.take_played().is_empty());
        assert_no_executor(&app);
    }
}

#[test]
fn undo_waits_for_both_match_workers_before_emitting_one_sound() {
    for first in [Color::Red, Color::Black] {
        let mut app = app();
        let ctx = egui::Context::default();
        let positions = mainline(&mut app);
        install_retiring_match(&mut app);
        app.undo_one(&ctx);
        assert_eq!(app.deferred_action, Some(DeferredAction::Undo(3)));
        assert!(app.audio.take_played().is_empty());
        complete_match_side(&mut app, first, None, &ctx);
        assert_eq!(app.game.cursor(), 4);
        assert!(app.audio.take_played().is_empty());
        complete_match_side(&mut app, first.opposite(), None, &ctx);
        assert_eq!(app.game.cursor(), 3);
        assert_eq!(app.game.position, positions[3]);
        assert_eq!(app.audio.take_played(), vec![SoundCue::Undo]);
        app.reconcile_control(&ctx);
        app.drain_match_events(&ctx);
        assert!(app.audio.take_played().is_empty());
        assert!(app.bridge.is_none() && app.handle.is_none() && app.process_id.is_none());
    }
}
