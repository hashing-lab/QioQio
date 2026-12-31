//! Thread-isolated Web Viewer tab lifecycle, 4-page LRU hibernation pool, and composer actions.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use crate::domain::{
    ContextChipKind, MAX_MAX_LIVE_WEB_PAGES, MIN_MAX_LIVE_WEB_PAGES, OpenWebTabMode, ToastLevel,
    WEB_CONSOLE_RING_CAP, WebBackendEvent, WebBackendKind, WebConsoleEntry, WebInputEvent,
    WebLifecycleState, WebLoadStatus, WebTabId, WebTabState, WebUrlError,
    normalize_address_bar_input, validate_web_url,
};
use crate::i18n::tr;
use crate::infra::web_viewer::WebViewerCommand;

use super::right_tabs::DockItem;
use super::*;

const DEFAULT_WEB_VIEWPORT_WIDTH: u32 = 960;
const DEFAULT_WEB_VIEWPORT_HEIGHT: u32 = 720;
const DEFAULT_WEB_SCALE_FACTOR: f32 = 1.0;

#[cfg(test)]
std::thread_local! {
    static TEST_EFFECTIVE_WEB_BACKEND_OVERRIDE: std::cell::Cell<Option<WebBackendKind>> =
        const { std::cell::Cell::new(None) };
}

impl DesktopStore {
    #[must_use]
    pub fn effective_web_backend_kind(&self) -> WebBackendKind {
        #[cfg(test)]
        if let Some(forced) = TEST_EFFECTIVE_WEB_BACKEND_OVERRIDE.with(std::cell::Cell::get) {
            return forced;
        }
        self.web_runtime.effective_backend_kind()
    }

