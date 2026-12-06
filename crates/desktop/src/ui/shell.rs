use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div, px,
};

use crate::domain::{RightDockTab, ToastLevel};
use crate::state::{AppState, ComposerPopupKind, PendingAgentSwitch, PrimaryMode};
use crate::theme::{T3Palette, apply_t3_theme_resolved, apply_ui_font_size, rem_size_for_ui_font};
use crate::ui::approvals_drawer::render_approvals_drawer;
use crate::ui::brand_icons::{BrandIcon, render_brand_icon};
use crate::ui::chat_header::render_chat_header;
use crate::ui::command_palette::render_command_palette;
use crate::ui::composer::render_composer;
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::git_modal::render_git_modal;
use crate::ui::messages_timeline::{render_empty_hero_header, render_messages_timeline};
use crate::ui::motion;
use crate::ui::provider_modal::{
    render_credential_scan_modal, render_delete_confirm_modal, render_provider_modal,
};
use crate::ui::settings_modal::render_settings_modal;
use crate::ui::sidebar::render_sidebar;
use crate::ui::status_bar::render_status_bar;
use crate::ui::surface_picker::render_surface_picker;
use crate::ui::terminal_drawer::render_terminal_drawer;
use crate::ui::welcome_view::render_welcome_view;
use crate::ui::window_drag::use_unified_top_titlebar;
use crate::ui::workspace_views::{
    WorkspaceViewInputs, render_integrations_view, render_resources_view, render_settings_view,
};

actions!(
    qioqio_desktop,
    [
        ToggleSidebar,
        ToggleDiffPanel,
        ToggleTerminalDrawer,
        ToggleDevPanel,
        ToggleCommandPalette,
        OpenSettings,
        NewThread,
        CycleWorkModeAction,
        CloseOverlays,
        QuitApp,
        HideApp,
        HideOthers,
        ShowAllApps,
        CloseWindow,
        MinimizeWindow,
        ZoomWindow,
    ]
);

pub fn global_key_bindings() -> Vec<KeyBinding> {
    #[cfg(target_os = "macos")]
    let (b, d, j, shift_d, k, comma, n) = (
        "cmd-b",
        "cmd-d",
        "cmd-j",
        "cmd-shift-d",
        "cmd-k",
        "cmd-,",
        "cmd-n",
    );
    #[cfg(not(target_os = "macos"))]
    let (b, d, j, shift_d, k, comma, n) = (
        "ctrl-b",
        "ctrl-d",
        "ctrl-j",
        "ctrl-shift-d",
        "ctrl-k",
        "ctrl-,",
        "ctrl-n",
    );

    let mut bindings = vec![
        KeyBinding::new(b, ToggleSidebar, None),
        KeyBinding::new(d, ToggleDiffPanel, None),
        KeyBinding::new(j, ToggleTerminalDrawer, None),
        KeyBinding::new(shift_d, ToggleDevPanel, None),
        KeyBinding::new(k, ToggleCommandPalette, None),
        KeyBinding::new(comma, OpenSettings, None),
        KeyBinding::new(n, NewThread, None),
        KeyBinding::new("shift-tab", CycleWorkModeAction, None),
        KeyBinding::new("escape", CloseOverlays, None),
    ];

    #[cfg(target_os = "macos")]
    {
        bindings.push(KeyBinding::new("cmd-q", QuitApp, None));
        bindings.push(KeyBinding::new("cmd-h", HideApp, None));
        bindings.push(KeyBinding::new("cmd-alt-h", HideOthers, None));
        bindings.push(KeyBinding::new("cmd-w", CloseWindow, None));
        bindings.push(KeyBinding::new("cmd-m", MinimizeWindow, None));
    }
    #[cfg(not(target_os = "macos"))]
    {
        bindings.push(KeyBinding::new("ctrl-q", QuitApp, None));
        bindings.push(KeyBinding::new("ctrl-w", CloseWindow, None));
    }

    bindings
}

pub fn bind_global_keys(cx: &mut App) {
    cx.bind_keys(global_key_bindings());
}

pub struct DesktopShell {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    terminal_focus: FocusHandle,
    timeline_scroll: ScrollHandle,
    sidebar_search_input: Entity<InputState>,
    composer_input: Entity<TextareaState>,
    terminal_input: Entity<InputState>,
    palette_input: Entity<InputState>,
    commit_input: Entity<InputState>,
    provider_name_input: Entity<InputState>,
    provider_url_input: Entity<InputState>,
    add_provider_key_input: Entity<InputState>,
    provider_key_input: Entity<InputState>,
    oauth_code_input: Entity<InputState>,
    dry_run_model_input: Entity<InputState>,
    remote_ws_url_input: Entity<InputState>,
    remote_ws_token_input: Entity<InputState>,
    blackboard_note_input: Entity<InputState>,
    model_search_input: Entity<InputState>,
    file_tree_search_input: Entity<InputState>,
    diff_filter_input: Entity<InputState>,
    last_applied_dark: Option<bool>,
    last_applied_font_size: Option<f32>,
    _subscriptions: Vec<Subscription>,
}

