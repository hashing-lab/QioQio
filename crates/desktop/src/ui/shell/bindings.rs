//! Workspace keyboard shortcuts and shell-wide action dispatch.

use gpui_kit::{
    App, Context, Div, EntityInputHandler as _, Focusable as _, InteractiveElement as _, KeyBinding,
    KeyDownEvent, Window,
};

use crate::domain::RightDockTab;
use crate::infra::config::{UI_FONT_SIZE_DEFAULT, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN};
use crate::state::app_state::SchedulePage;
use crate::state::{AppState, PrimaryMode};
use crate::ui::command_palette::{
    activate_selected_quick_search_item, move_quick_search_selection, prompt_open_local_folder,
};

use super::consistency_banner::is_runtime_consistency_modal_open;
use super::modals::set_textarea_and_focus_end;
use super::{
    CloseOverlays, CloseWindow, CycleWorkModeAction, DecreaseInterfaceScale, DesktopShell,
    FindInView, IncreaseInterfaceScale, MinimizeWindow, ResetInterfaceScale,
    NavigatePageBack, NewThread, OpenFolderAction, OpenSettings, QuitApp, ToggleCommandPalette,
    ToggleDevPanel, ToggleDiffPanel, ToggleSidebar, ToggleSummaryPanel, ToggleTerminalDrawer,
    ZoomWindow,
};
#[cfg(target_os = "macos")]
use super::{HideApp, HideOthers};

pub fn global_key_bindings() -> Vec<KeyBinding> {
    #[cfg(target_os = "macos")]
    let (b, d, shift_s, j, shift_d, k, o, comma, n) = (
        "cmd-b",
        "cmd-d",
        "cmd-shift-s",
        "cmd-j",
        "cmd-shift-d",
        "cmd-k",
        "cmd-o",
        "cmd-,",
        "cmd-n",
    );
    #[cfg(not(target_os = "macos"))]
    let (b, d, shift_s, j, shift_d, k, o, comma, n) = (
        "ctrl-b",
        "ctrl-d",
        "ctrl-shift-s",
        "ctrl-j",
        "ctrl-shift-d",
        "ctrl-k",
        "ctrl-o",
        "ctrl-,",
        "ctrl-n",
    );

    #[cfg(target_os = "macos")]
    let (plus, equals, shifted_equals, shifted_plus, minus, zero) =
        ("cmd-+", "cmd-=", "cmd-shift-=", "cmd-shift-+", "cmd--", "cmd-0");
    #[cfg(not(target_os = "macos"))]
    let (plus, equals, shifted_equals, shifted_plus, minus, zero) =
        ("ctrl-+", "ctrl-=", "ctrl-shift-=", "ctrl-shift-+", "ctrl--", "ctrl-0");

    let mut bindings = vec![
        KeyBinding::new(b, ToggleSidebar, None),
        KeyBinding::new(d, ToggleDiffPanel, None),
        KeyBinding::new(shift_s, ToggleSummaryPanel, None),
        KeyBinding::new(j, ToggleTerminalDrawer, None),
        KeyBinding::new(shift_d, ToggleDevPanel, None),
        KeyBinding::new(k, ToggleCommandPalette, None),
        KeyBinding::new(o, OpenFolderAction, None),
        KeyBinding::new(comma, OpenSettings, None),
        KeyBinding::new(n, NewThread, None),
        KeyBinding::new("shift-tab", CycleWorkModeAction, None),
        KeyBinding::new("escape", CloseOverlays, Some("DesktopShell")),
        KeyBinding::new("alt-left", NavigatePageBack, None),
        KeyBinding::new(plus, IncreaseInterfaceScale, None),
        KeyBinding::new(equals, IncreaseInterfaceScale, None),
        KeyBinding::new(shifted_equals, IncreaseInterfaceScale, None),
        KeyBinding::new(shifted_plus, IncreaseInterfaceScale, None),
        KeyBinding::new(minus, DecreaseInterfaceScale, None),
        KeyBinding::new(zero, ResetInterfaceScale, None),
    ];

    #[cfg(target_os = "macos")]
    {
        bindings.push(KeyBinding::new("cmd-f", FindInView, None));
        bindings.push(KeyBinding::new("cmd-[", NavigatePageBack, None));
        bindings.push(KeyBinding::new("cmd-q", QuitApp, None));
        bindings.push(KeyBinding::new("cmd-h", HideApp, None));
        bindings.push(KeyBinding::new("cmd-alt-h", HideOthers, None));
        bindings.push(KeyBinding::new("cmd-w", CloseWindow, None));
        bindings.push(KeyBinding::new("cmd-m", MinimizeWindow, None));
    }
    #[cfg(not(target_os = "macos"))]
    {
        bindings.push(KeyBinding::new("ctrl-f", FindInView, None));
        bindings.push(KeyBinding::new("ctrl-q", QuitApp, None));
        bindings.push(KeyBinding::new("ctrl-w", CloseWindow, None));
    }

    bindings
}

