use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::i18n::{TextKey, tr};
use crate::interactive::controller::RunUiState;
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::onboarding::TuiSetupEvent;
use crate::interactive::settings::{effort_label, persist_global_model_defaults};
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_modal::handle_modal_key_event;
use crate::interactive::tui_palette;
use crate::interactive::tui_state::ChatAppState;
use crate::interactive::{curate_ui, distill, interception};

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
    if state.pending_curate.is_some() {
        return curate_ui::handle_curate_key(state, key);
    }
    if state.pending_skill_patch.is_some() {
        return curate_ui::handle_skill_patch_key(state, key);
    }
    if state.palette.is_some() {
        return tui_palette::handle_palette_key(state, key);
    }
    if let Some(action) = interception::handle_interception_key_event(state, key) {
        return action;
    }
    if let Some(action) = crate::interactive::session_repair::handle_repair_key_event(state, key) {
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
