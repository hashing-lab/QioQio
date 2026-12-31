//! Local `qioqiod` service discovery, background service restart, and offline emergency
//! system-proxy recovery (works even when `qioqiod` is stopped or crashed).
//!
//! Relocated from legacy `gateway/app/src-tauri/src/lib.rs` with zero Tauri dependencies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use qioqio_platform::backend::SystemProxyBackend;
use qioqio_platform::{
    RecoveryJournal, RecoveryOptions, ScProxySystemProxyBackend, SystemContext, recover_journal,
};
use serde::Serialize;

use crate::infra::http_client::GatewayEndpointConfig;

pub const DAEMON_LAUNCHD_LABEL: &str = "com.qioqio.daemon";

static LOCAL_RECOVERY_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonRestartResult {
    pub ok: bool,
    pub method: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalEmergencyRestoreResult {
    pub status: String,
    pub recovered: bool,
    pub external_change: bool,
    pub proxy_restored: bool,
    pub phase: Option<String>,
    pub reason: String,
    pub detail: String,
    pub restored_services: Vec<String>,
    pub conflicting_services: Vec<String>,
    pub errors: Vec<String>,
}

/// Resolves the canonical QioQio data home directory (`QIOQIO_HOME` > `QIOQIO_APP_SUPPORT` > OS default).
#[must_use]
pub fn qioqio_home_dir() -> PathBuf {
    if let Ok(base) = std::env::var("QIOQIO_HOME")
        && !base.trim().is_empty()
    {
        return PathBuf::from(base.trim());
    }
    if let Ok(base) = std::env::var("QIOQIO_APP_SUPPORT")
        && !base.trim().is_empty()
    {
        return PathBuf::from(base.trim());
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        #[cfg(target_os = "macos")]
        return PathBuf::from(home.trim())
            .join("Library")
            .join("Application Support")
            .join("QioQio");
        #[cfg(not(target_os = "macos"))]
        return PathBuf::from(home.trim()).join(".qioqio");
    }
    std::env::temp_dir().join("qioqio")
}

/// Candidate `router/state` directories where `qioqiod` writes `runtime-ports.json` and `control-api-token`.
/// Mirrors `gateway/crates/qioqio-daemon/src/paths.rs::Paths::resolve` across all platforms
/// (`$QIOQIO_HOME` > `$QIOQIO_APP_SUPPORT` > `$HOME/Library/Application Support/QioQio` > `$HOME/.qioqio`).
#[must_use]
pub fn runtime_state_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Ok(base) = std::env::var("QIOQIO_HOME")
        && !base.trim().is_empty()
    {
        push_unique(PathBuf::from(base.trim()).join("runtime/router/state"));
    }
    if let Ok(base) = std::env::var("AGENT_ROUTER_RUNTIME")
        && !base.trim().is_empty()
    {
        push_unique(PathBuf::from(base.trim()).join("router/state"));
    }
    if let Ok(base) = std::env::var("QIOQIO_APP_SUPPORT")
        && !base.trim().is_empty()
    {
        push_unique(PathBuf::from(base.trim()).join("runtime/router/state"));
    }
    // `qioqiod` uses `$HOME/Library/Application Support/QioQio` by default on EVERY platform
    // (including Linux) when neither `QIOQIO_HOME` nor `QIOQIO_APP_SUPPORT` is set.
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        push_unique(
            PathBuf::from(home.trim())
                .join("Library")
                .join("Application Support")
                .join("QioQio")
                .join("runtime/router/state"),
        );
    }
    push_unique(qioqio_home_dir().join("runtime/router/state"));
    dirs
}

pub fn parse_runtime_control_port(runtime_ports_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(runtime_ports_text).ok()?;
    let port = value.get("control")?.as_i64()?;
    (1024..=65535).contains(&port).then_some(port as u16)
}

pub fn parse_config_control_port(config_text: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(config_text).ok()?;
    let port = value.get("ports")?.get("control")?.as_i64()?;
    (1024..=65535).contains(&port).then_some(port as u16)
}

/// Resolves the live Control API port (`QIOQIO_CONTROL_PORT` > `runtime-ports.json` > `config.json` > `18082`).
#[must_use]
pub fn resolve_control_port() -> u16 {
    if let Ok(raw) = std::env::var("QIOQIO_CONTROL_PORT")
        && let Ok(port) = raw.trim().parse::<u16>()
        && port >= 1024
    {
        return port;
    }
    for dir in runtime_state_dirs() {
        let rt_ports = dir.join("runtime-ports.json");
        if let Ok(text) = std::fs::read_to_string(&rt_ports)
            && let Some(port) = parse_runtime_control_port(&text)
        {
            return port;
        }
    }
    let cfg_path = qioqio_home_dir().join("config.json");
    if let Ok(text) = std::fs::read_to_string(cfg_path)
        && let Some(port) = parse_config_control_port(&text)
    {
        return port;
    }
    18082
}

/// Reads the `0600` Bearer capability token written by `qioqiod` (never logged or persisted to TOML).
#[must_use]
pub fn read_control_token() -> Option<String> {
    for dir in runtime_state_dirs() {
        let path = dir.join("control-api-token");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let token = text.trim().to_string();
            if !token.is_empty() {
                return Some(token);
            }
        }
    }
    None
}

