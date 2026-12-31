//! Unified v0.8 `doctor` diagnostics (task C4; docs/v0.8/TASKS.md C4 /
//! CONTRACTS.md §2 & §3).
//!
//! Builds a structured [`DoctorReport`] covering the three unified v0.8
//! health surfaces (plus a human-readable rendering of the same data):
//!
//! 1. **Unified Credential Authority** — reuses the C2/C3 read-only helpers
//!    (`auth::auth_cli::gather_status_at` / `GatewayAuthority`): active
//!    authority (`gateway` vs `legacy_fallback`), Gateway home, keychain
//!    backend label, registered provider count and `has_key` summary.
//! 2. **Unified `qioqiod` Daemon & Hosted Sessions** — reads the atomic
//!    discovery snapshot at `qioqio_daemon::default_session_registry_path(..)`
//!    (`qioqiod-sessions.json`) and reports `running` / `not_running`, `pid`,
//!    `mode`, `gateway_control_port`, and the hosted session ids. Missing or
//!    malformed snapshots degrade gracefully to `not_running` (never panic).
//! 3. **Local ACP Adapter Readiness** — presence of the configured/common ACP
//!    adapter binaries (`claude-agent-acp`, `pi-acp`, `codex`) on `PATH` and
//!    the effective `persistent_session` opt-in (profile or
//!    `QIOQIO_ACP_PERSISTENT_SESSION`).
//!
//! Secret hygiene mirrors `auth status`: the report only ever carries ids,
//! paths, booleans and counts — plaintext keys are never loaded into (let
//! alone printed from) this module.

use std::collections::BTreeMap;
use std::path::PathBuf;

use qioqio_adapters::ENV_PERSISTENT_SESSION;
use qioqio_daemon::HostedSessionsSnapshot;
use qioqio_profiles::{ProfileConfig, QioqioHome};
use serde::Serialize;

use crate::auth::auth_cli::{AuthLegacyStatus, AuthProviderStatus, gather_status_at};
use crate::auth::gateway::{cli_keychain_backend, gateway_auth_disabled, resolve_gateway_home};
use crate::auth::scanner::{ScannerEnv, find_binary_in_path};

/// Schema version of the serialized [`DoctorReport`].
pub const DOCTOR_REPORT_SCHEMA_VERSION: u32 = 1;

/// `DoctorDaemonSection::status` when the snapshot owner process is alive.
pub const DAEMON_STATUS_RUNNING: &str = "running";
/// `DoctorDaemonSection::status` when no live snapshot owner was confirmed.
pub const DAEMON_STATUS_NOT_RUNNING: &str = "not_running";

/// ACP adapter binaries probed for the unified v0.8 stack (task card C4 + Phase 2 ACP roster).
pub const UNIFIED_ACP_ADAPTER_BINS: &[&str] = &[
    "claude-agent-acp",
    "pi-acp",
    "codex-acp",
    "agy",
    "zcode-acp-server",
    "codebuddy",
];

/// Structured v0.8 diagnostics covering credential authority, the unified
/// `qioqiod` daemon, and local ACP adapter readiness (zero secret material).
#[derive(Clone, Debug, Serialize)]
pub struct DoctorReport {
    pub schema_version: u32,
    pub auth: DoctorAuthSection,
    pub daemon: DoctorDaemonSection,
    pub acp: DoctorAcpSection,
}

/// Surface 1 — unified credential authority (sanitized view of the C3
/// `auth status` core; provider metadata + key presence only).
#[derive(Clone, Debug, Serialize)]
pub struct DoctorAuthSection {
    pub authority: &'static str,
    pub gateway_home: Option<PathBuf>,
    pub gateway_registry_path: Option<PathBuf>,
    pub keychain_backend: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_load_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Number of providers registered in the Gateway `providers.json`.
    pub registered_providers: usize,
    /// How many of them have a key stored in the active keychain backend.
    pub providers_with_key: usize,
    pub providers: Vec<AuthProviderStatus>,
    pub legacy: AuthLegacyStatus,
}