    fn send_web_runtime_command(&mut self, cmd: WebViewerCommand) {
        if self.effective_web_backend_kind() == WebBackendKind::WkWebView {
            match cmd {
                WebViewerCommand::LoadStaticReader { .. }
                | WebViewerCommand::Configure { .. }
                | WebViewerCommand::ClearBrowsingData
                | WebViewerCommand::Shutdown => {}
                WebViewerCommand::Navigate { .. }
                | WebViewerCommand::GoBack { .. }
                | WebViewerCommand::GoForward { .. }
                | WebViewerCommand::Reload { .. }
                | WebViewerCommand::Stop { .. }
                | WebViewerCommand::SetZoom { .. }
                | WebViewerCommand::Resize { .. }
                | WebViewerCommand::SendInput { .. }
                | WebViewerCommand::CloseTab { .. } => return,
            }
        }
        self.web_runtime.send(cmd);
    }
    #[must_use]
    pub fn web_profile_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .map(|p| p.join("web-profile"))
            .unwrap_or_else(DesktopConfig::web_profile_dir)
    }

    #[must_use]
    pub fn active_thread_web_tabs(&self) -> Vec<&WebTabState> {
        let Some(tid) = self.active_thread_id.as_deref() else {
            return Vec::new();
        };
        let mut tabs: Vec<&WebTabState> = self
            .web_tabs
            .values()
            .filter(|tab| tab.thread_id == tid)
            .collect();
        tabs.sort_by(|a, b| {
            a.position
                .cmp(&b.position)
                .then_with(|| a.last_active_ms.cmp(&b.last_active_ms))
        });
        tabs
    }

    #[must_use]
    pub(crate) fn active_web_tab_id_for_active_thread(&self) -> Option<WebTabId> {
        if let Some(DockItem::Web(id)) = self.selected_dock_item()
            && self.web_tabs.contains_key(id)
        {
            return Some(id.clone());
        }
        self.active_thread_web_tabs()
            .into_iter()
            .max_by_key(|t| t.last_active_ms)
            .map(|t| t.id.clone())
    }

    #[must_use]
    pub fn active_web_tab(&self) -> Option<&WebTabState> {
        let id = self.active_web_tab_id_for_active_thread()?;
        self.web_tabs.get(&id)
    }

    #[must_use]
    pub fn web_live_frame(&self, tab_id: &str) -> Option<&Arc<gpui_kit::RenderImage>> {
        self.web_live_frames.get(tab_id)
    }

    pub fn set_web_viewport_bounds(&mut self, width: u32, height: u32, scale_factor: f32) {
        let w = width.max(120);
        let h = height.max(120);
        let scale = if scale_factor.is_finite() && scale_factor > 0.25 {
            scale_factor
        } else {
            1.0
        };
        let next = (w, h, scale);
        if self.web_viewport_bounds == Some(next) {
            return;
        }
        self.web_viewport_bounds = Some(next);
        if let Some(tab) = self.web_active_live_tab_id() {
            self.send_web_runtime_command(WebViewerCommand::Resize {
                tab_id: tab,
                width: w,
                height: h,
                scale_factor: scale,
            });
        }
    }

    fn web_active_live_tab_id(&self) -> Option<WebTabId> {
        self.active_web_tab()
            .filter(|tab| tab.lifecycle == WebLifecycleState::Live)
            .map(|tab| tab.id.clone())
    }

    fn current_viewport_metrics(&self) -> (u32, u32, f32) {
        self.web_viewport_bounds.unwrap_or((
            DEFAULT_WEB_VIEWPORT_WIDTH,
            DEFAULT_WEB_VIEWPORT_HEIGHT,
            DEFAULT_WEB_SCALE_FACTOR,
        ))
    }

    fn next_web_tab_position(&self, thread_id: &str) -> usize {
        self.web_tabs
            .values()
            .filter(|t| t.thread_id == thread_id)
            .map(|t| t.position.saturating_add(1))
            .max()
            .unwrap_or(0)
    }

    /// Creates a blank web tab in the active thread and focuses it in the right dock.
    pub fn create_blank_web_tab(&mut self) -> WebTabId {
        let thread_id = match self.active_thread_id.clone() {
            Some(tid) => tid,
            None => self.create_thread(None, None),
        };
        let id = Uuid::new_v4().to_string();
        let now_ms = Utc::now().timestamp_millis();
        let tab = WebTabState {
            id: id.clone(),
            thread_id: thread_id.clone(),
            position: self.next_web_tab_position(&thread_id),
            url: String::new(),
            address_bar_draft: String::new(),
            title: "New Tab".to_owned(),
            lifecycle: WebLifecycleState::Dormant,
            load_status: WebLoadStatus::Idle,
            incognito: self.config.web_viewer.default_incognito,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            zoom_factor: 1.0,
            console_drawer_open: false,
            console_entries: Vec::new(),
            unread_error_count: 0,
            last_snapshot_png: None,
            last_active_ms: now_ms,
            static_document: None,
            active_backend: None,
        };
        let _ = self.db.upsert_web_tab(&tab);
        self.web_tabs.insert(id.clone(), tab);
        self.activate_dock_item(DockItem::Web(id.clone()));
        id
    }

    /// Opens an `http://`/`https://` URL inside a thread-isolated `DockItem::Web` tab.
    pub fn open_web_url(
        &mut self,
        raw_url: &str,
        mode: OpenWebTabMode,
    ) -> Result<WebTabId, WebUrlError> {
        let parsed = normalize_address_bar_input(raw_url)?;
        let normalized = parsed.to_string();
        let thread_id = match self.active_thread_id.clone() {
            Some(tid) => tid,
            None => self.create_thread(None, None),
        };

        if mode == OpenWebTabMode::ReuseMatchingUrl
            && let Some(existing_id) = self
                .web_tabs
                .values()
                .filter(|t| t.thread_id == thread_id && t.url == normalized)
                .map(|t| t.id.clone())
                .next()
        {
            self.activate_web_tab(&existing_id);
            return Ok(existing_id);
        }

        let id = Uuid::new_v4().to_string();
        let now_ms = Utc::now().timestamp_millis();
        let title = parsed.host_str().unwrap_or("Web").to_owned();
        let tab = WebTabState {
            id: id.clone(),
            thread_id: thread_id.clone(),
            position: self.next_web_tab_position(&thread_id),
            url: normalized.clone(),
            address_bar_draft: normalized,
            title,
            lifecycle: WebLifecycleState::Dormant,
            load_status: WebLoadStatus::Idle,
            incognito: self.config.web_viewer.default_incognito,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            zoom_factor: 1.0,
            console_drawer_open: false,
            console_entries: Vec::new(),
            unread_error_count: 0,
            last_snapshot_png: None,
            last_active_ms: now_ms,
            static_document: None,
            active_backend: None,
        };
        let tab_url = tab.url.clone();
        let _ = self.db.upsert_web_tab(&tab);
        self.web_tabs.insert(id.clone(), tab);
        self.ensure_live_view_for_loopback_web_tab(&thread_id, &tab_url, None);
        self.activate_web_tab(&id);
        Ok(id)
    }

    pub fn activate_web_tab(&mut self, tab_id: &str) {
        if self.web_tabs.contains_key(tab_id) {
            self.activate_dock_item(DockItem::Web(tab_id.to_owned()));
        }
    }

    /// Toggles right-dock visibility for a thread web tab from the Summary Panel:
    /// if the tab is currently displayed in the open right dock, hides the right dock
    /// while preserving the tab so one click reopens it; otherwise opens and focuses it.
    pub fn toggle_web_tab_visibility(&mut self, tab_id: &str) -> bool {
        if !self.web_tabs.contains_key(tab_id) {
            return false;
        }
        let currently_showing = self.right_dock_open
            && self.right_dock_tab == RightDockTab::Web
            && self.active_web_tab().map(|w| w.id.as_str()) == Some(tab_id);
        if currently_showing {
            self.right_dock_open = false;
            self.web_expanded = false;
            false
        } else {
            self.activate_web_tab(tab_id);
            true
        }
    }

    /// Registers a verified local web URL on a specific thread without switching the
    /// user's currently active thread; opens the right-dock Web panel immediately when
    /// `thread_id` is the active thread.
    pub fn open_or_register_web_url_for_thread(
        &mut self,
        thread_id: &str,
        raw_url: &str,
    ) -> Result<WebTabId, WebUrlError> {
        if self.active_thread_id.as_deref() == Some(thread_id) {
            return self.open_web_url(raw_url, OpenWebTabMode::ReuseMatchingUrl);
        }
        let parsed = normalize_address_bar_input(raw_url)?;
        let normalized = parsed.to_string();
        if let Some(existing_id) = self
            .web_tabs
            .values()
            .filter(|t| t.thread_id == thread_id && t.url == normalized)
            .map(|t| t.id.clone())
            .next()
        {
            return Ok(existing_id);
        }
        let id = Uuid::new_v4().to_string();
        let now_ms = Utc::now().timestamp_millis();
        let title = parsed.host_str().unwrap_or("Web").to_owned();
        let tab = WebTabState {
            id: id.clone(),
            thread_id: thread_id.to_owned(),
            position: self.next_web_tab_position(thread_id),
            url: normalized.clone(),
            address_bar_draft: normalized,
            title,
            lifecycle: WebLifecycleState::Dormant,
            load_status: WebLoadStatus::Idle,
            incognito: self.config.web_viewer.default_incognito,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            zoom_factor: 1.0,
            console_drawer_open: false,
            console_entries: Vec::new(),
            unread_error_count: 0,
            last_snapshot_png: None,
            last_active_ms: now_ms,
            static_document: None,
            active_backend: None,
        };
        let _ = self.db.upsert_web_tab(&tab);
        self.web_tabs.insert(id.clone(), tab);
        self.seed_lazy_web_dock_item(thread_id, &id);
        Ok(id)
    }

    /// Returns loopback ports owned by QioQio's own control plane so auto-preview never
    /// opens the internal daemon/gateway HTTP endpoint.
    pub(crate) fn excluded_loopback_preview_ports(&self) -> Vec<u16> {
        let mut ports = vec![18082, 18086];
        if let Some(gw) = self.http_client.gateway_config()
            && let Ok(parsed) = url::Url::parse(&gw.base_url)
            && let Some(port) = parsed.port_or_known_default()
            && !ports.contains(&port)
        {
            ports.push(port);
        }
        ports
    }

    /// Claims newly discovered loopback preview URLs for `thread_id`, deduplicated by
    /// canonical origin (`scheme://127.0.0.1:port`) so repeated paths/probes on the same
    /// local service are probed/auto-opened at most once per thread.
    pub(crate) fn take_unprobed_loopback_preview_urls(
        &mut self,
        thread_id: &str,
        text: &str,
    ) -> Vec<String> {
        let excluded = self.excluded_loopback_preview_ports();
        let candidates = extract_loopback_http_urls(text, &excluded);
        if candidates.is_empty() {
            return Vec::new();
        }
        let existing_origins: std::collections::HashSet<String> = self
            .web_tabs
            .values()
            .filter(|t| t.thread_id == thread_id && !t.url.trim().is_empty())
            .filter_map(|t| crate::domain::live_view_origin_key(&t.url))
            .chain(
                self.live_views
                    .values()
                    .filter(|v| v.thread_id == thread_id && !v.url.trim().is_empty())
                    .filter_map(|v| crate::domain::live_view_origin_key(&v.url)),
            )
            .collect();
        let dismissed_live_views: std::collections::HashSet<String> = self
            .dismissed_live_view_urls
            .get(thread_id)
            .cloned()
            .unwrap_or_default();
        let seen = self
            .auto_opened_web_urls
            .entry(thread_id.to_owned())
            .or_default();
        let mut fresh = Vec::new();
        for url in candidates {
            let key = crate::domain::live_view_origin_key(&url).unwrap_or_else(|| url.clone());
            if existing_origins.contains(&key)
                || dismissed_live_views.contains(&url)
                || dismissed_live_views.contains(&key)
            {
                seen.insert(key);
                continue;
            }
            if seen.insert(key) {
                fresh.push(url);
            }
        }
        fresh
    }

    pub(crate) fn activate_web_tab_in_store(&mut self, tab_id: &str) {
        if !self.web_tabs.contains_key(tab_id) {
            return;
        }
        let max_live = self
            .config
            .web_viewer
            .max_live_pages
            .clamp(MIN_MAX_LIVE_WEB_PAGES, MAX_MAX_LIVE_WEB_PAGES);
        let now_ms = Utc::now().timestamp_millis();
        let already_live = self
            .web_tabs
            .get(tab_id)
            .is_some_and(|t| t.lifecycle == WebLifecycleState::Live);

        if already_live {
            self.touch_web_lru(tab_id);
            if let Some(tab) = self.web_tabs.get_mut(tab_id) {
                tab.last_active_ms = now_ms;
                let _ = self.db.upsert_web_tab(tab);
            }
            return;
        }

        self.evict_excess_live_web_tabs(max_live.saturating_sub(1), Some(tab_id));
        self.touch_web_lru(tab_id);

        let nav_target = if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.lifecycle = WebLifecycleState::Live;
            tab.last_active_ms = now_ms;
            let url = tab.url.trim().to_owned();
            let incognito = tab.incognito;
            if !url.is_empty() {
                tab.load_status = WebLoadStatus::Loading;
                tab.is_loading = true;
            }
            let _ = self.db.upsert_web_tab(tab);
            (!url.is_empty()).then_some((url, incognito))
        } else {
            None
        };

        if let Some((url, incognito)) = nav_target {
            if let Err(err) = validate_web_url(&url) {
                if let Some(tab) = self.web_tabs.get_mut(tab_id) {
                    tab.is_loading = false;
                    tab.load_status = WebLoadStatus::BlockedUrl {
                        reason: err.to_string(),
                    };
                }
                return;
            }
            let (width, height, scale_factor) = self.current_viewport_metrics();
            self.send_web_runtime_command(WebViewerCommand::Navigate {
                tab_id: tab_id.to_owned(),
                url,
                incognito,
                width,
                height,
                scale_factor,
            });
        }
    }

    fn touch_web_lru(&mut self, tab_id: &str) {
        self.web_lru_live_order.retain(|id| id != tab_id);
        self.web_lru_live_order.push(tab_id.to_owned());
    }

    fn evict_excess_live_web_tabs(&mut self, target_live_cap: usize, protect_id: Option<&str>) {
        while self.web_lru_live_order.len() > target_live_cap {
            let Some(pos) = self
                .web_lru_live_order
                .iter()
                .position(|id| protect_id != Some(id.as_str()))
            else {
                break;
            };
            let victim_id = self.web_lru_live_order.remove(pos);
            self.web_live_frames.remove(&victim_id);
            if let Some(victim) = self.web_tabs.get_mut(&victim_id) {
                victim.lifecycle = WebLifecycleState::Hibernated;
                victim.is_loading = false;
                let _ = self.db.upsert_web_tab(victim);
            }
            self.send_web_runtime_command(WebViewerCommand::CloseTab {
                tab_id: victim_id,
            });
        }
    }

    pub fn navigate_web_tab(&mut self, tab_id: &str, raw_input: &str) -> Result<(), WebUrlError> {
        let Some(tab) = self.web_tabs.get_mut(tab_id) else {
            return Err(WebUrlError::InvalidFormat("unknown web tab".to_owned()));
        };
        tab.address_bar_draft = raw_input.to_owned();
        let parsed = match normalize_address_bar_input(raw_input) {
            Ok(url) => url,
            Err(err) => {
                tab.is_loading = false;
                tab.load_status = WebLoadStatus::BlockedUrl {
                    reason: err.to_string(),
                };
                return Err(err);
            }
        };
        let normalized = parsed.to_string();
        tab.url = normalized.clone();
        tab.address_bar_draft = normalized.clone();
        tab.static_document = None;
        tab.is_loading = true;
        tab.load_status = WebLoadStatus::Loading;
        tab.last_active_ms = Utc::now().timestamp_millis();
        let incognito = tab.incognito;
        let was_live = tab.lifecycle == WebLifecycleState::Live;
        let _ = self.db.upsert_web_tab(tab);
        self.auto_opened_live_view_tabs.retain(|_, v| v != tab_id);

        if !was_live {
            self.activate_web_tab_in_store(tab_id);
        } else {
            self.touch_web_lru(tab_id);
            let (width, height, scale_factor) = self.current_viewport_metrics();
            self.send_web_runtime_command(WebViewerCommand::Navigate {
                tab_id: tab_id.to_owned(),
                url: normalized,
                incognito,
                width,
                height,
                scale_factor,
            });
        }
        Ok(())
    }

    pub fn web_go_back(&mut self, tab_id: &str) {
        if self.web_tabs.contains_key(tab_id) {
            self.send_web_runtime_command(WebViewerCommand::GoBack {
                tab_id: tab_id.to_owned(),
            });
        }
    }

    pub fn web_go_forward(&mut self, tab_id: &str) {
        if self.web_tabs.contains_key(tab_id) {
            self.send_web_runtime_command(WebViewerCommand::GoForward {
                tab_id: tab_id.to_owned(),
            });
        }
    }

    pub fn web_reload(&mut self, tab_id: &str) {
        if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            if tab.lifecycle != WebLifecycleState::Live {
                self.activate_web_tab_in_store(tab_id);
                return;
            }
            tab.is_loading = true;
            tab.load_status = WebLoadStatus::Loading;
            self.send_web_runtime_command(WebViewerCommand::Reload {
                tab_id: tab_id.to_owned(),
            });
        }
    }

    pub fn web_stop(&mut self, tab_id: &str) {
        if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.is_loading = false;
            self.send_web_runtime_command(WebViewerCommand::Stop {
                tab_id: tab_id.to_owned(),
            });
        }
    }

    pub fn set_web_zoom(&mut self, tab_id: &str, zoom: f64) {
        let clamped = (zoom * 100.0).round().clamp(50.0, 200.0) / 100.0;
        let is_live = if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.zoom_factor = clamped;
            let _ = self.db.upsert_web_tab(tab);
            tab.lifecycle == WebLifecycleState::Live
        } else {
            return;
        };
        if is_live {
            self.send_web_runtime_command(WebViewerCommand::SetZoom {
                tab_id: tab_id.to_owned(),
                zoom: clamped,
            });
        }
    }

    pub fn send_web_input(&mut self, tab_id: &str, event: WebInputEvent) {
        if self
            .web_tabs
            .get(tab_id)
            .is_some_and(|t| t.lifecycle == WebLifecycleState::Live)
        {
            self.send_web_runtime_command(WebViewerCommand::SendInput {
                tab_id: tab_id.to_owned(),
                event,
            });
        }
    }

    pub fn toggle_web_incognito(&mut self, tab_id: &str) {
        let Some(tab) = self.web_tabs.get(tab_id) else {
            return;
        };
        let was_live = tab.lifecycle == WebLifecycleState::Live;
        if was_live {
            self.send_web_runtime_command(WebViewerCommand::CloseTab {
                tab_id: tab_id.to_owned(),
            });
        }
        self.web_live_frames.remove(tab_id);
        let reload_url = if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.incognito = !tab.incognito;
            tab.console_entries.clear();
            tab.unread_error_count = 0;
            tab.last_snapshot_png = None;
            tab.can_go_back = false;
            tab.can_go_forward = false;
            let _ = self.db.upsert_web_tab(tab);
            if was_live && !tab.url.trim().is_empty() {
                tab.is_loading = true;
                tab.load_status = WebLoadStatus::Loading;
                Some((tab.url.clone(), tab.incognito))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((url, incognito)) = reload_url {
            let (width, height, scale_factor) = self.current_viewport_metrics();
            self.send_web_runtime_command(WebViewerCommand::Navigate {
                tab_id: tab_id.to_owned(),
                url,
                incognito,
                width,
                height,
                scale_factor,
            });
        }
    }

    pub fn clear_web_browsing_data(&mut self) {
        let non_incognito_live: Vec<WebTabId> = self
            .web_tabs
            .values()
            .filter(|t| !t.incognito && t.lifecycle == WebLifecycleState::Live)
            .map(|t| t.id.clone())
            .collect();
        for id in non_incognito_live {
            self.send_web_runtime_command(WebViewerCommand::CloseTab {
                tab_id: id.clone(),
            });
            self.web_live_frames.remove(&id);
            self.web_lru_live_order.retain(|x| x != &id);
            if let Some(tab) = self.web_tabs.get_mut(&id) {
                tab.lifecycle = WebLifecycleState::Hibernated;
                tab.is_loading = false;
                tab.last_snapshot_png = None;
                let _ = self.db.upsert_web_tab(tab);
            }
        }
        for tab in self.web_tabs.values_mut() {
            if !tab.incognito {
                tab.last_snapshot_png = None;
            }
        }
        let _ = self.db.clear_all_web_tab_snapshots();
        if !self.web_runtime.has_started_worker() {
            let profile_dir = self.web_profile_dir();
            if profile_dir.exists() {
                let _ = std::fs::remove_dir_all(&profile_dir);
            }
        }
        self.send_web_runtime_command(WebViewerCommand::ClearBrowsingData);
        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Success,
            tr(
                locale,
                "Cleared embedded browser cookies & cache",
                "已清除内嵌浏览器缓存与登录态",
            ),
            None,
        );
    }

    pub fn toggle_web_console_drawer(&mut self, tab_id: &str) {
        if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.console_drawer_open = !tab.console_drawer_open;
            if tab.console_drawer_open {
                tab.unread_error_count = 0;
            }
        }
    }

    pub fn clear_web_console(&mut self, tab_id: &str) {
        if let Some(tab) = self.web_tabs.get_mut(tab_id) {
            tab.console_entries.clear();
            tab.unread_error_count = 0;
        }
    }

    pub fn push_web_console_entry(&mut self, tab_id: &str, entry: WebConsoleEntry) {
        let Some(tab) = self.web_tabs.get_mut(tab_id) else {
            return;
        };
        if tab.console_entries.len() >= WEB_CONSOLE_RING_CAP {
            let excess = tab.console_entries.len() + 1 - WEB_CONSOLE_RING_CAP;
            tab.console_entries.drain(..excess);
        }
        if !tab.console_drawer_open && entry.level.is_error_or_exception() {
            tab.unread_error_count = tab.unread_error_count.saturating_add(1);
        }
        tab.console_entries.push(entry);
    }

    pub fn close_web_tab(&mut self, tab_id: &str) {
        let Some(thread_id) = self.web_tabs.get(tab_id).map(|t| t.thread_id.clone()) else {
            return;
        };
        if self.active_thread_id.as_deref() == Some(thread_id.as_str()) {
            self.close_dock_item(&DockItem::Web(tab_id.to_owned()));
        } else {
            self.cleanup_closed_web_tab(tab_id);
            self.remove_dock_item_without_restoring(&thread_id, &DockItem::Web(tab_id.to_owned()));
        }
    }

    pub(crate) fn cleanup_closed_web_tab(&mut self, tab_id: &str) {
        self.auto_opened_live_view_tabs.retain(|_, v| v != tab_id);
        if let Some(removed) = self.web_tabs.remove(tab_id) {
            self.web_lru_live_order.retain(|id| id != tab_id);
            self.web_live_frames.remove(tab_id);
            if removed.lifecycle == WebLifecycleState::Live {
                self.send_web_runtime_command(WebViewerCommand::CloseTab {
                    tab_id: tab_id.to_owned(),
                });
            }
            let _ = self.db.delete_web_tab(tab_id);
        }
    }

    pub(crate) fn close_web_tabs_for_thread(&mut self, thread_id: &str) {
        let ids: Vec<WebTabId> = self
            .web_tabs
            .values()
            .filter(|t| t.thread_id == thread_id)
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            if let Some(removed) = self.web_tabs.remove(&id) {
                self.web_lru_live_order.retain(|x| x != &id);
                self.web_live_frames.remove(&id);
                if removed.lifecycle == WebLifecycleState::Live {
                    self.send_web_runtime_command(WebViewerCommand::CloseTab { tab_id: id });
                }
            }
        }
        let _ = self.db.delete_web_tabs_for_thread(thread_id);
    }

    pub fn open_web_tab_in_system_browser(&mut self, tab_id: &str) {
        let Some(url) = self.web_tabs.get(tab_id).map(|t| t.url.clone()) else {
            return;
        };
        if validate_web_url(&url).is_err() {
            return;
        }
        if let Err(err) = open::that_detached(&url) {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Could not open system browser", "无法在系统浏览器中打开"),
                Some(err.to_string()),
            );
        }
    }

    /// Quotes the tab's title and URL into the chat composer as a `ContextChipKind::WebPage`.
    pub fn quote_web_url_to_composer(&mut self, tab_id: &str) -> bool {
        let Some((title, url)) = self
            .web_tabs
            .get(tab_id)
            .filter(|t| !t.url.trim().is_empty())
            .map(|t| (t.display_title().to_owned(), t.url.clone()))
        else {
            return false;
        };
        self.add_composer_chip(ContextChipKind::WebPage, &title, &url);
        true
    }

    /// Saves the active web tab's cached PNG snapshot to disk and attaches it as `ContextChipKind::Image`.
    pub fn send_web_screenshot_to_composer(&mut self, tab_id: &str) -> Result<PathBuf, String> {
        let Some(png) = self
            .web_tabs
            .get(tab_id)
            .and_then(|t| t.last_snapshot_png.as_ref())
            .filter(|bytes| !bytes.is_empty())
            .cloned()
        else {
            return Err("No screenshot snapshot is available yet for this web tab.".to_owned());
        };
        let dir = self
            .config_path
            .parent()
            .map(|p| p.join("pasted-images"))
            .unwrap_or_else(|| std::env::temp_dir().join("qioqio-desktop-pasted-images"));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create pasted-images dir: {e}"))?;
        let filename = format!(
            "web-shot-{}-{}.png",
            Utc::now().format("%Y%m%d-%H%M%S"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let path = dir.join(filename);
        std::fs::write(&path, &png).map_err(|e| format!("write web screenshot: {e}"))?;
        self.add_composer_files(std::slice::from_ref(&path));
        Ok(path)
    }

    /// Formats up to 20 recent `Error` / `Exception` console entries into a composer `Paste` chip.
    pub fn send_web_console_errors_to_composer(&mut self, tab_id: &str) -> Option<String> {
        let tab = self.web_tabs.get(tab_id)?;
        let errors: Vec<&WebConsoleEntry> = tab
            .console_entries
            .iter()
            .filter(|entry| entry.level.is_error_or_exception())
            .rev()
            .take(20)
            .collect();
        if errors.is_empty() {
            return None;
        }
        let mut lines = vec![format!("Console errors from {}:", tab.url)];
        for entry in errors.into_iter().rev() {
            let loc = match (&entry.source_url, entry.line, entry.column) {
                (Some(src), Some(line), Some(col)) => format!(" ({src}:{line}:{col})"),
                (Some(src), Some(line), None) => format!(" ({src}:{line})"),
                (Some(src), None, _) => format!(" ({src})"),
                _ => String::new(),
            };
            lines.push(format!("- [{:?}] {}{}", entry.level, entry.message, loc));
        }
        let formatted = lines.join("\n");
        self.add_composer_chip(ContextChipKind::Paste, "Web Console Errors", &formatted);
        Some(formatted)
    }

    pub fn sync_web_viewer_settings(&mut self) {
        let prev_effective = self.web_runtime.effective_backend_kind();
        self.config.web_viewer.sanitize();
        let max_live = self.config.web_viewer.max_live_pages;
        self.evict_excess_live_web_tabs(max_live, None);
        let mut profile = self
            .config
            .web_profile_config(self.config.web_viewer.default_incognito);
        profile.profile_dir = self.web_profile_dir();
        self.send_web_runtime_command(WebViewerCommand::Configure { profile });
        let next_effective = self.web_runtime.effective_backend_kind();
        if prev_effective != next_effective {
            let live_tabs: Vec<(String, String, bool)> = self
                .web_tabs
                .values()
                .filter(|t| {
                    t.lifecycle == WebLifecycleState::Live && !t.url.trim().is_empty()
                })
                .map(|t| (t.id.clone(), t.url.clone(), t.incognito))
                .collect();
            let (width, height, scale_factor) = self.current_viewport_metrics();
            for (tab_id, url, incognito) in live_tabs {
                self.web_live_frames.remove(&tab_id);
                if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.is_loading = true;
                    tab.load_status = WebLoadStatus::Loading;
                    tab.active_backend = Some(next_effective);
                    tab.static_document = None;
                }
                self.send_web_runtime_command(WebViewerCommand::Navigate {
                    tab_id,
                    url,
                    incognito,
                    width,
                    height,
                    scale_factor,
                });
            }
        }
    }

    pub fn handle_web_backend_event(&mut self, event: WebBackendEvent) {
        match event {
            WebBackendEvent::Navigated {
                tab_id,
                url,
                title,
                can_go_back,
                can_go_forward,
            } => {
                if validate_web_url(&url).is_err() {
                    if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                        tab.is_loading = false;
                        tab.load_status = WebLoadStatus::BlockedUrl {
                            reason: format!("Blocked navigation to non-HTTP(S) URL: {url}"),
                        };
                    }
                    return;
                }
                let sync_info = if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.url = url.clone();
                    tab.address_bar_draft = url;
                    if !title.trim().is_empty() {
                        tab.title = title;
                    }
                    tab.can_go_back = can_go_back;
                    tab.can_go_forward = can_go_forward;
                    tab.is_loading = false;
                    tab.load_status = WebLoadStatus::Ready;
                    let _ = self.db.upsert_web_tab(tab);
                    (!tab.title.trim().is_empty())
                        .then(|| (tab.thread_id.clone(), tab.url.clone(), tab.title.clone()))
                } else {
                    None
                };
                if let Some((tid, nav_url, nav_title)) = sync_info {
                    self.sync_live_view_title_from_web_tab(&tid, &nav_url, &nav_title);
                }
            }
            WebBackendEvent::TitleChanged { tab_id, title } => {
                let sync_info = if let Some(tab) = self.web_tabs.get_mut(&tab_id)
                    && !title.trim().is_empty()
                {
                    tab.title = title;
                    let _ = self.db.upsert_web_tab(tab);
                    Some((tab.thread_id.clone(), tab.url.clone(), tab.title.clone()))
                } else {
                    None
                };
                if let Some((tid, nav_url, nav_title)) = sync_info {
                    self.sync_live_view_title_from_web_tab(&tid, &nav_url, &nav_title);
                }
            }
            WebBackendEvent::LoadingChanged { tab_id, is_loading } => {
                if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.is_loading = is_loading;
                    if is_loading {
                        tab.load_status = WebLoadStatus::Loading;
                    } else if matches!(tab.load_status, WebLoadStatus::Loading) {
                        tab.load_status = WebLoadStatus::Ready;
                    }
                }
            }
            WebBackendEvent::FrameReady {
                tab_id,
                frame,
                png_bytes,
            } => {
                if !self.web_tabs.contains_key(&tab_id) {
                    return;
                }
                if let Some(img) = frame.to_render_image() {
                    self.web_live_frames.insert(tab_id.clone(), img);
                }
                if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    if let Some(bytes) = png_bytes {
                        tab.last_snapshot_png = Some(bytes);
                    }
                    tab.active_backend = Some(WebBackendKind::Cdp);
                    if matches!(tab.load_status, WebLoadStatus::Loading | WebLoadStatus::Idle) {
                        tab.load_status = WebLoadStatus::Ready;
                    }
                }
            }
            WebBackendEvent::ConsoleEvent { tab_id, entry } => {
                self.push_web_console_entry(&tab_id, entry);
            }
            WebBackendEvent::OpenNewTab { opener_tab_id, url } => {
                let Ok(parsed) = validate_web_url(&url) else {
                    return;
                };
                let opener_thread = self
                    .web_tabs
                    .get(&opener_tab_id)
                    .map(|t| (t.thread_id.clone(), t.incognito));
                let Some((thread_id, opener_incognito)) = opener_thread else {
                    return;
                };
                let id = Uuid::new_v4().to_string();
                let now_ms = Utc::now().timestamp_millis();
                let normalized = parsed.to_string();
                let title = parsed.host_str().unwrap_or("Web").to_owned();
                let tab = WebTabState {
                    id: id.clone(),
                    thread_id: thread_id.clone(),
                    position: self.next_web_tab_position(&thread_id),
                    url: normalized.clone(),
                    address_bar_draft: normalized,
                    title,
                    lifecycle: WebLifecycleState::Dormant,
                    load_status: WebLoadStatus::Idle,
                    incognito: opener_incognito,
                    can_go_back: false,
                    can_go_forward: false,
                    is_loading: false,
                    zoom_factor: 1.0,
                    console_drawer_open: false,
                    console_entries: Vec::new(),
                    unread_error_count: 0,
                    last_snapshot_png: None,
                    last_active_ms: now_ms,
                    static_document: None,
                    active_backend: None,
                };
                let _ = self.db.upsert_web_tab(&tab);
                self.web_tabs.insert(id.clone(), tab);
                if self.active_thread_id.as_deref() == Some(thread_id.as_str()) {
                    self.activate_web_tab(&id);
                } else {
                    self.seed_lazy_web_dock_item(&thread_id, &id);
                }
            }
            WebBackendEvent::StaticDocumentReady { tab_id, doc } => {
                let sync_info = if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.url = doc.url.clone();
                    tab.address_bar_draft = doc.url.clone();
                    if !doc.title.trim().is_empty() {
                        tab.title = doc.title.clone();
                    }
                    tab.static_document = Some(doc);
                    tab.is_loading = false;
                    tab.load_status = WebLoadStatus::StaticFallback;
                    tab.active_backend = Some(WebBackendKind::StaticReader);
                    let _ = self.db.upsert_web_tab(tab);
                    (!tab.title.trim().is_empty())
                        .then(|| (tab.thread_id.clone(), tab.url.clone(), tab.title.clone()))
                } else {
                    None
                };
                if let Some((tid, nav_url, nav_title)) = sync_info {
                    self.sync_live_view_title_from_web_tab(&tid, &nav_url, &nav_title);
                }
            }
            WebBackendEvent::LoadFailed {
                tab_id,
                url: _,
                error,
            } => {
                if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.is_loading = false;
                    tab.load_status = WebLoadStatus::Error { message: error };
                }
            }
            WebBackendEvent::MissingBrowser { tab_id, guidance } => {
                let locale = self.active_locale();
                let localized_guidance = if locale == Locale::ZhCn
                    && (guidance.trim().is_empty()
                        || guidance == qioqio_tools::chromium_install_guidance("en-US"))
                {
                    qioqio_tools::chromium_install_guidance("zh-CN")
                } else {
                    guidance
                };
                if let Some(tab) = self.web_tabs.get_mut(&tab_id) {
                    tab.is_loading = false;
                    tab.load_status = WebLoadStatus::MissingBrowser {
                        guidance: localized_guidance,
                    };
                }
            }
        }
    }

    pub(super) fn restore_lazy_web_tabs_from_db(&mut self) {
        let Ok(tabs) = self.db.load_all_web_tabs() else {
            return;
        };
        for tab in tabs {
            let tid = tab.thread_id.clone();
            let id = tab.id.clone();
            self.web_tabs.insert(id.clone(), tab);
            self.seed_lazy_web_dock_item(&tid, &id);
        }
    }
}

