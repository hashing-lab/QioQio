//! Composer and picker subscriptions kept in the order the shell registers them.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{
    Context, Entity, EntityInputHandler as _, FocusHandle, Focusable as _, ScrollHandle,
    Subscription, Window,
};

use crate::state::{AppState, ComposerPopupKind, DesktopStore, PrimaryMode};
use crate::theme::{UiFontRole, build_font_picker_sections, cached_font_inventory};
use crate::ui::composer::popup_items::{
    build_popup_items, commit_composer_popup_item, detect_composer_popup_trigger_at,
    handle_composer_popup_keystroke, is_enter_exec_slash_item, position_to_byte_offset,
    select_research_slash, select_typed_skill_slash,
};

use super::consistency_banner::is_runtime_consistency_modal_open;
use super::modals::set_textarea_and_focus_end;
use super::{DesktopShell, expanded_workspace_dock};

fn has_blocking_approval_context(s: &DesktopStore) -> bool {
    s.active_context_menu.is_some()
        || s.command_palette_open
        || s.git_modal_open
        || s.remote_ssh_modal.open
        || s.remote_access_modal_open
        || s.new_project_modal.open
        || s.feedback_modal.open
        || s.onboarding_open
        || s.add_provider_open
        || s.editing_provider_id.is_some()
        || s.credential_scan_modal_open
        || s.delete_confirm_modal.is_some()
        || s.assets.pending_large_import.is_some()
        || s.assets.editor_modal.is_some()
        || s.assets.import_wizard.is_some()
        || s.capabilities_ui.skill_add_modal.is_some()
        || s.capabilities_ui.mcp_add_modal.is_some()
        || s.attachment_preview.is_some()
        || s.modules_popup_target.is_some()
        || s.modules_active_popover.is_some()
        || s.room_member_modal.is_some()
        || s.pending_agent_switch.is_some()
        || s.pending_undo_confirm.is_some()
        || is_runtime_consistency_modal_open(s)
        || s.model_picker_open
        || s.branch_switcher_open
        || s.project_switcher_open
        || s.env_switcher_open
        || s.ui_font_picker_target.is_some()
        || s.context_popover_open
        || s.speech_popover_open
        || s.composer_popup.is_some()
        || s.summary_expand.narrow_overlay_expanded
        || s.summary_expand.quick_add_target.is_some()
        || s.thread_search.open
        || s.thread_rename.is_some()
        || s.terminal_open
        || s.active_child().is_some()
        || expanded_workspace_dock(s, s.file_preview_expansion()).is_some()
}