impl DesktopShell {
    /// Returns the current text inside the workspace composer input (useful for UI automation tests).
    #[must_use]
    pub fn composer_value(&self, cx: &App) -> String {
        self.composer_input.read(cx).value().to_string()
    }

    /// Returns a handle to the workspace composer `TextareaState` (useful for headless UI tests).
    #[must_use]
    pub fn composer_input(&self) -> Entity<TextareaState> {
        self.composer_input.clone()
    }

    pub fn new(
        app_state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let terminal_focus = cx.focus_handle();

        let initial_locale = app_state.read(cx).store.active_locale();
        let sidebar_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::i18n::t(initial_locale, crate::i18n::UiText::SidebarSearchPlaceholder))
        });
        let composer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 7)
                .placeholder(crate::i18n::t(initial_locale, crate::i18n::UiText::ComposerPlaceholder))
        });
        let terminal_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Run shell command (git status, cargo check, ls, clear)...")
        });
        let palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search threads, actions, or paste Git URL...")
        });
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("feat(desktop): add T3 Code GPUI workspace")
        });
        let provider_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Anthropic"));
        let provider_url_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("https://api.anthropic.com"));
        let add_provider_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("API key (stored in OS Keychain; optional for Ollama)")
        });
        let provider_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Paste API key (stored in OS Keychain)")
        });
        let oauth_code_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste callback URL (http://localhost:1455/...) or code#state")
        });
        let dry_run_model_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("api.anthropic.com"));
        let remote_ws_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("ws://127.0.0.1:9090 or wss://host/ws")
        });
        let remote_ws_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Session token (memory-only)")
        });
        let blackboard_note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("key=value (append Blackboard note)")
        });
        let model_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search models..."));
        let file_tree_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter files or content…"));
        let diff_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter changed files…"));

        let mut subs = Vec::new();

        subs.push(cx.observe(&app_state, |_, _, cx| {
            cx.notify();
        }));

        let st_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &sidebar_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_search.update(cx, |s, cx| {
                        s.store.sidebar_search = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_ft_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &file_tree_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_ft_search.update(cx, |s, cx| {
                        s.store.file_tree_search = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_diff_filter = app_state.clone();
        subs.push(cx.subscribe_in(
            &diff_filter_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_diff_filter.update(cx, |s, cx| {
                        s.store.diff_filter = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_cmp = app_state.clone();
        subs.push(cx.subscribe_in(
            &composer_input,
            window,
            move |_, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let val = input.read(cx).value().to_string();
                    let last_token = val.split_whitespace().last().unwrap_or("");
                    let (popup, query) = if let Some(q) = last_token.strip_prefix('@') {
                        (Some(ComposerPopupKind::MentionFile), q.to_string())
                    } else if let Some(q) = last_token.strip_prefix('$') {
                        (Some(ComposerPopupKind::Skill), q.to_string())
                    } else if val.starts_with('/') && !val.contains(' ') {
                        (
                            Some(ComposerPopupKind::SlashCommand),
                            val.trim_start_matches('/').to_string(),
                        )
                    } else if let Some(q) = last_token.strip_prefix('#') {
                        (Some(ComposerPopupKind::PullRequest), q.to_string())
                    } else {
                        (None, String::new())
                    };
                    st_cmp.update(cx, |s, cx| {
                        let changed = s.store.composer_popup != popup
                            || s.store.composer_popup_query != query;
                        s.store.composer_popup = popup;
                        s.store.composer_popup_query = query;
                        if popup == Some(ComposerPopupKind::MentionFile)
                            && s.store.workspace_files.is_empty()
                        {
                            s.refresh_live_git_diff(cx);
                        }
                        if popup == Some(ComposerPopupKind::Skill)
                            && s.store.local_skills.is_empty()
                        {
                            s.store.refresh_local_skills();
                        }
                        if changed {
                            cx.notify();
                        }
                    });
                }
                InputEvent::PressEnter { shift: false, .. } => {
                    let raw = input.read(cx).value().to_string();
                    if raw.trim().is_empty() {
                        return;
                    }
                    input.update(cx, |i, cx| i.set_value("", window, cx));
                    st_cmp.update(cx, |s, cx| {
                        s.store.composer_popup = None;
                        s.store.composer_popup_query.clear();
                        s.submit_prompt_and_stream(raw, cx);
                    });
                }
                _ => {}
            },
        ));

        let st_term = app_state.clone();
        subs.push(cx.subscribe_in(
            &terminal_input,
            window,
            move |_, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let cmd = input.read(cx).value().to_string();
                    input.update(cx, |i, cx| i.set_value("", window, cx));
                    st_term.update(cx, |s, cx| {
                        s.run_terminal_command_live(cmd, cx);
                    });
                }
            },
        ));

        let st_pal = app_state.clone();
        subs.push(cx.subscribe_in(
            &palette_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_pal.update(cx, |s, cx| {
                        s.store.command_palette_query = q;
                        cx.notify();
                    });
                }
            },
        ));

        let st_mdl_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &model_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_mdl_search.update(cx, |s, cx| {
                        s.store.model_picker_query = q;
                        cx.notify();
                    });
                }
            },
        ));

        app_state.update(cx, |s, cx| {
            s.refresh_live_git_diff(cx);
            s.refresh_env_self_check(cx);
            if s.store.terminal_open {
                s.ensure_active_terminal_pty(cx);
            }
        });

        Self {
            app_state,
            focus_handle,
            terminal_focus,
            timeline_scroll: ScrollHandle::new(),
            sidebar_search_input,
            composer_input,
            terminal_input,
            palette_input,
            commit_input,
            provider_name_input,
            provider_url_input,
            add_provider_key_input,
            provider_key_input,
            oauth_code_input,
            dry_run_model_input,
            remote_ws_url_input,
            remote_ws_token_input,
            blackboard_note_input,
            model_search_input,
            file_tree_search_input,
            diff_filter_input,
            last_applied_dark: None,
            last_applied_font_size: None,
            _subscriptions: subs,
        }
    }
}

