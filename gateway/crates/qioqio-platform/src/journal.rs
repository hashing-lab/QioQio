//! Recovery Journal v2：事务的唯一持久化事实源。
//!
//! schema 基准：stage-9-rust-migration-plan.md §5.3.1；兼容读 Python 归档
//! v1（`archive/python-legacy/router/recovery.py:98-133`：`ownerPid`/
//! `ownerStartedAt`/`expectedPort`/…，version=1）。
//!
//! 保证：
//! - 原子写：同目录 tmp（0600）→ write → fsync → rename → 目录 fsync
//!   （`archive/python-legacy/router/config.py:95-112` 语义）；
//! - 恢复只从持久化 journal 读取，不依赖内存；
//! - generation CAS：所有更新带 `expected_generation`，杜绝
//!   owner / watchdog / CLI（launchd restart）并发丢更新；
//! - 文件锁：`<journal>.lock` flock（[`JournalLock`]）；
//! - heartbeat：owner 每 2s 续期；`owner_alive = pid + start time + 心跳新鲜`；
//! - watchdog lease：CAS 获取 / 续约 / TTL 过期（§5.3.4）。

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::clock::Clock;
use crate::error::{PlatformError, Result};
use crate::fingerprint::AppliedFingerprint;
use crate::model::ProxySnapshot;
use crate::process::ProcessInfo;
use qioqio_contract::ports::BIND_HOST;

/// journal schema 版本（v2；v1 由 [`JournalPayload::from_value`] 升级读入）。
///
/// 前向兼容：更高版本的 journal 由 [`JournalPayload::from_value`] 保形读入
/// （`version` 与未知字段原样保留在内存/磁盘上，见
/// [`JournalPayload::extra`]），只有语义未知的 `phase` 才显式拒绝；本常量
/// 只表示「本代码理解的 schema 版本」，不再作为读入时的强制改写目标。
pub const JOURNAL_VERSION: u64 = 2;
/// v1 journal（Python 归档）的版本号。
pub const LEGACY_JOURNAL_VERSION: u64 = 1;

/// phase 词表（recovery.py:44-52；plan §5.3.1）。
pub const PHASES: [&str; 7] = [
    "prepared",
    "applied",
    "active",
    "stopping",
    "restored",
    "external_change",
    "failed",
];

/// 终态 phase：恢复程序不应再动作。
pub const TERMINAL_PHASES: [&str; 2] = ["restored", "external_change"];

/// start time 比对容差（recovery.py:162）。
pub const START_TIME_TOLERANCE_SECS: f64 = 2.0;
/// owner 心跳新鲜窗口（§5.3.4：`heartbeat < 10s`）。
pub const HEARTBEAT_FRESH_SECS: f64 = 10.0;
/// watchdog 租约默认 TTL（§5.3.4：每 2s 续约，TTL 8s）。
pub const WATCHDOG_LEASE_TTL_SECS: f64 = 8.0;

/// owner 进程身份（pid + start time 双核对）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OwnerInfo {
    pub pid: u32,
    /// epoch 秒；未知为 `None`（宁可不匹配，不误判）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<f64>,
}

/// watchdog 租约。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogLease {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<f64>,
    /// 获取租约时的 generation。
    #[serde(default)]
    pub generation: u64,
    /// 最近一次续约时间。
    #[serde(default)]
    pub renewed_at: f64,
}

/// 事务期望的系统代理状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedProxy {
    /// 恒为 `127.0.0.1`（`qioqio_contract::ports::BIND_HOST` 语义）。
    #[serde(default)]
    pub host: String,
    /// frontend 端口（apply 写入的 HTTP/HTTPS 端口）。
    #[serde(default)]
    pub http_port: u16,
    /// SOCKS 接管端口；未接管时缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks_port: Option<u16>,
}

/// journal 记录的子进程（watchdog 重启 / 崩溃清理用）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildRecord {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<f64>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub owned: bool,
}

/// 回滚报告（部分失败 / 恢复失败时写入 journal）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackReport {
    /// 已回滚的服务（按回滚顺序）。
    #[serde(default)]
    pub restored_services: Vec<String>,
    /// 回滚中的错误（含服务名），逐条记录、跨服务继续。
    #[serde(default)]
    pub errors: Vec<String>,
    /// 回滚是否完整（errors 为空才算）。
    #[serde(default)]
    pub complete: bool,
}

