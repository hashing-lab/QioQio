//! Host-managed detached `AssetLeaseRecord` lifecycle and fast pre-dispatch liveness checks.
//!
//! Background tunnels/proxies spawned via [`DetachedLeaseManager`] survive individual cold
//! worker teardown (detached via `setsid`, zero `unsafe` code) and are cleaned up deterministically
//! on campaign exit / cancellation / `Drop`. Before projecting leases into a cold probe slice,
//! [`load_live_verified_assets`] validates PID liveness and/or non-blocking TCP reachability and
//! automatically archives dead leases as `AssetStatus::Stale`.

use std::collections::{BTreeMap, HashMap};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use qioqio_core::{AgentId, BlackboardStore, CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;

use super::governance::{
    AssetLeaseRecord, AssetStatus, load_active_assets, mark_asset_stale, register_asset_lease,
};

/// Default short timeout for non-blocking TCP pre-dispatch lease health checks (150ms).
pub const DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS: u64 = 150;

/// Typed lease category enabling structured reachability/privilege unlocking and resume cleanup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetLeaseKind {
    Tunnel,
    Proxy,
    SessionCredential,
    Process,
    #[default]
    Other,
}

impl AssetLeaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tunnel => "tunnel",
            Self::Proxy => "proxy",
            Self::SessionCredential => "session_credential",
            Self::Process => "process",
            Self::Other => "other",
        }
    }

    pub fn from_kind_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tunnel" | "ssh" | "pivot" | "port_forward" => Self::Tunnel,
            "proxy" | "socks" | "socks5" | "http_proxy" => Self::Proxy,
            "cookie" | "token" | "jwt" | "session" | "credential" | "bearer" | "auth"
            | "session_credential" => Self::SessionCredential,
            "process" | "daemon" | "listener" | "relay" => Self::Process,
            _ => Self::Other,
        }
    }

    pub fn is_reachability_provider(self) -> bool {
        matches!(self, Self::Tunnel | Self::Proxy)
    }

    pub fn is_privilege_provider(self) -> bool {
        matches!(self, Self::SessionCredential)
    }

    pub fn is_ephemeral_on_resume(self) -> bool {
        matches!(
            self,
            Self::Tunnel | Self::Proxy | Self::SessionCredential | Self::Process
        )
    }
}

/// Fast pre-dispatch health probe verdict for an [`AssetLeaseRecord`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseHealth {
    Live,
    Dead { reason: String },
}

/// Specification for launching a host-managed detached background tunnel/proxy process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachedLeaseSpec {
    pub id: String,
    pub kind: AssetLeaseKind,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_listen_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_artifact_id: Option<String>,
}

struct ManagedLeaseProcess {
    pid: u32,
    child: Option<Child>,
}

/// Campaign-scoped host manager owning detached background processes/tunnels across cold worker
/// lifecycles and cleaning up all managed PIDs deterministically on exit or `Drop`.
#[derive(Default)]
pub struct DetachedLeaseManager {
    processes: StdMutex<HashMap<String, ManagedLeaseProcess>>,
}

impl std::fmt::Debug for DetachedLeaseManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .processes
            .lock()
            .map(|g| g.len())
            .unwrap_or(0);
        f.debug_struct("DetachedLeaseManager")
            .field("managed_count", &count)
            .finish()
    }
}

impl DetachedLeaseManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawns a detached background process (using `setsid` on Unix without `unsafe`), tracks
    /// its PID under this campaign manager, and registers an active [`AssetLeaseRecord`] in `M14`.
    pub async fn spawn_detached_lease(
        &self,
        store: &dyn BlackboardStore,
        spec: DetachedLeaseSpec,
        author: &AgentId,
    ) -> CoreResult<AssetLeaseRecord> {
        if spec.id.trim().is_empty() || spec.program.trim().is_empty() {
            return Err(CoreError::Blackboard(
                "detached lease spec requires non-empty 'id' and 'program'".to_owned(),
            ));
        }

        let child = spawn_detached_command(&spec.program, &spec.args, &spec.env)?;
        let pid = child.id();

        {
            let mut guard = self
                .processes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(prev) = guard.insert(
                spec.id.clone(),
                ManagedLeaseProcess {
                    pid,
                    child: Some(child),
                },
            ) {
                terminate_managed_process(prev);
            }
        }

        let record = AssetLeaseRecord {
            id: spec.id,
            kind: spec.kind.as_str().to_owned(),
            lease_kind: Some(spec.kind),
            handle: spec.handle,
            target: spec.target,
            status: AssetStatus::Active,
            pid: Some(pid),
            local_listen_addr: spec.local_listen_addr,
            evidence_event_id: spec.evidence_event_id,
            superseded_by: None,
            invalidated_reason: None,
            expires_at: spec.expires_at,
            refresh_artifact_id: spec.refresh_artifact_id,
            verify_cmd: None,
            last_verified_at: Some(Utc::now()),
            notes: None,
            ledger_version: 0,
            updated_at: Utc::now(),
        };
        register_asset_lease(store, record, author).await
    }

    /// Registers an already-running detached external PID (e.g. reported via sink) for campaign
    /// cleanup on driver teardown.
    pub fn track_external_pid(&self, lease_id: impl Into<String>, pid: u32) {
        if pid == 0 {
            return;
        }
        let mut guard = self
            .processes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entry(lease_id.into()).or_insert(ManagedLeaseProcess {
            pid,
            child: None,
        });
        qioqio_tools::mux_session::pin_persistent_background_pid(pid);
    }

    pub fn managed_pids(&self) -> Vec<(String, u32)> {
        let guard = self
            .processes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.iter().map(|(k, v)| (k.clone(), v.pid)).collect()
    }

    /// Deterministically terminates all host-managed detached processes/tunnels.
    pub fn shutdown_all(&self) {
        let drained: Vec<ManagedLeaseProcess> = {
            let mut guard = self
                .processes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, v)| v).collect()
        };
        for proc in drained {
            qioqio_tools::mux_session::unpin_persistent_background_pid(proc.pid);
            terminate_managed_process(proc);
        }
    }
}