impl Focusable for DesktopShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DesktopShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let system_is_dark = matches!(
            window.appearance(),
            gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
        );
        let resolved_dark = self
            .app_state
            .read(cx)
            .store
            .config
            .theme_mode
            .resolve_dark(system_is_dark);
        let font_size_ui = self.app_state.read(cx).store.config.clamped_ui_font_size();
        let theme_changed = self.last_applied_dark != Some(resolved_dark);
        if theme_changed {
            self.last_applied_dark = Some(resolved_dark);
            apply_t3_theme_resolved(resolved_dark, cx);
        }
        if theme_changed || self.last_applied_font_size != Some(font_size_ui) {
            self.last_applied_font_size = Some(font_size_ui);
            apply_ui_font_size(font_size_ui, cx);
            window.set_rem_size(rem_size_for_ui_font(font_size_ui));
        }
        let store = &self.app_state.read(cx).store;
        let palette = T3Palette::for_resolved_dark(resolved_dark).with_font_size(font_size_ui);
        let primary_mode = store.primary_mode;
        let sidebar_open = store.sidebar_open;
        let terminal_open = store.terminal_open;
        let right_dock_open = store.right_dock_open;
        let right_dock_tab = store.right_dock_tab;
        let show_dev_tools = store.dev_mock_mode
            || store.config.show_developer_tools
            || right_dock_tab == RightDockTab::DevPanel;
        let approvals_drawer_open = store.approvals_drawer_open;
        let command_palette_open = store.command_palette_open;
        let settings_open = store.settings_open;
        let git_modal_open = store.git_modal_open;
        let onboarding_open = store.onboarding_open;
        let add_provider_open = store.add_provider_open;
        let credential_scan_modal_open = store.credential_scan_modal_open;
        let delete_confirm_modal = store.delete_confirm_modal.clone();
        let pending_agent_switch = store.pending_agent_switch.clone();
        let is_empty_thread = store.active_timeline().is_empty();
        let toasts = store.toasts.clone();

        let st_dock_files = self.app_state.clone();
        let st_dock_diff = self.app_state.clone();
        let st_dock_tree = self.app_state.clone();
        let st_dock_dev = self.app_state.clone();
        let st_dock_close = self.app_state.clone();

        let radii = window_corner_radii(window, cx);

        let right_dock = v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.bg_sidebar)
            .border_l_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .h(px(38.0))
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .bg(palette.bg_sidebar)
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("dock-tab-files")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::FolderOpen))
                                    .label("Files")
                                    .when(right_dock_tab == RightDockTab::Files, |b| {
                                        b.bg(palette.bg_row_active)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_dock_files.update(cx, |s, cx| {
                                            s.store.right_dock_tab = RightDockTab::Files;
                                            s.refresh_live_git_diff(cx);
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("dock-tab-diff")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::Diff))
                                    .label("Diff")
                                    .when(right_dock_tab == RightDockTab::Diff, |b| {
                                        b.bg(palette.bg_row_active)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_dock_diff.update(cx, |s, cx| {
                                            s.store.right_dock_tab = RightDockTab::Diff;
                                            s.refresh_live_git_diff(cx);
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("dock-tab-tree")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(LucideIcon::GitBranch))
                                    .label("Tree")
                                    .when(right_dock_tab == RightDockTab::SessionTree, |b| {
                                        b.bg(palette.bg_row_active)
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_dock_tree.update(cx, |s, cx| {
                                            s.store.right_dock_tab = RightDockTab::SessionTree;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .when(show_dev_tools, |row| {
                                row.child(
                                    Button::new("dock-tab-dev")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(LucideIcon::Bug))
                                        .label("Dev")
                                        .when(right_dock_tab == RightDockTab::DevPanel, |b| {
                                            b.bg(palette.warning_soft)
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_dock_dev.update(cx, |s, cx| {
                                                s.store.right_dock_tab = RightDockTab::DevPanel;
                                                s.store.refresh_db_stats();
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        Button::new("dock-close")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(LucideIcon::X))
                            .on_click(move |_, _, cx| {
                                st_dock_close.update(cx, |s, cx| {
                                    s.store.right_dock_open = false;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(motion::animate_drawer_right(
                        match right_dock_tab {
                            RightDockTab::SurfacePicker => {
                                render_surface_picker(&self.app_state, &palette, window, cx)
                                    .into_any_element()
                            }
                            RightDockTab::Files => render_file_tree_panel(
                                &self.app_state,
                                &self.file_tree_search_input,
                                &self.composer_input,
                                &palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::Diff => render_diff_panel(
                                &self.app_state,
                                &self.diff_filter_input,
                                &palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::SessionTree => render_session_tree_panel(
                                &self.app_state,
                                &self.blackboard_note_input,
                                &palette,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::DevPanel => {
                                render_dev_panel(&self.app_state, &palette, window, cx)
                                    .into_any_element()
                            }
                        },
                        ElementId::Name(format!("anim-dock-{right_dock_tab:?}").into()),
                    )),
            );

        let chat_pane = if is_empty_thread {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .justify_center()
                .overflow_hidden()
                .child(render_empty_hero_header(&self.app_state, &palette, cx))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.model_search_input,
                    &palette,
                    window,
                    cx,
                ))
        } else {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .overflow_hidden()
                .child(render_messages_timeline(
                    &self.app_state,
                    &self.composer_input,
                    &self.timeline_scroll,
                    &palette,
                    window,
                    cx,
                ))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.model_search_input,
                    &palette,
                    window,
                    cx,
                ))
        };

        let workspace_center: gpui_kit::AnyElement = if terminal_open {
            v_resizable("ws-chat-terminal-split")
                .child(resizable_panel().child(chat_pane))
                .child(
                    resizable_panel()
                        .size(px(230.0))
                        .size_range(px(140.0)..px(460.0))
                        .child(
                            v_flex()
                                .size_full()
                                .min_h_0()
                                .overflow_hidden()
                                .child(render_terminal_drawer(
                                    &self.app_state,
                                    &self.terminal_input,
                                    &self.terminal_focus,
                                    &palette,
                                    window,
                                    cx,
                                )),
                        ),
                )
                .into_any_element()
        } else {
            chat_pane.into_any_element()
        };

        let primary_surface: gpui_kit::AnyElement = match primary_mode {
            PrimaryMode::Workspace if right_dock_open && !approvals_drawer_open => {
                h_resizable("ws-chat-dock-split")
                    .child(
                        resizable_panel().child(
                            v_flex()
                                .size_full()
                                .min_w_0()
                                .min_h_0()
                                .overflow_hidden()
                                .child(workspace_center),
                        ),
                    )
                    .child(
                        resizable_panel()
                            .size(px(410.0))
                            .size_range(px(300.0)..px(680.0))
                            .child(right_dock),
                    )
                    .into_any_element()
            }
            PrimaryMode::Workspace => v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(workspace_center)
                .into_any_element(),
            PrimaryMode::Resources => render_resources_view(
                &self.app_state,
                WorkspaceViewInputs {
                    provider_name: &self.provider_name_input,
                    provider_url: &self.provider_url_input,
                    add_provider_key: &self.add_provider_key_input,
                    provider_key: &self.provider_key_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                },
                &palette,
                window,
                cx,
            )
            .into_any_element(),
            PrimaryMode::Integrations => {
                render_integrations_view(&self.app_state, &palette, cx).into_any_element()
            }
            PrimaryMode::Settings => render_settings_view(
                &self.app_state,
                WorkspaceViewInputs {
                    provider_name: &self.provider_name_input,
                    provider_url: &self.provider_url_input,
                    add_provider_key: &self.add_provider_key_input,
                    provider_key: &self.provider_key_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                },
                &palette,
                system_is_dark,
                cx,
            )
            .into_any_element(),
        };

        let unified_top = use_unified_top_titlebar();

        let right_main_column = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .when(!unified_top, |col| {
                col.child(render_chat_header(&self.app_state, &palette, window, cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_stretch()
                    .overflow_hidden()
                    .child(motion::animate_page_enter(
                        primary_surface,
                        ElementId::Name(format!("anim-page-{primary_mode:?}").into()),
                    ))
                    // Global Non-Blocking Approvals Drawer (available from any primary surface)
                    .when(approvals_drawer_open, |row| {
                        row.child(motion::animate_drawer_right(
                            render_approvals_drawer(&self.app_state, &palette, window, cx),
                            "anim-approvals-drawer",
                        ))
                    }),
            );

        let main_body: gpui_kit::AnyElement =
            if primary_mode == PrimaryMode::Workspace && sidebar_open {
                h_resizable("ws-sidebar-main-split")
                    .child(
                        resizable_panel()
                            .size(px(252.0))
                            .size_range(px(210.0)..px(380.0))
                            .child(
                                v_flex()
                                    .size_full()
                                    .min_h_0()
                                    .overflow_hidden()
                                    .child(render_sidebar(
                                        &self.app_state,
                                        &self.sidebar_search_input,
                                        &palette,
                                        window,
                                        cx,
                                    )),
                            ),
                    )
                    .child(resizable_panel().child(right_main_column))
                    .into_any_element()
            } else {
                right_main_column.into_any_element()
            };

        let scroll_debug = std::env::var("QIOQIO_DESKTOP_SCROLL_DEBUG")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        let dbg_tl_scroll = self.timeline_scroll.clone();
        let dbg_tl_click = self.timeline_scroll.clone();

        let workspace_row = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_stretch()
            .overflow_hidden()
            // Unified Orca Shell: single 252px sidebar + workspace/mode body (48px Rail retired)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(main_body),
            );

        // Unified shell root:
        // - macOS (`unified_top`): single full-width 48px TitleBar above Rail + Sidebar (clear of traffic lights).
        // - Linux/Windows: full-height draggable Rail + Sidebar top 48px flush alongside the TitleBar.
        v_flex()
            .size_full()
            .items_stretch()
            .overflow_hidden()
            .relative()
            .when(scroll_debug, |this| {
                this.on_scroll(move |ev, _, _| {
                    tracing::info!(
                        pos = ?ev.position,
                        delta = ?ev.delta,
                        source = ?ev.source,
                        tl_bounds = ?dbg_tl_scroll.bounds(),
                        tl_max = ?dbg_tl_scroll.max_offset(),
                        tl_off = ?dbg_tl_scroll.offset(),
                        "scroll_debug: root ScrollEvent"
                    );
                })
                .on_mouse_down(gpui_kit::MouseButton::Left, move |ev, _, _| {
                    tracing::info!(
                        pos = ?ev.position,
                        tl_bounds = ?dbg_tl_click.bounds(),
                        tl_max = ?dbg_tl_click.max_offset(),
                        tl_off = ?dbg_tl_click.offset(),
                        "scroll_debug: root LeftClick"
                    );
                })
            })
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .bg(palette.bg_canvas)
            .text_color(palette.text_primary)
            .track_focus(&self.focus_handle)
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
                        s.refresh_live_git_diff(cx);
                    }
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminalDrawer, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.terminal_open = !s.store.terminal_open;
                    if s.store.terminal_open {
                        s.ensure_active_terminal_pty(cx);
                    }
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleDevPanel, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.dev_mock_mode = true;
                    s.store.toggle_right_dock(RightDockTab::DevPanel);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleCommandPalette, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.command_palette_open = !s.store.command_palette_open;
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.primary_mode = PrimaryMode::Settings;
                    s.store.settings_open = false;
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &NewThread, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.primary_mode = PrimaryMode::Workspace;
                    s.store.create_thread(None, None);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &CycleWorkModeAction, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.cycle_work_mode();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &CloseOverlays, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    s.store.command_palette_open = false;
                    s.store.settings_open = false;
                    s.store.approvals_drawer_open = false;
                    s.store.git_modal_open = false;
                    s.store.onboarding_open = false;
                    s.store.model_picker_open = false;
                    s.store.add_provider_open = false;
                    s.store.editing_provider_id = None;
                    s.store.credential_scan_modal_open = false;
                    s.store.delete_confirm_modal = None;
                    s.store.pending_agent_switch = None;
                    s.store.composer_popup = None;
                    cx.notify();
                });
            }))
            .on_action(|_: &CloseWindow, window, _| {
                window.remove_window();
            })
            .on_action(|_: &MinimizeWindow, window, _| {
                window.minimize_window();
            })
            .on_action(|_: &ZoomWindow, window, _| {
                window.zoom_window();
            })
            .when(unified_top, |this| {
                this.child(render_chat_header(&self.app_state, &palette, window, cx))
            })
            .child(workspace_row)
            .child(render_status_bar(&self.app_state, &palette, window, cx))
            // Floating Modal Overlays
            .when(command_palette_open, |this| {
                this.child(render_command_palette(
                    &self.app_state,
                    &self.palette_input,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when(settings_open, |this| {
                this.child(render_settings_modal(&self.app_state, &palette, window, cx))
            })
            .when_some(pending_agent_switch, |this, pending| {
                this.child(render_agent_switch_modal(
                    &self.app_state,
                    &pending,
                    &palette,
                ))
            })
            .when(git_modal_open, |this| {
                this.child(render_git_modal(
                    &self.app_state,
                    &self.commit_input,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when(onboarding_open, |this| {
                this.child(render_welcome_view(&self.app_state, &palette, window, cx))
            })
            .when(add_provider_open, |this| {
                this.child(render_provider_modal(
                    &self.app_state,
                    &self.provider_name_input,
                    &self.provider_url_input,
                    &self.add_provider_key_input,
                    &self.oauth_code_input,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when(credential_scan_modal_open, |this| {
                this.child(render_credential_scan_modal(
                    &self.app_state,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when_some(delete_confirm_modal, |this, target| {
                this.child(render_delete_confirm_modal(
                    &self.app_state,
                    &target,
                    &palette,
                    cx,
                ))
            })
            // Floating Bottom-Right Toast Stack (above 28px StatusBar)
            .when(!toasts.is_empty(), |this| {
                this.child(
                    v_flex()
                        .absolute()
                        .bottom_9()
                        .right_4()
                        .w(px(320.0))
                        .gap_2()
                        .children(toasts.into_iter().map(|toast| {
                            let border = match toast.level {
                                ToastLevel::Info => palette.border_focus,
                                ToastLevel::Success => palette.success,
                                ToastLevel::Warning => palette.warning,
                                ToastLevel::Error => palette.danger,
                            };
                            let tid = toast.id.clone();
                            let tid_anim = toast.id.clone();
                            let st_rm = self.app_state.clone();
                            motion::animate_toast_enter(
                                h_flex()
                                    .id(ElementId::Name(format!("toast-{}", toast.id).into()))
                                    .p_2p5()
                                    .gap_2()
                                    .items_start()
                                    .justify_between()
                                    .rounded_xl()
                                    .bg(palette.bg_surface_elevated)
                                    .border_1()
                                    .border_color(border)
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(palette.text_primary)
                                                    .truncate()
                                                    .child(toast.title),
                                            )
                                            .when_some(toast.detail, |inner, detail| {
                                                inner.child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(palette.text_muted)
                                                        .truncate()
                                                        .child(detail),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(ElementId::Name(format!("toast-x-{}", toast.id).into()))
                                            .cursor_pointer()
                                            .on_click(move |_, _, cx| {
                                                let id = tid.clone();
                                                st_rm.update(cx, |s, cx| {
                                                    s.store.dismiss_toast(&id);
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                Icon::new(LucideIcon::X)
                                                    .size(palette.icon(12.0))
                                                    .text_color(palette.text_muted),
                                            ),
                                    ),
                                ElementId::Name(format!("anim-toast-{tid_anim}").into()),
                            )
                        })),
                )
            })
    }
}

fn render_session_tree_panel(
    app_state: &Entity<AppState>,
    blackboard_note_input: &Entity<InputState>,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let events = store.active_thread_session_events();
    let bb_entries = store.active_blackboard_entries();
    let is_worktree = store
        .active_thread()
        .is_some_and(|t| t.workspace_strategy.is_worktree());
    let thread_title = store
        .active_thread()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| "No active thread".to_owned());
    let strategy_label = store
        .active_thread()
        .map(|t| t.workspace_strategy.short_badge())
        .unwrap_or_else(|| "Local".to_owned());
    let workdir_label = store
        .active_workdir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "No local project attached".to_owned());
    let session_dir_label = store
        .active_thread_session_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "—".to_owned());
    let st_refresh = app_state.clone();
    let st_wt_merge = app_state.clone();
    let st_wt_clean = app_state.clone();
    let st_bb_add = app_state.clone();
    let bb_in = blackboard_note_input.clone();
    let bb_in_submit = blackboard_note_input.clone();

    v_flex()
        .size_full()
        .min_h_0()
        .overflow_y_scrollbar()
        .id("dock-session-tree-scroll")
        .p_3p5()
        .gap_4()
        // Active thread & worktree context summary
        .child(
            v_flex()
                .gap_1()
                .pb_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(palette.fs(12.5))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(thread_title),
                        )
                        .child(
                            Button::new("tree-panel-refresh")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(LucideIcon::RefreshCw))
                                .tooltip("Reload events.jsonl and blackboard.jsonl")
                                .on_click(move |_, _, cx| {
                                    st_refresh.update(cx, |_, cx| {
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(format!("{strategy_label} · {workdir_label}")),
                )
                .child(
                    div()
                        .text_size(palette.fs(10.5))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(format!("Session: {session_dir_label}")),
                )
                .when(is_worktree, |col| {
                    col.child(
                        h_flex()
                            .pt_1p5()
                            .gap_1p5()
                            .child(
                                Button::new("tree-wt-merge")
                                    .outline()
                                    .xsmall()
                                    .label("Merge → Base")
                                    .on_click(move |_, _, cx| {
                                        st_wt_merge.update(cx, |s, cx| {
                                            s.merge_active_worktree_live(cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new("tree-wt-clean")
                                    .ghost()
                                    .xsmall()
                                    .label("Clean Worktree")
                                    .on_click(move |_, _, cx| {
                                        st_wt_clean.update(cx, |s, cx| {
                                            s.remove_active_worktree_live(cx);
                                        });
                                    }),
                            ),
                    )
                }),
        )
        // Event Tree (events.jsonl) with Rewind
        .child(
            v_flex()
                .gap_1p5()
                .pb_3()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!("Event Tree ({})", events.len())),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child("events.jsonl"),
                        ),
                )
                .when(events.is_empty(), |col| {
                    col.child(
                        div()
                            .py_2()
                            .text_size(palette.fs(11.5))
                            .text_color(palette.text_muted)
                            .child("No persisted Harness events yet. Send a turn in this thread to populate the event tree and enable Rewind."),
                    )
                })
                .children(events.into_iter().rev().take(24).map(|ev| {
                    let eid = ev.event_id.clone();
                    let short_id: String = ev.event_id.chars().take(8).collect();
                    let indent_px = (ev.depth.min(4) as f32) * 10.0;
                    let is_head = ev.is_head;
                    let st_rw = app_state.clone();
                    h_flex()
                        .ml(px(indent_px))
                        .py_1p5()
                        .px_2()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(if is_head {
                            palette.border_focus
                        } else {
                            palette.border_subtle
                        })
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(palette.bg_surface_elevated)
                                                .text_size(palette.fs(10.0))
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.accent)
                                                .child(ev.kind),
                                        )
                                        .when(is_head, |row| {
                                            row.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.0))
                                                    .rounded_sm()
                                                    .bg(palette.accent)
                                                    .text_size(palette.fs(9.5))
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(gpui_kit::rgb(0xffffff))
                                                    .child("HEAD"),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(palette.fs(10.0))
                                                .text_color(palette.text_muted)
                                                .child(short_id),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary)
                                        .truncate()
                                        .child(ev.preview),
                                ),
                        )
                        .child(
                            Button::new(ElementId::Name(
                                format!("dock-ev-rw-{}", ev.event_id).into(),
                            ))
                            .ghost()
                            .xsmall()
                            .label(if is_head { "Active" } else { "Rewind" })
                            .on_click(move |_, _, cx| {
                                let target = eid.clone();
                                st_rw.update(cx, |s, cx| {
                                    s.store.rewind_active_thread_to_event(&target);
                                    cx.notify();
                                });
                            }),
                        )
                })),
        )
        // Shared BlackboardStore entries (blackboard.jsonl)
        .child(
            v_flex()
                .gap_1p5()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fs(12.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(format!("Blackboard ({})", bb_entries.len())),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(10.5))
                                .text_color(palette.text_muted)
                                .child("blackboard.jsonl"),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(Input::new(&bb_in).small()))
                        .child(
                            Button::new("dock-bb-add")
                                .outline()
                                .xsmall()
                                .label("Add")
                                .on_click(move |_, window, cx| {
                                    let raw = bb_in_submit.read(cx).value().to_string();
                                    if raw.trim().is_empty() {
                                        return;
                                    }
                                    bb_in_submit.update(cx, |i, cx| i.set_value("", window, cx));
                                    st_bb_add.update(cx, |s, cx| {
                                        s.store.add_blackboard_note(&raw);
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .when(bb_entries.is_empty(), |col| {
                    col.child(
                        div()
                            .py_2()
                            .text_size(palette.fs(11.5))
                            .text_color(palette.text_muted)
                            .child("No Blackboard entries found in session or .qioqio/blackboard.jsonl."),
                    )
                })
                .children(bb_entries.into_iter().take(24).map(|entry| {
                    v_flex()
                        .py_1p5()
                        .px_2()
                        .gap_0p5()
                        .rounded_md()
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.border_subtle)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .truncate()
                                        .child(entry.key),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .child(format!("{} · {}", entry.owner, entry.status)),
                                ),
                        )
                        .when(!entry.preview.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_size(palette.fs(11.0))
                                    .text_color(palette.text_secondary)
                                    .truncate()
                                    .child(entry.preview),
                            )
                        })
                })),
        )
}

fn render_agent_switch_modal(
    app_state: &Entity<AppState>,
    pending: &PendingAgentSwitch,
    palette: &T3Palette,
) -> impl IntoElement {
    let st_backdrop = app_state.clone();
    let st_cancel = app_state.clone();
    let st_close_x = app_state.clone();
    let st_confirm = app_state.clone();

    let from_brand = BrandIcon::for_agent_backend(pending.from_backend);
    let to_brand = BrandIcon::for_agent_backend(pending.to_backend);
    let from_name = pending.from_backend.display_name();
    let to_name = pending.to_backend.display_name();

    let preview_lines: String = pending
        .preview_summary
        .lines()
        .take(7)
        .collect::<Vec<_>>()
        .join("\n");

    let info_row = |icon: LucideIcon, lead: &'static str, body: String| {
        h_flex()
            .items_start()
            .gap_2p5()
            .child(
                div().pt(px(2.0)).flex_shrink_0().child(
                    Icon::new(icon)
                        .size(palette.icon(14.5))
                        .text_color(palette.accent),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.5))
                    .child(
                        div()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(lead),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(body),
                    ),
            )
    };

    div()
        .id("agent-switch-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::rgba(0x00000058))
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.cancel_agent_backend_switch();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("agent-switch-dialog")
                .w(px(508.0))
                .max_w(px(540.0))
                .rounded_2xl()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                // Header with visual Agent A -> Agent B badge
                .child(
                    h_flex()
                        .px_5()
                        .pt_4()
                        .pb_3()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .gap_1p5()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(palette.bg_surface_elevated)
                                                .border_1()
                                                .border_color(palette.border_subtle)
                                                .child(render_brand_icon(
                                                    from_brand,
                                                    palette.icon(13.5),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_secondary)
                                                        .child(from_name),
                                                ),
                                        )
                                        .child(
                                            Icon::new(LucideIcon::ArrowRight)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.text_muted),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(palette.bg_row_active)
                                                .border_1()
                                                .border_color(palette.border)
                                                .child(render_brand_icon(
                                                    to_brand,
                                                    palette.icon(13.5),
                                                    palette,
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child(to_name),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.lg)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(format!("Start a new {to_name} session?")),
                                ),
                        )
                        .child(
                            Button::new("agent-switch-close-x")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::X))
                                .on_click(move |_, _, cx| {
                                    st_close_x.update(cx, |s, cx| {
                                        s.store.cancel_agent_backend_switch();
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                // Body: honest explanation + compressed handoff preview
                .child(
                    v_flex()
                        .px_5()
                        .py_4()
                        .gap_3()
                        .child(info_row(
                            LucideIcon::Lock,
                            "Single-agent session boundary",
                            format!(
                                "An active session cannot switch from {from_name} to {to_name} mid-thread because each agent maintains its own runtime state and tool context."
                            ),
                        ))
                        .child(info_row(
                            LucideIcon::Sparkles,
                            "Auto-compress & hand off to new session",
                            format!(
                                "Confirming creates a brand-new {to_name} session in this workspace, automatically compresses the current conversation ({} messages / {} turns) into a structured summary, and sends it to the new session immediately.",
                                pending.message_count, pending.turn_count
                            ),
                        ))
                        .child(info_row(
                            LucideIcon::GitBranch,
                            "Original session preserved",
                            format!(
                                "Your existing {from_name} thread (“{}”) remains untouched in the sidebar so you can revisit it anytime.",
                                pending.source_title
                            ),
                        ))
                        .child(
                            v_flex()
                                .mt_1()
                                .p_2p5()
                                .gap_1()
                                .rounded_xl()
                                .bg(palette.bg_surface_elevated)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_size(palette.fs(10.5))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_muted)
                                        .child("COMPRESSED HANDOFF PREVIEW"),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(11.5))
                                        .text_color(palette.text_secondary)
                                        .max_h(px(110.0))
                                        .overflow_hidden()
                                        .child(preview_lines),
                                ),
                        ),
                )
                // Footer actions
                .child(
                    h_flex()
                        .px_5()
                        .py_3()
                        .gap_2()
                        .items_center()
                        .justify_end()
                        .bg(palette.bg_surface_elevated)
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .child(
                            Button::new("agent-switch-cancel")
                                .ghost()
                                .small()
                                .label("Cancel")
                                .on_click(move |_, _, cx| {
                                    st_cancel.update(cx, |s, cx| {
                                        s.store.cancel_agent_backend_switch();
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("agent-switch-confirm")
                                .primary()
                                .small()
                                .icon(Icon::new(LucideIcon::Sparkles))
                                .label(format!("Compress & Start {to_name} Session"))
                                .on_click(move |_, _, cx| {
                                    st_confirm.update(cx, |s, cx| {
                                        s.confirm_agent_switch_handoff(cx);
                                    });
                                }),
                        ),
                )
                .test_support(),
            "anim-agent-switch-dialog",
        ))
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_global_key_bindings_parse_cleanly() {
        let bindings = global_key_bindings();
        let expected = if cfg!(target_os = "macos") { 14 } else { 11 };
        assert_eq!(bindings.len(), expected);
    }
}
