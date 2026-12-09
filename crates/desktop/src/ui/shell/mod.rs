use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, ExternalPaths, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, ParentElement as _, Render,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions,
    div, px,
};

use crate::domain::{ResolvedTheme, RightDockTab, ToastLevel};
use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{
    AppState, ComposerPopupKind, PendingAgentSwitch, PendingUndoConfirm, PrimaryMode,
    SummaryQuickAddTarget,
};
use crate::theme::{
    T3Palette, UiFontRole, UiTypographySettings, apply_t3_theme_resolved,
    apply_typography_to_gpui_theme, build_font_picker_sections, cached_font_inventory,
    rem_size_for_ui_font, resolve_mono_font_family, resolve_ui_typography_live,
};
use crate::ui::approvals_drawer::render_approvals_drawer;
use crate::ui::attachment_preview::render_attachment_preview_modal;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::call_trace_view::render_call_trace_view;
use crate::ui::chat_header::render_chat_header;
use crate::ui::command_palette::{
    activate_selected_quick_search_item, move_quick_search_selection, prompt_open_local_folder,
    render_command_palette,
};
use crate::ui::composer::popup_items::{
    build_popup_items, commit_composer_popup_item, detect_composer_popup_trigger,
    handle_composer_popup_keystroke,
};
use crate::ui::composer::render_composer;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::git_modal::render_git_modal;
use crate::ui::messages_timeline::{
    render_empty_hero_header, render_empty_quick_actions, render_messages_timeline,
};
use crate::ui::modules_popup::render_modules_popup_modal;
use crate::ui::motion;
use crate::ui::provider_modal::{
    render_credential_scan_modal, render_delete_confirm_modal, render_provider_modal,
};
use crate::ui::schedule_modal::render_schedule_modal;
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

pub(crate) mod consistency_banner;
mod modals;
mod session_tree;
use consistency_banner::{is_runtime_consistency_modal_open, render_runtime_consistency_modal};
use modals::*;
use session_tree::*;