pub(super) fn subscribe_composer(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    shell_focus: &FocusHandle,
    subs: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<DesktopShell>,
) -> ScrollHandle {
    let composer_popup_scroll = ScrollHandle::new();
    let my_win_handle = window.window_handle();
    let st_popup_key = app_state.clone();
    let inp_popup_key = composer_input.clone();
    let shell_focus_key = shell_focus.clone();
    let scroll_popup_key = composer_popup_scroll.clone();
    subs.push(cx.intercept_keystrokes(move |ev, window, cx| {
        if window.window_handle() != my_win_handle {
            return;
        }
        let mods = ev.keystroke.modifiers;
        let composer_focused_for_appr = inp_popup_key
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let shell_or_none_focused =
            window.focused(cx).is_none() || shell_focus_key.is_focused(window);
        if !composer_focused_for_appr
            && shell_or_none_focused
            && !mods.control
            && !mods.platform
            && !mods.alt
            && !mods.shift
        {
            let can_resolve_approval = !window.has_active_dialog(cx) && {
                let s = &st_popup_key.read(cx).store;
                s.primary_mode == PrimaryMode::Workspace && !has_blocking_approval_context(s)
            };
            if can_resolve_approval {
                let handled = st_popup_key.update(cx, |state, cx| {
                    let handled = state.store.resolve_active_approval_key(&ev.keystroke.key);
                    if handled {
                        cx.notify();
                    }
                    handled
                });
                if handled {
                    cx.stop_propagation();
                    return;
                }
            }
        }
        let allow_popup_keys = {
            let s = &st_popup_key.read(cx).store;
            s.composer_popup.is_some()
                && s.primary_mode == PrimaryMode::Workspace
                && s.active_context_menu.is_none()
                && !s.command_palette_open
                && !s.git_modal_open
                && !s.remote_ssh_modal.open
                && !s.remote_access_modal_open
                && !s.new_project_modal.open
                && !s.feedback_modal.open
                && !s.onboarding_open
                && !s.add_provider_open
                && !s.model_picker_open
                && !s.context_popover_open
                && s.room_member_modal.is_none()
                && s.delete_confirm_modal.is_none()
                && s.attachment_preview.is_none()
                && s.pending_agent_switch.is_none()
                && s.pending_undo_confirm.is_none()
                && s.modules_popup_target.is_none()
        };
        if allow_popup_keys
            && handle_composer_popup_keystroke(
                &ev.keystroke,
                &st_popup_key,
                &inp_popup_key,
                &scroll_popup_key,
                window,
                cx,
            )
        {
            cx.stop_propagation();
            return;
        }
        // Codex-style Next-Turn Ghost Suggestion: intercept Tab / Esc before GPUI Kit's
        // Root `tab -> focus_next` and DesktopShell `escape -> CloseOverlays` bindings run.
        let unmodified = !mods.control && !mods.platform && !mods.alt && !mods.shift;
        let key = ev.keystroke.key.as_str();
        if unmodified && matches!(key, "tab" | "escape") {
            let composer_focused = inp_popup_key
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
            let focus_eligible = if key == "tab" {
                composer_focused
                    || shell_focus_key.is_focused(window)
                    || window.focused(cx).is_none()
            } else {
                composer_focused
            };
            let ime_composing = composer_focused
                && inp_popup_key
                    .update(cx, |input, cx| input.marked_text_range(window, cx).is_some());
            if focus_eligible && !ime_composing {
                let ghost_eligible = {
                    let store = &st_popup_key.read(cx).store;
                    let dock_review_expanded =
                        expanded_workspace_dock(store, store.file_preview_expansion()).is_some();
                    let blocking_overlay = store.active_context_menu.is_some()
                        || store.command_palette_open
                        || store.pending_undo_confirm.is_some()
                        || store.git_modal_open
                        || store.remote_ssh_modal.open
                        || store.remote_access_modal_open
                        || store.new_project_modal.open
                        || store.feedback_modal.open
                        || store.summary_expand.narrow_overlay_expanded
                        || store.summary_expand.quick_add_target.is_some()
                        || store.onboarding_open
                        || store.model_picker_open
                        || store.branch_switcher_open
                        || store.project_switcher_open
                        || store.env_switcher_open
                        || store.ui_font_picker_target.is_some()
                        || store.context_popover_open
                        || store.add_provider_open
                        || store.editing_provider_id.is_some()
                        || store.credential_scan_modal_open
                        || store.delete_confirm_modal.is_some()
                        || store.assets.pending_large_import.is_some()
                        || store.attachment_preview.is_some()
                        || store.modules_popup_target.is_some()
                        || store.modules_active_popover.is_some()
                        || store.room_member_modal.is_some()
                        || store.pending_agent_switch.is_some()
                        || (!store.runtime_consistency_repairing
                            && is_runtime_consistency_modal_open(store));
                    !dock_review_expanded
                        && !blocking_overlay
                        && store.primary_mode == PrimaryMode::Workspace
                        && store.composer_popup.is_none()
                        && store.composer_chips.is_empty()
                        && inp_popup_key.read(cx).value().is_empty()
                        && store.active_composer_next_suggestion().is_some()
                };
                if ghost_eligible {
                    if key == "tab" {
                        let accepted = st_popup_key.update(cx, |s, cx| {
                            let text = s.store.accept_active_composer_suggestion();
                            if text.is_some() {
                                cx.notify();
                            }
                            text
                        });
                        if let Some(text) = accepted {
                            inp_popup_key.update(cx, |inp, cx| {
                                set_textarea_and_focus_end(inp, text, window, cx);
                            });
                            cx.stop_propagation();
                        }
                    } else if key == "escape" {
                        let dismissed = st_popup_key.update(cx, |s, cx| {
                            let ok = s.store.dismiss_active_composer_suggestion();
                            if ok {
                                cx.notify();
                            }
                            ok
                        });
                        if dismissed {
                            cx.stop_propagation();
                        }
                    }
                }
            }
        }
    }));
    // Observe state, not InputEvent::Change: programmatic edits (history, restore, submit)
    // do not always emit a change event. Only repaint at toolbar state boundaries.
    let composer_draft_kind = std::cell::Cell::new((false, false));
    subs.push(cx.observe(composer_input, move |this, input, cx| {
        let content = input.read(cx).content();
        let value = content.text();
        let scope = this.composer_thread_id.clone();
        if this
            .app_state
            .read(cx)
            .store
            .composer_draft_content(scope.as_deref())
            != (!value.is_empty()).then_some(&content)
        {
            this.app_state.update(cx, |app, _| {
                app.store.set_composer_draft_content(scope, content.clone());
            });
        }
        let text = value.trim_start();
        let next = (!text.is_empty(), text.starts_with('/'));
        if composer_draft_kind.replace(next) != next {
            cx.notify();
        }
    }));

    let st_cmp = app_state.clone();
    let popup_scroll_cmp = composer_popup_scroll.clone();
    subs.push(cx.subscribe_in(
        composer_input,
        window,
        move |_, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let (val, cursor_pos) = {
                    let inp = input.read(cx);
                    (inp.value().to_string(), inp.cursor_position())
                };
                let cursor_byte = position_to_byte_offset(&val, cursor_pos);
                let detected = detect_composer_popup_trigger_at(&val, cursor_byte);
                let (popup, query, token_range) = match detected {
                    Some(t) => (Some(t.kind), t.query, Some(t.token_range)),
                    None => (None, String::new(), None),
                };
                st_cmp.update(cx, |s, cx| {
                    s.store.reset_prompt_history_navigation();
                    let query_or_kind_changed =
                        s.store.composer_popup != popup || s.store.composer_popup_query != query;
                    let changed =
                        query_or_kind_changed || s.store.composer_popup_token_range != token_range;
                    s.store.composer_popup = popup;
                    s.store.composer_popup_query = query;
                    s.store.composer_popup_token_range = token_range;
                    if query_or_kind_changed {
                        s.store.composer_popup_selected = 0;
                        popup_scroll_cmp.scroll_to_item(0);
                    }
                    if popup == Some(ComposerPopupKind::MentionFile)
                        && s.store.workspace_files.is_empty()
                    {
                        s.refresh_live_git_diff(cx);
                    }
                    if popup == Some(ComposerPopupKind::Skill) && s.store.local_skills.is_empty() {
                        s.store.refresh_local_skills();
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
            InputEvent::PressEnter { shift: false, .. } => {
                if input.update(cx, |input, cx| input.marked_text_range(window, cx).is_some()) {
                    return;
                }
                // Fallback guard: if autocomplete popup is open with candidates, accept the
                // highlighted item instead of submitting an incomplete `@`/`/`/`$`/`#` token.
                let popup_choice = {
                    let store = &st_cmp.read(cx).store;
                    store.composer_popup.and_then(|kind| {
                        let cat = build_popup_items(
                            store,
                            kind,
                            &store.composer_popup_query,
                            store.active_locale(),
                        );
                        if cat.items.is_empty() {
                            None
                        } else {
                            let idx = store.composer_popup_selected.min(cat.items.len() - 1);
                            Some(cat.items[idx].clone())
                        }
                    })
                };
                if let Some(item) = popup_choice {
                    commit_composer_popup_item(
                        &st_cmp,
                        input,
                        &item,
                        !is_enter_exec_slash_item(&item),
                        window,
                        cx,
                    );
                    return;
                }
                if let Some(ask_id) = st_cmp.read(cx).store.active_pending_ask_user_id() {
                    let raw = crate::ui::composer::expanded_paste_text(&input.read(cx).content());
                    let can_submit = !raw.trim().is_empty()
                        || st_cmp.read(cx).store.ask_user_has_selection(&ask_id);
                    if can_submit {
                        if !raw.is_empty() {
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                        st_cmp.update(cx, |s, cx| {
                            s.store.clear_active_composer_draft_text();
                            s.store.dismiss_composer_popup();
                            s.store.submit_ask_user_with_note(&ask_id, Some(raw));
                            cx.notify();
                        });
                    }
                    return;
                }
                let raw = crate::ui::composer::expanded_paste_text(&input.read(cx).content());
                let has_chips = !st_cmp.read(cx).store.composer_chips.is_empty();
                if (raw.trim().is_empty() && !has_chips)
                    || st_cmp.read(cx).store.workspace_storage_error.is_some()
                {
                    return;
                }
                let literal = input.read(cx).value().to_string();
                if select_research_slash(&st_cmp, input, &literal, window, cx)
                    || select_typed_skill_slash(&st_cmp, input, &literal, window, cx)
                {
                    return;
                }
                input.update(cx, |i, cx| i.set_value("", window, cx));
                st_cmp.update(cx, |s, cx| {
                    s.store.clear_active_composer_draft_text();
                    s.store.dismiss_composer_popup();
                    s.submit_prompt_and_stream(raw, cx);
                });
            }
            _ => {}
        },
    ));

    composer_popup_scroll
}

pub(super) struct PickerInputs<'a> {
    pub(super) model_search: &'a Entity<InputState>,
    pub(super) branch_search: &'a Entity<InputState>,
    pub(super) new_branch: &'a Entity<InputState>,
    pub(super) font_search: &'a Entity<InputState>,
}

pub(super) fn subscribe_pickers(
    app_state: &Entity<AppState>,
    inputs: PickerInputs<'_>,
    subs: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<DesktopShell>,
) {
    let st_mdl_search = app_state.clone();
    subs.push(cx.subscribe_in(
        inputs.model_search,
        window,
        move |_, input, event: &InputEvent, _, cx| match event {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                st_mdl_search.update(cx, |s, cx| {
                    s.store.model_picker_query = q;
                    s.store.model_picker_focus_index = None;
                    cx.notify();
                });
            }
            InputEvent::PressEnter { .. } => {
                st_mdl_search.update(cx, |s, cx| {
                    // The popover's keyboard handler may already have chosen
                    // a model and dismissed it before the input event arrives.
                    if !s.store.model_picker_open {
                        return;
                    }
                    let rows = crate::ui::composer::filtered_model_picker_rows(&s.store);
                    let picked = s
                        .store
                        .model_picker_focus_index
                        .and_then(|idx| rows.get(idx))
                        .filter(|row| !row.is_disabled())
                        .or_else(|| rows.iter().find(|row| !row.is_disabled()))
                        .map(|row| row.id.clone());
                    if let Some(model_id) = picked {
                        s.store.set_active_model(&model_id);
                        if let Some(tid) = s.store.active_thread_id.clone() {
                            s.sync_bound_schedules_from_thread(&tid, cx);
                        }
                        cx.notify();
                    }
                });
            }
            _ => {}
        },
    ));

    let st_br_search = app_state.clone();
    subs.push(cx.subscribe_in(
        inputs.branch_search,
        window,
        move |_, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                st_br_search.update(cx, |s, cx| {
                    s.store.branch_switcher_query = q;
                    cx.notify();
                });
            }
            InputEvent::PressEnter { .. } => {
                let raw = input.read(cx).value().to_string();
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    return;
                }
                let lower = trimmed.to_ascii_lowercase();
                let action: Option<Result<String, String>> = {
                    let store = &st_br_search.read(cx).store;
                    if let Some(exact) = store.git_branches.iter().find(|b| *b == &trimmed) {
                        Some(Ok(exact.clone()))
                    } else if let Some(first) = store
                        .git_branches
                        .iter()
                        .find(|b| b.to_ascii_lowercase().contains(&lower))
                    {
                        Some(Ok(first.clone()))
                    } else if crate::infra::git::validate_git_branch_name(&trimmed).is_ok() {
                        Some(Err(trimmed.clone()))
                    } else {
                        None
                    }
                };
                if let Some(act) = action {
                    input.update(cx, |i, cx| i.set_value("", window, cx));
                    st_br_search.update(cx, |s, cx| match act {
                        Ok(existing) => s.checkout_branch_live(existing, cx),
                        Err(new_name) => s.create_and_checkout_branch_live(new_name, cx),
                    });
                }
            }
            _ => {}
        },
    ));

    let st_new_br = app_state.clone();
    subs.push(cx.subscribe_in(
        inputs.new_branch,
        window,
        move |_, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let name = input.read(cx).value().to_string();
                if name.trim().is_empty() {
                    return;
                }
                input.update(cx, |i, cx| i.set_value("", window, cx));
                st_new_br.update(cx, |s, cx| {
                    s.create_and_checkout_branch_live(name, cx);
                });
            }
        },
    ));

    let st_font_search = app_state.clone();
    subs.push(cx.subscribe_in(
        inputs.font_search,
        window,
        move |_, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                st_font_search.update(cx, |s, cx| {
                    s.store.ui_font_picker_query = q;
                    s.store.ui_font_picker_focus_index = None;
                    cx.notify();
                });
            }
            InputEvent::PressEnter { .. } => {
                if input.update(cx, |input, cx| input.marked_text_range(window, cx).is_some()) {
                    return;
                }
                let inventory = cached_font_inventory(cx);
                st_font_search.update(cx, |s, cx| {
                    let Some(role) = s.store.ui_font_picker_target else {
                        return;
                    };
                    let sections =
                        build_font_picker_sections(role, &s.store.ui_font_picker_query, &inventory);
                    let mut flat = sections.recommended;
                    flat.extend(sections.installed);
                    if flat.is_empty() {
                        return;
                    }
                    let idx = s
                        .store
                        .ui_font_picker_focus_index
                        .filter(|&i| i < flat.len())
                        .unwrap_or(0);
                    let fam = flat[idx].clone();
                    match role {
                        UiFontRole::Latin => s.store.set_ui_latin_font(Some(fam)),
                        UiFontRole::Cjk => s.store.set_ui_cjk_font(Some(fam)),
                    }
                    s.store.ui_font_picker_target = None;
                    s.store.ui_font_picker_focus_index = None;
                    cx.notify();
                });
            }
            _ => {}
        },
    ));
}