impl Drop for DetachedLeaseManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn spawn_detached_command(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> CoreResult<Child> {
    #[cfg(unix)]
    {
        let setsid_bin = if std::path::Path::new("/usr/bin/setsid").is_file() {
            Some("/usr/bin/setsid")
        } else if std::path::Path::new("/bin/setsid").is_file() {
            Some("/bin/setsid")
        } else {
            None
        };
        if let Some(setsid) = setsid_bin {
            let mut cmd = Command::new(setsid);
            cmd.arg("--wait")
                .arg(program)
                .args(args)
                .envs(env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Ok(child) = cmd.spawn() {
                return Ok(child);
            }
        }
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().map_err(|err| {
        CoreError::Blackboard(format!("failed to spawn detached lease '{program}': {err}"))
    })
}

fn terminate_managed_process(mut proc: ManagedLeaseProcess) {
    #[cfg(unix)]
    if proc.pid > 0 {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{}", proc.pid)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if let Some(mut child) = proc.child.take() {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &proc.pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Fast non-blocking PID liveness probe without `unsafe`.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        let Ok(content) = std::fs::read_to_string(&stat_path) else {
            return false;
        };
        // Format: `<pid> (<comm>) <state> ...` — zombie (`Z`) or dead (`X`) counts as not alive.
        if let Some(after_comm) = content.rsplit_once(')').map(|(_, rest)| rest.trim_start())
            && let Some(state_ch) = after_comm.chars().next()
        {
            return !matches!(state_ch, 'Z' | 'X' | 'x');
        }
        true
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Performs fast pre-dispatch liveness verification for an [`AssetLeaseRecord`].
pub async fn check_lease_liveness(asset: &AssetLeaseRecord, timeout: Duration) -> LeaseHealth {
    if asset.status != AssetStatus::Active {
        return LeaseHealth::Dead {
            reason: "lease already marked stale".to_owned(),
        };
    }
    if let Some(pid) = asset.pid
        && !is_pid_alive(pid)
    {
        return LeaseHealth::Dead {
            reason: format!("process pid {pid} is no longer running"),
        };
    }
    if let Some(addr) = asset
        .local_listen_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(_stream)) => {}
            Ok(Err(err)) => {
                return LeaseHealth::Dead {
                    reason: format!("local_listen_addr {addr} refused/failed: {err}"),
                };
            }
            Err(_) => {
                return LeaseHealth::Dead {
                    reason: format!(
                        "local_listen_addr {addr} timed out after {}ms",
                        timeout.as_millis()
                    ),
                };
            }
        }
    }
    LeaseHealth::Live
}

/// Loads active leases, runs fast pre-dispatch health checks, marks dead leases `Stale`
/// automatically, and returns ONLY live leases.
pub async fn load_live_verified_assets(
    store: &dyn BlackboardStore,
    timeout: Duration,
    author: &AgentId,
) -> CoreResult<Vec<AssetLeaseRecord>> {
    let active = load_active_assets(store).await?;
    let mut live = Vec::with_capacity(active.len());
    for asset in active {
        match check_lease_liveness(&asset, timeout).await {
            LeaseHealth::Live => live.push(asset),
            LeaseHealth::Dead { reason } => {
                let _ = mark_asset_stale(store, &asset.id, &reason, None, None, author).await;
            }
        }
    }
    Ok(live)
}
