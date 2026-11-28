use std::io::{self, Write};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use crossterm::cursor;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, KeyCode,
    KeyEvent, KeyModifiers,
};
use crossterm::terminal::{
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};

use crate::interactive::controller::RunUiState;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_state::{ChatAppState, PendingHitlModal};

static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

/// Writes a raw terminal control sequence (e.g. OSC 52, BEL `\x07`, OSC 9) to stdout and flushes.
pub fn emit_terminal_sequence(seq: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(seq.as_bytes());
    let _ = out.flush();
}

/// Restores terminal modes best-effort without panicking (safe for `Drop` and panic hooks).
pub fn restore_terminal_best_effort() {
    let mut out = io::stdout();
    let _ = crossterm::execute!(
        out,
        EndSynchronizedUpdate,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        cursor::Show
    );
    let _ = disable_raw_mode();
}

fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if TUI_ACTIVE.swap(false, Ordering::SeqCst) {
                restore_terminal_best_effort();
            }
            prev(info);
        }));
    });
}

/// RAII terminal mode guard restoring raw mode, alternate screen, mouse, paste, and cursor on drop.
pub struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    pub fn enter() -> Result<Self> {
        install_panic_hook();
        enable_raw_mode()?;
        let mut out = io::stdout();
        if let Err(err) = crossterm::execute!(
            out,
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        ) {
            let _ = disable_raw_mode();
            return Err(err.into());
        }
        TUI_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            TUI_ACTIVE.store(false, Ordering::SeqCst);
            restore_terminal_best_effort();
        }
    }
}

pub fn attach_hitl_request(state: &mut ChatAppState, req: HitlUiRequest) {
    let modal = match req {
        HitlUiRequest::Approve { request, reply } => PendingHitlModal::approve(request, reply),
        HitlUiRequest::AskUser { request, reply } => PendingHitlModal::ask_user(request, reply),
    };
    state.pending_hitl = Some(modal);
    state.run_state = RunUiState::AwaitingApproval;
}

pub(crate) fn handle_modal_key_event(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if is_ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        if let Some(mut modal) = state.pending_hitl.take() {
            modal.cancel_fail_closed();
        }
        return TuiAction::CancelTurn;
    }

    let Some(mut modal) = state.pending_hitl.take() else {
        return TuiAction::None;
    };

    match &mut modal {
        PendingHitlModal::Approve { .. } => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                modal.send_approval(true, None);
                state.run_state = RunUiState::Running;
                TuiAction::Redraw
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                modal.send_approval(false, Some("rejected by user".to_owned()));
                state.run_state = RunUiState::Running;
                TuiAction::Redraw
            }
            _ => {
                state.pending_hitl = Some(modal);
                TuiAction::None
            }
        },
        PendingHitlModal::AskUser { .. } => match key.code {
            KeyCode::Esc => {
                modal.cancel_fail_closed();
                state.run_state = RunUiState::Running;
                TuiAction::Redraw
            }
            KeyCode::Enter => match modal.submit_ask_user() {
                Ok(()) => {
                    state.transient_notice = None;
                    state.run_state = RunUiState::Running;
                    TuiAction::Redraw
                }
                Err(msg) => {
                    state.transient_notice = Some(msg);
                    state.pending_hitl = Some(modal);
                    TuiAction::Redraw
                }
            },
            KeyCode::Up => {
                modal.select_prev_option();
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            KeyCode::Down => {
                modal.select_next_option();
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            KeyCode::Left => {
                modal.move_left();
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            KeyCode::Right => {
                modal.move_right();
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            KeyCode::Backspace => {
                modal.backspace();
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            KeyCode::Char(ch) if !is_ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                modal.insert_char(ch);
                state.pending_hitl = Some(modal);
                TuiAction::Redraw
            }
            _ => {
                state.pending_hitl = Some(modal);
                TuiAction::None
            }
        },
    }
}
