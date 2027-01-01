//! macOS `WKWebView` (`wry`) host & cross-platform viewport occlusion policy.

use chrono::Utc;
use gpui_kit::{App, Bounds, Pixels};
use serde::Deserialize;
use uuid::Uuid;

use crate::domain::{RightDockTab, WebConsoleEntry, WebConsoleLevel};
use crate::state::{DesktopStore, PrimaryMode};
use crate::ui::popover::has_open_floating_popover;

/// Initialization script injected into `WKWebView` at document start to forward
/// `console.error`, uncaught `error` events, and `unhandledrejection` events over `window.ipc`.
pub const CONSOLE_BRIDGE_INIT_SCRIPT: &str = r#"(function() {
  if (window.__qioqioConsoleBridgeInstalled) { return; }
  window.__qioqioConsoleBridgeInstalled = true;

  function post(payload) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === 'function') {
        window.ipc.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  }

  function formatArg(arg) {
    if (arg instanceof Error) {
      return arg.stack || (arg.name + ': ' + arg.message);
    }
    if (typeof arg === 'string') {
      return arg;
    }
    try {
      return JSON.stringify(arg);
    } catch (_) {
      return String(arg);
    }
  }

  function wrapConsole(orig, kind, level) {
    return function() {
      try {
        var parts = [];
        for (var i = 0; i < arguments.length; i++) {
          parts.push(formatArg(arguments[i]));
        }
        var stack = null;
        for (var j = 0; j < arguments.length; j++) {
          if (arguments[j] instanceof Error && arguments[j].stack) {
            stack = String(arguments[j].stack);
            break;
          }
        }
        post({
          kind: kind,
          level: level,
          message: parts.join(' '),
          source_url: window.location ? String(window.location.href || '') : null,
          line: null,
          column: null,
          stack: stack,
          timestamp_ms: Date.now()
        });
      } catch (_) {}
      if (typeof orig === 'function') {
        return orig.apply(console, arguments);
      }
    };
  }
  console.error = wrapConsole(console.error, 'console_error', 'error');
  console.warn = wrapConsole(console.warn, 'console_warn', 'warn');
  console.log = wrapConsole(console.log, 'console_log', 'log');

  window.addEventListener('error', function(event) {
    try {
      var err = event && event.error;
      post({
        kind: 'error',
        level: 'exception',
        message: (event && event.message) ? String(event.message) : (err ? formatArg(err) : 'Uncaught error'),
        source_url: (event && event.filename) ? String(event.filename) : (window.location ? String(window.location.href || '') : null),
        line: (event && typeof event.lineno === 'number' && event.lineno > 0) ? event.lineno : null,
        column: (event && typeof event.colno === 'number' && event.colno > 0) ? event.colno : null,
        stack: (err && err.stack) ? String(err.stack) : null,
        timestamp_ms: Date.now()
      });
    } catch (_) {}
  });

  window.addEventListener('unhandledrejection', function(event) {
    try {
      var reason = event ? event.reason : undefined;
      post({
        kind: 'unhandledrejection',
        level: 'exception',
        message: reason !== undefined ? ('Unhandled Promise Rejection: ' + formatArg(reason)) : 'Unhandled Promise Rejection',
        source_url: window.location ? String(window.location.href || '') : null,
        line: null,
        column: null,
        stack: (reason instanceof Error && reason.stack) ? String(reason.stack) : null,
        timestamp_ms: Date.now()
      });
    } catch (_) {}
  });
})();"#;

#[derive(Debug, Deserialize)]
struct ConsoleIpcMessage {
    kind: Option<String>,
    level: Option<String>,
    message: Option<String>,
    #[serde(alias = "sourceUrl")]
    source_url: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    stack: Option<String>,
    #[serde(alias = "timestampMs")]
    timestamp_ms: Option<i64>,
}

/// Parses a JSON payload posted by [`CONSOLE_BRIDGE_INIT_SCRIPT`] into a [`WebConsoleEntry`].
#[must_use]
pub fn parse_console_ipc_payload(raw: &str) -> Option<WebConsoleEntry> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let msg: ConsoleIpcMessage = serde_json::from_str(trimmed).ok()?;

    let level = match (
        msg.level.as_deref().map(str::trim),
        msg.kind.as_deref().map(str::trim),
    ) {
        (Some(lvl), _) if lvl.eq_ignore_ascii_case("error") => WebConsoleLevel::Error,
        (Some(lvl), _) if lvl.eq_ignore_ascii_case("exception") => WebConsoleLevel::Exception,
        (Some(lvl), _)
            if lvl.eq_ignore_ascii_case("warning") || lvl.eq_ignore_ascii_case("warn") =>
        {
            WebConsoleLevel::Warning
        }
        (Some(lvl), _)
            if lvl.eq_ignore_ascii_case("log")
                || lvl.eq_ignore_ascii_case("info")
                || lvl.eq_ignore_ascii_case("debug") =>
        {
            WebConsoleLevel::Log
        }
        (None, Some("console_error")) => WebConsoleLevel::Error,
        (None, Some("error" | "unhandledrejection")) => WebConsoleLevel::Exception,
        _ => return None,
    };

    let stack = msg.stack.filter(|s| !s.trim().is_empty());
    let message = msg
        .message
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| stack.clone())?;
    let source_url = msg.source_url.filter(|s| !s.trim().is_empty());

    Some(WebConsoleEntry {
        id: Uuid::new_v4().to_string(),
        level,
        message,
        source_url,
        line: msg.line,
        column: msg.column,
        stack,
        timestamp_ms: msg.timestamp_ms.unwrap_or_else(|| Utc::now().timestamp_millis()),
    })
}