pub fn bind_global_keys(cx: &mut App) {
    cx.bind_keys(global_key_bindings());
}

fn change_interface_scale(this: &DesktopShell, step: Option<f32>, cx: &mut Context<DesktopShell>) {
    this.app_state.update(cx, |s, cx| {
        let current = s.store.config.clamped_ui_font_size();
        let next = step
            .map(|step| (current + step).clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX))
            .unwrap_or(UI_FONT_SIZE_DEFAULT);
        if current != next {
            s.store.set_ui_font_size(next);
            cx.notify();
        }
    });
}

fn trigger_find_in_view(
    this: &mut DesktopShell,
    window: &mut Window,
    cx: &mut Context<DesktopShell>,
) {
    match this.app_state.read(cx).store.primary_mode {
        PrimaryMode::Workspace => {
            let expanded_fact_cloud = {
                let store = &this.app_state.read(cx).store;
                store.right_dock_open
                    && store.right_dock_tab == RightDockTab::FactCloud
                    && store.fact_cloud_expanded
            };
            if expanded_fact_cloud {
                this.fact_cloud_search_input
                    .update(cx, |i, cx| i.focus(window, cx));
                return;
            }
            let (already_open, active_tid) = {
                let store = &this.app_state.read(cx).store;
                (store.thread_search.open, store.active_thread_id.clone())
            };
            if !already_open {
                this.thread_search_composer_origin = if this
                    .composer_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
                {
                    active_tid
                } else {
                    None
                };
            }
            this.app_state.update(cx, |s, cx| {
                s.store.open_thread_search();
                cx.notify();
            });
            this.thread_search_input.update(cx, |i, cx| {
                i.focus(window, cx);
                if !i.value().is_empty() {
                    i.select_all(window, cx);
                }
            });
        }
        PrimaryMode::CallTrace => {
            this.app_state.update(cx, |s, cx| {
                s.store.open_call_trace_search();
                cx.notify();
            });
            this.trace_search_input
                .update(cx, |i, cx| i.focus(window, cx));
        }
        PrimaryMode::Assets => {
            this.assets_search_input
                .update(cx, |i, cx| i.focus(window, cx));
        }
        PrimaryMode::FactCloud => {
            this.fact_cloud_search_input
                .update(cx, |i, cx| i.focus(window, cx));
        }
        PrimaryMode::Settings => {
            if !this.app_state.read(cx).store.sidebar_open {
                this.app_state.update(cx, |s, cx| {
                    s.store.sidebar_open = true;
                    cx.notify();
                });
            }
            this.settings_search_input
                .update(cx, |i, cx| i.focus(window, cx));
        }
        _ => {}
    }
}

fn dismiss_thread_search_and_restore_focus(
    this: &mut DesktopShell,
    window: &mut Window,
    cx: &mut Context<DesktopShell>,
) {
    this.app_state.update(cx, |s, cx| {
        s.store.close_thread_search(false);
        cx.notify();
    });
    let origin = this.thread_search_composer_origin.take();
    let resume_composer = {
        let store = &this.app_state.read(cx).store;
        origin.is_some()
            && store.primary_mode == PrimaryMode::Workspace
            && origin == store.active_thread_id
    };
    if resume_composer {
        this.composer_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    } else {
        this.focus_handle.focus(window, cx);
    }
}

