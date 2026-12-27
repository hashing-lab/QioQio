//! CDP JSON-RPC protocol types, flat-session command builders, event parsers, and image decoders.

use std::io::Cursor;

use anyhow::Context as _;
use image::ImageEncoder as _;
use serde::Serialize;
use serde_json::{Value, json};

use crate::domain::{
    DecodedWebFrame, WebConsoleEntry, WebConsoleLevel, WebInputEvent, WebMouseButton,
};

/// Decodes encoded JPEG/PNG image bytes into a BGRA `DecodedWebFrame`.
pub fn decode_image_bytes_to_bgra(bytes: &[u8]) -> anyhow::Result<DecodedWebFrame> {
    let (frame, _) = decode_image_bytes_to_bgra_and_png(bytes, false)?;
    Ok(frame)
}

/// Decodes encoded JPEG/PNG image bytes into a BGRA `DecodedWebFrame`, optionally also returning
/// PNG-encoded snapshot bytes (reusing `bytes` directly when already PNG).
pub fn decode_image_bytes_to_bgra_and_png(
    bytes: &[u8],
    include_png: bool,
) -> anyhow::Result<(DecodedWebFrame, Option<Vec<u8>>)> {
    let dyn_img = image::load_from_memory(bytes).context("decode web frame image")?;
    let rgba = dyn_img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let raw_rgba = rgba.into_raw();

    let png_bytes = if include_png {
        if is_png_bytes(bytes) {
            Some(bytes.to_vec())
        } else {
            Some(encode_rgba_to_png(width, height, &raw_rgba)?)
        }
    } else {
        None
    };

    Ok((DecodedWebFrame::from_rgba(width, height, raw_rgba), png_bytes))
}

#[must_use]
pub fn is_png_bytes(bytes: &[u8]) -> bool {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    bytes.len() >= 8 && &bytes[..8] == PNG_SIG
}

pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(Cursor::new(&mut out));
    encoder
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .context("encode RGBA frame as PNG")?;
    Ok(out)
}

