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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloseBehavior {
    #[default]
    Hide,
    Quit,
}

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
#[must_use]
pub fn runtime_state_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(base) = std::env::var("QIOQIO_HOME")
        && !base.trim().is_empty()
    {
        dirs.push(PathBuf::from(base.trim()).join("runtime/router/state"));
    }
    if let Ok(base) = std::env::var("AGENT_ROUTER_RUNTIME")
        && !base.trim().is_empty()
    {
        dirs.push(PathBuf::from(base.trim()).join("router/state"));
    }
    if let Ok(base) = std::env::var("QIOQIO_APP_SUPPORT")
        && !base.trim().is_empty()
    {
        dirs.push(PathBuf::from(base.trim()).join("runtime/router/state"));
    }
    dirs.push(qioqio_home_dir().join("runtime/router/state"));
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

/// Auto-discovers a live local `qioqiod` Control API endpoint when a `0600` token file exists.
#[must_use]
pub fn discover_local_gateway_endpoint() -> Option<GatewayEndpointConfig> {
    let token = read_control_token()?;
    let port = resolve_control_port();
    Some(GatewayEndpointConfig::loopback(port, Some(token)))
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
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("qioqiod");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("qioqiod");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Ensures a local unified `qioqiod` daemon is running: reuses an already-discoverable instance,
/// or spawns `qioqiod serve --mode unified` detached with logs in `$QIOQIO_HOME/logs/qioqiod.log`.
#[must_use]
pub fn start_local_qioqiod_blocking() -> DaemonRestartResult {
    if let Some(ep) = discover_local_gateway_endpoint() {
        return DaemonRestartResult {
            ok: true,
            method: "already_running".to_string(),
            detail: format!("Connected to running qioqiod at {}", ep.base_url),
        };
    }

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
    cmd.args(["serve", "--mode", "unified"])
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

    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            for _ in 0..25 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Some(ep) = discover_local_gateway_endpoint() {
                    return DaemonRestartResult {
                        ok: true,
                        method: "spawned_unified".to_string(),
                        detail: format!(
                            "Started qioqiod (pid {pid}) at {} (log: {})",
                            ep.base_url,
                            log_path.display()
                        ),
                    };
                }
            }
            DaemonRestartResult {
                ok: true,
                method: "spawned_pending".to_string(),
                detail: format!(
                    "Spawned qioqiod (pid {pid}); check {} if endpoint does not appear shortly.",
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
