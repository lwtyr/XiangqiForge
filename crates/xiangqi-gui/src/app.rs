use std::path::PathBuf;
use std::sync::{mpsc, Arc};

use eframe::egui::{self, Color32, RichText};
use xiangqi_core::Color;
use xiangqi_engine::{
    EngineConfig, EngineEvent, EngineHandle, EngineOptionKind, EngineState, LogDir, ProtocolKind,
};

use crate::analysis::AnalysisState;
use crate::audio::{AudioPlayer, SoundCue};
use crate::editor::{EditorTool, PositionEditor};
use crate::engine_bridge::{BridgeCommand, BridgeEvent, EngineBridge};
use crate::fonts;
use crate::logs::LogStore;
use crate::match_game::{MatchConfig, MatchGame, MatchPhase, MatchUpdate};
use crate::settings::{EngineSettings, StartupOptions};
use crate::state::{color_name, GameMode, GameState, MoveFeedback, SearchPurpose};
use crate::theme::{
    card, install_style, primary_button, ACCENT, BACKGROUND, BORDER, ERROR, GREEN, INK, MUTED,
    SURFACE,
};
use crate::ui_preferences::UiSettings;
use crate::widgets::board::{self, BoardAction, BoardInput, EditorBoardAction, EditorBoardInput};

use controls_ui::{DeferredAction, RunRequest};
use editor_ui::EditorSession;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
}

enum CloseState {
    Open,
    Waiting,
    Unconfirmed(String),
    Confirmed,
}

pub struct XiangqiApp {
    game: GameState,
    bridge: Option<EngineBridge>,
    session: u64,
    handle: Option<EngineHandle>,
    connection: ConnectionState,
    engine_state: Option<EngineState>,
    engine_ready: bool,
    ready_received: bool,
    engine_name: Option<String>,
    engine_author: String,
    engine_protocol: Option<ProtocolKind>,
    process_id: Option<u32>,
    settings: EngineSettings,
    ui_settings: UiSettings,
    audio: AudioPlayer,
    audio_notice: Option<String>,
    engine_file_picker: Option<mpsc::Receiver<Option<PathBuf>>>,
    move_time_ms: u64,
    flipped: bool,
    auto_search: bool,
    analysis_running: bool,
    multipv: u32,
    multipv_range: Option<(u32, u32)>,
    analysis: AnalysisState,
    error: Option<String>,
    font_warning: Option<String>,
    logs: LogStore,
    follow_logs: bool,
    logs_expanded: bool,
    close_state: CloseState,
    match_game: Option<MatchGame>,
    match_setup: MatchSetup,
    desired_run: Option<RunRequest>,
    restarting: bool,
    run_sequence: u64,
    active_run_sequence: Option<u64>,
    deferred_action: Option<DeferredAction>,
    interactive_retiring: bool,
    interactive_shutdown: Option<Result<(), String>>,
    editor: Option<EditorSession>,
    editor_sequence: u64,
}

#[derive(Clone)]
struct MatchSetup {
    red: Option<String>,
    black: Option<String>,
    max_plies: usize,
}

impl Default for MatchSetup {
    fn default() -> Self {
        Self {
            red: None,
            black: None,
            max_plies: 400,
        }
    }
}

