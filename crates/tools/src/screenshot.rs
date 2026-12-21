//! Unified local desktop, active window, and headless web page screenshot tool.
//!
//! Automatically routes capture requests by input:
//! - Providing `url` (or `target = "web"`) renders and captures the page via a headless Chromium/Chrome/Edge binary.
//! - Omitting `url` (or passing `target = "screen"` / `"window"`) captures the local desktop or active window
//!   using native platform utilities (`grim`, `spectacle`, `gnome-screenshot`, `scrot`, `maim`, `import`,
//!   macOS `screencapture`, or Windows PowerShell `CopyFromScreen`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use tokio::process::Command;
use url::Url;

use crate::fs_tools::build_object_schema;

const DEFAULT_WEB_WIDTH: u32 = 1280;
const DEFAULT_WEB_HEIGHT: u32 = 800;
const FULL_PAGE_DEFAULT_HEIGHT: u32 = 2400;
const MIN_WIDTH: u32 = 320;
const MAX_WIDTH: u32 = 3840;
const MIN_HEIGHT: u32 = 240;
const MAX_HEIGHT: u32 = 4320;
const MAX_DELAY_MS: u64 = 10_000;
const WEB_TIMEOUT_SECS: u64 = 25;
const DESKTOP_TIMEOUT_SECS: u64 = 15;

static SHOT_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
enum CaptureMode {
    Screen,
    Window,
    Web { url: String },
}

#[derive(Clone, Debug)]
struct CaptureResult {
    mode_label: &'static str,
    backend: String,
}

#[derive(Clone, Debug, Default)]
pub struct ScreenshotTool {
    session_dir: Option<PathBuf>,
}

impl ScreenshotTool {
    pub fn new() -> Self {
        Self { session_dir: None }
    }

    pub fn with_session_dir(session_dir: Option<PathBuf>) -> Self {
        Self { session_dir }
    }

    fn output_dir(&self, ctx: &ToolContext) -> PathBuf {
        match &self.session_dir {
            Some(dir) => dir.join("screenshots"),
            None => ctx.work_dir.join(".qioqio").join("screenshots"),
        }
    }
}

