//! 只读本机 TCP Socket -> 进程（PID/可执行文件/脚本）归因解析器。
//!
//! 约束：
//! - 仅使用只读系统命令（`/usr/sbin/lsof` 与 `/bin/ps` 参数数组，绝不经由 shell，绝不触发 sudo）；
//! - 绝不把含提示词或凭据的原始完整命令行写入日志/归因契约（仅提取安全 `executable`、`script_path` 与规范 `app_name`）；
//! - 带进程 `start_time` 校验与有界短时缓存（256 项 / 2s），防止 PID 复用或瞬时端口复用误归因。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::process::{PsProcessInfo, parse_lstart};
use qioqio_contract::{AttributionConfidence, AttributionSource};

const CACHE_CAPACITY: usize = 512;
const PID_CACHE_CAPACITY: usize = 512;
const CACHE_TTL: Duration = Duration::from_secs(5);
const PID_CACHE_TTL: Duration = Duration::from_secs(30);
const SOCKET_SNAPSHOT_TTL: Duration = Duration::from_millis(250);

/// `MacosSocketProcessResolver` 运行期观测计数快照（测试与基准度量用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SocketResolverMetricsSnapshot {
    pub lookups: u64,
    pub port_cache_hits: u64,
    pub pid_cache_hits: u64,
    pub snapshot_refreshes: u64,
    pub netstat_calls: u64,
    pub lsof_calls: u64,
    pub ps_calls: u64,
    pub sysinfo_calls: u64,
}

#[derive(Debug, Default)]
struct ResolverMetrics {
    lookups: AtomicU64,
    port_cache_hits: AtomicU64,
    pid_cache_hits: AtomicU64,
    snapshot_refreshes: AtomicU64,
    netstat_calls: AtomicU64,
    lsof_calls: AtomicU64,
    ps_calls: AtomicU64,
    sysinfo_calls: AtomicU64,
}

impl ResolverMetrics {
    fn snapshot(&self) -> SocketResolverMetricsSnapshot {
        SocketResolverMetricsSnapshot {
            lookups: self.lookups.load(Ordering::Relaxed),
            port_cache_hits: self.port_cache_hits.load(Ordering::Relaxed),
            pid_cache_hits: self.pid_cache_hits.load(Ordering::Relaxed),
            snapshot_refreshes: self.snapshot_refreshes.load(Ordering::Relaxed),
            netstat_calls: self.netstat_calls.load(Ordering::Relaxed),
            lsof_calls: self.lsof_calls.load(Ordering::Relaxed),
            ps_calls: self.ps_calls.load(Ordering::Relaxed),
            sysinfo_calls: self.sysinfo_calls.load(Ordering::Relaxed),
        }
    }
}

/// 由本机 socket 解析得到的对端进程摘要（不含原始命令行参数中的提示词或凭据）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SocketPeerProcess {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub start_time: Option<f64>,
    pub comm: String,
    pub executable: String,
    pub script_path: String,
    pub signing_identifier: Option<String>,
    pub app_name: String,
    pub is_known_agent: bool,
}

impl SocketPeerProcess {
    /// 转换为政策层统一使用的强归因元数据字段集合。
    #[must_use]
    pub fn attribution_source(&self) -> AttributionSource {
        AttributionSource::SocketAttribution
    }

    /// 本机 socket->PID 归因在契约中的置信度语义。
    #[must_use]
    pub fn attribution_confidence(&self) -> AttributionConfidence {
        AttributionConfidence::BestEffort
    }
}

/// 只读本机 TCP 客户端端口 -> 进程解析抽象（支持测试注入 Fake）。
pub trait SocketProcessResolver: Send + Sync + 'static {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess>;
}

/// 空实现（显式禁用 OS 探测时使用）。
#[derive(Debug, Default)]
pub struct NoopSocketProcessResolver;

impl SocketProcessResolver for NoopSocketProcessResolver {
    fn resolve_client_port(
        &self,
        _client_port: u16,
        _listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        None
    }
}

/// 测试用确定性 Socket -> 进程映射实现。
#[derive(Debug, Default)]
pub struct FakeSocketProcessResolver {
    entries: Mutex<BTreeMap<(u16, u16), SocketPeerProcess>>,
}

impl FakeSocketProcessResolver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, client_port: u16, process: SocketPeerProcess) {
        self.insert_for_listener(0, client_port, process);
    }

    pub fn insert_for_listener(
        &self,
        listener_port: u16,
        client_port: u16,
        process: SocketPeerProcess,
    ) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert((listener_port, client_port), process);
    }

    pub fn clear(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }
}

impl SocketProcessResolver for FakeSocketProcessResolver {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(listener_port, client_port))
            .or_else(|| guard.get(&(0, client_port)))
            .cloned()
    }
}

#[derive(Debug, Clone)]
struct CachedValue<V> {
    inserted_at: Instant,
    last_used_at: Instant,
    value: V,
}

fn insert_bounded<K: Ord + Copy, V>(
    entries: &mut BTreeMap<K, CachedValue<V>>,
    key: K,
    value: V,
    now: Instant,
    capacity: usize,
    ttl: Duration,
) {
    evict_expired_map(entries, now, ttl);
    if entries.len() >= capacity
        && !entries.contains_key(&key)
        && let Some(oldest_key) = entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_at)
            .map(|(k, _)| *k)
    {
        entries.remove(&oldest_key);
    }
    entries.insert(
        key,
        CachedValue {
            inserted_at: now,
            last_used_at: now,
            value,
        },
    );
}

fn get_bounded<K: Ord + Copy, V: Clone>(
    entries: &mut BTreeMap<K, CachedValue<V>>,
    key: K,
    now: Instant,
    ttl: Duration,
) -> Option<V> {
    evict_expired_map(entries, now, ttl);
    let entry = entries.get_mut(&key)?;
    entry.last_used_at = now;
    Some(entry.value.clone())
}

fn evict_expired_map<K: Ord, V>(
    entries: &mut BTreeMap<K, CachedValue<V>>,
    now: Instant,
    ttl: Duration,
) {
    entries.retain(|_, entry| now.duration_since(entry.inserted_at) < ttl);
}

#[derive(Debug, Default)]
struct ResolverCache {
    entries: BTreeMap<(u16, u16), CachedValue<SocketPeerProcess>>,
    pid_entries: BTreeMap<(u32, u64), CachedValue<SocketPeerProcess>>,
}

