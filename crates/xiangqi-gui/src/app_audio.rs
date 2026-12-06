use super::*;

impl XiangqiApp {
    pub(super) fn play_move_feedback(&self, feedback: MoveFeedback) {
        if self.closing() {
            return;
        }
        let cue = if feedback.outcome != xiangqi_core::GameOutcome::Ongoing {
            SoundCue::Finish
        } else if feedback.gives_check {
            SoundCue::Check
        } else if feedback.captured {
            SoundCue::Capture
        } else {
            SoundCue::Move
        };
        self.audio.play(cue);
    }

    pub(super) fn set_sound_enabled(&mut self, enabled: bool) {
        if self.closing() || self.ui_settings.values.sound_enabled == enabled {
            return;
        }
        self.ui_settings.values.sound_enabled = enabled;
        self.apply_sound_settings();
        self.save_sound_settings();
    }

    fn apply_sound_settings(&self) {
        self.audio.set_settings(
            self.ui_settings.values.sound_enabled,
            self.ui_settings.values.sound_volume,
        );
    }

    fn save_sound_settings(&mut self) {
        if let Err(error) = self.ui_settings.save() {
            self.logs.push(None, format!("音效偏好保存失败：{error}"));
        }
    }

    pub(super) fn poll_audio_notice(&mut self) {
        if let Some(status) = self.audio.poll_status() {
            self.logs.push(None, status);
        }
        if let Some(notice) = self.audio.poll_notice() {
            self.logs.push(None, &notice);
            self.audio_notice = Some(notice);
        }
    }

    pub(super) fn sound_controls(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("音效设置")
            .id_salt("sound-settings")
            .show(ui, |ui| {
                card().show(ui, |ui| {
                    if !AudioPlayer::supported() {
                        ui.label(RichText::new("当前平台暂不支持音效播放").color(MUTED));
                    }
                    ui.add_enabled_ui(AudioPlayer::supported() && !self.closing(), |ui| {
                        let mut enabled = self.ui_settings.values.sound_enabled;
                        if ui.checkbox(&mut enabled, "启用对局音效").changed() {
                            self.set_sound_enabled(enabled);
                        }
                        let response = ui.add(
                            egui::Slider::new(&mut self.ui_settings.values.sound_volume, 0..=100)
                                .text("音量")
                                .suffix("%"),
                        );
                        if response.changed() {
                            self.apply_sound_settings();
                        }
                        if response.drag_stopped() || (response.changed() && !response.dragged()) {
                            self.save_sound_settings();
                        }
                        ui.add_enabled_ui(
                            enabled && self.ui_settings.values.sound_volume > 0,
                            |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (label, cue, description) in [
                                        ("试听落子", SoundCue::Move, "棋子敲击木棋盘"),
                                        ("吃子", SoundCue::Capture, "试听吃子音效"),
                                        ("将军", SoundCue::Check, "中文人声：将军！"),
                                        ("终局", SoundCue::Finish, "对局结束提示"),
                                        ("悔棋音", SoundCue::Undo, "退回一着提示"),
                                    ] {
                                        if ui.button(label).on_hover_text(description).clicked() {
                                            self.audio.play(cue);
                                        }
                                    }
                                });
                            },
                        );
                    });
                    ui.label(
                        RichText::new("落子、吃子和将军各有音效；浏览历史和编辑摆子保持安静")
                            .small()
                            .color(MUTED),
                    );
                    if let Some(notice) = &self.ui_settings.notice {
                        ui.add(
                            egui::Label::new(RichText::new(notice).small().color(ACCENT)).wrap(),
                        );
                    }
                    if let Some(notice) = &self.audio_notice {
                        ui.add(
                            egui::Label::new(RichText::new(notice).small().color(ACCENT)).wrap(),
                        );
                    }
                });
            });
    }
}
