//! Console Launch 会话管理（per-session 独立代理监听 + 子进程生命周期）。
//!
//! 职责与约束：
//! - 从 `config.ports.launch_pool`（默认 `[18100, 18199]`）分配独立 loopback
//!   `FrontendServer` 端口（池满回退临时端口并如实标记 `portSource = "ephemeral"`）；
//! - 绑定带 `Proxy-Authorization` 会话口令的 `FrontendDeps`，保证经该入口发出的流量
//!   携带权威 `ConsoleLaunch` / `Authoritative` 身份与 `launch_session_id`；
//! - 直接经 `tokio::process::Command::new(&executable)`（无 shell）启动目标进程，
//!   保留原始参数、工作目录与用户环境，仅注入所需代理环境变量与可选 CA 证书路径；
//! - `LaunchSession.args` 落存储与对外暴露前对敏感参数值脱敏；
//! - 启动失败（包括权限不足 `PermissionDenied` / 不存在 `NotFound`）立即回收监听器，
//!   绝不泄漏端口或伪造会话；进程自然退出或显式 stop 后清理活跃实例与监听器。

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use qioqio_contract::{
    AttributionConfidence, AttributionSource, IngressMode, LaunchPortSource, LaunchSession,
    LaunchSessionStatus, LaunchSource,
};
use qioqio_gateway::config::GatewayConfig;
use qioqio_gateway::events::EventSink;
use qioqio_gateway::flow::FlowSink;
use qioqio_gateway::{
    ConnectionFingerprintStore, FrontendDeps, FrontendHandle, FrontendServer, IdentityResolver,
    PolicyPlane,
};
use qioqio_platform::process::ProcessInfo;
use qioqio_policy::AppIdentity;
use serde::Deserialize;
use tokio::sync::oneshot;

use crate::agents::AgentRegistry;
use crate::events::{EventBus, now_unix_ms};
use crate::token::generate_token;

const MAX_STORED_SESSIONS: usize = 256;

/// `POST /api/launch` 请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchRequest {
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// Launch 操作错误。
#[derive(Debug)]
pub enum LaunchError {
    BadRequest(String),
    PermissionDenied(String),
    GatewayUnavailable(String),
    Internal(String),
}

impl LaunchError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(msg)
            | Self::PermissionDenied(msg)
            | Self::GatewayUnavailable(msg)
            | Self::Internal(msg) => msg,
        }
    }
}

struct ActiveRuntime {
    frontend: Option<FrontendHandle>,
    stop_tx: Option<oneshot::Sender<()>>,
}

struct LaunchEntry {
    session: LaunchSession,
    active: ActiveRuntime,
}

#[derive(Default)]
struct LaunchStore {
    sessions: BTreeMap<String, LaunchEntry>,
    seq: u64,
}

/// 运行期 Console Launch 会话管理器（随 `DaemonRuntime` 同生共死）。
#[derive(Default)]
pub struct LaunchManager {
    inner: Mutex<LaunchStore>,
}

impl std::fmt::Debug for LaunchManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchManager").finish_non_exhaustive()
    }
}

type PidStartSlot = Arc<Mutex<Option<(u32, Option<f64>)>>>;

/// 绑定在某条 Launch 会话代理入口上的静态身份解析器（spawn 后回填 root_pid + start_time）。
struct LaunchIdentityResolver {
    session_id: String,
    executable: String,
    name: String,
    pid_and_start: PidStartSlot,
}

impl IdentityResolver for LaunchIdentityResolver {
    fn identify(&self, _client_port: u16) -> AppIdentity {
        let (pid, process_start_time) = match *self
            .pid_and_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            Some((pid, st)) => (Some(pid), st),
            None => (None, None),
        };
        AppIdentity {
            name: self.name.clone(),
            executable: self.executable.clone(),
            bundle_id: String::new(),
            signing_identifier: String::new(),
            pid,
            process_start_time,
            launch_session_id: self.session_id.clone(),
            source: AttributionSource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            script_path: String::new(),
            web_domain: String::new(),
        }
    }
}