/// Surface 2 — unified `qioqiod` daemon & hosted-session discovery snapshot.
#[derive(Clone, Debug, Serialize)]
pub struct DoctorDaemonSection {
    /// Snapshot path consulted (`qioqiod-sessions.json`).
    pub registry_path: PathBuf,
    /// `running` when a parsed snapshot has a live owner pid; else
    /// `not_running` (missing, unreadable, unparseable, or stale snapshot).
    pub status: &'static str,
    pub pid: Option<u32>,
    pub mode: Option<String>,
    pub gateway_control_port: Option<u16>,
    pub hosted_session_count: usize,
    pub hosted_session_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_source_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_daemon_source_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_source_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon_build_consistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Surface 3 — local ACP adapter readiness.
#[derive(Clone, Debug, Serialize)]
pub struct DoctorAcpSection {
    pub adapters: Vec<DoctorAcpAdapter>,
    pub persistent_session: DoctorAcpPersistentSession,
}

/// One probed ACP adapter binary.
#[derive(Clone, Debug, Serialize)]
pub struct DoctorAcpAdapter {
    pub binary: &'static str,
    /// `true` when the binary resolves on `PATH`.
    pub on_path: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

/// Effective persistent-ACP-session opt-in and where it came from.
#[derive(Clone, Debug, Serialize)]
pub struct DoctorAcpPersistentSession {
    pub enabled: bool,
    /// `env` (process `QIOQIO_ACP_PERSISTENT_SESSION`), `profile` (role /
    /// template binding), or `default` (disabled everywhere).
    pub source: &'static str,
}

/// Gathers the full unified v0.8 diagnostics report (read-only; never loads
/// plaintext secrets).
#[must_use]
pub fn gather_unified_doctor_report(profile: &ProfileConfig, env: &ScannerEnv) -> DoctorReport {
    DoctorReport {
        schema_version: DOCTOR_REPORT_SCHEMA_VERSION,
        auth: gather_auth_section(),
        daemon: gather_daemon_section(),
        acp: gather_acp_section(profile, env),
    }
}

/// Surface 1 — delegates to the C3 `auth status` core so the authority model
/// stays single-sourced.
fn gather_auth_section() -> DoctorAuthSection {
    let legacy_home = QioqioHome::resolve(None);
    let (keychain, keychain_kind) = cli_keychain_backend();
    let gateway_home = resolve_gateway_home(
        std::env::var_os("QIOQIO_HOME").as_deref(),
        std::env::var_os("QIOQIO_APP_SUPPORT").as_deref(),
        std::env::var_os("HOME").as_deref(),
    );
    let disabled =
        gateway_auth_disabled(std::env::var("QIOQIO_GATEWAY_AUTH").ok().as_deref());
    let status = gather_status_at(
        &legacy_home,
        gateway_home.as_deref(),
        keychain,
        keychain_kind,
        disabled,
    );
    let providers_with_key = status.providers.iter().filter(|p| p.has_key).count();
    DoctorAuthSection {
        authority: status.authority,
        gateway_home: status.gateway_home,
        gateway_registry_path: status.gateway_registry_path,
        keychain_backend: status.keychain_backend,
        gateway_load_note: status.gateway_load_note,
        fallback_reason: status.fallback_reason,
        registered_providers: status.providers.len(),
        providers_with_key,
        providers: status.providers,
        legacy: status.legacy,
    }
}

/// Surface 2 — reads the `qioqiod` hosted-session discovery snapshot and
/// degrades gracefully to `not_running` when it is missing or malformed.
fn gather_daemon_section() -> DoctorDaemonSection {
    let registry_path = qioqio_daemon::default_session_registry_path(
        std::env::var("QIOQIO_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    );
    gather_daemon_section_at(&registry_path)
}

/// Injectable core of [`gather_daemon_section`] (unit tests pass isolated
/// snapshot paths).
fn gather_daemon_section_at(registry_path: &std::path::Path) -> DoctorDaemonSection {
    let registry_path = registry_path.to_path_buf();
    let mut section = DoctorDaemonSection {
        registry_path: registry_path.clone(),
        status: DAEMON_STATUS_NOT_RUNNING,
        pid: None,
        mode: None,
        gateway_control_port: None,
        hosted_session_count: 0,
        hosted_session_ids: Vec::new(),
        cli_source_fingerprint: Some(env!("QIOQIO_CLI_SOURCE_FP").to_owned()),
        expected_daemon_source_fingerprint: Some(
            env!("QIOQIO_EXPECTED_DAEMON_SOURCE_FP").to_owned(),
        ),
        daemon_source_fingerprint: None,
        daemon_build_consistent: None,
        note: None,
    };

    if !registry_path.is_file() {
        section.note = Some(format!(
            "no qioqiod session snapshot at {}",
            registry_path.display()
        ));
        return section;
    }
    // Missing/unreadable/unparseable snapshots degrade to `not_running`; only
    // the io error *kind* is reported (never file content).
    let snapshot = match HostedSessionsSnapshot::read_from_path(&registry_path) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            section.note = Some(format!(
                "qioqiod session snapshot at {} is unreadable/unparseable ({:?}); treated as {}",
                registry_path.display(),
                err.kind(),
                DAEMON_STATUS_NOT_RUNNING,
            ));
            return section;
        }
    };

    section.pid = Some(snapshot.pid);
    section.mode = Some(snapshot.mode);
    section.gateway_control_port = snapshot.gateway_control_port;
    section.hosted_session_count = snapshot.sessions.len();
    section.hosted_session_ids = snapshot
        .sessions
        .iter()
        .map(|s| s.session_id.clone())
        .collect();

    if pid_is_alive(snapshot.pid) {
        section.status = DAEMON_STATUS_RUNNING;
        if let Some(port) = section.gateway_control_port
            && let Some(daemon_fp) = probe_loopback_daemon_source_fp(port)
        {
            let expected = env!("QIOQIO_EXPECTED_DAEMON_SOURCE_FP");
            let consistent = daemon_fp == expected;
            section.daemon_build_consistent = Some(consistent);
            section.daemon_source_fingerprint = Some(daemon_fp.clone());
            if !consistent {
                section.note = Some(format!(
                    "build fingerprint mismatch: running qioqiod ({}) != CLI expected ({}); relaunch qioqiod with the matching build",
                    &daemon_fp[..daemon_fp.len().min(8)],
                    &expected[..expected.len().min(8)],
                ));
            }
        }
    } else {
        section.note = Some(format!(
            "stale qioqiod snapshot (pid {} is no longer alive); last known state shown",
            snapshot.pid
        ));
    }
    section
}

fn probe_loopback_daemon_source_fp(port: u16) -> Option<String> {
    use std::io::{Read as _, Write as _};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(350)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    let req = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut resp = Vec::new();
    let _ = stream.take(64 * 1024).read_to_end(&mut resp);
    let body_start = resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)?;
    let val: serde_json::Value = serde_json::from_slice(&resp[body_start..]).ok()?;
    val.pointer("/daemon/sourceFingerprint")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Surface 3 — probes the unified-stack ACP adapter binaries and resolves the
/// effective `persistent_session` opt-in (env > profile > default), mirroring
/// the `config || env` discipline of the adapter executor.
fn gather_acp_section(profile: &ProfileConfig, env: &ScannerEnv) -> DoctorAcpSection {
    let env_flag = std::env::var(ENV_PERSISTENT_SESSION)
        .ok()
        .map(|raw| is_truthy_flag(&raw));
    gather_acp_section_with(profile, env, env_flag)
}

/// Injectable core of [`gather_acp_section`] (`env_flag` is the parsed
/// `QIOQIO_ACP_PERSISTENT_SESSION` value so unit tests never mutate the
/// process environment).
fn gather_acp_section_with(
    profile: &ProfileConfig,
    env: &ScannerEnv,
    env_flag: Option<bool>,
) -> DoctorAcpSection {
    let adapters = UNIFIED_ACP_ADAPTER_BINS
        .iter()
        .map(|&bin| {
            let path = find_binary_in_path(env.path.as_ref(), bin);
            DoctorAcpAdapter {
                binary: bin,
                on_path: path.is_some(),
                path,
            }
        })
        .collect();

    let profile_enabled = profile_enabled_persistent_session(profile);
    let (enabled, source) = match env_flag {
        Some(true) => (true, "env"),
        _ if profile_enabled => (true, "profile"),
        Some(false) | None => (false, "default"),
    };
    DoctorAcpSection {
        adapters,
        persistent_session: DoctorAcpPersistentSession { enabled, source },
    }
}

/// `true` for the executor-recognized truthy spellings (`1` / `true`,
/// case-insensitive — mirrors `AcpAgentAdapter::execute`).
fn is_truthy_flag(raw: &str) -> bool {
    let lowered = raw.trim().to_ascii_lowercase();
    lowered == "1" || lowered == "true"
}

/// Whether any role binding (or the `acp_template` / env-map defaults it
/// references) opts into persistent ACP sessions.
fn profile_enabled_persistent_session(profile: &ProfileConfig) -> bool {
    profile.roles.values().any(|binding| {
        let role_level = binding.persistent_session.unwrap_or_else(|| {
            binding
                .acp_template
                .as_deref()
                .and_then(|name| profile.acp_templates.get(name))
                .and_then(|tpl| tpl.persistent_session)
                .unwrap_or(false)
        });
        role_level || role_env_persistent_flag(binding, &profile.acp_templates)
    })
}

/// `Some(true)`/`Some(false)` when the binding (or its referenced template)
/// sets `QIOQIO_ACP_PERSISTENT_SESSION` in its env map; role env wins over
/// the template default, matching adapter env-merge precedence.
fn role_env_persistent_flag(
    binding: &qioqio_profiles::RoleBinding,
    templates: &BTreeMap<String, qioqio_profiles::AcpTemplate>,
) -> bool {
    let raw = binding
        .env
        .get(ENV_PERSISTENT_SESSION)
        .or_else(|| {
            binding
                .acp_template
                .as_deref()
                .and_then(|name| templates.get(name))
                .and_then(|tpl| tpl.env.get(ENV_PERSISTENT_SESSION))
        });
    raw.is_some_and(|value| is_truthy_flag(value))
}

/// Best-effort liveness probe for the snapshot owner pid (same-user daemon).
///
/// - Linux: `/proc/<pid>` existence (zero subprocess cost).
/// - Other unix: POSIX `kill -0` (exit status only; no signal delivered).
/// - Non-unix: trusts the snapshot (`true`) — no std probe exists, so a live
///   daemon is never misreported as `not_running`.
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|st| st.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Human-readable rendering of the three unified v0.8 surfaces (the JSON
/// `DoctorReport` is the machine contract; this text mirrors it 1:1 and stays
/// secret-free).
#[must_use]
pub fn render_unified_doctor_text(report: &DoctorReport) -> String {
    let mut out = String::new();
    let mut line = |text: String| out.push_str(&text);

    line("v0.8 unified diagnostics:\n".to_owned());

    line(format!("  credential authority: {}\n", report.auth.authority));
    match (&report.auth.gateway_home, &report.auth.gateway_registry_path) {
        (Some(home), Some(registry)) => {
            line(format!("    gateway home: {}\n", home.display()));
            line(format!("    gateway registry: {}\n", registry.display()));
        }
        _ => line("    gateway home: <unresolved>\n".to_owned()),
    }
    line(format!(
        "    keychain backend: {}\n",
        report.auth.keychain_backend
    ));
    if let Some(note) = &report.auth.gateway_load_note {
        line(format!("    gateway load note: {note}\n"));
    }
    if let Some(reason) = &report.auth.fallback_reason {
        line(format!("    fallback reason: {reason}\n"));
    }
    line(format!(
        "    registered providers: {} (with stored key: {})\n",
        report.auth.registered_providers, report.auth.providers_with_key
    ));
    for provider in &report.auth.providers {
        line(format!(
            "      - {}  protocol={}  enabled={}  has_key={}\n",
            provider.id, provider.protocol, provider.enabled, provider.has_key
        ));
    }
    line(format!(
        "    legacy credentials.toml: {}\n",
        if report.auth.legacy.present {
            format!(
                "present ({} providers) at {}",
                report.auth.legacy.provider_count,
                report.auth.legacy.credentials_path.display()
            )
        } else {
            "absent".to_owned()
        }
    ));

    line(format!(
        "  qioqiod daemon: {}\n",
        match report.daemon.status {
            DAEMON_STATUS_RUNNING => format!(
                "{} (pid {}, mode {})",
                report.daemon.status,
                report.daemon.pid.map(|p| p.to_string()).unwrap_or_default(),
                report.daemon.mode.as_deref().unwrap_or("<unknown>"),
            ),
            status => status.to_owned(),
        }
    ));
    line(format!(
        "    registry: {}\n",
        report.daemon.registry_path.display()
    ));
    match report.daemon.gateway_control_port {
        Some(port) => line(format!("    gateway control port: {port}\n")),
        None => line("    gateway control port: <none>\n".to_owned()),
    }
    if report.daemon.hosted_session_count == 0 {
        line("    hosted sessions: 0\n".to_owned());
    } else {
        line(format!(
            "    hosted sessions ({}): {}\n",
            report.daemon.hosted_session_count,
            report.daemon.hosted_session_ids.join(", ")
        ));
    }
    if let Some(note) = &report.daemon.note {
        line(format!("    note: {note}\n"));
    }

    line("  ACP adapters:\n".to_owned());
    for adapter in &report.acp.adapters {
        match (&adapter.on_path, &adapter.path) {
            (true, Some(path)) => {
                line(format!("    - {}: found ({})\n", adapter.binary, path.display()));
            }
            _ => line(format!("    - {}: missing (not on PATH)\n", adapter.binary)),
        }
    }
    let persistent = &report.acp.persistent_session;
    line(format!(
        "    persistent session: {} (source: {})\n",
        if persistent.enabled { "enabled" } else { "disabled" },
        persistent.source
    ));

    out.trim_end().to_owned()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::auth_cli::AUTHORITY_LEGACY_FALLBACK;
    use qioqio_daemon::HostedSessionRecord;
    use qioqio_profiles::RoleBinding;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-cli-doctor-c4-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_snapshot(path: &std::path::Path, snapshot: &HostedSessionsSnapshot) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        snapshot.write_atomic(path).unwrap();
    }

    fn live_snapshot(pid: u32, sessions: Vec<HostedSessionRecord>) -> HostedSessionsSnapshot {
        HostedSessionsSnapshot {
            schema_version: 1,
            pid,
            mode: "unified".to_owned(),
            gateway_control_port: Some(45678),
            sessions,
        }
    }

    #[test]
    fn daemon_section_reports_clean_not_running_without_snapshot() {
        let home = temp_dir("daemon-none");
        let registry = home.join("run").join("qioqiod-sessions.json");

        let section = gather_daemon_section_at(&registry);
        assert_eq!(section.status, DAEMON_STATUS_NOT_RUNNING);
        assert_eq!(section.pid, None);
        assert_eq!(section.mode, None);
        assert_eq!(section.gateway_control_port, None);
        assert_eq!(section.hosted_session_count, 0);
        assert!(section.hosted_session_ids.is_empty());
        assert!(
            section
                .note
                .as_deref()
                .is_some_and(|n| n.contains("no qioqiod session snapshot")),
            "missing snapshot must explain itself, got {:?}",
            section.note
        );
        assert_eq!(section.registry_path, registry);

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn daemon_section_degrades_gracefully_on_malformed_snapshot() {
        let home = temp_dir("daemon-broken");
        let registry = home.join("run").join("qioqiod-sessions.json");
        std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
        std::fs::write(&registry, b"{ not json !!!").unwrap();

        let section = gather_daemon_section_at(&registry);
        assert_eq!(section.status, DAEMON_STATUS_NOT_RUNNING);
        assert_eq!(section.pid, None);
        assert!(
            section
                .note
                .as_deref()
                .is_some_and(|n| n.contains("unreadable/unparseable")),
            "malformed snapshot must degrade, got note {:?}",
            section.note
        );

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn daemon_section_reports_running_for_live_snapshot_owner() {
        let home = temp_dir("daemon-live");
        let registry = home.join("run").join("qioqiod-sessions.json");
        write_snapshot(
            &registry,
            &live_snapshot(
                std::process::id(),
                vec![HostedSessionRecord {
                    session_id: "sess-doctor-unit-1".to_owned(),
                    status: qioqio_core::SessionStatus::Active,
                    head_seq: 3,
                    attached_clients: 0,
                    pending_hitl_count: 0,
                    ipc_target: None,
                }],
            ),
        );

        let section = gather_daemon_section_at(&registry);
        assert_eq!(section.status, DAEMON_STATUS_RUNNING);
        assert_eq!(section.pid, Some(std::process::id()));
        assert_eq!(section.mode.as_deref(), Some("unified"));
        assert_eq!(section.gateway_control_port, Some(45678));
        assert_eq!(section.hosted_session_count, 1);
        assert_eq!(section.hosted_session_ids, vec!["sess-doctor-unit-1".to_owned()]);
        assert!(section.note.is_none());

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn daemon_section_flags_stale_snapshot_from_dead_pid() {
        let home = temp_dir("daemon-stale");
        let registry = home.join("run").join("qioqiod-sessions.json");
        // A pid that is provably absent (never wrapped around on a real
        // system) so the liveness probe must report it dead.
        write_snapshot(&registry, &live_snapshot(u32::MAX, Vec::new()));

        let section = gather_daemon_section_at(&registry);
        assert_eq!(section.status, DAEMON_STATUS_NOT_RUNNING);
        assert!(
            section.note.as_deref().is_some_and(|n| n.contains("stale")),
            "dead-owner snapshot must be flagged stale, got {:?}",
            section.note
        );
        // Last-known snapshot fields stay visible for diagnostics.
        assert_eq!(section.pid, Some(u32::MAX));
        assert_eq!(section.mode.as_deref(), Some("unified"));

        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn acp_section_reports_adapter_presence_and_env_persistent_session() {
        let env = ScannerEnv::from_env();
        let profile = ProfileConfig::default();

        let section = gather_acp_section_with(&profile, &env, None);
        let bins: Vec<&str> = section.adapters.iter().map(|a| a.binary).collect();
        assert_eq!(
            bins,
            vec!["claude-agent-acp", "pi-acp", "codex-acp", "agy", "zcode-acp-server", "codebuddy"]
        );
        for adapter in &section.adapters {
            assert_eq!(adapter.on_path, adapter.path.is_some());
        }
        assert!(!section.persistent_session.enabled);
        assert_eq!(section.persistent_session.source, "default");

        let section = gather_acp_section_with(&profile, &env, Some(true));
        assert!(section.persistent_session.enabled);
        assert_eq!(section.persistent_session.source, "env");

        let section = gather_acp_section_with(&profile, &env, Some(false));
        assert!(!section.persistent_session.enabled);
        assert_eq!(section.persistent_session.source, "default");
    }

    #[test]
    fn acp_section_detects_profile_level_persistent_session() {
        let env = ScannerEnv::from_env();
        let mut profile = ProfileConfig::default();
        let binding = RoleBinding {
            persistent_session: Some(true),
            ..RoleBinding::default()
        };
        profile.roles.insert("worker".to_owned(), binding);

        let section = gather_acp_section_with(&profile, &env, None);
        assert!(section.persistent_session.enabled);
        assert_eq!(section.persistent_session.source, "profile");

        // Env opt-in still wins the source label.
        let section = gather_acp_section_with(&profile, &env, Some(true));
        assert_eq!(section.persistent_session.source, "env");
    }

    #[test]
    fn truthy_flag_parsing_mirrors_executor_discipline() {
        assert!(is_truthy_flag("1"));
        assert!(is_truthy_flag("true"));
        assert!(is_truthy_flag("TRUE"));
        assert!(is_truthy_flag(" True "));
        assert!(!is_truthy_flag("0"));
        assert!(!is_truthy_flag("false"));
        assert!(!is_truthy_flag("yes"));
        assert!(!is_truthy_flag(""));
    }

    #[test]
    fn report_serializes_secret_free_and_renders_matching_text() {
        let report = DoctorReport {
            schema_version: DOCTOR_REPORT_SCHEMA_VERSION,
            auth: DoctorAuthSection {
                authority: AUTHORITY_LEGACY_FALLBACK,
                gateway_home: Some(PathBuf::from("/tmp/qioqio-home")),
                gateway_registry_path: Some(PathBuf::from("/tmp/qioqio-home/config/providers.json")),
                keychain_backend: "file",
                gateway_load_note: None,
                fallback_reason: Some("providers.json not found".to_owned()),
                registered_providers: 1,
                providers_with_key: 1,
                providers: vec![AuthProviderStatus {
                    id: "anthropic".to_owned(),
                    name: "Anthropic".to_owned(),
                    base_url: Some("https://api.anthropic.com".to_owned()),
                    protocol: "anthropic".to_owned(),
                    enabled: true,
                    local: false,
                    has_key: true,
                    models_count: 2,
                }],
                legacy: AuthLegacyStatus {
                    home: PathBuf::from("/tmp/qioqio-home"),
                    credentials_path: PathBuf::from("/tmp/qioqio-home/credentials.toml"),
                    present: true,
                    provider_count: 1,
                },
            },
            daemon: DoctorDaemonSection {
                registry_path: PathBuf::from("/tmp/qioqio-home/run/qioqiod-sessions.json"),
                status: DAEMON_STATUS_RUNNING,
                pid: Some(4242),
                mode: Some("unified".to_owned()),
                gateway_control_port: Some(45999),
                hosted_session_count: 1,
                hosted_session_ids: vec!["sess-render-1".to_owned()],
                cli_source_fingerprint: None,
                expected_daemon_source_fingerprint: None,
                daemon_source_fingerprint: None,
                daemon_build_consistent: None,
                note: None,
            },
            acp: DoctorAcpSection {
                adapters: vec![DoctorAcpAdapter {
                    binary: "claude-agent-acp",
                    on_path: true,
                    path: Some(PathBuf::from("/usr/bin/claude-agent-acp")),
                }],
                persistent_session: DoctorAcpPersistentSession {
                    enabled: true,
                    source: "env",
                },
            },
        };

        let json = serde_json::to_string_pretty(&report).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.get("schema_version").and_then(serde_json::Value::as_u64), Some(1));
        assert_eq!(
            parsed.pointer("/auth/authority").and_then(serde_json::Value::as_str),
            Some(AUTHORITY_LEGACY_FALLBACK)
        );
        assert_eq!(
            parsed.pointer("/auth/registered_providers").and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert_eq!(
            parsed.pointer("/daemon/status").and_then(serde_json::Value::as_str),
            Some("running")
        );
        assert_eq!(
            parsed.pointer("/daemon/gateway_control_port").and_then(serde_json::Value::as_u64),
            Some(45999)
        );
        assert_eq!(
            parsed
                .pointer("/daemon/hosted_session_ids")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(serde_json::Value::as_str),
            Some("sess-render-1")
        );
        assert_eq!(
            parsed.pointer("/acp/persistent_session/source").and_then(serde_json::Value::as_str),
            Some("env")
        );

        let text = render_unified_doctor_text(&report);
        assert!(text.contains("v0.8 unified diagnostics:"));
        assert!(text.contains("credential authority: legacy_fallback"));
        assert!(text.contains("qioqiod daemon: running (pid 4242, mode unified)"));
        assert!(text.contains("gateway control port: 45999"));
        assert!(text.contains("hosted sessions (1): sess-render-1"));
        assert!(text.contains("claude-agent-acp: found"));
        assert!(text.contains("persistent session: enabled (source: env)"));
    }
}