/// Returns `true` when a local `qioqiod` listener is actively accepting TCP connections on `127.0.0.1:<port>`.
#[must_use]
pub fn is_local_gateway_reachable(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200)).is_ok()
}

/// Auto-discovers a **live** local `qioqiod` Control API endpoint by pairing each candidate
/// state directory's `0600` `control-api-token` with its control port and verifying loopback TCP reachability.
#[must_use]
pub fn discover_local_gateway_endpoint() -> Option<GatewayEndpointConfig> {
    let env_port = std::env::var("QIOQIO_CONTROL_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|&p| p >= 1024);
    let fallback_port = resolve_control_port();
    for dir in runtime_state_dirs() {
        let token_path = dir.join("control-api-token");
        let Ok(raw_token) = std::fs::read_to_string(&token_path) else {
            continue;
        };
        let token = raw_token.trim().to_string();
        if token.is_empty() {
            continue;
        }
        let port = env_port
            .or_else(|| {
                std::fs::read_to_string(dir.join("runtime-ports.json"))
                    .ok()
                    .and_then(|text| parse_runtime_control_port(&text))
            })
            .unwrap_or(fallback_port);
        if is_local_gateway_reachable(port) {
            return Some(GatewayEndpointConfig::loopback(port, Some(token)));
        }
    }
    None
}

#[must_use]
pub fn resolve_recovery_journal_path() -> PathBuf {
    for dir in runtime_state_dirs() {
        let candidate = dir.join("recovery-journal.json");
        if candidate.is_file() {
            return candidate;
        }
    }
    qioqio_home_dir().join("runtime/router/state/recovery-journal.json")
}

/// Executes offline recovery of system proxy settings directly from the recovery journal,
/// preserving external-change conflict detection so manual user proxy edits are never overwritten.
pub fn emergency_restore_with(
    journal_path: &Path,
    backend: Arc<dyn SystemProxyBackend>,
    ctx: &SystemContext,
    force: bool,
) -> Result<LocalEmergencyRestoreResult, String> {
    let journal = RecoveryJournal::new(journal_path.to_path_buf());
    let now = ctx.clock.now();
    let before = journal
        .load(now)
        .map_err(|e| format!("Failed reading recovery journal: {e}"))?;
    let Some(before_payload) = before else {
        return Ok(LocalEmergencyRestoreResult {
            status: "already_clean".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: true,
            phase: None,
            reason: "no_journal".to_string(),
            detail: "No active system proxy takeover journal found; nothing to restore.".to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: Vec::new(),
        });
    };

    if before_payload.is_terminal() {
        if before_payload.phase == "external_change" {
            return Ok(LocalEmergencyRestoreResult {
                status: "conflict".to_string(),
                recovered: false,
                external_change: true,
                proxy_restored: false,
                phase: Some(before_payload.phase),
                reason: "external_proxy_change_not_overwritten".to_string(),
                detail: "System proxy was modified externally; current system configuration preserved.".to_string(),
                restored_services: Vec::new(),
                conflicting_services: Vec::new(),
                errors: Vec::new(),
            });
        }
        return Ok(LocalEmergencyRestoreResult {
            status: "already_clean".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: true,
            phase: Some(before_payload.phase),
            reason: "already_clean".to_string(),
            detail: "System proxy was already restored cleanly.".to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: Vec::new(),
        });
    }

    let report = recover_journal(
        &journal,
        Arc::clone(&backend),
        ctx,
        RecoveryOptions { force },
    )
    .map_err(|e| format!("Local proxy recovery failed: {e}"))?;

    let mut conflicting_services = Vec::new();
    if report.external_change
        && let Some(fp) = before_payload.applied_fingerprint.as_ref()
        && let Ok(snap) = backend.read_snapshot()
    {
        let svc_map: BTreeMap<String, qioqio_platform::model::JsonMap> = snap
            .services
            .into_iter()
            .map(|s| (s.name, s.config))
            .collect();
        conflicting_services = fp.externally_changed_services(&svc_map);
    }

    let after_phase = journal
        .load(ctx.clock.now())
        .ok()
        .flatten()
        .map(|p| p.phase);

    if report.external_change {
        return Ok(LocalEmergencyRestoreResult {
            status: "conflict".to_string(),
            recovered: false,
            external_change: true,
            proxy_restored: false,
            phase: after_phase,
            reason: report.reason,
            detail: "Detected external system proxy change; yielded safely without overwriting.".to_string(),
            restored_services: report.restored_services,
            conflicting_services,
            errors: report.errors,
        });
    }

    if report.recovered {
        return Ok(LocalEmergencyRestoreResult {
            status: "restored".to_string(),
            recovered: true,
            external_change: false,
            proxy_restored: report.proxy_restored,
            phase: after_phase,
            reason: report.reason,
            detail: if report.restored_services.is_empty() {
                "System proxy state cleaned.".to_string()
            } else {
                format!(
                    "Restored original proxy settings for: {}",
                    report.restored_services.join(", ")
                )
            },
            restored_services: report.restored_services,
            conflicting_services: Vec::new(),
            errors: report.errors,
        });
    }

    Ok(LocalEmergencyRestoreResult {
        status: if report.reason == "owner_alive" {
            "owner_alive"
        } else {
            "failed"
        }
        .to_string(),
        recovered: false,
        external_change: false,
        proxy_restored: report.proxy_restored,
        phase: after_phase,
        reason: report.reason,
        detail: if report.errors.is_empty() {
            "Proxy takeover owner is still running or recovery was skipped.".to_string()
        } else {
            report.errors.join("; ")
        },
        restored_services: report.restored_services,
        conflicting_services: Vec::new(),
        errors: report.errors,
    })
}

/// Guarded offline emergency proxy recovery callable directly from Desktop Settings even when
/// `qioqiod` is unreachable.
pub fn emergency_restore_local_guarded(force: bool) -> Result<LocalEmergencyRestoreResult, String> {
    let _guard = LOCAL_RECOVERY_MUTEX
        .lock()
        .map_err(|_| "Local recovery mutex poisoned".to_string())?;
    let journal_path = resolve_recovery_journal_path();
    let helper = qioqio_home_dir().join("runtime/bin/qioqio-scproxy");
    if !helper.is_file() {
        return Ok(LocalEmergencyRestoreResult {
            status: "already_clean".to_string(),
            recovered: false,
            external_change: false,
            proxy_restored: true,
            phase: None,
            reason: "no_scproxy_helper".to_string(),
            detail: "No macOS scproxy helper installed; system proxy takeover is not active."
                .to_string(),
            restored_services: Vec::new(),
            conflicting_services: Vec::new(),
            errors: Vec::new(),
        });
    }
    let backend: Arc<dyn SystemProxyBackend> = Arc::new(ScProxySystemProxyBackend::new(helper));
    let ctx = SystemContext::real();
    emergency_restore_with(&journal_path, backend, &ctx, force)
}

/// Restarts the managed background `qioqiod` service (macOS `launchctl`, Linux `systemctl --user`).
#[must_use]
pub fn restart_daemon_blocking() -> DaemonRestartResult {
    #[cfg(target_os = "macos")]
    {
        let Ok(uid_out) = std::process::Command::new("id").arg("-u").output() else {
            return DaemonRestartResult {
                ok: false,
                method: "uid_lookup_failed".to_string(),
                detail: "Failed executing id -u".to_string(),
            };
        };
        let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_string();
        if uid.is_empty() {
            return DaemonRestartResult {
                ok: false,
                method: "uid_lookup_failed".to_string(),
                detail: "Empty UID from id -u".to_string(),
            };
        }
        let target = format!("gui/{uid}/{DAEMON_LAUNCHD_LABEL}");
        match std::process::Command::new("launchctl")
            .args(["kickstart", "-k", &target])
            .output()
        {
            Ok(out) if out.status.success() => DaemonRestartResult {
                ok: true,
                method: "launchctl_kickstart".to_string(),
                detail: format!("Restarted background service via launchd ({target})"),
            },
            Ok(out) => DaemonRestartResult {
                ok: false,
                method: "launchctl_failed".to_string(),
                detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            },
            Err(err) => DaemonRestartResult {
                ok: false,
                method: "launchctl_failed".to_string(),
                detail: format!("Failed executing launchctl: {err}"),
            },
        }
    }
    #[cfg(target_os = "linux")]
    {
        match std::process::Command::new("systemctl")
            .args(["--user", "restart", "qioqiod.service"])
            .output()
        {
            Ok(out) if out.status.success() => DaemonRestartResult {
                ok: true,
                method: "systemd_user_restart".to_string(),
                detail: "Restarted qioqiod.service via systemd --user".to_string(),
            },
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                DaemonRestartResult {
                    ok: false,
                    method: "systemd_user_unavailable".to_string(),
                    detail: if err.is_empty() {
                        "qioqiod.service is not registered under systemd --user; start `qioqiod serve` directly."
                            .to_string()
                    } else {
                        err
                    },
                }
            }
            Err(err) => DaemonRestartResult {
                ok: false,
                method: "systemd_user_unavailable".to_string(),
                detail: format!("systemctl unavailable: {err}"),
            },
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        DaemonRestartResult {
            ok: false,
            method: "unsupported_platform".to_string(),
            detail: "Managed service restart is supported on macOS (launchd) and Linux (systemd --user)."
                .to_string(),
        }
    }
}

/// Locates the `qioqiod` unified daemon binary (`QIOQIO_DAEMON_BIN` > sibling of current exe > PATH).
#[must_use]
pub fn find_qioqiod_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_DAEMON_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(5) {
            let candidate = dir.join("qioqiod");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in std::env::split_paths(&crate::state::live_turn::enriched_gui_path()) {
        let candidate = dir.join("qioqiod");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Parses the `pid <u32>` line recorded inside `daemon.lock`.
#[must_use]
pub fn parse_daemon_lock_pid(lock_text: &str) -> Option<u32> {
    for line in lock_text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("pid")
            && let Some(raw) = parts.next()
            && let Ok(pid) = raw.parse::<u32>()
            && pid > 1
        {
            return Some(pid);
        }
    }
    None
}

/// Detects a zombie `qioqiod` lock holder inside `state_dir`:
/// returns `Some((pid, control_port))` ONLY when ALL strict safety invariants hold:
/// 1. `daemon.lock` records a valid PID `> 1` distinct from the current process;
/// 2. `daemon-state.json` records the exact same `pid` AND `phase == "stopped"`;
/// 3. The control port is NOT accepting loopback TCP connections.
#[must_use]
pub fn detect_stopped_zombie_pid(state_dir: &Path) -> Option<(u32, u16)> {
    let lock_text = std::fs::read_to_string(state_dir.join("daemon.lock")).ok()?;
    let lock_pid = parse_daemon_lock_pid(&lock_text)?;
    if lock_pid == std::process::id() {
        return None;
    }
    let state_text = std::fs::read_to_string(state_dir.join("daemon-state.json")).ok()?;
    let state: serde_json::Value = serde_json::from_str(&state_text).ok()?;
    let state_pid = state.get("pid").and_then(serde_json::Value::as_u64)?;
    if state_pid != u64::from(lock_pid) {
        return None;
    }
    let phase = state
        .get("phase")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !phase.eq_ignore_ascii_case("stopped") {
        return None;
    }
    let control_port = state
        .get("ports")
        .and_then(|p| p.get("control"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p >= 1024)
        .or_else(|| {
            std::fs::read_to_string(state_dir.join("runtime-ports.json"))
                .ok()
                .and_then(|t| parse_runtime_control_port(&t))
        })
        .unwrap_or(18082);
    if is_local_gateway_reachable(control_port) {
        return None;
    }
    Some((lock_pid, control_port))
}

#[cfg(unix)]
fn is_qioqiod_process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let proc_dir = PathBuf::from(format!("/proc/{pid}"));
        if !proc_dir.exists() {
            return false;
        }
        if let Ok(comm) = std::fs::read_to_string(proc_dir.join("comm"))
            && comm.trim().eq_ignore_ascii_case("qioqiod")
        {
            return true;
        }
        if let Ok(exe) = std::fs::read_link(proc_dir.join("exe")) {
            let s = exe.to_string_lossy();
            let clean = s.strip_suffix(" (deleted)").unwrap_or(&s);
            if Path::new(clean)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("qioqiod"))
            {
                return true;
            }
        }
        if let Ok(cmdline) = std::fs::read(proc_dir.join("cmdline")) {
            let first = cmdline
                .split(|&b| b == 0)
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            if Path::new(&first)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("qioqiod"))
            {
                return true;
            }
        }
        false
    }

    #[cfg(not(target_os = "linux"))]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm=,args="])
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let line = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
        line.contains("qioqiod")
    }
}