/// Outbound CDP JSON-RPC command supporting flat-session (`sessionId`) multiplexing.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CdpCommand {
    pub id: u64,
    pub method: String,
    pub params: Value,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl CdpCommand {
    #[must_use]
    pub fn new(
        id: u64,
        method: impl Into<String>,
        params: Value,
        session_id: Option<String>,
    ) -> Self {
        Self {
            id,
            method: method.into(),
            params,
            session_id,
        }
    }

    pub fn to_json_string(&self) -> anyhow::Result<String> {
        serde_json::to_string(self).context("serialize CDP command")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CdpRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CdpIncoming {
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<CdpRpcError>,
    },
    Event {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
}

/// Parses an inbound CDP WebSocket text frame into either a JSON-RPC response or an event.
pub fn parse_cdp_incoming(raw: &str) -> anyhow::Result<CdpIncoming> {
    let value: Value = serde_json::from_str(raw).context("parse CDP JSON message")?;
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        let error = value.get("error").map(|err| CdpRpcError {
            code: err.get("code").and_then(Value::as_i64).unwrap_or(-1),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown CDP error")
                .to_owned(),
            data: err.get("data").cloned(),
        });
        let result = value.get("result").cloned();
        return Ok(CdpIncoming::Response { id, result, error });
    }

    let method = value
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("CDP message missing both `id` and `method`"))?
        .to_owned();
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(CdpIncoming::Event {
        method,
        params,
        session_id,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct CdpScreencastMetadata {
    pub offset_top: f64,
    pub page_scale_factor: f64,
    pub device_width: f64,
    pub device_height: f64,
    pub scroll_offset_x: f64,
    pub scroll_offset_y: f64,
    pub timestamp: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CdpParsedEvent {
    ScreencastFrame {
        data_base64: String,
        ack_session_id: i64,
        metadata: Option<CdpScreencastMetadata>,
    },
    FrameNavigated {
        frame_id: String,
        parent_id: Option<String>,
        url: String,
    },
    NavigatedWithinDocument {
        frame_id: String,
        url: String,
    },
    FrameStartedLoading {
        frame_id: String,
    },
    FrameStoppedLoading {
        frame_id: String,
    },
    LoadEventFired {
        timestamp: f64,
    },
    WindowOpen {
        url: String,
        window_name: Option<String>,
    },
    FrameRequestedNavigation {
        frame_id: String,
        url: String,
        disposition: Option<String>,
    },
    TargetCreated {
        target_id: String,
        target_type: String,
        url: String,
        opener_id: Option<String>,
    },
    TargetDestroyed {
        target_id: String,
    },
    ConsoleApiCalled(WebConsoleEntry),
    ExceptionThrown(WebConsoleEntry),
    LogEntryAdded(WebConsoleEntry),
}

/// Parses a CDP event (`method`, `params`) into a strongly typed `CdpParsedEvent`.
#[must_use]
pub fn parse_cdp_event(method: &str, params: &Value, next_entry_seq: u64) -> Option<CdpParsedEvent> {
    match method {
        "Page.screencastFrame" => {
            let data_base64 = params.get("data")?.as_str()?.to_owned();
            let ack_session_id = params.get("sessionId")?.as_i64()?;
            let metadata = params.get("metadata").map(|m| CdpScreencastMetadata {
                offset_top: m.get("offsetTop").and_then(Value::as_f64).unwrap_or(0.0),
                page_scale_factor: m
                    .get("pageScaleFactor")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0),
                device_width: m.get("deviceWidth").and_then(Value::as_f64).unwrap_or(0.0),
                device_height: m.get("deviceHeight").and_then(Value::as_f64).unwrap_or(0.0),
                scroll_offset_x: m
                    .get("scrollOffsetX")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                scroll_offset_y: m
                    .get("scrollOffsetY")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                timestamp: m.get("timestamp").and_then(Value::as_f64),
            });
            Some(CdpParsedEvent::ScreencastFrame {
                data_base64,
                ack_session_id,
                metadata,
            })
        }
        "Page.frameNavigated" => {
            let frame = params.get("frame")?;
            let frame_id = frame.get("id")?.as_str()?.to_owned();
            let parent_id = frame
                .get("parentId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let url = frame.get("url")?.as_str()?.to_owned();
            Some(CdpParsedEvent::FrameNavigated {
                frame_id,
                parent_id,
                url,
            })
        }
        "Page.navigatedWithinDocument" => {
            let frame_id = params.get("frameId")?.as_str()?.to_owned();
            let url = params.get("url")?.as_str()?.to_owned();
            Some(CdpParsedEvent::NavigatedWithinDocument { frame_id, url })
        }
        "Page.frameStartedLoading" => {
            let frame_id = params.get("frameId")?.as_str()?.to_owned();
            Some(CdpParsedEvent::FrameStartedLoading { frame_id })
        }
        "Page.frameStoppedLoading" => {
            let frame_id = params.get("frameId")?.as_str()?.to_owned();
            Some(CdpParsedEvent::FrameStoppedLoading { frame_id })
        }
        "Page.loadEventFired" => {
            let timestamp = params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
            Some(CdpParsedEvent::LoadEventFired { timestamp })
        }
        "Page.windowOpen" => {
            let url = params.get("url")?.as_str()?.to_owned();
            let window_name = params
                .get("windowName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some(CdpParsedEvent::WindowOpen { url, window_name })
        }
        "Page.frameRequestedNavigation" => {
            let frame_id = params.get("frameId")?.as_str()?.to_owned();
            let url = params.get("url")?.as_str()?.to_owned();
            let disposition = params
                .get("disposition")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(CdpParsedEvent::FrameRequestedNavigation {
                frame_id,
                url,
                disposition,
            })
        }
        "Target.targetCreated" => {
            let info = params.get("targetInfo")?;
            let target_id = info.get("targetId")?.as_str()?.to_owned();
            let target_type = info
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("other")
                .to_owned();
            let url = info
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let opener_id = info
                .get("openerId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(CdpParsedEvent::TargetCreated {
                target_id,
                target_type,
                url,
                opener_id,
            })
        }
        "Target.targetDestroyed" => {
            let target_id = params.get("targetId")?.as_str()?.to_owned();
            Some(CdpParsedEvent::TargetDestroyed { target_id })
        }
        "Runtime.consoleAPICalled" => parse_console_api_called(params, next_entry_seq)
            .map(CdpParsedEvent::ConsoleApiCalled),
        "Runtime.exceptionThrown" => parse_exception_thrown(params, next_entry_seq)
            .map(CdpParsedEvent::ExceptionThrown),
        "Log.entryAdded" => {
            parse_log_entry_added(params, next_entry_seq).map(CdpParsedEvent::LogEntryAdded)
        }
        _ => None,
    }
}

fn parse_console_api_called(params: &Value, seq: u64) -> Option<WebConsoleEntry> {
    let kind = params.get("type").and_then(Value::as_str).unwrap_or("log");
    let level = match kind {
        "error" | "assert" => WebConsoleLevel::Error,
        "warning" => WebConsoleLevel::Warning,
        _ => WebConsoleLevel::Log,
    };

    let args = params
        .get("args")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let message = args
        .iter()
        .filter_map(format_remote_object)
        .collect::<Vec<_>>()
        .join(" ");

    let (source_url, line, column, stack) = extract_stack_trace_info(params.get("stackTrace"));
    let timestamp_ms = params
        .get("timestamp")
        .and_then(Value::as_f64)
        .map(|ts| ts as i64)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

    Some(WebConsoleEntry {
        id: format!("cdp-console-{seq}"),
        level,
        message: if message.is_empty() {
            format!("console.{kind}")
        } else {
            message
        },
        source_url,
        line,
        column,
        stack,
        timestamp_ms,
    })
}

fn parse_exception_thrown(params: &Value, seq: u64) -> Option<WebConsoleEntry> {
    let details = params.get("exceptionDetails")?;
    let text = details
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("Uncaught exception");
    let exc_msg = details.get("exception").and_then(format_remote_object);
    let message = match exc_msg {
        Some(detail) if !detail.is_empty() && detail != text => {
            if text.is_empty() {
                detail
            } else {
                format!("{text}: {detail}")
            }
        }
        _ => text.to_owned(),
    };

    let (stack_url, stack_line, stack_col, stack) =
        extract_stack_trace_info(details.get("stackTrace"));

    let source_url = details
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(stack_url);
    let line = details
        .get("lineNumber")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).saturating_add(1))
        .or(stack_line);
    let column = details
        .get("columnNumber")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).saturating_add(1))
        .or(stack_col);

    let timestamp_ms = params
        .get("timestamp")
        .and_then(Value::as_f64)
        .map(|ts| ts as i64)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

    Some(WebConsoleEntry {
        id: format!("cdp-exc-{seq}"),
        level: WebConsoleLevel::Exception,
        message,
        source_url,
        line,
        column,
        stack,
        timestamp_ms,
    })
}