impl XiangqiApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: StartupOptions) -> Self {
        install_style(&cc.egui_ctx);
        let mut logs = LogStore::default();
        if let Some(render_state) = &cc.wgpu_render_state {
            let adapter = render_state.adapter.get_info();
            logs.push(
                None,
                format!(
                    "图形后端 / Graphics: {:?} ({})",
                    adapter.backend, adapter.name
                ),
            );
        }
        let font_warning = match fonts::install(&cc.egui_ctx) {
            Ok(path) => {
                logs.push(None, format!("中文字体 / Font: {}", path.display()));
                None
            }
            Err(error) => {
                logs.push(
                    None,
                    format!("中文字体加载失败 / Chinese font unavailable: {error}"),
                );
                Some(error)
            }
        };
        let auto_connect = startup.engine.is_some();
        let settings = EngineSettings::new(startup.config, startup.engine);
        if let Some(notice) = &settings.notice {
            logs.push(None, notice);
        }
        let ui_settings = UiSettings::new(settings.path.as_deref());
        let wake_ctx = cc.egui_ctx.clone();
        let audio = AudioPlayer::new(Arc::new(move || wake_ctx.request_repaint()));
        audio.set_settings(
            ui_settings.values.sound_enabled,
            ui_settings.values.sound_volume,
        );
        let mut app = Self {
            game: GameState::default(),
            bridge: None,
            session: 0,
            handle: None,
            connection: ConnectionState::Disconnected,
            engine_state: None,
            engine_ready: false,
            ready_received: false,
            engine_name: None,
            engine_author: String::new(),
            engine_protocol: None,
            process_id: None,
            settings,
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
            font_warning,
            logs,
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
        };
        // A CLI path is an explicit request to connect. An ordinary launch stays idle.
        if auto_connect {
            app.connect(&cc.egui_ctx);
        }
        app
    }

    fn closing(&self) -> bool {
        !matches!(self.close_state, CloseState::Open)
    }

    fn can_move(&self) -> bool {
        !self.closing()
            && self.editor.is_none()
            && !self.match_locked()
            && self.deferred_action.is_none()
            && self.game.can_move()
    }

    fn invalidate_analysis(&mut self) {
        self.game.cancel_search();
        self.analysis.clear();
    }

    fn stop_search(&mut self) {
        self.invalidate_analysis();
        if self.engine_ready {
            if let Err(error) = self.send(BridgeCommand::Stop {
                session: self.session,
            }) {
                self.pause_with_error(format!("无法停止分析：{error}"));
            }
        }
    }

    fn position_changed(&mut self) {
        self.invalidate_analysis();
        if !self.analysis_running || !self.game.is_playing() {
            self.stop_search();
        }
    }

    fn navigate(&mut self, cursor: usize, ctx: &egui::Context) {
        if cursor <= self.game.history().len() {
            self.quiet_action(DeferredAction::Navigate(cursor), ctx);
        }
    }

    fn send(&self, command: BridgeCommand) -> Result<(), String> {
        self.bridge
            .as_ref()
            .ok_or_else(|| "引擎后台不可用".to_owned())?
            .send(command)
    }

    fn show_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.logs.push(None, format!("错误 / Error: {error}"));
        self.error = Some(error);
    }

    fn pause_with_error(&mut self, error: impl Into<String>) {
        self.audio.stop();
        self.invalidate_analysis();
        self.auto_search = false;
        self.analysis_running = false;
        if !self.restarting {
            self.desired_run = None;
            self.game.set_engine_control([false, false]);
            self.game.detach_match();
            self.restarting = true;
            self.retire_execution();
        }
        self.show_error(error);
    }

    fn connect(&mut self, ctx: &egui::Context) {
        if !self.can_choose_engine_file() {
            return;
        }
        match self.settings.connection_config() {
            Ok(config) => self.request_run(Some(RunRequest::Connected(config)), None, ctx),
            Err(error) => self.show_error(error),
        }
    }

    fn disconnect(&mut self, ctx: &egui::Context) {
        if !self.closing() {
            self.request_run(None, None, ctx);
        }
    }

    fn new_game(&mut self, ctx: &egui::Context) {
        self.quiet_action(DeferredAction::NewGame, ctx);
    }

    fn can_resign(&self) -> bool {
        !self.closing()
            && self.editor.is_none()
            && !self.match_locked()
            && self.game.is_playing()
            && !self.game.in_variation()
            && self.game.cursor() == self.game.history().len()
            && self.game.engine_control().iter().filter(|on| **on).count() == 1
    }

    fn resign(&mut self, ctx: &egui::Context) {
        if !self.can_resign() {
            return;
        }
        self.game.resign();
        self.logs.push(None, self.game.status_text());
        self.request_run(None, None, ctx);
        self.audio.play(SoundCue::Finish);
    }

    fn prepare_engine_search(&mut self, ctx: &egui::Context) {
        if self.closing() || self.editor.is_some() || self.match_locked() || !self.engine_ready {
            return;
        }
        let search = match self.game.mode {
            GameMode::Play if self.auto_search => {
                self.game.prepare_search(self.session, self.move_time_ms)
            }
            GameMode::Analysis if self.analysis_running => self.game.prepare_analysis(self.session),
            _ => None,
        };
        if let Some((ticket, request)) = search {
            self.analysis.begin(&self.game.position);
            let multipv = if self.game.mode == GameMode::Analysis {
                self.multipv
            } else {
                1
            };
            if let Err(error) = self.send(BridgeCommand::Search {
                ticket,
                request,
                multipv,
            }) {
                self.game.fail_search(ticket);
                self.pause_with_error(format!("无法提交思考请求：{error}"));
            }
            ctx.request_repaint();
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let events = self
            .bridge
            .as_ref()
            .map(EngineBridge::drain_events)
            .unwrap_or_default();
        for event in events {
            match event {
                BridgeEvent::Connected {
                    session,
                    handle,
                    process_id,
                } if session == self.session => {
                    self.handle = Some(handle);
                    self.process_id = Some(process_id);
                    // Spawned is not ready. A disconnect/close requested in the meantime wins.
                    if !self.closing() && self.connection == ConnectionState::Connecting {
                        self.connection = ConnectionState::Connected;
                    }
                    self.logs
                        .push(None, format!("引擎进程已启动 · PID {process_id}，等待握手"));
                }
                BridgeEvent::Engine { session, event } if session == self.session => {
                    self.engine_event(event);
                }
                BridgeEvent::SearchAccepted { ticket, generation }
                    if ticket.session == self.session
                        && !self.closing()
                        && self.editor.is_none()
                        && !self.match_locked() =>
                {
                    self.game.acknowledge_search(ticket, generation);
                }
                BridgeEvent::CommandFailed {
                    session,
                    ticket,
                    error,
                } if session == self.session => self.command_failed(ticket, error),
                BridgeEvent::Disconnected { session, error } if session == self.session => {
                    self.invalidate_analysis();
                    self.engine_ready = false;
                    self.auto_search = false;
                    self.analysis_running = false;
                    self.connection = ConnectionState::Disconnected;
                    self.engine_state = None;
                    self.handle = None;
                    self.process_id = None;
                    if let Some(error) = error {
                        self.show_error(format!("引擎已断开：{error}"));
                    } else {
                        self.logs.push(None, "引擎已断开");
                    }
                    if !self.restarting && !self.closing() {
                        self.desired_run = None;
                        self.game.set_engine_control([false, false]);
                        self.restarting = true;
                        self.retire_execution();
                    }
                }
                BridgeEvent::ShutdownComplete { error } => {
                    self.complete_interactive_shutdown(error);
                }
                _ => {} // Old sessions cannot affect the board, metadata, or current logs.
            }
        }
        self.finish_close(ctx);
    }

    fn command_failed(
        &mut self,
        ticket: Option<crate::engine_bridge::SearchTicket>,
        error: String,
    ) {
        if let Some(ticket) = ticket {
            // A canceled search cannot pause its replacement.
            if self.game.fail_search(ticket) {
                self.pause_with_error(format!("引擎思考失败：{error}"));
            }
        } else if self.interactive_retiring || self.closing() {
            // Shutdown rejects queued startup/control commands as part of retirement.
            // Keep their diagnostics without presenting a canceled run as a new failure.
            self.logs.push(None, format!("旧引擎命令已结束：{error}"));
        } else {
            self.pause_with_error(error);
        }
    }

    fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::RawLog { direction, line } => self.logs.push(Some(direction), line),
            EngineEvent::StateChanged(state) => {
                self.engine_state = Some(state);
                // Ready here is only a display state, including just before BestMove.
                if matches!(state, EngineState::Stopped | EngineState::Crashed) {
                    self.engine_ready = false;
                    self.auto_search = false;
                    self.analysis_running = false;
                    self.invalidate_analysis();
                }
            }
            EngineEvent::Ready {
                protocol,
                name,
                author,
                options,
            } => {
                if self.closing()
                    || self.match_locked()
                    || self.connection != ConnectionState::Connected
                    || self.ready_received
                {
                    return;
                }
                self.ready_received = true;
                self.engine_ready = true;
                self.engine_name = Some(name);
                self.engine_author = author;
                self.engine_protocol = Some(protocol);
                self.multipv_range = options.iter().find_map(|option| {
                    if !option.name.trim().eq_ignore_ascii_case("MultiPV") {
                        return None;
                    }
                    match option.kind {
                        EngineOptionKind::Spin { min, max, .. } if min <= max && max >= 1 => {
                            let low = min.max(1);
                            let high = max.min(3);
                            (low <= high).then_some((low as u32, high as u32))
                        }
                        _ => None,
                    }
                });
                self.multipv = self.multipv_range.map_or(1, |(min, max)| {
                    self.settings
                        .draft
                        .multipv
                        .parse::<u32>()
                        .unwrap_or(3)
                        .clamp(min, max)
                });
                let current = self.active_run_sequence == Some(self.run_sequence)
                    && self.editor.is_none()
                    && !self.restarting;
                self.auto_search =
                    current && matches!(self.desired_run, Some(RunRequest::Play { .. }));
                self.analysis_running =
                    current && matches!(self.desired_run, Some(RunRequest::Analysis(_)));
                self.logs
                    .push(None, format!("引擎握手完成 · {}", protocol_name(protocol)));
                // Keep NewGame before any Search on the bridge's serialized queue.
                if let Err(error) = self.send(BridgeCommand::NewGame {
                    session: self.session,
                }) {
                    self.pause_with_error(format!("无法初始化引擎新局：{error}"));
                }
            }
            EngineEvent::SearchInfo { generation, info } => {
                if self.closing()
                    || self.editor.is_some()
                    || self.match_locked()
                    || !self.engine_ready
                {
                    return;
                }
                if let Some(handle) = &self.handle {
                    let latest = handle.latest_generation();
                    if self
                        .game
                        .accepts_generation(self.session, generation, latest)
                    {
                        self.analysis.update(&info);
                    }
                }
            }
            EngineEvent::BestMove {
                generation, best, ..
            } => {
                if self.closing()
                    || self.editor.is_some()
                    || self.match_locked()
                    || !self.engine_ready
                {
                    return;
                }
                let Some(handle) = &self.handle else { return };
                // Do not require handle.state() == Searching: Ready may precede this event.
                let latest = handle.latest_generation();
                self.handle_best_move(generation, best.as_deref(), latest);
            }
            EngineEvent::Error(error) => {
                self.engine_ready = false;
                self.pause_with_error(format!("引擎错误：{error}"));
            }
            EngineEvent::Terminated(code) => {
                self.engine_ready = false;
                self.auto_search = false;
                self.analysis_running = false;
                self.invalidate_analysis();
                let message = format!("引擎进程已退出 · exit {code:?}");
                if !self.closing() && self.connection != ConnectionState::Disconnecting {
                    self.pause_with_error(message);
                } else {
                    self.logs.push(None, message);
                }
            }
        }
    }

    fn handle_best_move(&mut self, generation: u64, best: Option<&str>, latest: u64) {
        if self.closing() || self.editor.is_some() || self.match_locked() || !self.engine_ready {
            return;
        }
        if self
            .game
            .pending
            .is_some_and(|pending| pending.purpose == SearchPurpose::Analysis)
        {
            if self.game.finish_analysis(self.session, generation, latest) {
                self.analysis_running = false;
                self.desired_run = None;
                self.logs.push(None, "引擎结束当前分析；可手动重新开始");
            }
            return;
        }
        match self
            .game
            .accept_engine_move(self.session, generation, latest, best)
        {
            Ok(true) => {
                self.analysis.clear();
                self.error = None;
                self.log_move("引擎");
            }
            Ok(false) => {}
            Err(error) => self.pause_with_error(error),
        }
    }

    fn log_move(&mut self, who: &str) {
        if let Some(feedback) = self.game.take_move_feedback() {
            self.play_move_feedback(feedback);
        }
        if let Some(notation) = &self.game.last_notation {
            self.logs.push(None, format!("{who} · {notation}"));
        }
        if !self.game.is_playing() {
            self.logs.push(None, self.game.status_text());
            self.desired_run = None;
            self.auto_search = false;
            self.analysis_running = false;
            self.game.set_engine_control([false, false]);
            self.invalidate_analysis();
            self.restarting = true;
            self.retire_execution();
        }
    }

    fn handle_board_action(&mut self, action: BoardAction) {
        if !self.can_move() {
            return;
        }
        let result = match action {
            BoardAction::Select(square) => {
                // A drag may start on an opponent piece. Selection must never
                // turn that gesture into a capture through GameState::click.
                if square < 90
                    && self.game.selected != Some(square)
                    && self
                        .game
                        .position
                        .piece_at(square)
                        .is_some_and(|piece| piece.color == self.game.position.side_to_move())
                {
                    self.game.click(square)
                } else {
                    Ok(false)
                }
            }
            BoardAction::Move(mv) => self.game.play_user(mv).map(|()| true),
            BoardAction::ClearSelection => {
                self.game.selected = None;
                Ok(false)
            }
        };
        match result {
            Ok(true) => {
                let analysis_mode = self.game.mode == GameMode::Analysis;
                self.log_move(if analysis_mode { "试走" } else { "你" });
                if analysis_mode {
                    self.position_changed();
                } else {
                    self.analysis.clear();
                }
                if self.auto_search || self.analysis_running {
                    self.error = None;
                }
            }
            Ok(false) => {}
            // A bad gesture never resets the position or starts another search.
            Err(error) => self.show_error(error),
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        match self.close_state {
            CloseState::Open => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_state = CloseState::Waiting;
                self.audio.shutdown();
                self.desired_run = None;
                self.deferred_action = None;
                self.restarting = false;
                self.game.detach_match();
                self.game.set_engine_control([false, false]);
                self.invalidate_analysis();
                self.auto_search = false;
                self.analysis_running = false;
                self.engine_ready = false;
                self.engine_file_picker = None;
                self.logs.push(None, "正在关闭：等待所有引擎退出并确认回收");
                self.retire_execution();
                self.finish_close(ctx);
            }
            CloseState::Waiting => ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose),
            // A second, deliberate close after a visible failure is allowed, not called success.
            CloseState::Unconfirmed(_) | CloseState::Confirmed => {}
        }
    }

    fn connection_text(&self) -> &'static str {
        match self.close_state {
            CloseState::Waiting => return "正在退出，等待确认回收",
            CloseState::Unconfirmed(_) => return "未确认回收 / Cleanup not confirmed",
            CloseState::Confirmed => return "已确认退出",
            CloseState::Open => {}
        }
        if self.game.mode == GameMode::Match || self.match_locked() {
            return self.match_phase_text();
        }
        match self.connection {
            ConnectionState::Disconnected => "未连接",
            ConnectionState::Connecting => "正在启动引擎…",
            ConnectionState::Disconnecting => "正在断开…",
            ConnectionState::Connected => match self.engine_state {
                Some(EngineState::Starting) => "正在启动…",
                Some(EngineState::Handshaking) => "正在握手…",
                Some(EngineState::Searching) => "引擎正在思考",
                Some(EngineState::Stopping) => "正在停止思考…",
                Some(EngineState::Crashed) => "引擎异常退出",
                Some(EngineState::Stopped) => "引擎已停止",
                _ if !self.engine_ready => "等待引擎就绪",
                _ if self.game.mode == GameMode::Analysis && !self.analysis_running => {
                    "就绪 · 分析已暂停"
                }
                _ if self.game.mode == GameMode::Play
                    && !self.auto_search
                    && self.game.is_playing() =>
                {
                    "就绪 · 自动思考已暂停"
                }
                _ => "引擎已就绪",
            },
        }
    }

    fn top_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("title")
            .frame(egui::Frame::none().fill(SURFACE).inner_margin(egui::Margin::symmetric(20.0, 12.0)))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (side, label) in [(Color::Red, "引擎持红"), (Color::Black, "引擎持黑")] {
                        let selected = self.game.engine_controls(side);
                        let color = if side == Color::Red {
                            crate::theme::CONTROL_RED
                        } else {
                            crate::theme::CONTROL_BLACK
                        };
                        let button = egui::Button::new(
                            RichText::new(label).strong().color(if selected { Color32::WHITE } else { color }),
                        )
                        .selected(selected)
                        .fill(if selected { color } else { SURFACE })
                        .stroke(egui::Stroke::new(if selected { 1.5 } else { 1.0 }, if selected { color } else { BORDER }))
                        .min_size(egui::vec2(92.0, 36.0));
                        if ui.add_enabled(self.can_change_control(), button)
                            .on_hover_text("按下由引擎控制这一方；再次点击交还手动走棋")
                            .clicked()
                        {
                            self.set_engine_control(side, !selected, ctx);
                        }
                    }
                    ui.separator();
                    let change_board = !self.closing() && self.editor.is_none() && self.deferred_action.is_none();
                    if ui.add_enabled(change_board && self.game.cursor() > 0, egui::Button::new("悔棋").min_size(egui::vec2(66.0, 36.0)))
                        .on_hover_text("暂停自动落子并回退一着，保留后续历史").clicked()
                    { self.undo_one(ctx); }
                    if ui.add_enabled(!self.closing(), egui::Button::new("翻转棋盘").min_size(egui::vec2(90.0, 36.0))).clicked() {
                        self.flip_board(ctx);
                    }
                    if ui.add_enabled(change_board, egui::Button::new("编辑局面").min_size(egui::vec2(90.0, 36.0))).clicked() {
                        self.begin_editor(ctx);
                    }
                    ui.separator();
                    let enabled = self.ui_settings.values.sound_enabled;
                    if ui.add_enabled(
                        !self.closing() && AudioPlayer::supported(),
                        egui::Button::new(if enabled { "音效已开" } else { "音效已关" })
                            .selected(enabled)
                            .min_size(egui::vec2(90.0, 36.0)),
                    )
                    .on_hover_text(if AudioPlayer::supported() { "点击切换音效；音量和试听位于右侧音效设置" } else { "当前平台暂不支持音效播放" })
                    .clicked() {
                        self.set_sound_enabled(!enabled);
                    }
                });
                if self.font_warning.is_some() {
                    ui.colored_label(ACCENT, "中文字体加载失败 / Chinese font unavailable. Set XIANGQIFORGE_FONT and restart.");
                }
                match &self.close_state {
                    CloseState::Waiting => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("正在退出引擎，请稍候… / Waiting for engine shutdown…");
                        });
                    }
                    CloseState::Unconfirmed(error) => {
                        ui.colored_label(ERROR, "未确认回收 / Cleanup not confirmed. 可再次关闭窗口 / Close the window again to exit.");
                        ui.add(egui::Label::new(RichText::new(error).small().color(ERROR)).wrap());
                    }
                    _ => {}
                }
            });
    }

    fn control_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("controls")
            .default_width(310.0)
            .width_range(220.0..=500.0)
            .resizable(true)
            .frame(egui::Frame::none().fill(BACKGROUND).inner_margin(12.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("control-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_enabled_ui(!self.closing(), |ui| {
                            if self.editor.is_some() {
                                self.editor_controls(ui);
                                return;
                            }
                            card().show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let ready = self.engine_ready
                                        || self.match_game.as_ref().is_some_and(|game| {
                                            game.phase() == MatchPhase::Playing
                                        });
                                    let color = if ready { GREEN } else { MUTED };
                                    ui.colored_label(color, "●");
                                    ui.label(RichText::new(self.connection_text()).strong());
                                });
                                ui.horizontal_wrapped(|ui| {
                                    for side in [Color::Red, Color::Black] {
                                        let controller = if self.game.engine_controls(side) {
                                            "引擎"
                                        } else {
                                            "手动"
                                        };
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {controller}",
                                                color_name(side)
                                            ))
                                            .small()
                                            .color(if side == Color::Red { ACCENT } else { INK }),
                                        );
                                    }
                                });
                                if self.match_game.is_some() {
                                    self.participant_status(ui);
                                } else if let Some(name) = &self.engine_name {
                                    ui.add(
                                        egui::Label::new(RichText::new(name).small().color(MUTED))
                                            .wrap(),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        if let Some(protocol) = self.engine_protocol {
                                            ui.label(
                                                RichText::new(protocol_name(protocol))
                                                    .small()
                                                    .color(MUTED),
                                            );
                                        }
                                        if let Some(pid) = self.process_id {
                                            ui.label(
                                                RichText::new(format!("PID {pid}"))
                                                    .small()
                                                    .color(MUTED),
                                            );
                                        }
                                    });
                                }
                                if let Some(notice) = &self.audio_notice {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(notice).small().color(ACCENT),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                            ui.add_space(6.0);
                            egui::CollapsingHeader::new("引擎配置与连接")
                                .id_salt("engine-settings")
                                .default_open(self.settings.draft.executable.is_empty())
                                .show(ui, |ui| self.engine_controls(ui));
                            egui::CollapsingHeader::new("对局设置")
                                .id_salt("game-settings")
                                .show(ui, |ui| self.game_controls(ui));
                            self.sound_controls(ui);
                            ui.add_space(8.0);
                            ui.add_enabled_ui(self.deferred_action.is_none(), |ui| {
                                self.history_controls(ui)
                            });
                            ui.add_space(8.0);
                            self.analysis_controls(ui);
                            self.analysis_card(ui);
                        });
                        let notice = self
                            .cleanup_problem()
                            .map(|error| format!("回收未确认：{error}"))
                            .or_else(|| self.error.clone());
                        if let Some(error) = &notice {
                            ui.add_space(10.0);
                            card().show(ui, |ui| {
                                ui.label(RichText::new("提示 / Notice").strong().color(ERROR));
                                ui.add(
                                    egui::Label::new(RichText::new(error).color(ERROR))
                                        .wrap()
                                        .selectable(true),
                                );
                            });
                        }
                        if let Some(warning) = &self.font_warning {
                            ui.add_space(10.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Font warning: {warning}"))
                                        .small()
                                        .color(ACCENT),
                                )
                                .wrap(),
                            );
                        }
                    });
            });
    }

    fn history_controls(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            let cursor = self.game.cursor();
            let length = self.game.history().len();
            ui.horizontal(|ui| {
                ui.label(RichText::new("着法历史").strong());
                ui.label(
                    RichText::new(format!("{cursor} / {length}"))
                        .small()
                        .color(MUTED),
                );
                if self.game.in_variation() {
                    ui.colored_label(ACCENT, "临时分析线");
                }
            });
            let mut target = None;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(cursor > 0, egui::Button::new("开局"))
                    .clicked()
                {
                    target = Some(0);
                }
                if ui
                    .add_enabled(cursor < length, egui::Button::new("前进"))
                    .clicked()
                {
                    target = Some(cursor + 1);
                }
                if ui
                    .add_enabled(cursor < length, egui::Button::new("末尾"))
                    .clicked()
                {
                    target = Some(length);
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("move-history")
                .max_height(125.0)
                .show(ui, |ui| {
                    if ui.selectable_label(cursor == 0, "初始局面").clicked() {
                        target = Some(0);
                    }
                    for (index, ply) in self.game.history().iter().enumerate() {
                        let side = if ply.mover == Color::Red {
                            "红"
                        } else {
                            "黑"
                        };
                        let label = format!("{:>2}. {side}  {}", ply.fullmove_number, ply.notation);
                        if ui.selectable_label(cursor == index + 1, label).clicked() {
                            target = Some(index + 1);
                        }
                    }
                });
            if let Some(target) = target {
                self.navigate(target, ui.ctx());
            }
            if let Some(outcome) = self.game.match_outcome() {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("最近运行结果：{outcome}"))
                            .small()
                            .color(GREEN),
                    )
                    .wrap(),
                );
            }
            if self.game.in_variation() {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("返回主线").clicked() {
                        self.quiet_action(DeferredAction::Mainline, ui.ctx());
                    }
                    if ui
                        .button("采用当前变化")
                        .on_hover_text("采用当前路径作为主线，舍弃未采用的后续着法")
                        .clicked()
                    {
                        self.quiet_action(DeferredAction::AdoptVariation, ui.ctx());
                    }
                });
            }
            ui.label(
                RichText::new("浏览历史会暂停自动落子；后续着法仍保留")
                    .small()
                    .color(MUTED),
            );
        });
    }

    fn analysis_card(&self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new("局面分析 · 红方视角").strong());
            if self.game.mode == GameMode::Match {
                if let Some(game) = &self.match_game {
                    let side = self.game.position.side_to_move();
                    let participant = game.participant(side);
                    let name = participant
                        .name
                        .as_deref()
                        .unwrap_or(&participant.config.name);
                    ui.label(
                        RichText::new(format!("{} · {name}", color_name(side)))
                            .small()
                            .color(MUTED),
                    );
                }
            } else if let Some(name) = &self.engine_name {
                ui.label(RichText::new(name).small().color(MUTED));
            }
            let depth = self
                .analysis
                .depth
                .map_or_else(|| "—".into(), |n| n.to_string());
            let nps = self
                .analysis
                .nps
                .map_or_else(|| "—".into(), |n| n.to_string());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("深度 {depth} · NPS {nps}"))
                        .small()
                        .color(MUTED),
                );
                if let Some(depth) = self.analysis.seldepth {
                    ui.label(
                        RichText::new(format!("选择深度 {depth}"))
                            .small()
                            .color(MUTED),
                    );
                }
                if let Some(hash) = self.analysis.hashfull {
                    ui.label(
                        RichText::new(format!("Hash {:.1}%", f64::from(hash) / 10.0))
                            .small()
                            .color(MUTED),
                    );
                }
            });
            if self.analysis.lines().is_empty() {
                ui.label(
                    RichText::new("暂无当前局面的评分与推荐着法")
                        .small()
                        .color(MUTED),
                );
            }
            for line in self.analysis.lines() {
                ui.separator();
                let score = line.score.map_or_else(|| "—".into(), |score| score.label());
                ui.label(
                    RichText::new(format!("PV {}  {score}", line.multipv))
                        .strong()
                        .color(GREEN),
                );
                ui.add(
                    egui::Label::new(if line.notation.is_empty() {
                        "等待合法主变"
                    } else {
                        &line.notation
                    })
                    .wrap(),
                );
            }
            ui.label(
                RichText::new("条形比例由评分换算，不是实测胜率")
                    .small()
                    .color(MUTED),
            );
        });
    }

    fn catalog_controls(&mut self, ui: &mut egui::Ui) {
        let mut selected = self.settings.selected_id().map(str::to_owned);
        let previous = selected.clone();
        egui::ComboBox::from_id_salt("saved-engines")
            .selected_text(
                selected
                    .as_ref()
                    .and_then(|id| {
                        self.settings
                            .catalog
                            .engines
                            .iter()
                            .find(|engine| &engine.id == id)
                    })
                    .map_or("未保存的引擎", |engine| engine.name.as_str()),
            )
            .width(ui.available_width() - 16.0)
            .show_ui(ui, |ui| {
                for engine in &self.settings.catalog.engines {
                    ui.selectable_value(&mut selected, Some(engine.id.clone()), &engine.name);
                }
            });
        if selected != previous {
            if let Some(id) = selected {
                if let Err(error) = self.settings.select(&id) {
                    self.show_error(error);
                }
            }
        }
        ui.horizontal(|ui| {
            if ui.button("新增").clicked() {
                self.settings.new_draft();
            }
            if ui.button("保存配置").clicked() {
                match self.settings.save() {
                    Ok(()) => {
                        self.error = None;
                        self.logs.push(None, "引擎配置已保存");
                    }
                    Err(error) => self.show_error(error),
                }
            }
            if ui.button("重新加载").clicked() {
                if let Err(error) = self.settings.reload() {
                    self.show_error(error);
                }
            }
        });
        let path = self.settings.path.as_ref().map_or_else(
            || "未指定配置路径；可用 --config 指定".into(),
            |path| path.display().to_string(),
        );
        ui.add(
            egui::Label::new(RichText::new(path).small().color(MUTED))
                .wrap()
                .selectable(true),
        );
        if let Some(notice) = &self.settings.notice {
            ui.add(egui::Label::new(RichText::new(notice).small().color(ACCENT)).wrap());
        }
    }

    fn engine_controls(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new("引擎配置").strong().size(17.0));
            ui.add_enabled_ui(self.can_choose_engine_file(), |ui| {
                let label = ui.label("引擎可执行文件 (.exe)");
                ui.horizontal(|ui| {
                    let button_width = 66.0;
                    let input_width =
                        (ui.available_width() - button_width - ui.spacing().item_spacing.x)
                            .max(40.0);
                    ui.add_sized(
                        [input_width, ui.spacing().interact_size.y],
                        egui::TextEdit::singleline(&mut self.settings.draft.executable)
                            .id_salt("engine-executable")
                            .hint_text("输入引擎的完整路径"),
                    )
                    .labelled_by(label.id);
                    if ui
                        .add_enabled_ui(cfg!(windows), |ui| {
                            ui.add_sized(
                                [button_width, ui.spacing().interact_size.y],
                                egui::Button::new("选择…"),
                            )
                        })
                        .inner
                        .on_hover_text("选择引擎可执行文件；选中后可点击顶部执方按钮启动")
                        .clicked()
                    {
                        self.choose_engine_file(ui.ctx());
                    }
                });
                egui::CollapsingHeader::new("高级引擎设置")
                    .id_salt("advanced-engine-settings")
                    .show(ui, |ui| {
                        self.catalog_controls(ui);
                        let label = ui.label("引擎名称");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.draft.name)
                                .id_salt("engine-name")
                                .desired_width(f32::INFINITY),
                        )
                        .labelled_by(label.id);
                        let label = ui.label("NNUE 网络（可选）");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.settings.draft.nnue)
                                .id_salt("engine-nnue")
                                .hint_text("可留空；或输入 .nnue 路径")
                                .desired_width(f32::INFINITY),
                        )
                        .labelled_by(label.id);
                        ui.horizontal(|ui| {
                            ui.label("协议");
                            egui::ComboBox::from_id_salt("protocol")
                                .selected_text(protocol_name(self.settings.draft.protocol))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.settings.draft.protocol,
                                        ProtocolKind::AutoDetect,
                                        "AutoDetect",
                                    );
                                    ui.selectable_value(
                                        &mut self.settings.draft.protocol,
                                        ProtocolKind::Uci,
                                        "Uci",
                                    );
                                    ui.selectable_value(
                                        &mut self.settings.draft.protocol,
                                        ProtocolKind::Ucci,
                                        "Ucci",
                                    );
                                });
                        });
                        ui.horizontal(|ui| {
                            let label = ui.label("线程");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.draft.threads)
                                    .id_salt("engine-threads")
                                    .hint_text("1")
                                    .desired_width(42.0),
                            )
                            .labelled_by(label.id);
                            let label = ui.label("Hash MiB");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.draft.hash)
                                    .id_salt("engine-hash")
                                    .hint_text("32")
                                    .desired_width(52.0),
                            )
                            .labelled_by(label.id);
                        });
                        ui.horizontal(|ui| {
                            let label = ui.label("默认分析路数");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.settings.draft.multipv)
                                    .id_salt("engine-multipv")
                                    .hint_text("3")
                                    .desired_width(42.0),
                            )
                            .labelled_by(label.id);
                        });
                        self.participant_controls(ui);
                    });
            });
            if self.engine_file_picker.is_some() {
                ui.label(RichText::new("正在选择引擎文件…").small().color(MUTED));
            }
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                let can_connect = self.connection == ConnectionState::Disconnected
                    && self.engine_file_picker.is_none()
                    && !self.match_locked()
                    && self.game.engine_control() == [false, false]
                    && !self.settings.draft.executable.is_empty();
                if ui
                    .add_enabled(can_connect, primary_button("连接"))
                    .clicked()
                {
                    self.connect(ui.ctx());
                }
                let can_disconnect = matches!(
                    self.connection,
                    ConnectionState::Connecting | ConnectionState::Connected
                );
                if ui
                    .add_enabled(can_disconnect, egui::Button::new("断开"))
                    .clicked()
                {
                    self.disconnect(ui.ctx());
                    ui.ctx().request_repaint();
                }
            });
            ui.label(
                RichText::new("选好引擎后，点击顶部执方按钮即可开始")
                    .small()
                    .color(MUTED),
            );
        });
    }

    fn game_controls(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new("对局设置").strong().size(17.0));
            ui.add_enabled_ui(self.can_choose_engine_file(), |ui| {
                ui.label("引擎每步思考时间");
                ui.add(egui::Slider::new(&mut self.move_time_ms, 100..=10_000).suffix(" ms"));
                ui.horizontal(|ui| {
                    ui.label("双方自动对弈步数上限");
                    ui.add(egui::DragValue::new(&mut self.match_setup.max_plies).range(1..=10_000));
                });
            });
            ui.label(
                RichText::new("每方走一着计一步，按本次自动对弈新增着数计算")
                    .small()
                    .color(MUTED),
            );
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.deferred_action.is_none(),
                        egui::Button::new("开始新局"),
                    )
                    .clicked()
                {
                    self.new_game(ui.ctx());
                }
                if ui
                    .add_enabled(self.can_resign(), egui::Button::new("认输"))
                    .on_hover_text("单方引擎对弈时，可在主线末尾认输")
                    .clicked()
                {
                    self.resign(ui.ctx());
                }
            });
            if let Some(notation) = &self.game.last_notation {
                ui.label(format!("上一着 · {notation}"));
            }
        });
    }

    fn set_logs_expanded(&mut self, expanded: bool, ctx: &egui::Context) {
        if self.logs_expanded != expanded {
            self.logs_expanded = expanded;
            board::cancel_gestures(ctx);
            ctx.request_repaint();
        }
    }

    fn log_panel(&mut self, ctx: &egui::Context) {
        if !self.logs_expanded {
            egui::TopBottomPanel::bottom("engine-log-collapsed")
                .frame(
                    egui::Frame::none()
                        .fill(SURFACE)
                        .inner_margin(egui::Margin::symmetric(16.0, 5.0)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("展开日志").clicked() {
                            self.set_logs_expanded(true, ctx);
                        }
                        ui.label(
                            RichText::new(format!("引擎日志 · {} 条", self.logs.entries.len()))
                                .small()
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(self.connection_text()).small().color(MUTED));
                        });
                    });
                });
            return;
        }
        let max_height = (ctx.screen_rect().height() * 0.5).max(120.0);
        egui::TopBottomPanel::bottom("engine-log")
            .resizable(true)
            .default_height(180.0)
            .height_range(96.0..=max_height)
            .frame(
                egui::Frame::none()
                    .fill(SURFACE)
                    .inner_margin(egui::Margin::symmetric(16.0, 8.0)),
            )
            .show(ctx, |ui| {
                let mut jump_to_end = false;
                ui.horizontal(|ui| {
                    if ui.button("收起日志").clicked() {
                        self.set_logs_expanded(false, ctx);
                    }
                    ui.label(RichText::new("实时引擎日志").strong());
                    ui.label(
                        RichText::new(format!("{} / 1024 条", self.logs.entries.len()))
                            .small()
                            .color(MUTED),
                    );
                    if self.logs.discarded > 0 {
                        ui.label(
                            RichText::new(format!("已淘汰 {} 条", self.logs.discarded))
                                .small()
                                .color(MUTED),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!self.closing(), |ui| {
                            if ui.button("清空").clicked() {
                                self.logs.clear();
                            }
                            jump_to_end = ui.checkbox(&mut self.follow_logs, "跟随").changed()
                                && self.follow_logs;
                        });
                    });
                });
                ui.separator();
                ui.spacing_mut().item_spacing.y = 2.0;
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                let mut scroll = egui::ScrollArea::both()
                    .id_salt("raw-engine-log")
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.follow_logs)
                    .animated(false);
                if jump_to_end {
                    let height =
                        (row_height + ui.spacing().item_spacing.y) * self.logs.entries.len() as f32;
                    scroll = scroll.vertical_scroll_offset(height);
                }
                let output =
                    scroll.show_rows(ui, row_height, self.logs.entries.len(), |ui, rows| {
                        for row in rows {
                            let entry = &self.logs.entries[row];
                            let (direction, color) = match entry.direction {
                                Some(LogDir::Sent) => (">>>", GREEN),
                                Some(LogDir::Received) => ("<<<", INK),
                                Some(LogDir::Stderr) => ("stderr", ERROR),
                                None => ("app", MUTED),
                            };
                            let seconds = entry.elapsed.as_secs();
                            let line = format!(
                                "[{:02}:{:02}.{:03}] {direction:>6}  {}",
                                seconds / 60,
                                seconds % 60,
                                entry.elapsed.subsec_millis(),
                                entry.line
                            );
                            ui.add(
                                egui::Label::new(RichText::new(line).monospace().color(color))
                                    .extend()
                                    .selectable(true),
                            );
                        }
                    });
                // Scrolling up suspends following; checking it again explicitly returns to the tail.
                let bottom = (output.content_size.y - output.inner_rect.height()).max(0.0);
                if self.follow_logs && output.state.offset.y + 2.0 < bottom {
                    self.follow_logs = false;
                }
            });
    }

    fn board_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                let canvas = ui.available_rect_before_wrap();
                let resized = ctx.data_mut(|data| {
                    let id = egui::Id::new("board-canvas-rect");
                    let previous = data.get_temp::<egui::Rect>(id);
                    data.insert_temp(id, canvas);
                    previous.is_some_and(|previous| previous != canvas)
                });
                if resized {
                    board::cancel_gestures(ctx);
                }
                if let Some(editor) = &self.editor {
                    let action = board::show_editor(
                        ui,
                        EditorBoardInput {
                            squares: editor.draft.squares(),
                            side_to_move: editor.draft.side_to_move(),
                            selected: editor.draft.selected(),
                            revision: editor.draft.revision(),
                            session: editor.draft.session(),
                            flipped: self.flipped,
                            interactive: !self.closing(),
                        },
                    );
                    if let Some(action) = action {
                        self.handle_editor_action(action);
                        ctx.request_repaint();
                    }
                    return;
                }
                let interactive = self.can_move();
                let legal = if interactive {
                    self.game.legal_destinations()
                } else {
                    Vec::new()
                };
                let arrows = self.analysis.arrows();
                let action = ui
                    .allocate_ui_with_layout(
                        ui.available_size(),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            board::show(
                                ui,
                                BoardInput {
                                    position: &self.game.position,
                                    selected: self.game.selected,
                                    legal_destinations: &legal,
                                    last_move: self.game.last_move,
                                    flipped: self.flipped,
                                    interactive,
                                    revision: self.game.revision(),
                                    arrows: &arrows,
                                },
                            )
                        },
                    )
                    .inner;
                if let Some(action) = action {
                    self.handle_board_action(action);
                    ctx.request_repaint();
                }
            });
    }
}

