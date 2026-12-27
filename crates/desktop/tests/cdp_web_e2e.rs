//! Offline Mock CDP WebSocket + Real Headless Chromium CDP End-to-End tests.
//!
//! - Mock CDP WebSocket suite (always runs offline): verifies `CdpWebBackend::connect_ws`
//!   handshake, `Target.createTarget` / `Target.attachToTarget`, `Page.startScreencast` ->
//!   `DecodedWebFrame` (BGRA `RenderImage`) + `Page.screencastFrameAck`, mouse/wheel/keyboard
//!   input forwarding, `Runtime.consoleAPICalled` + `Runtime.exceptionThrown`, `Page.windowOpen`,
//!   navigation history, zoom, and blocked non-`http(s)` URLs.
//! - Real Headless Chromium CDP E2E (runs against a local `127.0.0.1` HTTP server when
//!   `qioqio_tools::find_chromium_binary(None).is_some()`): verifies real screencast frames ->
//!   `RenderImage`, `console.error` + uncaught exception + `unhandledrejection`, click-triggered
//!   `window.open` / `target="_blank"` -> `OpenNewTab`, persistent vs incognito profile isolation,
//!   and clean Chromium process termination on drop (zero orphan processes).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use qioqio_desktop::domain::{
    WebBackend as _, WebBackendEvent, WebBackendKind, WebConsoleLevel, WebInputEvent,
    WebModifiers, WebMouseButton, WebProfileConfig,
};
use qioqio_desktop::infra::web_viewer::{CdpWebBackend, cdp_protocol::is_png_bytes};

#[derive(Clone, Debug)]
struct RecordedRpc {
    method: String,
    params: Value,
    session_id: Option<String>,
}

fn tiny_test_jpeg() -> Vec<u8> {
    let mut img = image::RgbImage::new(4, 4);
    for y in 0..4 {
        for x in 0..4 {
            // Distinct R=240, G=30, B=10 so BGRA swap is directly observable.
            img.put_pixel(x, y, image::Rgb([240, 30, 10]));
        }
    }
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95)
        .encode_image(&img)
        .unwrap();
    jpg
}

fn tiny_test_png() -> Vec<u8> {
    let mut img = image::RgbaImage::new(2, 2);
    img.put_pixel(0, 0, image::Rgba([10, 200, 30, 255]));
    let mut png = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(std::io::Cursor::new(&mut png));
    image::ImageEncoder::write_image(enc, &img, 2, 2, image::ExtendedColorType::Rgba8).unwrap();
    png
}

