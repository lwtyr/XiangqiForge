use super::*;

#[derive(Clone)]
pub(super) enum RunRequest {
    Connected(EngineConfig),
    Play { side: Color, config: EngineConfig },
    Analysis(EngineConfig),
    Match(MatchConfig),
}

impl RunRequest {
    fn controls(&self) -> [bool; 2] {
        match self {
            Self::Play {
                side: Color::Red, ..
            } => [true, false],
            Self::Play {
                side: Color::Black, ..
            } => [false, true],
            Self::Match(_) => [true, true],
            Self::Connected(_) | Self::Analysis(_) => [false, false],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeferredAction {
    Navigate(usize),
    Undo(usize),
    Edit,
    NewGame,
    Mainline,
    AdoptVariation,
}

impl XiangqiApp {
    pub(super) fn can_change_control(&self) -> bool {
        !self.closing()
            && self.editor.is_none()
            && self.engine_file_picker.is_none()
            && self.deferred_action.is_none()
    }

    fn config_for_side(&self, side: Color) -> Result<EngineConfig, String> {
        let selected = match side {
            Color::Red => &self.match_setup.red,
            Color::Black => &self.match_setup.black,
        };
        match selected {
            Some(id) => self.settings.participant_config(id),
            None => self.settings.connection_config(),
        }
    }

    pub(super) fn set_engine_control(&mut self, side: Color, enabled: bool, ctx: &egui::Context) {
        if !self.can_change_control() || self.game.engine_controls(side) == enabled {
            return;
        }
        let mut controls = self.game.engine_control();
        controls[usize::from(side == Color::Black)] = enabled;
        if enabled && !self.game.is_playing() {
            self.show_error("当前局面已结束，请先悔棋、编辑局面或开始新局");
            return;
        }
        let request = (|| {
            Ok::<_, String>(match controls {
                [false, false] => None,
                [true, true] => Some(RunRequest::Match(MatchConfig {
                    red: self.config_for_side(Color::Red)?,
                    black: self.config_for_side(Color::Black)?,
                    move_time_ms: self.move_time_ms,
                    max_plies: self.match_setup.max_plies,
                })),
                _ => {
                    let side = if controls[0] {
                        Color::Red
                    } else {
                        Color::Black
                    };
                    Some(RunRequest::Play {
                        side,
                        config: self.config_for_side(side)?,
                    })
                }
            })
        })();
        match request {
            Ok(request) => self.request_run(request, None, ctx),
            Err(error) => self.show_error(error),
        }
    }

    pub(super) fn toggle_analysis(&mut self, ctx: &egui::Context) {
        if !self.can_change_control() || self.game.engine_control() != [false, false] {
            return;
        }
        if matches!(self.desired_run, Some(RunRequest::Analysis(_))) {
            self.request_run(None, None, ctx);
        } else if self.game.is_playing() {
            match self.settings.connection_config() {
                Ok(config) => self.request_run(Some(RunRequest::Analysis(config)), None, ctx),
                Err(error) => self.show_error(error),
            }
        }
    }

    pub(super) fn request_run(
        &mut self,
        request: Option<RunRequest>,
        action: Option<DeferredAction>,
        ctx: &egui::Context,
    ) {
        if self.closing() {
            return;
        }
        if request.is_some() {
            if let Some(error) = self.cleanup_problem() {
                self.show_error(format!("未确认上次回收，请重新启动应用：{error}"));
                return;
            }
        }
        let Some(sequence) = self.run_sequence.checked_add(1) else {
            self.show_error("引擎控制编号已耗尽，请重新启动应用");
            return;
        };
        self.audio.stop();
        self.run_sequence = sequence;
        let controls = request
            .as_ref()
            .map_or([false, false], RunRequest::controls);
        self.desired_run = request;
        self.deferred_action = action;
        self.restarting = true;
        self.auto_search = false;
        self.analysis_running = false;
        self.invalidate_analysis();
        self.game.detach_match();
        self.game.set_engine_control(controls);
        board::cancel_gestures(ctx);
        if self.cleanup_problem().is_none() {
            self.error = None;
        }
        self.retire_execution();
        self.reconcile_control(ctx);
        ctx.request_repaint();
    }

    pub(super) fn retire_execution(&mut self) {
        if let Some(game) = &mut self.match_game {
            game.stop(&mut self.game);
        }
        if self.bridge.is_some() && !self.interactive_retiring {
            self.interactive_retiring = true;
            self.engine_ready = false;
            self.connection = ConnectionState::Disconnecting;
            if let Err(error) = self.send(BridgeCommand::Shutdown) {
                self.show_error(format!("无法请求引擎退出：{error}"));
                self.interactive_shutdown = Some(Err(error));
            }
        }
    }

    pub(super) fn reconcile_control(&mut self, ctx: &egui::Context) {
        if self.closing() || !self.restarting {
            return;
        }
        if self.bridge.is_some()
            || self.interactive_retiring
            || self.match_game.as_ref().is_some_and(MatchGame::busy)
        {
            return;
        }
        self.restarting = false;
        self.active_run_sequence = None;
        if let Some(action) = self.deferred_action.take() {
            match action {
                DeferredAction::Navigate(cursor) => {
                    self.game.navigate(cursor);
                }
                DeferredAction::Undo(cursor) => {
                    let previous = self.game.cursor();
                    if self.game.navigate(cursor) && self.game.cursor() < previous {
                        self.audio.play(SoundCue::Undo);
                    }
                }
                DeferredAction::Edit => self.open_editor(ctx),
                DeferredAction::NewGame => {
                    self.game.new_game(Color::Red);
                    self.game.set_engine_control([false, false]);
                    self.logs.push(None, "已开始新局；双方手动走棋");
                }
                DeferredAction::Mainline => {
                    self.game.return_to_mainline();
                }
                DeferredAction::AdoptVariation => {
                    self.game.continue_play();
                    self.game.set_engine_control([false, false]);
                }
            }
            self.analysis.clear();
            board::cancel_gestures(ctx);
        }
        let Some(request) = self.desired_run.clone() else {
            return;
        };
        if let Some(error) = self.cleanup_problem() {
            self.desired_run = None;
            self.game.set_engine_control([false, false]);
            self.show_error(format!("未确认上次回收，未启动新的引擎：{error}"));
            return;
        }
        self.match_game = None;
        self.active_run_sequence = Some(self.run_sequence);
        match request {
            RunRequest::Match(config) => {
                let Some(last_session) = self.session.checked_add(2) else {
                    self.pause_with_error("连接编号已耗尽，请重新启动应用");
                    return;
                };
                let sessions = [last_session - 1, last_session];
                self.session = last_session;
                let wake_ctx = ctx.clone();
                match MatchGame::start(
                    config,
                    sessions,
                    Arc::new(move || wake_ctx.request_repaint()),
                ) {
                    Ok(game) => {
                        self.game.start_match(sessions);
                        self.match_game = Some(game);
                        self.logs.push(None, "双方引擎接管当前局面，正在启动");
                    }
                    Err(error) => self.pause_with_error(format!("无法启动双方引擎：{error}")),
                }
            }
            RunRequest::Connected(config)
            | RunRequest::Play { config, .. }
            | RunRequest::Analysis(config) => self.launch_single_engine(config, ctx),
        }
        ctx.request_repaint();
    }

    fn launch_single_engine(&mut self, config: EngineConfig, ctx: &egui::Context) {
        let Some(session) = self.session.checked_add(1) else {
            self.pause_with_error("连接编号已耗尽，请重新启动应用");
            return;
        };
        let wake_ctx = ctx.clone();
        let bridge = match EngineBridge::spawn(Arc::new(move || wake_ctx.request_repaint())) {
            Ok(bridge) => bridge,
            Err(error) => {
                self.pause_with_error(format!("无法启动引擎后台：{error}"));
                return;
            }
        };
        self.bridge = Some(bridge);
        self.interactive_shutdown = None;
        self.session = session;
        self.handle = None;
        self.engine_ready = false;
        self.ready_received = false;
        self.engine_name = None;
        self.engine_author.clear();
        self.engine_protocol = None;
        self.process_id = None;
        self.multipv_range = None;
        self.engine_state = Some(EngineState::Starting);
        self.connection = ConnectionState::Connecting;
        self.logs.push(
            None,
            format!(
                "连接引擎 · session {session} · {}",
                config.executable.display()
            ),
        );
        if let Err(error) = self.send(BridgeCommand::Connect { session, config }) {
            self.pause_with_error(error);
        }
    }

    pub(super) fn quiet_action(&mut self, action: DeferredAction, ctx: &egui::Context) {
        if self.closing() || self.editor.is_some() || self.deferred_action.is_some() {
            return;
        }
        self.request_run(None, Some(action), ctx);
    }

    pub(super) fn undo_one(&mut self, ctx: &egui::Context) {
        if let Some(cursor) = self.game.cursor().checked_sub(1) {
            self.quiet_action(DeferredAction::Undo(cursor), ctx);
        }
    }

    pub(super) fn analysis_controls(&mut self, ui: &mut egui::Ui) {
        let requested = matches!(self.desired_run, Some(RunRequest::Analysis(_)));
        ui.horizontal(|ui| {
            let enabled = self.can_change_control()
                && self.game.engine_control() == [false, false]
                && self.game.is_playing();
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(if requested {
                        "停止分析"
                    } else {
                        "开始分析"
                    }),
                )
                .clicked()
            {
                self.toggle_analysis(ui.ctx());
            }
            ui.label("路数");
            let previous = self.multipv;
            let (min, max) = self.multipv_range.unwrap_or((1, 3));
            ui.add_enabled_ui(
                !self.match_locked() && self.game.engine_control() == [false, false],
                |ui| {
                    egui::ComboBox::from_id_salt("analysis-multipv")
                        .selected_text(self.multipv.to_string())
                        .width(35.0)
                        .show_ui(ui, |ui| {
                            for count in min..=max {
                                ui.selectable_value(&mut self.multipv, count, count.to_string());
                            }
                        });
                },
            );
            if self.multipv != previous {
                self.settings.draft.multipv = self.multipv.to_string();
                self.position_changed();
            }
        });
    }
}