/// Cross-platform snapshot of UI overlay & dock flags determining whether a native
/// child `WKWebView` viewport must be hidden behind a GPUI snapshot/placeholder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebViewportOcclusionInput {
    pub overlay_covers_workspace: bool,
    pub context_menu_open: bool,
    pub model_picker_open: bool,
    pub project_switcher_open: bool,
    pub branch_switcher_open: bool,
    pub env_switcher_open: bool,
    pub context_popover_open: bool,
    pub ui_font_picker_open: bool,
    pub modules_active_popover_open: bool,
    pub composer_popup_open: bool,
    pub summary_quick_add_open: bool,
    pub summary_narrow_overlay_expanded: bool,
    pub floating_popover_open: bool,
    pub has_active_dialog: bool,
    pub pairing_approval_overlay_open: bool,
    pub speech_popover_open: bool,
    pub dock_open: bool,
    pub workspace_mode: bool,
    pub web_tab_active: bool,
}

/// Pure occlusion policy shared across platforms and unit-tested independently of AppKit.
pub struct WebViewportOcclusionPolicy;

impl WebViewportOcclusionPolicy {
    #[must_use]
    pub const fn is_overlay_occluded(input: &WebViewportOcclusionInput) -> bool {
        input.overlay_covers_workspace
            || input.context_menu_open
            || input.model_picker_open
            || input.project_switcher_open
            || input.branch_switcher_open
            || input.env_switcher_open
            || input.context_popover_open
            || input.ui_font_picker_open
            || input.modules_active_popover_open
            || input.composer_popup_open
            || input.summary_quick_add_open
            || input.summary_narrow_overlay_expanded
            || input.floating_popover_open
            || input.has_active_dialog
            || input.pairing_approval_overlay_open
            || input.speech_popover_open
    }

    #[must_use]
    pub const fn is_occluded(input: &WebViewportOcclusionInput) -> bool {
        !input.workspace_mode
            || !input.dock_open
            || !input.web_tab_active
            || Self::is_overlay_occluded(input)
    }
}

/// Captures [`WebViewportOcclusionInput`] from the current overlay flag, [`DesktopStore`], and GPUI [`App`].
#[must_use]
pub fn web_viewport_occlusion_input(
    overlay_covers_workspace: bool,
    store: &DesktopStore,
    cx: &App,
) -> WebViewportOcclusionInput {
    web_viewport_occlusion_input_with_dialog(overlay_covers_workspace, store, false, cx)
}

/// Captures [`WebViewportOcclusionInput`] including GPUI window modal dialog state.
#[must_use]
pub fn web_viewport_occlusion_input_with_dialog(
    overlay_covers_workspace: bool,
    store: &DesktopStore,
    has_active_dialog: bool,
    cx: &App,
) -> WebViewportOcclusionInput {
    let pairing_approval_overlay_open = !store.remote_access_modal_open
        && store.primary_mode != PrimaryMode::RemoteAccess
        && store.desktop_remote_hub.as_ref().is_some_and(|hub| {
            hub.pending_pairings()
                .iter()
                .any(|p| p.status == qioqio_daemon::PairChallengeStatus::PendingApproval)
        });
    WebViewportOcclusionInput {
        overlay_covers_workspace,
        context_menu_open: store.active_context_menu.is_some(),
        model_picker_open: store.model_picker_open,
        project_switcher_open: store.project_switcher_open,
        branch_switcher_open: store.branch_switcher_open,
        env_switcher_open: store.env_switcher_open,
        context_popover_open: store.context_popover_open,
        ui_font_picker_open: store.ui_font_picker_target.is_some(),
        modules_active_popover_open: store.modules_active_popover.is_some(),
        composer_popup_open: store.composer_popup.is_some(),
        summary_quick_add_open: store.summary_expand.quick_add_target.is_some(),
        summary_narrow_overlay_expanded: store.summary_expand.narrow_overlay_expanded,
        floating_popover_open: has_open_floating_popover(cx),
        has_active_dialog,
        pairing_approval_overlay_open,
        speech_popover_open: store.speech_popover_open,
        dock_open: store.right_dock_open,
        workspace_mode: store.primary_mode == PrimaryMode::Workspace,
        web_tab_active: store.right_dock_tab == RightDockTab::Web,
    }
}

