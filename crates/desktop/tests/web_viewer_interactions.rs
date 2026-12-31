//! Black-box headless GPUI acceptance & regression tests for the Embedded Right-Dock Web Viewer.
//!
//! Covers:
//! - Right-dock `+` menu (`New Web Tab`), middle-click tab close, expand/Esc split restore, and
//!   `hdr-toggle-right-dock` expansion reset.
//! - Link routing in chat markdown (`code_block.rs`), Research sources (`sources_tab.rs`), and
//!   preserving OAuth system-browser flows (`oauth_and_env.rs`).
//! - Top-level URL security boundary (`file://`, `javascript:`, `data:` blocked; `http://`/`https://` allowed).
//! - Toolbar & Console Error Drawer actions (Quote URL, Send Screenshot, Send Console Errors,
//!   Incognito toggle, Clear, Send to Chat) and zero autonomous agent right-dock control.
//! - SQLite lazy restart restore (`Dormant`, zero live backend spawns until clicked) & 4-page LRU pool.
//! - Missing-browser fallback UI & pure-Rust `StaticReader` (`DocumentPreview` / `TextView`) against
//!   a local `127.0.0.1` HTTP server.
//! - Viewport occlusion checks (`is_web_viewport_occluded`) across Command Palette, Settings modal,
//!   ContextMenu, and FloatingPopover.
//! - Settings UI controls (`Auto` / `WkWebView` / `Cdp` / `StaticReader`, custom browser path,
//!   default incognito toggle, and clear site data).

mod ui_harness;

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::test::{ClickOptions, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, ElementId, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
    PlatformInput, TestAppContext, point, px,
};
use qioqio_desktop::domain::{
    ContextChipKind, DecodedWebFrame, OpenWebTabMode, PresetId, RightDockTab, WebBackendEvent,
    WebBackendKind, WebConsoleEntry, WebConsoleLevel, WebLifecycleState, WebLoadStatus,
    WebTabState, build_preset_snapshot,
};
use qioqio_desktop::i18n::LanguagePreference;
use qioqio_desktop::infra::db::DesktopDb;
use qioqio_desktop::infra::http_client::GatewayEndpointConfig;
use qioqio_desktop::infra::web_viewer_macos::{
    WebViewportOcclusionInput, WebViewportOcclusionPolicy, is_web_viewport_occluded,
};
use qioqio_desktop::state::{DesktopStore, PrimaryMode};
use qioqio_desktop::ui::popover::has_open_floating_popover;
use ui_harness::UiDriver;

fn launch_en(cx: &mut TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

fn tiny_png_bytes() -> Vec<u8> {
    let mut img = image::RgbaImage::new(2, 2);
    img.put_pixel(0, 0, image::Rgba([220, 40, 40, 255]));
    img.put_pixel(1, 1, image::Rgba([40, 120, 220, 255]));
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(std::io::Cursor::new(&mut out));
    image::ImageEncoder::write_image(encoder, &img, 2, 2, image::ExtendedColorType::Rgba8).unwrap();
    out
}

fn middle_click(ui: &UiDriver, cx: &mut TestAppContext, id: impl Into<ElementId>) {
    let position = ui.bounds(cx, id).center();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Middle,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Middle,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .expect("middle-click element");
}

fn spawn_single_response_http_server(
    status_line: &str,
    content_type: &str,
    body: &str,
) -> (std::net::SocketAddr, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local http listener");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking listener");
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (addr, stop, handle)
}

#[gpui_kit::test]
fn dock_add_menu_middle_close_expand_and_escape_restore(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);

    // Ensure dock is open, then open `+` menu -> New Web Tab.
    if !ui.store_read(cx, |s| s.right_dock_open) {
        ui.click(cx, "hdr-toggle-right-dock");
    }
    ui.open_dock_tab(cx, "new-web-tab");
    ui.assert_visible(cx, "web-toolbar");
    ui.assert_visible(cx, "web-toolbar-address");
    ui.assert_visible(cx, "web-blank-tab-card");
    let first_id = ui
        .store_read(cx, |s| s.active_web_tab().map(|t| t.id.clone()))
        .expect("first web tab created");
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::Web);

    // Open a second web tab from `+` menu, then close the first by middle-click.
    ui.open_dock_tab(cx, "new-web-tab");
    let second_id = ui
        .store_read(cx, |s| s.active_web_tab().map(|t| t.id.clone()))
        .expect("second web tab created");
    assert_ne!(first_id, second_id);

    let first_tab_el = ElementId::Name(format!("dock-tab-web-{first_id}").into());
    let second_tab_el = ElementId::Name(format!("dock-tab-web-{second_id}").into());
    middle_click(&ui, cx, first_tab_el.clone());
    ui.assert_absent(cx, first_tab_el);
    ui.assert_visible(cx, second_tab_el.clone());

    // Expand to main area (`web-toolbar-expand`) -> composer hides; Esc restores split view.
    ui.assert_visible(cx, "cmp-send-circle");
    ui.click(cx, "web-toolbar-expand");
    assert!(ui.store_read(cx, |s| s.web_expanded));
    ui.assert_absent(cx, "cmp-send-circle");

    ui.focus_shell(cx);
    ui.press(cx, "escape");
    assert!(!ui.store_read(cx, |s| s.web_expanded));
    ui.assert_visible(cx, "cmp-send-circle");

    // Re-expand, then toggle dock off via `hdr-toggle-right-dock` -> resets `web_expanded`.
    ui.click(cx, "web-toolbar-expand");
    assert!(ui.store_read(cx, |s| s.web_expanded));
    ui.click(cx, "hdr-toggle-right-dock");
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    assert!(!ui.store_read(cx, |s| s.web_expanded));

    // Re-open dock and close remaining web tab via middle-click.
    ui.click(cx, "hdr-toggle-right-dock");
    ui.assert_visible(cx, second_tab_el.clone());
    middle_click(&ui, cx, second_tab_el.clone());
    ui.assert_absent(cx, second_tab_el);
    assert!(ui.store_read(cx, |s| s.active_thread_web_tabs().is_empty()));
}