/// journal v2 payload。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct JournalPayload {
    /// schema 版本；读入 v1 时升级为 2 并记录 `legacyUpgradedAt`；读入更高
    /// 版本时原样保留磁盘版本号（保形回写，不降级——见 [`Self::extra`]）。
    pub version: u64,
    /// 每次 takeover +1；更新需 `expected_generation`。
    pub generation: u64,
    /// [`PHASES`] 之一。
    pub phase: String,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub updated_at: f64,
    /// owner 心跳；v1 payload 缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_at: Option<f64>,
    #[serde(default)]
    pub owner: OwnerInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<WatchdogLease>,
    #[serde(default)]
    pub expected: ExpectedProxy,
    #[serde(default)]
    pub selected_services: Vec<String>,
    /// 正在写的服务（崩溃恢复关键：可能未进入 applied_services）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applying_service: Option<String>,
    /// 已完整写完的服务。
    #[serde(default)]
    pub applied_services: Vec<String>,
    #[serde(default)]
    pub snapshot: ProxySnapshot,
    /// apply 成功后的状态指纹；v1 payload 缺席（走保守恢复分支）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_fingerprint: Option<AppliedFingerprint>,
    /// daemon state 文件路径（v2 新增；仅为审计与 watchdog 传参）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_file: Option<String>,
    #[serde(default)]
    pub children: BTreeMap<String, ChildRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackReport>,
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub socks_taken_over: bool,
    #[serde(default)]
    pub socks_port: u16,
    /// 诊断注记（元数据；绝不写敏感信息）。
    #[serde(default)]
    pub notes: Vec<String>,
    /// v1 升级时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_upgraded_at: Option<f64>,
    /// 未来版本（`version > JOURNAL_VERSION`）journal 的未知字段兜底：
    /// 读入时原样收进本表、CAS 写回时原样落盘（保形回写，绝不静默丢弃）。
    /// 当前版本（== 2）的 journal 本表恒为空；`begin()` 写全新 v2 payload
    /// 时也恒为空（替换旧文档是显式语义）。容器级 `#[serde(default)]` 保证
    /// 缺席时为空表，空表序列化不产生任何键。
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl JournalPayload {
    /// 是否处于终态（已恢复、已让出外部修改，或失败且已完整回滚无残留）。
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        TERMINAL_PHASES.contains(&self.phase.as_str()) || self.is_cleanly_rolled_back_failure()
    }

    /// 是否是「接管失败且已完整回滚无任何残留」的可安全开启新事务的失败态。
    #[must_use]
    pub fn is_cleanly_rolled_back_failure(&self) -> bool {
        self.phase == "failed"
            && self.applying_service.is_none()
            && self.rollback.as_ref().is_some_and(|report| report.complete)
    }

    /// 是否存在「可能已写过系统」的痕迹（applying/applied 任一非空）。
    #[must_use]
    pub fn has_writes(&self) -> bool {
        self.applying_service.is_some() || !self.applied_services.is_empty()
    }

    /// 期望的 SOCKS 端口（`socks_taken_over` 时才有意义）。
    #[must_use]
    pub fn expected_socks_port(&self) -> Option<u16> {
        if self.socks_taken_over {
            Some(if self.socks_port > 0 {
                self.socks_port
            } else {
                self.expected.socks_port.unwrap_or(0)
            })
        } else {
            None
        }
    }

    /// 从 JSON 读入；v1（Python 归档）就地升级为 v2。
    ///
    /// 前向兼容（保形读入）：`version > JOURNAL_VERSION` 的更高版本 journal
    /// 不再被降级改写——已知字段照常反序列化、未知字段进 [`Self::extra`]，
    /// 内存中的 `version` 保留磁盘版本号；后续 CAS 写（[`RecoveryJournal::update`]
    /// / heartbeat / lease）会把版本号与未知字段原样落盘，信息零丢失。仅当
    /// `phase` 不在 [`PHASES`] 词表（语义真正未知，无法判定恢复动作）时显式
    /// 返回 [`PlatformError::InvalidPayload`]，走既有 fail-safe 路径（恢复
    /// 程序不动作、不覆盖现场）。`== JOURNAL_VERSION` 与 v1 升级路径行为不变。
    ///
    /// v1 升级映射（plan §5.3.6）：
    /// - `owner = {pid: ownerPid, startTime: ownerStartedAt}`；generation=0；
    /// - `expected = {host: listenHost || 127.0.0.1, httpPort: expectedPort,
    ///   socksPort: socksTakenOver ? socksPort : 缺席}`；
    /// - `applied_services`：phase ∈ {applied, active} → selectedServices；
    ///   prepared 阶段无法知道写到哪一步，交给保守恢复分支（has_writes=false，
    ///   由 `is_ours` 判定）；
    /// - `applied_fingerprint` 缺失：不允许走普通 CAS。
    ///
    /// # Errors
    /// 顶层不是 object、未来版本且 phase 不在词表、v1 缺 owner/expectedPort
    /// 时返回 [`PlatformError::InvalidPayload`]。
    pub fn from_value(value: &serde_json::Value, now: f64) -> Result<Self> {
        let obj = value.as_object().ok_or_else(|| {
            PlatformError::InvalidPayload("journal top level must be an object".into())
        })?;
        let version = obj
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(LEGACY_JOURNAL_VERSION);
        if version >= JOURNAL_VERSION {
            // 仅未来版本的 phase 语义未知才拒绝；当前版本（== 2）与既有
            // 行为一致：词表校验只发生在 v1 升级分支。
            let phase = string_of_field(obj, "phase");
            if version > JOURNAL_VERSION && !PHASES.contains(&phase.as_str()) {
                return Err(PlatformError::InvalidPayload(format!(
                    "unknown phase {phase:?} in v{version} journal"
                )));
            }
            // version 原样保留（未来版本不降级为 2）；未知字段进 extra。
            let payload: Self = serde_json::from_value(value.clone())?;
            return Ok(payload);
        }
        // -- v1 升级 ------------------------------------------------------
        let phase = string_of_field(obj, "phase");
        if !PHASES.contains(&phase.as_str()) {
            return Err(PlatformError::InvalidPayload(format!(
                "unknown phase {phase:?}"
            )));
        }
        let owner_pid = obj
            .get("ownerPid")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| PlatformError::InvalidPayload("v1 journal missing ownerPid".into()))?;
        let expected_port = obj
            .get("expectedPort")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                PlatformError::InvalidPayload("v1 journal missing expectedPort".into())
            })?;
        let snapshot = obj
            .get("snapshot")
            .map(ProxySnapshot::from_scproxy_json)
            .transpose()?
            .unwrap_or_default();
        let socks_taken_over = obj
            .get("socksTakenOver")
            .is_some_and(|value| crate::model::boolish(Some(value)));
        let socks_port = obj
            .get("socksPort")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let selected = obj
            .get("selectedServices")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|value| crate::model::string_of(Some(value)))
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let applied_services = match phase.as_str() {
            // applied/active：按全部可能已写处理（保守）。
            "applied" | "active" => selected.clone(),
            _ => Vec::new(),
        };
        Ok(Self {
            version: JOURNAL_VERSION,
            generation: 0,
            phase,
            created_at: float_field(obj, "createdAt"),
            updated_at: float_field(obj, "updatedAt"),
            heartbeat_at: None,
            owner: OwnerInfo {
                pid: u32::try_from(owner_pid)
                    .map_err(|_| PlatformError::InvalidPayload("ownerPid out of range".into()))?,
                start_time: float_field_opt(obj, "ownerStartedAt"),
            },
            watchdog: None,
            expected: ExpectedProxy {
                host: {
                    let host = string_of_field(obj, "listenHost");
                    if host.is_empty() {
                        BIND_HOST.to_string()
                    } else {
                        host
                    }
                },
                http_port: u16::try_from(expected_port).map_err(|_| {
                    PlatformError::InvalidPayload("expectedPort out of range".into())
                })?,
                socks_port: socks_taken_over.then(|| u16::try_from(socks_port).unwrap_or(0)),
            },
            selected_services: selected,
            applying_service: None,
            applied_services,
            snapshot,
            applied_fingerprint: None,
            state_file: None,
            children: BTreeMap::new(),
            rollback: None,
            upstream: string_of_field(obj, "upstream"),
            socks_taken_over,
            socks_port: u16::try_from(socks_port).unwrap_or(0),
            notes: Vec::new(),
            legacy_upgraded_at: Some(now),
            extra: BTreeMap::new(),
        })
    }
}