/// 构建 Launch 会话所需共享运行时句柄（避免把整个 DaemonRuntime 循环耦合进 launch）。
pub struct LaunchDeps {
    pub gateway_template: GatewayConfig,
    pub launch_pool: (u16, u16),
    pub policy: Arc<PolicyPlane>,
    pub sink: Arc<dyn EventSink>,
    pub flow: Arc<dyn FlowSink>,
    pub fingerprints: Arc<ConnectionFingerprintStore>,
    pub ca_cert_path: std::path::PathBuf,
    pub process_info: Arc<dyn ProcessInfo>,
    pub agents: Arc<AgentRegistry>,
    pub bus: Arc<EventBus>,
}

impl LaunchManager {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 启动受控子进程 + 独立代理入口。
    ///
    /// # Errors
    /// 参数非法、Gateway 未启动、文件不存在或权限不足、或系统资源失败。
    pub async fn start(
        self: &Arc<Self>,
        req: LaunchRequest,
        deps: LaunchDeps,
    ) -> Result<LaunchSession, LaunchError> {
        let raw_executable = req.executable.trim().to_string();
        if raw_executable.is_empty() {
            return Err(LaunchError::BadRequest(
                "executable cannot be empty".to_string(),
            ));
        }
        if let Some(ref cwd) = req.cwd
            && !std::path::Path::new(cwd).is_dir()
        {
            return Err(LaunchError::BadRequest(format!(
                "launch cwd does not exist or is not a directory: {cwd}"
            )));
        }

        let home_dir = req
            .environment
            .get("HOME")
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(std::path::PathBuf::from)
            });
        let path_env = req
            .environment
            .get("PATH")
            .cloned()
            .or_else(|| std::env::var("PATH").ok());
        let search_dirs = crate::agents::build_augmented_search_paths(
            path_env.as_deref(),
            home_dir.as_deref(),
            true,
        );
        let shim_dir = std::env::var("QIOQIO_SHIM_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| home_dir.as_ref().map(|h| h.join(".local/share/qioqio/bin")));
        let executable =
            resolve_launch_executable(&raw_executable, &search_dirs, shim_dir.as_deref())?;

        let session_id = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.seq += 1;
            let short = &generate_token()[..10];
            format!("launch-{}-{short}", guard.seq)
        };

        let display_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                std::path::Path::new(&executable)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("launch")
                    .to_string()
            });

        let session_secret = generate_token();
        let pid_and_start = Arc::new(Mutex::new(None));
        let frontend_deps = Arc::new(FrontendDeps {
            policy: Arc::clone(&deps.policy),
            sink: Arc::clone(&deps.sink),
            resolver: Arc::new(LaunchIdentityResolver {
                session_id: session_id.clone(),
                executable: executable.clone(),
                name: display_name.clone(),
                pid_and_start: Arc::clone(&pid_and_start),
            }),
            flow: Some(Arc::clone(&deps.flow)),
            fingerprints: Some(Arc::clone(&deps.fingerprints)),
        });

        let (frontend_handle, port_source) = self
            .bind_session_frontend(
                deps.gateway_template,
                deps.launch_pool,
                session_secret.clone(),
                frontend_deps,
            )
            .await?;
        let bound_port = frontend_handle.port();

        let proxy_url = format!("http://qioqio:{session_secret}@127.0.0.1:{bound_port}");
        let mut cmd = tokio::process::Command::new(&executable);
        cmd.args(&req.args);
        if let Some(ref cwd) = req.cwd {
            cmd.current_dir(cwd);
        } else if let Some(ref home) = home_dir
            && home.is_dir()
        {
            cmd.current_dir(home);
        }
        // 先应用用户显式环境覆盖，再补充扩展 PATH 与代理环境变量（不篡改用户其余环境，且禁止修改原文件）。
        for (k, v) in &req.environment {
            cmd.env(k, v);
        }
        if let Ok(joined_path) = std::env::join_paths(&search_dirs) {
            cmd.env("PATH", joined_path);
        }
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env(key, &proxy_url);
        }
        cmd.env("NO_PROXY", "127.0.0.1,localhost,::1");
        cmd.env("no_proxy", "127.0.0.1,localhost,::1");
        cmd.env("QIOQIO_LAUNCH_SESSION_ID", &session_id);
        if deps.ca_cert_path.exists() {
            cmd.env("SSL_CERT_FILE", &deps.ca_cert_path);
            cmd.env("NODE_EXTRA_CA_CERTS", &deps.ca_cert_path);
        }
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                // 启动失败必须立即关闭 per-session 监听器，避免泄漏端口。
                frontend_handle.shutdown();
                return match err.kind() {
                    std::io::ErrorKind::PermissionDenied => Err(LaunchError::PermissionDenied(
                        format!("permission denied executing {executable}: {err}"),
                    )),
                    std::io::ErrorKind::NotFound => Err(LaunchError::BadRequest(format!(
                        "executable not found: {executable}"
                    ))),
                    _ => Err(LaunchError::Internal(format!(
                        "failed to spawn {executable}: {err}"
                    ))),
                };
            }
        };

        let root_pid = child.id().unwrap_or(0);
        let process_start_time = if root_pid != 0 {
            deps.process_info.start_time(root_pid)
        } else {
            None
        };
        *pid_and_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((root_pid, process_start_time));

        let sanitized_args = redact_launch_args(&req.args);
        let session = LaunchSession {
            id: session_id.clone(),
            root_pid,
            process_start_time,
            executable: executable.clone(),
            name: display_name,
            cwd: req.cwd.clone(),
            args: (!sanitized_args.is_empty()).then_some(sanitized_args),
            proxy_port: bound_port,
            port_source: Some(port_source),
            status: LaunchSessionStatus::Running,
            descendants: Vec::new(),
            source: LaunchSource::ConsoleLaunch,
            confidence: AttributionConfidence::Authoritative,
            started_at: format_unix_rfc3339(now_unix_secs()),
            stopped_at: None,
        };

        let (stop_tx, mut stop_rx) = oneshot::channel();
        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            trim_exited_sessions(&mut guard.sessions);
            guard.sessions.insert(
                session_id.clone(),
                LaunchEntry {
                    session: session.clone(),
                    active: ActiveRuntime {
                        frontend: Some(frontend_handle),
                        stop_tx: Some(stop_tx),
                    },
                },
            );
        }

        deps.agents
            .register_launch_session(&session, now_unix_ms() as f64, Some(&deps.bus));
        deps.bus.publish(
            "launch.updated",
            qioqio_contract::RuntimeEventSource::Launch,
            qioqio_contract::RuntimeEventScope::Session,
            serde_json::json!({
                "launchSessionId": session.id,
                "status": "running",
                "pid": session.root_pid,
            }),
        );

        let manager = Arc::clone(self);
        let agents = Arc::clone(&deps.agents);
        let bus = Arc::clone(&deps.bus);
        let watched_id = session_id.clone();
        tokio::spawn(async move {
            let final_status = tokio::select! {
                _ = child.wait() => LaunchSessionStatus::Exited,
                _ = &mut stop_rx => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    LaunchSessionStatus::Stopped
                }
            };
            manager.finish_session(&watched_id, final_status, &agents, &bus);
        });

        Ok(session)
    }

    async fn bind_session_frontend(
        &self,
        template: GatewayConfig,
        pool: (u16, u16),
        session_secret: String,
        deps: Arc<FrontendDeps>,
    ) -> Result<(FrontendHandle, LaunchPortSource), LaunchError> {
        let busy_ports: HashSet<u16> = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .sessions
                .values()
                .filter(|entry| entry.session.status == LaunchSessionStatus::Running)
                .map(|entry| entry.session.proxy_port)
                .collect()
        };

        let (start, end) = if pool.0 <= pool.1 {
            pool
        } else {
            (pool.1, pool.0)
        };
        for candidate in start..=end {
            if busy_ports.contains(&candidate) {
                continue;
            }
            let mut cfg = template.clone();
            cfg.frontend_port = candidate;
            cfg.ingress_mode = IngressMode::ConsoleLaunch;
            cfg.session_secret = Some(session_secret.clone());
            if let Ok(handle) = FrontendServer::bind(Arc::new(cfg), Arc::clone(&deps)).await {
                return Ok((handle, LaunchPortSource::Pool));
            }
        }

        // 受控池占满时回退到系统分配临时端口，并如实标注 LaunchPortSource::Ephemeral。
        let mut cfg = template;
        cfg.frontend_port = 0;
        cfg.ingress_mode = IngressMode::ConsoleLaunch;
        cfg.session_secret = Some(session_secret);
        let handle = FrontendServer::bind(Arc::new(cfg), deps)
            .await
            .map_err(|err| {
                LaunchError::GatewayUnavailable(format!("failed to bind launch proxy port: {err}"))
            })?;
        Ok((handle, LaunchPortSource::Ephemeral))
    }

    fn finish_session(
        &self,
        session_id: &str,
        status: LaunchSessionStatus,
        agents: &AgentRegistry,
        bus: &EventBus,
    ) {
        let handle_to_close = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.sessions.get_mut(session_id) else {
                return;
            };
            if entry.session.status == LaunchSessionStatus::Running {
                entry.session.status = status;
                entry.session.stopped_at = Some(format_unix_rfc3339(now_unix_secs()));
                entry.session.descendants.clear();
            }
            entry.active.stop_tx.take();
            entry.active.frontend.take()
        };
        if let Some(frontend) = handle_to_close {
            frontend.shutdown();
        }
        agents.mark_launch_session_stopped(session_id, now_unix_ms() as f64);
        bus.publish(
            "launch.updated",
            qioqio_contract::RuntimeEventSource::Launch,
            qioqio_contract::RuntimeEventScope::Session,
            serde_json::json!({
                "launchSessionId": session_id,
                "status": match status {
                    LaunchSessionStatus::Running => "running",
                    LaunchSessionStatus::Exited => "exited",
                    LaunchSessionStatus::Stopped => "stopped",
                },
            }),
        );
    }

    /// 列出全部 Launch 会话（同时刷新活跃会话的后代 PID）。
    #[must_use]
    pub fn list(&self, process_info: &dyn ProcessInfo) -> Vec<LaunchSession> {
        let ppid_map = collect_ps_ppid_snapshot_if_needed(&self.running_root_pids());
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in guard.sessions.values_mut() {
            refresh_entry_descendants(entry, &ppid_map, process_info);
        }
        let mut sessions: Vec<LaunchSession> =
            guard.sessions.values().map(|e| e.session.clone()).collect();
        sessions.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        sessions
    }

    /// 获取单个 Launch 会话。
    #[must_use]
    pub fn get(&self, id: &str, process_info: &dyn ProcessInfo) -> Option<LaunchSession> {
        let root_pid = {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.sessions.get(id)?;
            if entry.session.status != LaunchSessionStatus::Running {
                return Some(entry.session.clone());
            }
            entry.session.root_pid
        };
        let ppid_map = if root_pid != 0 {
            collect_ps_ppid_snapshot_if_needed(&[root_pid])
        } else {
            BTreeMap::new()
        };
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.sessions.get_mut(id)?;
        refresh_entry_descendants(entry, &ppid_map, process_info);
        Some(entry.session.clone())
    }

    /// 显式停止 Launch 会话（向子进程发送 kill 并关闭会话代理监听）。
    pub fn stop(&self, id: &str, agents: &AgentRegistry, bus: &EventBus) -> Option<LaunchSession> {
        let (stop_tx, frontend, session_snapshot) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = guard.sessions.get_mut(id)?;
            if entry.session.status == LaunchSessionStatus::Running {
                entry.session.status = LaunchSessionStatus::Stopped;
                entry.session.stopped_at = Some(format_unix_rfc3339(now_unix_secs()));
                entry.session.descendants.clear();
            }
            let stop_tx = entry.active.stop_tx.take();
            let frontend = entry.active.frontend.take();
            (stop_tx, frontend, entry.session.clone())
        };
        if let Some(tx) = stop_tx {
            let _ = tx.send(());
        }
        if let Some(frontend) = frontend {
            frontend.shutdown();
        }
        agents.mark_launch_session_stopped(id, now_unix_ms() as f64);
        bus.publish(
            "launch.updated",
            qioqio_contract::RuntimeEventSource::Launch,
            qioqio_contract::RuntimeEventScope::Session,
            serde_json::json!({
                "launchSessionId": id,
                "status": "stopped",
            }),
        );
        Some(session_snapshot)
    }

    /// daemon 优雅关机时中止所有残留 Launch 会话监听并终止子进程。
    pub fn shutdown_all(&self) {
        let active: Vec<(Option<oneshot::Sender<()>>, Option<FrontendHandle>)> = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .sessions
                .values_mut()
                .map(|entry| {
                    if entry.session.status == LaunchSessionStatus::Running {
                        entry.session.status = LaunchSessionStatus::Stopped;
                        entry.session.stopped_at = Some(format_unix_rfc3339(now_unix_secs()));
                    }
                    (entry.active.stop_tx.take(), entry.active.frontend.take())
                })
                .collect()
        };
        for (tx, frontend) in active {
            if let Some(tx) = tx {
                let _ = tx.send(());
            }
            if let Some(frontend) = frontend {
                frontend.shutdown();
            }
        }
    }

    fn running_root_pids(&self) -> Vec<u32> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .sessions
            .values()
            .filter(|e| e.session.status == LaunchSessionStatus::Running && e.session.root_pid != 0)
            .map(|e| e.session.root_pid)
            .collect()
    }
}