#[async_trait]
impl Tool for ScreenshotTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "screenshot",
            "Capture a PNG screenshot of the local desktop screen, active window, or any web page URL (`http://`, `https://`, `file://`), and save it into the session screenshots folder. Omit `url` to capture the local desktop/window; provide `url` to render and capture a web page headlessly. The Desktop UI automatically displays screenshot tool results inline, and you can also display any local image inline in Markdown with `![caption](/absolute/path/to/image.png)`.",
            build_object_schema(
                vec![
                    (
                        "url",
                        json!({
                            "type": "string",
                            "description": "Optional web page URL (http://, https://, or file://) to render and capture headlessly. Omit to capture the local desktop screen or active window."
                        }),
                    ),
                    (
                        "target",
                        json!({
                            "type": "string",
                            "enum": ["auto", "screen", "window", "web"],
                            "description": "Capture target: 'auto' (default: 'web' when url is set, otherwise 'screen'), 'screen' (full desktop), 'window' (active window), or 'web' (headless web page)."
                        }),
                    ),
                    (
                        "full_page",
                        json!({
                            "type": "boolean",
                            "description": "For web captures, use a taller viewport (default 2400px height when height is omitted) to capture more vertical content."
                        }),
                    ),
                    (
                        "width",
                        json!({
                            "type": "integer",
                            "minimum": MIN_WIDTH,
                            "maximum": MAX_WIDTH,
                            "description": "Viewport width in pixels for web captures (default: 1280)."
                        }),
                    ),
                    (
                        "height",
                        json!({
                            "type": "integer",
                            "minimum": MIN_HEIGHT,
                            "maximum": MAX_HEIGHT,
                            "description": "Viewport height in pixels for web captures (default: 800, or 2400 when full_page is true)."
                        }),
                    ),
                    (
                        "delay_ms",
                        json!({
                            "type": "integer",
                            "minimum": 0,
                            "maximum": MAX_DELAY_MS,
                            "description": "Optional delay in milliseconds before capture (0..10000)."
                        }),
                    ),
                    (
                        "caption",
                        json!({
                            "type": "string",
                            "description": "Optional short caption for the captured image."
                        }),
                    ),
                ],
                &[],
            ),
        )
        .with_read_only(true)
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mode = match resolve_capture_mode(&args) {
            Ok(mode) => mode,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let full_page = args
            .get("full_page")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let width = args
            .get("width")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(DEFAULT_WEB_WIDTH)
            .clamp(MIN_WIDTH, MAX_WIDTH);
        let default_h = if full_page {
            FULL_PAGE_DEFAULT_HEIGHT
        } else {
            DEFAULT_WEB_HEIGHT
        };
        let height = args
            .get("height")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(default_h)
            .clamp(MIN_HEIGHT, MAX_HEIGHT);
        let delay_ms = args
            .get("delay_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(MAX_DELAY_MS);
        let caption = args
            .get("caption")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let out_dir = self.output_dir(ctx);
        if let Err(err) = tokio::fs::create_dir_all(&out_dir).await {
            return Ok(ToolOutput::err(format!(
                "failed to create screenshots directory '{}': {err}",
                out_dir.display()
            )));
        }

        let seq = SHOT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let filename = format!(
            "shot-{}-{:04x}.png",
            chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f"),
            seq & 0xffff
        );
        let out_path = out_dir.join(filename);

        let capture = match &mode {
            CaptureMode::Web { url } => {
                capture_web(url, &out_path, width, height, delay_ms).await
            }
            CaptureMode::Screen => {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                capture_desktop(false, &out_path).await
            }
            CaptureMode::Window => {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                capture_desktop(true, &out_path).await
            }
        };

        let capture = match capture {
            Ok(res) => res,
            Err(err) => {
                let _ = tokio::fs::remove_file(&out_path).await;
                return Ok(ToolOutput::err(err));
            }
        };

        let canonical_path = tokio::fs::canonicalize(&out_path)
            .await
            .unwrap_or(out_path);
        let bytes = tokio::fs::read(&canonical_path).await.unwrap_or_default();
        let (img_w, img_h) = parse_png_dimensions(&bytes).unwrap_or((0, 0));
        let path_str = canonical_path.to_string_lossy().into_owned();
        let effective_caption = caption.unwrap_or_else(|| match &mode {
            CaptureMode::Web { url } => url.clone(),
            CaptureMode::Window => "Active window screenshot".to_owned(),
            CaptureMode::Screen => "Desktop screenshot".to_owned(),
        });
        let markdown = format!("![{}](<{}>)", escape_alt(&effective_caption), path_str);

        let mut payload = json!({
            "ok": true,
            "path": path_str,
            "mime_type": "image/png",
            "mode": capture.mode_label,
            "backend": capture.backend,
            "width": img_w,
            "height": img_h,
            "bytes": bytes.len(),
            "caption": effective_caption,
            "markdown": markdown,
        });
        if let CaptureMode::Web { url } = &mode {
            payload["url"] = json!(url);
        }

        let mut out = ToolOutput::ok(payload.to_string())
            .with_metadata("image_path", json!(path_str))
            .with_metadata("mime_type", json!("image/png"));
        if img_w > 0 && img_h > 0 {
            out = out
                .with_metadata("width", json!(img_w))
                .with_metadata("height", json!(img_h));
        }
        Ok(out)
    }
}

fn escape_alt(text: &str) -> String {
    text.replace(['[', ']', '\n', '\r'], " ").trim().to_owned()
}

fn resolve_capture_mode(args: &Value) -> Result<CaptureMode, String> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto");

    match target {
        "auto" => match url {
            Some(raw) => Ok(CaptureMode::Web {
                url: validate_web_url(raw)?,
            }),
            None => Ok(CaptureMode::Screen),
        },
        "web" => {
            let raw = url.ok_or_else(|| {
                "screenshot target 'web' requires a non-empty 'url' parameter".to_owned()
            })?;
            Ok(CaptureMode::Web {
                url: validate_web_url(raw)?,
            })
        }
        "screen" => Ok(CaptureMode::Screen),
        "window" => Ok(CaptureMode::Window),
        other => Err(format!(
            "unsupported screenshot target '{other}' (expected 'auto', 'screen', 'window', or 'web')"
        )),
    }
}

fn validate_web_url(raw: &str) -> Result<String, String> {
    let parsed = Url::parse(raw)
        .map_err(|err| format!("invalid screenshot url '{raw}': {err}"))?;
    match parsed.scheme() {
        "http" | "https" | "file" => Ok(parsed.to_string()),
        scheme => Err(format!(
            "unsupported screenshot url scheme '{scheme}' (allowed: http, https, file)"
        )),
    }
}

/// Parses width and height from a standard PNG IHDR chunk (first 24 bytes).
pub fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[0..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

async fn is_valid_png_file(path: &Path) -> bool {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return false;
    };
    parse_png_dimensions(&bytes).is_some()
}