#[gpui_kit::test]
fn link_routing_in_chat_research_and_oauth_preservation(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));

    // 1. Chat markdown link (`code_block.rs`): plain click opens DockItem::Web.
    let (_uid, turn1_id) = ui.seed_completed_turn(
        cx,
        "show link",
        "[OpenChatSite](https://example.com/from-chat)",
    );
    let md1_id = ElementId::Name(format!("asst-{turn1_id}").into());
    ui.assert_visible(cx, md1_id.clone());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_at(md1_id.clone(), point(px(14.0), px(10.0)), cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::Web);
    assert_eq!(
        ui.store_read(cx, |s| s.active_web_tab().map(|t| t.url.clone())),
        Some("https://example.com/from-chat".to_owned())
    );
    assert_eq!(cx.opened_url(), None);

    // 2. Ctrl-click & Middle-click on chat markdown link route to system browser (`cx.open_url`).
    let (_uid2, turn2_id) = ui.seed_completed_turn(
        cx,
        "external link",
        "[ExternalLink](https://example.com/external-chat)",
    );
    let md2_id = ElementId::Name(format!("asst-{turn2_id}").into());
    ui.assert_visible(cx, md2_id.clone());
    let tabs_before = ui.store_read(cx, |s| s.web_tabs.len());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_with_options(
            md2_id.clone(),
            ClickOptions::new()
                .with_offset(point(px(14.0), px(10.0)))
                .with_modifiers(Modifiers {
                    control: true,
                    ..Modifiers::default()
                }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/external-chat")
    );
    assert_eq!(ui.store_read(cx, |s| s.web_tabs.len()), tabs_before);

    // Middle-click also routes to system browser.
    let (_uid3, turn3_id) = ui.seed_completed_turn(
        cx,
        "middle link",
        "[MiddleLink](https://example.com/middle-chat)",
    );
    let md3_id = ElementId::Name(format!("asst-{turn3_id}").into());
    ui.assert_visible(cx, md3_id.clone());
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_with_options(
            md3_id.clone(),
            ClickOptions::new()
                .with_offset(point(px(14.0), px(10.0)))
                .with_button(MouseButton::Middle),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/middle-chat")
    );

    // Right-click opens unified context menu with "Open in System Browser" and "Open in Web Tab".
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_with_options(
            md3_id.clone(),
            ClickOptions::new()
                .with_offset(point(px(14.0), px(10.0)))
                .with_button(MouseButton::Right),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    ui.assert_visible(cx, "ctx-item-md-link-open-web");
    ui.assert_visible(cx, "ctx-item-md-link-open-system");
    ui.assert_visible(cx, "ctx-item-md-link-copy");
    ui.click(cx, "ctx-item-md-link-copy");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://example.com/middle-chat")
    );

    // 3. Research Sources (`sources_tab.rs`): normal click -> DockItem::Web, Ctrl-click & context menu -> system browser.
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let sources_dir = dir.path().join(".qioqio/research").join(tid).join("sources");
    std::fs::create_dir_all(&sources_dir).unwrap();
    std::fs::write(
        sources_dir.join("01.meta.json"),
        r#"{"source_id":"src-1","title":"Rust Web Spec","final_url":"https://example.com/research-src"}"#,
    )
    .unwrap();
    ui.store_update(cx, |s| {
        s.open_research_panel(Some(qioqio_desktop::state::ResearchSubTab::Sources));
    });
    ui.assert_visible(cx, "research-source-open-1");

    // Ctrl-click opens system browser without opening web tab for that URL.
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.click_with_modifiers(
            "research-source-open-1",
            Modifiers {
                control: true,
                ..Modifiers::default()
            },
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/research-src")
    );
    assert!(ui.store_read(cx, |s| !s
        .web_tabs
        .values()
        .any(|t| t.url == "https://example.com/research-src")));

    // Right-click menu on research source also exposes Open in Web Tab & Open in System Browser.
    cx.update_window(ui.handle.into(), |_, window, cx| {
        window.right_click("research-source-open-1", cx);
        window.render_frame(cx);
    })
    .unwrap();
    ui.assert_visible(cx, "ctx-item-src-open-web");
    ui.assert_visible(cx, "ctx-item-src-open-system");
    ui.press(cx, "escape");

    // Normal left-click opens DockItem::Web with the research source URL.
    ui.click(cx, "research-source-open-1");
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::Web);
    assert_eq!(
        ui.store_read(cx, |s| s.active_web_tab().map(|t| t.url.clone())),
        Some("https://example.com/research-src".to_owned())
    );

    // 4. OAuth flows (`oauth_and_env.rs`) stay on system browser and never open DockItem::Web.
    let (gw_addr, gw_stop, gw_thread) = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let h = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.contains("/auth") {
                            r#"{"accountId":"sub-test","authMethod":"oauth_pkce","authorizeUrl":"https://auth.example.com/oauth/authorize","state":"st-1","expiresInSecs":300}"#
                        } else {
                            r#"{"id":"sub-test","providerId":"openai","adapterId":"openai_chatgpt","label":"ChatGPT OAuth","enabled":true,"authMethod":"oauth_pkce","authStatus":"pending","health":"unknown","tokenStored":false,"createdAt":0.0,"updatedAt":0.0}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (addr, stop, h)
    };

    let tabs_before_oauth = ui.store_read(cx, |s| s.web_tabs.len());
    ui.store_update(cx, |s| {
        s.http_client.configure_gateway(Some(GatewayEndpointConfig {
            base_url: format!("http://{gw_addr}"),
            bearer_token: None,
        }));
    });
    cx.update(|cx| {
        ui.app_state.update(cx, |app, cx| {
            app.start_oauth_login(
                "openai_chatgpt",
                "ChatGPT OAuth",
                "oauth_pkce",
                cx,
            );
        });
    });
    let oauth_done = ui.wait_until(cx, Duration::from_secs(3), |s| {
        s.pending_oauth_flow.as_ref().is_some_and(|f| !f.busy)
    });
    assert!(oauth_done, "mock OAuth start flow should complete");
    let oauth_flow = ui.store_read(cx, |s| s.pending_oauth_flow.clone());
    assert_eq!(
        oauth_flow.as_ref().and_then(|f| f.authorize_url.clone()),
        Some("https://auth.example.com/oauth/authorize".to_owned()),
        "oauth_flow={oauth_flow:?}"
    );
    // Must never open a DockItem::Web tab for OAuth flows.
    assert_eq!(ui.store_read(cx, |s| s.web_tabs.len()), tabs_before_oauth);
    assert!(ui.store_read(cx, |s| !s
        .web_tabs
        .values()
        .any(|t| t.url.contains("auth.example.com"))));

    gw_stop.store(true, Ordering::Relaxed);
    let _ = gw_thread.join();
}