fn refresh_entry_descendants(
    entry: &mut LaunchEntry,
    ppid_map: &BTreeMap<u32, Vec<u32>>,
    process_info: &dyn ProcessInfo,
) {
    if entry.session.status != LaunchSessionStatus::Running || entry.session.root_pid == 0 {
        return;
    }
    if !process_info.is_alive(entry.session.root_pid)
        || (entry.session.process_start_time.is_some()
            && !process_info
                .matches_start_time(entry.session.root_pid, entry.session.process_start_time))
    {
        return;
    }
    entry.session.descendants = collect_descendants_bfs(entry.session.root_pid, ppid_map);
}

fn collect_ps_ppid_snapshot_if_needed(root_pids: &[u32]) -> BTreeMap<u32, Vec<u32>> {
    if root_pids.is_empty() {
        return BTreeMap::new();
    }
    let Ok(output) = std::process::Command::new("/bin/ps")
        .arg("-ax")
        .arg("-o")
        .arg("pid=,ppid=")
        .env("LC_ALL", "C")
        .output()
    else {
        return BTreeMap::new();
    };
    if !output.status.success() {
        return BTreeMap::new();
    }
    parse_ps_ppid_map(&String::from_utf8_lossy(&output.stdout))
}

#[must_use]
pub fn parse_ps_ppid_map(text: &str) -> BTreeMap<u32, Vec<u32>> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Some(ppid) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid != 0 && ppid != 0 {
            children.entry(ppid).or_default().push(pid);
        }
    }
    children
}