async fn run_capture_cmd(
    program: &str,
    args: &[String],
    out_path: &Path,
    timeout_secs: u64,
    strip_dbus: bool,
) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out_path).await;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if strip_dbus {
        cmd.env_remove("DBUS_SESSION_BUS_ADDRESS");
    }

    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("{program} timed out after {timeout_secs}s"))?
        .map_err(|err| format!("{program} failed to start: {err}"))?;

    if is_valid_png_file(out_path).await {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let detail = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("exit status {}", output.status)
    };
    Err(format!("{program}: {detail}"))
}

fn binary_exists(name: &str) -> bool {
    let p = Path::new(name);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

fn find_browser_binary() -> Option<String> {
    if let Ok(explicit) = std::env::var("QIOQIO_SCREENSHOT_BROWSER") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() && binary_exists(trimmed) {
            return Some(trimmed.to_owned());
        }
    }
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "google-chrome",
        "chromium",
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[&str] = &[
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
        "microsoft-edge-stable",
        "microsoft-edge",
        "brave-browser",
    ];

    candidates
        .iter()
        .find(|cand| binary_exists(cand))
        .map(|s| (*s).to_owned())
}

async fn capture_web(
    url: &str,
    out_path: &Path,
    width: u32,
    height: u32,
    delay_ms: u64,
) -> Result<CaptureResult, String> {
    let Some(browser) = find_browser_binary() else {
        return Err(
            "no headless Chromium/Chrome/Edge browser found in PATH (set QIOQIO_SCREENSHOT_BROWSER or install google-chrome / chromium)".to_owned(),
        );
    };
    // Always use an isolated ephemeral profile + basic password store + stripped D-Bus so
    // headless Chromium never collides with an open browser profile or hangs waiting for
    // KDE KWallet / GNOME Keyring unlock prompts.
    let profile_dir = tempfile::Builder::new()
        .prefix("qioqio-shot-chrome-")
        .tempdir()
        .map_err(|err| format!("failed to create temporary browser profile dir: {err}"))?;
    let user_data_arg = format!("--user-data-dir={}", profile_dir.path().display());
    let out_arg = format!("--screenshot={}", out_path.display());
    let size_arg = format!("--window-size={width},{height}");
    let mut args = vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-sandbox".to_owned(),
        "--hide-scrollbars".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
        "--password-store=basic".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-sync".to_owned(),
        user_data_arg,
        size_arg,
    ];
    if delay_ms > 0 {
        args.push(format!("--virtual-time-budget={delay_ms}"));
    }
    args.push(out_arg);
    args.push(url.to_owned());

    run_capture_cmd(&browser, &args, out_path, WEB_TIMEOUT_SECS, true).await?;
    Ok(CaptureResult {
        mode_label: "web",
        backend: Path::new(&browser)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&browser)
            .to_owned(),
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn capture_desktop(active_window: bool, out_path: &Path) -> Result<CaptureResult, String> {
    let out = out_path.to_string_lossy().into_owned();
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE")
            .ok()
            .is_some_and(|v| v.eq_ignore_ascii_case("wayland"));

    let mut attempts: Vec<(&str, Vec<String>, &'static str)> = Vec::new();
    if active_window {
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-a".into(), "-o".into(), out.clone()],
            "window",
        ));
        attempts.push((
            "gnome-screenshot",
            vec!["-w".into(), "-f".into(), out.clone()],
            "window",
        ));
        attempts.push(("scrot", vec!["-u".into(), out.clone()], "window"));
        if is_wayland {
            attempts.push(("grim", vec![out.clone()], "screen"));
        }
        attempts.push((
            "import",
            vec!["-window".into(), "root".into(), out.clone()],
            "screen",
        ));
    } else {
        if is_wayland {
            attempts.push(("grim", vec![out.clone()], "screen"));
        }
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-m".into(), "-o".into(), out.clone()],
            "screen",
        ));
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-f".into(), "-o".into(), out.clone()],
            "screen",
        ));
        attempts.push((
            "spectacle",
            vec!["-b".into(), "-n".into(), "-a".into(), "-o".into(), out.clone()],
            "window",
        ));
        attempts.push((
            "gnome-screenshot",
            vec!["-f".into(), out.clone()],
            "screen",
        ));
        attempts.push(("scrot", vec![out.clone()], "screen"));
        attempts.push(("maim", vec![out.clone()], "screen"));
        attempts.push((
            "import",
            vec!["-window".into(), "root".into(), out],
            "screen",
        ));
    }

    let mut errors = Vec::new();
    for (program, args, mode_label) in attempts {
        if !binary_exists(program) {
            continue;
        }
        match run_capture_cmd(program, &args, out_path, DESKTOP_TIMEOUT_SECS, false).await {
            Ok(()) => {
                return Ok(CaptureResult {
                    mode_label,
                    backend: program.to_owned(),
                });
            }
            Err(err) => errors.push(err),
        }
    }

    if errors.is_empty() {
        Err("no desktop screenshot utility found in PATH (supported on Linux: grim, spectacle, gnome-screenshot, scrot, maim, import)".to_owned())
    } else {
        Err(format!(
            "all desktop screenshot backends failed: {}",
            errors.join(" | ")
        ))
    }
}