fn parse_log_entry_added(params: &Value, seq: u64) -> Option<WebConsoleEntry> {
    let entry = params.get("entry")?;
    let raw_level = entry.get("level").and_then(Value::as_str).unwrap_or("info");
    let level = match raw_level {
        "error" => WebConsoleLevel::Error,
        "warning" => WebConsoleLevel::Warning,
        _ => WebConsoleLevel::Log,
    };
    let message = entry
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let source_url = entry
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let line = entry
        .get("lineNumber")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).saturating_add(1));
    let timestamp_ms = entry
        .get("timestamp")
        .and_then(Value::as_f64)
        .map(|ts| ts as i64)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

    Some(WebConsoleEntry {
        id: format!("cdp-log-{seq}"),
        level,
        message,
        source_url,
        line,
        column: None,
        stack: None,
        timestamp_ms,
    })
}

fn format_remote_object(obj: &Value) -> Option<String> {
    if let Some(val) = obj.get("value") {
        return match val {
            Value::Null => Some("null".to_owned()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
    }
    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        return Some(desc.to_owned());
    }
    if let Some(unser) = obj.get("unserializableValue").and_then(Value::as_str) {
        return Some(unser.to_owned());
    }
    obj.get("type")
        .and_then(Value::as_str)
        .map(|t| format!("[{t}]"))
}

fn extract_stack_trace_info(
    stack_trace: Option<&Value>,
) -> (Option<String>, Option<u32>, Option<u32>, Option<String>) {
    let Some(frames) = stack_trace
        .and_then(|st| st.get("callFrames"))
        .and_then(Value::as_array)
    else {
        return (None, None, None, None);
    };
    if frames.is_empty() {
        return (None, None, None, None);
    }

    let first = &frames[0];
    let first_url = first
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let first_line = first
        .get("lineNumber")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).saturating_add(1));
    let first_col = first
        .get("columnNumber")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).saturating_add(1));

    let formatted = frames
        .iter()
        .map(|frame| {
            let func = frame
                .get("functionName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("<anonymous>");
            let url = frame
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("<unknown>");
            let line = frame
                .get("lineNumber")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .saturating_add(1);
            let col = frame
                .get("columnNumber")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .saturating_add(1);
            format!("    at {func} ({url}:{line}:{col})")
        })
        .collect::<Vec<_>>()
        .join("\n");

    (
        first_url,
        first_line,
        first_col,
        (!formatted.is_empty()).then_some(formatted),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdpNavHistoryEntry {
    pub id: i64,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdpNavHistory {
    pub current_index: usize,
    pub entries: Vec<CdpNavHistoryEntry>,
}

impl CdpNavHistory {
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.current_index > 0 && !self.entries.is_empty()
    }

    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.current_index.saturating_add(1) < self.entries.len()
    }

    #[must_use]
    pub fn current_entry(&self) -> Option<&CdpNavHistoryEntry> {
        self.entries.get(self.current_index)
    }

    #[must_use]
    pub fn back_entry_id(&self) -> Option<i64> {
        self.current_index
            .checked_sub(1)
            .and_then(|idx| self.entries.get(idx))
            .map(|e| e.id)
    }

    #[must_use]
    pub fn forward_entry_id(&self) -> Option<i64> {
        self.entries.get(self.current_index.saturating_add(1)).map(|e| e.id)
    }
}

#[must_use]
pub fn parse_navigation_history(result: &Value) -> Option<CdpNavHistory> {
    let raw_idx = result.get("currentIndex")?.as_i64()?;
    if raw_idx < 0 {
        return None;
    }
    let current_index = raw_idx as usize;
    let raw_entries = result.get("entries")?.as_array()?;
    let entries = raw_entries
        .iter()
        .filter_map(|e| {
            Some(CdpNavHistoryEntry {
                id: e.get("id")?.as_i64()?,
                url: e.get("url").and_then(Value::as_str).unwrap_or("").to_owned(),
                title: e
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        })
        .collect();
    Some(CdpNavHistory {
        current_index,
        entries,
    })
}

// ---------------------------------------------------------------------------
// CDP Method & Params Builders
// ---------------------------------------------------------------------------

#[must_use]
pub fn target_create_browser_context(dispose_on_detach: bool) -> (&'static str, Value) {
    (
        "Target.createBrowserContext",
        json!({ "disposeOnDetach": dispose_on_detach }),
    )
}

#[must_use]
pub fn target_dispose_browser_context(browser_context_id: &str) -> (&'static str, Value) {
    (
        "Target.disposeBrowserContext",
        json!({ "browserContextId": browser_context_id }),
    )
}

#[must_use]
pub fn target_create_target(url: &str, browser_context_id: Option<&str>) -> (&'static str, Value) {
    let mut params = json!({ "url": url });
    if let Some(ctx_id) = browser_context_id
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("browserContextId".to_owned(), Value::String(ctx_id.to_owned()));
    }
    ("Target.createTarget", params)
}

#[must_use]
pub fn target_attach_to_target(target_id: &str, flatten: bool) -> (&'static str, Value) {
    (
        "Target.attachToTarget",
        json!({ "targetId": target_id, "flatten": flatten }),
    )
}

#[must_use]
pub fn target_close_target(target_id: &str) -> (&'static str, Value) {
    ("Target.closeTarget", json!({ "targetId": target_id }))
}

#[must_use]
pub fn target_set_discover_targets(discover: bool) -> (&'static str, Value) {
    ("Target.setDiscoverTargets", json!({ "discover": discover }))
}

#[must_use]
pub fn page_enable() -> (&'static str, Value) {
    ("Page.enable", json!({}))
}

#[must_use]
pub fn runtime_enable() -> (&'static str, Value) {
    ("Runtime.enable", json!({}))
}

#[must_use]
pub fn log_enable() -> (&'static str, Value) {
    ("Log.enable", json!({}))
}

#[must_use]
pub fn page_navigate(url: &str) -> (&'static str, Value) {
    ("Page.navigate", json!({ "url": url }))
}

#[must_use]
pub fn page_reload(ignore_cache: bool) -> (&'static str, Value) {
    ("Page.reload", json!({ "ignoreCache": ignore_cache }))
}

#[must_use]
pub fn page_stop_loading() -> (&'static str, Value) {
    ("Page.stopLoading", json!({}))
}

#[must_use]
pub fn page_get_navigation_history() -> (&'static str, Value) {
    ("Page.getNavigationHistory", json!({}))
}

#[must_use]
pub fn page_navigate_to_history_entry(entry_id: i64) -> (&'static str, Value) {
    (
        "Page.navigateToHistoryEntry",
        json!({ "entryId": entry_id }),
    )
}

#[must_use]
pub fn page_start_screencast(
    format: &str,
    quality: u8,
    max_width: u32,
    max_height: u32,
    every_nth_frame: u32,
) -> (&'static str, Value) {
    (
        "Page.startScreencast",
        json!({
            "format": format,
            "quality": quality,
            "maxWidth": max_width,
            "maxHeight": max_height,
            "everyNthFrame": every_nth_frame,
        }),
    )
}

#[must_use]
pub fn page_stop_screencast() -> (&'static str, Value) {
    ("Page.stopScreencast", json!({}))
}

#[must_use]
pub fn page_screencast_frame_ack(ack_session_id: i64) -> (&'static str, Value) {
    (
        "Page.screencastFrameAck",
        json!({ "sessionId": ack_session_id }),
    )
}

#[must_use]
pub fn page_capture_screenshot_png() -> (&'static str, Value) {
    ("Page.captureScreenshot", json!({ "format": "png" }))
}

#[must_use]
pub fn emulation_set_device_metrics_override(
    width: u32,
    height: u32,
    device_scale_factor: f32,
) -> (&'static str, Value) {
    (
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": device_scale_factor,
            "mobile": false,
        }),
    )
}

