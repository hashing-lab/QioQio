use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, ElementId, Entity, ExternalPaths, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, actions, div, px,
};

use crate::domain::{ResolvedTheme, RightDockTab, TimelineItem, ToastLevel};
use crate::i18n::{Locale, UiText, t, tr};
use crate::state::{
    AppState, PendingAgentSwitch, PendingUndoConfirm, PrimaryMode, SummaryQuickAddTarget,
};
use crate::theme::{DesktopPalette, UiFontRole, UiTypographySettings};
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::call_trace_view::render_call_trace_view;
use crate::ui::chat_header::render_chat_header;
use crate::ui::composer::render_composer;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::lens_rings::{RingArtwork, SessionRings};
use crate::ui::messages_timeline::{
    render_empty_hero_header, render_empty_quick_actions, render_messages_timeline,
    render_thread_search_bar,
};
use crate::ui::motion;
use crate::ui::sidebar::{self, RAIL_WIDTH, WORKSPACE_MAX, WORKSPACE_MIN};
use crate::ui::terminal_drawer::render_terminal_drawer;
use crate::ui::toast::render_toast_stack;
use crate::ui::window_drag::use_unified_top_titlebar;
use crate::ui::workspace_views::{
    WorkspaceViewInputs, render_assets_explorer_view, render_fact_cloud_explorer_view,
    render_remote_access_view, render_resources_view, render_settings_view,
};

mod bindings;
mod child_page;
mod child_page_events;
mod bootstrap;
pub(crate) mod consistency_banner;
mod frame_state;
pub(crate) mod panel_motion;
mod input_handlers;
mod modals;
mod overlays;
mod right_dock;
mod right_tabs;
mod session_tree;

use bindings::with_shell_actions;
pub use bindings::{bind_global_keys, global_key_bindings};
use frame_state::PreparedFrame;
use overlays::OverlayState;
use right_dock::RightDockFrame;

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
        IncreaseInterfaceScale,
        DecreaseInterfaceScale,
        ResetInterfaceScale,
    ]
);