#[cfg(unix)]
fn terminate_stopped_zombie_qioqiod(pid: u32) -> bool {
    if !is_qioqiod_process_alive(pid) {
        return false;
    }
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
    for _ in 0..12 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !is_qioqiod_process_alive(pid) {
            return true;
        }
    }
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !is_qioqiod_process_alive(pid) {
            return true;
        }
    }
    !is_qioqiod_process_alive(pid)
}

#[cfg(not(unix))]
fn terminate_stopped_zombie_qioqiod(_pid: u32) -> bool {
    false
}

/// Safely reclaims any legacy/zombie `qioqiod` process that already transitioned to
/// `phase == "stopped"` with a dead Control API port yet failed to release `daemon.lock`.
fn reclaim_stopped_zombie_qioqiod() -> Vec<u32> {
    let mut reclaimed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in runtime_state_dirs() {
        let Some((pid, port)) = detect_stopped_zombie_pid(&dir) else {
            continue;
        };
        if !seen.insert(pid) {
            continue;
        }
        if terminate_stopped_zombie_qioqiod(pid) {
            tracing::warn!(
                pid,
                port,
                state_dir = %dir.display(),
                "reclaimed stopped zombie qioqiod holding daemon.lock"
            );
            reclaimed.push(pid);
        }
    }
    reclaimed
}