#[gpui_kit::test]
fn url_security_boundary_blocks_unsafe_schemes_and_allows_http_https(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);
    if !ui.store_read(cx, |s| s.right_dock_open) {
        ui.click(cx, "hdr-toggle-right-dock");
    }
    ui.open_dock_tab(cx, "new-web-tab");
    let tab_id = ui
        .store_read(cx, |s| s.active_web_tab().map(|t| t.id.clone()))
        .unwrap();

    for unsafe_url in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi"] {
        cx.update_window(ui.handle.into(), |_, window, cx| {
            let addr_input = ui.shell.read(cx).web_address_input();
            addr_input.update(cx, |inp, cx| {
                inp.focus(window, cx);
                inp.set_value(unsafe_url, window, cx);
            });
            window.press("enter", cx);
            window.render_frame(cx);
        })
        .unwrap();

        ui.assert_visible(cx, "web-blocked-banner");
        assert!(ui.store_read(cx, |s| matches!(
            s.web_tabs.get(&tab_id).map(|t| &t.load_status),
            Some(WebLoadStatus::BlockedUrl { .. })
        )));
    }

    // Valid local HTTP and HTTPS URLs are allowed and clear the blocked banner.
    let (addr, stop, server) = spawn_single_response_http_server(
        "200 OK",
        "text/html",
        "<html><head><title>Local OK</title></head><body>Allowed</body></html>",
    );
    ui.store_update(cx, |s| {
        s.config.web_viewer.backend = WebBackendKind::StaticReader;
        s.sync_web_viewer_settings();
    });

    for safe_url in [format!("http://127.0.0.1:{}/ok", addr.port()), "https://example.com".to_owned()] {
        if safe_url.starts_with("http://127.0.0.1") {
            cx.update_window(ui.handle.into(), |_, window, cx| {
                let addr_input = ui.shell.read(cx).web_address_input();
                addr_input.update(cx, |inp, cx| {
                    inp.focus(window, cx);
                    inp.set_value(safe_url.clone(), window, cx);
                });
                window.press("enter", cx);
                window.render_frame(cx);
            })
            .unwrap();
        } else {
            ui.store_update(cx, |s| {
                s.navigate_web_tab(&tab_id, &safe_url).expect("https allowed");
            });
        }
        ui.assert_absent(cx, "web-blocked-banner");
        assert!(ui.store_read(cx, |s| !matches!(
            s.web_tabs.get(&tab_id).map(|t| &t.load_status),
            Some(WebLoadStatus::BlockedUrl { .. })
        )));
    }

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
}