#[tokio::test]
async fn mock_cdp_ws_handshake_screencast_input_console_window_open_and_url_guard() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let recorded = Arc::new(Mutex::new(Vec::<RecordedRpc>::new()));
    let recorded_srv = Arc::clone(&recorded);
    let jpg_b64 = base64::engine::general_purpose::STANDARD.encode(tiny_test_jpeg());
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(tiny_test_png());

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut tx, mut rx) = ws.split();
        let mut history_idx = 0usize;

        while let Some(Ok(Message::Text(raw))) = rx.next().await {
            let val: Value = serde_json::from_str(&raw).unwrap();
            let id = val["id"].as_u64().unwrap();
            let method = val["method"].as_str().unwrap_or("").to_owned();
            let params = val["params"].clone();
            let session_id = val["sessionId"].as_str().map(str::to_owned);

            recorded_srv.lock().unwrap().push(RecordedRpc {
                method: method.clone(),
                params: params.clone(),
                session_id: session_id.clone(),
            });

            let result = match method.as_str() {
                "Target.createTarget" => json!({ "targetId": "tgt-mock-1" }),
                "Target.attachToTarget" => json!({ "sessionId": "sess-mock-1" }),
                "Page.captureScreenshot" => json!({ "data": png_b64 }),
                "Page.navigate" => {
                    let nav_url = params["url"].as_str().unwrap_or("");
                    if nav_url != "about:blank" {
                        if nav_url.contains("/second") {
                            history_idx = 1;
                        }
                        let events = vec![
                            json!({
                                "method": "Page.frameNavigated",
                                "sessionId": "sess-mock-1",
                                "params": { "frame": { "id": "frame-top", "url": nav_url } }
                            }),
                            json!({
                                "method": "Page.screencastFrame",
                                "sessionId": "sess-mock-1",
                                "params": {
                                    "data": jpg_b64,
                                    "sessionId": 42,
                                    "metadata": { "deviceWidth": 960, "deviceHeight": 720 }
                                }
                            }),
                            json!({
                                "method": "Runtime.consoleAPICalled",
                                "sessionId": "sess-mock-1",
                                "params": {
                                    "type": "error",
                                    "args": [{ "type": "string", "value": "mock-console-error" }],
                                    "stackTrace": {
                                        "callFrames": [{
                                            "functionName": "onClick",
                                            "url": "https://example.com/app.js",
                                            "lineNumber": 9,
                                            "columnNumber": 4
                                        }]
                                    }
                                }
                            }),
                            json!({
                                "method": "Runtime.exceptionThrown",
                                "sessionId": "sess-mock-1",
                                "params": {
                                    "exceptionDetails": {
                                        "text": "Uncaught",
                                        "url": "https://example.com/app.js",
                                        "lineNumber": 19,
                                        "columnNumber": 2,
                                        "exception": { "type": "object", "description": "Error: mock boom" }
                                    }
                                }
                            }),
                            json!({
                                "method": "Page.windowOpen",
                                "sessionId": "sess-mock-1",
                                "params": { "url": "https://example.com/new-tab", "windowName": "_blank" }
                            }),
                            json!({
                                "method": "Page.windowOpen",
                                "sessionId": "sess-mock-1",
                                "params": { "url": "javascript:alert(1)", "windowName": "_blank" }
                            }),
                            json!({
                                "method": "Page.loadEventFired",
                                "sessionId": "sess-mock-1",
                                "params": { "timestamp": 123.45 }
                            }),
                        ];
                        for ev in events {
                            let _ = tx.send(Message::Text(ev.to_string().into())).await;
                        }
                    }
                    json!({ "frameId": "frame-top" })
                }
                "Page.getNavigationHistory" => json!({
                    "currentIndex": history_idx,
                    "entries": [
                        { "id": 10, "url": "https://example.com/first", "title": "First Mock" },
                        { "id": 11, "url": "https://example.com/second", "title": "Second Mock" }
                    ]
                }),
                "Page.navigateToHistoryEntry" => {
                    let entry_id = params["entryId"].as_i64().unwrap_or(10);
                    history_idx = if entry_id == 10 { 0 } else { 1 };
                    let target_url = if history_idx == 0 {
                        "https://example.com/first"
                    } else {
                        "https://example.com/second"
                    };
                    let ev = json!({
                        "method": "Page.frameNavigated",
                        "sessionId": "sess-mock-1",
                        "params": { "frame": { "id": "frame-top", "url": target_url } }
                    });
                    let _ = tx.send(Message::Text(ev.to_string().into())).await;
                    json!({})
                }
                _ => json!({}),
            };

            let resp = json!({ "id": id, "result": result });
            if tx.send(Message::Text(resp.to_string().into())).await.is_err() {
                break;
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let mut backend = CdpWebBackend::connect_ws(
        format!("ws://{addr}/devtools/browser/mock-suite"),
        WebProfileConfig {
            profile_dir: tmp.path().join("profile"),
            incognito: false,
            custom_browser_path: None,
            preferred_backend: WebBackendKind::Cdp,
        },
        event_tx,
    );

    // Non-HTTP(S) schemes must fail immediately before dispatching Page.navigate.
    for blocked in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi"] {
        assert!(backend.navigate("tab-1", blocked, false).is_err());
        let ev = event_rx.recv().await.unwrap();
        assert!(matches!(ev, WebBackendEvent::LoadFailed { .. }));
    }

    // Valid navigation runs full CDP handshake, screencast decode, console, and windowOpen.
    backend.resize("tab-1", 960, 720, 1.0).unwrap();
    backend
        .navigate("tab-1", "https://example.com/first", false)
        .unwrap();

    let mut got_render_image = false;
    let mut got_console_err = false;
    let mut got_exception = false;
    let mut opened_urls = Vec::new();
    let mut navigated_urls = Vec::new();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(80), event_rx.recv()).await
        {
            match ev {
                WebBackendEvent::FrameReady {
                    tab_id,
                    frame,
                    png_bytes,
                } => {
                    assert_eq!(tab_id, "tab-1");
                    assert_eq!((frame.width, frame.height), (4, 4));
                    // Verify RGBA -> BGRA swap (B <= 30, R >= 220 -> BGRA[0] <= 30, BGRA[2] >= 220).
                    assert!(frame.bgra_bytes[0] < 40 && frame.bgra_bytes[2] > 200);
                    let render_img = frame.to_render_image();
                    assert!(render_img.is_some(), "expected valid RenderImage");
                    if let Some(png) = png_bytes {
                        assert!(is_png_bytes(&png));
                    }
                    got_render_image = true;
                }
                WebBackendEvent::ConsoleEvent { entry, .. } => match entry.level {
                    WebConsoleLevel::Error if entry.message.contains("mock-console-error") => {
                        assert_eq!(entry.source_url.as_deref(), Some("https://example.com/app.js"));
                        assert_eq!(entry.line, Some(10));
                        got_console_err = true;
                    }
                    WebConsoleLevel::Exception if entry.message.contains("mock boom") => {
                        assert_eq!(entry.line, Some(20));
                        got_exception = true;
                    }
                    _ => {}
                },
                WebBackendEvent::OpenNewTab { opener_tab_id, url } => {
                    assert_eq!(opener_tab_id, "tab-1");
                    opened_urls.push(url);
                }
                WebBackendEvent::Navigated { url, .. } => {
                    navigated_urls.push(url);
                }
                _ => {}
            }
            if got_render_image && got_console_err && got_exception && !opened_urls.is_empty() {
                break;
            }
        }
    }

    assert!(got_render_image, "expected FrameReady -> RenderImage");
    assert!(got_console_err, "expected Runtime.consoleAPICalled error");
    assert!(got_exception, "expected Runtime.exceptionThrown");
    assert_eq!(opened_urls, vec!["https://example.com/new-tab".to_owned()]);
    assert!(navigated_urls.iter().any(|u| u == "https://example.com/first"));

    // Forward mouse move, mouse down/up, wheel, key down/up, zoom, and history navigation.
    let mods = WebModifiers {
        shift: true,
        ..WebModifiers::default()
    };
    backend
        .send_input(
            "tab-1",
            WebInputEvent::MouseMove {
                x: 120.0,
                y: 80.0,
                modifiers: mods,
            },
        )
        .unwrap();
    backend
        .send_input(
            "tab-1",
            WebInputEvent::MouseDown {
                x: 120.0,
                y: 80.0,
                button: WebMouseButton::Left,
                click_count: 1,
                modifiers: mods,
            },
        )
        .unwrap();
    backend
        .send_input(
            "tab-1",
            WebInputEvent::MouseUp {
                x: 120.0,
                y: 80.0,
                button: WebMouseButton::Left,
                click_count: 1,
                modifiers: mods,
            },
        )
        .unwrap();
    backend
        .send_input(
            "tab-1",
            WebInputEvent::Wheel {
                x: 120.0,
                y: 80.0,
                delta_x: 0.0,
                delta_y: 160.0,
                modifiers: WebModifiers::default(),
            },
        )
        .unwrap();
    backend
        .send_input(
            "tab-1",
            WebInputEvent::KeyDown {
                key: "a".into(),
                code: "KeyA".into(),
                text: Some("a".into()),
                modifiers: WebModifiers::default(),
            },
        )
        .unwrap();
    backend
        .send_input(
            "tab-1",
            WebInputEvent::KeyUp {
                key: "a".into(),
                code: "KeyA".into(),
                modifiers: WebModifiers::default(),
            },
        )
        .unwrap();
    backend.set_zoom("tab-1", 1.25).unwrap();
    backend
        .navigate("tab-1", "https://example.com/second", false)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    backend.go_back("tab-1").unwrap();
    backend.go_forward("tab-1").unwrap();
    backend.reload("tab-1").unwrap();

    let wait_rpcs = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < wait_rpcs {
        let ready = {
            let rpcs = recorded.lock().unwrap();
            let has_ack = rpcs.iter().any(|r| {
                r.method == "Page.screencastFrameAck" && r.params["sessionId"] == json!(42)
            });
            let has_key = rpcs.iter().any(|r| {
                r.method == "Input.dispatchKeyEvent" && r.params["key"] == json!("a")
            });
            let has_wheel = rpcs.iter().any(|r| {
                r.method == "Input.dispatchMouseEvent" && r.params["type"] == json!("mouseWheel")
            });
            let has_zoom = rpcs.iter().any(|r| {
                r.method == "Emulation.setPageScaleFactor"
                    && r.params["pageScaleFactor"] == json!(1.25)
            });
            let has_hist_nav = rpcs
                .iter()
                .any(|r| r.method == "Page.navigateToHistoryEntry");
            has_ack && has_key && has_wheel && has_zoom && has_hist_nav
        };
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let rpcs = recorded.lock().unwrap().clone();
    assert!(rpcs.iter().any(|r| r.method == "Target.createTarget"));
    assert!(rpcs.iter().any(|r| {
        r.method == "Target.attachToTarget" && r.params["flatten"] == json!(true)
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Page.startScreencast" && r.session_id.as_deref() == Some("sess-mock-1")
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Page.screencastFrameAck" && r.params["sessionId"] == json!(42)
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Input.dispatchMouseEvent"
            && r.params["type"] == json!("mouseMoved")
            && r.params["x"] == json!(120.0)
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Input.dispatchMouseEvent"
            && r.params["type"] == json!("mousePressed")
            && r.params["button"] == json!("left")
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Input.dispatchMouseEvent"
            && r.params["type"] == json!("mouseWheel")
            && r.params["deltaY"] == json!(160.0)
    }));
    assert!(rpcs.iter().any(|r| {
        r.method == "Input.dispatchKeyEvent"
            && r.params["type"] == json!("keyDown")
            && r.params["key"] == json!("a")
    }));
    assert!(rpcs.iter().any(|r| r.method == "Page.navigateToHistoryEntry"));

    backend.close_tab("tab-1");
    drop(backend);
    server.abort();
}