/// Ensures a local unified `qioqiod` daemon is running: reuses an already-discoverable instance,
/// safely reclaims any zombie `phase=stopped` lock-holder, or spawns `qioqiod serve --mode unified`
/// detached with logs in `$QIOQIO_HOME/logs/qioqiod.log`.
#[must_use]
pub fn start_local_qioqiod_blocking() -> DaemonRestartResult {
    if let Some(ep) = discover_local_gateway_endpoint() {
        return DaemonRestartResult {
            ok: true,
            method: "already_running".to_string(),
            detail: format!("Connected to running qioqiod at {}", ep.base_url),
        };
    }

    let reclaimed_pids = reclaim_stopped_zombie_qioqiod();

    let Some(bin) = find_qioqiod_bin() else {
        return DaemonRestartResult {
            ok: false,
            method: "binary_not_found".to_string(),
            detail: "Could not locate `qioqiod` binary (set QIOQIO_DAEMON_BIN or build qioqiod)."
                .to_string(),
        };
    };

    let log_dir = qioqio_home_dir().join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("qioqiod.log");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let mut cmd = std::process::Command::new(&bin);
    cmd.env("PATH", crate::state::live_turn::enriched_gui_path())
        .args(["serve", "--mode", "unified"])
        .stdin(std::process::Stdio::null());
    if let Some(f) = log_file {
        if let Ok(f_err) = f.try_clone() {
            cmd.stdout(std::process::Stdio::from(f))
                .stderr(std::process::Stdio::from(f_err));
        } else {
            cmd.stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
        }
    } else {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    }

    let reclaimed_note = if reclaimed_pids.is_empty() {
        String::new()
    } else {
        let pids_str = reclaimed_pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("; reclaimed stopped zombie pid {pids_str}")
    };

    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            for _ in 0..35 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Some(ep) = discover_local_gateway_endpoint() {
                    return DaemonRestartResult {
                        ok: true,
                        method: "spawned_unified".to_string(),
                        detail: format!(
                            "Started qioqiod (pid {pid}) at {}{reclaimed_note} (log: {})",
                            ep.base_url,
                            log_path.display()
                        ),
                    };
                }
                if let Ok(Some(status)) = child.try_wait() {
                    // Another instance may have raced and bound the port right as this child exited.
                    if let Some(ep) = discover_local_gateway_endpoint() {
                        return DaemonRestartResult {
                            ok: true,
                            method: "already_running".to_string(),
                            detail: format!("Connected to running qioqiod at {}", ep.base_url),
                        };
                    }
                    let tail = std::fs::read_to_string(&log_path)
                        .ok()
                        .and_then(|s| {
                            s.lines()
                                .rev()
                                .find(|l| !l.trim().is_empty())
                                .map(|l| l.trim().to_owned())
                        })
                        .unwrap_or_default();
                    return DaemonRestartResult {
                        ok: false,
                        method: "exited_early".to_string(),
                        detail: if tail.is_empty() {
                            format!(
                                "qioqiod (pid {pid}) exited with {status} (log: {})",
                                log_path.display()
                            )
                        } else {
                            format!(
                                "qioqiod (pid {pid}) exited with {status}: {tail} (log: {})",
                                log_path.display()
                            )
                        },
                    };
                }
            }
            DaemonRestartResult {
                ok: false,
                method: "spawn_timeout".to_string(),
                detail: format!(
                    "Spawned qioqiod (pid {pid}) but loopback Control API did not become reachable within 3.5s (log: {}).",
                    log_path.display()
                ),
            }
        }
        Err(err) => DaemonRestartResult {
            ok: false,
            method: "spawn_failed".to_string(),
            detail: format!("Failed spawning {}: {err}", bin.display()),
        },
    }
}