#[gpui_kit::test]
fn toolbar_console_drawer_actions_and_no_autonomous_agent_dock_control(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);

    // Agent turns containing URLs must NOT autonomously open or mutate RightDockTab::Web.
    ui.store_update(cx, |s| s.right_dock_open = false);
    ui.seed_completed_turn(
        cx,
        "Check https://example.com/agent-reply",
        "Here is a link: https://example.com/agent-output",
    );
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    assert!(ui.store_read(cx, |s| s.web_tabs.is_empty()));

    // Open web tab explicitly (StaticReader avoids offline network noise from example.com)
    // and seed a frame snapshot + console error + uncaught exception.
    let tab_id = ui.store_update(cx, |s| {
        s.config.web_viewer.backend = WebBackendKind::StaticReader;
        s.sync_web_viewer_settings();
        s.open_web_url("https://example.com/app", OpenWebTabMode::AlwaysNew)
            .unwrap()
    });
    let png = tiny_png_bytes();
    ui.store_update(cx, |s| {
        s.handle_web_backend_event(WebBackendEvent::FrameReady {
            tab_id: tab_id.clone(),
            frame: DecodedWebFrame::from_rgba(2, 2, vec![255; 16]),
            png_bytes: Some(png),
        });
        s.handle_web_backend_event(WebBackendEvent::ConsoleEvent {
            tab_id: tab_id.clone(),
            entry: WebConsoleEntry {
                id: "err-1".into(),
                level: WebConsoleLevel::Error,
                message: "TypeError: cannot read properties".into(),
                source_url: Some("https://example.com/app.js".into()),
                line: Some(42),
                column: Some(9),
                stack: Some("at render (app.js:42:9)".into()),
                timestamp_ms: 1000,
            },
        });
        s.handle_web_backend_event(WebBackendEvent::ConsoleEvent {
            tab_id: tab_id.clone(),
            entry: WebConsoleEntry {
                id: "exc-1".into(),
                level: WebConsoleLevel::Exception,
                message: "Unhandled Promise Rejection: Boom".into(),
                source_url: Some("https://example.com/app.js".into()),
                line: Some(88),
                column: Some(3),
                stack: None,
                timestamp_ms: 1001,
            },
        });
    });

    ui.assert_visible(cx, "web-toolbar-console-badge");
    ui.click(cx, "web-toolbar-quote-url");
    ui.click(cx, "web-toolbar-send-screenshot");
    ui.click(cx, "web-toolbar-send-console");

    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    assert!(chips.iter().any(|c| c.kind == ContextChipKind::WebPage && c.detail.contains("https://example.com/app")));
    assert!(chips.iter().any(|c| c.kind == ContextChipKind::Image));
    assert!(chips.iter().any(|c| c.kind == ContextChipKind::Paste && c.detail.contains("TypeError: cannot read properties")));

    // Open Console drawer via toolbar toggle -> unread error count clears, entries & actions visible.
    ui.click(cx, "web-toolbar-console-toggle");
    ui.assert_visible(cx, "web-console-drawer");
    ui.assert_visible(cx, "web-console-clear");
    ui.assert_visible(cx, "web-console-send-chat");
    ui.assert_visible(cx, "web-console-close");
    assert_eq!(ui.store_read(cx, |s| s.web_tabs[&tab_id].unread_error_count), 0);
    assert_eq!(ui.store_read(cx, |s| s.web_tabs[&tab_id].console_entries.len()), 2);

    // Drawer "Send to Chat" attaches console errors (clear chips first since add_composer_chip deduplicates identical payloads).
    ui.store_update(cx, |s| s.composer_chips.clear());
    ui.click(cx, "web-console-send-chat");
    assert!(ui.store_read(cx, |s| s
        .composer_chips
        .iter()
        .any(|c| c.kind == ContextChipKind::Paste && c.detail.contains("TypeError: cannot read properties"))));

    // Drawer "Clear" clears entries and removes the error badge.
    ui.click(cx, "web-console-clear");
    assert!(ui.store_read(cx, |s| s.web_tabs[&tab_id].console_entries.is_empty()));
    ui.assert_absent(cx, "web-toolbar-console-badge");

    // Re-seed snapshot/console and toggle Incognito -> isolates & clears context.
    ui.store_update(cx, |s| {
        s.handle_web_backend_event(WebBackendEvent::ConsoleEvent {
            tab_id: tab_id.clone(),
            entry: WebConsoleEntry {
                id: "err-2".into(),
                level: WebConsoleLevel::Error,
                message: "before incognito".into(),
                source_url: None,
                line: None,
                column: None,
                stack: None,
                timestamp_ms: 2000,
            },
        });
    });
    ui.click(cx, "web-toolbar-incognito");
    let tab_after = ui.store_read(cx, |s| s.web_tabs[&tab_id].clone());
    assert!(tab_after.incognito);
    assert!(tab_after.console_entries.is_empty());
    assert!(tab_after.last_snapshot_png.is_none());
}

