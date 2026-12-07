use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, ParentElement as _, Render,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions,
    div, px,
};

use crate::domain::{ResolvedTheme, RightDockTab};
use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{
    AppState, ComposerPopupKind, PendingAgentSwitch, PendingUndoConfirm, PrimaryMode,
};
use crate::theme::{
    T3Palette, apply_t3_theme_resolved, apply_typography_to_gpui_theme, rem_size_for_ui_font,
    resolve_mono_font_family, resolve_preferred_ui_font,
};
use crate::ui::approvals_drawer::render_approvals_drawer;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::chat_header::render_chat_header;
use crate::ui::command_palette::render_command_palette;
use crate::ui::composer::render_composer;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::git_modal::render_git_modal;
use crate::ui::messages_timeline::{
    render_empty_hero_header, render_empty_quick_actions, render_messages_timeline,
};
use crate::ui::motion;
use crate::ui::provider_modal::{
    render_credential_scan_modal, render_delete_confirm_modal, render_provider_modal,
};
use crate::ui::settings_modal::render_settings_modal;
use crate::ui::sidebar::render_sidebar;
use crate::ui::status_bar::render_status_bar;
use crate::ui::surface_picker::render_surface_picker;
use crate::ui::terminal_drawer::render_terminal_drawer;
use crate::ui::toast::render_toast_stack;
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
        NavigatePageBack,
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
        KeyBinding::new("alt-left", NavigatePageBack, None),
    ];

    #[cfg(target_os = "macos")]
    {
        bindings.push(KeyBinding::new("cmd-[", NavigatePageBack, None));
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
    provider_search_input: Entity<InputState>,
    oauth_code_input: Entity<InputState>,
    dry_run_model_input: Entity<InputState>,
    remote_ws_url_input: Entity<InputState>,
    remote_ws_token_input: Entity<InputState>,
    blackboard_note_input: Entity<InputState>,
    model_search_input: Entity<InputState>,
    file_tree_search_input: Entity<InputState>,
    diff_filter_input: Entity<InputState>,
    last_applied_theme: Option<ResolvedTheme>,
    last_applied_font_size: Option<f32>,
    last_applied_code_font: Option<(f32, &'static str)>,
    last_applied_locale: Option<Locale>,
    last_model_picker_open: bool,
    scheduled_toast_ids: std::collections::HashSet<String>,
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

    fn apply_locale_placeholders(
        &self,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::SidebarSearchPlaceholder), window, cx);
        });
        self.composer_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::ComposerPlaceholder), window, cx);
        });
        self.terminal_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Run shell command (git status, cargo check, ls, clear)...",
                    "输入终端命令（git status、cargo check、ls、clear）…",
                ),
                window,
                cx,
            );
        });
        self.palette_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Search threads, actions, or paste Git URL...",
                    "搜索对话、操作，或粘贴 Git 仓库地址…",
                ),
                window,
                cx,
            );
        });
        self.commit_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "feat(desktop): add T3 Code GPUI workspace",
                    "提交说明（例如：feat(desktop): 完善功能）",
                ),
                window,
                cx,
            );
        });
        self.add_provider_key_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "API key (stored in OS Keychain; optional for Ollama)",
                    "API Key（存入系统密钥库；Ollama 本地服务可选）",
                ),
                window,
                cx,
            );
        });
        self.provider_key_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Paste API key (stored in OS Keychain)",
                    "粘贴 API Key（安全存入本机密钥库）",
                ),
                window,
                cx,
            );
        });
        self.provider_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::ProvidersSearchPlaceholder), window, cx);
        });
        self.oauth_code_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Paste callback URL (http://localhost:1455/...) or code#state",
                    "粘贴回调链接 (http://localhost:1455/...) 或授权码 code#state",
                ),
                window,
                cx,
            );
        });
        self.remote_ws_url_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "ws://127.0.0.1:9090 or wss://host/ws",
                    "ws://127.0.0.1:9090 或 wss://host/ws",
                ),
                window,
                cx,
            );
        });
        self.remote_ws_token_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Session token (memory-only)",
                    "会话令牌（仅保留在内存中）",
                ),
                window,
                cx,
            );
        });
        self.blackboard_note_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "key=value (append Blackboard note)",
                    "key=value（追加黑板记录）",
                ),
                window,
                cx,
            );
        });
        self.model_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search models...", "搜索模型…"), window, cx);
        });
        self.file_tree_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::FileTreeSearchPlaceholder), window, cx);
        });
        self.diff_filter_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::DiffFilterPlaceholder), window, cx);
        });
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
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Run shell command (git status, cargo check, ls, clear)...",
                "输入终端命令（git status、cargo check、ls、clear）…",
            ))
        });
        let palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search threads, actions, or paste Git URL...",
                "搜索对话、操作，或粘贴 Git 仓库地址…",
            ))
        });
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "feat(desktop): add T3 Code GPUI workspace",
                "提交说明（例如：feat(desktop): 完善功能）",
            ))
        });
        let provider_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Anthropic"));
        let provider_url_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("https://api.anthropic.com"));
        let add_provider_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr(
                    initial_locale,
                    "API key (stored in OS Keychain; optional for Ollama)",
                    "API Key（存入系统密钥库；Ollama 本地服务可选）",
                ))
        });
        let provider_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr(
                    initial_locale,
                    "Paste API key (stored in OS Keychain)",
                    "粘贴 API Key（安全存入本机密钥库）",
                ))
        });
        let provider_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::ProvidersSearchPlaceholder))
        });
        let oauth_code_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Paste callback URL (http://localhost:1455/...) or code#state",
                "粘贴回调链接 (http://localhost:1455/...) 或授权码 code#state",
            ))
        });
        let dry_run_model_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("api.anthropic.com"));
        let remote_ws_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "ws://127.0.0.1:9090 or wss://host/ws",
                "ws://127.0.0.1:9090 或 wss://host/ws",
            ))
        });
        let remote_ws_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr(
                    initial_locale,
                    "Session token (memory-only)",
                    "会话令牌（仅保留在内存中）",
                ))
        });
        let blackboard_note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "key=value (append Blackboard note)",
                "key=value（追加黑板记录）",
            ))
        });
        let model_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(initial_locale, "Search models...", "搜索模型…"))
        });
        let file_tree_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::FileTreeSearchPlaceholder))
        });
        let diff_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::DiffFilterPlaceholder))
        });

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
                        s.store.reset_prompt_history_navigation();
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
                        let rows = crate::ui::composer::filtered_model_picker_rows(&s.store);
                        let picked = s
                            .store
                            .model_picker_focus_index
                            .and_then(|idx| rows.get(idx))
                            .or_else(|| rows.first())
                            .map(|row| row.id.clone());
                        if let Some(model_id) = picked {
                            s.store.set_active_model(&model_id);
                            cx.notify();
                        }
                    });
                }
                _ => {}
            },
        ));

        let st_prov_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &provider_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_prov_search.update(cx, |s, cx| {
                        s.store.provider_search_query = q;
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
            provider_search_input,
            oauth_code_input,
            dry_run_model_input,
            remote_ws_url_input,
            remote_ws_token_input,
            blackboard_note_input,
            model_search_input,
            file_tree_search_input,
            diff_filter_input,
            last_applied_theme: None,
            last_applied_font_size: None,
            last_applied_code_font: None,
            last_applied_locale: Some(initial_locale),
            last_model_picker_open: false,
            scheduled_toast_ids: std::collections::HashSet::new(),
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
        let resolved_theme = self
            .app_state
            .read(cx)
            .store
            .config
            .theme_mode
            .resolve(system_is_dark);
        let (
            font_size_ui,
            font_size_code,
            code_theme_pref,
            code_font_pref,
            active_locale,
            need_bottom,
            restore_y,
            model_open,
            model_query_empty,
        ) = {
            let store = &self.app_state.read(cx).store;
            (
                store.config.clamped_ui_font_size(),
                store.config.clamped_code_font_size(),
                store.config.code_theme,
                store.config.code_font_family.clone(),
                store.active_locale(),
                store.pending_scroll_to_bottom,
                store.pending_restore_scroll_y,
                store.model_picker_open,
                store.model_picker_query.is_empty(),
            )
        };
        let resolved_mono_font = resolve_mono_font_family(code_font_pref.as_deref(), cx);
        let ui_font = resolve_preferred_ui_font(cx);
        let theme_changed = self.last_applied_theme != Some(resolved_theme);
        if theme_changed {
            self.last_applied_theme = Some(resolved_theme);
            apply_t3_theme_resolved(resolved_theme, cx);
        }
        if theme_changed
            || self.last_applied_font_size != Some(font_size_ui)
            || self.last_applied_code_font != Some((font_size_code, resolved_mono_font))
        {
            self.last_applied_font_size = Some(font_size_ui);
            self.last_applied_code_font = Some((font_size_code, resolved_mono_font));
            apply_typography_to_gpui_theme(
                font_size_ui,
                font_size_code,
                resolved_mono_font,
                ui_font,
                cx,
            );
            window.set_rem_size(rem_size_for_ui_font(font_size_ui));
        }
        if need_bottom || restore_y.is_some() {
            self.app_state.update(cx, |s, _| {
                s.store.pending_scroll_to_bottom = false;
                s.store.pending_restore_scroll_y = None;
            });
            if need_bottom {
                self.timeline_scroll.scroll_to_bottom();
            } else if let Some(y) = restore_y {
                self.timeline_scroll
                    .set_offset(gpui_kit::point(px(0.0), px(y)));
            }
        }
        if model_open && !self.last_model_picker_open {
            if model_query_empty && !self.model_search_input.read(cx).value().is_empty() {
                self.model_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.model_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        self.last_model_picker_open = model_open;
        if self.last_applied_locale != Some(active_locale) {
            self.last_applied_locale = Some(active_locale);
            self.apply_locale_placeholders(active_locale, window, cx);
        }
        let timeline_scroll_y = f32::from(self.timeline_scroll.offset().y);
        let store = &self.app_state.read(cx).store;
        let locale = store.active_locale();
        let palette = T3Palette::for_resolved(resolved_theme)
            .with_font_size(font_size_ui)
            .with_code_appearance(code_theme_pref, resolved_mono_font, font_size_code);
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
        let pending_undo_confirm = store.pending_undo_confirm.clone();
        let is_empty_thread = store.active_timeline().is_empty();
        let toasts = store.toasts.clone();

        self.scheduled_toast_ids
            .retain(|id| toasts.iter().any(|t| t.id == *id));
        for toast in &toasts {
            if let Some(ms) = toast.level.auto_dismiss_ms()
                && self.scheduled_toast_ids.insert(toast.id.clone())
            {
                let weak_state = self.app_state.downgrade();
                let tid = toast.id.clone();
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(ms))
                        .await;
                    let _ = weak_state.update(cx, |s, cx| {
                        s.store.dismiss_toast(&tid);
                        cx.notify();
                    });
                })
                .detach();
            }
        }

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
                                action_button(
                                    "dock-tab-files",
                                    t(locale, UiText::HeaderFiles),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .icon(Icon::new(LucideIcon::FolderOpen))
                                .selected(right_dock_tab == RightDockTab::Files)
                                .on_click(move |_, _, cx| {
                                    st_dock_files.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::Files;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "dock-tab-diff",
                                    t(locale, UiText::HeaderDiff),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .icon(Icon::new(LucideIcon::Diff))
                                .selected(right_dock_tab == RightDockTab::Diff)
                                .on_click(move |_, _, cx| {
                                    st_dock_diff.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::Diff;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "dock-tab-tree",
                                    tr(locale, "Tree", "事件树"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .icon(Icon::new(LucideIcon::GitBranch))
                                .selected(right_dock_tab == RightDockTab::SessionTree)
                                .on_click(move |_, _, cx| {
                                    st_dock_tree.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::SessionTree;
                                        cx.notify();
                                    });
                                }),
                            )
                            .when(show_dev_tools, |row| {
                                row.child(
                                    action_button(
                                        "dock-tab-dev",
                                        t(locale, UiText::StatusDev),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Bug))
                                    .selected(right_dock_tab == RightDockTab::DevPanel)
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
                        icon_button(
                            "dock-close",
                            LucideIcon::X,
                            ControlSize::Compact,
                            &palette,
                        )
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
                    timeline_scroll_y,
                    &palette,
                    window,
                    cx,
                ))
                .child(render_empty_quick_actions(&self.app_state, &palette, cx))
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
                    timeline_scroll_y,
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
                    provider_search: &self.provider_search_input,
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
                    provider_search: &self.provider_search_input,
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

        let main_body: gpui_kit::AnyElement = if sidebar_open {
            h_resizable("ws-sidebar-main-split")
                .child(
                    resizable_panel()
                        .size(px(264.0))
                        .size_range(px(210.0)..px(380.0))
                        .child(
                            v_flex()
                                .size_full()
                                .min_h_0()
                                .overflow_hidden()
                                .child(render_sidebar(
                                    &self.app_state,
                                    &self.sidebar_search_input,
                                    timeline_scroll_y,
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
                let scroll_y = f32::from(this.timeline_scroll.offset().y);
                this.app_state.update(cx, |s, cx| {
                    s.store.navigate_to_mode(PrimaryMode::Settings, scroll_y, false);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &NavigatePageBack, _, cx| {
                this.app_state.update(cx, |s, cx| {
                    if s.store.navigate_page_back().is_some() {
                        cx.notify();
                    }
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
                    s.store.pending_undo_confirm = None;
                    s.store.composer_popup = None;
                    cx.notify();
                });
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.app_state.read(cx).store.pending_undo_confirm.is_none() {
                    return;
                }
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
                    cx,
                ))
            })
            .when_some(pending_undo_confirm, |this, pending| {
                this.child(render_undo_confirm_modal(
                    &self.app_state,
                    &self.composer_input,
                    &pending,
                    &palette,
                    cx,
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
            // Floating Bottom-Right Toast Stack (above 29px StatusBar)
            .when(!toasts.is_empty(), |this| {
                this.child(render_toast_stack(&self.app_state, toasts, &palette, cx))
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
    let locale = store.active_locale();
    let events = store.active_thread_session_events();
    let bb_entries = store.active_blackboard_entries();
    let is_worktree = store
        .active_thread()
        .is_some_and(|t| t.workspace_strategy.is_worktree());
    let thread_title = store
        .active_thread()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| tr(locale, "No active thread", "暂无活动对话").to_owned());
    let strategy_label = store
        .active_thread()
        .map(|t| t.workspace_strategy.short_badge_for(locale))
        .unwrap_or_else(|| tr(locale, "Local", "本地").to_owned());
    let workdir_label = store
        .active_workdir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| tr(locale, "No local project attached", "未关联本地项目").to_owned());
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
                            icon_button(
                                "tree-panel-refresh",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(
                                locale,
                                "Reload events.jsonl and blackboard.jsonl",
                                "重新加载 events.jsonl 和 blackboard.jsonl",
                            ))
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
                        .child(match locale {
                            Locale::EnUs => format!("Session: {session_dir_label}"),
                            Locale::ZhCn => format!("会话目录：{session_dir_label}"),
                        }),
                )
                .when(is_worktree, |col| {
                    col.child(
                        h_flex()
                            .pt_1p5()
                            .gap_1p5()
                            .child(
                                action_button(
                                    "tree-wt-merge",
                                    tr(locale, "Merge → Base", "合并到基线"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    st_wt_merge.update(cx, |s, cx| {
                                        s.merge_active_worktree_live(cx);
                                    });
                                }),
                            )
                            .child(
                                action_button(
                                    "tree-wt-clean",
                                    tr(locale, "Clean Worktree", "清理 Worktree"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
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
                                .child(match locale {
                                    Locale::EnUs => format!("Event Tree ({})", events.len()),
                                    Locale::ZhCn => format!("事件树 ({})", events.len()),
                                }),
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
                            .child(tr(
                                locale,
                                "No persisted Harness events yet. Send a turn in this thread to populate the event tree and enable Rewind.",
                                "暂无已持久化的 Harness 事件。发送一轮对话后即可生成事件树并支持回溯。",
                            )),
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
                            action_button(
                                ElementId::Name(format!("dock-ev-rw-{}", ev.event_id).into()),
                                if is_head {
                                    tr(locale, "Active", "当前")
                                } else {
                                    tr(locale, "Rewind", "回溯")
                                },
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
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
                                .child(match locale {
                                    Locale::EnUs => format!("Blackboard ({})", bb_entries.len()),
                                    Locale::ZhCn => format!("共享黑板 ({})", bb_entries.len()),
                                }),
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
                            action_button(
                                "dock-bb-add",
                                tr(locale, "Add", "添加"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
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
                            .child(tr(
                                locale,
                                "No Blackboard entries found in session or .qioqio/blackboard.jsonl.",
                                "当前会话或 .qioqio/blackboard.jsonl 中暂无黑板记录。",
                            )),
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
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let st_backdrop = app_state.clone();
    let st_cancel = app_state.clone();
    let st_close_x = app_state.clone();
    let st_confirm = app_state.clone();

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
                                                .child(render_agent_runtime_icon(
                                                    pending.from_backend,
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
                                                .child(render_agent_runtime_icon(
                                                    pending.to_backend,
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
                                        .child(match locale {
                                            Locale::EnUs => format!("Start a new {to_name} session?"),
                                            Locale::ZhCn => format!("要开启新的 {to_name} 会话吗？"),
                                        }),
                                ),
                        )
                        .child(
                            icon_button(
                                "agent-switch-close-x",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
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
                            tr(
                                locale,
                                "Single-agent session boundary",
                                "单智能体会话隔离边界",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "An active session cannot switch from {from_name} to {to_name} mid-thread because each agent maintains its own runtime state and tool context."
                                ),
                                Locale::ZhCn => format!(
                                    "由于每个智能体都维护独立的运行时状态和工具上下文，进行中的对话无法直接从 {from_name} 中途切换为 {to_name}。"
                                ),
                            },
                        ))
                        .child(info_row(
                            LucideIcon::Sparkles,
                            tr(
                                locale,
                                "Auto-compress & hand off to new session",
                                "自动压缩并交接至新会话",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "Confirming creates a brand-new {to_name} session in this workspace, automatically compresses the current conversation ({} messages / {} turns) into a structured summary, and sends it to the new session immediately.",
                                    pending.message_count, pending.turn_count
                                ),
                                Locale::ZhCn => format!(
                                    "确认后将在当前工作区新建 {to_name} 会话，自动把当前对话（{} 条消息 / {} 轮）压缩为结构化摘要并立即发送给新会话。",
                                    pending.message_count, pending.turn_count
                                ),
                            },
                        ))
                        .child(info_row(
                            LucideIcon::GitBranch,
                            tr(
                                locale,
                                "Original session preserved",
                                "原会话将完整保留",
                            ),
                            match locale {
                                Locale::EnUs => format!(
                                    "Your existing {from_name} thread (“{}”) remains untouched in the sidebar so you can revisit it anytime.",
                                    pending.source_title
                                ),
                                Locale::ZhCn => format!(
                                    "你原有的 {from_name} 对话（“{}”）会完好保留在侧边栏中，随时可切回查看。",
                                    pending.source_title
                                ),
                            },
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
                                        .child(tr(
                                            locale,
                                            "COMPRESSED HANDOFF PREVIEW",
                                            "压缩交接内容预览",
                                        )),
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
                            action_button(
                                "agent-switch-cancel",
                                t(locale, UiText::ProvidersCancel),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.cancel_agent_backend_switch();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "agent-switch-confirm",
                                match locale {
                                    Locale::EnUs => format!("Compress & Start {to_name} Session"),
                                    Locale::ZhCn => format!("压缩并开启 {to_name} 会话"),
                                },
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Sparkles))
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

fn set_textarea_and_focus_end(
    inp: &mut TextareaState,
    text: String,
    window: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    let line = text.bytes().filter(|&b| b == b'\n').count() as u32;
    let col = text
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count() as u32;
    inp.set_value(text, window, cx);
    inp.set_cursor_position(gpui_kit::base::input::Position::new(line, col), window, cx);
}

/// Centered "Confirm Undo" dialog shown before rewinding a conversation turn.
/// Mirrors the clean card design (`Only the conversation will be rewound; your files will be
/// left as-is.`, optional `Revert file changes` checkbox + changed files list, `Cancel` /
/// `Confirm ↵`).
fn render_undo_confirm_modal(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    pending: &PendingUndoConfirm,
    palette: &T3Palette,
    cx: &App,
) -> impl IntoElement {
    let locale = app_state.read(cx).store.active_locale();
    let revert_files = pending.revert_files;
    let has_file_revert =
        pending.checkpoint_git_ref.is_some() && !pending.changed_files.is_empty();
    let changed_files = pending.changed_files.clone();
    let attachment_count = pending.attachment_count;

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_checkbox = app_state.clone();
    let st_confirm = app_state.clone();
    let inp_confirm = composer_input.clone();

    let title_text = if locale == Locale::ZhCn {
        "确认撤回"
    } else {
        "Confirm Undo"
    };
    let desc_text = match (locale, revert_files) {
        (Locale::ZhCn, false) => "仅撤回对话记录，工作区文件将保持不变。",
        (Locale::ZhCn, true) => "将同时撤回对话记录，并还原此节点之后的文件变更。",
        (Locale::EnUs, false) => "Only the conversation will be rewound; your files will be left as-is.",
        (Locale::EnUs, true) => "Both the conversation and file changes since this point will be reverted.",
    };
    let checkbox_label = if locale == Locale::ZhCn {
        "同时还原文件变更"
    } else {
        "Revert file changes"
    };
    let cancel_label = if locale == Locale::ZhCn {
        "取消"
    } else {
        "Cancel"
    };
    let confirm_label = if locale == Locale::ZhCn {
        "确认 ↵"
    } else {
        "Confirm ↵"
    };

    div()
        .id("undo-confirm-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::rgba(0x00000066))
        .on_click(move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.cancel_pending_undo();
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(
            v_flex()
                .id("undo-confirm-modal")
                .w(px(460.0))
                .max_w(px(500.0))
                .p_6()
                .gap_4()
                .rounded_2xl()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .overflow_hidden()
                .on_click(|_, _, cx| cx.stop_propagation())
                // Header: Title + Close button
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_size(palette.fonts.lg)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(title_text),
                        )
                        .child(
                            icon_button(
                                "undo-confirm-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.cancel_pending_undo();
                                    cx.notify();
                                });
                            }),
                        ),
                )
                // Description copy
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .text_color(palette.text_secondary)
                        .child(desc_text),
                )
                // Optional file revert checkbox + changed file list
                .when(has_file_revert, |col| {
                    col.child(
                        v_flex()
                            .gap_2()
                            .child(
                                Checkbox::new("undo-revert-files-checkbox")
                                    .checked(revert_files)
                                    .label(checkbox_label)
                                    .on_click(move |checked, _, cx| {
                                        let next = *checked;
                                        st_checkbox.update(cx, |s, cx| {
                                            if let Some(ref mut p) = s.store.pending_undo_confirm {
                                                p.revert_files = next;
                                            }
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                v_flex()
                                    .id("undo-files-scroll")
                                    .max_h(px(160.0))
                                    .overflow_y_scrollbar()
                                    .gap_1p5()
                                    .pl_0p5()
                                    .children(changed_files.into_iter().map(|f| {
                                        let short_name = std::path::Path::new(&f.path)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or(&f.path)
                                            .to_owned();
                                        let name_color = if revert_files {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        };
                                        let add_color = if revert_files {
                                            palette.diff_add_fg
                                        } else {
                                            palette.text_muted
                                        };
                                        let del_color = if revert_files {
                                            palette.diff_del_fg
                                        } else {
                                            palette.text_muted
                                        };
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                Icon::new(LucideIcon::FileText)
                                                    .size(palette.icon(13.0))
                                                    .text_color(palette.text_muted),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.xs)
                                                    .text_color(name_color)
                                                    .truncate()
                                                    .child(short_name),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(add_color)
                                                            .child(format!("+{}", f.added)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(palette.fonts.micro)
                                                            .text_color(del_color)
                                                            .child(format!("-{}", f.removed)),
                                                    ),
                                            )
                                    })),
                            ),
                    )
                })
                // Attachment restore hint
                .when(attachment_count > 0, |col| {
                    col.child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if locale == Locale::ZhCn {
                                format!(
                                    "原提示词和 {attachment_count} 个附件将回到输入框以便重新编辑。"
                                )
                            } else {
                                format!(
                                    "Your prompt and {attachment_count} attachment(s) will return to the input box."
                                )
                            }),
                    )
                })
                // Footer actions
                .child(
                    h_flex()
                        .pt_1()
                        .items_center()
                        .justify_end()
                        .gap_2p5()
                        .child(
                            action_button(
                                "undo-confirm-cancel",
                                cancel_label,
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cancel.update(cx, |s, cx| {
                                    s.store.cancel_pending_undo();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "undo-confirm-ok",
                                confirm_label,
                                ControlTone::Danger,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                let reverted = st_confirm
                                    .update(cx, AppState::confirm_pending_undo);
                                if let Some(rev) = reverted {
                                    inp_confirm.update(cx, |inp, cx| {
                                        set_textarea_and_focus_end(inp, rev.text, window, cx);
                                    });
                                }
                            }),
                        ),
                )
                .test_support(),
            "anim-undo-confirm-modal",
        ))
        .test_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_global_key_bindings_parse_cleanly() {
        let bindings = global_key_bindings();
        let expected = if cfg!(target_os = "macos") { 16 } else { 12 };
        assert_eq!(bindings.len(), expected);
    }
}
