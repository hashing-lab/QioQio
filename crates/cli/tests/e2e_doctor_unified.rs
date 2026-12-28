//! Task C4 end-to-end integration (docs/v0.8/TASKS.md C4 / CONTRACTS.md §2 &
//! §3): unified `qioqio-harness doctor [--json]` diagnostics against a live
//! in-process `qioqiod` (`UnifiedDaemonRuntime`) plus the Gateway credential
//! authority.
//!
//! Isolation guarantees (never touches the user's real `~/.qioqio` or the
//! real OS keychain):
//! - one ephemeral temp `QIOQIO_HOME` per test (daemon `home_override`, the
//!   session snapshot `session_registry_path`, and the CLI subprocess env +
//!   `HOME`);
//! - the daemon runs in-process in `Unified` mode with
//!   `ServeOptions::ephemeral_ports` (loopback port 0) and
//!   `test_keychain = true` (in-memory keychain) while hosting exactly one
//!   `MockSessionBackend`;
//! - the CLI subprocess opts into the env-gated file keychain
//!   (`QIOQIO_KEYCHAIN_FILE` inside the temp home) so key presence probes
//!   work on keychain-less platforms;
//! - stdout/stderr of every CLI invocation are asserted free of the planted
//!   plaintext secret.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use qioqio_core::SessionId;
use qioqio_daemon::{DaemonHostConfig, IpcEndpoint, MockSessionBackend};
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};

/// Unique plaintext secret planted in the legacy store; asserted to NEVER
/// appear in any CLI stdout/stderr.
const UNIQUE_SECRET: &str = "sk-c4-e2e-ZERO-LEAK-TOKEN-4b7c2d9e8a1f3g5h";

const PROVIDER_ID: &str = "c4-doctor-live";
const PROVIDER_BASE_URL: &str = "https://c4-doctor.example.test/v1";
const HOSTED_SESSION_ID: &str = "sess-doctor-e2e-1";

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qioqio-cli-c4-doctor-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&dir).expect("create temp home");
    dir
}

/// Minimal raw HTTP/1.1 client (Connection: close) — same discipline as the
/// C3 gateway-live harness; loopback only.
async fn http_request(
    port: u16,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect control port");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\
         Authorization: Bearer {token}\r\n"
    );
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.expect("write request");
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).await.expect("write body");
    }
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("response within 10s")
        .expect("read response");
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .unwrap_or((text.as_ref(), ""));
    let status: u16 = head
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    (status, resp_body.to_string())
}

struct CliOutput {
    stdout: String,
    stderr: String,
    success: bool,
}

fn keychain_file(home: &Path) -> PathBuf {
    home.join("c4-e2e-keychain.json")
}

/// Runs the real `qioqio-harness` binary fully isolated against `home`.
fn run_cli(home: &Path, args: &[&str]) -> CliOutput {
    run_cli_with(home, args, &[])
}

