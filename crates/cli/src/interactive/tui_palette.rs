use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::i18n::{TextKey, tr};
use crate::interactive::memory_history::{
    MemoryAppendResult, MemoryCommand, append_project_memory, parse_memory_command,
};
use crate::interactive::palette::{PaletteAction, PaletteMode, PaletteState};
use crate::interactive::settings::{
    SettingScope, apply_changes_to_candidate, effort_label, persist_global_model_defaults,
    step_effort, toggle_setting_change,
};
use crate::interactive::slash::{SlashCommand, parse_slash_command_localized};
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_state::ChatAppState;

/// Routes a submitted composer string (handling TUI-local slash overlays like `/setup`, `/quit`, bare `/settings`, `/model`).
pub fn execute_composer_submission(state: &mut ChatAppState, text: String) -> TuiAction {
    if text.trim().is_empty() {
        return TuiAction::Redraw;
    }
    if let Some(mem_cmd) = parse_memory_command(&text) {
        let entry = match mem_cmd {
            MemoryCommand::Empty => "",
            MemoryCommand::Entry(s) => s,
        };
        let workdir = state
            .workdir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        match append_project_memory(&workdir, entry, state.locale, state.untrusted_repo) {
            Ok(MemoryAppendResult::Appended { message, .. })
            | Ok(MemoryAppendResult::Empty { message }) => {
                state.transient_notice = Some(message.clone());
                state.push_system_notice(message);
            }
            Ok(MemoryAppendResult::RejectedOverflow { message, .. }) => {
                state.transient_notice = Some(message.clone());
                state.push_error_notice(message);
            }
            Err(err) => {
                state.transient_notice = Some(err.clone());
                state.push_error_notice(err);
            }
        }
        return TuiAction::Redraw;
    }
    if text.trim().eq_ignore_ascii_case("/kill") {
        state.open_slash_option_picker("/kill");
        return TuiAction::Redraw;
    }
    match parse_slash_command_localized(&text, state.locale) {
        Ok(Some(SlashCommand::MouseToggle)) => TuiAction::ToggleMouse,
        Ok(Some(SlashCommand::Setup)) => {
            state.open_onboarding();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Quit)) => TuiAction::Exit,
        Ok(Some(SlashCommand::Settings(tail))) if tail.trim().is_empty() => {
            state.open_settings_console();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Plugins(args))) if args.is_empty() => {
            state.open_plugins_console();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Model(args))) if args.is_empty() => {
            state.fetching_live_models = !crate::wiring::is_offline_env();
            state.open_model_picker();
            if state.fetching_live_models {
                TuiAction::FetchLiveModels
            } else {
                TuiAction::Redraw
            }
        }
        Ok(Some(SlashCommand::Provider)) => {
            state.open_provider_picker();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Effort(None))) => {
            state.open_effort_picker();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Lang(None))) => {
            state.open_slash_option_picker("/lang");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Team(None))) => {
            state.open_slash_option_picker("/team");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Mode(None))) => {
            state.open_slash_option_picker("/mode");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Hud(None))) => {
            state.open_slash_option_picker("/hud");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Plan(None))) => {
            state.open_slash_option_picker("/plan");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Focus(None))) => {
            state.open_slash_option_picker("/focus");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Kill(id))) if id.trim().is_empty() => {
            state.open_slash_option_picker("/kill");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Login(args))) if args.is_empty() => {
            state.open_slash_option_picker("/login");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Logout(None))) => {
            state.open_slash_option_picker("/logout");
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Rewind {
            target: None,
            mode: None,
            ..
        })) if !state.rewind_nodes.is_empty() => {
            state.open_rewind_picker();
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::History(query))) => {
            state.open_history_search(query);
            TuiAction::Redraw
        }
        Ok(Some(SlashCommand::Copy)) => {
            if let Some(seq) = state.copy_last_code_or_reply_osc52() {
                TuiAction::EmitTerminalSeq(seq)
            } else {
                TuiAction::Redraw
            }
        }
        _ => TuiAction::SubmitInput(text),
    }
}

pub fn handle_nl_diff_key(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let Some(diff) = state.pending_nl_diff.take() else {
        return TuiAction::None;
    };
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            let _ = apply_changes_to_candidate(
                &diff.changes,
                &mut state.profile_snapshot,
                &mut state.user_aux,
                &mut state.locale,
            );
            state.refresh_open_palette();
            TuiAction::ApplySettingsDiff(diff)
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            state.push_system_notice(tr(state.locale, TextKey::NlDiffCancelled));
            TuiAction::Redraw
        }
        _ => {
            state.pending_nl_diff = Some(diff);
            TuiAction::None
        }
    }
}