pub struct DesktopShell {
    child_page: Option<child_page::ChildPage>,
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    right_dock_toggle_focus: FocusHandle,
    right_dock_add_focus: FocusHandle,
    terminal_focus: FocusHandle,
    font_stepper_focus: FocusHandle,
    code_font_stepper_focus: FocusHandle,
    timeline_scroll: ScrollHandle,
    sidebar_scroll: crate::ui::sidebar::SidebarScroll,
    right_tabs_scroll: ScrollHandle,
    page_motion: motion::PageMotion,
    last_dock_selection: Option<crate::state::app_state::right_tabs::DockItem>,
    terminal_tabs_scroll: ScrollHandle,
    last_terminal_tab: Option<(usize, usize)>,
    terminal_scroll: ScrollHandle,
    trace_stream_scroll: ScrollHandle,
    composer_popup_scroll: ScrollHandle,
    settings_search_input: Entity<InputState>,
    composer_input: Entity<TextareaState>,
    speech_state: Entity<gpui_kit::component::speech::SpeechState>,
    composer_thread_id: Option<String>,
    session_rings: SessionRings,
    welcome_rings: Option<RingArtwork>,
    last_ring_turn: Option<String>,
    palette_input: Entity<InputState>,
    palette_focus_scope: FocusHandle,
    palette_scroll: ScrollHandle,
    commit_input: Entity<InputState>,
    provider_name_input: Entity<InputState>,
    provider_url_input: Entity<InputState>,
    add_provider_key_input: Entity<InputState>,
    provider_test_model_input: Entity<InputState>,
    provider_limits: crate::ui::provider_modal::LimitInputs,
    provider_key_input: Entity<InputState>,
    provider_search_input: Entity<InputState>,
    oauth_code_input: Entity<InputState>,
    dry_run_model_input: Entity<InputState>,
    remote_ws_url_input: Entity<InputState>,
    remote_ws_token_input: Entity<InputState>,
    remote_relay_url_input: Entity<InputState>,
    blackboard_note_input: Entity<InputState>,
    blackboard_value_input: Entity<InputState>,
    blackboard_search_input: Entity<InputState>,
    research_sources_scroll: ScrollHandle,
    research_sources_thread: Option<String>,
    research_search_input: Entity<InputState>,
    research_deepseek_url_input: Entity<InputState>,
    research_searxng_url_input: Entity<InputState>,
    research_custom_url_input: Entity<InputState>,
    research_blocked_domains_input: Entity<InputState>,
    web_address_input: Entity<InputState>,
    web_custom_browser_path_input: Entity<InputState>,
    web_viewport_focus: FocusHandle,
    web_viewport_bounds: std::rc::Rc<std::cell::RefCell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
    wk_webview_host: crate::infra::web_viewer_macos::WkWebViewHost,
    web_snapshot_cache: std::collections::HashMap<String, (usize, u64, std::sync::Arc<gpui_kit::RenderImage>)>,
    web_last_synced_url: Option<(String, String)>,
    web_wk_navigated_urls: std::collections::HashMap<String, String>,
    web_pump_active: bool,
    web_clear_flag: std::rc::Rc<std::cell::Cell<bool>>,
    model_search_input: Entity<InputState>,
    project_search_input: Entity<InputState>,
    branch_search_input: Entity<InputState>,
    new_branch_input: Entity<InputState>,
    ui_font_search_input: Entity<InputState>,
    modules_search_input: Entity<InputState>,
    skills_search_input: Entity<InputState>,
    mcp_search_input: Entity<InputState>,
    file_tree_search_input: Entity<InputState>,
    diff_filter_input: Entity<InputState>,
    diff_review_note_input: Entity<InputState>,
    trace_search_input: Entity<InputState>,
    thread_search_input: Entity<InputState>,
    fact_cloud_search_input: Entity<InputState>,
    fact_cloud_version_input: Entity<InputState>,
    assets_search_input: Entity<InputState>,
    summary_quick_add_input: Entity<InputState>,
    schedule_nl_input: Entity<InputState>,
    schedule_title_input: Entity<InputState>,
    schedule_trigger_input: Entity<InputState>,
    schedule_prompt_input: Entity<TextareaState>,
    schedule_max_runs_input: Entity<InputState>,
    last_applied_theme: Option<ResolvedTheme>,
    last_applied_font_size: Option<f32>,
    last_applied_code_font: Option<(f32, &'static str)>,
    last_applied_ui_typography: Option<(UiTypographySettings, u64)>,
    cached_optical_text_metrics: crate::theme::OpticalTextMetrics,
    last_applied_locale: Option<Locale>,
    last_command_palette_open: bool,
    quick_search_composer_origin: Option<String>,
    last_thread_search_open: bool,
    thread_search_composer_origin: Option<String>,
    last_thread_search_scroll_seq: u64,
    last_thread_search_input_sync_seq: u64,
    last_model_picker_open: bool,
    last_project_switcher_open: bool,
    last_branch_switcher_open: bool,
    last_branch_create_mode: bool,
    last_composer_ghost_active: bool,
    last_terminal_open: bool,
    panel_motion: [panel_motion::Reveal; 3],
    last_terminal_output_seq: u64,
    last_terminal_scroll_y: f32,
    last_terminal_max_y: f32,
    terminal_smooth_scroll: Option<panel_motion::SmoothScrollTo>,
    terminal_scroll_follow_pending: bool,
    last_timeline_thread_id: Option<String>,
    last_timeline_content_sig: (usize, usize, usize, usize, bool),
    last_timeline_scroll_y: f32,
    last_timeline_max_y: f32,
    timeline_auto_follow: bool,
    timeline_smooth_scroll: Option<panel_motion::SmoothScrollTo>,
    timeline_scroll_follow_pending: bool,
    research_smooth_scroll: Option<panel_motion::SmoothScrollTo>,
    last_research_scroll_y: f32,
    last_terminal_grid_size: Option<(usize, usize)>,
    last_ui_font_picker_target: Option<UiFontRole>,
    last_summary_quick_add: Option<SummaryQuickAddTarget>,
    scheduled_toast_ids: std::collections::HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl DesktopShell {
    #[doc(hidden)]
    pub fn right_tab_viewport_bounds(&self) -> gpui_kit::Bounds<gpui_kit::Pixels> {
        self.right_tabs_scroll.bounds()
    }

    #[doc(hidden)]
    pub fn timeline_scroll_metrics(&self) -> (f32, f32) {
        (
            f32::from(self.timeline_scroll.offset().y),
            f32::from(self.timeline_scroll.max_offset().y),
        )
    }

    #[doc(hidden)]
    pub fn review_note_input(&self) -> Entity<InputState> {
        self.diff_review_note_input.clone()
    }

    #[doc(hidden)]
    pub fn thread_search_input(&self) -> Entity<InputState> {
        self.thread_search_input.clone()
    }

    #[doc(hidden)]
    pub fn quick_search_input(&self) -> Entity<InputState> {
        self.palette_input.clone()
    }

    /// Returns the font picker search input for simulating native text entry in tests.
    #[doc(hidden)]
    #[must_use]
    pub fn font_picker_search_input(&self) -> Entity<InputState> {
        self.ui_font_search_input.clone()
    }

    /// Returns the composer speech entity for headless UI automation tests.
    #[doc(hidden)]
    #[must_use]
    pub fn speech_state(&self) -> Entity<gpui_kit::component::speech::SpeechState> {
        self.speech_state.clone()
    }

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
    pub fn blackboard_key_input(&self) -> Entity<InputState> {
        self.blackboard_note_input.clone()
    }

    #[must_use]
    pub fn blackboard_value_input(&self) -> Entity<InputState> {
        self.blackboard_value_input.clone()
    }

    #[must_use]
    pub fn blackboard_search_input(&self) -> Entity<InputState> {
        self.blackboard_search_input.clone()
    }

    #[must_use]
    pub fn schedule_nl_input(&self) -> Entity<InputState> {
        self.schedule_nl_input.clone()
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
    pub fn schedule_prompt_input(&self) -> Entity<TextareaState> {
        self.schedule_prompt_input.clone()
    }

    #[must_use]
    pub fn schedule_max_runs_input(&self) -> Entity<InputState> {
        self.schedule_max_runs_input.clone()
    }

    #[must_use]
    pub fn branch_search_input(&self) -> Entity<InputState> {
        self.branch_search_input.clone()
    }

    #[must_use]
    pub fn new_branch_input(&self) -> Entity<InputState> {
        self.new_branch_input.clone()
    }

    #[must_use]
    pub fn assets_search_input(&self) -> Entity<InputState> {
        self.assets_search_input.clone()
    }

    #[must_use]
    pub fn web_address_input(&self) -> Entity<InputState> {
        self.web_address_input.clone()
    }

    #[must_use]
    pub fn web_custom_browser_path_input(&self) -> Entity<InputState> {
        self.web_custom_browser_path_input.clone()
    }

    pub(crate) fn web_navigate_active(
        &mut self,
        tab_id: &str,
        raw_url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nav_res = self.app_state.update(cx, |s, cx| {
            let res = s.store.navigate_web_tab(tab_id, raw_url);
            let tab_snap = s.store.web_tabs.get(tab_id).cloned();
            let effective = s.store.web_runtime.effective_backend_kind();
            cx.notify();
            (res, tab_snap, effective)
        });
        match nav_res {
            (Ok(()), Some(tab), effective) => {
                self.web_last_synced_url = Some((tab.id.clone(), tab.url.clone()));
                if crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
                    && effective == crate::domain::WebBackendKind::WkWebView
                    && self.wk_webview_host.ensure_tab_attached(&tab, window).is_ok()
                {
                    let _ = self.wk_webview_host.navigate(&tab.id, &tab.url);
                    self.web_wk_navigated_urls
                        .insert(tab.id.clone(), tab.url.clone());
                }
            }
            (Err(_), _, _) => {
                self.web_last_synced_url = None;
            }
            _ => {}
        }
    }

    pub(crate) fn web_go_back(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let effective = self.app_state.read(cx).store.web_runtime.effective_backend_kind();
        if crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && effective == crate::domain::WebBackendKind::WkWebView
        {
            let _ = self.wk_webview_host.go_back(tab_id);
        } else {
            self.app_state.update(cx, |s, cx| {
                s.store.web_go_back(tab_id);
                cx.notify();
            });
        }
    }

    pub(crate) fn web_go_forward(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let effective = self.app_state.read(cx).store.web_runtime.effective_backend_kind();
        if crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && effective == crate::domain::WebBackendKind::WkWebView
        {
            let _ = self.wk_webview_host.go_forward(tab_id);
        } else {
            self.app_state.update(cx, |s, cx| {
                s.store.web_go_forward(tab_id);
                cx.notify();
            });
        }
    }

    pub(crate) fn web_set_zoom(&mut self, tab_id: &str, zoom: f64, cx: &mut Context<Self>) {
        let clamped = (zoom * 100.0).round().clamp(50.0, 200.0) / 100.0;
        let effective = self
            .app_state
            .read(cx)
            .store
            .web_runtime
            .effective_backend_kind();
        self.app_state.update(cx, |s, cx| {
            s.store.set_web_zoom(tab_id, clamped);
            cx.notify();
        });
        if crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && effective == crate::domain::WebBackendKind::WkWebView
        {
            let _ = self.wk_webview_host.set_zoom(tab_id, clamped);
        }
    }

    pub(crate) fn web_reload_or_stop(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let (is_loading, is_static, url, effective) = {
            let store = &self.app_state.read(cx).store;
            let tab = store.web_tabs.get(tab_id);
            (
                tab.is_some_and(|t| t.is_loading),
                tab.is_some_and(|t| matches!(t.load_status, crate::domain::WebLoadStatus::StaticFallback)),
                tab.map(|t| t.url.clone()).unwrap_or_default(),
                store.web_runtime.effective_backend_kind(),
            )
        };
        let use_wk = crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && effective == crate::domain::WebBackendKind::WkWebView;
        if is_loading {
            if use_wk {
                let _ = self.wk_webview_host.stop(tab_id);
            }
            self.app_state.update(cx, |s, cx| {
                s.store.web_stop(tab_id);
                cx.notify();
            });
        } else if is_static && !url.trim().is_empty() {
            self.app_state.update(cx, |s, cx| {
                if let Some(tab) = s.store.web_tabs.get_mut(tab_id) {
                    tab.is_loading = true;
                    tab.load_status = crate::domain::WebLoadStatus::Loading;
                    tab.active_backend = Some(crate::domain::WebBackendKind::StaticReader);
                }
                s.store
                    .web_runtime
                    .send(crate::infra::web_viewer::WebViewerCommand::LoadStaticReader {
                        tab_id: tab_id.to_owned(),
                        url,
                    });
                cx.notify();
            });
        } else {
            if use_wk {
                let _ = self.wk_webview_host.reload(tab_id);
            }
            self.app_state.update(cx, |s, cx| {
                s.store.web_reload(tab_id);
                cx.notify();
            });
        }
    }

    pub(crate) fn web_toggle_incognito(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.wk_webview_host.close_tab(tab_id);
        self.web_wk_navigated_urls.remove(tab_id);
        self.web_snapshot_cache.remove(tab_id);
        self.app_state.update(cx, |s, cx| {
            s.store.toggle_web_incognito(tab_id);
            cx.notify();
        });
    }

    pub(crate) fn web_send_screenshot(
        &mut self,
        tab_id: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let has_cached = self
            .app_state
            .read(cx)
            .store
            .web_tabs
            .get(tab_id)
            .and_then(|t| t.last_snapshot_png.as_ref())
            .is_some_and(|b| !b.is_empty());
        if !has_cached
            && crate::infra::web_viewer_macos::WkWebViewHost::is_supported()
            && let Some(vp) = *self.web_viewport_bounds.borrow()
        {
            let rect = crate::infra::web_viewer_macos::compute_screen_rect_for_capture(
                window.bounds(),
                vp,
            );
            if let Ok(Some(png)) = self.wk_webview_host.capture_snapshot_png(tab_id, rect) {
                self.app_state.update(cx, |s, _| {
                    if let Some(tab) = s.store.web_tabs.get_mut(tab_id) {
                        tab.last_snapshot_png = Some(png);
                    }
                });
            }
        }
        self.app_state.update(cx, |s, cx| {
            let locale = s.store.active_locale();
            if let Err(err) = s.store.send_web_screenshot_to_composer(tab_id) {
                s.store.push_toast(
                    ToastLevel::Warning,
                    tr(
                        locale,
                        "No webpage screenshot available",
                        "当前网页暂无可用截图",
                    ),
                    Some(err),
                );
            }
            cx.notify();
        });
    }

    pub(crate) fn toggle_web_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.app_state.update(cx, |s, cx| {
            s.store.web_expanded = !s.store.web_expanded;
            cx.notify();
        });
    }

    pub(crate) fn cached_web_snapshot_image(
        &mut self,
        tab_id: &str,
        png_bytes: Option<&[u8]>,
    ) -> Option<std::sync::Arc<gpui_kit::RenderImage>> {
        use std::hash::{Hash as _, Hasher as _};
        let bytes = png_bytes.filter(|b| !b.is_empty())?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        let hash = hasher.finish();
        if let Some((len, prev_hash, img)) = self.web_snapshot_cache.get(tab_id)
            && *len == bytes.len()
            && *prev_hash == hash
        {
            return Some(std::sync::Arc::clone(img));
        }
        let frame = crate::infra::web_viewer::decode_image_bytes_to_bgra(bytes).ok()?;
        let img = frame.to_render_image()?;
        self.web_snapshot_cache
            .insert(tab_id.to_owned(), (bytes.len(), hash, std::sync::Arc::clone(&img)));
        Some(img)
    }
}

impl Focusable for DesktopShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Right-dock content that replaces the conversation and therefore hides its composer.
pub(super) fn expanded_workspace_dock(
    store: &crate::state::DesktopStore,
    file_preview: Option<bool>,
) -> Option<RightDockTab> {
    if store.primary_mode != PrimaryMode::Workspace || !store.right_dock_open {
        return None;
    }
    let tab = store.right_dock_tab;
    let expanded = match tab {
        RightDockTab::Files => file_preview == Some(true),
        RightDockTab::Diff => store.diff_review_expanded,
        RightDockTab::Blackboard => store.blackboard_expanded,
        RightDockTab::FactCloud => store.fact_cloud_expanded,
        RightDockTab::Research => store.research_expanded,
        RightDockTab::ChildConversation => store.child_review_expanded,
        RightDockTab::Web => store.web_expanded,
        _ => false,
    };
    expanded.then_some(tab)
}

impl Render for DesktopShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let PreparedFrame {
            system_is_dark,
            resolved_ui_typography,
            palette,
            timeline_scrolling_to_bottom,
        } = self.prepare_frame(window, cx);
        let timeline_scroll_y = f32::from(self.timeline_scroll.offset().y);
        let app_state = self.app_state.read(cx);
        let store = &app_state.store;
        let locale = store.active_locale();
        let primary_mode = store.primary_mode;
        self.page_motion.update(store);
        let sidebar_open = store.sidebar_open;
        let sidebar_width = crate::ui::sidebar::sidebar_width(store);
        let terminal_open = store.terminal_open;
        let right_dock_open = store.right_dock_open;
        let show_dev_tools = store.is_dev_mode();
        let right_dock_tab = match store.right_dock_tab {
            RightDockTab::ChildConversation
                if store.selected_child().is_none() && store.active_room_inspector().is_none() =>
            {
                RightDockTab::Files
            }
            RightDockTab::DevPanel if !show_dev_tools => RightDockTab::SurfacePicker,
            tab => tab,
        };
        let file_preview = store.file_preview_expansion();
        let expanded_dock = expanded_workspace_dock(store, file_preview);
        let diff_review_expanded = expanded_dock == Some(RightDockTab::Diff);
        let blackboard_expanded = expanded_dock == Some(RightDockTab::Blackboard);
        let fact_cloud_expanded = expanded_dock == Some(RightDockTab::FactCloud);
        let research_expanded = expanded_dock == Some(RightDockTab::Research);
        let child_review_expanded = expanded_dock == Some(RightDockTab::ChildConversation);
        let web_expanded = expanded_dock == Some(RightDockTab::Web);
        let dock_review_expanded = expanded_dock.is_some();
        let overlays = OverlayState::capture(store);
        let web_occluded = overlays.is_web_viewport_occluded(store, cx);
        let room_member_modal_open = store.room_member_modal.is_some();
        let active_thread_id = store.active_thread_id.clone();
        let active_timeline = store.active_timeline();
        let is_empty_thread = active_timeline.is_empty();
        let toasts = store.toasts.clone();
        let first_prompt = app_state.last_submitted_turn.as_ref().is_some_and(|(thread, turn)| {
            if self.last_ring_turn.as_ref() == Some(turn) {
                return false;
            }
            self.last_ring_turn = Some(turn.clone());
            active_thread_id.as_ref() == Some(thread)
                && matches!(active_timeline, [TimelineItem::UserMessage { .. }, TimelineItem::AssistantTurn { id, .. }, ..] if id == turn)
        });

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

        let radii = window_corner_radii(window, cx);

        let room_modal_tracker =
            window.use_keyed_state("room-modal-session-tracker", cx, |_, _| (false, 0u64));
        let now_open = room_member_modal_open;
        let (was_open, cur_seq) = *room_modal_tracker.read(cx);
        let room_modal_gen = if now_open != was_open {
            room_modal_tracker.update(cx, |(prev_open, seq), _| {
                if now_open && !*prev_open {
                    *seq = seq.wrapping_add(1);
                }
                *prev_open = now_open;
                *seq
            })
        } else {
            cur_seq
        };

        let right_dock = self.render_right_dock(
            RightDockFrame {
                right_dock_tab,
                show_dev_tools,
                file_preview,
                diff_review_expanded,
                blackboard_expanded,
                fact_cloud_expanded,
                child_review_expanded,
                research_expanded,
                web_expanded,
                occluded: web_occluded,
                locale,
            },
            &palette,
            window,
            cx,
        );

        let pending_dock_state = window.use_keyed_state(
            ElementId::Name(format!("pending-dock-collapsed-{}", active_thread_id.as_deref().unwrap_or_default()).into()),
            cx,
            |_, _| (false, None),
        );
        let workspace_visible = primary_mode == PrimaryMode::Workspace && !dock_review_expanded;
        let rings_visible = workspace_visible && !overlays.covers_workspace();
        self.session_rings.update(
            active_thread_id.as_deref(),
            workspace_visible && is_empty_thread,
            first_prompt,
            rings_visible && window.is_window_active() && !cx.reduce_motion(),
        );
        if overlays.welcome_open() {
            self.welcome_rings.get_or_insert_with(RingArtwork::default);
        } else {
            self.welcome_rings = None;
        }
        let rings_height = if terminal_open {
            px(106.0)
        } else {
            (window.viewport_size().height * 0.245).clamp(px(120.0), px(219.0))
        };
        let member_strip = workspace_visible
            .then(|| crate::ui::room::render_member_strip(&self.app_state, &palette, window, cx))
            .flatten();
        let now = std::time::Instant::now();
        let reduced = cx.reduce_motion();
        let [sidebar, terminal, timeline] = &mut self.panel_motion;
        let sidebar_alpha = sidebar.sample(sidebar_open.then_some("sidebar"), now, reduced);
        let terminal_alpha = terminal.sample((workspace_visible && terminal_open).then_some("terminal"), now, reduced);
        let timeline_alpha = timeline.sample(
            active_thread_id.as_deref().filter(|_| workspace_visible && !is_empty_thread),
            now,
            reduced,
        );
        if sidebar_alpha.min(terminal_alpha).min(timeline_alpha) < 1.0 {
            window.request_animation_frame();
        }
        let st_chat_drop = self.app_state.clone();
        let chat_drop_accent = palette.accent;
        let chat_pane = if is_empty_thread {
            v_flex()
                .id("ws-chat-drop-zone")
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .justify_center()
                .overflow_hidden()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style
                        .border_2()
                        .border_color(chat_drop_accent.opacity(0.65))
                })
                .on_drop(move |paths: &ExternalPaths, _, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    st_chat_drop.update(cx, |s, cx| {
                        let _ = s.store.add_composer_files(&dropped);
                        cx.notify();
                    });
                })
                .children(self.session_rings.active().map(|artwork| {
                    artwork.view(
                        palette.text_primary,
                        rings_height,
                        rings_visible,
                        !self.composer_input.read(cx).value().trim_start().is_empty(),
                    )
                }))
                .child(render_empty_hero_header(&self.app_state, &palette, cx))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.speech_state,
                    &self.model_search_input,
                    &self.project_search_input,
                    &self.branch_search_input,
                    &self.new_branch_input,
                    &self.composer_popup_scroll,
                    pending_dock_state.clone(),
                    timeline_scroll_y,
                    &palette,
                    window,
                    cx,
                ))
                .child(render_empty_quick_actions(&self.app_state, &palette, cx))
                .when(self.app_state.read(cx).store.thread_search.open, |col| {
                    let empty_results = crate::state::app_state::ThreadSearchResults::default();
                    col.child(
                        div()
                            .absolute()
                            .top_3()
                            .right_5()
                            .child(render_thread_search_bar(
                                &self.app_state,
                                &self.thread_search_input,
                                &empty_results,
                                &palette,
                                cx,
                            )),
                    )
                })
        } else {
            v_flex()
                .id("ws-chat-drop-zone")
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .overflow_hidden()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style
                        .border_2()
                        .border_color(chat_drop_accent.opacity(0.65))
                })
                .on_drop(move |paths: &ExternalPaths, _, cx| {
                    let dropped = paths.paths().to_vec();
                    if dropped.is_empty() {
                        return;
                    }
                    st_chat_drop.update(cx, |s, cx| {
                        let _ = s.store.add_composer_files(&dropped);
                        cx.notify();
                    });
                })
                .child(render_messages_timeline(
                    &self.app_state,
                    &self.composer_input,
                    &self.summary_quick_add_input,
                    &self.thread_search_input,
                    &self.timeline_scroll,
                    timeline_scrolling_to_bottom,
                    self.timeline_smooth_scroll.is_some(),
                    timeline_alpha,
                    &palette,
                    window,
                    cx,
                ))
                .children(self.session_rings.fading_view(palette.text_primary))
                .child(render_composer(
                    &self.app_state,
                    &self.composer_input,
                    &self.speech_state,
                    &self.model_search_input,
                    &self.project_search_input,
                    &self.branch_search_input,
                    &self.new_branch_input,
                    &self.composer_popup_scroll,
                    pending_dock_state.clone(),
                    timeline_scroll_y,
                    &palette,
                    window,
                    cx,
                ))
        };

        let chat_pane: gpui_kit::AnyElement = if let Some(strip) = member_strip {
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .h_full()
                .overflow_hidden()
                .child(strip)
                .child(chat_pane)
                .into_any_element()
        } else {
            chat_pane.into_any_element()
        };

        let workspace_center: gpui_kit::AnyElement = if terminal_open {
            v_resizable("ws-chat-terminal-split")
                .child(resizable_panel().child(chat_pane))
                .child(
                    resizable_panel()
                        .size(px(230.0))
                        .size_range(px(140.0)..px(460.0))
                        .fixed()
                        .child(v_flex().size_full().min_h_0().overflow_hidden().opacity(terminal_alpha).child(
                            render_terminal_drawer(
                                &self.app_state,
                                &self.terminal_focus,
                                &self.terminal_scroll,
                                &self.terminal_tabs_scroll,
                                &palette,
                                window,
                                cx,
                            ),
                        )),
                )
                .into_any_element()
        } else {
            chat_pane
        };

        let primary_surface: gpui_kit::AnyElement = match primary_mode {
            PrimaryMode::Workspace if right_dock_open => {
                // Keep the dock in the very same GPUI element path: moving it
                // out of the split would reset keyed source/preview and scroll state.
                let dock = if dock_review_expanded {
                    resizable_panel()
                } else {
                    resizable_panel()
                        .size(px(410.0))
                        .size_range(px(300.0)..px(680.0))
                        .fixed()
                };
                // Keep the split's preferred width separate: resizing a maximized
                // workspace must not overwrite the user's dock width on return.
                let split = window.use_keyed_state("ws-chat-dock-width", cx, |_, _| {
                    gpui_kit::component::resizable::ResizableState::default()
                });
                h_resizable("ws-chat-dock-split")
                    .when(!dock_review_expanded, |group| group.with_state(&split))
                    .child(
                        resizable_panel().visible(!dock_review_expanded).child(
                            v_flex()
                                .size_full()
                                .min_w_0()
                                .min_h_0()
                                .overflow_hidden()
                                .child(workspace_center),
                        ),
                    )
                    .child(dock.child(right_dock))
                    .into_any_element()
            }
            PrimaryMode::Workspace => v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(workspace_center)
                .into_any_element(),
            PrimaryMode::Schedules => crate::ui::schedules_page::render_schedules_page(
                &self.app_state,
                &self.schedule_nl_input,
                &self.schedule_title_input,
                &self.schedule_trigger_input,
                &self.schedule_prompt_input,
                &self.schedule_max_runs_input,
                &palette,
                window.viewport_size().width,
                cx,
            )
            .into_any_element(),
            PrimaryMode::RemoteAccess => render_remote_access_view(
                &self.app_state,
                Some(&self.remote_relay_url_input),
                &palette,
                window,
                cx,
            ),
            PrimaryMode::Resources => render_resources_view(
                &self.app_state,
                WorkspaceViewInputs {
                    provider_name: &self.provider_name_input,
                    provider_url: &self.provider_url_input,
                    add_provider_key: &self.add_provider_key_input,
                    provider_test_model: &self.provider_test_model_input,
                    provider_limits: &self.provider_limits,
                    provider_key: &self.provider_key_input,
                    provider_search: &self.provider_search_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                    remote_relay_url: None,
                    font_stepper_focus: None,
                    code_font_stepper_focus: None,
                    ui_font_search: None,
                    modules_search: None,
                    skills_search: None,
                    mcp_search: None,
                    research_deepseek_url: None,
                    research_searxng_url: None,
                    research_custom_url: None,
                    research_blocked_domains: None,
                    web_custom_browser_path: None,
                    web_clear_flag: None,
                    resolved_ui_typography: None,
                },
                &palette,
                window,
                cx,
            )
            .into_any_element(),
            PrimaryMode::Integrations => {
                crate::ui::workspace_views::render_integrations_view_with_inputs(
                    &self.app_state,
                    Some(&WorkspaceViewInputs {
                        provider_name: &self.provider_name_input,
                        provider_url: &self.provider_url_input,
                        add_provider_key: &self.add_provider_key_input,
                        provider_test_model: &self.provider_test_model_input,
                        provider_limits: &self.provider_limits,
                        provider_key: &self.provider_key_input,
                        provider_search: &self.provider_search_input,
                        oauth_code: &self.oauth_code_input,
                        dry_run_model: &self.dry_run_model_input,
                        remote_ws_url: &self.remote_ws_url_input,
                        remote_ws_token: &self.remote_ws_token_input,
                        remote_relay_url: None,
                        font_stepper_focus: None,
                        code_font_stepper_focus: None,
                        ui_font_search: None,
                        modules_search: None,
                        skills_search: None,
                        mcp_search: None,
                        research_deepseek_url: Some(&self.research_deepseek_url_input),
                        research_searxng_url: Some(&self.research_searxng_url_input),
                        research_custom_url: Some(&self.research_custom_url_input),
                        research_blocked_domains: Some(&self.research_blocked_domains_input),
                        web_custom_browser_path: None,
                        web_clear_flag: None,
                        resolved_ui_typography: None,
                    }),
                    &palette,
                    cx,
                )
                .into_any_element()
            }
            PrimaryMode::Settings => render_settings_view(
                &self.app_state,
                WorkspaceViewInputs {
                    provider_name: &self.provider_name_input,
                    provider_url: &self.provider_url_input,
                    add_provider_key: &self.add_provider_key_input,
                    provider_test_model: &self.provider_test_model_input,
                    provider_limits: &self.provider_limits,
                    provider_key: &self.provider_key_input,
                    provider_search: &self.provider_search_input,
                    oauth_code: &self.oauth_code_input,
                    dry_run_model: &self.dry_run_model_input,
                    remote_ws_url: &self.remote_ws_url_input,
                    remote_ws_token: &self.remote_ws_token_input,
                    remote_relay_url: Some(&self.remote_relay_url_input),
                    font_stepper_focus: Some(&self.font_stepper_focus),
                    code_font_stepper_focus: Some(&self.code_font_stepper_focus),
                    ui_font_search: Some(&self.ui_font_search_input),
                    modules_search: Some(&self.modules_search_input),
                    skills_search: Some(&self.skills_search_input),
                    mcp_search: Some(&self.mcp_search_input),
                    research_deepseek_url: Some(&self.research_deepseek_url_input),
                    research_searxng_url: Some(&self.research_searxng_url_input),
                    research_custom_url: Some(&self.research_custom_url_input),
                    research_blocked_domains: Some(&self.research_blocked_domains_input),
                    web_custom_browser_path: Some(&self.web_custom_browser_path_input),
                    web_clear_flag: Some(&self.web_clear_flag),
                    resolved_ui_typography: Some(&resolved_ui_typography),
                },
                &palette,
                system_is_dark,
                window,
                cx,
            ),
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
            PrimaryMode::FactCloud => render_fact_cloud_explorer_view(
                &self.app_state,
                &self.fact_cloud_search_input,
                &self.fact_cloud_version_input,
                &self.composer_input,
                &palette,
                cx,
            ),
            PrimaryMode::Assets => {
                let (sync_gen, expected_q) = {
                    let a = &self.app_state.read(cx).store.assets;
                    (a.search_sync_gen, a.search_query.clone())
                };
                let synced_gen =
                    window.use_keyed_state("assets-search-sync-gen", cx, |_, _| 0u64);
                if *synced_gen.read(cx) != sync_gen {
                    synced_gen.update(cx, |g, _| *g = sync_gen);
                    if self.assets_search_input.read(cx).value().as_str() != expected_q {
                        self.assets_search_input
                            .update(cx, |i, cx| i.set_value(expected_q, window, cx));
                    }
                }
                render_assets_explorer_view(
                    &self.app_state,
                    &self.assets_search_input,
                    &palette,
                    window,
                    cx,
                )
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
                        .child(render_chat_header(
                            &self.app_state,
                            &self.right_dock_toggle_focus,
                            &palette,
                            window,
                            cx,
                        )),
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
                        self.page_motion,
                        cx.reduce_motion(),
                    )),
            );

        // The rail has a stable place in the shell. Only the conversation list
        // participates in the workspace resize handle and its saved width.
        let main_body = if !sidebar_open || sidebar::rail_only(primary_mode) {
            right_main_column.into_any_element()
        } else if sidebar::settings_navigation(primary_mode) {
            h_flex()
                .size_full()
                .items_stretch()
                .child(
                    v_flex()
                        .w(px(sidebar_width - RAIL_WIDTH))
                        .flex_shrink_0()
                        .h_full()
                        .overflow_hidden()
                        .opacity(sidebar_alpha)
                        .child(sidebar::render_settings_sidebar(
                            &self.app_state,
                            &self.settings_search_input,
                            &palette,
                            cx,
                        )),
                )
                .child(right_main_column)
                .into_any_element()
        } else {
            let state = self.app_state.clone();
            h_resizable("ws-sidebar-main-split")
                .on_resize(move |sizes, _, cx| {
                    if let Some(width) = sizes.read(cx).sizes().first().copied() {
                        state.update(cx, |s, cx| {
                            let width = (RAIL_WIDTH + f32::from(width)).clamp(WORKSPACE_MIN, WORKSPACE_MAX);
                            if s.store.config.sidebar_width == width {
                                return;
                            }
                            s.store.config.sidebar_width = width;
                            let _ = s.store.config.save(&s.store.config_path);
                            cx.notify();
                        });
                    }
                })
                .child(
                    resizable_panel()
                        .size(px(sidebar_width - RAIL_WIDTH))
                        .size_range(px(WORKSPACE_MIN - RAIL_WIDTH)..px(WORKSPACE_MAX - RAIL_WIDTH))
                        .fixed()
                        .child(v_flex().size_full().min_h_0().overflow_hidden().opacity(sidebar_alpha).child(
                            sidebar::render_thread_list(
                                &self.app_state,
                                &self.sidebar_scroll,
                                timeline_scroll_y,
                                &palette,
                                cx,
                            ),
                        )),
                )
                .child(resizable_panel().child(right_main_column))
                .into_any_element()
        };

        let scroll_debug = std::env::var("QIOQIO_DESKTOP_SCROLL_DEBUG")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        let dbg_tl_scroll = self.timeline_scroll.clone();
        let dbg_tl_click = self.timeline_scroll.clone();

        let workspace_row = h_flex()
            .id("shell-content")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_stretch()
            .overflow_hidden()
            .when(sidebar_open, |row| {
                row.child(sidebar::render_rail(
                    &self.app_state,
                    cx.listener(|this, _, window, cx| bindings::open_settings(this, window, cx)),
                    timeline_scroll_y,
                    sidebar_alpha,
                    &palette,
                    window,
                    cx,
                ))
            })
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
        let root_shell = root_shell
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
            .on_modifiers_changed(cx.listener(|_, _, _, cx| cx.notify()))
            .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, window, cx| {
                use gpui_kit::component::WindowExt as _;
                if event.keystroke.key == "escape"
                    && !window.has_active_dialog(cx)
                    && this.app_state.read(cx).store.active_context_menu.is_none()
                    && this.app_state.read(cx).store.room_member_modal.is_some()
                {
                    this.app_state.update(cx, |s, cx| {
                        s.store.close_room_member_modal();
                        cx.notify();
                    });
                    cx.stop_propagation();
                }
            }))
            .key_context("DesktopShell");
        let root_shell = with_shell_actions(root_shell, dock_review_expanded, cx)
            .when(unified_top, |this| {
                this.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(render_chat_header(
                            &self.app_state,
                            &self.right_dock_toggle_focus,
                            &palette,
                            window,
                            cx,
                        )),
                )
            })
            .child(workspace_row);
        // Mode-aware Floating Toast Stack sits above workspace panes but below blocking modals
        // so toasts never occlude Command Palette or dialog headers/close buttons.
        let root_with_toasts = root_shell.when(!toasts.is_empty(), |this| {
            let win_insets = gpui_kit::component::window_paddings(window);
            let content_w = f32::from(window.viewport_size().width)
                - f32::from(win_insets.left)
                - f32::from(win_insets.right);
            let left_chrome_w = sidebar_width;
            let right_chrome_w = if primary_mode == PrimaryMode::Workspace
                && right_dock_open
                && !dock_review_expanded
            {
                410.0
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
        });
        self.with_overlays(
            root_with_toasts,
            overlays,
            room_modal_gen,
            &palette,
            timeline_scroll_y,
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_global_key_bindings_parse_cleanly() {
        let bindings = global_key_bindings();
        let expected = if cfg!(target_os = "macos") { 25 } else { 21 };
        assert_eq!(bindings.len(), expected);
    }
}