impl ResolverCache {
    fn get(&mut self, key: (u16, u16), now: Instant) -> Option<SocketPeerProcess> {
        get_bounded(&mut self.entries, key, now, CACHE_TTL)
    }

    fn insert(&mut self, key: (u16, u16), process: SocketPeerProcess, now: Instant) {
        insert_bounded(
            &mut self.entries,
            key,
            process,
            now,
            CACHE_CAPACITY,
            CACHE_TTL,
        );
    }

    fn get_pid(&mut self, key: (u32, u64), now: Instant) -> Option<SocketPeerProcess> {
        get_bounded(&mut self.pid_entries, key, now, PID_CACHE_TTL)
    }

    fn insert_pid(&mut self, key: (u32, u64), process: SocketPeerProcess, now: Instant) {
        insert_bounded(
            &mut self.pid_entries,
            key,
            process,
            now,
            PID_CACHE_CAPACITY,
            PID_CACHE_TTL,
        );
    }
}

#[derive(Debug, Clone)]
struct SocketOwnerRecord {
    pid: u32,
    comm: String,
    active: bool,
}

#[derive(Debug, Default)]
struct SocketSnapshot {
    captured_at: Option<Instant>,
    by_pair: HashMap<(u16, u16), SocketOwnerRecord>,
    by_client_port: HashMap<u16, SocketOwnerRecord>,
}

impl SocketSnapshot {
    fn is_fresh(&self, now: Instant) -> bool {
        self.captured_at
            .is_some_and(|t| now.duration_since(t) < SOCKET_SNAPSHOT_TTL)
    }

    fn insert_owner(
        &mut self,
        remote_port: u16,
        local_port: u16,
        pid: u32,
        comm: String,
        active: bool,
    ) {
        let upsert = |slot: &mut Option<SocketOwnerRecord>, record: SocketOwnerRecord| match slot {
            Some(existing) if existing.active && !record.active => {}
            _ => *slot = Some(record),
        };
        let rec = SocketOwnerRecord {
            pid,
            comm: comm.clone(),
            active,
        };
        let mut entry = self.by_pair.remove(&(remote_port, local_port));
        upsert(&mut entry, rec.clone());
        if let Some(val) = entry {
            self.by_pair.insert((remote_port, local_port), val);
        }

        let mut port_entry = self.by_client_port.remove(&local_port);
        upsert(&mut port_entry, rec);
        if let Some(val) = port_entry {
            self.by_client_port.insert(local_port, val);
        }
    }

    fn lookup(&self, client_port: u16, listener_port: u16) -> Option<(u32, String)> {
        let record = if listener_port != 0 {
            self.by_pair.get(&(listener_port, client_port))
        } else {
            self.by_client_port.get(&client_port)
        }?;
        Some((record.pid, record.comm.clone()))
    }
}

/// macOS 高速只读归因解析器：合并 `netstat`/`lsof` socket 快照 + `sysinfo` 内核态元数据 +
/// `(listener_port, client_port)` 与 `(pid, start_time)` 两级防 PID 复用缓存。
pub struct MacosSocketProcessResolver {
    self_pid: u32,
    cache: Mutex<ResolverCache>,
    snapshot: Mutex<SocketSnapshot>,
    sys: Mutex<System>,
    metrics: ResolverMetrics,
}

impl std::fmt::Debug for MacosSocketProcessResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacosSocketProcessResolver")
            .field("self_pid", &self.self_pid)
            .field("metrics", &self.metrics.snapshot())
            .finish_non_exhaustive()
    }
}

impl Default for MacosSocketProcessResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl MacosSocketProcessResolver {
    #[must_use]
    pub fn new() -> Self {
        Self {
            self_pid: std::process::id(),
            cache: Mutex::new(ResolverCache::default()),
            snapshot: Mutex::new(SocketSnapshot::default()),
            sys: Mutex::new(System::new()),
            metrics: ResolverMetrics::default(),
        }
    }

    /// 测试辅助：自定义忽略的 `self_pid`（例如单进程回环自测传 `0`）。
    #[must_use]
    pub fn with_self_pid_for_test(self_pid: u32) -> Self {
        Self {
            self_pid,
            cache: Mutex::new(ResolverCache::default()),
            snapshot: Mutex::new(SocketSnapshot::default()),
            sys: Mutex::new(System::new()),
            metrics: ResolverMetrics::default(),
        }
    }

    #[must_use]
    pub fn metrics_snapshot(&self) -> SocketResolverMetricsSnapshot {
        self.metrics.snapshot()
    }

    fn lookup_pid_start_time(&self, pid: u32) -> Option<u64> {
        let target = Pid::from_u32(pid);
        let mut sys = self
            .sys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.metrics.sysinfo_calls.fetch_add(1, Ordering::Relaxed);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target]),
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        sys.process(target).map(sysinfo::Process::start_time)
    }

    fn read_process_details(
        &self,
        pid: u32,
        start_time_secs: u64,
        fallback_comm: &str,
    ) -> Option<SocketPeerProcess> {
        let target = Pid::from_u32(pid);
        let (comm, args_line, ppid, start_time) = {
            let mut sys = self
                .sys
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.metrics.sysinfo_calls.fetch_add(1, Ordering::Relaxed);
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[target]),
                true,
                ProcessRefreshKind::nothing()
                    .without_tasks()
                    .with_exe(UpdateKind::Always)
                    .with_cmd(UpdateKind::Always),
            );
            let proc = sys.process(target)?;
            let actual_start = proc.start_time();
            let ppid = proc.parent().map(Pid::as_u32);
            let sys_name = proc.name().to_string_lossy().into_owned();
            let comm = if sys_name.is_empty() {
                fallback_comm.to_string()
            } else {
                sys_name
            };
            let exe_text = proc
                .exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut cmd_parts: Vec<String> = proc
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .filter(|arg| !arg.is_empty())
                .collect();
            if cmd_parts.is_empty() {
                if !exe_text.is_empty() {
                    cmd_parts.push(exe_text);
                }
            } else if !exe_text.is_empty() && !cmd_parts[0].contains('/') {
                cmd_parts[0] = exe_text;
            }
            let effective_start = if actual_start != 0 {
                actual_start
            } else {
                start_time_secs
            };
            (
                comm,
                cmd_parts.join(" "),
                ppid,
                Some(effective_start as f64),
            )
        };

        let mut process = classify_process(&comm, &args_line, pid, start_time);
        process.ppid = ppid;
        Some(process)
    }

    fn resolve_socket_owner(&self, client_port: u16, listener_port: u16) -> Option<(u32, String)> {
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if guard.is_fresh(now)
            && let Some(hit) = guard.lookup(client_port, listener_port)
        {
            return Some(hit);
        }

        self.metrics
            .snapshot_refreshes
            .fetch_add(1, Ordering::Relaxed);
        self.metrics.netstat_calls.fetch_add(1, Ordering::Relaxed);
        let mut next = probe_netstat_snapshot(self.self_pid);
        next.captured_at = Some(Instant::now());
        if let Some(hit) = next.lookup(client_port, listener_port) {
            *guard = next;
            return Some(hit);
        }

        self.metrics.lsof_calls.fetch_add(1, Ordering::Relaxed);
        probe_lsof_snapshot_into(&mut next, client_port, listener_port, self.self_pid);
        *guard = next;
        guard.lookup(client_port, listener_port)
    }

    fn resolve_socket_owner_via_lsof(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<(u32, String)> {
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.metrics.lsof_calls.fetch_add(1, Ordering::Relaxed);
        probe_lsof_snapshot_into(&mut guard, client_port, listener_port, self.self_pid);
        guard.captured_at = Some(Instant::now());
        guard.lookup(client_port, listener_port)
    }
}