pub fn handle_palette_key(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let is_alt = key.modifiers.contains(KeyModifiers::ALT);

    let Some(mut palette) = state.palette.take() else {
        return TuiAction::None;
    };

    if is_ctrl && matches!(key.code, KeyCode::Char('p') | KeyCode::Char('P')) {
        if palette.mode == PaletteMode::ModelPicker {
            state.palette = Some(palette);
            if let Some(m) = state.cycle_recent_model() {
                return TuiAction::SubmitInput(format!("/model {m}"));
            }
            return TuiAction::Redraw;
        }
        state.palette = Some(palette);
        return TuiAction::None;
    }

    if is_ctrl && matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S')) {
        if palette.mode == PaletteMode::ModelPicker {
            return commit_model_picker_selection(state, &palette, true);
        }
        state.palette = Some(palette);
        return TuiAction::None;
    }

    match key.code {
        KeyCode::Esc => {
            if palette.slash_composer_linked {
                state.take_expanded_input();
            }
            TuiAction::Redraw
        }
        KeyCode::Up => {
            palette.move_up();
            state.palette = Some(palette);
            TuiAction::Redraw
        }
        KeyCode::Down => {
            palette.move_down();
            state.palette = Some(palette);
            TuiAction::Redraw
        }
        KeyCode::Left | KeyCode::Right => {
            if palette.mode == PaletteMode::ModelPicker {
                let forward = key.code == KeyCode::Right;
                let next = step_effort(state.active_reasoning_effort(), forward);
                state.set_active_reasoning_effort(next);
                state.palette = Some(palette);
                TuiAction::Redraw
            } else if matches!(palette.mode, PaletteMode::SettingsConsole | PaletteMode::PluginsConsole) {
                let next_scope = palette.scope.step(key.code == KeyCode::Right);
                palette.scope = next_scope;
                state.active_scope = next_scope;
                state.palette = Some(palette);
                state.refresh_open_palette();
                TuiAction::Redraw
            } else {
                state.palette = Some(palette);
                TuiAction::None
            }
        }
        KeyCode::Tab => {
            if let Some(at_pos) = palette.at_composer_linked {
                if let Some(item) = palette.selected_item().cloned()
                    && let PaletteAction::Custom(tag) = &item.action
                    && let Some(rel) = tag.strip_prefix("@file:")
                {
                    replace_at_token(state, at_pos, rel);
                    return TuiAction::Redraw;
                }
                state.palette = Some(palette);
                TuiAction::None
            } else if palette.mode.supports_section_tabs() {
                palette.cycle_section();
                state.palette = Some(palette);
                TuiAction::Redraw
            } else if palette.slash_composer_linked {
                if let Some(sel) = palette.selected_item()
                    && let Some(alias) = &sel.slash_alias
                {
                    let needs_space =
                        matches!(&sel.action, PaletteAction::SubmitCommand(c) if c.ends_with(' '));
                    let next_text = if needs_space {
                        format!("{alias} ")
                    } else {
                        alias.clone()
                    };
                    state.input = next_text.clone();
                    state.cursor_byte = state.input.len();
                    palette.set_query(next_text);
                }
                state.palette = Some(palette);
                TuiAction::Redraw
            } else {
                state.palette = Some(palette);
                TuiAction::None
            }
        }
        KeyCode::Backspace => {
            if let Some(at_pos) = palette.at_composer_linked {
                // Keep trimming the live query one char at a time while the picker is open;
                // whole-block @ deletion only applies in the plain composer (tui_keys).
                state.backspace_single_char();
                if state.cursor_byte <= at_pos
                    || !state.input.get(at_pos..).is_some_and(|s| s.starts_with('@'))
                {
                    return TuiAction::Redraw;
                }
                let end = state.cursor_byte.min(state.input.len());
                let q = state.input[at_pos + 1..end].to_owned();
                palette.set_query(q);
            } else if palette.slash_composer_linked {
                state.backspace();
                if !state.input.trim_start().starts_with('/') {
                    // Deleting '/' closes the composer-linked palette
                    return TuiAction::Redraw;
                }
                palette.set_query(state.input.clone());
            } else if palette.mode == PaletteMode::HistorySearch {
                palette.query.pop();
                state.refresh_history_search_palette(&mut palette);
            } else {
                palette.backspace();
            }
            state.palette = Some(palette);
            TuiAction::Redraw
        }
        KeyCode::Enter => {
            if let Some(at_pos) = palette.at_composer_linked {
                if let Some(item) = palette.selected_item().cloned()
                    && let PaletteAction::Custom(tag) = &item.action
                    && let Some(rel) = tag.strip_prefix("@file:")
                {
                    replace_at_token(state, at_pos, rel);
                    return TuiAction::Redraw;
                }
                return TuiAction::Redraw;
            }
            if palette.slash_composer_linked {
                let raw = state.input.trim().to_owned();
                if raw.contains(char::is_whitespace) {
                    let text = state.take_expanded_input();
                    return execute_composer_submission(state, text);
                }
                if let Some(item) = palette.selected_item().cloned() {
                    state.take_expanded_input();
                    return execute_palette_item(state, item, palette.mode);
                }
                let text = state.take_expanded_input();
                return execute_composer_submission(state, text);
            }
            if palette.mode == PaletteMode::ModelPicker {
                return commit_model_picker_selection(state, &palette, false);
            }
            if let Some(item) = palette.selected_item().cloned() {
                let is_console_toggle = matches!(
                    palette.mode,
                    PaletteMode::SettingsConsole | PaletteMode::PluginsConsole
                ) && matches!(item.action, PaletteAction::ToggleSetting { .. });
                let mode = palette.mode;
                if is_console_toggle {
                    state.palette = Some(palette);
                }
                execute_palette_item(state, item, mode)
            } else {
                if matches!(
                    palette.mode,
                    PaletteMode::SettingsConsole | PaletteMode::PluginsConsole
                ) {
                    state.palette = Some(palette);
                }
                TuiAction::Redraw
            }
        }
        KeyCode::Char(ch) if !is_ctrl && !is_alt => {
            if let Some(at_pos) = palette.at_composer_linked {
                state.insert_char(ch);
                if ch.is_whitespace() {
                    return TuiAction::Redraw;
                }
                let end = state.cursor_byte.min(state.input.len());
                let q = state.input.get(at_pos + 1..end).unwrap_or("").to_owned();
                palette.set_query(q);
            } else if palette.slash_composer_linked {
                state.insert_char(ch);
                palette.set_query(state.input.clone());
            } else if palette.mode == PaletteMode::HistorySearch {
                palette.query.push(ch);
                state.refresh_history_search_palette(&mut palette);
            } else {
                palette.push_char(ch);
            }
            state.palette = Some(palette);
            TuiAction::Redraw
        }
        _ => {
            state.palette = Some(palette);
            TuiAction::None
        }
    }
}

