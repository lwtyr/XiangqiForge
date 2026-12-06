use super::*;

impl XiangqiApp {
    pub(super) fn match_locked(&self) -> bool {
        self.restarting
            || self.interactive_retiring
            || self.match_game.as_ref().is_some_and(MatchGame::busy)
    }

    pub(super) fn cleanup_problem(&self) -> Option<String> {
        let mut errors = Vec::new();
        if let Some(Err(error)) = &self.interactive_shutdown {
            errors.push(format!("普通引擎：{error}"));
        }
        if let Some(error) = self.match_game.as_ref().and_then(MatchGame::cleanup_error) {
            errors.push(format!("双方引擎：{error}"));
        }
        (!errors.is_empty()).then(|| errors.join("；"))
    }

    pub(super) fn drain_match_events(&mut self, ctx: &egui::Context) {
        let current = !self.restarting && self.active_run_sequence == Some(self.run_sequence);
        let updates = self
            .match_game
            .as_mut()
            .map(|game| game.tick(&mut self.game))
            .unwrap_or_default();
        for update in updates {
            match update {
                MatchUpdate::AnalysisBegin(position) if current => self.analysis.begin(&position),
                MatchUpdate::AnalysisInfo(info) if current => self.analysis.update(&info),
                MatchUpdate::PositionChanged(feedback) if current => {
                    self.analysis.clear();
                    self.play_move_feedback(feedback);
                }
                MatchUpdate::Log {
                    side,
                    direction,
                    text,
                } => {
                    self.logs
                        .push(direction, format!("[{}引擎] {text}", color_name(side)));
                }
                MatchUpdate::Ended(outcome) => {
                    self.logs.push(None, format!("引擎对弈结束：{outcome}"));
                    if current {
                        self.desired_run = None;
                        self.auto_search = false;
                        self.analysis_running = false;
                        self.game.set_engine_control([false, false]);
                        self.analysis.clear();
                    }
                }
                MatchUpdate::PhaseChanged(_) => ctx.request_repaint(),
                MatchUpdate::ShutdownComplete { error } => {
                    if let Some(error) = error {
                        self.show_error(format!("双方引擎回收未确认：{error}"));
                    } else {
                        self.logs.push(None, "双方引擎后台已退出，回收已确认");
                    }
                }
                _ => {}
            }
        }
        self.finish_close(ctx);
    }

    pub(super) fn complete_interactive_shutdown(&mut self, error: Option<String>) {
        self.engine_ready = false;
        self.auto_search = false;
        self.analysis_running = false;
        self.connection = ConnectionState::Disconnected;
        self.engine_state = None;
        self.handle = None;
        self.process_id = None;
        self.bridge = None;
        self.interactive_retiring = false;
        self.interactive_shutdown = Some(error.clone().map_or(Ok(()), Err));
        if !self.restarting && !self.closing() {
            self.desired_run = None;
            self.game.set_engine_control([false, false]);
            self.invalidate_analysis();
        }
        if let Some(error) = error {
            self.show_error(format!("普通引擎回收未确认：{error}"));
        } else {
            self.logs.push(None, "普通引擎后台已退出，回收已确认");
        }
    }

    pub(super) fn finish_close(&mut self, ctx: &egui::Context) {
        if !matches!(self.close_state, CloseState::Waiting)
            || self.bridge.is_some()
            || self.match_locked()
        {
            return;
        }
        if let Some(error) = self.cleanup_problem() {
            self.close_state = CloseState::Unconfirmed(error);
        } else {
            self.close_state = CloseState::Confirmed;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    pub(super) fn match_phase_text(&self) -> &'static str {
        if self.restarting || self.interactive_retiring {
            return "正在停止旧引擎，随后执行最新操作";
        }
        match self.match_game.as_ref().map(MatchGame::phase) {
            Some(MatchPhase::Starting) => "正在启动双方引擎…",
            Some(MatchPhase::Playing) => "双方引擎自动对弈",
            Some(MatchPhase::Retiring) => "自动对弈已停止，等待引擎退出",
            Some(MatchPhase::Finished) => "自动对弈已结束",
            None => "双方手动走棋",
        }
    }

    pub(super) fn participant_controls(&mut self, ui: &mut egui::Ui) {
        let entries: Vec<_> = self
            .settings
            .catalog
            .engines
            .iter()
            .map(|engine| (engine.id.clone(), engine.name.clone()))
            .collect();
        let editable = self.can_choose_engine_file() && self.desired_run.is_none();
        ui.add_enabled_ui(editable, |ui| {
            for (label, salt, selected) in [
                ("红方引擎", "engine-red", &mut self.match_setup.red),
                ("黑方引擎", "engine-black", &mut self.match_setup.black),
            ] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    let text = selected.as_ref().map_or("当前配置", |selected| {
                        entries
                            .iter()
                            .find(|(id, _)| id == selected)
                            .map_or("配置已不存在", |(_, name)| name.as_str())
                    });
                    egui::ComboBox::from_id_salt(salt)
                        .selected_text(text)
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(selected, None, "当前配置");
                            for (id, name) in &entries {
                                ui.selectable_value(selected, Some(id.clone()), name);
                            }
                        });
                });
            }
        });
        ui.label(
            RichText::new("默认双方使用当前配置；也可分别选择已保存引擎。")
                .small()
                .color(MUTED),
        );
    }

    pub(super) fn participant_status(&self, ui: &mut egui::Ui) {
        let Some(game) = &self.match_game else { return };
        ui.label(RichText::new(self.match_phase_text()).small().color(MUTED));
        for side in [Color::Red, Color::Black] {
            let participant = game.participant(side);
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} · {}",
                    color_name(side),
                    participant
                        .name
                        .as_deref()
                        .unwrap_or(&participant.config.name)
                ));
                if let Some(pid) = participant.process_id {
                    ui.label(format!("PID {pid}"));
                }
                ui.label(if participant.shutdown_complete {
                    "已退出"
                } else if participant.ready {
                    "已就绪"
                } else {
                    "启动中"
                });
            });
        }
    }
}