#[gpui_kit::test]
fn lazy_restart_restore_remains_dormant_and_enforces_4_page_lru_pool(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("lazy_lru.sqlite");
    let snap_bytes = tiny_png_bytes();

    let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
    let thread_id = snapshot.threads[0].id.clone();
    {
        let db = DesktopDb::open_file(&db_path).unwrap();
        db.seed_snapshot(&snapshot).unwrap();
        for i in 0..5 {
            db.upsert_web_tab(&WebTabState {
                id: format!("restored-{i}"),
                thread_id: thread_id.clone(),
                position: i,
                url: format!("https://example.com/page-{i}"),
                address_bar_draft: format!("https://example.com/page-{i}"),
                title: format!("Restored Page {i}"),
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
                last_snapshot_png: Some(snap_bytes.clone()),
                last_active_ms: 1000 + i as i64,
                static_document: None,
                active_backend: None,
            })
            .unwrap();
        }
    }

    let ui = UiDriver::launch_with_disk_db(cx, &db_path);
    ui.store_update(cx, |s| {
        s.set_language(LanguagePreference::EnUs);
        // Use StaticReader so no Chromium process is needed during LRU activation assertions.
        s.config.web_viewer.backend = WebBackendKind::StaticReader;
        s.sync_web_viewer_settings();
        let other = s.create_thread(None, Some("Other Thread".into()));
        s.select_thread(&other);
        s.right_dock_open = false;
        s.select_thread(&thread_id);
    });

    // All 5 restored tabs must start Dormant with zero live tabs in LRU pool.
    for i in 0..5 {
        let id = format!("restored-{i}");
        assert_eq!(
            ui.store_read(cx, |s| s.web_tabs[&id].lifecycle),
            WebLifecycleState::Dormant,
            "tab {id} must restore as Dormant"
        );
    }
    assert!(ui.store_read(cx, |s| s.web_lru_live_order.is_empty()));

    // Opening the right dock via header toggle displays the dormant card & tab strip
    // without waking any Dormant tab until clicked.
    if !ui.store_read(cx, |s| s.right_dock_open) {
        ui.click(cx, "hdr-toggle-right-dock");
    }
    ui.assert_visible(cx, "web-hibernated-card");
    assert!(ui.store_read(cx, |s| s.web_lru_live_order.is_empty()));

    // Activate tab 0..4 sequentially in split view (where the multi-tab strip stays visible)
    // to enforce the 4-page LRU cap without waking dormant tabs prematurely.
    let strip_pos = ui.bounds(cx, "dock-tab-web-restored-0").center();
    for i in 0..5 {
        let id = format!("restored-{i}");
        let tab_el = ElementId::Name(format!("dock-tab-web-{id}").into());
        for _ in 0..4 {
            if ui.exists(cx, tab_el.clone()) && ui.find(cx, tab_el.clone()).visible() {
                break;
            }
            cx.update_window(ui.handle.into(), |_, window, cx| {
                window.dispatch_event(
                    gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                        position: strip_pos,
                        delta: gpui_kit::ScrollDelta::Lines(point(0.0, -4.0)),
                        ..Default::default()
                    }),
                    cx,
                );
                window.render_frame(cx);
            })
            .unwrap();
        }
        if ui.exists(cx, tab_el.clone()) && ui.find(cx, tab_el.clone()).visible() {
            ui.click(cx, tab_el);
        } else {
            ui.store_update(cx, |s| s.activate_web_tab(&id));
        }
    }

    assert_eq!(ui.store_read(cx, |s| s.web_lru_live_order.len()), 4);
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-0"].lifecycle),
        WebLifecycleState::Hibernated
    );
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-0"].url.clone()),
        "https://example.com/page-0"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-0"].title.clone()),
        "Restored Page 0"
    );
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-0"].last_snapshot_png.clone())
            .as_deref(),
        Some(snap_bytes.as_slice())
    );
    for i in 1..5 {
        assert_eq!(
            ui.store_read(cx, |s| s.web_tabs[&format!("restored-{i}")].lifecycle),
            WebLifecycleState::Live
        );
    }

    // Reactivating hibernated restored-0 wakes it back to Live, promotes to MRU, and hibernates restored-1.
    if ui.exists(cx, "dock-tab-web-restored-0") && ui.find(cx, "dock-tab-web-restored-0").visible() {
        ui.click(cx, "dock-tab-web-restored-0");
    } else {
        ui.store_update(cx, |s| s.activate_web_tab("restored-0"));
    }
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-0"].lifecycle),
        WebLifecycleState::Live
    );
    assert_eq!(
        ui.store_read(cx, |s| s.web_tabs["restored-1"].lifecycle),
        WebLifecycleState::Hibernated
    );
    assert_eq!(
        ui.store_read(cx, |s| s.web_lru_live_order.last().cloned()),
        Some("restored-0".to_owned())
    );

    // Viewing a Hibernated tab renders the hibernated card with snapshot fallback.
    ui.store_update(cx, |s| {
        let tab = s.web_tabs.get_mut("restored-0").unwrap();
        tab.lifecycle = WebLifecycleState::Hibernated;
        tab.load_status = WebLoadStatus::Idle;
    });
    ui.assert_visible(cx, "web-hibernated-card");
}