pub(super) fn open_settings(
    this: &mut DesktopShell,
    window: &mut Window,
    cx: &mut Context<DesktopShell>,
) {
    // Keep keyboard navigation out of the previous page's input.
    this.focus_handle.focus(window, cx);
    let scroll_y = f32::from(this.timeline_scroll.offset().y);
    this.app_state.update(cx, |s, cx| {
        s.store
            .navigate_to_mode(PrimaryMode::Settings, scroll_y, false);
        if s.store.http_client.gateway_config().is_some() {
            s.refresh_gateway_control(cx);
        }
        cx.notify();
    });
}

pub(super) fn with_shell_actions(
    shell: Div,
    dock_review_expanded: bool,
    cx: &mut Context<DesktopShell>,
) -> Div {
    shell
        .on_action(cx.listener(|this, _: &IncreaseInterfaceScale, _, cx| {
            change_interface_scale(this, Some(1.0), cx);
        }))
        .on_action(cx.listener(|this, _: &DecreaseInterfaceScale, _, cx| {
            change_interface_scale(this, Some(-1.0), cx);
        }))
        .on_action(cx.listener(|this, _: &ResetInterfaceScale, _, cx| {
            change_interface_scale(this, None, cx);
        }))
        .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.sidebar_open = !s.store.sidebar_open;
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleDiffPanel, _, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.toggle_right_dock(RightDockTab::Diff);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::Diff {
                    s.store.primary_mode = PrimaryMode::Workspace;
                    s.refresh_live_git_diff(cx);
                }
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleSummaryPanel, _, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.toggle_summary_panel_visibility();
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleTerminalDrawer, _, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.toggle_terminal_drawer();
                if s.store.terminal_open {
                    s.store.primary_mode = PrimaryMode::Workspace;
                    s.ensure_active_terminal_pty(cx);
                }
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleDevPanel, _, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.dev_mock_mode = true;
                s.store.toggle_right_dock(RightDockTab::DevPanel);
                if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::DevPanel {
                    s.store.primary_mode = PrimaryMode::Workspace;
                    s.store.refresh_db_stats();
                }
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleCommandPalette, _, cx| {
            this.app_state.update(cx, |s, cx| {
                if s.store.command_palette_open {
                    s.store.close_quick_search();
                } else {
                    s.store.open_quick_search();
                }
                cx.notify();
            });
        }))
        .on_action(cx.listener(|this, _: &OpenFolderAction, _, cx| {
            let locale = this.app_state.read(cx).store.active_locale();
            prompt_open_local_folder(&this.app_state, locale, cx);
        }))
        .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
            open_settings(this, window, cx);
        }))
        .on_action(cx.listener(|this, _: &NavigatePageBack, window, cx| {
            let store = &this.app_state.read(cx).store;
            let in_schedule_editor = store.primary_mode == PrimaryMode::Schedules
                && store.schedule_page == SchedulePage::Editor;
            let from_settings_search = store.primary_mode == PrimaryMode::Settings
                && this.settings_search_input.read(cx).focus_handle(cx).is_focused(window);
            let resume_composer = this.app_state.update(cx, |s, cx| {
                if in_schedule_editor {
                    // Follow the editor's visible Back button (either Workspace or Schedules list).
                    s.store.close_schedule_editor();
                    cx.notify();
                } else if s.store.navigate_page_back().is_some() {
                    cx.notify();
                    let store = &s.store;
                    return from_settings_search
                        && store.primary_mode == PrimaryMode::Workspace
                        && !store.model_picker_open
                        && super::expanded_workspace_dock(store, store.file_preview_expansion()).is_none();
                }
                false
            });
            if in_schedule_editor {
                // The editor's focused control disappears; keep Back reachable on the list.
                this.focus_handle.focus(window, cx);
            } else if resume_composer {
                // Keyboard Back removed the focused search field; resume typing in the restored chat.
                this.composer_input.update(cx, |input, cx| input.focus(window, cx));
            }
        }))
        .on_action(cx.listener(|this, _: &FindInView, window, cx| {
            trigger_find_in_view(this, window, cx);
        }))
        .on_action(cx.listener(|this, _: &NewThread, window, cx| {
            this.app_state.update(cx, |s, cx| {
                s.store.primary_mode = PrimaryMode::Workspace;
                let project = s.store.sidebar_project_filter.clone();
                s.store.create_thread(project, None);
                s.probe_acp_models_for_backend(
                    s.store.active_agent_backend,
                    false,
                    cx,
                );
                cx.notify();
            });
            this.composer_input
                .update(cx, |input, cx| input.focus(window, cx));
        }))
        .on_action(cx.listener(|this, _: &CycleWorkModeAction, _, cx| {
            if this.app_state.read(cx).store.command_palette_open {
                // Let GPUI Kit's modal scope handle reverse Tab instead.
                cx.propagate();
                return;
            }
            this.app_state.update(cx, |s, cx| {
                s.store.cycle_work_mode();
                cx.notify();
            });
        }))
        .on_action(cx.listener(move |this, _: &CloseOverlays, window, cx| {
            if this.speech_state.read(cx).status().is_active() {
                this.speech_state.update(cx, gpui_kit::component::speech::SpeechState::cancel);
                return;
            }
            if this.app_state.read(cx).store.active_context_menu.is_some() {
                crate::ui::context_menu::dismiss_context_menu(&this.app_state, window, cx);
                return;
            }
            // Layered dismissal inside Feedback Modal: lightbox -> `+` menu -> modal itself.
            {
                let (fb_open, fb_menu, has_preview) = {
                    let s = &this.app_state.read(cx).store;
                    (
                        s.feedback_modal.open,
                        s.feedback_modal.add_menu_open,
                        s.attachment_preview.is_some(),
                    )
                };
                if fb_open {
                    if has_preview {
                        this.app_state.update(cx, |s, cx| {
                            s.store.attachment_preview = None;
                            cx.notify();
                        });
                        return;
                    }
                    if fb_menu {
                        this.app_state.update(cx, |s, cx| {
                            s.store.feedback_modal.add_menu_open = false;
                            cx.notify();
                        });
                        return;
                    }
                }
            }
            {
                let (sk_modal, mcp_modal) = {
                    let s = &this.app_state.read(cx).store;
                    (
                        s.capabilities_ui.skill_add_modal.is_some(),
                        s.capabilities_ui.mcp_add_modal.is_some(),
                    )
                };
                if sk_modal || mcp_modal {
                    this.app_state.update(cx, |s, cx| {
                        s.store.capabilities_ui.skill_add_modal = None;
                        s.store.capabilities_ui.mcp_add_modal = None;
                        cx.notify();
                    });
                    return;
                }
            }
            let (was_ctx_open, composer_attachment_open, had_overlay) = {
                let store = &this.app_state.read(cx).store;
                let had = store.command_palette_open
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
                    || store.speech_popover_open
                    || store.add_provider_open
                    || store.editing_provider_id.is_some()
                    || store.credential_scan_modal_open
                    || store.delete_confirm_modal.is_some()
                    || store.assets.pending_large_import.is_some()
                    || store.assets.editor_modal.is_some()
                    || store.assets.import_wizard.is_some()
                    || store.attachment_preview.is_some()
                    || store.modules_popup_target.is_some()
                    || store.modules_active_popover.is_some()
                    || store.room_member_modal.is_some()
                    || store.pending_agent_switch.is_some()
                    || store.pending_undo_confirm.is_some()
                    || store.composer_popup.is_some()
                    || (!store.runtime_consistency_repairing
                        && is_runtime_consistency_modal_open(store));
                (
                    store.context_popover_open,
                    store.attachment_preview.as_ref().is_some_and(|target| {
                        target.removable_composer_chip_id.is_some()
                    }),
                    had,
                )
            };
            if !had_overlay {
                let thread_search_open = {
                    let store = &this.app_state.read(cx).store;
                    store.primary_mode == PrimaryMode::Workspace && store.thread_search.open
                };
                if thread_search_open {
                    dismiss_thread_search_and_restore_focus(this, window, cx);
                    return;
                }
                if this.app_state.read(cx).store.active_child().is_some()
                    || this
                        .app_state
                        .read(cx)
                        .store
                        .active_room_inspector()
                        .is_some()
                {
                    this.app_state.update(cx, |s, cx| {
                        if s.store.child_review_expanded {
                            s.store.child_review_expanded = false;
                        } else {
                            s.store.right_dock_open = false;
                        }
                        cx.notify();
                    });
                    return;
                }
                let fact_cloud_drawer_open = {
                    let store = &this.app_state.read(cx).store;
                    let showing_fact_cloud = store.primary_mode == PrimaryMode::FactCloud
                        || (store.primary_mode == PrimaryMode::Workspace
                            && store.right_dock_open
                            && store.right_dock_tab == RightDockTab::FactCloud);
                    showing_fact_cloud
                        && (store.fact_cloud.selected_fact_id.is_some()
                            || store.fact_cloud.selected_detail.is_some())
                };
                if fact_cloud_drawer_open {
                    this.app_state.update(cx, |s, cx| {
                        s.store.select_fact_cloud_fact(None);
                        cx.notify();
                    });
                    return;
                }
                // Return from the foreground preview before changing sidebar selection.
                if dock_review_expanded {
                    this.app_state.update(cx, |s, cx| {
                        s.store.set_file_preview_expanded(false);
                        s.store.diff_review_expanded = false;
                        s.store.blackboard_expanded = false;
                        s.store.fact_cloud_expanded = false;
                        s.store.child_review_expanded = false;
                        s.store.research_expanded = false;
                        s.store.web_expanded = false;
                        cx.notify();
                    });
                    return;
                }
                let cleared_sidebar = this.app_state.update(cx, |s, cx| {
                    let cleared = s.store.sidebar_selection.clear_range();
                    if cleared {
                        cx.notify();
                    }
                    cleared
                });
                if cleared_sidebar {
                    return;
                }
                if this.app_state.read(cx).store.primary_mode == PrimaryMode::CallTrace {
                    let (disp_open, search_open) = this
                        .app_state
                        .read(cx)
                        .store
                        .trace_inspector
                        .as_ref()
                        .map(|t| (t.display_popover_open, t.search_open))
                        .unwrap_or((false, false));
                    if disp_open {
                        this.app_state.update(cx, |s, cx| {
                            s.store.toggle_call_trace_display_popover();
                            cx.notify();
                        });
                        return;
                    }
                    if search_open {
                        this.app_state.update(cx, |s, cx| {
                            s.store.close_call_trace_search(false);
                            cx.notify();
                        });
                        return;
                    }
                    this.app_state.update(cx, |s, cx| {
                        s.store.close_call_trace();
                        cx.notify();
                    });
                    return;
                }
                if this.app_state.read(cx).store.primary_mode == PrimaryMode::Assets {
                    let handled = this.app_state.update(cx, |s, cx| {
                        if s.store.assets.creating_asset_open {
                            s.store.assets.creating_asset_open = false;
                            cx.notify();
                            true
                        } else if s.store.assets.link_draft_open {
                            s.store.assets.link_draft_open = false;
                            s.store.assets.link_draft_src_id = None;
                            cx.notify();
                            true
                        } else if s.store.assets.editing_asset_id.is_some() {
                            s.store.cancel_editing_asset();
                            cx.notify();
                            true
                        } else if s.store.assets.graph_selected_link_id.is_some() {
                            s.store.assets.graph_selected_link_id = None;
                            cx.notify();
                            true
                        } else if !s.store.assets.selected_asset_ids.is_empty()
                            || s.store.assets.multi_select_mode
                        {
                            s.store.clear_asset_multi_selection();
                            s.store.assets.multi_select_mode = false;
                            cx.notify();
                            true
                        } else if s.store.assets.selected_asset_id.is_some() {
                            s.store.select_asset(None);
                            cx.notify();
                            true
                        } else if s.store.assets.path_source_id.is_some() {
                            s.store.set_assets_path_source(None);
                            cx.notify();
                            true
                        } else if s.store.assets.focus_root_id.is_some() {
                            s.store.clear_assets_focus_root();
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    });
                    if handled {
                        return;
                    }
                }
                let cleared_transient = this.app_state.update(cx, |s, cx| {
                    if s.store.summary_expand.mission_steer_unit_id.take().is_some() {
                        cx.notify();
                        return true;
                    }
                    if s.store.primary_mode == PrimaryMode::Schedules
                        && s.store.schedule_page == crate::state::app_state::SchedulePage::Editor
                    {
                        s.store.close_schedule_editor();
                        cx.notify();
                        return true;
                    }
                    if s.store.primary_mode == PrimaryMode::Workspace
                        && let Some(tid) = s.store.active_thread_id.clone()
                        && s.store.schedule_guided_threads.remove(&tid)
                    {
                        cx.notify();
                        return true;
                    }
                    false
                });
                if cleared_transient {
                    return;
                }
                cx.propagate();
                return;
            }
            this.app_state.update(cx, |s, cx| {
                s.store.command_palette_open = false;
                s.store.git_modal_open = false;
                s.store.remote_ssh_modal.open = false;
                s.store.remote_access_modal_open = false;
                s.store.new_project_modal.open = false;
                s.store.new_project_modal.error = None;
                s.store.close_feedback_modal();
                s.store.summary_expand.narrow_overlay_expanded = false;
                s.store.summary_expand.quick_add_target = None;
                s.store.onboarding_open = false;
                s.store.model_picker_open = false;
                s.store.branch_switcher_open = false;
                s.store.branch_create_mode = false;
                s.store.branch_switcher_query.clear();
                s.store.project_switcher_open = false;
                s.store.env_switcher_open = false;
                s.store.env_ssh_submenu_open = false;
                s.store.ui_font_picker_target = None;
                s.store.ui_font_picker_focus_index = None;
                s.store.context_popover_open = false;
                s.store.speech_popover_open = false;
                s.store.add_provider_open = false;
                s.store.editing_provider_id = None;
                s.store.add_provider_error = None;
                s.store.provider_modal_test_result = None;
                s.store.credential_scan_modal_open = false;
                s.store.delete_confirm_modal = None;
                s.store.assets.pending_large_import = None;
                if s.store.assets.editor_modal.is_some() {
                    s.store.close_asset_editor_modal();
                }
                if s.store.assets.import_wizard.is_some() {
                    s.store.close_structured_import_wizard();
                }
                s.store.attachment_preview = None;
                s.store.modules_popup_target = None;
                s.store.modules_active_popover = None;
                s.store.room_member_modal = None;
                s.store.pending_agent_switch = None;
                s.store.pending_undo_confirm = None;
                s.store.dismiss_composer_popup();
                if !s.store.runtime_consistency_repairing
                    && is_runtime_consistency_modal_open(&s.store)
                {
                    s.dismiss_runtime_consistency_banner(cx);
                }
                cx.notify();
            });
            if was_ctx_open || composer_attachment_open {
                this.composer_input.update(cx, |ta, cx| {
                    ta.focus_handle(cx).focus(window, cx);
                });
            } else if window.focused(cx).is_none() {
                this.focus_handle.focus(window, cx);
            }
        }))
        .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if this.app_state.read(cx).store.active_context_menu.is_some() {
                let mods = event.keystroke.modifiers;
                let unmodified = !mods.control && !mods.platform && !mods.alt && !mods.shift;
                match event.keystroke.key.as_str() {
                    "escape" => {
                        crate::ui::context_menu::dismiss_context_menu(&this.app_state, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "up" if unmodified => {
                        crate::ui::context_menu::move_context_menu_selection(
                            &this.app_state,
                            -1,
                            cx,
                        );
                        cx.stop_propagation();
                        return;
                    }
                    "down" if unmodified => {
                        crate::ui::context_menu::move_context_menu_selection(
                            &this.app_state,
                            1,
                            cx,
                        );
                        cx.stop_propagation();
                        return;
                    }
                    "right" if unmodified => {
                        if crate::ui::context_menu::open_selected_context_submenu(
                            &this.app_state,
                            cx,
                        ) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    "left" if unmodified => {
                        if crate::ui::context_menu::close_context_submenu(&this.app_state, cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    "enter" if unmodified => {
                        if crate::ui::context_menu::activate_selected_context_menu_item(
                            &this.app_state,
                            window,
                            cx,
                        ) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    _ => {}
                }
            }
            if this.app_state.read(cx).store.command_palette_open {
                let mods = event.keystroke.modifiers;
                let unmodified = !mods.control && !mods.platform && !mods.alt && !mods.shift;
                let query_focused = this.palette_input.read(cx).focus_handle(cx).is_focused(window);
                // The input method owns navigation over candidates, not the
                // stale results for the last committed query.
                if query_focused
                    && unmodified
                    && matches!(event.keystroke.key.as_str(), "up" | "down" | "enter")
                    && this.palette_input.update(cx, |input, cx| {
                        input.marked_text_range(window, cx).is_some()
                    })
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.app_state.update(cx, |s, cx| {
                            s.store.close_quick_search();
                            cx.notify();
                        });
                        cx.stop_propagation();
                        return;
                    }
                    "up" if unmodified => {
                        move_quick_search_selection(&this.app_state, &this.palette_scroll, -1, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "down" if unmodified => {
                        move_quick_search_selection(&this.app_state, &this.palette_scroll, 1, cx);
                        cx.stop_propagation();
                        return;
                    }
                    "enter" if unmodified && query_focused => {
                        let timeline_scroll_y = f32::from(this.timeline_scroll.offset().y);
                        if activate_selected_quick_search_item(&this.app_state, timeline_scroll_y, cx) {
                            cx.stop_propagation();
                        }
                        return;
                    }
                    _ => {}
                }
            }
            if this.app_state.read(cx).store.pending_undo_confirm.is_some() {
                let mods = event.keystroke.modifiers;
                if event.keystroke.key == "enter"
                    && !mods.control
                    && !mods.platform
                    && !mods.alt
                    && !mods.shift
                {
                    let reverted = this.app_state.update(cx, AppState::confirm_pending_undo);
                    if let Some(rev) = reverted {
                        this.composer_input.update(cx, |inp, cx| {
                            set_textarea_and_focus_end(inp, rev.text, window, cx);
                        });
                    }
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape" {
                    this.app_state.update(cx, |s, cx| {
                        s.store.cancel_pending_undo();
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
                return;
            }
            // Global `Ctrl+F` (Linux/Windows) / `Cmd+F` (macOS) capture so focused `Input` /
            // `Textarea` controls (such as the chat composer or search field itself) cannot
            // swallow the shortcut into their private editor `Search` action.
            {
                let mods = event.keystroke.modifiers;
                let find_shortcut = {
                    #[cfg(target_os = "macos")]
                    {
                        mods.platform
                            && !mods.control
                            && !mods.alt
                            && !mods.shift
                            && event.keystroke.key == "f"
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        mods.control
                            && !mods.platform
                            && !mods.alt
                            && !mods.shift
                            && event.keystroke.key == "f"
                    }
                };
                if find_shortcut {
                    let blocked_by_modal = {
                        let s = &this.app_state.read(cx).store;
                        s.command_palette_open
                            || s.git_modal_open
                            || s.feedback_modal.open
                            || s.onboarding_open
                            || s.remote_ssh_modal.open
                            || s.remote_access_modal_open
                            || s.new_project_modal.open
                            || s.add_provider_open
                            || s.delete_confirm_modal.is_some()
                            || s.room_member_modal.is_some()
                            || s.active_context_menu.is_some()
                            || s.pending_undo_confirm.is_some()
                    };
                    if !blocked_by_modal {
                        trigger_find_in_view(this, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
            }
            let thread_search_open = {
                let s = &this.app_state.read(cx).store;
                s.primary_mode == PrimaryMode::Workspace && s.thread_search.open
            };
            if thread_search_open {
                let mods = event.keystroke.modifiers;
                let unmodified = !mods.control && !mods.platform && !mods.alt && !mods.shift;
                let search_focused = this
                    .thread_search_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window);
                let ime_composing = search_focused
                    && this
                        .thread_search_input
                        .update(cx, |i, cx| i.marked_text_range(window, cx).is_some());
                if !ime_composing {
                    if unmodified && event.keystroke.key == "escape" {
                        dismiss_thread_search_and_restore_focus(this, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                    let step_next = (unmodified && event.keystroke.key == "f3")
                        || (cfg!(target_os = "macos")
                            && mods.platform
                            && !mods.control
                            && !mods.alt
                            && !mods.shift
                            && event.keystroke.key == "g");
                    let step_prev = (mods.shift
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
                        && event.keystroke.key == "f3")
                        || (cfg!(target_os = "macos")
                            && mods.platform
                            && mods.shift
                            && !mods.control
                            && !mods.alt
                            && event.keystroke.key == "g");
                    if step_next || step_prev {
                        let delta = if step_prev { -1 } else { 1 };
                        this.app_state.update(cx, |s, cx| {
                            s.store.step_thread_search(delta);
                            cx.notify();
                        });
                        cx.stop_propagation();
                        return;
                    }
                }
            }
            // Assets Space keyboard shortcuts:
            // - Ctrl/Cmd+V: clipboard ingest (image, file paths, or prefilled create modal)
            // - Ctrl/Cmd+A: select all visible items (Card/List/Table views)
            // - Delete/Backspace: open delete confirmation for 1+ selected item(s)
            let mods = event.keystroke.modifiers;
            let unmodified = !mods.control && !mods.platform && !mods.alt && !mods.shift;
            let (assets_base_eligible, assets_list_eligible) = {
                let store = &this.app_state.read(cx).store;
                let base = store.primary_mode == PrimaryMode::Assets
                    && !store.assets.creating_asset_open
                    && store.assets.editing_asset_id.is_none()
                    && store.assets.editor_modal.is_none()
                    && store.assets.import_wizard.is_none()
                    && !store.assets.link_draft_open
                    && store.delete_confirm_modal.is_none()
                    && store.assets.pending_large_import.is_none()
                    && store.active_context_menu.is_none()
                    && !store.feedback_modal.open
                    && !this
                        .assets_search_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window);
                let list_ok = base
                    && store.assets.view_mode != crate::state::AssetViewMode::Graph;
                (base, list_ok)
            };
            if assets_base_eligible {
                let primary_mod =
                    (mods.control || mods.platform) && !mods.alt && !mods.shift;
                if primary_mod && event.keystroke.key == "v" {
                    crate::ui::workspace_views::trigger_assets_clipboard_paste(
                        &this.app_state,
                        cx,
                    );
                    cx.stop_propagation();
                } else if assets_list_eligible && primary_mod && event.keystroke.key == "a" {
                    this.app_state.update(cx, |s, cx| {
                        s.store.select_all_visible_assets();
                        cx.notify();
                    });
                    cx.stop_propagation();
                } else if assets_list_eligible
                    && unmodified
                    && matches!(event.keystroke.key.as_str(), "delete" | "backspace")
                {
                    let ids: Vec<String> = {
                        let store = &this.app_state.read(cx).store;
                        let sel = store.selected_visible_assets();
                        if !sel.is_empty() {
                            sel.into_iter().map(|r| r.id).collect()
                        } else if let Some(ref single) = store.assets.selected_asset_id {
                            vec![single.clone()]
                        } else {
                            Vec::new()
                        }
                    };
                    if !ids.is_empty() {
                        this.app_state.update(cx, |s, cx| {
                            if let Some(target) = s.store.build_assets_delete_confirm_target(&ids) {
                                s.store.delete_confirm_modal = Some(target);
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                }
            }
        }))
        .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
            let behavior = this.app_state.read(cx).store.config.close_behavior;
            match behavior {
                crate::infra::config::WindowCloseBehavior::HideToBackground => {
                    #[cfg(target_os = "macos")]
                    {
                        cx.hide();
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        this.app_state.update(cx, |s, _| {
                            s.store.flush_all_active_timelines_to_db();
                        });
                        window.remove_window();
                    }
                }
                crate::infra::config::WindowCloseBehavior::Quit => {
                    this.app_state.update(cx, |s, _| {
                        s.store.flush_all_active_timelines_to_db();
                    });
                    window.remove_window();
                    cx.quit();
                }
            }
        }))
        .on_action(|_: &MinimizeWindow, window, _| {
            window.minimize_window();
        })
        .on_action(|_: &ZoomWindow, window, _| {
            window.zoom_window();
        })
}