/// Execution backend selectable from Desktop Composer and `Integrations -> Agents`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AgentBackend {
    #[default]
    Native,
    AcpClaudeCode,
    AcpCodex,
    AcpAntigravity,
    AcpZcode,
    AcpCodeBuddy,
    AcpPi,
}

impl AgentBackend {
    pub const ALL: [Self; 7] = [
        Self::Native,
        Self::AcpClaudeCode,
        Self::AcpCodex,
        Self::AcpAntigravity,
        Self::AcpZcode,
        Self::AcpCodeBuddy,
        Self::AcpPi,
    ];

    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Native => "QioQio",
            Self::AcpClaudeCode => "Claude Code",
            Self::AcpCodex => "Codex",
            Self::AcpAntigravity => "Antigravity",
            Self::AcpZcode => "ZCode",
            Self::AcpCodeBuddy => "CodeBuddy",
            Self::AcpPi => "Pi",
        }
    }

    #[must_use]
    pub fn short_label(self) -> &'static str {
        self.display_name()
    }

    /// `--executor` flag passed to `qioqio-harness chat`. `None` means native harness loop.
    #[must_use]
    pub fn executor_flag(self) -> Option<&'static str> {
        match self {
            Self::Native => None,
            Self::AcpClaudeCode => Some("acp:claude_code"),
            Self::AcpCodex => Some("acp:codex"),
            Self::AcpAntigravity => Some("acp:antigravity"),
            Self::AcpZcode => Some("acp:zcode"),
            Self::AcpCodeBuddy => Some("acp:codebuddy"),
            Self::AcpPi => Some("acp:pi_agent"),
        }
    }

    /// Stable TOML map key for persisting per-backend preferences (e.g. last selected model).
    #[must_use]
    pub fn config_key(self) -> &'static str {
        self.executor_flag().unwrap_or("native")
    }

    #[must_use]
    pub fn primary_binary(self) -> &'static str {
        match self {
            Self::Native => "qioqio-harness",
            Self::AcpClaudeCode => "claude-agent-acp",
            Self::AcpCodex => "codex-acp",
            Self::AcpAntigravity => "agy",
            Self::AcpZcode => "zcode-acp-server",
            Self::AcpCodeBuddy => "codebuddy",
            Self::AcpPi => "pi-acp",
        }
    }

    #[must_use]
    pub fn command_summary(self) -> &'static str {
        match self {
            Self::Native => "qioqio-harness (built-in Rust engine)",
            Self::AcpClaudeCode => "claude-agent-acp / npx -y @agentclientprotocol/claude-agent-acp",
            Self::AcpCodex => "codex-acp / npx -y @agentclientprotocol/codex-acp",
            Self::AcpAntigravity => "agy acp",
            Self::AcpZcode => "zcode-acp-server",
            Self::AcpCodeBuddy => "codebuddy --acp",
            Self::AcpPi => "pi-acp",
        }
    }

    #[must_use]
    pub fn install_hint(self) -> &'static str {
        match self {
            Self::Native => "Bundled with QioQio",
            Self::AcpClaudeCode => "npm install -g @agentclientprotocol/claude-agent-acp",
            Self::AcpCodex => "npm install -g @agentclientprotocol/codex-acp",
            Self::AcpAntigravity => "Install google-antigravity/antigravity-cli (`agy`)",
            Self::AcpZcode => "npm install -g zcode-acp-server",
            Self::AcpCodeBuddy => "npm install -g @tencent-ai/codebuddy-code",
            Self::AcpPi => "npm install -g pi-acp",
        }
    }

    #[must_use]
    pub fn supports_npx_fallback(self) -> bool {
        matches!(self, Self::AcpClaudeCode | Self::AcpCodex)
    }

    #[must_use]
    pub fn from_alias(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase();
        let norm = norm.strip_prefix("acp:").unwrap_or(norm.as_str());
        match norm {
            "native" | "qioqio" | "harness" => Some(Self::Native),
            "claude" | "claude_code" | "claude-code" | "claude-agent-acp" => {
                Some(Self::AcpClaudeCode)
            }
            "codex" | "codex-acp" | "codex_acp" => Some(Self::AcpCodex),
            "antigravity" | "agy" | "antigravity-acp" | "antigravity-cli" => {
                Some(Self::AcpAntigravity)
            }
            "zcode" | "zcode-acp" | "zcode-acp-server" => Some(Self::AcpZcode),
            "codebuddy" | "code-buddy" | "code_buddy" | "codebuddy-acp" | "codebuddy_acp"
            | "cbc" => Some(Self::AcpCodeBuddy),
            "pi" | "pi_agent" | "pi-acp" => Some(Self::AcpPi),
            _ => None,
        }
    }
}