/// Returns `true` when any modal, drawer, context menu, switcher, or floating popover occludes
/// the embedded web viewport.
#[must_use]
pub fn is_web_viewport_occluded(
    overlay_covers_workspace: bool,
    store: &DesktopStore,
    cx: &App,
) -> bool {
    let input = web_viewport_occlusion_input(overlay_covers_workspace, store, cx);
    WebViewportOcclusionPolicy::is_overlay_occluded(&input)
}

/// Dialog-aware variant of [`is_web_viewport_occluded`] used when a GPUI `Window` is available.
#[must_use]
pub fn is_web_viewport_occluded_with_dialog(
    overlay_covers_workspace: bool,
    store: &DesktopStore,
    has_active_dialog: bool,
    cx: &App,
) -> bool {
    let input =
        web_viewport_occlusion_input_with_dialog(overlay_covers_workspace, store, has_active_dialog, cx);
    WebViewportOcclusionPolicy::is_overlay_occluded(&input)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalRectSpec {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

pub type LogicalWebBounds = LogicalRectSpec;

impl LogicalRectSpec {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 1.0
            && self.height > 1.0
    }
}

/// Converts GPUI `Bounds<Pixels>` (in window-relative logical pixels) into [`LogicalRectSpec`]
/// for `wry::Rect` (`LogicalPosition` / `LogicalSize`).
#[must_use]
pub fn compute_wry_child_bounds(bounds: Bounds<Pixels>) -> LogicalRectSpec {
    let x = f32::from(bounds.origin.x);
    let y = f32::from(bounds.origin.y);
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return LogicalRectSpec::default();
    }
    LogicalRectSpec {
        x: f64::from(x.max(0.0)),
        y: f64::from(y.max(0.0)),
        width: f64::from(width.max(0.0)),
        height: f64::from(height.max(0.0)),
    }
}

/// Validates raw logical viewport coordinates into `Option<LogicalRectSpec>`.
#[must_use]
pub fn compute_wry_child_bounds_xywh(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) -> Option<LogicalRectSpec> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width <= 1.0 || height <= 1.0 {
        return None;
    }
    Some(LogicalRectSpec {
        x: f64::from(x.max(0.0)),
        y: f64::from(y.max(0.0)),
        width: f64::from(width),
        height: f64::from(height),
    })
}

/// Computes global screen coordinates (`screencapture -x -R <x,y,w,h>`) from window + viewport bounds.
#[must_use]
pub fn compute_screen_rect_for_capture(
    window_bounds: Bounds<Pixels>,
    viewport_bounds: Bounds<Pixels>,
) -> Option<LogicalRectSpec> {
    let vp = compute_wry_child_bounds(viewport_bounds);
    if !vp.is_valid() {
        return None;
    }
    let wx = f64::from(f32::from(window_bounds.origin.x));
    let wy = f64::from(f32::from(window_bounds.origin.y));
    if !wx.is_finite() || !wy.is_finite() {
        return None;
    }
    Some(LogicalRectSpec {
        x: (wx + vp.x).round(),
        y: (wy + vp.y).round(),
        width: vp.width.round(),
        height: vp.height.round(),
    })
}

#[cfg(target_os = "macos")]
mod platform {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::rc::Rc;

    use gpui_kit::{Bounds, Pixels, Window};
    use uuid::Uuid;
    use wry::dpi::{LogicalPosition, LogicalSize};
    use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

    use super::{
        CONSOLE_BRIDGE_INIT_SCRIPT, LogicalRectSpec, compute_wry_child_bounds,
        parse_console_ipc_payload,
    };
    use crate::domain::{WebBackendEvent, WebTabId, WebTabState, validate_web_url};
    use crate::infra::config::DesktopConfig;

    struct ManagedMacOsWebView {
        webview: WebView,
        incognito: bool,
        last_bounds: Option<LogicalRectSpec>,
        last_visible: bool,
        last_zoom: f64,
    }

    /// Main-thread macOS `WKWebView` host backed by `wry` child views (zero `unsafe`).
    pub struct WkWebViewHost {
        profile_dir: PathBuf,
        web_context: WebContext,
        tabs: HashMap<WebTabId, ManagedMacOsWebView>,
        events: Rc<RefCell<Vec<WebBackendEvent>>>,
    }

    impl Default for WkWebViewHost {
        fn default() -> Self {
            Self::new(DesktopConfig::web_profile_dir())
        }
    }