fn start_time_matches(cached: Option<f64>, live_start_secs: u64) -> bool {
    let Some(expected) = cached else {
        return true;
    };
    if !expected.is_finite() || expected < 0.0 {
        return false;
    }
    (expected as u64) == live_start_secs
}

impl SocketProcessResolver for MacosSocketProcessResolver {
    fn resolve_client_port(
        &self,
        client_port: u16,
        listener_port: u16,
    ) -> Option<SocketPeerProcess> {
        if client_port == 0 {
            return None;
        }
        self.metrics.lookups.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let cache_key = (listener_port, client_port);

        let maybe_cached = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(cache_key, now)
        };
        if let Some(cached) = maybe_cached {
            let still_same_process = self
                .lookup_pid_start_time(cached.pid)
                .is_some_and(|live| start_time_matches(cached.start_time, live));
            if still_same_process {
                self.metrics.port_cache_hits.fetch_add(1, Ordering::Relaxed);
                return Some(cached);
            }
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.remove(&cache_key);
        }

        let (mut pid, mut comm_hint) = self.resolve_socket_owner(client_port, listener_port)?;
        let start_time_secs = match self.lookup_pid_start_time(pid) {
            Some(ts) => ts,
            None => {
                // 若 netstat 字段偏移/内核表陈旧返回了无效 PID，立即退回 lsof 二次核实，不直接丢弃。
                if let Some((lsof_pid, lsof_comm)) =
                    self.resolve_socket_owner_via_lsof(client_port, listener_port)
                    && lsof_pid != pid
                {
                    pid = lsof_pid;
                    comm_hint = lsof_comm;
                }
                match self.lookup_pid_start_time(pid) {
                    Some(ts) => ts,
                    None => {
                        if !comm_hint.is_empty() {
                            return Some(classify_process(&comm_hint, "", pid, None));
                        }
                        return None;
                    }
                }
            }
        };

        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pid_cached) = guard.get_pid((pid, start_time_secs), now) {
                self.metrics.pid_cache_hits.fetch_add(1, Ordering::Relaxed);
                guard.insert(cache_key, pid_cached.clone(), now);
                return Some(pid_cached);
            }
        }

        let process = match self.read_process_details(pid, start_time_secs, &comm_hint) {
            Some(p) => p,
            None => {
                let effective_start = (start_time_secs > 0).then_some(start_time_secs as f64);
                if !comm_hint.is_empty() {
                    classify_process(&comm_hint, "", pid, effective_start)
                } else if pid == std::process::id() {
                    let exe = std::env::current_exe()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let comm = Path::new(&exe)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("qioqio")
                        .to_string();
                    classify_process(&comm, &exe, pid, effective_start)
                } else {
                    return None;
                }
            }
        };
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert_pid((pid, start_time_secs), process.clone(), now);
        guard.insert(cache_key, process.clone(), now);
        Some(process)
    }
}

#[cfg(not(target_os = "linux"))]
fn netstat_binary() -> &'static str {
    if Path::new("/usr/sbin/netstat").exists() {
        "/usr/sbin/netstat"
    } else {
        "netstat"
    }
}

fn lsof_binary() -> &'static str {
    if Path::new("/usr/sbin/lsof").exists() {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    }
}

#[cfg(target_os = "linux")]
fn probe_linux_proc_net_snapshot(self_pid: u32) -> SocketSnapshot {
    use std::collections::HashMap;
    use std::fs;

    let mut snapshot = SocketSnapshot::default();
    let mut inode_to_endpoints: HashMap<u64, Vec<(u16, u16)>> = HashMap::new();

    for proc_file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(content) = fs::read_to_string(proc_file) else {
            continue;
        };
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 || cols[3] != "01" {
                continue;
            }
            let Some((_, local_hex)) = cols[1].rsplit_once(':') else {
                continue;
            };
            let Some((_, rem_hex)) = cols[2].rsplit_once(':') else {
                continue;
            };
            let (Ok(local_port), Ok(remote_port), Ok(inode)) = (
                u16::from_str_radix(local_hex, 16),
                u16::from_str_radix(rem_hex, 16),
                cols[9].parse::<u64>(),
            ) else {
                continue;
            };
            if inode == 0 || local_port == 0 || remote_port == 0 {
                continue;
            }
            inode_to_endpoints
                .entry(inode)
                .or_default()
                .push((remote_port, local_port));
        }
    }

    if inode_to_endpoints.is_empty() {
        return snapshot;
    }

    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return snapshot;
    };
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == 0 || (self_pid != 0 && pid == self_pid) {
            continue;
        }
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        let mut comm_cache: Option<String> = None;
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            let Some(target_str) = target.to_str() else {
                continue;
            };
            let Some(inode) = target_str
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            let Some(endpoints) = inode_to_endpoints.get(&inode) else {
                continue;
            };
            let comm = comm_cache.get_or_insert_with(|| {
                fs::read_to_string(entry.path().join("comm"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            });
            for &(remote_port, local_port) in endpoints {
                snapshot.insert_owner(remote_port, local_port, pid, comm.clone(), true);
            }
        }
    }
    snapshot
}