fn run_cli_with(home: &Path, args: &[&str], extra_env: &[(&str, Option<&str>)]) -> CliOutput {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    cmd.args(args)
        .env("QIOQIO_HOME", home)
        .env("HOME", home)
        .env("QIOQIO_KEYCHAIN_FILE", keychain_file(home))
        .env_remove("QIOQIO_APP_SUPPORT")
        .env_remove("QIOQIO_GATEWAY_AUTH")
        .env_remove("QIOQIO_ACP_PERSISTENT_SESSION");
    for (key, value) in extra_env {
        match value {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    let output = cmd.output().expect("spawn qioqio-harness");
    CliOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
    }
}

fn assert_no_secret(context: &str, out: &CliOutput) {
    assert!(
        !out.stdout.contains(UNIQUE_SECRET),
        "{context}: plaintext secret leaked to stdout:\n{}",
        out.stdout
    );
    assert!(
        !out.stderr.contains(UNIQUE_SECRET),
        "{context}: plaintext secret leaked to stderr:\n{}",
        out.stderr
    );
}

/// Plants a legacy `credentials.toml` so the doctor exercises (and never
/// leaks) the legacy credential surface.
fn write_legacy_credentials(home: &Path) {
    let toml = format!(
        "[providers.{PROVIDER_ID}-legacy]\n\
         api_key = \"{UNIQUE_SECRET}\"\n\
         base_url = \"{PROVIDER_BASE_URL}\"\n\
         adapter_kind = \"openai\"\n\
         source = \"manual\"\n"
    );
    std::fs::write(home.join("credentials.toml"), toml)
        .expect("write legacy credentials.toml");
}

/// Boots the unified daemon (Gateway + Harness in one process), hosts one
/// mock session, and registers one provider through the LIVE Control API.
/// Returns the running daemon and its bound control port.
async fn boot_unified_daemon_with_session(home: &Path) -> (UnifiedDaemonRuntime, u16) {
    let mut options = UnifiedDaemonOptions {
        mode: SubsystemMode::Unified,
        gateway: Default::default(),
        session_registry_path: Some(
            qioqio_daemon::default_session_registry_path(Some(home.to_str().unwrap()), None),
        ),
        remote_hub_bind: None,
    };
    options.gateway.ephemeral_ports = true;
    options.gateway.test_keychain = true;
    options.gateway.home_override = Some(home.to_path_buf());
    let daemon = UnifiedDaemonRuntime::start(options)
        .await
        .expect("start qioqiod (Unified)");
    let control_port = daemon
        .gateway_ports()
        .expect("gateway ports bound")
        .control;
    let token = std::fs::read_to_string(
        home.join("runtime")
            .join("router")
            .join("state")
            .join("control-api-token"),
    )
    .expect("read control token")
    .trim()
    .to_owned();

    // Host exactly one mock Harness session on a short-lived local socket.
    let sid = SessionId::from_string(HOSTED_SESSION_ID);
    let (backend, notifications) = MockSessionBackend::new(sid.clone());
    // Keep the unix socket path well under the ~108 byte sockaddr limit and
    // inside a directory we own (`bind_unix_socket` chmods the parent 0700,
    // so it must NOT be the shared temp dir root).
    let socket_path = home.join("run").join("doctor-e2e.sock");
    daemon
        .host_session(
            backend,
            notifications,
            DaemonHostConfig::default(),
            IpcEndpoint::UnixSocket(socket_path),
        )
        .await
        .expect("host mock session");

    // Register a provider through the LIVE Gateway Control API.
    let register_body = format!(
        "{{\
         \"id\": \"{PROVIDER_ID}\",\
         \"name\": \"C4 Doctor Live\",\
         \"baseUrl\": \"{PROVIDER_BASE_URL}\",\
         \"protocol\": \"openai-compat\"\
         }}"
    );
    let (status, body) = http_request(
        control_port,
        "POST",
        "/api/providers",
        &token,
        Some(&register_body),
    )
    .await;
    assert_eq!(status, 201, "POST /api/providers failed: {body}");

    (daemon, control_port)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_json_and_text_cover_the_three_unified_surfaces_secret_free() {
    let home = temp_home("live");
    write_legacy_credentials(&home);
    let (daemon, control_port) = boot_unified_daemon_with_session(&home).await;

    // --- `doctor --json`: structured DoctorReport -------------------------
    let out = run_cli(&home, &["doctor", "--json"]);
    assert!(out.success, "doctor --json failed: {}", out.stderr);
    assert_no_secret("doctor --json", &out);
    let report: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("doctor JSON parses cleanly");

    // Surface 1 — unified credential authority (read-through of the live
    // daemon-written providers.json).
    assert_eq!(
        report.pointer("/auth/authority").and_then(serde_json::Value::as_str),
        Some("gateway"),
        "authority must be gateway: {}",
        report.pointer("/auth").map(serde_json::Value::to_string).unwrap_or_default()
    );
    assert_eq!(
        report
            .pointer("/auth/gateway_home")
            .and_then(serde_json::Value::as_str),
        Some(home.to_str().unwrap())
    );
    assert_eq!(
        report
            .pointer("/auth/keychain_backend")
            .and_then(serde_json::Value::as_str),
        Some("file")
    );
    let providers = report
        .pointer("/auth/providers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let live = providers
        .iter()
        .find(|p| p.get("id").and_then(serde_json::Value::as_str) == Some(PROVIDER_ID))
        .unwrap_or_else(|| panic!("gateway-registered provider missing: {providers:?}"));
    assert_eq!(
        live.get("base_url").and_then(serde_json::Value::as_str),
        Some(PROVIDER_BASE_URL)
    );
    assert_eq!(
        report
            .pointer("/auth/registered_providers")
            .and_then(serde_json::Value::as_u64),
        Some(providers.len() as u64),
        "registered_providers must summarize the listed providers"
    );
    assert!(
        !providers.is_empty(),
        "the gateway-registered provider must be listed"
    );
    assert_eq!(
        report.pointer("/legacy/present")
            .or_else(|| report.pointer("/auth/legacy/present"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // Surface 2 — unified qioqiod daemon & hosted sessions.
    assert_eq!(
        report.pointer("/daemon/status").and_then(serde_json::Value::as_str),
        Some("running"),
        "daemon must be reported running: {}",
        report.pointer("/daemon").map(serde_json::Value::to_string).unwrap_or_default()
    );
    assert_eq!(
        report.pointer("/daemon/pid").and_then(serde_json::Value::as_u64),
        Some(std::process::id() as u64),
        "snapshot pid is the in-process daemon owner (this test process)"
    );
    assert_eq!(
        report.pointer("/daemon/mode").and_then(serde_json::Value::as_str),
        Some("unified")
    );
    assert_eq!(
        report
            .pointer("/daemon/gateway_control_port")
            .and_then(serde_json::Value::as_u64),
        Some(control_port as u64),
        "gateway_control_port must mirror the live daemon: {}",
        report.pointer("/daemon").map(serde_json::Value::to_string).unwrap_or_default()
    );
    let hosted = report
        .pointer("/daemon/hosted_session_ids")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert_eq!(hosted.len(), 1, "exactly one hosted session: {hosted:?}");
    assert_eq!(
        hosted[0].as_str(),
        Some(HOSTED_SESSION_ID),
        "hosted session id must surface"
    );
    assert_eq!(
        report
            .pointer("/daemon/hosted_session_count")
            .and_then(serde_json::Value::as_u64),
        Some(1)
    );

    // Surface 3 — local ACP adapter readiness.
    let adapters = report
        .pointer("/acp/adapters")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let bins: Vec<&str> = adapters
        .iter()
        .filter_map(|a| a.get("binary").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(
        bins,
        vec![
            "claude-agent-acp",
            "pi-acp",
            "codex-acp",
            "agy",
            "zcode-acp-server",
            "codebuddy"
        ]
    );
    for adapter in &adapters {
        assert!(
            adapter.get("on_path").and_then(serde_json::Value::as_bool).is_some(),
            "adapter entries must carry on_path: {adapter:?}"
        );
    }
    assert_eq!(
        report
            .pointer("/acp/persistent_session/enabled")
            .and_then(serde_json::Value::as_bool),
        Some(false),
        "no profile/env opt-in in the isolated home"
    );

    // Env opt-in flips persistent_session and labels the source.
    let out = run_cli_with(
        &home,
        &["doctor", "--json"],
        &[("QIOQIO_ACP_PERSISTENT_SESSION", Some("1"))],
    );
    assert!(out.success, "doctor --json (env persistent) failed: {}", out.stderr);
    assert_no_secret("doctor --json (env persistent)", &out);
    let with_env: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("doctor JSON (env persistent) parses");
    assert_eq!(
        with_env
            .pointer("/acp/persistent_session/enabled")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        with_env
            .pointer("/acp/persistent_session/source")
            .and_then(serde_json::Value::as_str),
        Some("env")
    );

    // --- `doctor` text mode mirrors the same surfaces ----------------------
    let out = run_cli(&home, &["doctor"]);
    assert!(out.success, "doctor text failed: {}", out.stderr);
    assert_no_secret("doctor text", &out);
    assert!(
        out.stdout.contains("credential authority: gateway"),
        "text mode must show gateway authority: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains("qioqiod daemon: running"),
        "text mode must show the running daemon: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains(&format!("gateway control port: {control_port}")),
        "text mode must show the live control port: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains(HOSTED_SESSION_ID),
        "text mode must list the hosted session id: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains("persistent session: disabled (source: default)"),
        "text mode must report the persistent-session opt-in: {}",
        out.stdout
    );

    daemon
        .shutdown()
        .await
        .expect("graceful qioqiod shutdown");
    std::fs::remove_dir_all(&home).ok();
}

/// Without any `qioqiod` snapshot the doctor must print a clean, parseable
/// `not_running` state (and stay secret-free even in pure legacy fallback).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_reports_clean_not_running_without_snapshot() {
    let home = temp_home("no-snapshot");
    write_legacy_credentials(&home);
    assert!(
        !home.join("run").join("qioqiod-sessions.json").exists(),
        "precondition: no qioqiod snapshot in the isolated home"
    );

    let out = run_cli(&home, &["doctor", "--json"]);
    assert!(out.success, "doctor --json failed: {}", out.stderr);
    assert_no_secret("doctor --json (no snapshot)", &out);
    let report: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("doctor JSON parses cleanly");
    assert_eq!(
        report.pointer("/daemon/status").and_then(serde_json::Value::as_str),
        Some("not_running")
    );
    assert_eq!(
        report.pointer("/daemon/pid").and_then(serde_json::Value::as_u64),
        None
    );
    assert_eq!(
        report.pointer("/daemon/hosted_session_count").and_then(serde_json::Value::as_u64),
        Some(0)
    );
    assert!(
        report
            .pointer("/daemon/note")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|n| n.contains("no qioqiod session snapshot")),
        "missing snapshot must carry an explanatory note: {:?}",
        report.pointer("/daemon/note")
    );

    let out = run_cli(&home, &["doctor"]);
    assert!(out.success, "doctor text failed: {}", out.stderr);
    assert_no_secret("doctor text (no snapshot)", &out);
    assert!(
        out.stdout.contains("qioqiod daemon: not_running"),
        "text mode must show not_running: {}",
        out.stdout
    );

    std::fs::remove_dir_all(&home).ok();
}

/// A malformed snapshot degrades gracefully to `not_running` — no panic, no
/// failure exit, parseable JSON.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_degrades_gracefully_on_malformed_snapshot() {
    let home = temp_home("broken-snapshot");
    let registry = home.join("run").join("qioqiod-sessions.json");
    std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
    std::fs::write(&registry, b"{ definitely-not-json").unwrap();

    let out = run_cli(&home, &["doctor", "--json"]);
    assert!(
        out.success,
        "malformed snapshot must not fail the doctor: {}",
        out.stderr
    );
    let report: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("doctor JSON parses cleanly");
    assert_eq!(
        report.pointer("/daemon/status").and_then(serde_json::Value::as_str),
        Some("not_running")
    );
    assert_eq!(
        report.pointer("/daemon/pid").and_then(serde_json::Value::as_u64),
        None
    );
    assert!(
        report
            .pointer("/daemon/note")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|n| n.contains("unreadable/unparseable")),
        "malformed snapshot must be explained, got {:?}",
        report.pointer("/daemon/note")
    );

    std::fs::remove_dir_all(&home).ok();
}
