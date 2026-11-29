use std::collections::VecDeque;
use std::io::{self, Stdout};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEventKind,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::auth::model_discovery::{DiscoveredModel, fetch_live_models_for_configured_providers};
use crate::auth::scanner::ScannerEnv;
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::clipboard_notify::format_osc9_and_bell;
use crate::interactive::controller::{
    ControllerCommand, ControllerEvent, InteractiveSessionController, RunUiState,
};
use crate::interactive::distill::{self, PendingDistillSkill};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::interception::{self, InterceptionBanner, InterceptionChoice};
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::onboarding::TuiSetupEvent;
use crate::interactive::settings::{
    PendingSettingsDiff, effort_label, persist_global_model_defaults,
};
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
pub use crate::interactive::tui_modal::{
    TerminalGuard, attach_hitl_request, emit_terminal_sequence, restore_terminal_best_effort,
};
use crate::interactive::tui_modal::handle_modal_key_event;
use crate::interactive::tui_state::ChatAppState;
use crate::interactive::{tui_palette, tui_render};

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
    ResolveInterception {
        banner: InterceptionBanner,
        choice: InterceptionChoice,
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
    state.set_untrusted_repo(controller.is_untrusted_repo());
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
                            TuiAction::ResolveInterception { banner, choice } => {
                                match controller.resolve_interception(banner, choice).await {
                                    Ok(msg) => state.push_system_notice(msg),
                                    Err(err) => state.push_error_notice(err.to_string()),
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
    if let Some(mut onboarding) = state.onboarding.take() {
        match onboarding.handle_tui_key(key) {
            Ok(TuiSetupEvent::Continue) => {
                state.locale = onboarding.locale;
                state.onboarding = Some(onboarding);
                return TuiAction::Redraw;
            }
            Ok(TuiSetupEvent::Dismissed) => {
                state.push_system_notice(tr(state.locale, TextKey::SetupCancelled));
                return TuiAction::Redraw;
            }
            Ok(TuiSetupEvent::Completed(res)) => {
                state.locale = res.locale;
                for l in res.summary_lines {
                    state.push_system_notice(l);
                }
                return TuiAction::ApplySetup {
                    locale: res.locale,
                    secrets: res.added_secrets,
                    chosen_provider: res.chosen_provider,
                    chosen_model: res.chosen_model,
                    chosen_scenario: res.chosen_scenario,
                };
            }
            Err(err) => {
                state.push_error_notice(err.to_string());
                return TuiAction::Redraw;
            }
        }
    }

    if state.pending_nl_diff.is_some() {
        return tui_palette::handle_nl_diff_key(state, key);
    }
    if state.pending_distill.is_some() {
        return distill::handle_distill_key(state, key);
    }
    if state.palette.is_some() {
        return tui_palette::handle_palette_key(state, key);
    }
    if let Some(action) = interception::handle_interception_key_event(state, key) {
        return action;
    }

    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let is_alt = key.modifiers.contains(KeyModifiers::ALT);
    let is_shift = key.modifiers.contains(KeyModifiers::SHIFT);

    if is_ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        if state.run_state != RunUiState::Idle {
            state.last_ctrl_c = None;
            state.transient_notice = Some(tr(state.locale, TextKey::CancellingTurn).to_owned());
            return TuiAction::CancelTurn;
        }
        let now = Instant::now();
        if let Some(prev) = state.last_ctrl_c
            && now.duration_since(prev) <= Duration::from_millis(1500)
        {
            return TuiAction::Exit;
        }
        state.last_ctrl_c = Some(now);
        state.push_system_notice(tr(state.locale, TextKey::PressCtrlCAgain));
        return TuiAction::Redraw;
    }

    if is_ctrl && matches!(key.code, KeyCode::Char('d') | KeyCode::Char('D')) {
        return TuiAction::Exit;
    }

    state.last_ctrl_c = None;
    state.transient_notice = None;

    match key.code {
        KeyCode::F(2) => TuiAction::ToggleMouse,
        KeyCode::Char('h') | KeyCode::Char('H') if is_alt => {
            state.set_hud_enabled(!state.hud.enabled);
            TuiAction::Redraw
        }
        KeyCode::Char('y') | KeyCode::Char('Y') if is_ctrl => {
            if let Some(seq) = state.copy_last_code_or_reply_osc52() {
                TuiAction::EmitTerminalSeq(seq)
            } else {
                TuiAction::Redraw
            }
        }
        KeyCode::Char('k') | KeyCode::Char('K') if is_ctrl => {
            state.open_command_palette();
            TuiAction::Redraw
        }
        KeyCode::Char('p') | KeyCode::Char('P') if is_ctrl => {
            if let Some(next_model) = state.cycle_recent_model() {
                state.push_system_notice(format!(
                    "{} {next_model}",
                    tr(state.locale, TextKey::ModelUpdatedSessionPrefix)
                ));
                TuiAction::SubmitInput(format!("/model {next_model}"))
            } else {
                TuiAction::Redraw
            }
        }
        KeyCode::Char('s') | KeyCode::Char('S') if is_ctrl => {
            let model = state.metrics.model.trim().to_owned();
            if model.is_empty() {
                return TuiAction::Redraw;
            }
            let eff = state.active_reasoning_effort();
            if !cfg!(test) || state.qioqio_home_explicit {
                let _ = persist_global_model_defaults(
                    &state.qioqio_home,
                    &model,
                    eff,
                    &state.user_aux.recent_models,
                );
            }
            state.push_system_notice(format!(
                "{} {model} ({})",
                tr(state.locale, TextKey::ModelSavedGlobalPrefix),
                effort_label(eff)
            ));
            TuiAction::SubmitInput(format!("/model --save {model} --effort {}", effort_label(eff)))
        }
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
            let text = state.take_expanded_input();
            tui_palette::execute_composer_submission(state, text)
        }
        KeyCode::Char('/') if state.input.is_empty() && !is_ctrl && !is_alt => {
            state.insert_char('/');
            state.open_slash_command_palette();
            TuiAction::Redraw
        }
        KeyCode::Char('@') if !is_ctrl && !is_alt => {
            let cur = state.cursor_byte.min(state.input.len());
            let at_boundary = cur == 0 || state.input[..cur].ends_with(char::is_whitespace);
            state.insert_char('@');
            if at_boundary {
                state.open_file_picker(Some(cur));
            }
            TuiAction::Redraw
        }
        KeyCode::BackTab => {
            if state.run_state != RunUiState::Idle {
                state.push_error_notice(tr(state.locale, TextKey::SettingsActiveTurnRejected));
                return TuiAction::Redraw;
            }
            let next = state.interaction_mode.cycle_next();
            state.interaction_mode = next.clone();
            state.plan_mode_active = matches!(next, InteractionMode::PlanMode);
            state.turn05_banner = None;
            TuiAction::SwitchMode(next)
        }
        KeyCode::Tab if is_shift => {
            if state.run_state != RunUiState::Idle {
                state.push_error_notice(tr(state.locale, TextKey::SettingsActiveTurnRejected));
                return TuiAction::Redraw;
            }
            let next = state.interaction_mode.cycle_next();
            state.interaction_mode = next.clone();
            state.plan_mode_active = matches!(next, InteractionMode::PlanMode);
            state.turn05_banner = None;
            TuiAction::SwitchMode(next)
        }
        KeyCode::Char('z') | KeyCode::Char('Z') if is_ctrl => {
            if state.turn05_banner.is_none() {
                return TuiAction::None;
            }
            if state.run_state != RunUiState::Idle {
                state.push_system_notice(tr(state.locale, TextKey::Turn05UndoActiveTurnRejected));
                return TuiAction::Redraw;
            }
            if let Some(banner) = state.turn05_banner.take() {
                state.interaction_mode = banner.previous_mode;
                state.plan_mode_active =
                    matches!(state.interaction_mode, InteractionMode::PlanMode);
            }
            TuiAction::UndoTurn05
        }
        KeyCode::Tab => {
            if state.autocomplete_slash() {
                TuiAction::Redraw
            } else {
                let before = state.hud.focused_lane.clone();
                let next = state.hud.cycle_focus();
                if before != next {
                    TuiAction::FocusHud(next)
                } else {
                    TuiAction::None
                }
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