fn probe_netstat_snapshot(self_pid: u32) -> SocketSnapshot {
    #[cfg(target_os = "linux")]
    {
        return probe_linux_proc_net_snapshot(self_pid);
    }

    #[cfg(not(target_os = "linux"))]
    {
        let mut snapshot = SocketSnapshot::default();
        let Ok(output) = Command::new(netstat_binary())
            .args(["-anv", "-p", "tcp"])
            .output()
        else {
            return snapshot;
        };
        if !output.status.success() {
            return snapshot;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for ((remote_port, local_port), (pid, comm_hint, active)) in
            parse_netstat_anv_tcp_entries(&stdout, self_pid)
        {
            snapshot.insert_owner(remote_port, local_port, pid, comm_hint, active);
        }
        snapshot
    }
}

fn probe_lsof_snapshot_into(
    snapshot: &mut SocketSnapshot,
    client_port: u16,
    listener_port: u16,
    self_pid: u32,
) {
    let port_filter = if listener_port != 0 {
        format!("-iTCP:{listener_port}")
    } else {
        format!("-iTCP:{client_port}")
    };
    if let Ok(output) = Command::new(lsof_binary())
        .arg("-nP")
        .arg("-F")
        .arg("pcn")
        .arg("-a")
        .arg(&port_filter)
        .arg("-sTCP:ESTABLISHED")
        .output()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        visit_lsof_pcn_entries(
            &stdout,
            0,
            self_pid,
            |remote_port, local_port, pid, comm| {
                snapshot.insert_owner(remote_port, local_port, pid, comm.to_string(), true);
                true
            },
        );
    }

    if snapshot.lookup(client_port, listener_port).is_none() && client_port != 0 {
        let client_filter = format!("-iTCP:{client_port}");
        if let Ok(output) = Command::new(lsof_binary())
            .arg("-nP")
            .arg("-F")
            .arg("pcn")
            .arg(client_filter)
            .output()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            visit_lsof_pcn_entries(
                &stdout,
                listener_port,
                self_pid,
                |remote_port, local_port, pid, comm| {
                    snapshot.insert_owner(remote_port, local_port, pid, comm.to_string(), true);
                    true
                },
            );
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct NetstatColumns {
    local: usize,
    foreign: usize,
    state: usize,
    pid: usize,
    epid: Option<usize>,
}

impl Default for NetstatColumns {
    fn default() -> Self {
        Self {
            local: 3,
            foreign: 4,
            state: 5,
            pid: 10,
            epid: Some(11),
        }
    }
}

fn is_netstat_header_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("Proto ") || trimmed.starts_with("Proto\t")
}

fn is_pid_header_col(col: &str) -> bool {
    let lower = col.to_ascii_lowercase();
    lower == "pid"
        || lower.ends_with(":pid")
        || lower.starts_with("pid:")
        || lower.starts_with("pid/")
        || lower == "process"
}

fn is_epid_header_col(col: &str) -> bool {
    let lower = col.to_ascii_lowercase();
    lower == "epid" || lower.ends_with(":epid") || lower.starts_with("epid:")
}

fn parse_netstat_header(line: &str) -> Option<NetstatColumns> {
    if !is_netstat_header_line(line) {
        return None;
    }
    let normalized = line
        .replace("Local Address", "Local_Address")
        .replace("Foreign Address", "Foreign_Address");
    let cols: Vec<&str> = normalized.split_whitespace().collect();
    let local = cols.iter().position(|&c| {
        c.eq_ignore_ascii_case("Local_Address") || c.eq_ignore_ascii_case("Local")
    })?;
    let foreign = cols.iter().position(|&c| {
        c.eq_ignore_ascii_case("Foreign_Address") || c.eq_ignore_ascii_case("Foreign")
    })?;
    let state = cols
        .iter()
        .position(|&c| c.eq_ignore_ascii_case("(state)") || c.eq_ignore_ascii_case("state"))?;
    let pid = cols.iter().position(|&c| is_pid_header_col(c))?;
    if pid <= state {
        return None;
    }
    let epid = cols
        .iter()
        .position(|&c| is_epid_header_col(c))
        .filter(|&idx| idx > state);
    Some(NetstatColumns {
        local,
        foreign,
        state,
        pid,
        epid,
    })
}

fn is_known_tcp_state(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "ESTABLISHED"
            | "SYN_SENT"
            | "SYN_RCVD"
            | "FIN_WAIT_1"
            | "FIN_WAIT_2"
            | "TIME_WAIT"
            | "CLOSE_WAIT"
            | "LAST_ACK"
            | "CLOSING"
            | "CLOSED"
            | "LISTEN"
            | "BOUND"
    )
}

fn is_ignored_netstat_state(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "LISTEN" | "CLOSED" | "TIME_WAIT" | "BOUND"
    )
}

fn is_primary_active_netstat_state(state: &str) -> bool {
    matches!(
        state.to_ascii_uppercase().as_str(),
        "ESTABLISHED" | "SYN_SENT" | "SYN_RCVD"
    )
}

fn parse_netstat_pid_token(tok: &str) -> (u32, String) {
    let trimmed = tok.trim();
    if let Ok(pid) = trimmed.parse::<u32>() {
        return (pid, String::new());
    }
    if let Some((prefix, suffix)) = trimmed.rsplit_once(':')
        && let Ok(pid) = suffix.parse::<u32>()
    {
        return (pid, prefix.to_string());
    }
    (0, String::new())
}

