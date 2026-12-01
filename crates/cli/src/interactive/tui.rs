use std::collections::VecDeque;
use std::io::{self, Stdout};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyEventKind, MouseButton,
    MouseEventKind,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::Widget;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::auth::model_discovery::{DiscoveredModel, fetch_live_models_for_configured_providers};
use crate::auth::scanner::ScannerEnv;
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::clipboard_notify::format_osc9_and_bell;
use crate::interactive::controller::{
    ControllerCommand, ControllerEvent, InteractiveSessionController,
};
use crate::interactive::curate::CuratorPlan;
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::distill_patch::PendingSkillPatch;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::interception::{InterceptionBanner, InterceptionChoice};
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::settings::PendingSettingsDiff;
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
pub use crate::interactive::tui_keys::handle_key_event;
pub use crate::interactive::tui_modal::{
    TerminalGuard, attach_hitl_request, emit_terminal_sequence, restore_terminal_best_effort,
};
use crate::interactive::tui_render;
use crate::interactive::tui_state::{ChatAppState, MOUSE_SELECTION_STYLE};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuiAction {
    None,
    Redraw,
    CancelTurn,
    Exit,
    ToggleMouse,
    FetchLiveModels,
    EmitTerminalSeq(String),
    SubmitInput(String),
    SwitchMode(InteractionMode),
    FocusHud(Option<String>),
    UndoTurn05,
    ApplySettingsDiff(PendingSettingsDiff),
    ConfirmDistill(PendingDistillSkill),
    ConfirmCurate(CuratorPlan),
    ConfirmSkillPatch(PendingSkillPatch),
    ResolveInterception {
        banner: InterceptionBanner,
        choice: InterceptionChoice,
    },
    ResolveRepair {
        accept: bool,
    },
    ApplySetup {
        locale: Locale,
        secrets: Vec<String>,
        chosen_provider: Option<String>,
        chosen_model: Option<String>,
        chosen_scenario: Option<String>,
    },
}

/// Runs the 30 FPS coalesced `ratatui` TUI event loop over `InteractiveSessionController`.
pub async fn run_tui(
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    log_ring: Arc<Mutex<VecDeque<String>>>,
    initial_prompt: Option<String>,
) -> Result<()> {
    run_tui_with_setup(controller, event_rx, hitl_rx, log_ring, initial_prompt, false).await
}

fn dispatch_controller_event(state: &mut ChatAppState, ev: ControllerEvent) {
    match &ev {
        ControllerEvent::NotifyIdle(seq) | ControllerEvent::Osc52Sequence(seq) => {
            emit_terminal_sequence(seq);
        }
        _ => {}
    }
    state.apply_controller_event(ev);
}