    impl WkWebViewHost {
        #[must_use]
        pub fn new(profile_dir: PathBuf) -> Self {
            let web_context = WebContext::new(Some(profile_dir.clone()));
            Self {
                profile_dir,
                web_context,
                tabs: HashMap::new(),
                events: Rc::new(RefCell::new(Vec::new())),
            }
        }

        #[must_use]
        pub const fn is_supported() -> bool {
            true
        }

        #[must_use]
        pub fn has_tab(&self, tab_id: &str) -> bool {
            self.tabs.contains_key(tab_id)
        }

        pub fn ensure_tab_attached(
            &mut self,
            tab: &WebTabState,
            window: &Window,
        ) -> anyhow::Result<()> {
            if let Some(existing) = self.tabs.get(&tab.id) {
                if existing.incognito == tab.incognito {
                    return Ok(());
                }
                self.tabs.remove(&tab.id);
            }

            if !tab.incognito {
                let _ = std::fs::create_dir_all(&self.profile_dir);
            }

            let trimmed_url = tab.url.trim();
            if !trimmed_url.is_empty() {
                validate_web_url(trimmed_url)?;
            }

            let mut builder = if tab.incognito {
                WebViewBuilder::new().with_incognito(true)
            } else {
                WebViewBuilder::new_with_web_context(&mut self.web_context)
            }
            .with_id(&tab.id)
            .with_visible(false)
            .with_initialization_script(CONSOLE_BRIDGE_INIT_SCRIPT)
            .with_ipc_handler({
                let events = Rc::clone(&self.events);
                let tab_id = tab.id.clone();
                move |req| {
                    if let Some(entry) = parse_console_ipc_payload(req.body()) {
                        events.borrow_mut().push(WebBackendEvent::ConsoleEvent {
                            tab_id: tab_id.clone(),
                            entry,
                        });
                    }
                }
            })
            .with_navigation_handler(|url| validate_web_url(&url).is_ok())
            .with_new_window_req_handler({
                let events = Rc::clone(&self.events);
                let tab_id = tab.id.clone();
                move |url, _features| {
                    if validate_web_url(&url).is_ok() {
                        events.borrow_mut().push(WebBackendEvent::OpenNewTab {
                            opener_tab_id: tab_id.clone(),
                            url,
                        });
                    }
                    NewWindowResponse::Deny
                }
            })
            .with_document_title_changed_handler({
                let events = Rc::clone(&self.events);
                let tab_id = tab.id.clone();
                move |title| {
                    events.borrow_mut().push(WebBackendEvent::TitleChanged {
                        tab_id: tab_id.clone(),
                        title,
                    });
                }
            })
            .with_on_page_load_handler({
                let events = Rc::clone(&self.events);
                let tab_id = tab.id.clone();
                move |event, url| match event {
                    PageLoadEvent::Started => {
                        events.borrow_mut().push(WebBackendEvent::LoadingChanged {
                            tab_id: tab_id.clone(),
                            is_loading: true,
                        });
                    }
                    PageLoadEvent::Finished => {
                        let mut queue = events.borrow_mut();
                        queue.push(WebBackendEvent::LoadingChanged {
                            tab_id: tab_id.clone(),
                            is_loading: false,
                        });
                        if validate_web_url(&url).is_ok() {
                            queue.push(WebBackendEvent::Navigated {
                                tab_id: tab_id.clone(),
                                url,
                                title: String::new(),
                                can_go_back: false,
                                can_go_forward: false,
                            });
                        }
                    }
                }
            });

            if !trimmed_url.is_empty() {
                builder = builder.with_url(trimmed_url);
            }

            let webview = builder
                .build_as_child(window)
                .map_err(|err| anyhow::anyhow!("build macOS WKWebView child: {err}"))?;

            let zoom = if tab.zoom_factor.is_finite() {
                tab.zoom_factor.clamp(0.25, 4.0)
            } else {
                1.0
            };
            if (zoom - 1.0).abs() > f64::EPSILON {
                let _ = webview.zoom(zoom);
            }

            self.tabs.insert(
                tab.id.clone(),
                ManagedMacOsWebView {
                    webview,
                    incognito: tab.incognito,
                    last_bounds: None,
                    last_visible: false,
                    last_zoom: zoom,
                },
            );
            Ok(())
        }

        pub fn navigate(&mut self, tab_id: &str, url: &str) -> anyhow::Result<()> {
            validate_web_url(url)?;
            let Some(managed) = self.tabs.get(tab_id) else {
                return Err(anyhow::anyhow!("macOS WKWebView not attached for {tab_id}"));
            };
            managed
                .webview
                .load_url(url)
                .map_err(|err| anyhow::anyhow!("WKWebView load_url failed: {err}"))
        }