#[gpui_kit::test]
fn missing_browser_fallback_loads_static_reader_document(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let html = "<!DOCTYPE html><html><head><title>Local Static Doc</title></head><body><h1>Static Heading</h1><p>Pure Rust reader content.</p></body></html>";
    let (addr, stop, server) = spawn_single_response_http_server("200 OK", "text/html", html);
    let url = format!("http://127.0.0.1:{}/doc", addr.port());

    let ui = launch_en(cx);
    let tab_id = ui.store_update(cx, |s| {
        let id = s.create_blank_web_tab();
        if let Some(tab) = s.web_tabs.get_mut(&id) {
            tab.url = url.clone();
            tab.address_bar_draft = url.clone();
            tab.lifecycle = WebLifecycleState::Live;
        }
        s.handle_web_backend_event(WebBackendEvent::MissingBrowser {
            tab_id: id.clone(),
            guidance: "Install chromium or click Load Static Reader".into(),
        });
        id
    });

    ui.assert_visible(cx, "web-missing-browser-card");
    ui.assert_visible(cx, "web-fallback-static-reader");
    ui.assert_visible(cx, "web-fallback-external");

    // Clicking "Load Static Reader" fetches from the local HTTP server and renders DocumentPreview.
    ui.click(cx, "web-fallback-static-reader");
    let loaded = ui.wait_until(cx, Duration::from_secs(5), |s| {
        s.web_tabs
            .get(&tab_id)
            .is_some_and(|t| matches!(t.load_status, WebLoadStatus::StaticFallback))
    });
    assert!(loaded, "StaticReader should load local HTTP document");

    ui.assert_visible(cx, "web-static-reader-view");
    ui.assert_visible(cx, "web-static-preview-toolbar");
    ui.assert_visible(cx, "web-static-preview-mode");
    ui.assert_visible(cx, "web-static-retry");
    ui.assert_visible(cx, "web-static-external");
    let doc = ui
        .store_read(cx, |s| s.web_tabs[&tab_id].static_document.clone())
        .expect("static document populated");
    assert_eq!(doc.title, "Local Static Doc");
    assert!(doc.content.contains("Static Heading"));
    assert!(doc.content.contains("Pure Rust reader content."));

    // Toggle Static Reader between Preview and Source modes cleanly.
    ui.click(cx, "web-static-preview-source");
    ui.click(cx, "web-static-preview-rendered");

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
}

#[gpui_kit::test]
fn overlay_occlusion_hides_viewport_across_palette_modal_context_menu_and_popover(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);
    ui.store_update(cx, |s| {
        s.open_web_url("https://example.com/occlude", OpenWebTabMode::AlwaysNew)
            .unwrap();
    });

    let occluded = |cx: &mut TestAppContext| -> bool {
        cx.update(|cx| {
            let store = &ui.app_state.read(cx).store;
            let covers_workspace = store.command_palette_open || store.git_modal_open;
            is_web_viewport_occluded(covers_workspace, store, cx)
        })
    };

    assert!(!occluded(cx), "baseline workspace web viewport must not be occluded");
    assert!(!WebViewportOcclusionPolicy::is_occluded(&WebViewportOcclusionInput {
        workspace_mode: true,
        dock_open: true,
        web_tab_active: true,
        ..Default::default()
    }));

    // 1. Command Palette
    ui.click(cx, "sb-search-toggle");
    ui.assert_visible(cx, "cmd-palette-card");
    assert!(occluded(cx), "Command Palette must occlude web viewport");
    ui.click(cx, "cmd-pal-back");
    ui.assert_absent(cx, "cmd-palette-card");
    assert!(!occluded(cx), "closing Command Palette must clear occlusion");

    // 2. Git Modal
    ui.store_update(cx, |s| s.git_modal_open = true);
    assert!(ui.store_read(cx, |s| s.git_modal_open));
    assert!(occluded(cx), "Git modal must occlude web viewport");
    ui.press(cx, "escape");
    assert!(!ui.store_read(cx, |s| s.git_modal_open));
    assert!(!occluded(cx), "closing Git modal must clear occlusion");

    // 3. ContextMenu (dock `+` menu)
    ui.click(cx, "dock-add-tab");
    assert!(occluded(cx), "ContextMenu must occlude web viewport");
    ui.press(cx, "escape");
    assert!(!occluded(cx), "closing ContextMenu must clear occlusion");

    // 4. FloatingPopover (`cmp-backend-popover` or overflow `cmp-more-popover` via `FloatingPopoverRegistry`)
    if ui.exists(cx, "cmp-backend-btn") {
        ui.open_agent_picker(cx);
    } else {
        ui.click(cx, "cmp-more-btn");
        ui.assert_visible(cx, "cmp-more-list");
    }
    assert!(cx.update(|cx| has_open_floating_popover(cx)), "FloatingPopoverRegistry must track open popover");
    assert!(occluded(cx), "FloatingPopover must occlude web viewport");
    ui.press(cx, "escape");
    assert!(!cx.update(|cx| has_open_floating_popover(cx)), "closing FloatingPopover must unregister");
    assert!(!occluded(cx), "closing FloatingPopover must clear occlusion");

    // 5. Model Picker
    ui.open_model_picker(cx);
    assert!(occluded(cx), "Model Picker must occlude web viewport");
    ui.close_model_picker(cx);
    assert!(!occluded(cx), "closing Model Picker must clear occlusion");
}

