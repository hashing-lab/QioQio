//! Task C3 end-to-end integration (docs/v0.8/TASKS.md C3 / CONTRACTS.md §2
//! D12): live `qioqiod` Gateway Control API <-> Harness `GatewayAuthority`
//! read-through, plus the `qioqio-harness auth` CLI migration round-trip.
//!
//! Isolation guarantees (never touches the user's real `~/.qioqio` or the
//! real OS keychain):
//! - one ephemeral temp `QIOQIO_HOME` per test (daemon `home_override` AND the
//!   CLI subprocess env AND `HOME`);
//! - the daemon runs in-process in `GatewayOnly` mode with
//!   `ServeOptions::ephemeral_ports` (loopback port 0) and
//!   `test_keychain = true` (in-memory keychain);
//! - the CLI subprocess opts into the env-gated file keychain
//!   (`QIOQIO_KEYCHAIN_FILE` inside the temp home) so `--apply` has a backend
//!   on keychain-less platforms;
//! - stdout/stderr of every CLI invocation are asserted free of the planted
//!   plaintext secret.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use qioqio_cli::auth::file_keychain::FileKeychain;
use qioqio_cli::auth::gateway::{GATEWAY_PROVIDERS_REL_PATH, GatewayAuthority};
use qioqio_contract::ProviderProtocol;
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};

/// Unique plaintext secret planted in the legacy store; asserted to NEVER
/// appear in any CLI stdout/stderr.
const UNIQUE_SECRET: &str = "sk-c3-e2e-ZERO-LEAK-TOKEN-9f1a2b3c4d5e6f7a";

const LIVE_PROVIDER_ID: &str = "c3-live";
const LIVE_BASE_URL: &str = "https://c3-live.example.test/v1";
const MIG_PROVIDER_ID: &str = "c3-mig";
const MIG_BASE_URL: &str = "https://c3-mig.example.test/v1";

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qioqio-cli-c3-e2e-{tag}-{}-{}",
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
/// gateway daemon's own integration harness; loopback only.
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
    home.join("c3-e2e-keychain.json")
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
        .env_remove("QIOQIO_GATEWAY_AUTH");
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

fn write_legacy_credentials(home: &Path) {
    let toml = format!(
        "[providers.{MIG_PROVIDER_ID}]\n\
         api_key = \"{UNIQUE_SECRET}\"\n\
         base_url = \"{MIG_BASE_URL}\"\n\
         adapter_kind = \"openai\"\n\
         source = \"manual\"\n"
    );
    std::fs::write(home.join("credentials.toml"), toml).expect("write legacy credentials.toml");
}

fn registry_path(home: &Path) -> PathBuf {
    home.join(GATEWAY_PROVIDERS_REL_PATH)
}

fn json_providers(stdout: &str) -> Vec<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("status stdout is not JSON ({err}): {stdout}"));
    value
        .get("providers")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default()
}

