//! Domain contracts, URL security allowlist, and backend traits for the embedded right-dock web viewer.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::ThreadId;

pub const WEB_CONSOLE_RING_CAP: usize = 200;
pub const DEFAULT_MAX_LIVE_WEB_PAGES: usize = 4;
pub const MIN_MAX_LIVE_WEB_PAGES: usize = 1;
pub const MAX_MAX_LIVE_WEB_PAGES: usize = 16;

pub type WebTabId = String;

/// Top-level URL schemes explicitly blocked by the web viewer security boundary.
pub const FORBIDDEN_WEB_SCHEMES: &[&str] = &[
    "file",
    "javascript",
    "data",
    "blob",
    "about",
    "chrome",
    "devtools",
    "view-source",
    "ftp",
    "vbscript",
    "qioqio",
];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebUrlError {
    #[error("URL is empty")]
    Empty,
    #[error("URL scheme `{0}:` is blocked; only http:// and https:// are allowed")]
    ForbiddenScheme(String),
    #[error("invalid URL: {0}")]
    InvalidFormat(String),
    #[error("URL is missing a host")]
    MissingHost,
}

fn sanitize_raw_url_input(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn extract_explicit_scheme(input: &str) -> Option<&str> {
    let colon = input.find(':')?;
    let before = &input[..colon];
    if before.is_empty() {
        return None;
    }
    let first = before.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !before
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(before)
}

fn looks_like_ipv4_with_port(input: &str) -> bool {
    let host_port = input.split(['/', '?', '#']).next().unwrap_or(input);
    let Some((host, port)) = host_port.split_once(':') else {
        return false;
    };
    !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && host.parse::<std::net::Ipv4Addr>().is_ok()
}

fn is_local_dev_host(input: &str) -> bool {
    let host_part = input.split(['/', '?', '#']).next().unwrap_or(input);
    let lower = host_part.to_ascii_lowercase();
    lower == "localhost"
        || lower.starts_with("localhost:")
        || lower == "127.0.0.1"
        || lower.starts_with("127.0.0.1:")
        || lower == "0.0.0.0"
        || lower.starts_with("0.0.0.0:")
        || lower == "[::1]"
        || lower.starts_with("[::1]:")
        || looks_like_ipv4_with_port(host_part)
}

/// Validates a top-level web viewer URL against the strict `http://` / `https://` allowlist.
pub fn validate_web_url(raw: &str) -> Result<url::Url, WebUrlError> {
    let cleaned = sanitize_raw_url_input(raw);
    if cleaned.is_empty() {
        return Err(WebUrlError::Empty);
    }

    if let Some(scheme) = extract_explicit_scheme(&cleaned) {
        let lower = scheme.to_ascii_lowercase();
        let after_colon = &cleaned[scheme.len() + 1..];
        if FORBIDDEN_WEB_SCHEMES.contains(&lower.as_str()) {
            return Err(WebUrlError::ForbiddenScheme(lower));
        }
        if lower != "http" && lower != "https" {
            if after_colon.starts_with("//")
                || !after_colon
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or("")
                    .chars()
                    .all(|c| c.is_ascii_digit())
            {
                return Err(WebUrlError::ForbiddenScheme(lower));
            }
            return Err(WebUrlError::ForbiddenScheme(lower));
        }
    }

    let parsed = url::Url::parse(&cleaned).map_err(|err| WebUrlError::InvalidFormat(err.to_string()))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(WebUrlError::ForbiddenScheme(scheme));
    }
    match parsed.host_str() {
        Some(host) if !host.is_empty() => Ok(parsed),
        _ => Err(WebUrlError::MissingHost),
    }
}