#[gpui_kit::test]
fn settings_ui_updates_backend_custom_path_incognito_and_clears_site_data(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);

    // Seed a persistent profile file & a web tab with a cached PNG snapshot.
    let profile_dir = ui.store_read(cx, DesktopStore::web_profile_dir);
    std::fs::create_dir_all(&profile_dir).unwrap();
    let cookie_file = profile_dir.join("Cookies");
    std::fs::write(&cookie_file, b"session=secret").unwrap();

    let tab_id = ui.store_update(cx, |s| {
        let id = s
            .open_web_url("https://example.com/settings-test", OpenWebTabMode::AlwaysNew)
            .unwrap();
        s.handle_web_backend_event(WebBackendEvent::FrameReady {
            tab_id: id.clone(),
            frame: DecodedWebFrame::from_rgba(2, 2, vec![255; 16]),
            png_bytes: Some(tiny_png_bytes()),
        });
        id
    });
    assert!(ui.store_read(cx, |s| s.web_tabs[&tab_id].last_snapshot_png.is_some()));

    // Navigate to Settings -> General and verify all Web Viewer settings controls.
    ui.navigate_rail(cx, PrimaryMode::Settings);
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
    ui.scroll(cx, "set-language-row", -300.0);
    ui.assert_visible(cx, "web-viewer-settings-section");

    // Backend selector buttons.
    ui.click(cx, "web-settings-backend-static_reader");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.backend),
        WebBackendKind::StaticReader
    );
    ui.click(cx, "web-settings-backend-cdp");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.backend),
        WebBackendKind::Cdp
    );
    ui.click(cx, "web-settings-backend-wkwebview");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.backend),
        WebBackendKind::WkWebView
    );
    ui.click(cx, "web-settings-backend-auto");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.backend),
        WebBackendKind::Auto
    );

    // Custom browser path apply & clear.
    let fake_bin = tempfile::NamedTempFile::new().unwrap();
    let fake_path = fake_bin.path().display().to_string();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let inp = ui.shell.read(cx).web_custom_browser_path_input();
        inp.update(cx, |i, cx| i.set_value(fake_path.clone(), window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    ui.click(cx, "web-settings-browser-apply");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.custom_browser_path.clone()),
        Some(fake_path)
    );
    ui.assert_visible(cx, "web-settings-browser-clear");
    ui.click(cx, "web-settings-browser-clear");
    assert_eq!(
        ui.store_read(cx, |s| s.config.web_viewer.custom_browser_path.clone()),
        None
    );

    // Default incognito toggle -> new blank web tab inherits incognito.
    assert!(!ui.store_read(cx, |s| s.config.web_viewer.default_incognito));
    ui.click(cx, "web-settings-incognito");
    assert!(ui.store_read(cx, |s| s.config.web_viewer.default_incognito));

    // Clear site data asks for confirmation, then removes persistent profile dir and cached snapshot.
    ui.click(cx, "web-settings-clear-data");
    ui.click(cx, "web-settings-clear-data-confirm");
    assert!(!cookie_file.exists(), "persistent web profile must be cleared");
    assert!(ui.store_read(cx, |s| s.web_tabs[&tab_id].last_snapshot_png.is_none()));

    // Verify default incognito is inherited by newly created web tabs.
    ui.navigate_rail(cx, PrimaryMode::Workspace);
    let incog_id = ui.store_update(cx, DesktopStore::create_blank_web_tab);
    assert!(ui.store_read(cx, |s| s.web_tabs[&incog_id].incognito));
}