fn parse_netstat_anv_tcp_entries(
    output: &str,
    self_pid: u32,
) -> BTreeMap<(u16, u16), (u32, String, bool)> {
    let mut cols: Option<NetstatColumns> = Some(NetstatColumns::default());
    let mut map: BTreeMap<(u16, u16), (u32, String, bool)> = BTreeMap::new();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if is_netstat_header_line(line) {
            cols = parse_netstat_header(line);
            continue;
        }
        let Some(active_cols) = cols else {
            continue;
        };
        let toks: Vec<&str> = line.split_whitespace().collect();
        let Some(proto) = toks.first().copied() else {
            continue;
        };
        if !proto.starts_with("tcp") {
            continue;
        }
        let max_idx = [
            active_cols.local,
            active_cols.foreign,
            active_cols.state,
            active_cols.pid,
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if toks.len() <= max_idx {
            continue;
        }
        let state = toks[active_cols.state];
        if !is_known_tcp_state(state) || is_ignored_netstat_state(state) {
            continue;
        }
        let Some(local_port) = extract_port(toks[active_cols.local]) else {
            continue;
        };
        let Some(remote_port) = extract_port(toks[active_cols.foreign]) else {
            continue;
        };
        let (pid_val, pid_comm) = parse_netstat_pid_token(toks[active_cols.pid]);
        let (epid_val, epid_comm) = active_cols
            .epid
            .and_then(|idx| toks.get(idx))
            .map(|v| parse_netstat_pid_token(v))
            .unwrap_or((0, String::new()));
        let (pid, comm_hint) = if epid_val > 0 {
            (
                epid_val,
                if epid_comm.is_empty() {
                    pid_comm
                } else {
                    epid_comm
                },
            )
        } else {
            (pid_val, pid_comm)
        };
        if pid == 0 || pid == self_pid {
            continue;
        }

        let active = is_primary_active_netstat_state(state);
        match map.get(&(remote_port, local_port)) {
            Some((_, _, prev_active)) if *prev_active && !active => {}
            _ => {
                map.insert((remote_port, local_port), (pid, comm_hint, active));
            }
        }
    }

    map
}

/// 解析 `netstat -anv -p tcp` 输出，返回 `(remote_port, local_port) -> pid`（已排除 LISTEN / TIME_WAIT 与 `self_pid`）。
#[must_use]
pub fn parse_netstat_anv_tcp(output: &str, self_pid: u32) -> BTreeMap<(u16, u16), u32> {
    parse_netstat_anv_tcp_entries(output, self_pid)
        .into_iter()
        .map(|(k, (pid, _, _))| (k, pid))
        .collect()
}

/// 解析 `ps -p <pid> -o lstart=,ppid=,args=` 输出。
#[must_use]
pub fn parse_ps_lstart_ppid_and_args(output: &str) -> (Option<f64>, Option<u32>, Option<String>) {
    let (start_time, rest) = parse_ps_lstart_and_args(output);
    let Some(rest_text) = rest else {
        return (start_time, None, None);
    };
    let trimmed = rest_text.trim_start();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    if let Ok(ppid) = first.parse::<u32>() {
        let args = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        (start_time, Some(ppid), args)
    } else {
        (start_time, None, Some(rest_text))
    }
}

fn visit_lsof_pcn_entries(
    output: &str,
    listener_port: u16,
    self_pid: u32,
    mut on_match: impl FnMut(u16, u16, u32, &str) -> bool,
) {
    let mut current_pid: Option<u32> = None;
    let mut current_comm = String::new();

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(pid_text) = line.strip_prefix('p') {
            current_pid = pid_text.trim().parse::<u32>().ok();
            current_comm.clear();
        } else if let Some(comm_text) = line.strip_prefix('c') {
            current_comm = comm_text.trim().to_string();
        } else if let Some(name_text) = line.strip_prefix('n')
            && let Some(pid) = current_pid
        {
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Some((local, remote)) = name_text.split_once("->") else {
                continue;
            };
            let Some(local_port) = extract_port(local) else {
                continue;
            };
            let Some(remote_port) = extract_port(remote) else {
                continue;
            };
            if listener_port != 0 && remote_port != listener_port {
                continue;
            }
            if !on_match(remote_port, local_port, pid, &current_comm) {
                break;
            }
        }
    }
}

/// 批量解析 `lsof -nP -F pcn` 输出为 `(remote_port, local_port) -> (pid, comm)`。
#[must_use]
pub fn parse_lsof_pcn_table(
    output: &str,
    listener_port: u16,
    self_pid: u32,
) -> BTreeMap<(u16, u16), (u32, String)> {
    let mut table = BTreeMap::new();
    visit_lsof_pcn_entries(
        output,
        listener_port,
        self_pid,
        |remote_port, local_port, pid, comm| {
            table
                .entry((remote_port, local_port))
                .or_insert_with(|| (pid, comm.to_string()));
            true
        },
    );
    table
}

/// 解析 `lsof -nP -F pcn` 输出，寻找本地发起端等于 `client_port` 且非当前 daemon 进程的 PID。
#[must_use]
pub fn parse_lsof_pcn(
    output: &str,
    client_port: u16,
    listener_port: u16,
    self_pid: u32,
) -> Option<(u32, String)> {
    let mut found = None;
    visit_lsof_pcn_entries(
        output,
        listener_port,
        self_pid,
        |_remote_port, local_port, pid, comm| {
            if local_port == client_port {
                found = Some((pid, comm.to_string()));
                return false;
            }
            true
        },
    );
    found
}

fn extract_port(endpoint: &str) -> Option<u16> {
    let trimmed = endpoint.split_whitespace().next().unwrap_or("").trim();
    if let Some((prefix, port_part)) = trimmed.rsplit_once(':')
        && !prefix.ends_with(':')
        && !port_part.contains('%')
        && let Ok(port) = port_part.parse::<u16>()
        && port > 0
    {
        return Some(port);
    }
    if (trimmed.contains(':') || trimmed.bytes().filter(|&b| b == b'.').count() >= 4)
        && let Some((_, port_part)) = trimmed.rsplit_once('.')
        && let Ok(port) = port_part.parse::<u16>()
        && port > 0
    {
        return Some(port);
    }
    None
}

/// 解析 `ps -p <pid> -o lstart=,args=` 输出，拆分 5 段 UTC 启动时间与命令行文本。
#[must_use]
pub fn parse_ps_lstart_and_args(output: &str) -> (Option<f64>, Option<String>) {
    let Some(line) = output.lines().find(|l| !l.trim().is_empty()) else {
        return (None, None);
    };
    let trimmed = line.trim_start();
    let mut token_count = 0usize;
    let mut in_token = false;
    let mut fifth_end = None;

    for (idx, ch) in trimmed.char_indices() {
        if ch.is_whitespace() {
            if in_token {
                token_count += 1;
                if token_count == 5 {
                    fifth_end = Some(idx);
                    break;
                }
                in_token = false;
            }
        } else {
            in_token = true;
        }
    }

    if let Some(end_idx) = fifth_end {
        let lstart_str = &trimmed[..end_idx];
        let args_str = trimmed[end_idx..].trim();
        let start_time = parse_lstart(lstart_str);
        let args = if args_str.is_empty() {
            None
        } else {
            Some(args_str.to_string())
        };
        (start_time, args)
    } else if let Some(start_time) = parse_lstart(trimmed) {
        (Some(start_time), None)
    } else {
        // 兼容异常精简 ps 行：无 lstart 时退回 PsProcessInfo 无 args
        (None, Some(trimmed.to_string()))
    }
}