/// Host readiness probe result for one desktop execution backend.
#[derive(Clone, Debug)]
pub struct AcpBackendStatus {
    pub backend: AgentBackend,
    pub installed: bool,
    pub via_npx_fallback: bool,
    pub binary_path: Option<PathBuf>,
}

pub fn find_tool_binary(bin: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut extra_dirs: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(home);
        if let Some(preferred_nvm) = crate::state::live_turn::resolve_preferred_nvm_bin(&home_path) {
            extra_dirs.push(preferred_nvm);
        }
        let nvm_versions = home_path.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(nvm_versions) {
            struct NvmCandidate {
                ver: Option<(u64, u64, u64)>,
                name: String,
                bin_dir: PathBuf,
            }
            let mut nvm_bins: Vec<NvmCandidate> = entries
                .flatten()
                .filter_map(|entry| {
                    let bin_dir = entry.path().join("bin");
                    if !bin_dir.is_dir() {
                        return None;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let ver = crate::state::live_turn::parse_node_semver(&name);
                    Some(NvmCandidate { ver, name, bin_dir })
                })
                .collect();
            nvm_bins.sort_by(|a, b| b.ver.cmp(&a.ver).then_with(|| b.name.cmp(&a.name)));
            for candidate in nvm_bins {
                if !extra_dirs.contains(&candidate.bin_dir) {
                    extra_dirs.push(candidate.bin_dir);
                }
            }
        }
        extra_dirs.push(home_path.join(".bun/bin"));
        extra_dirs.push(home_path.join(".codebuddy/bin"));
        extra_dirs.push(home_path.join(".local/bin"));
        extra_dirs.push(home_path.join(".cargo/bin"));
    }
    extra_dirs.push(PathBuf::from("/opt/homebrew/bin"));
    extra_dirs.push(PathBuf::from("/usr/local/bin"));
    for dir in extra_dirs {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Probes local availability of QioQio Native and all ACP coding agent backends.
#[must_use]
pub fn probe_local_acp_backends() -> Vec<AcpBackendStatus> {
    let has_npx = find_tool_binary("npx").is_some();
    AgentBackend::ALL
        .into_iter()
        .map(|backend| {
            let binary_path = if backend == AgentBackend::Native {
                crate::state::live_turn::find_qioqio_harness_bin()
            } else {
                find_tool_binary(backend.primary_binary())
            };
            let installed = binary_path.is_some();
            let via_npx_fallback = !installed && backend.supports_npx_fallback() && has_npx;
            AcpBackendStatus {
                backend,
                installed,
                via_npx_fallback,
                binary_path,
            }
        })
        .collect()
}

/// Snapshot of the local Gateway Root CA certificate store under `$QIOQIO_HOME/runtime/router/state`.
#[derive(Clone, Debug)]
pub struct LocalCaStatus {
    pub cert_path: PathBuf,
    pub initialized: bool,
}

/// Inspects whether the local Gateway Root CA certificate has been initialized on disk.
#[must_use]
pub fn inspect_local_ca_status() -> LocalCaStatus {
    let store = qioqio_platform::CaStorePaths::under(qioqio_home_dir().join("runtime/router/state"));
    let cert_path = store.cert_path();
    let initialized = cert_path.is_file() && store.key_path().is_file();
    LocalCaStatus {
        cert_path,
        initialized,
    }
}

/// Initializes the local Gateway Root CA certificate via `qioqio-cli ca init` without silently
/// mutating OS trust stores.
pub fn init_local_ca_blocking() -> DaemonRestartResult {
    let Some(cli_bin) = find_tool_binary("qioqio-cli").or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("qioqio-cli")))
            .filter(|p| p.is_file())
    }) else {
        return DaemonRestartResult {
            ok: false,
            method: "ca_init_missing_cli".to_string(),
            detail: "qioqio-cli binary not found (run `cargo build -p qioqio-gateway-cli`)".to_string(),
        };
    };
    match std::process::Command::new(&cli_bin)
        .args(["ca", "init"])
        .output()
    {
        Ok(out) if out.status.success() => {
            let status = inspect_local_ca_status();
            DaemonRestartResult {
                ok: true,
                method: "ca_init".to_string(),
                detail: format!("Root CA ready at {}", status.cert_path.display()),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            DaemonRestartResult {
                ok: false,
                method: "ca_init".to_string(),
                detail: if !stderr.is_empty() { stderr } else { stdout },
            }
        }
        Err(err) => DaemonRestartResult {
            ok: false,
            method: "ca_init".to_string(),
            detail: format!("Failed launching {}: {err}", cli_bin.display()),
        },
    }
}