#[must_use]
pub fn emulation_set_page_scale_factor(page_scale_factor: f64) -> (&'static str, Value) {
    (
        "Emulation.setPageScaleFactor",
        json!({ "pageScaleFactor": page_scale_factor }),
    )
}

#[must_use]
pub fn storage_clear_data_for_origin(origin: &str) -> (&'static str, Value) {
    (
        "Storage.clearDataForOrigin",
        json!({ "origin": origin, "storageTypes": "all" }),
    )
}

#[must_use]
pub fn network_clear_browser_cookies() -> (&'static str, Value) {
    ("Network.clearBrowserCookies", json!({}))
}

#[must_use]
pub fn network_clear_browser_cache() -> (&'static str, Value) {
    ("Network.clearBrowserCache", json!({}))
}

#[must_use]
pub fn browser_close() -> (&'static str, Value) {
    ("Browser.close", json!({}))
}

fn cdp_mouse_button(button: WebMouseButton) -> &'static str {
    match button {
        WebMouseButton::Left => "left",
        WebMouseButton::Middle => "middle",
        WebMouseButton::Right => "right",
    }
}

fn windows_virtual_key_code(key: &str) -> Option<u32> {
    match key {
        "Backspace" => Some(8),
        "Tab" => Some(9),
        "Enter" => Some(13),
        "Shift" => Some(16),
        "Control" => Some(17),
        "Alt" => Some(18),
        "Escape" => Some(27),
        "Space" | " " => Some(32),
        "PageUp" => Some(33),
        "PageDown" => Some(34),
        "End" => Some(35),
        "Home" => Some(36),
        "ArrowLeft" => Some(37),
        "ArrowUp" => Some(38),
        "ArrowRight" => Some(39),
        "ArrowDown" => Some(40),
        "Delete" => Some(46),
        other => {
            let mut chars = other.chars();
            let ch = chars.next()?;
            if chars.next().is_none() && ch.is_ascii() {
                Some(ch.to_ascii_uppercase() as u32)
            } else {
                None
            }
        }
    }
}