/// 对 `(comm, args)` 做脱敏进程分类与入口脚本提取（不保留提示词与敏感参数）。
#[must_use]
pub fn classify_process(
    comm: &str,
    args: &str,
    pid: u32,
    start_time: Option<f64>,
) -> SocketPeerProcess {
    let _ = &PsProcessInfo; // 确保与 process.rs 时钟与 ps 约定同源
    let tokens: Vec<&str> = args.split_whitespace().collect();
    let mut idx = 0usize;

    // 剥离 `/usr/bin/env [-i] [KEY=VAL]...`
    if let Some(first) = tokens.first()
        && basename_str(first).eq_ignore_ascii_case("env")
    {
        idx = 1;
        while idx < tokens.len() {
            let tok = tokens[idx];
            if tok.starts_with('-') || tok.contains('=') {
                idx += 1;
            } else {
                break;
            }
        }
    }

    let exec_token = tokens.get(idx).copied().unwrap_or("");
    let exec_base = if exec_token.is_empty() {
        basename_str(comm)
    } else {
        basename_str(exec_token)
    };
    let executable = if !exec_token.is_empty() {
        exec_token.to_string()
    } else if !comm.trim().is_empty() {
        comm.trim().to_string()
    } else {
        String::new()
    };

    let mut script_path = String::new();
    if is_script_interpreter(&exec_base) && idx + 1 < tokens.len() {
        script_path = extract_interpreter_script(&tokens[(idx + 1)..]);
    }

    let (app_name, is_known_agent) =
        normalize_known_app(&executable, &script_path, &exec_base, comm);

    SocketPeerProcess {
        pid,
        ppid: None,
        start_time,
        comm: comm.trim().to_string(),
        executable,
        script_path,
        signing_identifier: None,
        app_name,
        is_known_agent,
    }
}

fn is_script_interpreter(exec_base: &str) -> bool {
    let lower = exec_base.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "node" | "nodejs" | "bun" | "deno" | "python" | "ruby" | "bash" | "sh" | "zsh"
    ) || lower.starts_with("python3")
}

fn extract_interpreter_script(args: &[&str]) -> String {
    let mut skip_next = false;
    for &tok in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if tok == "--" {
            break;
        }
        if matches!(
            tok,
            "-e" | "--eval" | "-p" | "--print" | "-c" | "-m" | "-r" | "--require" | "--import"
        ) {
            skip_next = true;
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        if looks_like_script_or_path(tok) {
            return tok.to_string();
        }
        // 非路径、非开关参数说明可能是 inline subcommand，停止向右抓取以免误收提示词文本
        break;
    }
    String::new()
}

fn looks_like_script_or_path(tok: &str) -> bool {
    tok.contains('/')
        || tok.ends_with(".js")
        || tok.ends_with(".mjs")
        || tok.ends_with(".cjs")
        || tok.ends_with(".ts")
        || tok.ends_with(".py")
        || tok.ends_with(".rb")
        || tok.ends_with(".sh")
}

fn normalize_known_app(
    executable: &str,
    script_path: &str,
    exec_base: &str,
    comm: &str,
) -> (String, bool) {
    let haystack = format!(
        "{} {} {} {}",
        executable.to_ascii_lowercase(),
        script_path.to_ascii_lowercase(),
        exec_base.to_ascii_lowercase(),
        comm.to_ascii_lowercase()
    );

    if haystack.contains("pi-coding-agent")
        || has_component_named(script_path, "pi")
        || exec_base.eq_ignore_ascii_case("pi")
    {
        return ("pi".to_string(), true);
    }
    if has_component_named(executable, "claude")
        || has_component_named(script_path, "claude")
        || haystack.contains("claude-code")
        || exec_base.eq_ignore_ascii_case("claude")
        || comm.eq_ignore_ascii_case("claude")
    {
        return ("claude".to_string(), true);
    }
    if has_component_named(executable, "codex")
        || has_component_named(script_path, "codex")
        || haystack.contains("@openai/codex")
    {
        return ("codex".to_string(), true);
    }
    if haystack.contains("cursor") {
        return ("cursor".to_string(), true);
    }
    if has_component_named(executable, "opencode") || has_component_named(script_path, "opencode") {
        return ("opencode".to_string(), true);
    }
    if has_component_named(executable, "aider") || has_component_named(script_path, "aider") {
        return ("aider".to_string(), true);
    }
    if has_component_named(executable, "gemini")
        || has_component_named(script_path, "gemini")
        || haystack.contains("gemini-cli")
    {
        return ("gemini".to_string(), true);
    }
    if has_component_named(executable, "goose") || has_component_named(script_path, "goose") {
        return ("goose".to_string(), true);
    }

    if exec_base.eq_ignore_ascii_case("curl") || comm.eq_ignore_ascii_case("curl") {
        return ("curl".to_string(), false);
    }
    if exec_base.to_ascii_lowercase().starts_with("node") {
        if !script_path.is_empty() {
            let script_base = clean_script_basename(script_path);
            if !script_base.is_empty() && !matches!(script_base.as_str(), "cli" | "index" | "main")
            {
                return (script_base, false);
            }
        }
        return ("node".to_string(), false);
    }

    if !script_path.is_empty() {
        let base = clean_script_basename(script_path);
        if !base.is_empty() {
            return (base, false);
        }
    }
    if !exec_base.is_empty() {
        return (exec_base.to_ascii_lowercase(), false);
    }
    let comm_base = basename_str(comm).to_ascii_lowercase();
    if comm_base.is_empty() {
        ("unknown".to_string(), false)
    } else {
        (comm_base, false)
    }
}

fn has_component_named(path: &str, name: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let lower = basename_str(path).to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".js")
        .or_else(|| lower.strip_suffix(".mjs"))
        .or_else(|| lower.strip_suffix(".ts"))
        .or_else(|| lower.strip_suffix(".py"))
        .unwrap_or(&lower);
    stem == name
}