/// Metadata for one local `SKILL.md` discovered from the workspace or `$QIOQIO_HOME/skills`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSkillInfo {
    pub name: String,
    pub description: String,
    pub source_label: String,
    pub path: PathBuf,
}

/// Scans project (`skills/`, `.qioqio/skills/`, `.codebuddy/skills/`, `.agents/skills/`)
/// and user (`$QIOQIO_HOME/skills/`, `~/.codebuddy/skills/`, `~/.agents/skills/`) roots
/// for read-only `SKILL.md` definitions (first match wins by precedence).
#[must_use]
pub fn discover_local_skills(workspace_root: Option<&Path>) -> Vec<LocalSkillInfo> {
    let mut roots: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(ws) = workspace_root {
        roots.push((ws.join("skills"), "workspace"));
        roots.push((ws.join(".qioqio").join("skills"), ".qioqio"));
        roots.push((ws.join(".codebuddy").join("skills"), ".codebuddy"));
        roots.push((ws.join(".agents").join("skills"), ".agents"));
    }
    roots.push((qioqio_home_dir().join("skills"), "user"));
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        roots.push((home.join(".codebuddy").join("skills"), "codebuddy-user"));
        roots.push((home.join(".agents").join("skills"), "agents-user"));
    }

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (dir, source_label) in roots {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let skill_md = entry.path().join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            let fallback_name = entry.file_name().to_string_lossy().into_owned();
            let raw = std::fs::read_to_string(&skill_md).unwrap_or_default();
            let (name, description) = parse_skill_frontmatter(&raw, &fallback_name);
            if seen.insert(name.clone()) {
                out.push(LocalSkillInfo {
                    name,
                    description,
                    source_label: source_label.to_owned(),
                    path: skill_md,
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn is_yaml_block_scalar_indicator(val: &str) -> bool {
    matches!(val, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut in_multiline_desc = false;
    let mut desc_lines: Vec<String> = Vec::new();
    let mut lines = raw.lines();
    if lines.next().is_some_and(|l| l.trim() == "---") {
        for line in lines {
            let trimmed = line.trim();
            if trimmed == "---" {
                break;
            }
            if in_multiline_desc {
                let is_indented = line.starts_with(' ') || line.starts_with('\t');
                if trimmed.is_empty() {
                    continue;
                }
                if is_indented {
                    desc_lines.push(trimmed.to_owned());
                    continue;
                }
                in_multiline_desc = false;
            }
            if let Some(val) = trimmed.strip_prefix("name:") {
                let clean = val.trim().trim_matches('"').trim_matches('\'');
                if !clean.is_empty() {
                    name = Some(clean.to_owned());
                }
            } else if let Some(val) = trimmed.strip_prefix("description:") {
                let val_trimmed = val.trim();
                if is_yaml_block_scalar_indicator(val_trimmed) {
                    in_multiline_desc = true;
                    desc_lines.clear();
                } else {
                    let clean = val_trimmed.trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        description = Some(clean.to_owned());
                    }
                }
            }
        }
    }
    if description.is_none() && !desc_lines.is_empty() {
        description = Some(desc_lines.join(" "));
    }
    (
        name.unwrap_or_else(|| fallback_name.to_owned()),
        description.unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_state_dirs_includes_qioqiod_default_layout_on_all_platforms() {
        let dirs = runtime_state_dirs();
        assert!(
            dirs.iter().any(|d| {
                let s = d.to_string_lossy();
                s.contains("Library/Application Support/QioQio/runtime/router/state")
                    || s.contains("Library\\Application Support\\QioQio\\runtime\\router\\state")
            }),
            "expected default qioqiod runtime state path in candidates, got: {dirs:?}"
        );
    }

    #[test]
    fn control_port_parsers_reject_invalid_values() {
        assert_eq!(parse_runtime_control_port(r#"{"control": 18082}"#), Some(18082));
        assert_eq!(parse_runtime_control_port(r#"{"control": 80}"#), None);
        assert_eq!(
            parse_config_control_port(r#"{"ports": {"control": 28082}}"#),
            Some(28082)
        );
        assert_eq!(parse_config_control_port("not-json"), None);
    }

    #[test]
    fn parse_skill_frontmatter_handles_yaml_block_scalars() {
        let folded = "---\nname: demo-skill\ndescription: >-\n  First sentence of the skill.\n  Second sentence here.\n---\n# Body\n";
        let (name, desc) = parse_skill_frontmatter(folded, "fallback");
        assert_eq!(name, "demo-skill");
        assert_eq!(desc, "First sentence of the skill. Second sentence here.");

        let literal = "---\nname: gstack\ndescription: |\n  Use when auditing desktop flows.\n  Includes automated checks.\nauthor: test\n---\n";
        let (name2, desc2) = parse_skill_frontmatter(literal, "fallback");
        assert_eq!(name2, "gstack");
        assert_eq!(
            desc2,
            "Use when auditing desktop flows. Includes automated checks."
        );
    }

    #[test]
    fn offline_emergency_restore_returns_clean_when_journal_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_journal = dir.path().join("recovery-journal.json");
        let backend: Arc<dyn SystemProxyBackend> =
            Arc::new(ScProxySystemProxyBackend::new(dir.path().join("missing-helper")));
        let ctx = SystemContext::real();
        let res = emergency_restore_with(&missing_journal, backend, &ctx, false)
            .expect("missing journal succeeds cleanly");
        assert_eq!(res.status, "already_clean");
        assert!(res.proxy_restored);
        assert!(!res.external_change);
    }

    #[test]
    fn agent_backend_aliases_cover_all_five_acp_adapters() {
        assert_eq!(AgentBackend::from_alias("native"), Some(AgentBackend::Native));
        assert_eq!(
            AgentBackend::from_alias("acp:claude_code"),
            Some(AgentBackend::AcpClaudeCode)
        );
        assert_eq!(
            AgentBackend::from_alias("codex-acp"),
            Some(AgentBackend::AcpCodex)
        );
        assert_eq!(
            AgentBackend::from_alias("agy"),
            Some(AgentBackend::AcpAntigravity)
        );
        assert_eq!(
            AgentBackend::from_alias("zcode-acp-server"),
            Some(AgentBackend::AcpZcode)
        );
        assert_eq!(
            AgentBackend::from_alias("codebuddy"),
            Some(AgentBackend::AcpCodeBuddy)
        );
        assert_eq!(AgentBackend::from_alias("pi-acp"), Some(AgentBackend::AcpPi));
        assert_eq!(AgentBackend::AcpAntigravity.command_summary(), "agy acp");
        assert_eq!(AgentBackend::AcpZcode.primary_binary(), "zcode-acp-server");
        assert_eq!(probe_local_acp_backends().len(), AgentBackend::ALL.len());
    }

    #[test]
    fn discover_local_skills_parses_frontmatter_and_deduplicates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sk1 = dir.path().join("skills").join("smart-audit");
        std::fs::create_dir_all(&sk1).expect("mkdir");
        std::fs::write(
            sk1.join("SKILL.md"),
            "---\nname: smart-contract-audit\ndescription: \"Audit Solidity contracts\"\n---\n# Body\n",
        )
        .expect("write skill 1");

        let sk2 = dir.path().join(".qioqio").join("skills").join("my-custom");
        std::fs::create_dir_all(&sk2).expect("mkdir");
        std::fs::write(sk2.join("SKILL.md"), "# No frontmatter fallback").expect("write skill 2");

        let found = discover_local_skills(Some(dir.path()));
        let first = found
            .iter()
            .find(|s| s.name == "smart-contract-audit")
            .expect("frontmatter skill");
        assert_eq!(first.description, "Audit Solidity contracts");
        assert_eq!(first.source_label, "workspace");

        let second = found
            .iter()
            .find(|s| s.name == "my-custom")
            .expect("fallback dir name skill");
        assert!(second.description.is_empty());
        assert_eq!(second.source_label, ".qioqio");
    }

    #[test]
    fn detect_stopped_zombie_pid_enforces_strict_phase_pid_and_port_invariants() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Use a high unused port so loopback TCP connect returns refused.
        let dead_port = 59_876u16;
        let fake_pid = 999_999u32;

        // 1. Matching PID + phase=stopped + unreachable port -> detected
        std::fs::write(
            dir.path().join("daemon.lock"),
            format!("pid {fake_pid}\nstart_time 1796572641.000\nexe /tmp/qioqiod\n"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("daemon-state.json"),
            format!(r#"{{"pid":{fake_pid},"phase":"stopped","ports":{{"control":{dead_port}}}}}"#),
        )
        .unwrap();
        assert_eq!(
            detect_stopped_zombie_pid(dir.path()),
            Some((fake_pid, dead_port))
        );

        // 2. Non-stopped phase (active/starting) -> strictly refused
        std::fs::write(
            dir.path().join("daemon-state.json"),
            format!(r#"{{"pid":{fake_pid},"phase":"active","ports":{{"control":{dead_port}}}}}"#),
        )
        .unwrap();
        assert_eq!(detect_stopped_zombie_pid(dir.path()), None);

        // 3. Mismatched PID between daemon.lock and daemon-state.json -> strictly refused
        std::fs::write(
            dir.path().join("daemon-state.json"),
            format!(
                r#"{{"pid":{},"phase":"stopped","ports":{{"control":{dead_port}}}}}"#,
                fake_pid + 1
            ),
        )
        .unwrap();
        assert_eq!(detect_stopped_zombie_pid(dir.path()), None);

        // 4. Current process PID -> strictly refused
        let self_pid = std::process::id();
        std::fs::write(dir.path().join("daemon.lock"), format!("pid {self_pid}\n")).unwrap();
        std::fs::write(
            dir.path().join("daemon-state.json"),
            format!(r#"{{"pid":{self_pid},"phase":"stopped","ports":{{"control":{dead_port}}}}}"#),
        )
        .unwrap();
        assert_eq!(detect_stopped_zombie_pid(dir.path()), None);
    }
}
