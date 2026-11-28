use std::collections::VecDeque;
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::cursor;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    disable_raw_mode, enable_raw_mode,
};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::interactive::controller::{
    ControllerEvent, InteractiveSessionController, RunUiState,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::slash::{SlashCommand, parse_slash_command};
use crate::interactive::tui_render;
use crate::interactive::tui_state::{ChatAppState, PendingHitlModal};

static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuiAction {
    None,
    Redraw,
    CancelTurn,
    Exit,
    ToggleMouse,
    SubmitInput(String),
}

/// Runs the 30 FPS coalesced `ratatui` TUI event loop over `InteractiveSessionController`.
pub async fn run_tui(
    controller: InteractiveSessionController,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    mut hitl_rx: mpsc::Receiver<HitlUiRequest>,
    _log_ring: Arc<Mutex<VecDeque<String>>>,
    _initial_prompt: Option<String>,
) -> Result<()> {
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;

    let mut state = ChatAppState::new(controller.metrics_snapshot());
    while let Ok(ev) = event_rx.try_recv() {
        state.apply_controller_event(ev);
    }

    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(33));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut dirty = true;

    loop {
        if state.should_quit {
            break;
        }

        tokio::select! {
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        state.apply_controller_event(ev);
                        for _ in 0..256 {
                            match event_rx.try_recv() {
                                Ok(next) => state.apply_controller_event(next),
                                Err(_) => break,
                            }
                        }
                        dirty = true;
                        if state.should_quit {
                            break;
                        }
                    }
                    None => break,
                }
            }
            maybe_hitl = hitl_rx.recv(), if state.pending_hitl.is_none() => {
                if let Some(req) = maybe_hitl {
                    attach_hitl_request(&mut state, req);
                    dirty = true;
                }
            }
            maybe_term = events.next() => {
                let Some(term_res) = maybe_term else {
                    break;
                };
                match term_res {
                    Ok(Event::Resize(cols, rows)) => {
                        state.on_resize(cols, rows);
                        dirty = true;
                    }
                    Ok(Event::Mouse(mouse)) => {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                state.scroll_up(3);
                                dirty = true;
                            }
                            MouseEventKind::ScrollDown => {
                                state.scroll_down(3);
                                dirty = true;
                            }
                            _ => {}
                        }
                    }
                    Ok(Event::Paste(text)) => {
                        if let Some(modal) = state.pending_hitl.as_mut() {
                            modal.insert_str(&text);
                        } else {
                            state.insert_str(&text);
                        }
                        dirty = true;
                    }
                    Ok(Event::Key(key)) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                        match handle_key_event(&mut state, key) {
                            TuiAction::None => {}
                            TuiAction::Redraw => dirty = true,
                            TuiAction::ToggleMouse => {
                                toggle_mouse_capture(&mut terminal, &mut state)?;
                                dirty = true;
                            }
                            TuiAction::CancelTurn => {
                                if let Some(mut modal) = state.pending_hitl.take() {
                                    modal.cancel_fail_closed();
                                }
                                let _ = controller.cancel_turn().await;
                                dirty = true;
                            }
                            TuiAction::SubmitInput(text) => {
                                if let Ok(Some(SlashCommand::Quit)) = parse_slash_command(&text) {
                                    break;
                                }
                                if let Err(err) = controller.submit_input(text).await {
                                    state.push_error_notice(format!("submit failed: {err}"));
                                }
                                dirty = true;
                            }
                            TuiAction::Exit => break,
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        state.push_error_notice(format!("terminal event error: {err}"));
                        dirty = true;
                    }
                }
            }
            _ = tick.tick(), if dirty => {
                draw_synchronized(&mut terminal, &mut state)?;
                dirty = false;
            }
        }
    }

    if let Some(mut modal) = state.pending_hitl.take() {
        modal.cancel_fail_closed();
    }
    let _ = controller.shutdown().await;
    drop(terminal);
    drop(guard);
    Ok(())
}

pub fn attach_hitl_request(state: &mut ChatAppState, req: HitlUiRequest) {
    let modal = match req {
        HitlUiRequest::Approve { request, reply } => PendingHitlModal::approve(request, reply),
        HitlUiRequest::AskUser { request, reply } => PendingHitlModal::ask_user(request, reply),
    };
    state.pending_hitl = Some(modal);
    state.run_state = RunUiState::AwaitingApproval;
}