fn find_provider<'a>(providers: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    providers
        .iter()
        .find(|p| {
            p.get("id").or_else(|| p.get("provider_id")).and_then(|v| v.as_str()) == Some(id)
        })
        .unwrap_or_else(|| panic!("provider '{id}' missing from: {providers:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_gateway_control_api_feeds_authority_and_auth_cli_round_trips() {
    let home = temp_home("live");

    // --- 1) boot the real unified daemon (GatewayOnly, ephemeral ports,
    //        in-memory test keychain) ------------------------------------
    let mut options = UnifiedDaemonOptions {
        mode: SubsystemMode::GatewayOnly,
        gateway: Default::default(),
        session_registry_path: None,
        remote_hub_bind: None,
    };
    options.gateway.ephemeral_ports = true;
    options.gateway.test_keychain = true;
    options.gateway.home_override = Some(home.clone());
    let daemon = UnifiedDaemonRuntime::start(options)
        .await
        .expect("start qioqiod (GatewayOnly)");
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

    // --- 2) register a provider through the LIVE Control API -------------
    let (status, body) = http_request(
        control_port,
        "POST",
        "/api/providers",
        &token,
        Some(concat!(
            "{",
            "\"id\": \"c3-live\",",
            "\"name\": \"C3 Live Test\",",
            "\"baseUrl\": \"https://c3-live.example.test/v1\",",
            "\"protocol\": \"openai-compat\"",
            "}"
        )),
    )
    .await;
    assert_eq!(status, 201, "POST /api/providers failed: {body}");
    let (list_status, list_body) = http_request(control_port, "GET", "/api/providers", &token, None).await;
    assert_eq!(list_status, 200, "GET /api/providers failed: {list_body}");
    assert!(
        list_body.contains(LIVE_PROVIDER_ID),
        "daemon registry view missing provider: {list_body}"
    );

    // --- 3) Harness GatewayAuthority reads it back immediately ------------
    let authority = GatewayAuthority::open_with(Some(home.clone()), None)
        .expect("authority opens on daemon-written providers.json");
    let info = authority
        .provider_info(LIVE_PROVIDER_ID)
        .expect("live-registered provider visible");
    assert_eq!(info.base_url.as_deref(), Some(LIVE_BASE_URL));
    assert_eq!(info.protocol, ProviderProtocol::OpenaiCompat);
    assert!(info.enabled);
    assert!(!info.key_stored, "no keychain attached: has_key must be false");

    // --- 4) `auth status --json` against the live state -------------------
    write_legacy_credentials(&home);
    let out = run_cli(&home, &["auth", "status", "--json"]);
    assert!(out.success, "auth status failed: {}", out.stderr);
    assert_no_secret("auth status --json", &out);
    let value: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("status JSON parses");
    assert_eq!(
        value.get("authority").and_then(|v| v.as_str()),
        Some("gateway"),
        "authority must be gateway: {value}"
    );
    assert_eq!(
        value.get("gateway_home").and_then(|v| v.as_str()),
        Some(home.to_str().unwrap()),
        "gateway home must resolve to the temp QIOQIO_HOME"
    );
    assert_eq!(
        value
            .get("keychain_backend")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
        "file"
    );
    let providers = json_providers(&out.stdout);
    let live = find_provider(&providers, LIVE_PROVIDER_ID);
    assert_eq!(
        live.get("base_url").and_then(|v| v.as_str()),
        Some(LIVE_BASE_URL)
    );
    assert_eq!(
        live.get("protocol").and_then(|v| v.as_str()),
        Some("openai-compat")
    );
    assert_eq!(
        live.get("has_key").and_then(serde_json::Value::as_bool),
        Some(false),
        "live-registered provider has no key yet"
    );
    assert!(
        providers
            .iter()
            .all(|p| p.get("id").and_then(|v| v.as_str()) != Some(MIG_PROVIDER_ID)),
        "legacy-only provider must not appear before migration"
    );
    assert_eq!(
        value
            .pointer("/legacy/present")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    // --- 5) `auth migrate-gateway --dry-run --json` writes nothing ---------
    let registry_before = std::fs::read(registry_path(&home)).expect("registry exists (daemon)");
    let legacy_before = std::fs::read(home.join("credentials.toml")).unwrap();
    let keychain_before = keychain_file(&home).is_file();
    let out = run_cli(
        &home,
        &["auth", "migrate-gateway", "--dry-run", "--json"],
    );
    assert!(out.success, "dry-run failed: {}", out.stderr);
    assert_no_secret("migrate dry-run --json", &out);
    let plan: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("dry-run JSON parses");
    assert_eq!(plan.get("mode").and_then(|v| v.as_str()), Some("dry_run"));
    assert!(
        plan.get("outcome").is_none(),
        "dry-run must not report an apply outcome"
    );
    let planned_import = plan
        .get("planned_import")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let planned = find_provider(&planned_import, MIG_PROVIDER_ID);
    assert_eq!(
        planned.get("action").and_then(|v| v.as_str()),
        Some("full_import")
    );
    assert_eq!(
        planned.get("base_url").and_then(|v| v.as_str()),
        Some(MIG_BASE_URL)
    );
    assert_eq!(
        planned.get("has_api_key").and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        std::fs::read(registry_path(&home)).unwrap(),
        registry_before,
        "dry-run must not touch providers.json"
    );
    assert_eq!(
        std::fs::read(home.join("credentials.toml")).unwrap(),
        legacy_before,
        "dry-run must not touch credentials.toml"
    );
    assert_eq!(
        keychain_file(&home).is_file(),
        keychain_before,
        "dry-run must not create the keychain file"
    );

    // --- 6) `auth migrate-gateway --apply --json` imports -----------------
    let out = run_cli(&home, &["auth", "migrate-gateway", "--apply", "--json"]);
    assert!(out.success, "apply failed: {}", out.stderr);
    assert_no_secret("migrate apply --json", &out);
    let applied: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("apply JSON parses");
    assert_eq!(applied.get("mode").and_then(|v| v.as_str()), Some("apply"));
    assert_eq!(
        applied.pointer("/legacy_credentials_deleted").and_then(serde_json::Value::as_bool),
        Some(false),
        "migration must never report deleting the legacy store"
    );
    let outcome = applied.get("outcome").expect("apply outcome present");
    let ids = |field: &str| -> Vec<String> {
        outcome
            .get(field)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(ids("imported_meta"), vec![MIG_PROVIDER_ID.to_owned()]);
    assert_eq!(ids("wrote_keys"), vec![MIG_PROVIDER_ID.to_owned()]);
    assert!(ids("preserved_keys").is_empty());
    assert_eq!(
        std::fs::read(home.join("credentials.toml")).unwrap(),
        legacy_before,
        "apply must not touch credentials.toml"
    );

    // --- 7) post-migration read-through + status flags --------------------
    let authority = GatewayAuthority::open_with(
        Some(home.clone()),
        Some(std::sync::Arc::new(FileKeychain::new(keychain_file(&home))) as _),
    )
    .expect("authority reopens");
    let resolved = authority
        .resolve_auth(MIG_PROVIDER_ID)
        .expect("gateway read-through resolves the migrated provider");
    assert_eq!(resolved.api_key.as_deref(), Some(UNIQUE_SECRET));
    assert_eq!(resolved.base_url.as_deref(), Some(MIG_BASE_URL));

    let out = run_cli(&home, &["auth", "status", "--json"]);
    assert!(out.success, "post-apply status failed: {}", out.stderr);
    assert_no_secret("post-apply status", &out);
    let providers = json_providers(&out.stdout);
    let migrated = find_provider(&providers, MIG_PROVIDER_ID);
    assert_eq!(
        migrated.get("has_key").and_then(serde_json::Value::as_bool),
        Some(true),
        "file keychain presence must surface after apply"
    );
    assert_eq!(
        migrated.get("base_url").and_then(|v| v.as_str()),
        Some(MIG_BASE_URL)
    );
    // The daemon-registered provider is untouched by the migration.
    let live = find_provider(&providers, LIVE_PROVIDER_ID);
    assert_eq!(
        live.get("base_url").and_then(|v| v.as_str()),
        Some(LIVE_BASE_URL)
    );

    // --- 8) text-mode round-trip + idempotent second apply ----------------
    let out = run_cli(&home, &["auth", "migrate-gateway", "--apply"]);
    assert!(out.success, "text apply failed: {}", out.stderr);
    assert_no_secret("text apply", &out);
    assert!(
        out.stdout.contains("preserved existing keys (1): c3-mig"),
        "second apply must preserve the existing key: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains("reminder: legacy credentials.toml was NOT deleted"),
        "apply must remind that the legacy file is kept: {}",
        out.stdout
    );

    let out = run_cli(&home, &["auth", "status"]);
    assert!(out.success, "text status failed: {}", out.stderr);
    assert_no_secret("text status", &out);
    assert!(
        out.stdout.contains("credential authority: gateway"),
        "text status must show gateway authority: {}",
        out.stdout
    );
    assert!(
        out.stdout.contains("has_key=true"),
        "text status must show key presence: {}",
        out.stdout
    );

    let out = run_cli(&home, &["auth", "migrate-gateway"]);
    assert!(out.success, "default dry-run failed: {}", out.stderr);
    assert_no_secret("default dry-run", &out);
    assert!(
        out.stdout.contains("dry-run"),
        "flagless migrate-gateway must default to a dry-run preview: {}",
        out.stdout
    );

    // --- 9) kill-switch falls back to legacy ------------------------------
    let out = run_cli_with(
        &home,
        &["auth", "status", "--json"],
        &[("QIOQIO_GATEWAY_AUTH", Some("0"))],
    );
    assert!(out.success, "kill-switch status failed: {}", out.stderr);
    assert_no_secret("kill-switch status", &out);
    let value: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("kill-switch status JSON parses");
    assert_eq!(
        value.get("authority").and_then(|v| v.as_str()),
        Some("legacy_fallback"),
        "QIOQIO_GATEWAY_AUTH=0 must force legacy fallback"
    );

    // --- shutdown + cleanup -----------------------------------------------
    daemon
        .shutdown()
        .await
        .expect("graceful qioqiod shutdown");
    std::fs::remove_dir_all(&home).ok();
}

/// The `auth` command surface must stay secret-free even when the gateway
/// registry is missing entirely (pure legacy-fallback environment).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_cli_legacy_fallback_without_gateway_registry_is_secret_free() {
    let home = temp_home("fallback");
    write_legacy_credentials(&home);

    let out = run_cli(&home, &["auth", "status", "--json"]);
    assert!(out.success, "status failed: {}", out.stderr);
    assert_no_secret("fallback status", &out);
    let value: serde_json::Value =
        serde_json::from_str(out.stdout.trim()).expect("status JSON parses");
    assert_eq!(
        value.get("authority").and_then(|v| v.as_str()),
        Some("legacy_fallback")
    );
    assert_eq!(
        value.pointer("/legacy/present").and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        value.pointer("/legacy/provider_count").and_then(serde_json::Value::as_u64),
        Some(1)
    );

    let out = run_cli(&home, &["auth", "migrate-gateway", "--dry-run", "--json"]);
    assert!(out.success, "dry-run failed: {}", out.stderr);
    assert_no_secret("fallback dry-run", &out);

    std::fs::remove_dir_all(&home).ok();
}