/// Extracts loopback HTTP/HTTPS UI URLs (including wildcard `0.0.0.0` and `[::]`
/// normalized to `127.0.0.1`) from arbitrary assistant, tool, or background job text,
/// excluding internal control-plane ports, template variables, parameterized query probes,
/// raw API/static-file endpoints, and deduplicating by canonical origin (preferring shorter/root paths).
pub(crate) fn extract_loopback_http_urls(text: &str, excluded_ports: &[u16]) -> Vec<String> {
    const PREFIXES: [&str; 10] = [
        "http://127.0.0.1:",
        "https://127.0.0.1:",
        "http://localhost:",
        "https://localhost:",
        "http://[::1]:",
        "https://[::1]:",
        "http://0.0.0.0:",
        "https://0.0.0.0:",
        "http://[::]:",
        "https://[::]:",
    ];
    const NON_UI_EXTENSIONS: [&str; 22] = [
        ".json", ".jsonl", ".txt", ".log", ".xml", ".csv", ".css", ".js", ".mjs", ".map", ".svg",
        ".png", ".jpg", ".jpeg", ".gif", ".ico", ".webp", ".woff", ".woff2", ".wasm", ".pdf",
        ".zip",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut origin_index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let bytes = text.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let next = PREFIXES
            .iter()
            .filter_map(|p| text[cursor..].find(p).map(|off| (cursor + off, p.len())))
            .min_by_key(|(pos, _)| *pos);
        let Some((start, prefix_len)) = next else {
            break;
        };
        // Start delimiter scanning after the matched prefix so IPv6 brackets (`[::1]`, `[::]`)
        // are not treated as closing/stopping delimiters.
        let mut end = start + prefix_len;
        for (off, ch) in text[start + prefix_len..].char_indices() {
            if ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '\\'
                )
            {
                break;
            }
            end = start + prefix_len + off + ch.len_utf8();
        }
        let raw = text[start..end].trim_end_matches([
            '.', ',', ';', ':', '!', '?', '。', '，', '；', '）', '】',
        ]);
        if !raw.contains('$')
            && let Ok(normalized) = crate::domain::normalize_live_view_url(raw)
            && let Ok(parsed) = url::Url::parse(&normalized)
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && let Some(port) = parsed.port()
            && !excluded_ports.contains(&port)
        {
            let lower_path = parsed.path().to_ascii_lowercase();
            let is_non_ui = lower_path.starts_with("/api/")
                || lower_path == "/api"
                || lower_path == "/health"
                || lower_path == "/healthz"
                || lower_path == "/metrics"
                || lower_path.ends_with(".tar.gz")
                || lower_path.ends_with(".tar")
                || lower_path.ends_with(".gz")
                || NON_UI_EXTENSIONS.iter().any(|ext| lower_path.ends_with(ext));
            if !is_non_ui {
                let origin = crate::domain::live_view_origin_key(&normalized)
                    .unwrap_or_else(|| normalized.clone());
                if let Some(&idx) = origin_index.get(&origin) {
                    if normalized.len() < out[idx].len() {
                        out[idx] = normalized;
                    }
                } else {
                    origin_index.insert(origin, out.len());
                    out.push(normalized);
                }
            }
        }
        cursor = end.max(start + 7);
    }
    out
}

