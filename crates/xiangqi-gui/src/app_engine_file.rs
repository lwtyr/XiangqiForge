use super::*;

impl XiangqiApp {
    pub(super) fn can_choose_engine_file(&self) -> bool {
        !self.closing()
            && self.editor.is_none()
            && !self.match_locked()
            && self.desired_run.is_none()
            && self.game.engine_control() == [false, false]
            && self.connection == ConnectionState::Disconnected
            && self.engine_file_picker.is_none()
    }

    pub(super) fn choose_engine_file(&mut self, ctx: &egui::Context) {
        if !self.can_choose_engine_file() {
            return;
        }
        #[cfg(windows)]
        {
            let initial_path = self.settings.draft.executable_path().to_path_buf();
            let (sender, receiver) = mpsc::channel();
            let wake_ctx = ctx.clone();
            let result = std::thread::Builder::new()
                .name("engine-file-picker".into())
                .spawn(move || {
                    let mut dialog = rfd::FileDialog::new()
                        .set_title("选择象棋引擎可执行文件")
                        .add_filter("引擎程序 (*.exe)", &["exe"]);
                    if let Some(directory) = initial_path.parent().filter(|path| path.is_dir()) {
                        dialog = dialog.set_directory(directory);
                    }
                    let _ = sender.send(dialog.pick_file());
                    wake_ctx.request_repaint();
                });
            match result {
                Ok(_) => self.engine_file_picker = Some(receiver),
                Err(error) => self.show_error(format!("无法打开文件选择窗口：{error}")),
            }
            ctx.request_repaint();
        }
        #[cfg(not(windows))]
        {
            let _ = ctx;
            self.show_error("当前平台请直接输入引擎文件路径");
        }
    }

    pub(super) fn poll_engine_file(&mut self, ctx: &egui::Context) {
        if self.closing() {
            // Closing never waits for a native dialog or joins its worker.
            self.engine_file_picker = None;
            return;
        }
        let Some(receiver) = &self.engine_file_picker else {
            return;
        };
        let result = receiver.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        self.engine_file_picker = None;
        if !self.can_choose_engine_file() {
            return;
        }
        match result {
            Ok(Some(path)) => {
                self.settings.draft.set_executable(path);
                self.settings.notice =
                    Some("已选择引擎文件；可点击顶部执方按钮启动，保存配置可供下次使用。".into());
            }
            Ok(None) => {}
            Err(_) => self.show_error("文件选择窗口异常结束，请重试"),
        }
    }
}