impl eframe::App for XiangqiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Cancel pending play before consuming any queued BestMove on a closing frame.
        self.handle_close_request(ctx);
        self.drain_events(ctx);
        self.drain_match_events(ctx);
        self.reconcile_control(ctx);
        self.poll_engine_file(ctx);
        self.poll_audio_notice();
        self.top_panel(ctx);
        self.log_panel(ctx);
        self.control_panel(ctx);
        self.board_panel(ctx);
        self.prepare_engine_search(ctx);
    }
}

impl Drop for XiangqiApp {
    fn drop(&mut self) {
        self.audio.shutdown();
        // An abnormal UI exit still notifies the worker. EngineBridge::Drop is also nonblocking.
        if matches!(self.close_state, CloseState::Open) {
            if let Some(bridge) = &self.bridge {
                let _ = bridge.send(BridgeCommand::Shutdown);
            }
        }
    }
}

#[path = "app_audio.rs"]
mod audio_ui;

#[path = "app_controls.rs"]
mod controls_ui;

#[path = "app_engine_file.rs"]
mod engine_file_ui;

#[path = "app_editor.rs"]
mod editor_ui;

#[path = "app_match.rs"]
mod match_ui;

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;

fn protocol_name(protocol: ProtocolKind) -> &'static str {
    match protocol {
        ProtocolKind::AutoDetect => "AutoDetect",
        ProtocolKind::Uci => "Uci",
        ProtocolKind::Ucci => "Ucci",
    }
}