        pub fn go_back(&mut self, tab_id: &str) -> anyhow::Result<()> {
            let Some(managed) = self.tabs.get(tab_id) else {
                return Ok(());
            };
            managed
                .webview
                .evaluate_script("window.history.back()")
                .map_err(|err| anyhow::anyhow!("WKWebView go_back failed: {err}"))
        }

        pub fn go_forward(&mut self, tab_id: &str) -> anyhow::Result<()> {
            let Some(managed) = self.tabs.get(tab_id) else {
                return Ok(());
            };
            managed
                .webview
                .evaluate_script("window.history.forward()")
                .map_err(|err| anyhow::anyhow!("WKWebView go_forward failed: {err}"))
        }

        pub fn reload(&mut self, tab_id: &str) -> anyhow::Result<()> {
            let Some(managed) = self.tabs.get(tab_id) else {
                return Ok(());
            };
            managed
                .webview
                .reload()
                .map_err(|err| anyhow::anyhow!("WKWebView reload failed: {err}"))
        }

        pub fn stop(&mut self, tab_id: &str) -> anyhow::Result<()> {
            let Some(managed) = self.tabs.get(tab_id) else {
                return Ok(());
            };
            managed
                .webview
                .evaluate_script("window.stop()")
                .map_err(|err| anyhow::anyhow!("WKWebView stop failed: {err}"))
        }

        pub fn set_zoom(&mut self, tab_id: &str, factor: f64) -> anyhow::Result<()> {
            let clamped = if factor.is_finite() {
                factor.clamp(0.25, 4.0)
            } else {
                1.0
            };
            let Some(managed) = self.tabs.get_mut(tab_id) else {
                return Ok(());
            };
            if (managed.last_zoom - clamped).abs() <= f64::EPSILON {
                return Ok(());
            }
            managed
                .webview
                .zoom(clamped)
                .map_err(|err| anyhow::anyhow!("WKWebView zoom failed: {err}"))?;
            managed.last_zoom = clamped;
            Ok(())
        }

        pub fn hide_all(&mut self) {
            for managed in self.tabs.values_mut() {
                if managed.last_visible {
                    let _ = managed.webview.set_visible(false);
                    managed.last_visible = false;
                }
            }
        }

        /// Synchronizes child `WKWebView` frame bounds and visibility.
        ///
        /// `bounds` is already in window-relative logical pixels, matching `wry::Rect`'s
        /// `LogicalPosition` / `LogicalSize` (which `wry` converts internally using AppKit's
        /// backing scale factor).
        pub fn sync_bounds_and_visibility(
            &mut self,
            tab_id: &str,
            bounds: Bounds<Pixels>,
            visible: bool,
            scale_factor: f32,
        ) {
            let _ = scale_factor;
            for (id, managed) in &mut self.tabs {
                if id != tab_id && managed.last_visible {
                    let _ = managed.webview.set_visible(false);
                    managed.last_visible = false;
                }
            }

            let Some(managed) = self.tabs.get_mut(tab_id) else {
                return;
            };
            let rect = compute_wry_child_bounds(bounds);
            let show = visible && rect.is_valid();

            if rect.is_valid() && managed.last_bounds != Some(rect) {
                let wry_rect = Rect {
                    position: LogicalPosition::new(rect.x, rect.y).into(),
                    size: LogicalSize::new(rect.width, rect.height).into(),
                };
                if managed.webview.set_bounds(wry_rect).is_ok() {
                    managed.last_bounds = Some(rect);
                }
            }

            if managed.last_visible != show && managed.webview.set_visible(show).is_ok() {
                managed.last_visible = show;
            }
        }

        pub fn capture_snapshot_png(
            &self,
            tab_id: &str,
            screen_bounds: Option<LogicalRectSpec>,
        ) -> anyhow::Result<Option<Vec<u8>>> {
            let Some(managed) = self.tabs.get(tab_id) else {
                return Ok(None);
            };
            if !managed.last_visible {
                return Ok(None);
            }
            let Some(rect) = screen_bounds.filter(LogicalRectSpec::is_valid) else {
                return Ok(None);
            };

            let region = format!(
                "{},{},{},{}",
                rect.x.round() as i64,
                rect.y.round() as i64,
                rect.width.round() as u32,
                rect.height.round() as u32
            );
            let out_path = std::env::temp_dir()
                .join(format!("qioqio-wk-shot-{}.png", Uuid::new_v4().simple()));
            let out_str = out_path.to_string_lossy().to_string();
            let status = std::process::Command::new("screencapture")
                .args(["-x", "-R", &region, &out_str])
                .status();

            let bytes = match status {
                Ok(s) if s.success() => std::fs::read(&out_path).ok().filter(|b| !b.is_empty()),
                _ => None,
            };
            let _ = std::fs::remove_file(&out_path);
            Ok(bytes)
        }