impl AppState {
    /// Inspects live turn text/tool/background-job output for newly mentioned loopback HTTP(S)
    /// UI URLs, verifies reachability asynchronously (HTML response + optional `<title>`), and
    /// registers the verified URL as a Live View (opening the right-dock Web panel only for the
    /// thread's first Live View when the Web dock isn't already open).
    pub fn maybe_auto_open_loopback_web_preview(
        &mut self,
        thread_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if !super::live_views::has_loopback_url_hint(text) {
            return;
        }
        let candidates = self.store.take_unprobed_loopback_preview_urls(thread_id, text);
        if candidates.is_empty() {
            return;
        }
        let rt = self.store.runtime.clone();
        let tid = thread_id.to_owned();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            for url in candidates {
                let probe_url = url.clone();
                let (reachable, page_title) = rt
                    .spawn(async move {
                        super::live_views::probe_live_view_endpoint(&probe_url, true).await
                    })
                    .await
                    .unwrap_or((false, None));
                if !reachable {
                    continue;
                }
                let _ = weak.update(cx, |this, cx| {
                    if this.store.is_live_view_dismissed(&tid, &url) {
                        return;
                    }
                    if this
                        .store
                        .register_live_view_for_thread(
                            &tid,
                            &url,
                            page_title.as_deref(),
                            None,
                            crate::domain::LiveViewSource::AutoDiscovered,
                            crate::domain::LiveViewHealth::Online,
                            None,
                        )
                        .is_ok()
                    {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DecodedWebFrame, WebConsoleLevel};
    use crate::infra::logging::TracingRingBuffer;

    fn test_store(dir: &tempfile::TempDir) -> DesktopStore {
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let cfg_path = dir.path().join("desktop.toml");
        let db_path = dir.path().join("desktop.db");
        let mut store = DesktopStore::bootstrap(
            rt,
            cfg_path,
            db_path,
            true,
            TracingRingBuffer::default(),
        );
        // Ensure a thread exists even if preset had none, and reset web tabs cleanly.
        if store.active_thread_id.is_none() {
            store.create_thread(None, Some("Test Thread".into()));
        }
        store
    }

    #[test]
    fn lazy_restore_populates_dormant_tabs_without_starting_backend() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("desktop.toml");
        let db_path = dir.path().join("desktop.db");
        let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());

        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let thread_id = snapshot.threads[0].id.clone();
        {
            let db = DesktopDb::open_file(&db_path).unwrap();
            db.seed_snapshot(&snapshot).unwrap();
            db.upsert_web_tab(&WebTabState {
                id: "lazy-1".into(),
                thread_id: thread_id.clone(),
                position: 0,
                url: "https://example.com/lazy".into(),
                address_bar_draft: "https://example.com/lazy".into(),
                title: "Lazy Page".into(),
                lifecycle: WebLifecycleState::Live,
                load_status: WebLoadStatus::Ready,
                incognito: false,
                can_go_back: false,
                can_go_forward: false,
                is_loading: false,
                zoom_factor: 1.0,
                console_drawer_open: false,
                console_entries: Vec::new(),
                unread_error_count: 0,
                last_snapshot_png: Some(vec![1, 2, 3]),
                last_active_ms: 100,
                static_document: None,
                active_backend: None,
            })
            .unwrap();
        }

        let mut store = DesktopStore::bootstrap(
            rt,
            cfg_path,
            db_path,
            false,
            TracingRingBuffer::default(),
        );
        let tab = store.web_tabs.get("lazy-1").expect("lazy-1 restored");
        assert_eq!(tab.lifecycle, WebLifecycleState::Dormant);
        assert!(!store.web_runtime.has_started_worker());
        assert!(store.web_runtime.dispatched_commands().is_empty());

        // Switching to the owning thread while dock is closed keeps the tab Dormant.
        store.right_dock_open = false;
        store.select_thread(&thread_id);
        assert_eq!(
            store.web_tabs.get("lazy-1").unwrap().lifecycle,
            WebLifecycleState::Dormant
        );
        assert!(!store.web_runtime.has_started_worker());

        // Clicking/activating the tab wakes it to Live and issues Navigate.
        store.activate_web_tab("lazy-1");
        assert_eq!(
            store.web_tabs.get("lazy-1").unwrap().lifecycle,
            WebLifecycleState::Live
        );
        assert!(store.web_runtime.has_started_worker());
    }

    #[test]
    fn lru_pool_evicts_oldest_to_hibernated_preserving_snapshot_and_reactivates() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let mut ids = Vec::new();
        for i in 0..5 {
            let id = store
                .open_web_url(&format!("https://example.com/{i}"), OpenWebTabMode::AlwaysNew)
                .unwrap();
            store.handle_web_backend_event(WebBackendEvent::FrameReady {
                tab_id: id.clone(),
                frame: DecodedWebFrame::from_rgba(2, 2, vec![255; 16]),
                png_bytes: Some(vec![10, 20, i as u8]),
            });
            ids.push(id);
        }

        assert_eq!(store.web_lru_live_order.len(), 4);
        assert_eq!(
            store.web_tabs.get(&ids[0]).unwrap().lifecycle,
            WebLifecycleState::Hibernated
        );
        assert_eq!(
            store.web_tabs.get(&ids[0]).unwrap().last_snapshot_png.as_deref(),
            Some(&[10, 20, 0][..])
        );
        assert!(store.web_live_frame(&ids[0]).is_none());
        assert_eq!(
            store.web_tabs.get(&ids[1]).unwrap().lifecycle,
            WebLifecycleState::Live
        );

        // Reactivating ids[0] evicts ids[1] and promotes ids[0] to MRU.
        store.activate_web_tab(&ids[0]);
        assert_eq!(
            store.web_tabs.get(&ids[0]).unwrap().lifecycle,
            WebLifecycleState::Live
        );
        assert_eq!(
            store.web_tabs.get(&ids[1]).unwrap().lifecycle,
            WebLifecycleState::Hibernated
        );
        assert_eq!(store.web_lru_live_order.last(), Some(&ids[0]));
    }

    #[test]
    fn incognito_toggle_console_ring_cap_and_composer_injection_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let id = store
            .open_web_url("localhost:3000/app", OpenWebTabMode::AlwaysNew)
            .unwrap();
        assert_eq!(store.web_tabs.get(&id).unwrap().url, "http://localhost:3000/app");

        // Blocked scheme sets BlockedUrl status and returns error.
        let blocked = store.navigate_web_tab(&id, "javascript:alert(1)");
        assert!(blocked.is_err());
        assert!(matches!(
            store.web_tabs.get(&id).unwrap().load_status,
            WebLoadStatus::BlockedUrl { .. }
        ));

        // Console ring cap = 200.
        for i in 0..225 {
            store.push_web_console_entry(
                &id,
                WebConsoleEntry {
                    id: format!("c-{i}"),
                    level: if i % 2 == 0 {
                        WebConsoleLevel::Error
                    } else {
                        WebConsoleLevel::Exception
                    },
                    message: format!("boom {i}"),
                    source_url: Some("http://localhost:3000/app.js".into()),
                    line: Some(i),
                    column: Some(1),
                    stack: None,
                    timestamp_ms: i as i64,
                },
            );
        }
        assert_eq!(
            store.web_tabs.get(&id).unwrap().console_entries.len(),
            WEB_CONSOLE_RING_CAP
        );

        // Composer injection actions.
        assert!(store.quote_web_url_to_composer(&id));
        let formatted_errs = store
            .send_web_console_errors_to_composer(&id)
            .expect("console errors");
        assert!(formatted_errs.contains("boom 224"));
        assert!(!formatted_errs.contains("boom 0"));

        store.handle_web_backend_event(WebBackendEvent::FrameReady {
            tab_id: id.clone(),
            frame: DecodedWebFrame::from_rgba(1, 1, vec![0, 0, 0, 255]),
            png_bytes: Some(vec![137, 80, 78, 71, 13, 10, 26, 10]),
        });
        let shot_path = store.send_web_screenshot_to_composer(&id).unwrap();
        assert!(shot_path.is_file());
        assert!(
            store
                .composer_chips
                .iter()
                .any(|c| c.kind == ContextChipKind::WebPage)
        );
        assert!(
            store
                .composer_chips
                .iter()
                .any(|c| c.kind == ContextChipKind::Image)
        );

        // Incognito toggle wipes console & snapshot and reloads.
        store.toggle_web_incognito(&id);
        let tab = store.web_tabs.get(&id).unwrap();
        assert!(tab.incognito);
        assert!(tab.console_entries.is_empty());
        assert!(tab.last_snapshot_png.is_none());

        // Clear console works cleanly.
        store.push_web_console_entry(
            &id,
            WebConsoleEntry {
                id: "c-after".into(),
                level: WebConsoleLevel::Error,
                message: "after".into(),
                source_url: None,
                line: None,
                column: None,
                stack: None,
                timestamp_ms: 1,
            },
        );
        store.clear_web_console(&id);
        assert!(store.web_tabs.get(&id).unwrap().console_entries.is_empty());
    }