fn find_working_chromium() -> Option<PathBuf> {
    let discovered = qioqio_tools::browser_discovery::find_chromium_binary(None);
    if let Some(ref p) = discovered
        && std::process::Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    {
        return discovered;
    }
    let home = std::env::var_os("HOME")?;
    let pw = PathBuf::from(home).join(".cache/ms-playwright");
    std::fs::read_dir(pw).ok()?.flatten().find_map(|entry| {
        let cand = entry.path().join("chrome-linux64/chrome");
        (cand.is_file()
            && std::process::Command::new(&cand)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success()))
        .then_some(cand)
    })
}

fn count_proc_matching(needle: &str) -> usize {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmdline = String::from_utf8_lossy(&raw);
        if cmdline.contains(needle) {
            count += 1;
        }
    }
    count
}

async fn spawn_e2e_http_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");

                let (status, body) = match path {
                    "/" => (
                        "200 OK",
                        r#"<!DOCTYPE html>
<html>
<head><title>QioQio Real CDP E2E</title></head>
<body style="margin:0;background:#1e3a8a;color:#ffffff;font-family:sans-serif">
  <a id="open-pop" href="/popup" target="_blank"
     style="display:block;width:100vw;height:100vh;color:#ffffff;text-decoration:none;padding:24px;">
     <h1>QioQio Real CDP E2E</h1>
     <p>Click anywhere to open popup</p>
  </a>
  <script>
    console.error("cdp-e2e-console-error");
    setTimeout(function() { throw new Error("cdp-e2e-uncaught-exception"); }, 30);
    Promise.reject(new Error("cdp-e2e-unhandled-rejection"));
  </script>
</body>
</html>"#
                            .to_owned(),
                    ),
                    "/popup" => (
                        "200 OK",
                        "<!DOCTYPE html><html><head><title>Popup Target</title></head><body><h1>Popup OK</h1></body></html>"
                            .to_owned(),
                    ),
                    "/storage?set=1" => (
                        "200 OK",
                        r#"<!DOCTYPE html>
<html><head><title>Storage Set</title></head>
<body>
<script>
  localStorage.setItem("qioqio_persist", "persist_ok");
  document.cookie = "qioqio_sid=persist42; path=/; max-age=3600";
  console.error("STORAGE_SET_DONE:" + localStorage.getItem("qioqio_persist") + "|" + document.cookie);
</script>
</body></html>"#
                            .to_owned(),
                    ),
                    "/storage?read=1" => (
                        "200 OK",
                        r#"<!DOCTYPE html>
<html><head><title>Storage Read</title></head>
<body>
<script>
  console.error("STORAGE_READ:" + String(localStorage.getItem("qioqio_persist")) + "|" + document.cookie);
</script>
</body></html>"#
                            .to_owned(),
                    ),
                    _ => ("404 Not Found", "Not Found".to_owned()),
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    (addr, handle)
}