pub async fn run_tui_with_setup(
    controller: InteractiveSessionController,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    mut hitl_rx: mpsc::Receiver<HitlUiRequest>,
    _log_ring: Arc<Mutex<VecDeque<String>>>,
    _initial_prompt: Option<String>,
    auto_setup: bool,
) -> Result<()> {
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;

    let mut state = ChatAppState::new(controller.metrics_snapshot());
    state.set_locale(controller.locale());
    state.set_qioqio_home(controller.qioqio_home().to_path_buf());
    state.set_workdir(controller.workdir().to_path_buf());
    state.set_session_dir(controller.session_dir().to_path_buf());
    let explicit_untrusted = controller.is_explicit_untrusted_repo();
    state.set_explicit_untrusted_repo(explicit_untrusted);
    state.profile_implied_untrusted = controller.is_untrusted_repo() && !explicit_untrusted;
    state.recompute_untrusted_repo();
    state.interaction_mode = controller.interaction_mode();
    state.plan_mode_active = controller.is_plan_mode();
    while let Ok(ev) = event_rx.try_recv() {
        dispatch_controller_event(&mut state, ev);
    }
    if auto_setup {
        state.open_onboarding();
    }

    let (live_models_tx, mut live_models_rx) = mpsc::unbounded_channel::<Vec<DiscoveredModel>>();
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(33));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut dirty = true;

    loop {
        if state.should_quit {
            break;
        }

        tokio::select! {
            maybe_live = live_models_rx.recv() => {
                if let Some(live) = maybe_live {
                    state.apply_live_discovered_models(live);
                    dirty = true;
                }
            }
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        dispatch_controller_event(&mut state, ev);
                        for _ in 0..256 {
                            match event_rx.try_recv() {
                                Ok(next) => dispatch_controller_event(&mut state, next),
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
                    if state.user_aux.bell_on_idle.unwrap_or(true) {
                        emit_terminal_sequence(&format_osc9_and_bell(
                            "qioqio-harness",
                            tr(state.locale, TextKey::NotifyHitlNeeded),
                        ));
                    }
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
                            MouseEventKind::Down(MouseButton::Left) => {
                                state.begin_mouse_selection(mouse.column, mouse.row);
                                dirty = true;
                            }
                            MouseEventKind::Drag(MouseButton::Left) => {
                                state.drag_mouse_selection(mouse.column, mouse.row);
                                dirty = true;
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if let Some(seq) = state.release_mouse_selection_osc52() {
                                    emit_terminal_sequence(&seq);
                                }
                                dirty = true;
                            }
                            _ => {}
                        }
                    }
                    Ok(Event::Paste(text)) => {
                        if let Some(modal) = state.pending_hitl.as_mut() {
                            modal.insert_str(&text);
                        } else {
                            state.handle_bracketed_paste(&text);
                        }
                        dirty = true;
                    }
                    Ok(Event::Key(key)) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                        match handle_key_event(&mut state, key) {
                            TuiAction::None => {}
                            TuiAction::Redraw => dirty = true,
                            TuiAction::EmitTerminalSeq(seq) => {
                                emit_terminal_sequence(&seq);
                                dirty = true;
                            }
                            TuiAction::ToggleMouse => {
                                toggle_mouse_capture(&mut terminal, &mut state)?;
                                dirty = true;
                            }
                            TuiAction::FetchLiveModels => {
                                let profile = state.profile_snapshot.clone();
                                let qhome = state.qioqio_home.clone();
                                let tx = live_models_tx.clone();
                                tokio::spawn(async move {
                                    let live = fetch_live_models_for_configured_providers(
                                        &profile,
                                        &qhome,
                                        &ScannerEnv::from_env(),
                                    )
                                    .await;
                                    let _ = tx.send(live);
                                });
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
                                match parse_slash_command_localized(&text, state.locale) {
                                    Ok(Some(SlashCommand::Quit)) => break,
                                    Ok(Some(cmd)) => {
                                        if state.active_scope != state.synced_scope
                                            && should_sync_tui_scope_before(&cmd)
                                        {
                                            let _ = execute_slash_command(
                                                SlashCommand::Settings(format!(
                                                    "scope {}",
                                                    state.active_scope.code()
                                                )),
                                                &controller,
                                            )
                                            .await;
                                        }
                                        match execute_slash_command(cmd, &controller).await {
                                            Ok(SlashOutcome::Output(out)) => {
                                                state.push_system_notice(out);
                                            }
                                            Ok(SlashOutcome::Osc52Copy { seq, notice }) => {
                                                emit_terminal_sequence(&seq);
                                                state.transient_notice = Some(notice.clone());
                                                state.push_system_notice(notice);
                                            }
                                            Ok(SlashOutcome::ConfirmNlDiff(diff)) => {
                                                state.preview_nl_settings_diff(diff);
                                            }
                                            Ok(SlashOutcome::ConfirmDistill(pending)) => {
                                                state.preview_distill_skill(pending);
                                            }
                                            Ok(SlashOutcome::ConfirmCurate(plan)) => {
                                                state.preview_curate_plan(plan);
                                            }
                                            Ok(SlashOutcome::ConfirmSkillPatch(pending)) => {
                                                state.preview_skill_patch(pending);
                                            }
                                            Ok(SlashOutcome::ClearView) => {
                                                state.replace_history(Vec::new());
                                                state.push_system_notice(tr(state.locale, TextKey::ViewCleared));
                                            }
                                            Ok(SlashOutcome::ToggleMouse) => {
                                                toggle_mouse_capture(&mut terminal, &mut state)?;
                                            }
                                            Ok(SlashOutcome::OpenSetup) => {
                                                state.open_onboarding();
                                            }
                                            Ok(SlashOutcome::OpenRewind { nodes, preselected_target }) => {
                                                state.rewind_nodes = nodes;
                                                if let Some(tgt) = preselected_target {
                                                    state.open_rewind_mode_picker(&tgt);
                                                } else {
                                                    state.open_rewind_picker();
                                                }
                                            }
                                            Ok(SlashOutcome::OpenSessionPicker(sessions)) => {
                                                state.open_session_picker(sessions);
                                            }
                                            Ok(SlashOutcome::OpenHistorySearch { query, hits }) => {
                                                state.open_history_search_from_hits(query, &hits);
                                            }
                                            Ok(SlashOutcome::HistorySynced { notice, entries, metrics }) => {
                                                state.replace_history(entries);
                                                state.metrics = metrics;
                                                state.push_system_notice(notice);
                                            }
                                            Ok(SlashOutcome::Exit) => break,
                                            Err(err) => state.push_error_notice(err.to_string()),
                                        }
                                    }
                                    Ok(None) | Err(_) => {
                                        if let Err(err) = controller.submit_input(text).await {
                                            state.push_error_notice(format!("submit failed: {err}"));
                                        }
                                    }
                                }
                                dirty = true;
                            }
                            TuiAction::SwitchMode(mode) => {
                                match execute_slash_command(
                                    SlashCommand::Mode(Some(mode.cli_token())),
                                    &controller,
                                )
                                .await
                                {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::FocusHud(target) => {
                                if let Err(err) = controller.send(ControllerCommand::FocusHud(target)) {
                                    state.push_error_notice(err.to_string());
                                }
                                dirty = true;
                            }
                            TuiAction::UndoTurn05 => {
                                match execute_slash_command(SlashCommand::Undo, &controller).await {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::ApplySettingsDiff(diff) => {
                                match execute_slash_command(
                                    SlashCommand::ApplySettingsDiff(diff),
                                    &controller,
                                )
                                .await
                                {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::ConfirmDistill(pending) => {
                                match execute_slash_command(
                                    SlashCommand::ConfirmDistill(pending),
                                    &controller,
                                )
                                .await
                                {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::ConfirmCurate(plan) => {
                                match execute_slash_command(
                                    SlashCommand::ConfirmCurate(plan),
                                    &controller,
                                )
                                .await
                                {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::ConfirmSkillPatch(pending) => {
                                match execute_slash_command(
                                    SlashCommand::ConfirmSkillPatch(pending),
                                    &controller,
                                )
                                .await
                                {
                                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                    _ => {}
                                }
                                dirty = true;
                            }
                            TuiAction::ResolveInterception { banner, choice } => {
                                match controller.resolve_interception(banner, choice).await {
                                    Ok(msg) => state.push_system_notice(msg),
                                    Err(err) => state.push_error_notice(err.to_string()),
                                }
                                dirty = true;
                            }
                            TuiAction::ResolveRepair { accept } => {
                                if let Err(err) = controller.resolve_repair(accept) {
                                    state.push_error_notice(err.to_string());
                                }
                                dirty = true;
                            }
                            TuiAction::ApplySetup {
                                locale,
                                secrets,
                                chosen_provider,
                                chosen_model,
                                chosen_scenario,
                            } => {
                                let _ = execute_slash_command(
                                    SlashCommand::ApplySetup {
                                        locale,
                                        secrets,
                                        chosen_provider,
                                        chosen_model,
                                        chosen_scenario,
                                    },
                                    &controller,
                                )
                                .await;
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

fn should_sync_tui_scope_before(cmd: &SlashCommand) -> bool {
    match cmd {
        SlashCommand::Settings(tail) => {
            let low = tail.trim().to_ascii_lowercase();
            !low.is_empty() && !low.starts_with("scope") && !low.starts_with("set --scope")
        }
        SlashCommand::Plugins(args) => !args.is_empty(),
        _ => false,
    }
}

fn toggle_mouse_capture(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut ChatAppState,
) -> Result<()> {
    state.mouse_captured = !state.mouse_captured;
    if state.mouse_captured {
        crossterm::execute!(terminal.backend_mut(), EnableMouseCapture)?;
        state.push_system_notice(tr(state.locale, TextKey::MouseEnabled));
    } else {
        crossterm::execute!(terminal.backend_mut(), DisableMouseCapture)?;
        state.push_system_notice(tr(state.locale, TextKey::MouseDisabled));
    }
    Ok(())
}

fn draw_synchronized(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut ChatAppState,
) -> Result<()> {
    crossterm::queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let completed = terminal.draw(|f| {
        tui_render::render(f, state);
        if let Some(rect) = state.mouse_selection_rect() {
            f.render_widget(SelectionHighlight, rect);
        }
    });
    let draw_res = completed.map(|frame| state.snapshot_screen(frame.buffer));
    let sync_end_res = crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_res?;
    sync_end_res?;
    Ok(())
}

/// Reverses each cell's colors inside its area to highlight the in-progress mouse drag selection.
struct SelectionHighlight;

impl Widget for SelectionHighlight {
    fn render(self, area: Rect, buf: &mut Buffer) {
        buf.set_style(area, MOUSE_SELECTION_STYLE);
    }
}

/// Thin [`crate::ui_core::UiFrontend`] adapter for the legacy `--ui tui`
/// ratatui frontend. It owns the log-sink guard for the session's lifetime and
/// delegates to the battle-tested TUI loop; the headless protocol channels are
/// intentionally unused here.
pub struct TuiUiFrontend {
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    log_ring: Arc<Mutex<VecDeque<String>>>,
    initial_prompt: Option<String>,
    auto_setup: bool,
    _log_guard: crate::interactive::log_sink::LogSinkGuard,
}

impl TuiUiFrontend {
    pub fn new(
        controller: InteractiveSessionController,
        event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        hitl_rx: mpsc::Receiver<HitlUiRequest>,
        log_ring: Arc<Mutex<VecDeque<String>>>,
        initial_prompt: Option<String>,
        auto_setup: bool,
        log_guard: crate::interactive::log_sink::LogSinkGuard,
    ) -> Self {
        Self {
            controller,
            event_rx,
            hitl_rx,
            log_ring,
            initial_prompt,
            auto_setup,
            _log_guard: log_guard,
        }
    }
}

#[async_trait::async_trait]
impl crate::ui_core::UiFrontend for TuiUiFrontend {
    async fn run(
        self: Box<Self>,
        _action_tx: tokio::sync::mpsc::UnboundedSender<crate::ui_core::UiAction>,
        _event_rx: tokio::sync::mpsc::UnboundedReceiver<crate::ui_core::UiEvent>,
        _snapshot_rx: tokio::sync::watch::Receiver<crate::ui_core::UiViewSnapshot>,
    ) -> Result<()> {
        let inner = *self;
        run_tui_with_setup(
            inner.controller,
            inner.event_rx,
            inner.hitl_rx,
            inner.log_ring,
            inner.initial_prompt,
            inner.auto_setup,
        )
        .await
    }
}
