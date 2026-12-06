use super::*;

use xiangqi_core::{Piece, PieceKind};

pub(super) struct EditorSession {
    pub(super) draft: PositionEditor,
    pub(super) fen: String,
    pub(super) error: Option<String>,
    pub(super) notice: Option<String>,
}

impl XiangqiApp {
    pub(super) fn begin_editor(&mut self, ctx: &egui::Context) {
        if self.closing() || self.editor.is_some() {
            return;
        }
        self.quiet_action(DeferredAction::Edit, ctx);
    }

    pub(super) fn open_editor(&mut self, ctx: &egui::Context) {
        if self.closing() || self.editor.is_some() || self.match_locked() {
            return;
        }
        let Some(session) = self.editor_sequence.checked_add(1) else {
            self.show_error("编辑编号已耗尽，请重新启动应用");
            return;
        };
        self.editor_sequence = session;
        self.pause_for_editor();
        self.stop_search();
        board::cancel_gestures(ctx);
        self.editor = Some(EditorSession {
            draft: PositionEditor::new(&self.game.position, session),
            fen: self.game.position.to_fen(),
            error: None,
            notice: None,
        });
        self.logs.push(None, "进入局面编辑；引擎思考已暂停");
        ctx.request_repaint();
    }

    fn pause_for_editor(&mut self) {
        self.audio.stop();
        self.game.set_engine_control([false, false]);
        self.desired_run = None;
        self.auto_search = false;
        self.analysis_running = false;
        self.invalidate_analysis();
    }

    pub(super) fn cancel_editor(&mut self, ctx: &egui::Context) {
        if self.closing() || self.editor.is_none() {
            return;
        }
        self.editor = None;
        self.pause_for_editor();
        board::cancel_gestures(ctx);
        self.logs
            .push(None, "取消局面编辑；保留原局面与历史，思考保持暂停");
        ctx.request_repaint();
    }

    pub(super) fn apply_editor(&mut self, ctx: &egui::Context) {
        if self.closing() || self.match_locked() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        let result = editor
            .draft
            .position()
            .and_then(|position| self.game.replace_position(position));
        if let Err(error) = result {
            editor.error = Some(error.to_string());
            editor.notice = None;
            return;
        }
        self.editor = None;
        self.pause_for_editor();
        if self.cleanup_problem().is_none() {
            self.match_game = None;
            self.error = None;
        }
        board::cancel_gestures(ctx);
        self.logs
            .push(None, "已应用局面：建立新的历史起点，双方自动落子保持暂停");
        ctx.request_repaint();
    }

    pub(super) fn import_editor_fen(&mut self) {
        if self.closing() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        match editor.draft.import_fen(editor.fen.trim()) {
            Ok(()) => {
                editor.error = None;
                editor.notice = Some("已导入草稿；点击应用局面后生效".into());
            }
            Err(error) => {
                editor.error = Some(format!("FEN 导入失败：{error}"));
                editor.notice = None;
            }
        }
    }

    pub(super) fn copy_editor_fen(&mut self, ctx: &egui::Context) {
        if self.closing() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        match editor.draft.export_fen() {
            Ok(fen) => {
                ctx.copy_text(fen.clone());
                editor.fen = fen;
                editor.error = None;
                editor.notice = Some("草稿 FEN 已复制".into());
            }
            Err(error) => {
                editor.error = Some(format!("无法复制 FEN：{error}"));
                editor.notice = None;
            }
        }
    }