// -- 小工具：宽松字段读取 ---------------------------------------------------

fn string_of_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    crate::model::string_of(obj.get(key))
}

fn float_field(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> f64 {
    obj.get(key)
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0)
}

fn float_field_opt(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<f64> {
    obj.get(key).and_then(serde_json::Value::as_f64)
}

/// 原子私有写：tmp（0600，同目录）→ fsync → rename → 目录 fsync。
///
/// `archive/python-legacy/router/config.py:95-112` 的 Rust 对应实现。
///
/// # Errors
/// 目录创建 / 写入 / rename 失败时返回 [`PlatformError::Io`]。
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = parent.join(format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "journal".into()),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // rename 前再校验一次权限（防御 umask 意外）。
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, path)?;
        // 目录 fsync：rename 后元数据落盘（崩溃后目录项可见）。
        let dir = File::open(parent)?;
        dir.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

/// journal 文件锁：持有期间其他 owner/watchdog/CLI 不能打开事务。
pub struct JournalLock {
    file: File,
    path: PathBuf,
}

impl std::fmt::Debug for JournalLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JournalLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl JournalLock {
    /// 尝试获取（非阻塞 flock）。已被持有时返回 [`PlatformError::LockHeld`]。
    ///
    /// # Errors
    /// 文件创建/锁定失败时返回 [`PlatformError::Io`] / [`PlatformError::LockHeld`]。
    pub fn acquire(journal_path: &Path) -> Result<Self> {
        if let Some(parent) = journal_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock_path = lock_path_for(journal_path);
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).read(true).truncate(false);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts.open(&lock_path)?;
        #[cfg(unix)]
        {
            let mode = file.metadata()?.permissions().mode() & 0o777;
            if mode != 0o600 {
                let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
            }
        }
        // 非阻塞 flock：被持有时立刻报 LockHeld（绝不阻塞等待——
        // 同进程第二把锁也会阻塞，必须 try_）。
        file.try_lock_exclusive().map_err(|err| {
            if err.kind() == std::io::ErrorKind::WouldBlock {
                let detail = match read_lock_holder_pid(&lock_path) {
                    Some(pid) if pid == std::process::id() => {
                        format!(
                            "{} (held by current process pid {pid})",
                            lock_path.display()
                        )
                    }
                    Some(pid) => format!("{} (holder pid {pid})", lock_path.display()),
                    None => lock_path.display().to_string(),
                };
                PlatformError::LockHeld(detail)
            } else {
                PlatformError::Io(err)
            }
        })?;
        {
            use std::io::{Seek, SeekFrom};
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            writeln!(file, "pid {}", std::process::id())?;
            file.flush()?;
        }
        Ok(Self {
            file,
            path: lock_path,
        })
    }
}

fn read_lock_holder_pid(lock_path: &Path) -> Option<u32> {
    let text = fs::read_to_string(lock_path).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("pid ")
            && let Ok(pid) = rest.trim().parse::<u32>()
        {
            return Some(pid);
        }
    }
    None
}

impl Drop for JournalLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        // 锁文件保留在盘上（flock 语义不要求删除；删除会引入竞态窗口）。
        let _ = &self.path;
    }
}

fn lock_path_for(journal_path: &Path) -> PathBuf {
    let mut name = journal_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "recovery.json".to_string());
    name.push_str(".lock");
    journal_path.with_file_name(name)
}

/// stale 判定结果。
#[derive(Debug, Clone, PartialEq)]
pub enum StaleReason {
    NoJournal,
    TerminalPhase(String),
    OwnerDead,
    /// PID 存活但 start time 不匹配（PID 被复用）。
    PidReused,
    /// 心跳过期（owner 可能挂起；watchdog 按 TTL 接管）。
    HeartbeatStale,
    OwnerAlive,
}