/// Normalizes user-typed address bar input (e.g. `localhost:3000`, `example.com`) while
/// immediately blocking forbidden schemes (`file://`, `javascript:`, `data:`, etc.).
pub fn normalize_address_bar_input(raw: &str) -> Result<url::Url, WebUrlError> {
    let cleaned = sanitize_raw_url_input(raw);
    if cleaned.is_empty() {
        return Err(WebUrlError::Empty);
    }

    if cleaned.contains("://") {
        return validate_web_url(&cleaned);
    }

    if let Some(scheme) = extract_explicit_scheme(&cleaned) {
        let lower = scheme.to_ascii_lowercase();
        if FORBIDDEN_WEB_SCHEMES.contains(&lower.as_str()) {
            return Err(WebUrlError::ForbiddenScheme(lower));
        }
        let after_colon = &cleaned[scheme.len() + 1..];
        let port_candidate = after_colon.split(['/', '?', '#']).next().unwrap_or("");
        let is_host_port = !port_candidate.is_empty() && port_candidate.chars().all(|c| c.is_ascii_digit());
        if !is_host_port {
            return Err(WebUrlError::ForbiddenScheme(lower));
        }
    }

    let candidate = if is_local_dev_host(&cleaned) {
        format!("http://{cleaned}")
    } else {
        format!("https://{cleaned}")
    };
    validate_web_url(&candidate)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebBackendKind {
    #[default]
    Auto,
    WkWebView,
    Cdp,
    StaticReader,
}

/// Resolves the runtime backend for a host OS and Chromium availability.
#[must_use]
pub fn resolve_effective_backend(
    pref: WebBackendKind,
    os: &str,
    has_chromium: bool,
) -> WebBackendKind {
    match pref {
        WebBackendKind::StaticReader => WebBackendKind::StaticReader,
        WebBackendKind::WkWebView => {
            if os == "macos" {
                WebBackendKind::WkWebView
            } else if has_chromium {
                WebBackendKind::Cdp
            } else {
                WebBackendKind::StaticReader
            }
        }
        WebBackendKind::Cdp => {
            if has_chromium {
                WebBackendKind::Cdp
            } else {
                WebBackendKind::StaticReader
            }
        }
        WebBackendKind::Auto => {
            if os == "macos" {
                WebBackendKind::WkWebView
            } else if has_chromium {
                WebBackendKind::Cdp
            } else {
                WebBackendKind::StaticReader
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebProfileConfig {
    pub profile_dir: PathBuf,
    pub incognito: bool,
    pub custom_browser_path: Option<PathBuf>,
    pub preferred_backend: WebBackendKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebLifecycleState {
    #[default]
    Dormant,
    Live,
    Hibernated,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebLoadStatus {
    #[default]
    Idle,
    Loading,
    Ready,
    BlockedUrl { reason: String },
    Error { message: String },
    MissingBrowser { guidance: String },
    StaticFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebConsoleLevel {
    Error,
    Warning,
    Exception,
    Log,
}

impl WebConsoleLevel {
    #[must_use]
    pub const fn is_error_or_exception(self) -> bool {
        matches!(self, Self::Error | Self::Exception)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebConsoleEntry {
    pub id: String,
    pub level: WebConsoleLevel,
    pub message: String,
    pub source_url: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub stack: Option<String>,
    pub timestamp_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticWebDocument {
    pub url: String,
    pub title: String,
    pub content: String,
    pub is_html: bool,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WebTabState {
    pub id: WebTabId,
    pub thread_id: ThreadId,
    pub position: usize,
    pub url: String,
    pub address_bar_draft: String,
    pub title: String,
    pub lifecycle: WebLifecycleState,
    pub load_status: WebLoadStatus,
    pub incognito: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub zoom_factor: f64,
    pub console_drawer_open: bool,
    pub console_entries: Vec<WebConsoleEntry>,
    pub unread_error_count: usize,
    pub last_snapshot_png: Option<Vec<u8>>,
    pub last_active_ms: i64,
    pub static_document: Option<StaticWebDocument>,
    pub active_backend: Option<WebBackendKind>,
}

impl WebTabState {
    #[must_use]
    pub fn display_title(&self) -> &str {
        let title = self.title.trim();
        if !title.is_empty() {
            return title;
        }
        let url = self.url.trim();
        if !url.is_empty() {
            return url;
        }
        "New Tab"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWebTabMode {
    ReuseMatchingUrl,
    AlwaysNew,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedWebFrame {
    pub width: u32,
    pub height: u32,
    pub bgra_bytes: Vec<u8>,
}

impl DecodedWebFrame {
    /// Converts tightly packed RGBA8 pixels into a BGRA8 `DecodedWebFrame` for GPUI `RenderImage`.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, mut rgba_bytes: Vec<u8>) -> Self {
        for px in rgba_bytes.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        Self {
            width,
            height,
            bgra_bytes: rgba_bytes,
        }
    }

    /// Converts this BGRA frame into an `Arc<gpui_kit::RenderImage>`.
    #[must_use]
    pub fn to_render_image(&self) -> Option<Arc<gpui_kit::RenderImage>> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let expected_len = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if self.bgra_bytes.len() != expected_len {
            return None;
        }
        let buffer = image::RgbaImage::from_raw(self.width, self.height, self.bgra_bytes.clone())?;
        let frame = image::Frame::new(buffer);
        Some(Arc::new(gpui_kit::RenderImage::new([frame])))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebModifiers {
    pub alt: bool,
    pub control: bool,
    pub meta: bool,
    pub shift: bool,
}

impl WebModifiers {
    /// CDP modifier bitmask (`Alt = 1`, `Ctrl = 2`, `Meta/Cmd = 4`, `Shift = 8`).
    #[must_use]
    pub const fn cdp_bitmask(self) -> u32 {
        (if self.alt { 1 } else { 0 })
            | (if self.control { 2 } else { 0 })
            | (if self.meta { 4 } else { 0 })
            | (if self.shift { 8 } else { 0 })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebMouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WebInputEvent {
    MouseMove {
        x: f64,
        y: f64,
        modifiers: WebModifiers,
    },
    MouseDown {
        x: f64,
        y: f64,
        button: WebMouseButton,
        click_count: i32,
        modifiers: WebModifiers,
    },
    MouseUp {
        x: f64,
        y: f64,
        button: WebMouseButton,
        click_count: i32,
        modifiers: WebModifiers,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: WebModifiers,
    },
    KeyDown {
        key: String,
        code: String,
        text: Option<String>,
        modifiers: WebModifiers,
    },
    KeyUp {
        key: String,
        code: String,
        modifiers: WebModifiers,
    },
    Char {
        text: String,
        modifiers: WebModifiers,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum WebBackendEvent {
    Navigated {
        tab_id: WebTabId,
        url: String,
        title: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    TitleChanged {
        tab_id: WebTabId,
        title: String,
    },
    LoadingChanged {
        tab_id: WebTabId,
        is_loading: bool,
    },
    FrameReady {
        tab_id: WebTabId,
        frame: DecodedWebFrame,
        png_bytes: Option<Vec<u8>>,
    },
    ConsoleEvent {
        tab_id: WebTabId,
        entry: WebConsoleEntry,
    },
    OpenNewTab {
        opener_tab_id: WebTabId,
        url: String,
    },
    StaticDocumentReady {
        tab_id: WebTabId,
        doc: StaticWebDocument,
    },
    LoadFailed {
        tab_id: WebTabId,
        url: String,
        error: String,
    },
    MissingBrowser {
        tab_id: WebTabId,
        guidance: String,
    },
}

/// Thread-safe backend contract for background/offscreen browser runtimes (`CdpWebBackend`,
/// `StaticReaderBackend`, and test mocks). macOS `WKWebView` runs on the main UI thread via
/// `WkWebViewHost` instead of `Send`.
pub trait WebBackend: Send {
    fn kind(&self) -> WebBackendKind;
    fn navigate(&mut self, tab_id: &str, url: &str, incognito: bool) -> anyhow::Result<()>;
    fn go_back(&mut self, tab_id: &str) -> anyhow::Result<()>;
    fn go_forward(&mut self, tab_id: &str) -> anyhow::Result<()>;
    fn reload(&mut self, tab_id: &str) -> anyhow::Result<()>;
    fn stop(&mut self, tab_id: &str) -> anyhow::Result<()>;
    fn set_zoom(&mut self, tab_id: &str, zoom: f64) -> anyhow::Result<()>;
    fn resize(&mut self, tab_id: &str, width: u32, height: u32, scale_factor: f32) -> anyhow::Result<()>;
    fn send_input(&mut self, tab_id: &str, event: WebInputEvent) -> anyhow::Result<()>;
    fn capture_snapshot_png(&mut self, tab_id: &str) -> anyhow::Result<Option<Vec<u8>>>;
    fn close_tab(&mut self, tab_id: &str);
    fn clear_browsing_data(&mut self) -> anyhow::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_web_url_allows_http_https_and_local_hosts() {
        for raw in [
            "http://localhost:3000",
            "https://example.com/docs?q=1#top",
            "http://127.0.0.1:8080/api",
            "http://[::1]:5173/",
            "https://192.168.1.42:8443/login",
        ] {
            assert!(validate_web_url(raw).is_ok(), "expected {raw} to be allowed");
        }
    }

    #[test]
    fn validate_web_url_blocks_dangerous_and_non_http_schemes() {
        for raw in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "  JaVaScRiPt:alert(1)",
            "java\nscript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://example.com/123",
            "about:blank",
            "chrome://settings",
            "devtools://devtools/bundled/inspector.html",
            "view-source:https://example.com",
            "ftp://example.com/pub",
            "vbscript:msgbox(1)",
            "qioqio://internal",
            "localhost:3000",
        ] {
            assert!(
                validate_web_url(raw).is_err(),
                "expected {raw} to be blocked by validate_web_url"
            );
        }
    }

    #[test]
    fn normalize_address_bar_input_infers_scheme_and_preserves_security_blocks() {
        assert_eq!(
            normalize_address_bar_input("localhost:3000").unwrap().as_str(),
            "http://localhost:3000/"
        );
        assert_eq!(
            normalize_address_bar_input("127.0.0.1:8080/health").unwrap().as_str(),
            "http://127.0.0.1:8080/health"
        );
        assert_eq!(
            normalize_address_bar_input("[::1]:5173").unwrap().as_str(),
            "http://[::1]:5173/"
        );
        assert_eq!(
            normalize_address_bar_input("example.com/docs").unwrap().as_str(),
            "https://example.com/docs"
        );
        assert_eq!(
            normalize_address_bar_input("http://example.com").unwrap().as_str(),
            "http://example.com/"
        );

        for blocked in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "blob:https://example.com/1",
            "about:blank",
            "chrome://version",
        ] {
            assert!(
                normalize_address_bar_input(blocked).is_err(),
                "expected {blocked} to be rejected"
            );
        }
    }

    #[test]
    fn resolve_effective_backend_handles_platforms_and_fallbacks() {
        assert_eq!(
            resolve_effective_backend(WebBackendKind::Auto, "macos", false),
            WebBackendKind::WkWebView
        );
        assert_eq!(
            resolve_effective_backend(WebBackendKind::Cdp, "macos", true),
            WebBackendKind::Cdp
        );
        assert_eq!(
            resolve_effective_backend(WebBackendKind::Auto, "linux", true),
            WebBackendKind::Cdp
        );
        assert_eq!(
            resolve_effective_backend(WebBackendKind::Auto, "linux", false),
            WebBackendKind::StaticReader
        );
        assert_eq!(
            resolve_effective_backend(WebBackendKind::StaticReader, "macos", true),
            WebBackendKind::StaticReader
        );
    }

    #[test]
    fn rgba_to_bgra_frame_swaps_red_and_blue_and_builds_render_image() {
        let frame = DecodedWebFrame::from_rgba(1, 1, vec![10, 20, 30, 255]);
        assert_eq!(frame.bgra_bytes, vec![30, 20, 10, 255]);
        let img = frame.to_render_image().expect("render image");
        assert_eq!(img.frame_count(), 1);
    }
}
