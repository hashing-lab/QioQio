use super::*;

impl AppState {
    /// Ensures the active terminal tab has a live persistent interactive PTY shell (`$SHELL`),
    /// resolving a real existing directory on disk and draining raw PTY bytes into `alacritty_terminal`.
    pub fn ensure_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        self.store.sync_terminal_cwd_to_active_project();
        let idx = self.store.active_terminal_idx;
        let rt = self.store.runtime.clone();
        let remote_pair = self
            .store
            .terminals
            .get(idx)
            .and_then(|term| {
                term.remote_host
                    .as_ref()
                    .map(|host| (host.clone(), term.cwd.clone()))
            })
            .or_else(|| self.store.active_remote_ssh_target());
        let remote_target = remote_pair
            .map(|(host, cwd)| self.build_remote_ssh_turn_target(host, cwd, cx));
        let started = self.store.terminals.get_mut(idx).and_then(|term| {
            if !matches!(term.pty_status(), PtyStatus::Idle) {
                return None;
            }
            let term_id = term.id.clone();
            let rx = match remote_target {
                Some(target) => term.start_remote_pty_session(&rt, target),
                None => term.start_pty_session(&rt),
            };
            rx.map(|rx| (term_id, rx))
        });

        if let Some((term_id, mut rx)) = started {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(chunk) = rx.recv().await {
                    let ok = weak.update(cx, |this, cx| {
                        if let Some(term) = this
                            .store
                            .terminals
                            .iter_mut()
                            .find(|t| t.id == term_id)
                        {
                            term.feed_bytes(&chunk);
                            this.store.terminal_output_seq =
                                this.store.terminal_output_seq.wrapping_add(1);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
                let _ = weak.update(cx, |_, cx| {
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        }
    }

    pub fn add_terminal_tab_live(&mut self, cx: &mut Context<Self>) {
        self.store.add_terminal_tab();
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn close_terminal_tab_live(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.store.close_terminal_tab(idx);
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if self.store.terminal_open {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();
    }

    pub fn restart_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.stop_pty();
            term.clear();
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn resize_active_terminal(&mut self, cols: usize, rows: usize, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx)
            && (term.cols() != cols || term.rows() != rows)
        {
            term.resize(cols, rows);
            cx.notify();
        }
    }

    pub fn clear_active_terminal(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let is_live = self
            .store
            .terminals
            .get(idx)
            .is_some_and(EmbeddedTerminal::has_live_pty);
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.clear();
            if is_live {
                let _ = term.write_pty_bytes(b"\x0c");
            }
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if !is_live {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();
    }

    pub fn send_terminal_pty_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let needs_start = self
            .store
            .terminals
            .get(idx)
            .is_some_and(|t| matches!(t.pty_status(), PtyStatus::Idle));
        if needs_start {
            self.ensure_active_terminal_pty(cx);
        }
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.write_pty_bytes(bytes);
        }
        cx.notify();
    }

    pub fn send_terminal_ctrl_c(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx)
            && term.send_ctrl_c()
        {
            cx.notify();
        }
    }

    /// Executes a command line directly in the active persistent interactive PTY shell.
    pub fn run_terminal_command_live(&mut self, raw_cmd: String, cx: &mut Context<Self>) {
        let trimmed = raw_cmd.trim();
        if trimmed == "clear" || trimmed == "cls" {
            self.clear_active_terminal(cx);
            return;
        }
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx)
            && matches!(term.pty_status(), PtyStatus::Exited { .. } | PtyStatus::Failed { .. })
        {
            term.stop_pty();
        }
        self.ensure_active_terminal_pty(cx);
        self.store.terminal_selection = None;
        self.store.terminal_auto_scroll = true;
        self.store.terminal_output_seq = self.store.terminal_output_seq.wrapping_add(1);
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.send_pty_line(&raw_cmd);
        }
        cx.notify();

        if !trimmed.is_empty() {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(750))
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.refresh_live_git_diff(cx);
                });
            })
            .detach();
        }
    }
}