#[tokio::test]
async fn real_headless_chromium_cdp_e2e_streams_captures_isolates_and_cleans_up() {
    let Some(browser_bin) = find_working_chromium() else {
        eprintln!(
            "skipping real_headless_chromium_cdp_e2e_streams_captures_isolates_and_cleans_up: no runnable Chromium binary found"
        );
        return;
    };

    let (addr, server) = spawn_e2e_http_server().await;
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let tmp = tempfile::tempdir().unwrap();
    let profile_dir = tmp.path().join("persistent-web-profile");
    let profile_marker = profile_dir.to_string_lossy().into_owned();

    // 1. Live page load: screencast -> RenderImage, console.error, uncaught exception,
    //    unhandledrejection, input-triggered window.open -> OpenNewTab, and persistent storage write.
    {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::new(
            WebProfileConfig {
                profile_dir: profile_dir.clone(),
                incognito: false,
                custom_browser_path: Some(browser_bin.clone()),
                preferred_backend: WebBackendKind::Cdp,
            },
            event_tx,
        );

        backend.resize("main-tab", 800, 600, 1.0).unwrap();
        backend
            .navigate("main-tab", &format!("{base_url}/"), false)
            .unwrap();

        let mut got_render_image = false;
        let mut got_png = false;
        let mut got_console_err = false;
        let mut got_uncaught = false;
        let mut got_unhandled_rej = false;
        let mut got_popup_open = false;
        let mut clicked_for_popup = false;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) =
                tokio::time::timeout(Duration::from_millis(120), event_rx.recv()).await
            {
                match ev {
                    WebBackendEvent::FrameReady {
                        tab_id,
                        frame,
                        png_bytes,
                    } if tab_id == "main-tab" => {
                        assert!(frame.width > 0 && frame.height > 0);
                        assert!(frame.to_render_image().is_some());
                        got_render_image = true;
                        if let Some(png) = png_bytes {
                            assert!(is_png_bytes(&png));
                            got_png = true;
                        }
                        if !clicked_for_popup {
                            clicked_for_popup = true;
                            let _ = backend.send_input(
                                "main-tab",
                                WebInputEvent::MouseMove {
                                    x: 100.0,
                                    y: 100.0,
                                    modifiers: WebModifiers::default(),
                                },
                            );
                            let _ = backend.send_input(
                                "main-tab",
                                WebInputEvent::MouseDown {
                                    x: 100.0,
                                    y: 100.0,
                                    button: WebMouseButton::Left,
                                    click_count: 1,
                                    modifiers: WebModifiers::default(),
                                },
                            );
                            let _ = backend.send_input(
                                "main-tab",
                                WebInputEvent::MouseUp {
                                    x: 100.0,
                                    y: 100.0,
                                    button: WebMouseButton::Left,
                                    click_count: 1,
                                    modifiers: WebModifiers::default(),
                                },
                            );
                        }
                    }
                    WebBackendEvent::ConsoleEvent { entry, .. } => {
                        if entry.message.contains("cdp-e2e-console-error") {
                            got_console_err = true;
                        }
                        if entry.message.contains("cdp-e2e-uncaught-exception") {
                            got_uncaught = true;
                        }
                        if entry.message.contains("cdp-e2e-unhandled-rejection") {
                            got_unhandled_rej = true;
                        }
                    }
                    WebBackendEvent::OpenNewTab { opener_tab_id, url } => {
                        if opener_tab_id == "main-tab" && url.contains("/popup") {
                            got_popup_open = true;
                        }
                    }
                    WebBackendEvent::LoadFailed { error, .. } => {
                        panic!("real Chromium CDP load failed: {error}");
                    }
                    _ => {}
                }
            } else if got_render_image && !clicked_for_popup {
                clicked_for_popup = true;
            }
            if got_render_image
                && got_png
                && got_console_err
                && got_uncaught
                && got_unhandled_rej
                && got_popup_open
            {
                break;
            }
        }

        assert!(got_render_image, "expected real Chromium screencast -> RenderImage");
        assert!(got_png, "expected real Chromium PNG snapshot");
        assert!(got_console_err, "expected console.error capture");
        assert!(got_uncaught, "expected uncaught exception capture");
        assert!(got_unhandled_rej, "expected unhandledrejection capture");
        assert!(got_popup_open, "expected target=_blank / window.open -> OpenNewTab");
        assert!(
            backend.capture_snapshot_png("main-tab").unwrap().is_some(),
            "expected cached PNG snapshot"
        );

        // Seed persistent localStorage & cookie on persistent tab.
        backend.resize("persist-set", 640, 480, 1.0).unwrap();
        backend
            .navigate("persist-set", &format!("{base_url}/storage?set=1"), false)
            .unwrap();
        let mut set_confirmed = false;
        let set_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < set_deadline {
            if let Ok(Some(WebBackendEvent::ConsoleEvent { tab_id, entry })) =
                tokio::time::timeout(Duration::from_millis(100), event_rx.recv()).await
                && tab_id == "persist-set"
                && entry.message.contains("STORAGE_SET_DONE:persist_ok")
            {
                set_confirmed = true;
                break;
            }
        }
        assert!(set_confirmed, "persistent storage set should run");
        assert!(
            count_proc_matching(&profile_marker) > 0,
            "expected active Chromium process for profile {profile_marker}"
        );

        drop(backend);
    }

    // Verify clean Chromium process termination on drop (zero orphan processes).
    let mut cleaned = false;
    for _ in 0..30 {
        if count_proc_matching(&profile_marker) == 0 {
            cleaned = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        cleaned,
        "Chromium process(es) for {profile_marker} did not terminate cleanly on drop"
    );

    // 2. Restart with the same persistent profile dir: persistent tab retains storage/cookie,
    //    while incognito tab in the same browser is strictly isolated!
    {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut backend = CdpWebBackend::new(
            WebProfileConfig {
                profile_dir: profile_dir.clone(),
                incognito: false,
                custom_browser_path: Some(browser_bin),
                preferred_backend: WebBackendKind::Cdp,
            },
            event_tx,
        );

        backend.resize("persist-read", 640, 480, 1.0).unwrap();
        backend
            .navigate("persist-read", &format!("{base_url}/storage?read=1"), false)
            .unwrap();
        backend.resize("incog-read", 640, 480, 1.0).unwrap();
        backend
            .navigate("incog-read", &format!("{base_url}/storage?read=1"), true)
            .unwrap();

        let mut results: HashMap<String, String> = HashMap::new();
        let mut seen_events: Vec<String> = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(ev)) =
                tokio::time::timeout(Duration::from_millis(100), event_rx.recv()).await
            {
                match &ev {
                    WebBackendEvent::ConsoleEvent { tab_id, entry }
                        if entry.message.contains("STORAGE_READ:") =>
                    {
                        results.insert(tab_id.clone(), entry.message.clone());
                    }
                    other => {
                        if seen_events.len() < 40 {
                            seen_events.push(format!("{other:?}"));
                        }
                    }
                }
                if results.contains_key("persist-read") && results.contains_key("incog-read") {
                    break;
                }
            }
        }

        let persist_msg = results.get("persist-read").unwrap_or_else(|| {
            panic!("persistent tab should report storage read; results={results:?}; seen={seen_events:?}")
        });
        assert!(
            persist_msg.contains("STORAGE_READ:persist_ok|")
                && persist_msg.contains("qioqio_sid=persist42"),
            "persistent profile must retain localStorage & cookie across restart, got: {persist_msg}"
        );

        let incog_msg = results
            .get("incog-read")
            .expect("incognito tab should report storage read");
        assert!(
            incog_msg.starts_with("STORAGE_READ:null|") && !incog_msg.contains("qioqio_sid=persist42"),
            "incognito tab must not see persistent localStorage or cookies, got: {incog_msg}"
        );

        drop(backend);
    }

    let mut cleaned_after_second = false;
    for _ in 0..30 {
        if count_proc_matching(&profile_marker) == 0 {
            cleaned_after_second = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        cleaned_after_second,
        "Chromium process(es) for {profile_marker} leaked after second session drop"
    );

    server.abort();
}