actions!(
    qioqio_desktop,
    [
        ToggleSidebar,
        ToggleDiffPanel,
        ToggleSummaryPanel,
        ToggleTerminalDrawer,
        ToggleDevPanel,
        ToggleCommandPalette,
        OpenFolderAction,
        OpenSettings,
        NewThread,
        CycleWorkModeAction,
        NavigatePageBack,
        FindInView,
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

pub struct DesktopShell {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    terminal_focus: FocusHandle,
    font_stepper_focus: FocusHandle,
    code_font_stepper_focus: FocusHandle,
    timeline_scroll: ScrollHandle,
    terminal_scroll: ScrollHandle,
    trace_stream_scroll: ScrollHandle,
    composer_popup_scroll: ScrollHandle,
    sidebar_search_input: Entity<InputState>,
    settings_search_input: Entity<InputState>,
    composer_input: Entity<TextareaState>,
    composer_thread_id: Option<String>,
    palette_input: Entity<InputState>,
    commit_input: Entity<InputState>,
    provider_name_input: Entity<InputState>,
    provider_url_input: Entity<InputState>,
    add_provider_key_input: Entity<InputState>,
    provider_test_model_input: Entity<InputState>,
    provider_key_input: Entity<InputState>,
    provider_search_input: Entity<InputState>,
    oauth_code_input: Entity<InputState>,
    dry_run_model_input: Entity<InputState>,
    remote_ws_url_input: Entity<InputState>,
    remote_ws_token_input: Entity<InputState>,
    blackboard_note_input: Entity<InputState>,
    model_search_input: Entity<InputState>,
    branch_search_input: Entity<InputState>,
    new_branch_input: Entity<InputState>,
    ui_font_search_input: Entity<InputState>,
    modules_search_input: Entity<InputState>,
    file_tree_search_input: Entity<InputState>,
    diff_filter_input: Entity<InputState>,
    trace_search_input: Entity<InputState>,
    summary_quick_add_input: Entity<InputState>,
    schedule_title_input: Entity<InputState>,
    schedule_trigger_input: Entity<InputState>,
    schedule_prompt_input: Entity<InputState>,
    last_applied_theme: Option<ResolvedTheme>,
    last_applied_font_size: Option<f32>,
    last_applied_code_font: Option<(f32, &'static str)>,
    last_applied_ui_typography: Option<(UiTypographySettings, u64)>,
    last_applied_locale: Option<Locale>,
    last_command_palette_open: bool,
    last_model_picker_open: bool,
    last_branch_switcher_open: bool,
    last_branch_create_mode: bool,
    last_terminal_open: bool,
    last_terminal_output_seq: u64,
    last_terminal_scroll_y: f32,
    last_terminal_max_y: f32,
    terminal_scroll_follow_pending: bool,
    last_terminal_grid_size: Option<(usize, usize)>,
    last_ui_font_picker_target: Option<UiFontRole>,
    last_summary_quick_add: Option<SummaryQuickAddTarget>,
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

    #[must_use]
    pub fn summary_quick_add_input(&self) -> Entity<InputState> {
        self.summary_quick_add_input.clone()
    }

    #[must_use]
    pub fn schedule_title_input(&self) -> Entity<InputState> {
        self.schedule_title_input.clone()
    }

    #[must_use]
    pub fn schedule_trigger_input(&self) -> Entity<InputState> {
        self.schedule_trigger_input.clone()
    }

    #[must_use]
    pub fn schedule_prompt_input(&self) -> Entity<InputState> {
        self.schedule_prompt_input.clone()
    }

    #[must_use]
    pub fn branch_search_input(&self) -> Entity<InputState> {
        self.branch_search_input.clone()
    }

    #[must_use]
    pub fn new_branch_input(&self) -> Entity<InputState> {
        self.new_branch_input.clone()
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
        self.settings_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search settings...", "搜索设置…"), window, cx);
        });
        self.composer_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::ComposerPlaceholder), window, cx);
        });
        self.palette_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Search QioQio", "搜索 QioQio"),
                window,
                cx,
            );
        });
        self.commit_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "feat(desktop): add QioQio GPUI workspace",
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
        self.provider_test_model_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Model ID for ping/pong test (e.g. glm-4.7, gpt-4o-mini)",
                    "用于 Ping 测试的模型 ID（如 glm-4.7、gpt-4o-mini）",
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
        self.branch_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Search branches or worktrees...", "搜索分支或工作树…"),
                window,
                cx,
            );
        });
        self.new_branch_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "e.g. feat/new-branch", "例如：feat/new-branch"),
                window,
                cx,
            );
        });
        self.ui_font_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Search fonts...", "搜索字体…"), window, cx);
        });
        self.modules_search_input.update(cx, |i, cx| {
            i.set_placeholder(tr(locale, "Filter M01–M13...", "搜索模块 M01–M13…"), window, cx);
        });
        self.file_tree_search_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::FileTreeSearchPlaceholder), window, cx);
        });
        self.diff_filter_input.update(cx, |i, cx| {
            i.set_placeholder(t(locale, UiText::DiffFilterPlaceholder), window, cx);
        });
        self.trace_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Search call trace content...", "搜索调用轨迹内容..."),
                window,
                cx,
            );
        });
        self.summary_quick_add_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "Add item and press Enter...", "输入内容并回车添加…"),
                window,
                cx,
            );
        });
        self.schedule_title_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "e.g. Nightly test sweep", "例如：每日测试巡检"),
                window,
                cx,
            );
        });
        self.schedule_trigger_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(locale, "e.g. 30m or 0 9 * * 1-5", "例如：30m 或 0 9 * * 1-5"),
                window,
                cx,
            );
        });
        self.schedule_prompt_input.update(cx, |i, cx| {
            i.set_placeholder(
                tr(
                    locale,
                    "Prompt to run when schedule triggers...",
                    "定时触发时发送给 Agent 的指令…",
                ),
                window,
                cx,
            );
        });
    }

    pub fn new(
        app_state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let terminal_focus = cx.focus_handle();
        let font_stepper_focus = cx.focus_handle();
        let code_font_stepper_focus = cx.focus_handle();

        let initial_locale = app_state.read(cx).store.active_locale();
        let sidebar_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::i18n::t(initial_locale, crate::i18n::UiText::SidebarSearchPlaceholder))
        });
        let settings_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(initial_locale, "Search settings...", "搜索设置…"))
        });
        let composer_thread_id = app_state.read(cx).store.active_thread_id.clone();
        let composer_input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .auto_grow(2, 7)
                .placeholder(crate::i18n::t(initial_locale, crate::i18n::UiText::ComposerPlaceholder));
            let draft = app_state
                .read(cx)
                .store
                .composer_draft_text(composer_thread_id.as_deref())
                .to_owned();
            if !draft.is_empty() {
                input.set_value(draft, window, cx);
            }
            input
        });
        let palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search QioQio",
                "搜索 QioQio",
            ))
        });
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "feat(desktop): add QioQio GPUI workspace",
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
        let provider_test_model_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Model ID for ping/pong test (e.g. glm-4.7, gpt-4o-mini)",
                "用于 Ping 测试的模型 ID（如 glm-4.7、gpt-4o-mini）",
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
        let ui_font_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr(initial_locale, "Search fonts...", "搜索字体…"))
        });
        let modules_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Filter M01–M13...",
                "搜索模块 M01–M13…",
            ))
        });
        let file_tree_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::FileTreeSearchPlaceholder))
        });
        let diff_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::DiffFilterPlaceholder))
        });
        let trace_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search call trace content...",
                "搜索调用轨迹内容...",
            ))
        });
        let summary_quick_add_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Add item and press Enter...",
                "输入内容并回车添加…",
            ))
        });
        let schedule_title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. Nightly test sweep",
                "例如：每日测试巡检",
            ))
        });
        let schedule_trigger_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. 30m or 0 9 * * 1-5",
                "例如：30m 或 0 9 * * 1-5",
            ))
        });
        let schedule_prompt_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Prompt to run when schedule triggers...",
                "定时触发时发送给 Agent 的指令…",
            ))
        });
        let branch_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search branches or worktrees...",
                "搜索分支或工作树…",
            ))
        });
        let new_branch_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. feat/new-branch",
                "例如：feat/new-branch",
            ))
        });

        let mut subs = Vec::new();

        subs.push(cx.observe_in(&app_state, window, |this, app, window, cx| {
            let store = &app.read(cx).store;
            if store.active_thread_id != this.composer_thread_id {
                this.composer_thread_id = store.active_thread_id.clone();
                let draft = store.composer_draft_text(this.composer_thread_id.as_deref()).to_owned();
                // set_value also clears undo history so Ctrl+Z in the new session cannot expose a
                // previous session's draft, even when the current text happens to be blank.
                this.composer_input.update(cx, |input, cx| input.set_value(draft, window, cx));
            }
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

        let st_set_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &settings_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_set_search.update(cx, |s, cx| {
                        s.store.settings_search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_mod_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &modules_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_mod_search.update(cx, |s, cx| {
                        s.store.modules_search_query = val;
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

        let composer_popup_scroll = ScrollHandle::new();
        let my_win_handle = window.window_handle();
        let st_popup_key = app_state.clone();
        let inp_popup_key = composer_input.clone();
        let scroll_popup_key = composer_popup_scroll.clone();
        subs.push(cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle() != my_win_handle {
                return;
            }
            let allow_popup_keys = {
                let s = &st_popup_key.read(cx).store;
                s.composer_popup.is_some()
                    && s.primary_mode == PrimaryMode::Workspace
                    && s.active_context_menu.is_none()
                    && !s.command_palette_open
                    && !s.settings_open
                    && !s.git_modal_open
                    && !s.model_picker_open
                    && !s.context_popover_open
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
            }
        }));
        // Observe state, not InputEvent::Change: programmatic edits (history, restore, submit)
        // do not always emit a change event. Only repaint at toolbar state boundaries.
        let composer_draft_kind = std::cell::Cell::new((false, false));
        subs.push(cx.observe(&composer_input, move |this, input, cx| {
            let value = input.read(cx).value();
            let scope = this.composer_thread_id.clone();
            if this.app_state.read(cx).store.composer_draft_text(scope.as_deref()) != &*value {
                this.app_state.update(cx, |app, _| {
                    app.store.set_composer_draft_text(scope, value.to_string());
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
            &composer_input,
            window,
            move |_, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let val = input.read(cx).value().to_string();
                    let detected = detect_composer_popup_trigger(&val);
                    let (popup, query, token_range) = match detected {
                        Some(t) => (Some(t.kind), t.query, Some(t.token_range)),
                        None => (None, String::new(), None),
                    };
                    st_cmp.update(cx, |s, cx| {
                        s.store.reset_prompt_history_navigation();
                        let query_or_kind_changed = s.store.composer_popup != popup
                            || s.store.composer_popup_query != query;
                        let changed = query_or_kind_changed
                            || s.store.composer_popup_token_range != token_range;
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
                                let idx = store
                                    .composer_popup_selected
                                    .min(cat.items.len() - 1);
                                Some(cat.items[idx].clone())
                            }
                        })
                    };
                    if let Some(item) = popup_choice {
                        commit_composer_popup_item(&st_cmp, input, &item, false, window, cx);
                        return;
                    }
                    let raw = input.read(cx).value().to_string();
                    let has_chips = !st_cmp.read(cx).store.composer_chips.is_empty();
                    if raw.trim().is_empty() && !has_chips {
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

        let st_pal = app_state.clone();
        subs.push(cx.subscribe_in(
            &palette_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_pal.update(cx, |s, cx| {
                        s.store.command_palette_query = q;
                        s.store.command_palette_selected = 0;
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
                            .filter(|row| !row.is_disabled())
                            .or_else(|| rows.iter().find(|row| !row.is_disabled()))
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

        let st_br_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &branch_search_input,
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
            &new_branch_input,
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
            &ui_font_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    st_font_search.update(cx, |s, cx| {
                        s.store.ui_font_picker_query = q;
                        s.store.ui_font_picker_focus_index = None;
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { .. } => {
                    let inventory = cached_font_inventory(cx);
                    st_font_search.update(cx, |s, cx| {
                        let Some(role) = s.store.ui_font_picker_target else {
                            return;
                        };
                        let sections = build_font_picker_sections(
                            role,
                            &s.store.ui_font_picker_query,
                            &inventory,
                        );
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

        let st_trace_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &trace_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    st_trace_search.update(cx, |s, cx| {
                        s.store.set_call_trace_search_query(q);
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { secondary, shift } => {
                    let delta = if *shift || *secondary { -1 } else { 1 };
                    st_trace_search.update(cx, |s, cx| {
                        s.store.step_call_trace_search_hit(delta);
                        cx.notify();
                    });
                }
                _ => {}
            },
        ));

        let st_sum_add = app_state.clone();
        subs.push(cx.subscribe_in(
            &summary_quick_add_input,
            window,
            move |_, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        st_sum_add.update(cx, |s, cx| {
                            match s.store.summary_expand.quick_add_target {
                                Some(SummaryQuickAddTarget::Task) => {
                                    s.store.add_user_task(&text);
                                }
                                Some(SummaryQuickAddTarget::Milestone) => {
                                    s.store.add_milestone(&text);
                                }
                                None => {}
                            }
                            s.store.summary_expand.quick_add_target = None;
                            cx.notify();
                        });
                        input.update(cx, |i, cx| i.set_value("", window, cx));
                    }
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &schedule_trigger_input,
            window,
            move |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));

        let enable_schedule_ticker = !app_state.read(cx).store.config.use_in_memory_db;
        if enable_schedule_ticker {
            let weak_sched = app_state.downgrade();
            cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    let ok = weak_sched.update(cx, |s, cx| {
                        s.tick_schedules_live(cx);
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        app_state.update(cx, |s, cx| {
            s.refresh_live_git_diff(cx);
            s.refresh_env_self_check(cx);
            s.refresh_schedules_from_daemon(cx);
            if s.store.terminal_open {
                s.ensure_active_terminal_pty(cx);
            }
        });

        focus_handle.focus(window, cx);

        Self {
            app_state,
            focus_handle,
            terminal_focus,
            font_stepper_focus,
            code_font_stepper_focus,
            timeline_scroll: ScrollHandle::new(),
            terminal_scroll: ScrollHandle::new(),
            trace_stream_scroll: ScrollHandle::new(),
            composer_popup_scroll,
            sidebar_search_input,
            settings_search_input,
            composer_input,
            composer_thread_id,
            palette_input,
            commit_input,
            provider_name_input,
            provider_url_input,
            add_provider_key_input,
            provider_test_model_input,
            provider_key_input,
            provider_search_input,
            oauth_code_input,
            dry_run_model_input,
            remote_ws_url_input,
            remote_ws_token_input,
            blackboard_note_input,
            model_search_input,
            branch_search_input,
            new_branch_input,
            ui_font_search_input,
            modules_search_input,
            file_tree_search_input,
            diff_filter_input,
            trace_search_input,
            summary_quick_add_input,
            schedule_title_input,
            schedule_trigger_input,
            schedule_prompt_input,
            last_applied_theme: None,
            last_applied_font_size: None,
            last_applied_code_font: None,
            last_applied_ui_typography: None,
            last_applied_locale: Some(initial_locale),
            last_command_palette_open: false,
            last_model_picker_open: false,
            last_branch_switcher_open: false,
            last_branch_create_mode: false,
            last_terminal_open: false,
            last_terminal_output_seq: 0,
            last_terminal_scroll_y: 0.0,
            last_terminal_max_y: 0.0,
            terminal_scroll_follow_pending: false,
            last_terminal_grid_size: None,
            last_ui_font_picker_target: None,
            last_summary_quick_add: None,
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
            ui_typography_pref,
            font_inv_gen,
            active_locale,
            need_bottom,
            restore_y,
            command_palette_open,
            command_palette_query_empty,
            model_open,
            model_query_empty,
            ui_font_picker_target,
            ui_font_query_empty,
            terminal_open_now,
            active_terminal_idle,
            terminal_output_seq,
            mut terminal_auto_scroll,
        ) = {
            let store = &self.app_state.read(cx).store;
            let term_idle = store
                .terminals
                .get(store.active_terminal_idx)
                .is_some_and(|t| matches!(t.pty_status(), crate::infra::terminal::PtyStatus::Idle));
            (
                store.config.clamped_ui_font_size(),
                store.config.clamped_code_font_size(),
                store.config.code_theme,
                store.config.code_font_family.clone(),
                store.config.ui_typography.clone(),
                store.font_inventory_generation,
                store.active_locale(),
                store.pending_scroll_to_bottom,
                store.pending_restore_scroll_y,
                store.command_palette_open,
                store.command_palette_query.is_empty(),
                store.model_picker_open,
                store.model_picker_query.is_empty(),
                store.ui_font_picker_target,
                store.ui_font_picker_query.is_empty(),
                store.terminal_open,
                term_idle,
                store.terminal_output_seq,
                store.terminal_auto_scroll,
            )
        };
        let resolved_mono_font = resolve_mono_font_family(code_font_pref.as_deref(), cx);
        let resolved_ui_typography = resolve_ui_typography_live(&ui_typography_pref, cx);
        let ui_typo_key = (ui_typography_pref, font_inv_gen);
        let theme_changed = self.last_applied_theme != Some(resolved_theme);
        if theme_changed {
            self.last_applied_theme = Some(resolved_theme);
            apply_t3_theme_resolved(resolved_theme, cx);
        }
        if theme_changed
            || self.last_applied_font_size != Some(font_size_ui)
            || self.last_applied_code_font != Some((font_size_code, resolved_mono_font))
            || self.last_applied_ui_typography.as_ref() != Some(&ui_typo_key)
        {
            self.last_applied_font_size = Some(font_size_ui);
            self.last_applied_code_font = Some((font_size_code, resolved_mono_font));
            self.last_applied_ui_typography = Some(ui_typo_key);
            apply_typography_to_gpui_theme(
                font_size_ui,
                font_size_code,
                resolved_mono_font,
                &resolved_ui_typography,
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
        if command_palette_open && !self.last_command_palette_open {
            if command_palette_query_empty && !self.palette_input.read(cx).value().is_empty() {
                self.palette_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.palette_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        } else if !command_palette_open
            && self.last_command_palette_open
            && (window.focused(cx).is_none()
                || self.palette_input.read(cx).focus_handle(cx).is_focused(window))
        {
            self.focus_handle.focus(window, cx);
        }
        self.last_command_palette_open = command_palette_open;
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
        if ui_font_picker_target.is_some()
            && self.last_ui_font_picker_target != ui_font_picker_target
        {
            if ui_font_query_empty && !self.ui_font_search_input.read(cx).value().is_empty() {
                self.ui_font_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.ui_font_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        self.last_ui_font_picker_target = ui_font_picker_target;
        let (
            summary_qadd_now,
            sched_seeds,
            branch_open_now,
            branch_query_empty,
            branch_create_now,
        ) = {
            let store = &self.app_state.read(cx).store;
            let has_seed = store.schedule_draft.seed_title.is_some()
                || store.schedule_draft.seed_trigger.is_some()
                || store.schedule_draft.seed_prompt.is_some();
            (
                store.summary_expand.quick_add_target,
                has_seed,
                store.branch_switcher_open,
                store.branch_switcher_query.is_empty(),
                store.branch_create_mode,
            )
        };
        if branch_open_now && !self.last_branch_switcher_open {
            if branch_query_empty && !self.branch_search_input.read(cx).value().is_empty() {
                self.branch_search_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
            }
            self.branch_search_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        self.last_branch_switcher_open = branch_open_now;
        if branch_create_now && !self.last_branch_create_mode {
            self.new_branch_input
                .update(cx, |i, cx| i.set_value("", window, cx));
            self.new_branch_input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
        self.last_branch_create_mode = branch_create_now;
        if summary_qadd_now != self.last_summary_quick_add {
            if summary_qadd_now.is_some() {
                self.summary_quick_add_input
                    .update(cx, |i, cx| i.set_value("", window, cx));
                self.summary_quick_add_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
            }
            self.last_summary_quick_add = summary_qadd_now;
        }
        if sched_seeds {
            let (st_t, st_tr, st_p) = self.app_state.update(cx, |s, _| {
                (
                    s.store.schedule_draft.seed_title.take(),
                    s.store.schedule_draft.seed_trigger.take(),
                    s.store.schedule_draft.seed_prompt.take(),
                )
            });
            if let Some(v) = st_t {
                self.schedule_title_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_tr {
                self.schedule_trigger_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
            if let Some(v) = st_p {
                self.schedule_prompt_input
                    .update(cx, |i, cx| i.set_value(v, window, cx));
            }
        }
        if self.last_applied_locale != Some(active_locale) {
            self.last_applied_locale = Some(active_locale);
            self.apply_locale_placeholders(active_locale, window, cx);
        }
        if terminal_open_now {
            if !self.last_terminal_open || active_terminal_idle {
                self.app_state.update(cx, |s, cx| {
                    s.ensure_active_terminal_pty(cx);
                });
            }
            if !self.last_terminal_open {
                self.terminal_focus.focus(window, cx);
                self.terminal_scroll_follow_pending = true;
            }
            let term_bounds = self.terminal_scroll.bounds();
            let bw = f32::from(term_bounds.size.width);
            let bh = f32::from(term_bounds.size.height);
            if bw > 80.0 && bh > 40.0 {
                let ui_scale = (font_size_ui / 14.0).clamp(0.85, 1.5);
                let font_px = (12.0 * ui_scale).clamp(10.0, 22.0);
                let cell_w = (font_px * 0.605).max(6.0);
                let row_h = (font_px * 1.42).round().max(15.0);
                let inner_w = (bw - 28.0).max(80.0);
                let inner_h = (bh - 16.0).max(32.0);
                let cols = ((inner_w / cell_w).floor() as usize).clamp(40, 260);
                let rows = ((inner_h / row_h).floor() as usize).clamp(4, 100);
                if self.last_terminal_grid_size != Some((cols, rows)) {
                    self.last_terminal_grid_size = Some((cols, rows));
                    self.app_state.update(cx, |s, cx| {
                        s.resize_active_terminal(cols, rows, cx);
                    });
                }
            }
            let cur_max_y = f32::from(self.terminal_scroll.max_offset().y);
            let cur_off_y = f32::from(self.terminal_scroll.offset().y);
            if !self.terminal_scroll_follow_pending
                && (cur_off_y - self.last_terminal_scroll_y).abs() > 0.5
            {
                let at_bottom =
                    crate::infra::terminal::is_scroll_at_bottom(cur_max_y, cur_off_y);
                if at_bottom != terminal_auto_scroll {
                    terminal_auto_scroll = at_bottom;
                    self.app_state.update(cx, |s, _| {
                        s.store.terminal_auto_scroll = at_bottom;
                    });
                }
            }
            let output_advanced = terminal_output_seq != self.last_terminal_output_seq;
            if output_advanced {
                self.last_terminal_output_seq = terminal_output_seq;
            }
            let grew = cur_max_y > self.last_terminal_max_y + 0.5;
            if terminal_auto_scroll
                && (output_advanced || self.terminal_scroll_follow_pending || grew)
            {
                self.terminal_scroll.scroll_to_bottom();
                if output_advanced {
                    self.terminal_scroll_follow_pending = true;
                    window.refresh();
                } else {
                    self.terminal_scroll_follow_pending = false;
                }
            } else {
                self.terminal_scroll_follow_pending = false;
            }
            self.last_terminal_scroll_y = f32::from(self.terminal_scroll.offset().y);
            self.last_terminal_max_y = cur_max_y;
        } else if self.last_terminal_open && self.terminal_focus.is_focused(window) {
            self.focus_handle.focus(window, cx);
            self.terminal_scroll_follow_pending = false;
        } else {
            self.terminal_scroll_follow_pending = false;
        }
        self.last_terminal_open = terminal_open_now;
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
        let diff_review_expanded = primary_mode == PrimaryMode::Workspace
            && right_dock_open
            && right_dock_tab == RightDockTab::Diff
            && !store.approvals_drawer_open
            && store.diff_review_expanded;
        let show_dev_tools = store.dev_mock_mode
            || store.config.show_developer_tools
            || right_dock_tab == RightDockTab::DevPanel;
        let approvals_drawer_open = store.approvals_drawer_open;
        let command_palette_open = store.command_palette_open;
        let settings_open = store.settings_open;
        let git_modal_open = store.git_modal_open;
        let schedule_modal_open = store.schedule_modal_open;
        let onboarding_open = store.onboarding_open;
        let add_provider_open = store.add_provider_open;
        let credential_scan_modal_open = store.credential_scan_modal_open;
        let delete_confirm_modal = store.delete_confirm_modal.clone();
        let attachment_preview = store.attachment_preview.clone();
        let modules_popup_target = store.modules_popup_target.clone();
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
        let st_diff_review = self.app_state.clone();

        let radii = window_corner_radii(window, cx);

        let right_dock = v_flex()
            .id("ws-right-dock")
            .size_full()
            .test_support()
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
                                        s.store.diff_review_expanded = false;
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
                                        s.store.diff_review_expanded = false;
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
                                            s.store.diff_review_expanded = false;
                                            s.store.refresh_db_stats();
                                            cx.notify();
                                        });
                                    }),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .when(right_dock_tab == RightDockTab::Diff, |row| {
                                let label = if diff_review_expanded {
                                    tr(locale, "Return to split view (Esc)", "返回分栏（Esc）")
                                } else {
                                    tr(locale, "Expand diff review", "展开审查")
                                };
                                row.child(
                                    icon_button(
                                        "dock-diff-review-toggle",
                                        if diff_review_expanded {
                                            LucideIcon::Minimize2
                                        } else {
                                            LucideIcon::Maximize2
                                        },
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .accessibility_label(label)
                                    .tooltip(label)
                                    .on_click(move |_, _, cx| {
                                        st_diff_review.update(cx, |s, cx| {
                                            s.store.diff_review_expanded =
                                                !s.store.diff_review_expanded;
                                            cx.notify();
                                        });
                                    }),
                                )
                            })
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
                                        s.store.diff_review_expanded = false;
                                        cx.notify();
                                    });
                                }),
                            ),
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

        let st_chat_drop = self.app_state.clone();
        let chat_drop_accent = palette.accent;
        let chat_pane = if is_empty_thread {
            v_flex()
                .id("ws-chat-drop-zone")
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .justify_center()
                .overflow_hidden()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_2().border_color(chat_drop_accent.opacity(0.65))
                })
                .on_drop(move |paths: &ExternalPaths, _, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    st_chat_drop.update(cx, |s, cx| {
                        let added = s.store.add_composer_files(&dropped);
                        if added > 0 {
                            let loc = s.store.active_locale();
                            s.store.push_toast(
                                ToastLevel::Success,
                                match loc {
                                    Locale::EnUs => format!("Attached {added} item(s)"),
                                    Locale::ZhCn => format!("已添加 {added} 个附件"),
                                },
                                None,
                            );
                        }
                        cx.notify();
                    });
                })
                .child(render_empty_hero_header(&self.app_state, &palette, cx))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.model_search_input,
                    &self.branch_search_input,
                    &self.new_branch_input,
                    &self.composer_popup_scroll,
                    timeline_scroll_y,
                    &palette,
                    window,
                    cx,
                ))
                .child(render_empty_quick_actions(&self.app_state, &palette, cx))
        } else {
            v_flex()
                .id("ws-chat-drop-zone")
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .overflow_hidden()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_2().border_color(chat_drop_accent.opacity(0.65))
                })
                .on_drop(move |paths: &ExternalPaths, _, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    st_chat_drop.update(cx, |s, cx| {
                        let added = s.store.add_composer_files(&dropped);
                        if added > 0 {
                            let loc = s.store.active_locale();
                            s.store.push_toast(
                                ToastLevel::Success,
                                match loc {
                                    Locale::EnUs => format!("Attached {added} item(s)"),
                                    Locale::ZhCn => format!("已添加 {added} 个附件"),
                                },
                                None,
                            );
                        }
                        cx.notify();
                    });
                })
                .child(render_messages_timeline(
                    &self.app_state,
                    &self.composer_input,
                    &self.summary_quick_add_input,
                    &self.timeline_scroll,
                    &palette,
                    window,
                    cx,
                ))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.model_search_input,
                    &self.branch_search_input,
                    &self.new_branch_input,
                    &self.composer_popup_scroll,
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
                        .fixed()
                        .child(
                            v_flex()
                                .size_full()
                                .min_h_0()
                                .overflow_hidden()
                                .child(render_terminal_drawer(
                                    &self.app_state,
                                    &self.terminal_focus,
                                    &self.terminal_scroll,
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
            PrimaryMode::Workspace if diff_review_expanded => right_dock.into_any_element(),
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
                            .fixed()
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
                    provider_test_model: &self.provider_test_model_input,
                    provider_key: &self.provider_key_input,
                    provider_search: &self.provider_search_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                    font_stepper_focus: None,
                    code_font_stepper_focus: None,
                    ui_font_search: None,
                    modules_search: None,
                    resolved_ui_typography: None,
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
                    provider_test_model: &self.provider_test_model_input,
                    provider_key: &self.provider_key_input,
                    provider_search: &self.provider_search_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                    font_stepper_focus: Some(&self.font_stepper_focus),
                    code_font_stepper_focus: Some(&self.code_font_stepper_focus),
                    ui_font_search: Some(&self.ui_font_search_input),
                    modules_search: Some(&self.modules_search_input),
                    resolved_ui_typography: Some(&resolved_ui_typography),
                },
                &palette,
                system_is_dark,
                cx,
            )
            .into_any_element(),
            PrimaryMode::CallTrace => {
                if let Some(expected_q) = self
                    .app_state
                    .read(cx)
                    .store
                    .trace_inspector
                    .as_ref()
                    .map(|t| t.search_query.clone())
                    && self.trace_search_input.read(cx).value().as_str() != expected_q
                {
                    self.trace_search_input
                        .update(cx, |i, cx| i.set_value(expected_q, window, cx));
                }
                render_call_trace_view(
                    &self.app_state,
                    &self.trace_search_input,
                    &self.trace_stream_scroll,
                    &palette,
                    window,
                    cx,
                )
                .into_any_element()
            }
        };

        let unified_top = use_unified_top_titlebar();

        let right_main_column = v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .when(!unified_top, |col| {
                col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(render_chat_header(&self.app_state, &palette, window, cx)),
                )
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
                        .fixed()
                        .child(
                            v_flex()
                                .size_full()
                                .min_h_0()
                                .overflow_hidden()
                                .child(render_sidebar(
                                    &self.app_state,
                                    &self.sidebar_search_input,
                                    &self.settings_search_input,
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
        let mut root_shell = v_flex()
            .size_full()
            .items_stretch()
            .overflow_hidden()
            .relative()
            .font_family(resolved_ui_typography.primary_family.clone());
        root_shell.text_style().font_fallbacks = resolved_ui_typography.gpui_font_fallbacks();
        root_shell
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
            .key_context("DesktopShell")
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
            .on_action(cx.listener(|this, _: &FindInView, window, cx| {
                if this.app_state.read(cx).store.primary_mode == PrimaryMode::CallTrace {
                    this.app_state.update(cx, |s, cx| {
                        s.store.open_call_trace_search();
                        cx.notify();
                    });
                    this.trace_search_input
                        .update(cx, |i, cx| i.focus(window, cx));
                }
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
            .on_action(cx.listener(move |this, _: &CloseOverlays, window, cx| {
                if this.app_state.read(cx).store.active_context_menu.is_some() {
                    crate::ui::context_menu::dismiss_context_menu(&this.app_state, window, cx);
                    return;
                }
                let (was_ctx_open, had_overlay) = {
                    let store = &this.app_state.read(cx).store;
                    let had = store.command_palette_open
                        || store.settings_open
                        || store.approvals_drawer_open
                        || store.git_modal_open
                        || store.schedule_modal_open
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
                        || store.attachment_preview.is_some()
                        || store.modules_popup_target.is_some()
                        || store.modules_active_popover.is_some()
                        || store.pending_agent_switch.is_some()
                        || store.pending_undo_confirm.is_some()
                        || store.composer_popup.is_some()
                        || (!store.runtime_consistency_repairing
                            && is_runtime_consistency_modal_open(store));
                    (store.context_popover_open, had)
                };
                if !had_overlay {
                    if diff_review_expanded {
                        this.app_state.update(cx, |s, cx| {
                            s.store.diff_review_expanded = false;
                            cx.notify();
                        });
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
                    cx.propagate();
                    return;
                }
                this.app_state.update(cx, |s, cx| {
                    s.store.command_palette_open = false;
                    s.store.settings_open = false;
                    s.store.approvals_drawer_open = false;
                    s.store.git_modal_open = false;
                    s.store.close_schedule_modal();
                    s.store.summary_expand.narrow_overlay_expanded = false;
                    s.store.summary_expand.quick_add_target = None;
                    s.store.onboarding_open = false;
                    s.store.model_picker_open = false;
                    s.store.branch_switcher_open = false;
                    s.store.branch_create_mode = false;
                    s.store.branch_switcher_query.clear();
                    s.store.project_switcher_open = false;
                    s.store.env_switcher_open = false;
                    s.store.ui_font_picker_target = None;
                    s.store.ui_font_picker_focus_index = None;
                    s.store.context_popover_open = false;
                    s.store.add_provider_open = false;
                    s.store.editing_provider_id = None;
                    s.store.credential_scan_modal_open = false;
                    s.store.delete_confirm_modal = None;
                    s.store.attachment_preview = None;
                    s.store.modules_popup_target = None;
                    s.store.modules_active_popover = None;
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
                if was_ctx_open {
                    this.composer_input.update(cx, |ta, cx| {
                        ta.focus_handle(cx).focus(window, cx);
                    });
                } else if window.focused(cx).is_none() {
                    this.focus_handle.focus(window, cx);
                }
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.app_state.read(cx).store.active_context_menu.is_some() {
                    let mods = event.keystroke.modifiers;
                    let unmodified =
                        !mods.control && !mods.platform && !mods.alt && !mods.shift;
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            crate::ui::context_menu::dismiss_context_menu(
                                &this.app_state,
                                window,
                                cx,
                            );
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
                    let unmodified =
                        !mods.control && !mods.platform && !mods.alt && !mods.shift;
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
                            move_quick_search_selection(&this.app_state, -1, cx);
                            cx.stop_propagation();
                            return;
                        }
                        "down" if unmodified => {
                            move_quick_search_selection(&this.app_state, 1, cx);
                            cx.stop_propagation();
                            return;
                        }
                        "enter" if unmodified => {
                            if activate_selected_quick_search_item(&this.app_state, cx) {
                                cx.stop_propagation();
                            }
                            return;
                        }
                        _ => {}
                    }
                }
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
                this.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(render_chat_header(&self.app_state, &palette, window, cx)),
                )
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
            .when_some(
                render_runtime_consistency_modal(&self.app_state, &palette, cx),
                gpui_kit::ParentElement::child,
            )
            .when(git_modal_open, |this| {
                this.child(render_git_modal(
                    &self.app_state,
                    &self.commit_input,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when(schedule_modal_open, |this| {
                this.child(render_schedule_modal(
                    &self.app_state,
                    &self.schedule_title_input,
                    &self.schedule_trigger_input,
                    &self.schedule_prompt_input,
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
                    &self.provider_test_model_input,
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
            .when_some(attachment_preview, |this, target| {
                this.child(render_attachment_preview_modal(
                    &self.app_state,
                    &target,
                    &palette,
                    window,
                    cx,
                ))
            })
            .when_some(modules_popup_target, |this, target| {
                this.child(render_modules_popup_modal(
                    &self.app_state,
                    &target,
                    timeline_scroll_y,
                    &palette,
                    cx,
                ))
            })
            // Unified floating right-click context menu overlay (topmost deferred layer)
            .when_some(
                crate::ui::context_menu::render_active_context_menu_overlay(
                    &self.app_state,
                    &palette,
                    window,
                    cx,
                ),
                gpui_kit::ParentElement::child,
            )
            // Mode-aware Floating Toast Stack (top-center of chat pane in Workspace, bottom-right on Secondary views)
            .when(!toasts.is_empty(), |this| {
                let win_insets = gpui_kit::component::window_paddings(window);
                let content_w = f32::from(window.viewport_size().width)
                    - f32::from(win_insets.left)
                    - f32::from(win_insets.right);
                let left_chrome_w = if sidebar_open { 264.0 } else { 0.0 };
                let right_chrome_w = if primary_mode == PrimaryMode::Workspace {
                    if approvals_drawer_open {
                        380.0
                    } else if right_dock_open && !diff_review_expanded {
                        410.0
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                let toast_w = crate::ui::toast::TOAST_WIDTH_PX;
                let chat_w = (content_w - left_chrome_w - right_chrome_w).max(toast_w);
                let ws_toast_left = left_chrome_w + ((chat_w - toast_w) * 0.5).max(4.0);
                this.child(render_toast_stack(
                    &self.app_state,
                    toasts,
                    primary_mode,
                    Some(ws_toast_left),
                    &palette,
                    cx,
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_global_key_bindings_parse_cleanly() {
        let bindings = global_key_bindings();
        let expected = if cfg!(target_os = "macos") { 19 } else { 15 };
        assert_eq!(bindings.len(), expected);
    }
}