        pub fn close_tab(&mut self, tab_id: &str) {
            if let Some(managed) = self.tabs.remove(tab_id) {
                let _ = managed.webview.set_visible(false);
            }
        }

        pub fn clear_browsing_data(&mut self) -> anyhow::Result<()> {
            let mut first_err: Option<anyhow::Error> = None;
            let non_incognito_ids: Vec<WebTabId> = self
                .tabs
                .iter()
                .filter(|(_, managed)| !managed.incognito)
                .map(|(id, _)| id.clone())
                .collect();

            for id in &non_incognito_ids {
                if let Some(managed) = self.tabs.get(id)
                    && let Err(err) = managed.webview.clear_all_browsing_data()
                    && first_err.is_none()
                {
                    first_err = Some(anyhow::anyhow!("clear_all_browsing_data failed: {err}"));
                }
                self.tabs.remove(id);
            }

            if self.profile_dir.exists()
                && let Err(err) = std::fs::remove_dir_all(&self.profile_dir)
                && first_err.is_none()
            {
                first_err = Some(anyhow::anyhow!("remove macOS web profile dir: {err}"));
            }
            let _ = std::fs::create_dir_all(&self.profile_dir);
            self.web_context = WebContext::new(Some(self.profile_dir.clone()));

            if let Some(err) = first_err {
                return Err(err);
            }
            Ok(())
        }