fn commit_model_picker_selection(
    state: &mut ChatAppState,
    palette: &PaletteState,
    persist_global: bool,
) -> TuiAction {
    let custom = palette.query.trim();
    let (model, chosen_provider, import_agent) = if let Some(item) = palette.selected_item() {
        if let PaletteAction::SelectModel {
            model,
            provider,
            import_from_agent,
            available: _,
        } = &item.action
        {
            (model.clone(), provider.clone(), *import_from_agent)
        } else {
            (item.id.clone(), None, false)
        }
    } else if !custom.is_empty() {
        (custom.to_owned(), None, false)
    } else {
        state.push_error_notice(tr(state.locale, TextKey::ModelEmptyRejected));
        return TuiAction::Redraw;
    };

    if let Some(prov) = &chosen_provider {
        state.profile_snapshot.model.provider = prov.clone();
    }
    state.record_session_model(&model);
    let eff = state.active_reasoning_effort();
    let prov_flags = match (chosen_provider.as_deref(), import_agent) {
        (Some(p), true) => format!(" --provider {p} --import-agent"),
        (Some(p), false) => format!(" --provider {p}"),
        (None, _) => String::new(),
    };
    if persist_global {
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
        return TuiAction::SubmitInput(format!(
            "/model --save{prov_flags} {model} --effort {}",
            effort_label(eff)
        ));
    }

    state.push_system_notice(format!(
        "{} {model} ({})",
        tr(state.locale, TextKey::ModelUpdatedSessionPrefix),
        effort_label(eff)
    ));
    TuiAction::SubmitInput(format!(
        "/model{prov_flags} {model} --effort {}",
        effort_label(eff)
    ))
}