#[must_use]
pub fn collect_descendants_bfs(root_pid: u32, children: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(root_pid);
    while let Some(curr) = queue.pop_front() {
        if let Some(kids) = children.get(&curr) {
            for &kid in kids {
                if visited.insert(kid) {
                    out.push(kid);
                    queue.push_back(kid);
                }
            }
        }
    }
    out
}

/// 敏感启动参数脱敏（保留命令结构与普通参数，遮罩密钥/口令值）。
#[must_use]
pub fn redact_launch_args(args: &[String]) -> Vec<String> {
    const SENSITIVE_FLAGS: &[&str] = &[
        "--api-key",
        "--api_key",
        "--token",
        "--secret",
        "--password",
        "--passwd",
        "--auth",
        "--key",
        "-k",
    ];
    let mut out = Vec::with_capacity(args.len());
    let mut mask_next = false;
    for arg in args {
        if mask_next {
            out.push("[REDACTED]".to_string());
            mask_next = false;
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if let Some((flag, _val)) = arg.split_once('=') {
            let flag_lower = flag.to_ascii_lowercase();
            if SENSITIVE_FLAGS.iter().any(|s| *s == flag_lower)
                || flag_lower.contains("token")
                || flag_lower.contains("secret")
                || flag_lower.contains("password")
                || flag_lower.ends_with("key")
            {
                out.push(format!("{flag}=[REDACTED]"));
                continue;
            }
        }
        if SENSITIVE_FLAGS.iter().any(|s| *s == lower) {
            out.push(arg.clone());
            mask_next = true;
            continue;
        }
        if arg.starts_with("sk-") && arg.len() > 10 {
            out.push("[REDACTED]".to_string());
            continue;
        }
        out.push(arg.clone());
    }
    out
}

fn trim_exited_sessions(sessions: &mut BTreeMap<String, LaunchEntry>) {
    if sessions.len() < MAX_STORED_SESSIONS {
        return;
    }
    let finished: Vec<(String, String)> = sessions
        .iter()
        .filter(|(_, e)| e.session.status != LaunchSessionStatus::Running)
        .map(|(id, e)| (id.clone(), e.session.started_at.clone()))
        .collect();
    if let Some((oldest_id, _)) = finished.into_iter().min_by(|a, b| a.1.cmp(&b.1)) {
        sessions.remove(&oldest_id);
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Howard Hinnant 算法逆变换：`unix_secs` → UTC RFC3339 字符串。
#[must_use]
pub fn format_unix_rfc3339(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let secs_of_day = epoch_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn resolve_launch_executable(
    raw_executable: &str,
    search_dirs: &[std::path::PathBuf],
    shim_dir: Option<&std::path::Path>,
) -> Result<String, LaunchError> {
    if !raw_executable.contains('/') {
        if let Some(found) =
            crate::agents::find_real_binary_in_dirs(&[raw_executable], search_dirs, shim_dir)
        {
            return Ok(found);
        }
        return Ok(raw_executable.to_string());
    }
    let path = std::path::Path::new(raw_executable);
    if path.is_dir() {
        let is_app = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        if is_app {
            let macos_dir = path.join("Contents/MacOS");
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let preferred = macos_dir.join(stem);
                if preferred.is_file() {
                    return Ok(preferred.display().to_string());
                }
            }
            if let Ok(entries) = std::fs::read_dir(&macos_dir) {
                let mut files: Vec<std::path::PathBuf> = entries
                    .filter_map(std::result::Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect();
                files.sort();
                if files.len() == 1 {
                    return Ok(files[0].display().to_string());
                }
            }
            return Err(LaunchError::BadRequest(format!(
                "desktop bundle '{raw_executable}' has no unambiguous CLI binary in Contents/MacOS"
            )));
        }
        return Err(LaunchError::BadRequest(format!(
            "executable path '{raw_executable}' is a directory (config-only agent cannot be launched without an executable binary)"
        )));
    }
    Ok(raw_executable.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_launch_arguments() {
        let input = vec![
            "--model".into(),
            "gpt-5".into(),
            "--api-key".into(),
            "sk-live-123456".into(),
            "--token=secret-abc".into(),
            "sk-ant-api03-abcdefg".into(),
        ];
        assert_eq!(
            redact_launch_args(&input),
            vec![
                "--model",
                "gpt-5",
                "--api-key",
                "[REDACTED]",
                "--token=[REDACTED]",
                "[REDACTED]",
            ]
        );
    }

    #[test]
    fn rfc3339_formatting_matches_known_epoch() {
        // 2026-11-21T12:00:00Z = 1795262400
        assert_eq!(format_unix_rfc3339(1_795_262_400), "2026-11-21T12:00:00Z");
        assert_eq!(format_unix_rfc3339(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn descendant_tree_bfs_handles_grandchildren_and_cycles() {
        let parsed = parse_ps_ppid_map("  100   1\n  101 100\n  102 100\n  103 101\n  999 888\n");
        let kids = collect_descendants_bfs(100, &parsed);
        assert_eq!(kids, vec![101, 102, 103]);
    }

    #[test]
    fn resolve_launch_executable_rejects_config_only_dir_and_resolves_augmented_bin() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!("qioqio-launch-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let cfg_dir = tmp.join(".codex");
        let bin_dir = tmp.join(".local/bin");
        let app_macos = tmp.join("Applications/Demo.app/Contents/MacOS");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&app_macos).unwrap();

        let fake_cli = bin_dir.join("codex");
        std::fs::write(&fake_cli, "#!/bin/sh\necho codex\n").unwrap();
        std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_app_bin = app_macos.join("Demo");
        std::fs::write(&fake_app_bin, "#!/bin/sh\necho demo\n").unwrap();
        std::fs::set_permissions(&fake_app_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = resolve_launch_executable(&cfg_dir.display().to_string(), &[], None)
            .expect_err("config dir must be rejected");
        assert!(
            matches!(err, LaunchError::BadRequest(ref msg) if msg.contains("config-only")),
            "expected BadRequest with config-only detail, got {err:?}"
        );

        let resolved_cli = resolve_launch_executable("codex", &[bin_dir], None).unwrap();
        assert_eq!(resolved_cli, fake_cli.display().to_string());

        let resolved_app = resolve_launch_executable(
            &tmp.join("Applications/Demo.app").display().to_string(),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(resolved_app, fake_app_bin.display().to_string());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