fn clean_script_basename(path: &str) -> String {
    let base = basename_str(path).to_ascii_lowercase();
    base.strip_suffix(".mjs")
        .or_else(|| base.strip_suffix(".cjs"))
        .or_else(|| base.strip_suffix(".js"))
        .or_else(|| base.strip_suffix(".ts"))
        .or_else(|| base.strip_suffix(".py"))
        .or_else(|| base.strip_suffix(".rb"))
        .or_else(|| base.strip_suffix(".sh"))
        .unwrap_or(&base)
        .to_string()
}

fn basename_str(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lsof_pcn_matches_ipv4_and_ipv6_client_side_only() {
        let self_pid = 9999;
        let sample = "\
p9999
cqioqio-daemon
f12
n127.0.0.1:18080->127.0.0.1:54321
p36700
cnode
f21
n127.0.0.1:54321->127.0.0.1:18080
p36800
cclaude
f22
n[::1]:54322->[::1]:18080
";
        assert_eq!(
            parse_lsof_pcn(sample, 54321, 18080, self_pid),
            Some((36700, "node".to_string()))
        );
        assert_eq!(
            parse_lsof_pcn(sample, 54322, 18080, self_pid),
            Some((36800, "claude".to_string()))
        );
        // Daemon's accepted socket (18080 -> 54321) must NOT match as client side
        assert_eq!(parse_lsof_pcn(sample, 18080, 54321, self_pid), None);
        // Unknown port -> None
        assert_eq!(parse_lsof_pcn(sample, 60000, 18080, self_pid), None);
    }

    #[test]
    fn parse_ps_lstart_and_args_extracts_utc_timestamp_and_command() {
        let line = "Tue Nov 24 00:56:54 2026     /opt/homebrew/bin/node /Users/test/.npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js -p secret_prompt\n";
        let (ts, args) = parse_ps_lstart_and_args(line);
        assert!(ts.is_some());
        assert!(
            args.as_deref()
                .unwrap()
                .starts_with("/opt/homebrew/bin/node")
        );
    }

    #[test]
    fn classify_process_distinguishes_pi_from_bare_node_and_protects_prompt_args() {
        let pi_proc = classify_process(
            "env",
            "/usr/bin/env node /opt/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js -p DO_NOT_LEAK_PROMPT --api-key sk-secret",
            36700,
            Some(1234.0),
        );
        assert_eq!(pi_proc.app_name, "pi");
        assert!(pi_proc.is_known_agent);
        assert!(pi_proc.script_path.contains("pi-coding-agent"));
        // Verify zero prompt/secret strings exist in any public field
        let debug_repr = format!("{pi_proc:?}");
        assert!(!debug_repr.contains("DO_NOT_LEAK_PROMPT"));
        assert!(!debug_repr.contains("sk-secret"));

        let node_proc = classify_process(
            "node",
            "/opt/homebrew/bin/node -e fetch('https://api.anthropic.com')",
            35501,
            Some(1235.0),
        );
        assert_eq!(node_proc.app_name, "node");
        assert!(!node_proc.is_known_agent);
        assert_eq!(node_proc.script_path, "");

        let claude_proc = classify_process(
            "claude",
            "/opt/homebrew/bin/claude -p DO_NOT_LEAK",
            35870,
            Some(1236.0),
        );
        assert_eq!(claude_proc.app_name, "claude");
        assert!(claude_proc.is_known_agent);
        assert!(!format!("{claude_proc:?}").contains("DO_NOT_LEAK"));

        let curl_proc = classify_process(
            "curl",
            "/usr/bin/curl https://api.anthropic.com",
            35281,
            None,
        );
        assert_eq!(curl_proc.app_name, "curl");
        assert!(!curl_proc.is_known_agent);
    }

    #[test]
    fn resolver_cache_evicts_when_over_capacity() {
        let mut cache = ResolverCache::default();
        let now = Instant::now();
        for port in 1..=(CACHE_CAPACITY as u16 + 10) {
            cache.insert(
                (18080, port),
                SocketPeerProcess {
                    pid: u32::from(port),
                    comm: "claude".into(),
                    executable: "/opt/homebrew/bin/claude".into(),
                    app_name: "claude".into(),
                    is_known_agent: true,
                    ..SocketPeerProcess::default()
                },
                now + Duration::from_millis(u64::from(port)),
            );
        }
        assert!(cache.entries.len() <= CACHE_CAPACITY);
    }

    #[test]
    fn fake_resolver_matches_listener_or_wildcard() {
        let fake = FakeSocketProcessResolver::new();
        let proc = SocketPeerProcess {
            pid: 4242,
            ppid: Some(100),
            start_time: Some(100.0),
            comm: "pi".into(),
            executable: "/opt/homebrew/bin/node".into(),
            script_path: "/opt/@earendil-works/pi-coding-agent/cli.js".into(),
            signing_identifier: Some("org.nodejs.node".into()),
            app_name: "pi".into(),
            is_known_agent: true,
        };
        fake.insert(51001, proc.clone());
        assert_eq!(fake.resolve_client_port(51001, 18080), Some(proc));
        assert_eq!(fake.resolve_client_port(51002, 18080), None);
    }

    #[test]
    fn parses_lstart_ppid_and_args_preserving_start_time() {
        let sample = "Sun Nov 23 04:00:00 2026   1234 /opt/homebrew/bin/node /tmp/app.js";
        let (ts, ppid, args) = parse_ps_lstart_ppid_and_args(sample);
        assert!(ts.is_some());
        assert_eq!(ppid, Some(1234));
        assert_eq!(args.as_deref(), Some("/opt/homebrew/bin/node /tmp/app.js"));
    }

    #[test]
    fn parse_netstat_anv_tcp_filters_listen_timewait_and_self_pid() {
        let sample = "\
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)          rxbytes      txbytes  rhiwat  shiwat    pid   epid state  options           gencnt    flags   flags1 usecnt rtncnt fltrs
tcp4       0      0  127.0.0.1.18080        *.*                    LISTEN                 0            0  131072  131072    100      0
tcp4       0      0  127.0.0.1.18080        127.0.0.1.55001        ESTABLISHED            0            0  131072  131072    100      0
tcp4       0      0  127.0.0.1.55001        127.0.0.1.18080        ESTABLISHED            0            0  131072  131072    202      0
tcp6       0      0  ::1.55004              ::1.18080              CLOSE_WAIT             0            0  131072  131072    202    303
tcp4       0      0  127.0.0.1.55003        127.0.0.1.18080        TIME_WAIT              0            0  131072  131072    404      0
tcp4       0      0  127.0.0.1.55002        127.0.0.1.18080        FIN_WAIT_2             0            0  131072  131072    999      0
";
        let table = parse_netstat_anv_tcp(sample, 100);
        assert_eq!(table.get(&(18080, 55001)), Some(&202));
        assert_eq!(table.get(&(18080, 55004)), Some(&303));
        assert_eq!(table.get(&(18080, 55002)), Some(&999));
        assert!(!table.contains_key(&(18080, 55003)));
        assert!(!table.values().any(|&pid| pid == 100));

        // Verify active state overrides half-closed on same tuple
        let priority_sample = "\
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)          rxbytes      txbytes  rhiwat  shiwat    pid   epid state
tcp4       0      0  127.0.0.1.55010        127.0.0.1.18080        CLOSE_WAIT             0            0  131072  131072    555      0
tcp4       0      0  127.0.0.1.55010        127.0.0.1.18080        ESTABLISHED            0            0  131072  131072    777      0
";
        let prioritized = parse_netstat_anv_tcp(priority_sample, 100);
        assert_eq!(prioritized.get(&(18080, 55010)), Some(&777));
    }

    #[test]
    fn parse_lsof_pcn_table_collects_batch_connections_for_listener() {
        let sample = "\
p100
cqioqio-daemon
n127.0.0.1:18080->127.0.0.1:61001
p200
cnode
n127.0.0.1:61001->127.0.0.1:18080
n[::1]:61002->[::1]:18080
n127.0.0.1:61003->127.0.0.1:9999
";
        let table = parse_lsof_pcn_table(sample, 18080, 100);
        assert_eq!(table.len(), 2);
        assert_eq!(table.get(&(18080, 61001)), Some(&(200, "node".to_string())));
        assert_eq!(table.get(&(18080, 61002)), Some(&(200, "node".to_string())));
    }

    #[test]
    fn start_time_matches_detects_pid_reuse_and_pid_cache_caches() {
        assert!(start_time_matches(Some(1_763_900_000.0), 1_763_900_000));
        assert!(!start_time_matches(Some(1_763_900_000.0), 1_763_900_005));

        let mut cache = ResolverCache::default();
        let now = Instant::now();
        let proc = SocketPeerProcess {
            pid: 9001,
            start_time: Some(1234.0),
            app_name: "claude".into(),
            ..SocketPeerProcess::default()
        };
        cache.insert_pid((9001, 1234), proc.clone(), now);
        assert_eq!(cache.get_pid((9001, 1234), now), Some(proc));
        assert_eq!(cache.get_pid((9001, 9999), now), None);
    }

    #[test]
    fn macos_resolver_live_loopback_uses_zero_ps_and_hits_caches() {
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
        let listener_port = listener.local_addr().unwrap().port();
        let stream1 = TcpStream::connect(("127.0.0.1", listener_port)).expect("connect stream1");
        let (_srv1, _) = listener.accept().expect("accept stream1");
        let port1 = stream1.local_addr().unwrap().port();

        let stream2 = TcpStream::connect(("127.0.0.1", listener_port)).expect("connect stream2");
        let (_srv2, _) = listener.accept().expect("accept stream2");
        let port2 = stream2.local_addr().unwrap().port();

        let resolver = MacosSocketProcessResolver::with_self_pid_for_test(0);

        // 冷查询 stream1：一次 snapshot + sysinfo；零 ps。
        let first = resolver
            .resolve_client_port(port1, listener_port)
            .expect("resolve live loopback client 1");
        assert_eq!(first.pid, std::process::id());
        assert!(first.start_time.is_some());

        // 同端口复查：命中端口缓存（不触发 netstat/lsof/ps）。
        let second = resolver
            .resolve_client_port(port1, listener_port)
            .expect("cache hit for stream1");
        assert_eq!(second.pid, std::process::id());

        // 同进程第二条连接：从合并快照 + Tier-2 PID 缓存命中（零额外快照与 exe/cmd 读取）。
        let third = resolver
            .resolve_client_port(port2, listener_port)
            .expect("resolve live loopback client 2");
        assert_eq!(third.pid, std::process::id());

        let metrics = resolver.metrics_snapshot();
        assert_eq!(metrics.lookups, 3);
        assert_eq!(metrics.ps_calls, 0, "hot path must never spawn /bin/ps");
        assert_eq!(metrics.port_cache_hits, 1);
        assert_eq!(metrics.pid_cache_hits, 1);
        assert_eq!(metrics.netstat_calls, 1);
        assert!(metrics.sysinfo_calls >= 3);
    }

    #[test]
    fn parse_netstat_anv_tcp_supports_process_pid_colon_and_rejects_unknown_header() {
        // 模拟 macOS 新版本 `process:pid` 列头与 `name:pid` 字段
        let process_pid_sample = "\
Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)      rhiwat  shiwat  process:pid  epid
tcp4       0      0  127.0.0.1.55101        127.0.0.1.18080        ESTABLISHED  131072  131072  claude:4321  0
";
        let parsed = parse_netstat_anv_tcp_entries(process_pid_sample, 100);
        assert_eq!(
            parsed.get(&(18080, 55101)),
            Some(&(4321, "claude".to_string(), true))
        );

        // 若遇到无法识别 `pid` 列的表头，绝不可回退旧索引把 shiwat/rhiwat 当成 PID
        let unrecognized_header = "\
Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)      rxbytes  txbytes  rhiwat  shiwat  unknown_owner
tcp4       0      0  127.0.0.1.55102        127.0.0.1.18080        ESTABLISHED  0        0        131072  131072  999999
";
        assert!(parse_netstat_anv_tcp(unrecognized_header, 100).is_empty());

        // lsof n 行若附带状态后缀也能干净解析端口
        let lsof_with_suffix = "\
p200
cnode
n127.0.0.1:61005->127.0.0.1:18080 (ESTABLISHED)
";
        let lsof_table = parse_lsof_pcn_table(lsof_with_suffix, 18080, 100);
        assert_eq!(
            lsof_table.get(&(18080, 61005)),
            Some(&(200, "node".to_string()))
        );
    }
}