    pub(super) fn handle_editor_action(&mut self, action: EditorBoardAction) {
        if self.closing() {
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        let revision = editor.draft.revision();
        match action {
            EditorBoardAction::Click(square) => editor.draft.click(square),
            EditorBoardAction::Move(mv) => editor.draft.move_piece(mv),
            EditorBoardAction::Erase(square) => editor.draft.erase(square),
            EditorBoardAction::ClearSelection => editor.draft.clear_selection(),
        }
        if editor.draft.revision() != revision {
            editor.error = None;
            editor.notice = None;
        }
    }

    pub(super) fn flip_board(&mut self, ctx: &egui::Context) {
        if self.closing() {
            return;
        }
        self.flipped = !self.flipped;
        if let Some(editor) = &mut self.editor {
            editor.draft.clear_selection();
        } else {
            self.game.selected = None;
        }
        board::cancel_gestures(ctx);
        ctx.request_repaint();
    }

    pub(super) fn editor_controls(&mut self, ui: &mut egui::Ui) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        let mut import = false;
        let mut copy = false;
        card().show(ui, |ui| {
            ui.label(RichText::new("局面编辑").strong().size(18.0));
            ui.label(RichText::new("独立草稿 · 引擎已暂停").small().color(MUTED));
            ui.add_space(4.0);
            let revision = editor.draft.revision();
            let mut tool = editor.draft.tool();
            ui.horizontal(|ui| {
                ui.selectable_value(&mut tool, EditorTool::Move, "搬移棋子");
                ui.selectable_value(&mut tool, EditorTool::Erase, "橡皮擦");
            });
            for color in [Color::Red, Color::Black] {
                ui.label(
                    RichText::new(color_name(color))
                        .strong()
                        .color(if color == Color::Red { ACCENT } else { INK }),
                );
                ui.horizontal_wrapped(|ui| {
                    for (kind, red, black) in [
                        (PieceKind::King, "帅", "将"),
                        (PieceKind::Advisor, "仕", "士"),
                        (PieceKind::Elephant, "相", "象"),
                        (PieceKind::Horse, "马", "马"),
                        (PieceKind::Rook, "车", "车"),
                        (PieceKind::Cannon, "炮", "炮"),
                        (PieceKind::Pawn, "兵", "卒"),
                    ] {
                        let label = if color == Color::Red { red } else { black };
                        ui.selectable_value(
                            &mut tool,
                            EditorTool::Place(Piece { color, kind }),
                            label,
                        )
                        .on_hover_text(format!(
                            "{}{label}：点击棋盘连续放置或替换",
                            color_name(color)
                        ));
                    }
                });
            }
            editor.draft.set_tool(tool);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "选择棋子后连续摆放；搬移支持点击或拖拽，右键删除。翻转只改变显示方向。",
                    )
                    .small()
                    .color(MUTED),
                )
                .wrap(),
            );
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui.button("标准开局").clicked() {
                    editor.draft.standard();
                    board::cancel_gestures(ui.ctx());
                }
                if ui.button("仅保留帅将").clicked() {
                    editor.draft.kings_only();
                    board::cancel_gestures(ui.ctx());
                }
                if ui.button("清空棋盘").clicked() {
                    editor.draft.empty();
                    board::cancel_gestures(ui.ctx());
                }
                if ui.button("恢复进入时局面").clicked() {
                    editor.draft.restore();
                    board::cancel_gestures(ui.ctx());
                }
            });
            ui.label(RichText::new("先行方").strong());
            let mut side = editor.draft.side_to_move();
            ui.horizontal(|ui| {
                ui.radio_value(&mut side, Color::Red, RichText::new("红先").color(ACCENT));
                ui.radio_value(&mut side, Color::Black, "黑先");
            });
            editor.draft.set_side_to_move(side);
            let mut halfmove = editor.draft.halfmove_clock();
            let mut fullmove = editor.draft.fullmove_number();
            ui.horizontal(|ui| {
                ui.label("无吃子半回合");
                ui.add(egui::DragValue::new(&mut halfmove).range(0..=u16::MAX));
            });
            ui.horizontal(|ui| {
                ui.label("回合号");
                ui.add(egui::DragValue::new(&mut fullmove).range(1..=u16::MAX));
            });
            editor.draft.set_halfmove_clock(halfmove);
            editor.draft.set_fullmove_number(fullmove);
            ui.add(
                egui::Label::new(
                    RichText::new("摆子或更改先行方会将计数重置为 0 / 1。")
                        .small()
                        .color(MUTED),
                )
                .wrap(),
            );
            if editor.draft.revision() != revision {
                editor.error = None;
                editor.notice = None;
                board::cancel_gestures(ui.ctx());
            }
            ui.separator();
            ui.label(RichText::new("FEN 输入").strong());
            ui.add(
                egui::TextEdit::multiline(&mut editor.fen)
                    .id_salt("editor-fen")
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );
            ui.horizontal(|ui| {
                import = ui.button("导入到草稿").clicked();
                copy = ui.button("复制 FEN").clicked();
            });
            ui.add(
                egui::Label::new(
                    RichText::new("导入读取文本；复制按当前草稿生成 FEN。")
                        .small()
                        .color(MUTED),
                )
                .wrap(),
            );
            if let Some(error) = &editor.error {
                ui.add(
                    egui::Label::new(RichText::new(error).color(ERROR))
                        .wrap()
                        .selectable(true),
                );
            }
            if let Some(notice) = &editor.notice {
                ui.add(egui::Label::new(RichText::new(notice).color(GREEN)).wrap());
            }
            ui.separator();
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "应用将替换当前对局历史，双方自动落子保持暂停；取消保留原局面与历史。",
                    )
                    .small()
                    .color(ACCENT),
                )
                .wrap(),
            );
            ui.label(
                RichText::new(format!(
                    "应用后：{}先行",
                    color_name(editor.draft.side_to_move())
                ))
                .strong(),
            );
            ui.horizontal(|ui| {
                apply = ui.add(primary_button("应用局面")).clicked();
                cancel = ui.button("取消编辑").clicked();
            });
        });
        if import {
            self.import_editor_fen();
            board::cancel_gestures(ui.ctx());
        }
        if copy {
            self.copy_editor_fen(ui.ctx());
        }
        if apply {
            self.apply_editor(ui.ctx());
        }
        if cancel {
            self.cancel_editor(ui.ctx());
        }
    }
}