#[gpui_kit::test]
fn web_single_fullscreen_button_focuses_only_active_tab_and_summary_panel_toggles_monitor(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = launch_en(cx);
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());

    let tab_id = ui.store_update(cx, |s| {
        s.timelines.entry(tid.clone()).or_default().push(
            qioqio_desktop::domain::TimelineItem::UserMessage {
                id: "u-web-sum".into(),
                text: "Run and monitor".into(),
                chips: Vec::new(),
                timestamp: "now".into(),
                target_member_handles: Vec::new(),
            },
        );
        s.config.summary_panel_mode = qioqio_desktop::domain::SummaryPanelMode::Expanded;
        s.summary_expand.narrow_overlay_expanded = true;
        // Open Files first so right dock has 2 tabs (Files + Web).
        s.open_right_dock_tab(RightDockTab::Files);
        s.open_web_url("http://127.0.0.1:8788", OpenWebTabMode::ReuseMatchingUrl)
            .unwrap()
    });
    ui.render(cx);

    // 1. Split view: only ONE fullscreen button (`web-toolbar-expand`), NO duplicate `dock-web-expand-toggle`.
    ui.assert_visible(cx, "web-toolbar-expand");
    ui.assert_absent(cx, "dock-web-expand-toggle");
    ui.assert_visible(cx, "dock-add-tab");

    // 2. Fullscreen focuses ONLY the active Web tab — multi-tab strip and `+` launcher are hidden.
    ui.click(cx, "web-toolbar-expand");
    assert!(ui.store_read(cx, |s| s.web_expanded));
    ui.assert_visible(cx, "web-toolbar-expand");
    ui.assert_absent(cx, "dock-web-expand-toggle");
    ui.assert_absent(cx, "dock-add-tab");

    // Exit fullscreen back to split view.
    ui.click(cx, "web-toolbar-expand");
    assert!(!ui.store_read(cx, |s| s.web_expanded));
    ui.assert_visible(cx, "dock-add-tab");

    // 3. Summary Panel lists Live Views (decoupled from browser tabs) and supports toggle,
    //    tab-close persistence, multiple entries, remove, and section visibility toggle.
    let (v1, v2) = ui.store_update(cx, |s| {
        let (v1, _) = s
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:8788",
                Some("Run Monitor"),
                Some("Step timeline & score"),
                qioqio_desktop::domain::LiveViewSource::Agent,
                qioqio_desktop::domain::LiveViewHealth::Online,
                Some(false),
            )
            .unwrap();
        let (v2, _) = s
            .register_live_view_for_thread(
                &tid,
                "http://127.0.0.1:9000/metrics",
                Some("Metrics Panel"),
                Some("Throughput & latency"),
                qioqio_desktop::domain::LiveViewSource::Agent,
                qioqio_desktop::domain::LiveViewHealth::Offline,
                Some(false),
            )
            .unwrap();
        (v1, v2)
    });
    ui.render(cx);

    let row1_id = format!("sum-live-view-open-{}", v1.id);
    let row2_id = format!("sum-live-view-open-{}", v2.id);
    let rm2_id = format!("sum-live-view-remove-{}", v2.id);
    ui.assert_visible(cx, "summary-sec-live-views");
    ui.assert_visible(cx, gpui_kit::ElementId::Name(row1_id.clone().into()));
    ui.assert_visible(cx, gpui_kit::ElementId::Name(row2_id.clone().into()));

    // Clicking the currently viewed Live View collapses the right dock while keeping the entry.
    ui.click(cx, gpui_kit::ElementId::Name(row1_id.clone().into()));
    assert!(!ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(ui.store_read(cx, |s| s.active_thread_live_views().len()), 2);

    // Clicking the Live View again reopens the right-dock Web panel.
    ui.click(cx, gpui_kit::ElementId::Name(row1_id.clone().into()));
    assert!(ui.store_read(cx, |s| s.right_dock_open));
    assert_eq!(ui.store_read(cx, |s| s.right_dock_tab), RightDockTab::Web);

    // Closing the Web tab keeps the Live View entry and clicking reopens it.
    ui.store_update(cx, |s| s.close_web_tab(&tab_id));
    ui.render(cx);
    assert!(ui.store_read(cx, |s| s.active_thread_web_tabs().is_empty()));
    ui.assert_visible(cx, gpui_kit::ElementId::Name(row1_id.clone().into()));
    ui.click(cx, gpui_kit::ElementId::Name(row1_id.into()));
    assert_eq!(ui.store_read(cx, |s| s.active_thread_web_tabs().len()), 1);

    // Switching to the second Live View opens it in the right dock.
    ui.click(cx, gpui_kit::ElementId::Name(row2_id.clone().into()));
    assert_eq!(
        ui.store_read(cx, |s| s.active_web_tab().map(|t| t.url.clone())),
        Some("http://127.0.0.1:9000/metrics".to_owned())
    );

    // Removing the second Live View deletes it from Summary Panel.
    ui.click(cx, gpui_kit::ElementId::Name(rm2_id.into()));
    ui.render(cx);
    assert_eq!(ui.store_read(cx, |s| s.active_thread_live_views().len()), 1);
    ui.assert_absent(cx, gpui_kit::ElementId::Name(row2_id.into()));

    // Visibility toggle hides and restores the section.
    ui.store_update(cx, |s| {
        s.toggle_summary_section(qioqio_desktop::state::SummarySectionKind::LiveViews);
    });
    ui.render(cx);
    ui.assert_absent(cx, "summary-sec-live-views");
    ui.store_update(cx, |s| {
        s.toggle_summary_section(qioqio_desktop::state::SummarySectionKind::LiveViews);
    });
    ui.render(cx);
    ui.assert_visible(cx, "summary-sec-live-views");
}