#[cfg(target_os = "macos")]
async fn capture_desktop(active_window: bool, out_path: &Path) -> Result<CaptureResult, String> {
    let out = out_path.to_string_lossy().into_owned();
    let args = vec!["-x".into(), out];
    run_capture_cmd("screencapture", &args, out_path, DESKTOP_TIMEOUT_SECS, false).await?;
    Ok(CaptureResult {
        mode_label: if active_window { "window" } else { "screen" },
        backend: "screencapture".to_owned(),
    })
}

#[cfg(target_os = "windows")]
async fn capture_desktop(_active_window: bool, out_path: &Path) -> Result<CaptureResult, String> {
    let escaped = out_path.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
         $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; \
         $bmp=New-Object System.Drawing.Bitmap $b.Width,$b.Height; \
         $g=[System.Drawing.Graphics]::FromImage($bmp); \
         $g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); \
         $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png); \
         $g.Dispose(); $bmp.Dispose()"
    );
    let args = vec![
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        script,
    ];
    run_capture_cmd("powershell", &args, out_path, DESKTOP_TIMEOUT_SECS, false).await?;
    Ok(CaptureResult {
        mode_label: "screen",
        backend: "powershell".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};

    #[test]
    fn resolves_auto_and_explicit_capture_modes() {
        assert_eq!(resolve_capture_mode(&json!({})), Ok(CaptureMode::Screen));
        assert_eq!(
            resolve_capture_mode(&json!({"target": "window"})),
            Ok(CaptureMode::Window)
        );
        assert_eq!(
            resolve_capture_mode(&json!({"url": "https://example.com"})),
            Ok(CaptureMode::Web {
                url: "https://example.com/".to_owned()
            })
        );
        assert_eq!(
            resolve_capture_mode(&json!({"target": "web", "url": "http://127.0.0.1:8080/app"})),
            Ok(CaptureMode::Web {
                url: "http://127.0.0.1:8080/app".to_owned()
            })
        );
        assert!(resolve_capture_mode(&json!({"target": "web"})).is_err());
        assert!(resolve_capture_mode(&json!({"url": "javascript:alert(1)"})).is_err());
        assert!(resolve_capture_mode(&json!({"target": "bogus"})).is_err());
    }

    #[test]
    fn parses_png_ihdr_dimensions_and_rejects_invalid_bytes() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&800u32.to_be_bytes());
        assert_eq!(parse_png_dimensions(&png), Some((1280, 800)));
        assert_eq!(parse_png_dimensions(b"not a png"), None);
    }

    #[tokio::test]
    async fn web_capture_produces_valid_png_when_headless_browser_installed() {
        if find_browser_binary().is_none() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let html = dir.path().join("page.html");
        std::fs::write(&html, "<html><body><h1>Screenshot Test</h1></body></html>").unwrap();
        let file_url = Url::from_file_path(&html).unwrap().to_string();

        let tool = ScreenshotTool::with_session_dir(Some(dir.path().join("session")));
        let ctx = ToolContext::new(SessionId::new(), AgentId::new(), dir.path().to_path_buf());
        let output = tool
            .execute(
                json!({
                    "url": file_url,
                    "width": 640,
                    "height": 400,
                    "caption": "Local test page"
                }),
                &ctx,
            )
            .await
            .expect("tool execute");
        assert!(!output.is_error, "unexpected error: {}", output.content);
        let parsed: Value = serde_json::from_str(&output.content).expect("json output");
        assert_eq!(parsed["ok"], json!(true));
        assert_eq!(parsed["mode"], json!("web"));
        assert_eq!(parsed["width"], json!(640));
        assert_eq!(parsed["height"], json!(400));
        let shot_path = parsed["path"].as_str().expect("path");
        assert!(Path::new(shot_path).is_file());
        assert_eq!(
            output.metadata.get("image_path").and_then(Value::as_str),
            Some(shot_path)
        );
    }
}
