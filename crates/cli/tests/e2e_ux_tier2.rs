//! Tier 2 Opaque-Box & Headless UX E2E Suite — Boundaries, Security & Fail-Closed (~81 tests).
//!
//! Staged during Phase A (E2E-A3) against `ORIGINAL_REQUEST.md` (R1–R9),
//! `PROJECT.md § Interface Contracts`, and `TEST_INFRA.md`.
//! Targets `crates/cli/tests/e2e_ux_tier2.rs` in Phase B once M2–M5 land.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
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
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_failure_diagnostic,
    assert_file_mode_0600, assert_pty_restored, assert_session_log_clean, cli_fixture_path,
    count_payload_type, read_events_jsonl, read_head_file, tool_call, write_local_dev_overlay,
    write_overlay_toml,
};
use qioqio_cli::interactive::{
    ControllerEvent, SessionMetrics, TranscriptEntry, TranscriptKind,
    tui::handle_key_event,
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

async fn send_proxy_http_get_host(proxy_port: u16, token: &str, host: &str, target_port: u16) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect proxy");
    let req = format!(
        "GET http://{host}:{target_port}/ping HTTP/1.1\r\nHost: {host}\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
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
        step_count: 2,
        usage: TokenUsage {
            input_tokens: 500,
            output_tokens: 100,
            cached_tokens: 250,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        },
        cache_hit_rate: 0.5,
        head_event_id: Some("ev_2".to_owned()),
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
            "plaintext secret '{secret}' leaked:\n{haystack}"
        );
    }
}

#[path = "e2e_ux_tier2/f03_to_f08_boundaries.rs"]
mod f03_to_f08_boundaries;
#[path = "e2e_ux_tier2/f09_to_f15_edge_cases.rs"]
mod f09_to_f15_edge_cases;
#[path = "e2e_ux_tier2/f16_to_f18_security.rs"]
mod f16_to_f18_security;
