//! Tier 1 Opaque-Box & Headless UX E2E Suite — Feature Coverage (~86 tests across F1–F18).
//!
//! Staged during Phase A (E2E-A3) against `ORIGINAL_REQUEST.md` (R1–R9),
//! `PROJECT.md § Interface Contracts`, and `TEST_INFRA.md`.
//! Targets `crates/cli/tests/e2e_ux_tier1.rs` in Phase B once M2–M5 land.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::TokenUsage;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

use common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_file_mode_0600,
    assert_lineage_excludes, assert_pty_restored, assert_session_log_clean, cli_fixture_path,
    count_payload_type, read_events_jsonl, read_head_file, tool_call, walk_lineage,
    workspace_root, write_local_dev_overlay, write_overlay_toml,
};
use qioqio_cli::interactive::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
    tui::{TuiAction, handle_key_event},
    tui_render,
    tui_state::ChatAppState,
};

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn render_tui_screen(state: &mut ChatAppState, cols: u16, rows: u16) -> String {
    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend).expect("create TestBackend terminal");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("draw TUI frame");
    buffer_text(terminal.backend())
}

async fn spawn_loopback_http_server() -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    });
    (addr, hits)
}

async fn send_proxy_http_get(proxy_port: u16, token: &str, target_port: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect proxy");
    let req = format!(
        "GET http://127.0.0.1:{target_port}/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.expect("write proxy req");
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn sample_metrics() -> SessionMetrics {
    SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "claude-sonnet-4".to_owned(),
        step_count: 3,
        usage: TokenUsage {
            input_tokens: 1000,
            output_tokens: 250,
            cached_tokens: 800,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.8,
        head_event_id: Some("ev_3".to_owned()),
    }
}

fn chat_plain_local(dir: &TestDir, sess: &Path, mock: &Path) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args(["chat", "--ui", "plain", "--profile", "software-dev", "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(sess)
        .arg("--mock-script")
        .arg(mock)
}

fn assert_no_secrets(haystack: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !haystack.contains(secret),
            "unexpected plaintext secret '{secret}' leaked in output:\n{haystack}"
        );
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).expect("read directory") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[path = "e2e_ux_tier1/f01_to_f03_config_deps.rs"]
mod f01_to_f03_config_deps;
#[path = "e2e_ux_tier1/f04_to_f06_plugins_creds.rs"]
mod f04_to_f06_plugins_creds;
#[path = "e2e_ux_tier1/f07_to_f12_ux_surfaces.rs"]
mod f07_to_f12_ux_surfaces;
#[path = "e2e_ux_tier1/f13_to_f16_hud_rewind_intercept.rs"]
mod f13_to_f16_hud_rewind_intercept;
#[path = "e2e_ux_tier1/f17_f18_distill_docs.rs"]
mod f17_f18_distill_docs;