fn execute_palette_item(
    state: &mut ChatAppState,
    item: crate::interactive::palette::PaletteItem,
    current_mode: PaletteMode,
) -> TuiAction {
    match item.action {
        PaletteAction::OpenMode(mode) => {
            match mode {
                PaletteMode::SettingsConsole => state.open_settings_console(),
                PaletteMode::PluginsConsole => state.open_plugins_console(),
                PaletteMode::ModelPicker => {
                    state.fetching_live_models = !crate::wiring::is_offline_env();
                    state.open_model_picker();
                    if state.fetching_live_models {
                        return TuiAction::FetchLiveModels;
                    }
                }
                PaletteMode::ProviderPicker => state.open_provider_picker(),
                PaletteMode::EffortPicker => state.open_effort_picker(),
                PaletteMode::CommandPalette => state.open_command_palette(),
                PaletteMode::RewindTimeline => state.open_rewind_picker(),
                PaletteMode::HistorySearch => state.open_history_search(None),
                other => state.palette = Some(PaletteState::for_mode(other)),
            }
            TuiAction::Redraw
        }
        PaletteAction::SubmitCommand(cmd) => {
            if cmd.ends_with(' ') {
                state.input = cmd;
                state.cursor_byte = state.input.len();
                TuiAction::Redraw
            } else {
                execute_composer_submission(state, cmd)
            }
        }
        PaletteAction::ToggleSetting { key } => {
            if let Ok(ch) = toggle_setting_change(
                &key,
                &state.profile_snapshot,
                &state.user_aux,
                state.active_scope,
                state.locale,
            ) {
                let new_val = ch.new_value.clone();
                let _ = apply_changes_to_candidate(
                    &[ch],
                    &mut state.profile_snapshot,
                    &mut state.user_aux,
                    &mut state.locale,
                );
                if matches!(current_mode, PaletteMode::SettingsConsole | PaletteMode::PluginsConsole) {
                    // Refresh in-place so the user sees the updated toggle badge immediately
                    // while preserving filter query, section tab, and selection.
                    state.refresh_open_palette();
                }
                return TuiAction::SubmitInput(format_settings_set_command(
                    state,
                    current_mode,
                    &key,
                    &new_val,
                ));
            }
            TuiAction::Redraw
        }
        PaletteAction::SelectModel {
            model,
            provider,
            import_from_agent,
            available: _,
        } => {
            if let Some(prov) = &provider {
                state.profile_snapshot.model.provider = prov.clone();
            }
            state.record_session_model(&model);
            let eff = state.active_reasoning_effort();
            let prov_flags = match (provider.as_deref(), import_from_agent) {
                (Some(p), true) => format!(" --provider {p} --import-agent"),
                (Some(p), false) => format!(" --provider {p}"),
                (None, _) => String::new(),
            };
            TuiAction::SubmitInput(format!(
                "/model{prov_flags} {model} --effort {}",
                effort_label(eff)
            ))
        }
        PaletteAction::SelectProvider { provider } => {
            state.profile_snapshot.model.provider = provider.clone();
            TuiAction::SubmitInput(format!("/provider {provider}"))
        }
        PaletteAction::SelectEffort { effort } => {
            state.set_active_reasoning_effort(effort);
            TuiAction::SubmitInput(format!("/effort {}", effort_label(effort)))
        }
        PaletteAction::SwitchRoleExecutor { role, executor } => {
            TuiAction::SubmitInput(format_settings_set_command(
                state,
                current_mode,
                &format!("{role}_executor"),
                &executor,
            ))
        }
        PaletteAction::SelectHistorySession { session_dir } => {
            TuiAction::SubmitInput(format!("/resume {session_dir}"))
        }
        PaletteAction::FocusAgent { target } => {
            TuiAction::SubmitInput(format!("/focus {target}"))
        }
        PaletteAction::SwitchTeam { preset } => {
            TuiAction::SubmitInput(format!("/team {preset}"))
        }
        PaletteAction::Custom(cmd) => {
            if let Some(eid) = cmd.strip_prefix("rewind_target:") {
                state.open_rewind_mode_picker(eid);
                TuiAction::Redraw
            } else if let Some(slash) = cmd.strip_prefix("open_picker:") {
                state.open_slash_option_picker(slash);
                TuiAction::Redraw
            } else {
                TuiAction::SubmitInput(cmd)
            }
        }
    }
}

fn replace_at_token(state: &mut ChatAppState, at_pos: usize, rel_path: &str) {
    let cur = state.cursor_byte.min(state.input.len());
    if at_pos <= cur && state.input.is_char_boundary(at_pos) {
        let rep = format!("@{rel_path} ");
        state.input.replace_range(at_pos..cur, &rep);
        state.cursor_byte = at_pos + rep.len();
    }
}

fn format_settings_set_command(
    state: &ChatAppState,
    current_mode: PaletteMode,
    key: &str,
    value: &str,
) -> String {
    let include_scope = matches!(
        current_mode,
        PaletteMode::SettingsConsole | PaletteMode::PluginsConsole
    ) || state.active_scope != SettingScope::Session
        || state.active_scope != state.synced_scope;
    if include_scope {
        format!(
            "/settings set --scope {} {key} {value}",
            state.active_scope.code()
        )
    } else {
        format!("/settings set {key} {value}")
    }
}