/// `RecoveryJournal::begin` 的参数（避免长参数列表）。
#[derive(Debug, Clone, Default)]
pub struct JournalBegin {
    pub expected: ExpectedProxy,
    pub selected_services: Vec<String>,
    pub snapshot: ProxySnapshot,
    pub owner: OwnerInfo,
    pub upstream: String,
    pub socks_taken_over: bool,
    pub children: BTreeMap<String, ChildRecord>,
    pub state_file: Option<String>,
    pub now: f64,
}

/// Recovery journal 句柄：读 / 原子写 / generation CAS / heartbeat / lease。
#[derive(Debug, Clone)]
pub struct RecoveryJournal {
    path: PathBuf,
}

impl RecoveryJournal {
    /// 指向 `<runtime>/state/recovery.json` 类路径。
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// journal 路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读入 journal；文件不存在 → `Ok(None)`；损坏 → `Err(JournalCorrupt)`。
    ///
    /// # Errors
    /// 非 ENOENT 的 IO 错误、JSON 解析失败、payload 形状非法。
    pub fn load(&self, now: f64) -> Result<Option<JournalPayload>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(PlatformError::Io(err)),
        };
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|err| PlatformError::JournalCorrupt {
                path: self.path.display().to_string(),
                detail: err.to_string(),
            })?;
        let payload = JournalPayload::from_value(&value, now)?;
        Ok(Some(payload))
    }

    /// 原子写（0600 + fsync + 目录 fsync）。
    ///
    /// # Errors
    /// 序列化或写盘失败。
    pub fn write(&self, payload: &JournalPayload) -> Result<()> {
        let mut bytes = serde_json::to_vec_pretty(payload)?;
        bytes.push(b'\n');
        atomic_write_private(&self.path, &bytes)
    }

    /// generation CAS 更新：读 → 校验 generation → 变更 → 原子写。
    ///
    /// # Errors
    /// journal 缺失（[`PlatformError::Journal`]）、generation 不匹配
    /// （[`PlatformError::GenerationMismatch`]）、写盘失败。
    pub fn update<F>(&self, expected_generation: u64, now: f64, mutate: F) -> Result<JournalPayload>
    where
        F: FnOnce(&mut JournalPayload),
    {
        let mut payload = self
            .load(now)?
            .ok_or_else(|| PlatformError::Journal("journal missing".into()))?;
        if payload.generation != expected_generation {
            return Err(PlatformError::GenerationMismatch {
                expected: expected_generation,
                current: payload.generation,
            });
        }
        mutate(&mut payload);
        payload.updated_at = now;
        self.write(&payload)?;
        Ok(payload)
    }

    /// 写入全新事务（generation + 1，phase=prepared）。
    ///
    /// 整表替换语义：无论旧 journal 是什么版本/终态，落盘的都是本代码理解
    /// 的全新 v2 payload（`extra` 为空）——旧文档的未知字段不带入。仅继承
    /// `generation + 1`。
    ///
    /// # Errors
    /// 读盘 / 写盘失败。
    pub fn begin(&self, request: JournalBegin) -> Result<JournalPayload> {
        let now = request.now;
        let previous = self.load(now)?;
        let generation = previous.map_or(0, |payload| payload.generation) + 1;
        let JournalBegin {
            expected,
            selected_services,
            snapshot,
            owner,
            upstream,
            socks_taken_over,
            children,
            state_file,
            ..
        } = request;
        let socks_port = if socks_taken_over {
            expected.socks_port.unwrap_or(0)
        } else {
            0
        };
        let payload = JournalPayload {
            version: JOURNAL_VERSION,
            generation,
            phase: "prepared".to_string(),
            created_at: now,
            updated_at: now,
            heartbeat_at: Some(now),
            owner,
            watchdog: None,
            expected,
            selected_services,
            applying_service: None,
            applied_services: Vec::new(),
            snapshot,
            applied_fingerprint: None,
            state_file,
            children,
            rollback: None,
            upstream,
            socks_taken_over,
            socks_port,
            notes: Vec::new(),
            legacy_upgraded_at: None,
            // 全新事务按本代码理解的 schema（v2）整表替换旧文档：未知字段
            // 不带入（替换是显式语义，见 begin 文档与 KNOWN-LIMITATIONS）。
            extra: BTreeMap::new(),
        };
        self.write(&payload)?;
        Ok(payload)
    }

    /// 删除 journal 文件（正常收尾可选；终态保留供审计）。
    ///
    /// # Errors
    /// 非 ENOENT 的删除失败。
    pub fn clear(&self) -> Result<bool> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(PlatformError::Io(err)),
        }
    }

    /// stale 判定（recovery.py `is_stale` + plan §5.3.4 heartbeat）。
    ///
    /// journal 损坏时按「owner 已死」处理：恢复路径会随后显式报出损坏错误
    /// （fail-safe——绝不把未知状态当作「一切正常」）。
    #[must_use]
    pub fn staleness(&self, clock: &dyn Clock, process: &dyn ProcessInfo) -> StaleReason {
        let payload = match self.load(clock.now()) {
            Ok(Some(payload)) => payload,
            Ok(None) => return StaleReason::NoJournal,
            Err(_) => return StaleReason::OwnerDead,
        };
        if payload.is_terminal() {
            return StaleReason::TerminalPhase(payload.phase.clone());
        }
        if !process.is_alive(payload.owner.pid) {
            return StaleReason::OwnerDead;
        }
        if !process.matches_start_time(payload.owner.pid, payload.owner.start_time) {
            return StaleReason::PidReused;
        }
        if let Some(heartbeat) = payload.heartbeat_at
            && clock.now() - heartbeat > HEARTBEAT_FRESH_SECS
        {
            return StaleReason::HeartbeatStale;
        }
        StaleReason::OwnerAlive
    }

    /// `owner_alive`（§5.3.4：pid + start time + 心跳新鲜三者同时成立）。
    #[must_use]
    pub fn owner_alive(&self, clock: &dyn Clock, process: &dyn ProcessInfo) -> bool {
        matches!(self.staleness(clock, process), StaleReason::OwnerAlive)
    }

    /// owner 心跳（supervisor 维护任务每 2s 调用）。
    ///
    /// # Errors
    /// journal 缺失或写盘失败。
    pub fn heartbeat(&self, expected_generation: u64, now: f64) -> Result<()> {
        self.update(expected_generation, now, |payload| {
            payload.heartbeat_at = Some(now);
        })?;
        Ok(())
    }

    /// 仅当 journal 仍处于非终态且 generation 匹配时更新心跳（终态/过期返回 `Ok(false)`）。
    ///
    /// # Errors
    /// journal 损坏或读写失败。
    pub fn heartbeat_active(&self, expected_generation: u64, now: f64) -> Result<bool> {
        let Some(mut payload) = self.load(now)? else {
            return Ok(false);
        };
        if payload.generation != expected_generation || payload.is_terminal() {
            return Ok(false);
        }
        payload.heartbeat_at = Some(now);
        payload.updated_at = now;
        self.write(&payload)?;
        Ok(true)
    }

    /// CAS 获取 watchdog 租约：仅当无租约、租约过期或同一 generation 的
    /// 旧 watchdog 已死（§5.3.4）。
    ///
    /// 并发丢失（generation 被其他写者推进）返回 `Ok(false)`，不报错。
    ///
    /// # Errors
    /// journal 缺失或读写失败。
    pub fn acquire_watchdog_lease(
        &self,
        pid: u32,
        start_time: Option<f64>,
        expected_generation: u64,
        ttl: f64,
        clock: &dyn Clock,
        process: &dyn ProcessInfo,
    ) -> Result<bool> {
        let now = clock.now();
        let Some(existing) = self.load(now)? else {
            return Err(PlatformError::Journal("journal missing".into()));
        };
        if existing.generation != expected_generation {
            return Ok(false);
        }
        let lease_ok = existing.watchdog.as_ref().is_none_or(|lease| {
            lease.generation != existing.generation
                || now - lease.renewed_at > ttl
                || !process.is_alive(lease.pid)
                || !process.matches_start_time(lease.pid, lease.start_time)
        });
        if !lease_ok {
            return Ok(false);
        }
        let lease = WatchdogLease {
            pid,
            start_time,
            generation: expected_generation,
            renewed_at: now,
        };
        match self.update(expected_generation, now, |payload| {
            payload.watchdog = Some(lease);
        }) {
            Ok(_) => Ok(true),
            Err(PlatformError::GenerationMismatch { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 续约：仅持有者本人可续（pid + start time 匹配）。
    ///
    /// # Errors
    /// journal 缺失或读写失败。
    pub fn renew_watchdog_lease(
        &self,
        pid: u32,
        expected_generation: u64,
        clock: &dyn Clock,
        process: &dyn ProcessInfo,
    ) -> Result<bool> {
        let now = clock.now();
        let Some(existing) = self.load(now)? else {
            return Err(PlatformError::Journal("journal missing".into()));
        };
        let is_holder = existing.watchdog.as_ref().is_some_and(|lease| {
            lease.pid == pid && process.matches_start_time(pid, lease.start_time)
        });
        if !is_holder || existing.generation != expected_generation {
            return Ok(false);
        }
        match self.update(expected_generation, now, |payload| {
            if let Some(lease) = payload.watchdog.as_mut() {
                lease.renewed_at = now;
            }
        }) {
            Ok(_) => Ok(true),
            Err(PlatformError::GenerationMismatch { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 释放 watchdog 租约（持有者退出时）。
    ///
    /// # Errors
    /// journal 缺失或读写失败。
    pub fn release_watchdog_lease(
        &self,
        pid: u32,
        expected_generation: u64,
        clock: &dyn Clock,
    ) -> Result<bool> {
        let now = clock.now();
        let Some(existing) = self.load(now)? else {
            return Err(PlatformError::Journal("journal missing".into()));
        };
        if existing
            .watchdog
            .as_ref()
            .is_none_or(|lease| lease.pid != pid)
            || existing.generation != expected_generation
        {
            return Ok(false);
        }
        match self.update(expected_generation, now, |payload| {
            payload.watchdog = None;
        }) {
            Ok(_) => Ok(true),
            Err(PlatformError::GenerationMismatch { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{FakeClock, SystemClock};
    use crate::process::{FakeProcessInfo, PsProcessInfo};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-platform-journal-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_payload(now: f64) -> JournalPayload {
        JournalPayload {
            version: JOURNAL_VERSION,
            generation: 1,
            phase: "prepared".into(),
            created_at: now,
            updated_at: now,
            heartbeat_at: Some(now),
            owner: OwnerInfo {
                pid: 1000,
                start_time: Some(now - 5.0),
            },
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18_080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..JournalPayload::default()
        }
    }

    #[test]
    fn atomic_write_is_private_and_fsynced_shape() {
        let dir = temp_dir("atomic");
        let path = dir.join("nested").join("recovery.json");
        atomic_write_private(&path, b"{\"version\":2}\n").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "journal must be 0600, got {mode:o}");
        // 不留 tmp 残留。
        let leftovers: Vec<String> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "tmp leftovers: {leftovers:?}");
        // 同名重写覆盖旧内容。
        atomic_write_private(&path, b"{\"version\":2,\"phase\":\"applied\"}\n").unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("applied"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn write_and_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        assert!(journal.load(0.0).unwrap().is_none());
        journal.write(&sample_payload(100.0)).unwrap();
        let loaded = journal.load(100.0).unwrap().unwrap();
        assert_eq!(loaded.phase, "prepared");
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.owner.pid, 1000);
        assert_eq!(loaded.expected.http_port, 18_080);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_journal_is_reported_not_ignored() {
        let dir = temp_dir("corrupt");
        let path = dir.join("recovery.json");
        fs::write(&path, b"{ not json").unwrap();
        let journal = RecoveryJournal::new(path);
        let err = journal.load(0.0).unwrap_err();
        assert!(matches!(err, PlatformError::JournalCorrupt { .. }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn generation_cas_rejects_stale_writer() {
        let dir = temp_dir("cas");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        journal.write(&sample_payload(10.0)).unwrap();
        // generation=1 写入方成功，并推进 generation（模拟新实例 begin）。
        journal
            .update(1, 11.0, |payload| {
                payload.phase = "applied".into();
                payload.generation = 2;
            })
            .unwrap();
        // 过期 writer（还以为 generation=1）被拒绝。
        let err = journal
            .update(1, 12.0, |payload| payload.phase = "active".into())
            .unwrap_err();
        assert!(matches!(err, PlatformError::GenerationMismatch { .. }));
        assert_eq!(journal.load(0.0).unwrap().unwrap().phase, "applied");
        assert_eq!(journal.load(0.0).unwrap().unwrap().generation, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn begin_increments_generation() {
        let dir = temp_dir("begin");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        let owner = OwnerInfo {
            pid: 1000,
            start_time: Some(50.0),
        };
        let payload = journal
            .begin(JournalBegin {
                expected: ExpectedProxy {
                    host: "127.0.0.1".into(),
                    http_port: 18_080,
                    socks_port: None,
                },
                selected_services: vec!["Wi-Fi".into()],
                snapshot: ProxySnapshot::default(),
                owner: owner.clone(),
                upstream: String::new(),
                socks_taken_over: false,
                children: BTreeMap::new(),
                state_file: None,
                now: 100.0,
            })
            .unwrap();
        assert_eq!(payload.generation, 1);
        assert_eq!(payload.phase, "prepared");
        let again = journal
            .begin(JournalBegin {
                owner: owner.clone(),
                now: 200.0,
                ..JournalBegin::default()
            })
            .unwrap();
        assert_eq!(again.generation, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn staleness_distinguishes_dead_reused_and_alive() {
        let clock = FakeClock::new(1000.0);
        let process = FakeProcessInfo::new();
        let dir = temp_dir("stale");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));

        // 无 journal。
        assert_eq!(journal.staleness(&clock, &process), StaleReason::NoJournal);

        // owner 存活 + 心跳新鲜。
        let mut payload = sample_payload(1000.0);
        process.alive(1000, 995.0);
        journal.write(&payload).unwrap();
        assert_eq!(journal.staleness(&clock, &process), StaleReason::OwnerAlive);

        // owner 死亡。
        process.kill(1000);
        assert_eq!(journal.staleness(&clock, &process), StaleReason::OwnerDead);

        // PID 复用：同 pid 新 start time。
        process.reuse_pid(1000, 999.0);
        assert_eq!(journal.staleness(&clock, &process), StaleReason::PidReused);

        // 心跳过期。
        process.alive(1000, 995.0);
        clock.advance(HEARTBEAT_FRESH_SECS + 1.0);
        assert_eq!(
            journal.staleness(&clock, &process),
            StaleReason::HeartbeatStale
        );

        // 终态不视为 stale。
        payload.phase = "restored".into();
        journal.write(&payload).unwrap();
        assert_eq!(
            journal.staleness(&clock, &process),
            StaleReason::TerminalPhase("restored".into())
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v1_payload_is_upgraded() {
        let now = 1000.0;
        let v1 = serde_json::json!({
            "version": 1,
            "phase": "applied",
            "createdAt": 900.0,
            "updatedAt": 950.0,
            "ownerPid": 1234,
            "ownerStartedAt": 880.5,
            "expectedPort": 18080,
            "listenHost": "127.0.0.1",
            "mitmPort": 18081,
            "gatewayPort": 8787,
            "controlPort": 18082,
            "socksTakenOver": true,
            "socksPort": 18083,
            "upstream": "http://127.0.0.1:7890",
            "selectedServices": ["Wi-Fi"],
            "snapshot": {
                "capturedAt": "2026-11-20T00:00:00Z",
                "active": {"HTTPEnable": 1},
                "services": [{"name": "Wi-Fi", "config": {}}]
            }
        });
        let payload = JournalPayload::from_value(&v1, now).unwrap();
        assert_eq!(payload.version, JOURNAL_VERSION);
        assert_eq!(payload.generation, 0);
        assert_eq!(
            payload.owner,
            OwnerInfo {
                pid: 1234,
                start_time: Some(880.5)
            }
        );
        assert_eq!(
            payload.expected,
            ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18_080,
                socks_port: Some(18_083),
            }
        );
        assert_eq!(payload.applied_services, vec!["Wi-Fi".to_string()]);
        assert!(
            payload.applied_fingerprint.is_none(),
            "v1 must not fake a fingerprint"
        );
        assert_eq!(payload.legacy_upgraded_at, Some(now));
        assert_eq!(payload.socks_port, 18_083);
        assert_eq!(payload.expected_socks_port(), Some(18_083));
        // 缺 listenHost 时按契约回退 127.0.0.1。
        let mut no_host = v1.clone();
        no_host.as_object_mut().unwrap().remove("listenHost");
        let payload = JournalPayload::from_value(&no_host, now).unwrap();
        assert_eq!(payload.expected.host, "127.0.0.1");
    }

    #[test]
    fn v1_prepared_does_not_fake_applied_services() {
        let v1 = serde_json::json!({
            "version": 1,
            "phase": "prepared",
            "ownerPid": 1234,
            "expectedPort": 18080,
            "selectedServices": ["Wi-Fi"],
            "snapshot": {"capturedAt": "", "active": {}, "services": []}
        });
        let payload = JournalPayload::from_value(&v1, 0.0).unwrap();
        assert!(payload.applied_services.is_empty());
        assert!(!payload.has_writes());
    }

    #[test]
    fn v1_rejects_missing_owner_or_port() {
        let bad = serde_json::json!({"version": 1, "phase": "applied"});
        let err = JournalPayload::from_value(&bad, 0.0).unwrap_err();
        assert!(matches!(err, PlatformError::InvalidPayload(_)));
        let bad = serde_json::json!({"version": 1, "phase": "applied", "ownerPid": 1});
        let err = JournalPayload::from_value(&bad, 0.0).unwrap_err();
        assert!(matches!(err, PlatformError::InvalidPayload(_)));
        let bad =
            serde_json::json!({"version": 1, "phase": "bogus", "ownerPid": 1, "expectedPort": 1});
        let err = JournalPayload::from_value(&bad, 0.0).unwrap_err();
        assert!(matches!(err, PlatformError::InvalidPayload(_)));
    }

    #[test]
    fn v2_roundtrip_serializes_camel_case() {
        let payload = sample_payload(10.0);
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["version"], 2);
        assert_eq!(value["generation"], 1);
        assert_eq!(value["phase"], "prepared");
        assert_eq!(value["owner"]["pid"], 1000);
        assert_eq!(value["heartbeatAt"], serde_json::json!(10.0));
        assert_eq!(value["expected"]["httpPort"], 18_080);
        assert_eq!(value["selectedServices"], serde_json::json!(["Wi-Fi"]));
        // 缺席字段不写 null（契约风格）。
        assert!(value.get("watchdog").is_none());
        assert!(value.get("applyingService").is_none());
        let round: JournalPayload = serde_json::from_value(value).unwrap();
        assert_eq!(round, payload);
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = temp_dir("lock");
        let path = dir.join("recovery.json");
        let first = JournalLock::acquire(&path).unwrap();
        let err = JournalLock::acquire(&path).unwrap_err();
        assert!(matches!(err, PlatformError::LockHeld(_)));
        drop(first);
        let second = JournalLock::acquire(&path).unwrap();
        drop(second);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn watchdog_lease_acquire_renew_release() {
        let clock = FakeClock::new(100.0);
        let process = FakeProcessInfo::new();
        let dir = temp_dir("lease");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        let payload = journal
            .begin(JournalBegin {
                owner: OwnerInfo {
                    pid: 1,
                    start_time: None,
                },
                now: 100.0,
                ..JournalBegin::default()
            })
            .unwrap();
        process.alive(2000, 90.0);
        process.alive(3000, 90.0);

        // 首个 watchdog 拿到租约。
        assert!(
            journal
                .acquire_watchdog_lease(
                    2000,
                    Some(90.0),
                    payload.generation,
                    WATCHDOG_LEASE_TTL_SECS,
                    &clock,
                    &process
                )
                .unwrap()
        );
        // 第二个被拒绝。
        assert!(
            !journal
                .acquire_watchdog_lease(
                    3000,
                    Some(90.0),
                    payload.generation,
                    WATCHDOG_LEASE_TTL_SECS,
                    &clock,
                    &process
                )
                .unwrap()
        );
        // 持有者续约成功，他人续约失败。
        assert!(
            journal
                .renew_watchdog_lease(2000, payload.generation, &clock, &process)
                .unwrap()
        );
        assert!(
            !journal
                .renew_watchdog_lease(3000, payload.generation, &clock, &process)
                .unwrap()
        );
        // TTL 过期后他人可接管。
        clock.advance(WATCHDOG_LEASE_TTL_SECS + 0.5);
        assert!(
            journal
                .acquire_watchdog_lease(
                    3000,
                    Some(90.0),
                    payload.generation,
                    WATCHDOG_LEASE_TTL_SECS,
                    &clock,
                    &process
                )
                .unwrap()
        );
        // 租约持有者死亡后同 generation 可被接管。
        process.kill(3000);
        assert!(
            journal
                .acquire_watchdog_lease(
                    2000,
                    Some(90.0),
                    payload.generation,
                    WATCHDOG_LEASE_TTL_SECS,
                    &clock,
                    &process
                )
                .unwrap()
        );
        // 释放。
        assert!(
            journal
                .release_watchdog_lease(2000, payload.generation, &clock)
                .unwrap()
        );
        assert!(journal.load(100.0).unwrap().unwrap().watchdog.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn heartbeat_updates_freshness() {
        let clock = FakeClock::new(100.0);
        let process = FakeProcessInfo::new();
        let dir = temp_dir("heartbeat");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        let payload = journal
            .begin(JournalBegin {
                owner: OwnerInfo {
                    pid: 7,
                    start_time: Some(1.0),
                },
                now: 100.0,
                ..JournalBegin::default()
            })
            .unwrap();
        process.alive(7, 1.0);
        clock.advance(HEARTBEAT_FRESH_SECS + 0.5);
        assert_eq!(
            journal.staleness(&clock, &process),
            StaleReason::HeartbeatStale
        );
        journal.heartbeat(payload.generation, clock.now()).unwrap();
        assert_eq!(journal.staleness(&clock, &process), StaleReason::OwnerAlive);
        // 过期 writer 不能续心跳。
        let err = journal
            .heartbeat(payload.generation - 1, clock.now())
            .unwrap_err();
        assert!(matches!(err, PlatformError::GenerationMismatch { .. }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn real_ps_process_info_smoke_with_journal() {
        // 与 journal 的 owner_alive 组合的只读冒烟（ps 不写系统状态）。
        let process = PsProcessInfo;
        let clock = SystemClock;
        let dir = temp_dir("psalive");
        let journal = RecoveryJournal::new(dir.join("recovery.json"));
        let pid = std::process::id();
        let mut payload = JournalPayload {
            owner: OwnerInfo {
                pid,
                start_time: process.start_time(pid),
            },
            phase: "applied".into(),
            ..sample_payload(clock.now())
        };
        journal.write(&payload).unwrap();
        assert!(journal.owner_alive(&clock, &process));
        payload.owner.start_time = Some(0.0); // 必然不匹配
        journal.write(&payload).unwrap();
        assert!(!journal.owner_alive(&clock, &process));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn future_version_journal_roundtrips_with_unknown_fields() {
        let dir = temp_dir("fwd");
        let path = dir.join("recovery.json");
        let v3 = serde_json::json!({
            "version": 3,
            "generation": 5,
            "phase": "applied",
            "createdAt": 900.0,
            "updatedAt": 950.0,
            "futureField": {"keep": true, "nested": [1, 2, 3]},
            "notes": ["written-by-v3"]
        });
        fs::write(&path, serde_json::to_vec_pretty(&v3).unwrap()).unwrap();
        let journal = RecoveryJournal::new(path.clone());
        // 保形读入：version 不降级，未知字段进 extra。
        let loaded = journal.load(1000.0).unwrap().unwrap();
        assert_eq!(loaded.version, 3);
        assert_eq!(
            loaded.extra.get("futureField"),
            Some(&serde_json::json!({"keep": true, "nested": [1, 2, 3]}))
        );
        // CAS 改写后：版本号与未知字段原样落盘，被改的 v2 字段已更新。
        journal
            .update(5, 1001.0, |payload| {
                payload.notes.push("touched-by-v2".into())
            })
            .unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], 3, "CAS 回写不得把版本号降级为 2");
        assert_eq!(
            raw["futureField"], v3["futureField"],
            "未知字段必须原样保留"
        );
        assert_eq!(
            raw["notes"],
            serde_json::json!(["written-by-v3", "touched-by-v2"])
        );
        assert_eq!(raw["updatedAt"], serde_json::json!(1001.0));
        // 回写后的文件可再次 load，信息不丢。
        let again = journal.load(1001.0).unwrap().unwrap();
        assert_eq!(again.version, 3);
        assert_eq!(
            again.extra.get("futureField"),
            loaded.extra.get("futureField")
        );
        assert_eq!(
            again.notes,
            vec!["written-by-v3".to_string(), "touched-by-v2".to_string()]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn future_version_with_unknown_phase_is_rejected() {
        let bad = serde_json::json!({"version": 3, "phase": "bogus"});
        let err = JournalPayload::from_value(&bad, 0.0).unwrap_err();
        assert!(matches!(err, PlatformError::InvalidPayload(_)));
        // 当前版本（== 2）行为不变：phase 不校验。
        let ok = serde_json::json!({"version": 2, "phase": "bogus"});
        assert!(JournalPayload::from_value(&ok, 0.0).is_ok());
    }

    #[test]
    fn begin_over_terminal_future_journal_writes_fresh_v2() {
        let dir = temp_dir("fwd-begin");
        let path = dir.join("recovery.json");
        let v3 = serde_json::json!({
            "version": 3,
            "generation": 2,
            "phase": "restored",
            "futureField": "must-not-survive"
        });
        fs::write(&path, serde_json::to_vec_pretty(&v3).unwrap()).unwrap();
        let journal = RecoveryJournal::new(path.clone());
        let payload = journal
            .begin(JournalBegin {
                owner: OwnerInfo {
                    pid: 7,
                    start_time: Some(50.0),
                },
                now: 100.0,
                ..JournalBegin::default()
            })
            .unwrap();
        // 只继承 generation + 1；文档是全新 v2 payload。
        assert_eq!(payload.generation, 3);
        assert_eq!(payload.version, JOURNAL_VERSION);
        assert!(payload.extra.is_empty());
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["version"], JOURNAL_VERSION);
        assert_eq!(raw["phase"], "prepared");
        assert!(raw.get("futureField").is_none(), "旧未知字段不得带入新事务");
        let _ = fs::remove_dir_all(dir);
    }
}