        pub fn drain_events(&mut self) -> Vec<WebBackendEvent> {
            let mut drained: Vec<WebBackendEvent> = self.events.borrow_mut().drain(..).collect();
            for event in &mut drained {
                if let WebBackendEvent::Navigated {
                    tab_id,
                    can_go_back,
                    can_go_forward,
                    ..
                } = event
                    && let Some(managed) = self.tabs.get(tab_id)
                {
                    *can_go_back = managed.webview.can_go_back().unwrap_or(false);
                    *can_go_forward = managed.webview.can_go_forward().unwrap_or(false);
                }
            }
            drained
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::path::PathBuf;

    use gpui_kit::{Bounds, Pixels, Window};

    use super::LogicalRectSpec;
    use crate::domain::{WebBackendEvent, WebTabState};
    use crate::infra::config::DesktopConfig;

    /// Cross-platform no-op `WKWebView` host stub when running outside macOS.
    pub struct WkWebViewHost {
        pending_events: Vec<WebBackendEvent>,
    }

    impl Default for WkWebViewHost {
        fn default() -> Self {
            Self::new(DesktopConfig::web_profile_dir())
        }
    }

    impl WkWebViewHost {
        #[must_use]
        pub fn new(_profile_dir: PathBuf) -> Self {
            Self {
                pending_events: Vec::new(),
            }
        }

        #[must_use]
        pub const fn is_supported() -> bool {
            false
        }

        #[must_use]
        pub fn has_tab(&self, _tab_id: &str) -> bool {
            false
        }

        pub fn ensure_tab_attached(
            &mut self,
            _tab: &WebTabState,
            _window: &Window,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn navigate(&mut self, _tab_id: &str, _url: &str) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn go_back(&mut self, _tab_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn go_forward(&mut self, _tab_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn reload(&mut self, _tab_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn stop(&mut self, _tab_id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn set_zoom(&mut self, _tab_id: &str, _factor: f64) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn hide_all(&mut self) {}

        pub fn sync_bounds_and_visibility(
            &mut self,
            _tab_id: &str,
            _bounds: Bounds<Pixels>,
            _visible: bool,
            _scale_factor: f32,
        ) {
        }

        pub fn capture_snapshot_png(
            &self,
            _tab_id: &str,
            _screen_bounds: Option<LogicalRectSpec>,
        ) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        pub fn close_tab(&mut self, _tab_id: &str) {}

        pub fn clear_browsing_data(&mut self) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn drain_events(&mut self) -> Vec<WebBackendEvent> {
            std::mem::take(&mut self.pending_events)
        }
    }
}

pub use platform::WkWebViewHost;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::base::PopoverState;
    use gpui_kit::{AppContext as _, Bounds, ElementId, Pixels, point, px, size};

    use super::*;
    use crate::infra::logging::TracingRingBuffer;
    use crate::state::{AppState, ComposerPopupKind, ModulesPopover, SummaryQuickAddTarget};
    use crate::theme::UiFontRole;
    use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
    use crate::ui::popover::FloatingPopoverRegistry;

    fn make_test_store() -> (tempfile::TempDir, DesktopStore) {
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        (tmp, store)
    }

    #[test]
    fn occlusion_policy_hides_when_inactive_or_covered_by_overlay() {
        let base = WebViewportOcclusionInput {
            dock_open: true,
            workspace_mode: true,
            web_tab_active: true,
            ..Default::default()
        };
        assert!(!WebViewportOcclusionPolicy::is_occluded(&base));

        let mut occluded = base;
        occluded.overlay_covers_workspace = true;
        assert!(WebViewportOcclusionPolicy::is_occluded(&occluded));

        let mut popover = base;
        popover.floating_popover_open = true;
        assert!(WebViewportOcclusionPolicy::is_occluded(&popover));

        let mut closed_dock = base;
        closed_dock.dock_open = false;
        assert!(WebViewportOcclusionPolicy::is_occluded(&closed_dock));
    }

    #[test]
    fn compute_wry_child_bounds_validates_bounds_and_screen_capture_rect() {
        let invalid_bounds = Bounds {
            origin: point(px(10.0), px(20.0)),
            size: size(px(0.5), px(100.0)),
        };
        assert!(!compute_wry_child_bounds(invalid_bounds).is_valid());

        let nan_bounds = Bounds {
            origin: point(px(f32::NAN), px(0.0)),
            size: size(px(200.0), px(200.0)),
        };
        assert!(!compute_wry_child_bounds(nan_bounds).is_valid());

        let clamped = compute_wry_child_bounds(Bounds {
            origin: point(px(-4.0), px(12.0)),
            size: size(px(480.0), px(640.0)),
        });
        assert!(clamped.is_valid());
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, 12.0);
        assert_eq!(clamped.width, 480.0);
        assert_eq!(clamped.height, 640.0);

        assert_eq!(compute_wry_child_bounds_xywh(10.0, 20.0, 0.5, 100.0), None);
        assert_eq!(compute_wry_child_bounds_xywh(f32::NAN, 0.0, 200.0, 200.0), None);
        let xywh = compute_wry_child_bounds_xywh(-4.0, 12.0, 480.0, 640.0).unwrap();
        assert_eq!(xywh, clamped);

        let window_bounds = Bounds {
            origin: point(px(100.0), px(50.0)),
            size: size(px(1200.0), px(800.0)),
        };
        let viewport_bounds = Bounds {
            origin: point(px(720.0), px(80.0)),
            size: size(px(460.0), px(600.0)),
        };
        let screen_rect =
            compute_screen_rect_for_capture(window_bounds, viewport_bounds).expect("screen rect");
        assert_eq!(screen_rect.x, 820.0);
        assert_eq!(screen_rect.y, 130.0);
        assert_eq!(screen_rect.width, 460.0);
        assert_eq!(screen_rect.height, 600.0);
    }

    #[test]
    fn console_bridge_script_contains_required_hooks() {
        assert!(CONSOLE_BRIDGE_INIT_SCRIPT.contains("__qioqioConsoleBridgeInstalled"));
        assert!(CONSOLE_BRIDGE_INIT_SCRIPT.contains("console.error"));
        assert!(CONSOLE_BRIDGE_INIT_SCRIPT.contains("addEventListener('error'"));
        assert!(CONSOLE_BRIDGE_INIT_SCRIPT.contains("addEventListener('unhandledrejection'"));
        assert!(CONSOLE_BRIDGE_INIT_SCRIPT.contains("window.ipc.postMessage"));
    }

    #[test]
    fn parse_console_ipc_payload_parses_all_variants_and_rejects_noise() {
        let err = parse_console_ipc_payload(
            r#"{"kind":"console_error","level":"error","message":"boom","source_url":"http://localhost:3000/app.js","timestamp_ms":1700000000000}"#,
        )
        .expect("console_error");
        assert_eq!(err.level, WebConsoleLevel::Error);
        assert_eq!(err.message, "boom");
        assert_eq!(
            err.source_url.as_deref(),
            Some("http://localhost:3000/app.js")
        );
        assert_eq!(err.timestamp_ms, 1_700_000_000_000);

        let exc = parse_console_ipc_payload(
            r#"{"kind":"error","level":"exception","message":"ReferenceError: x is not defined","sourceUrl":"https://example.com/main.js","line":42,"column":7,"stack":"ReferenceError: x is not defined\n  at main.js:42:7","timestampMs":1700000000123}"#,
        )
        .expect("error event");
        assert_eq!(exc.level, WebConsoleLevel::Exception);
        assert_eq!(exc.line, Some(42));
        assert_eq!(exc.column, Some(7));
        assert!(exc.stack.as_deref().unwrap().contains("at main.js:42:7"));
        assert_eq!(exc.timestamp_ms, 1_700_000_000_123);

        let rej = parse_console_ipc_payload(
            r#"{"kind":"unhandledrejection","message":"Unhandled Promise Rejection: network timeout"}"#,
        )
        .expect("unhandledrejection");
        assert_eq!(rej.level, WebConsoleLevel::Exception);
        assert!(rej.message.contains("network timeout"));

        assert_eq!(parse_console_ipc_payload(""), None);
        assert_eq!(parse_console_ipc_payload("not-json"), None);
        assert_eq!(parse_console_ipc_payload(r#"{"message":"no level"}"#), None);
        assert_eq!(
            parse_console_ipc_payload(r#"{"level":"error","message":"   "}"#),
            None
        );
    }

    #[test]
    fn wkwebview_host_cross_platform_api_compiles_and_drains_cleanly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut host = WkWebViewHost::new(tmp.path().join("web-profile"));
        assert!(!host.has_tab("missing"));
        assert!(host.drain_events().is_empty());
        let empty_bounds: Bounds<Pixels> = Bounds::default();
        host.sync_bounds_and_visibility("missing", empty_bounds, false, 1.0);
        host.hide_all();
        host.close_tab("missing");
        assert!(host.clear_browsing_data().is_ok());
        assert_eq!(host.capture_snapshot_png("missing", None).unwrap(), None);
        assert_eq!(WkWebViewHost::is_supported(), cfg!(target_os = "macos"));
    }

    #[gpui_kit::test]
    fn is_web_viewport_occluded_checks_all_store_overlays_and_floating_popovers(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (_tmp, mut store) = make_test_store();

        let occluded = cx.read(|cx| is_web_viewport_occluded(false, &store, cx));
        assert!(!occluded);
        assert!(cx.read(|cx| is_web_viewport_occluded(true, &store, cx)));

        store.model_picker_open = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.model_picker_open = false;

        store.project_switcher_open = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.project_switcher_open = false;

        store.branch_switcher_open = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.branch_switcher_open = false;

        store.env_switcher_open = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.env_switcher_open = false;

        store.context_popover_open = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.context_popover_open = false;

        store.ui_font_picker_target = Some(UiFontRole::Latin);
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.ui_font_picker_target = None;

        store.modules_active_popover = Some(ModulesPopover::Project);
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.modules_active_popover = None;

        store.composer_popup = Some(ComposerPopupKind::Skill);
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.composer_popup = None;

        store.summary_expand.quick_add_target = Some(SummaryQuickAddTarget::Task);
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.summary_expand.quick_add_target = None;

        store.summary_expand.narrow_overlay_expanded = true;
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
        store.summary_expand.narrow_overlay_expanded = false;

        assert!(!cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));

        // Active context menu also occludes the viewport.
        let win = cx.add_window(|_, _| gpui_kit::Empty);
        let app_state = cx.new(|_| AppState::new(store));
        win.update(cx, |_, window, cx| {
            open_context_menu(
                &app_state,
                point(px(10.0), px(10.0)),
                ContextMenuBuilder::new("ctx").item("a", "Open", None, |_, _| {}),
                window,
                cx,
            );
        })
        .expect("window update");
        assert!(cx.read(|cx| {
            let store = &app_state.read(cx).store;
            is_web_viewport_occluded(false, store, cx)
        }));
        app_state.update(cx, |s, _| s.store.active_context_menu = None);
        assert!(!cx.read(|cx| {
            let store = &app_state.read(cx).store;
            is_web_viewport_occluded(false, store, cx)
        }));
    }

    #[gpui_kit::test]
    fn floating_popover_registry_prunes_closed_and_dropped_popovers(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (_tmp, store) = make_test_store();
        assert!(!cx.read(has_open_floating_popover));

        let win = cx.add_window(|_, _| gpui_kit::Empty);

        // 1. Register an open popover -> occluded becomes true; dismissing prunes it.
        let open_popover = win
            .update(cx, |_, _, cx| {
                let entity = cx.new(|cx| PopoverState::new(true, cx));
                FloatingPopoverRegistry::register(ElementId::Name("pop-1".into()), &entity, cx);
                entity
            })
            .expect("register open popover");
        assert!(cx.read(has_open_floating_popover));
        assert!(cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));

        win.update(cx, |_, window, cx| {
            open_popover.update(cx, |pop, cx| pop.dismiss(window, cx));
        })
        .expect("dismiss popover");
        assert!(!cx.read(has_open_floating_popover));
        assert!(!cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));

        // 2. Drop an open popover entity without closing -> WeakEntity pruning clears it.
        {
            let ephemeral = win
                .update(cx, |_, _, cx| {
                    let entity = cx.new(|cx| PopoverState::new(true, cx));
                    FloatingPopoverRegistry::register(ElementId::Name("pop-2".into()), &entity, cx);
                    entity
                })
                .expect("register ephemeral popover");
            assert!(cx.read(has_open_floating_popover));
            drop(ephemeral);
        }
        cx.update(gpui_kit::App::refresh_windows);
        cx.run_until_parked();
        assert!(!cx.read(has_open_floating_popover));
        assert!(!cx.read(|cx| is_web_viewport_occluded(false, &store, cx)));
    }
}