    #[test]
    fn thread_isolation_delete_cleanup_and_webpage_chip_submission_formatting() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let t1 = store.create_thread(None, Some("Thread One".into()));
        let t2 = store.create_thread(None, Some("Thread Two".into()));

        store.select_thread(&t1);
        let w1 = store
            .open_web_url("https://example.com/one", OpenWebTabMode::AlwaysNew)
            .unwrap();
        assert_eq!(store.active_thread_web_tabs().len(), 1);
        assert!(store.quote_web_url_to_composer(&w1));
        let (_, _, prompt) = store
            .submit_composer_text("summarize this")
            .expect("submitted turn");
        assert!(
            prompt.contains("[Web: example.com (https://example.com/one)]"),
            "unexpected prompt header: {prompt}"
        );

        store.select_thread(&t2);
        assert!(store.active_thread_web_tabs().is_empty());
        let w2 = store
            .open_web_url("https://example.com/two", OpenWebTabMode::AlwaysNew)
            .unwrap();
        assert_eq!(store.active_thread_web_tabs().len(), 1);

        // Deleting thread t1 removes w1 from store, LRU, and SQLite while leaving w2 intact.
        store.delete_thread(&t1);
        assert!(!store.web_tabs.contains_key(&w1));
        assert!(!store.web_lru_live_order.contains(&w1));
        assert!(store.web_tabs.contains_key(&w2));
        assert_eq!(store.db.load_all_web_tabs().unwrap().len(), 1);
    }

    struct BackendOverrideGuard;
    impl Drop for BackendOverrideGuard {
        fn drop(&mut self) {
            TEST_EFFECTIVE_WEB_BACKEND_OVERRIDE.with(|c| c.set(None));
        }
    }

    #[test]
    fn wkwebview_mode_does_not_dispatch_live_commands_to_web_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        TEST_EFFECTIVE_WEB_BACKEND_OVERRIDE.with(|c| c.set(Some(WebBackendKind::WkWebView)));
        let _guard = BackendOverrideGuard;

        assert_eq!(store.effective_web_backend_kind(), WebBackendKind::WkWebView);

        let id = store
            .open_web_url("https://example.com/wk", OpenWebTabMode::AlwaysNew)
            .unwrap();
        store.navigate_web_tab(&id, "https://example.com/wk2").unwrap();
        store.web_reload(&id);
        store.web_stop(&id);
        store.web_go_back(&id);
        store.web_go_forward(&id);
        store.set_web_viewport_bounds(800, 600, 2.0);
        store.send_web_input(
            &id,
            WebInputEvent::MouseMove {
                x: 10.0,
                y: 20.0,
                modifiers: Default::default(),
            },
        );
        store.toggle_web_incognito(&id);
        store.close_web_tab(&id);

        assert!(
            !store.web_runtime.has_started_worker(),
            "WkWebView live operations must not start background web_runtime worker"
        );
        assert!(
            store.web_runtime.dispatched_commands().is_empty(),
            "expected zero live commands queued on web_runtime in WkWebView mode, got {:?}",
            store.web_runtime.dispatched_commands()
        );

        // Explicit StaticReader / Configure / ClearBrowsingData remain routable via web_runtime.
        store.sync_web_viewer_settings();
        store.clear_web_browsing_data();
        let cmds = store.web_runtime.dispatched_commands();
        assert!(matches!(cmds[0], WebViewerCommand::Configure { .. }));
        assert!(matches!(cmds[1], WebViewerCommand::ClearBrowsingData));
    }

    #[gpui_kit::test]
    fn remote_delete_thread_cleans_up_web_tabs_lru_frames_and_dock(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;

        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let t1 = store.create_thread(None, Some("Remote Target".into()));
        let t2 = store.create_thread(None, Some("Survivor".into()));

        store.select_thread(&t2);
        let w2 = store
            .open_web_url("https://example.com/keep", OpenWebTabMode::AlwaysNew)
            .unwrap();

        store.select_thread(&t1);
        let w1 = store
            .open_web_url("https://example.com/drop", OpenWebTabMode::AlwaysNew)
            .unwrap();
        store.handle_web_backend_event(WebBackendEvent::FrameReady {
            tab_id: w1.clone(),
            frame: DecodedWebFrame::from_rgba(2, 2, vec![255; 16]),
            png_bytes: Some(vec![137, 80, 78, 71]),
        });
        store.web_expanded = true;

        let app_state = cx.new(|_| AppState::new(store));
        app_state.update(cx, |state, cx| {
            state
                .execute_remote_delete_thread(&t1, cx)
                .expect("remote delete succeeds");
        });

        app_state.read_with(cx, |state, _| {
            assert!(!state.store.web_tabs.contains_key(&w1));
            assert!(!state.store.web_lru_live_order.contains(&w1));
            assert!(state.store.web_live_frame(&w1).is_none());
            assert!(!state.store.web_expanded);
            assert_eq!(state.store.active_thread_id.as_deref(), Some(t2.as_str()));
            assert!(state.store.web_tabs.contains_key(&w2));
            let db_tabs = state.store.db.load_all_web_tabs().unwrap();
            assert_eq!(db_tabs.len(), 1);
            assert_eq!(db_tabs[0].id, w2);
        });
    }

    #[test]
    fn extract_loopback_http_urls_filters_control_ports_and_api_paths() {
        let sample = "Monitor ready at http://127.0.0.1:8788 (health: http://127.0.0.1:8788/api/health), \
                      gateway http://127.0.0.1:18082/, dev http://localhost:3000/dashboard., \
                      wild http://0.0.0.0:9009/ui, ipv6 https://[::]:8443/live, external https://example.com.";
        let urls = extract_loopback_http_urls(sample, &[18082, 18086]);
        assert_eq!(
            urls,
            vec![
                "http://127.0.0.1:8788/".to_owned(),
                "http://localhost:3000/dashboard".to_owned(),
                "http://127.0.0.1:9009/ui".to_owned(),
                "https://127.0.0.1:8443/live".to_owned(),
            ]
        );
    }

    #[test]
    fn toggle_web_tab_visibility_switches_open_and_hidden_preserving_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = test_store(&dir);
        let tab_id = store
            .open_web_url("http://127.0.0.1:8788", OpenWebTabMode::ReuseMatchingUrl)
            .unwrap();
        assert!(store.right_dock_open);
        assert_eq!(store.right_dock_tab, RightDockTab::Web);

        // First toggle hides right dock while keeping the tab registered for Summary Panel.
        assert!(!store.toggle_web_tab_visibility(&tab_id));
        assert!(!store.right_dock_open);
        assert_eq!(store.active_thread_web_tabs().len(), 1);

        // Second toggle reopens the right-dock Web panel on the same tab.
        assert!(store.toggle_web_tab_visibility(&tab_id));
        assert!(store.right_dock_open);
        assert_eq!(store.right_dock_tab, RightDockTab::Web);
        assert_eq!(
            store.active_web_tab().map(|t| t.id.as_str()),
            Some(tab_id.as_str())
        );

        // Unprobed dedup returns empty for URLs already registered on the thread.
        let tid = store.active_thread_id.clone().unwrap();
        assert!(
            store
                .take_unprobed_loopback_preview_urls(&tid, "Check http://127.0.0.1:8788")
                .is_empty()
        );
        let fresh =
            store.take_unprobed_loopback_preview_urls(&tid, "New UI: http://127.0.0.1:9001");
        assert_eq!(fresh, vec!["http://127.0.0.1:9001/".to_owned()]);
        assert!(
            store
                .take_unprobed_loopback_preview_urls(&tid, "Repeat: http://127.0.0.1:9001")
                .is_empty()
        );
        // Same origin via subpath or localhost alias must also deduplicate.
        assert!(
            store
                .take_unprobed_loopback_preview_urls(
                    &tid,
                    "Subpath: http://127.0.0.1:9001/login.php http://localhost:9001/admin"
                )
                .is_empty()
        );
    }

    #[test]
    fn extract_loopback_http_urls_filters_templates_queries_static_files_and_dedups_origin() {
        let sample = "curl http://127.0.0.1:8082/$p \
                      http://127.0.0.1:8082/news.php?id=1 \
                      http://127.0.0.1:8082/news.php?id=-1%20union%20select%201 \
                      http://127.0.0.1:8082/uploads/pwn.txt \
                      http://127.0.0.1:8082/login.php \
                      http://localhost:8082/admin/upload.php \
                      http://127.0.0.1:8082/";
        let urls = extract_loopback_http_urls(sample, &[18082, 18086]);
        assert_eq!(urls, vec!["http://127.0.0.1:8082/".to_owned()]);
    }
}