fn toggle_mouse_capture(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut ChatAppState,
) -> Result<()> {
    state.mouse_captured = !state.mouse_captured;
    if state.mouse_captured {
        crossterm::execute!(terminal.backend_mut(), EnableMouseCapture)?;
        state.push_system_notice("Mouse capture enabled (scroll wheel active).");
    } else {
        crossterm::execute!(terminal.backend_mut(), DisableMouseCapture)?;
        state.push_system_notice("Mouse capture disabled (native terminal text selection active).");
    }
    Ok(())
}

fn draw_synchronized(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut ChatAppState,
) -> Result<()> {
    crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let draw_res = terminal.draw(|f| tui_render::render(f, state)).map(|_| ());
    let sync_end_res = crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_res?;
    sync_end_res?;
    Ok(())
}

/// Pure key event state machine shared between the live loop and headless unit tests.
pub fn handle_key_event(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    if state.pending_hitl.is_some() {
        return handle_modal_key_event(state, key);
    }

    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let is_alt = key.modifiers.contains(KeyModifiers::ALT);
    let is_shift = key.modifiers.contains(KeyModifiers::SHIFT);

    if is_ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        if state.run_state != RunUiState::Idle {
            state.last_ctrl_c = None;
            state.transient_notice = Some("Cancelling turn...".to_owned());
            return TuiAction::CancelTurn;
        }
        let now = Instant::now();
        if let Some(prev) = state.last_ctrl_c
            && now.duration_since(prev) <= Duration::from_millis(1500)
        {
            return TuiAction::Exit;
        }
        state.last_ctrl_c = Some(now);
        state.push_system_notice("Press Ctrl+C again within 1.5s or type /quit to exit.");
        return TuiAction::Redraw;
    }

    if is_ctrl && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
        return TuiAction::Exit;
    }

    state.last_ctrl_c = None;
    state.transient_notice = None;

    match key.code {
        KeyCode::F(2) => TuiAction::ToggleMouse,
        KeyCode::Char('o') | KeyCode::Char('O') if is_ctrl => {
            if state.toggle_last_collapsible() {
                TuiAction::Redraw
            } else {
                TuiAction::None
            }
        }
        KeyCode::Char('j') | KeyCode::Char('J') if is_ctrl => {
            state.insert_char('\n');
            TuiAction::Redraw
        }
        KeyCode::Enter if is_shift || is_alt => {
            state.insert_char('\n');
            TuiAction::Redraw
        }
        KeyCode::Enter => {
            let text = state.take_input();
            if text.trim().is_empty() {
                return TuiAction::Redraw;
            }
            match parse_slash_command(&text) {
                Ok(Some(SlashCommand::MouseToggle)) => TuiAction::ToggleMouse,
                Ok(Some(SlashCommand::Quit)) => TuiAction::Exit,
                _ => TuiAction::SubmitInput(text),
            }
        }
        KeyCode::Tab => {
            if state.autocomplete_slash() {
                TuiAction::Redraw
            } else {
                TuiAction::None
            }
        }
        KeyCode::PageUp => {
            state.scroll_up(10);
            TuiAction::Redraw
        }
        KeyCode::PageDown => {
            state.scroll_down(10);
            TuiAction::Redraw
        }
        KeyCode::Up => {
            state.scroll_up(1);
            TuiAction::Redraw
        }
        KeyCode::Down => {
            state.scroll_down(1);
            TuiAction::Redraw
        }
        KeyCode::Home if is_ctrl => {
            state.scroll_to_top();
            TuiAction::Redraw
        }
        KeyCode::End if is_ctrl => {
            state.scroll_to_bottom();
            TuiAction::Redraw
        }
        KeyCode::Home => {
            if state.input.is_empty() {
                state.scroll_to_top();
            } else {
                state.move_home();
            }
            TuiAction::Redraw
        }
        KeyCode::End => {
            if state.input.is_empty() {
                state.scroll_to_bottom();
            } else {
                state.move_end();
            }
            TuiAction::Redraw
        }
        KeyCode::Left => {
            state.move_left();
            TuiAction::Redraw
        }
        KeyCode::Right => {
            state.move_right();
            TuiAction::Redraw
        }
        KeyCode::Backspace => {
            state.backspace();
            TuiAction::Redraw
        }
        KeyCode::Delete => {
            state.delete();
            TuiAction::Redraw
        }
        KeyCode::Char(ch) if !is_ctrl && !is_alt => {
            state.insert_char(ch);
            TuiAction::Redraw
        }
        _ => TuiAction::None,
    }
}

fn handle_modal_key_event(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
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