/// Converts any `WebInputEvent` into a CDP `Input.dispatchMouseEvent` or `Input.dispatchKeyEvent`.
#[must_use]
pub fn web_input_to_cdp_command(event: &WebInputEvent) -> (&'static str, Value) {
    match event {
        WebInputEvent::MouseMove { x, y, modifiers } => (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseMoved",
                "x": x,
                "y": y,
                "button": "none",
                "modifiers": modifiers.cdp_bitmask(),
            }),
        ),
        WebInputEvent::MouseDown {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": cdp_mouse_button(*button),
                "clickCount": (*click_count).max(1),
                "modifiers": modifiers.cdp_bitmask(),
            }),
        ),
        WebInputEvent::MouseUp {
            x,
            y,
            button,
            click_count,
            modifiers,
        } => (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": x,
                "y": y,
                "button": cdp_mouse_button(*button),
                "clickCount": (*click_count).max(1),
                "modifiers": modifiers.cdp_bitmask(),
            }),
        ),
        WebInputEvent::Wheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        } => (
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": delta_x,
                "deltaY": delta_y,
                "modifiers": modifiers.cdp_bitmask(),
            }),
        ),
        WebInputEvent::KeyDown {
            key,
            code,
            text,
            modifiers,
        } => {
            let mut params = json!({
                "type": "keyDown",
                "key": key,
                "code": code,
                "modifiers": modifiers.cdp_bitmask(),
            });
            if let Some(obj) = params.as_object_mut() {
                if let Some(vk) = windows_virtual_key_code(key) {
                    obj.insert("windowsVirtualKeyCode".to_owned(), json!(vk));
                }
                if let Some(txt) = text.as_deref().filter(|s| !s.is_empty()) {
                    obj.insert("text".to_owned(), json!(txt));
                    obj.insert("unmodifiedText".to_owned(), json!(txt));
                }
            }
            ("Input.dispatchKeyEvent", params)
        }
        WebInputEvent::KeyUp {
            key,
            code,
            modifiers,
        } => {
            let mut params = json!({
                "type": "keyUp",
                "key": key,
                "code": code,
                "modifiers": modifiers.cdp_bitmask(),
            });
            if let Some(obj) = params.as_object_mut()
                && let Some(vk) = windows_virtual_key_code(key)
            {
                obj.insert("windowsVirtualKeyCode".to_owned(), json!(vk));
            }
            ("Input.dispatchKeyEvent", params)
        }
        WebInputEvent::Char { text, modifiers } => (
            "Input.dispatchKeyEvent",
            json!({
                "type": "char",
                "text": text,
                "unmodifiedText": text,
                "modifiers": modifiers.cdp_bitmask(),
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::WebModifiers;

    #[test]
    fn serializes_flat_session_cdp_commands_and_input_events() {
        let cmd = CdpCommand::new(
            7,
            "Page.navigate",
            json!({ "url": "https://example.com" }),
            Some("sess-42".to_owned()),
        );
        let parsed: Value = serde_json::from_str(&cmd.to_json_string().unwrap()).unwrap();
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["method"], "Page.navigate");
        assert_eq!(parsed["sessionId"], "sess-42");
        assert_eq!(parsed["params"]["url"], "https://example.com");

        let browser_cmd = CdpCommand::new(1, "Target.createTarget", json!({ "url": "about:blank" }), None);
        let browser_val: Value = serde_json::from_str(&browser_cmd.to_json_string().unwrap()).unwrap();
        assert!(browser_val.get("sessionId").is_none());

        let (m, p) = web_input_to_cdp_command(&WebInputEvent::MouseDown {
            x: 120.5,
            y: 44.0,
            button: WebMouseButton::Left,
            click_count: 1,
            modifiers: WebModifiers {
                control: true,
                shift: true,
                ..Default::default()
            },
        });
        assert_eq!(m, "Input.dispatchMouseEvent");
        assert_eq!(p["type"], "mousePressed");
        assert_eq!(p["button"], "left");
        assert_eq!(p["modifiers"], 2 | 8);

        let (m_wheel, p_wheel) = web_input_to_cdp_command(&WebInputEvent::Wheel {
            x: 10.0,
            y: 20.0,
            delta_x: 0.0,
            delta_y: 120.0,
            modifiers: WebModifiers::default(),
        });
        assert_eq!(m_wheel, "Input.dispatchMouseEvent");
        assert_eq!(p_wheel["type"], "mouseWheel");
        assert_eq!(p_wheel["deltaY"], 120.0);

        let (m_key, p_key) = web_input_to_cdp_command(&WebInputEvent::KeyDown {
            key: "Enter".into(),
            code: "Enter".into(),
            text: Some("\r".into()),
            modifiers: WebModifiers::default(),
        });
        assert_eq!(m_key, "Input.dispatchKeyEvent");
        assert_eq!(p_key["type"], "keyDown");
        assert_eq!(p_key["windowsVirtualKeyCode"], 13);
    }

    #[test]
    fn parses_cdp_incoming_responses_and_events() {
        let resp = parse_cdp_incoming(
            r#"{"id":12,"result":{"targetId":"t-1"},"sessionId":"s-1"}"#,
        )
        .unwrap();
        assert!(matches!(
            resp,
            CdpIncoming::Response {
                id: 12,
                result: Some(_),
                error: None
            }
        ));

        let err = parse_cdp_incoming(
            r#"{"id":13,"error":{"code":-32000,"message":"Not found"}}"#,
        )
        .unwrap();
        assert!(matches!(
            err,
            CdpIncoming::Response {
                id: 13,
                error: Some(CdpRpcError { code: -32000, .. }),
                ..
            }
        ));

        let ev = parse_cdp_incoming(
            r#"{"method":"Page.screencastFrame","sessionId":"s-1","params":{"data":"AAAA","sessionId":99,"metadata":{"deviceWidth":800,"deviceHeight":600}}}"#,
        )
        .unwrap();
        let CdpIncoming::Event {
            method,
            params,
            session_id,
        } = ev
        else {
            panic!("expected event");
        };
        assert_eq!(session_id.as_deref(), Some("s-1"));
        let parsed = parse_cdp_event(&method, &params, 1).unwrap();
        assert!(matches!(
            parsed,
            CdpParsedEvent::ScreencastFrame {
                ack_session_id: 99,
                ..
            }
        ));
    }

    #[test]
    fn parses_console_exception_log_and_window_open_events() {
        let console_params = json!({
            "type": "error",
            "args": [{ "type": "string", "value": "boom" }, { "type": "number", "value": 42 }],
            "timestamp": 1700000000000.0,
            "stackTrace": {
                "callFrames": [{
                    "functionName": "onClick",
                    "url": "http://localhost:3000/app.js",
                    "lineNumber": 9,
                    "columnNumber": 4
                }]
            }
        });
        let CdpParsedEvent::ConsoleApiCalled(entry) =
            parse_cdp_event("Runtime.consoleAPICalled", &console_params, 1).unwrap()
        else {
            panic!("expected ConsoleApiCalled");
        };
        assert_eq!(entry.level, WebConsoleLevel::Error);
        assert_eq!(entry.message, "boom 42");
        assert_eq!(
            entry.source_url.as_deref(),
            Some("http://localhost:3000/app.js")
        );
        assert_eq!(entry.line, Some(10));
        assert_eq!(entry.column, Some(5));
        assert!(entry.stack.unwrap().contains("onClick"));

        let exc_params = json!({
            "timestamp": 1700000001000.0,
            "exceptionDetails": {
                "text": "Uncaught",
                "url": "http://localhost:3000/main.js",
                "lineNumber": 20,
                "columnNumber": 2,
                "exception": { "type": "object", "description": "TypeError: x is not a function" }
            }
        });
        let CdpParsedEvent::ExceptionThrown(exc) =
            parse_cdp_event("Runtime.exceptionThrown", &exc_params, 2).unwrap()
        else {
            panic!("expected ExceptionThrown");
        };
        assert_eq!(exc.level, WebConsoleLevel::Exception);
        assert!(exc.message.contains("TypeError: x is not a function"));
        assert_eq!(exc.line, Some(21));

        let log_params = json!({
            "entry": {
                "level": "error",
                "text": "Failed to load resource: 404",
                "url": "http://localhost:3000/missing.js",
                "lineNumber": 0,
                "timestamp": 1700000002000.0
            }
        });
        let CdpParsedEvent::LogEntryAdded(log) =
            parse_cdp_event("Log.entryAdded", &log_params, 3).unwrap()
        else {
            panic!("expected LogEntryAdded");
        };
        assert_eq!(log.level, WebConsoleLevel::Error);
        assert_eq!(log.message, "Failed to load resource: 404");

        let win_open = parse_cdp_event(
            "Page.windowOpen",
            &json!({ "url": "https://example.com/popup", "windowName": "_blank" }),
            4,
        )
        .unwrap();
        assert_eq!(
            win_open,
            CdpParsedEvent::WindowOpen {
                url: "https://example.com/popup".to_owned(),
                window_name: Some("_blank".to_owned()),
            }
        );
    }

    #[test]
    fn decodes_png_and_jpeg_to_bgra_decoded_web_frame() {
        let mut rgba_img = image::RgbaImage::new(2, 1);
        rgba_img.put_pixel(0, 0, image::Rgba([255, 10, 20, 255]));
        rgba_img.put_pixel(1, 0, image::Rgba([0, 128, 255, 255]));

        // PNG -> BGRA
        let png_bytes = encode_rgba_to_png(2, 1, rgba_img.as_raw()).unwrap();
        assert!(is_png_bytes(&png_bytes));
        let (png_frame, png_out) = decode_image_bytes_to_bgra_and_png(&png_bytes, true).unwrap();
        assert_eq!(png_frame.width, 2);
        assert_eq!(png_frame.height, 1);
        assert_eq!(&png_frame.bgra_bytes[0..4], &[20, 10, 255, 255]);
        assert_eq!(&png_frame.bgra_bytes[4..8], &[255, 128, 0, 255]);
        assert_eq!(png_out.as_deref(), Some(png_bytes.as_slice()));

        // JPEG -> BGRA + re-encoded PNG
        let mut jpeg_bytes = Vec::new();
        let rgb = image::DynamicImage::ImageRgba8(rgba_img).to_rgb8();
        let mut jpeg_enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, 95);
        jpeg_enc.encode_image(&rgb).unwrap();
        assert!(!is_png_bytes(&jpeg_bytes));
        let (jpg_frame, jpg_png) = decode_image_bytes_to_bgra_and_png(&jpeg_bytes, true).unwrap();
        assert_eq!(jpg_frame.width, 2);
        assert_eq!(jpg_frame.height, 1);
        assert!(jpg_frame.bgra_bytes[2] > 200); // R channel at byte 2 (BGRA)
        assert!(jpg_frame.bgra_bytes[4] > 200); // B channel of second pixel at byte 4 (BGRA)
        assert!(is_png_bytes(jpg_png.as_deref().unwrap()));
    }
}
