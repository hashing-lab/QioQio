//! System Proxy 只读视图（t-takeover-inject）与常驻事务槽（t-takeover-apply）：
//! daemon 持有 `Arc<dyn SystemProxyBackend>` 与 recovery journal 句柄，供
//! `GET /api/proxy/current|backup` 只读端点与 `POST /api/takeover` 正式链消费。
//!
//! 注入范式与 Keychain 一致（supervisor.rs 的
//! `options.test_keychain ? Fake : 真实后端`），但**真实
//! `ScProxySystemProxyBackend` 本阶段不接线**：
//! - 测试（`ServeOptions::system_proxy_backend` 显式注入，或
//!   `test_keychain` 门自动造 Fake）→ 纯内存
//!   [`qioqio_platform::FakeSystemProxyBackend`]，绝不触碰
//!   networksetup / scutil / scproxy；
//! - 生产 → `backend = None`，takeover/读端点如实 501 `not_implemented`。
//!
//! 事务句柄：[`RecoveryJournal`]（`<state>/recovery.json`，只读视图）。
//! [`qioqio_platform::transaction::SystemProxyTransaction`] 用同一对
//! （journal 路径 + backend）打开；成功后存入 [`TransactionSlot`]——
//! 事务对象持有 journal 文件锁，必须活到 shutdown restore。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_platform::backend::SystemProxyBackend;
use qioqio_platform::error::Result;
use qioqio_platform::journal::{JournalPayload, RecoveryJournal};
use qioqio_platform::{Phase, SystemProxyTransaction};

/// 只读视图的数据源（backend + journal 句柄）。
pub struct SystemProxyView {
    backend: Option<Arc<dyn SystemProxyBackend>>,
    journal: RecoveryJournal,
}

impl std::fmt::Debug for SystemProxyView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SystemProxyView")
            .field("backend_wired", &self.backend.is_some())
            .field("journal", &self.journal.path())
            .finish()
    }
}

impl SystemProxyView {
    /// 构造。`backend = None` 是生产路径本阶段的诚实形状（读端点 501）。
    #[must_use]
    pub fn new(backend: Option<Arc<dyn SystemProxyBackend>>, journal_path: PathBuf) -> Self {
        Self {
            backend,
            journal: RecoveryJournal::new(journal_path),
        }
    }

    /// backend 句柄（测试预置/断言用；生产恒 `None`）。
    #[must_use]
    pub fn backend(&self) -> Option<&Arc<dyn SystemProxyBackend>> {
        self.backend.as_ref()
    }

    /// journal 文件路径（测试构造事务形状用）。
    #[must_use]
    pub fn journal_path(&self) -> &Path {
        self.journal.path()
    }

    /// 最近一次 journal payload（无 journal → `Ok(None)`）。
    ///
    /// # Errors
    /// journal 损坏或不可读（[`qioqio_platform::PlatformError`]）。
    pub fn journal_payload(&self) -> Result<Option<JournalPayload>> {
        self.journal.load(0.0)
    }
}

/// 槽内 active 事务的只读快照（幂等 `Applied` 响应材料；t-takeover-apply）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionSummary {
    /// 已完整接管的服务名（journal `appliedServices`）。
    pub applied_services: Vec<String>,
    /// 期望写入的系统代理 host（恒 loopback）。
    pub expected_host: String,
    /// 期望写入的 frontend 端口（HTTP/HTTPS）。
    pub expected_http_port: u16,
}

/// 常驻事务槽（t-takeover-apply）：daemon 进程内最多一个 system proxy 事务。
///
/// 事务对象持有 journal 文件锁（`recovery.json.lock` flock），必须活到
/// shutdown restore（supervisor 取出后 `begin_stop` → `restore`）；槽为空
/// = 无在途事务。内部 `std::sync::Mutex` 只做短临界区（phase 快照 / 存取），
/// 绝不在临界区内做 backend 调用——真实 apply 可达秒级，慢路径一律在
/// `spawn_blocking` 里持锁自身完成后再 `store`。
///
/// 并发正确性：同进程第二个 `open()` 会因 flock `try_lock_exclusive` 立刻
/// `LockHeld`，跨进程由 flock 同语义互斥——槽只是幂等快捷路径 + shutdown
/// 取回句柄，不是唯一防线。
#[derive(Default)]
pub struct TransactionSlot {
    inner: std::sync::Mutex<Option<SystemProxyTransaction>>,
}

impl TransactionSlot {
    /// 构造（空槽）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(None),
        }
    }

    /// 槽内事务当前 phase（槽空 → `None`）。
    #[must_use]
    pub fn phase(&self) -> Option<Phase> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(SystemProxyTransaction::phase)
    }

    /// 幂等视图：槽内事务处于 `active` → 返回接管摘要；否则 `None`
    /// （空槽 / prepared/applied/failed 等中间态都不可当作已接管）。
    #[must_use]
    pub fn active_summary(&self) -> Option<TransactionSummary> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let txn = guard.as_ref()?;
        if txn.phase() != Phase::Active {
            return None;
        }
        let payload = txn.payload();
        Some(TransactionSummary {
            applied_services: payload.applied_services.clone(),
            expected_host: payload.expected.host.clone(),
            expected_http_port: payload.expected.http_port,
        })
    }

    /// 返回活跃事务的 `(journal_path, generation)`，供监督循环在锁外刷新心跳。
    #[must_use]
    pub fn active_heartbeat_target(&self) -> Option<(PathBuf, u64)> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let txn = guard.as_ref()?;
        if !matches!(
            txn.phase(),
            Phase::Prepared | Phase::Applied | Phase::Active
        ) {
            return None;
        }
        Some((txn.journal().path().to_path_buf(), txn.payload().generation))
    }

    /// 存入成功事务。槽已满 → `Some(原事务)`（绝不覆盖仍持有 journal 文件
    /// 锁的对象，调用方决定保留或丢弃）；成功存入 → `None`。
    pub fn store(&self, transaction: SystemProxyTransaction) -> Option<SystemProxyTransaction> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() {
            return Some(transaction);
        }
        *guard = Some(transaction);
        None
    }

    /// 取出事务（shutdown restore 用；取出后槽空，文件锁随事务对象转移）。
    pub fn take(&self) -> Option<SystemProxyTransaction> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::FakeSystemProxyBackend;
    use qioqio_platform::ProxySnapshot;
    use qioqio_platform::journal::{ExpectedProxy, JournalBegin, OwnerInfo};
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-daemon-proxy-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn view_without_backend_reports_none_shape() {
        let dir = temp_dir("none");
        let view = SystemProxyView::new(None, dir.join("recovery.json"));
        assert!(view.backend().is_none(), "production shape: no backend");
        assert!(
            view.journal_payload().unwrap().is_none(),
            "no journal yet → none"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn view_reads_journal_payload_after_begin() {
        let dir = temp_dir("payload");
        let view = SystemProxyView::new(None, dir.join("recovery.json"));
        let payload = qioqio_platform::journal::RecoveryJournal::new(dir.join("recovery.json"))
            .begin(JournalBegin {
                expected: ExpectedProxy {
                    host: "127.0.0.1".into(),
                    http_port: 18_080,
                    socks_port: None,
                },
                snapshot: ProxySnapshot::default(),
                owner: OwnerInfo::default(),
                now: 10.0,
                ..JournalBegin::default()
            })
            .unwrap();
        let loaded = view.journal_payload().unwrap().expect("journal present");
        assert_eq!(loaded.generation, payload.generation);
        assert_eq!(loaded.phase, "prepared");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn view_exposes_injected_backend_reads() {
        let dir = temp_dir("backend");
        let fake = Arc::new(FakeSystemProxyBackend::new());
        fake.set_active("HTTPEnable", json!(1));
        let view = SystemProxyView::new(Some(fake), dir.join("recovery.json"));
        let backend = view.backend().expect("injected backend visible");
        let active = backend.read_active().unwrap();
        assert_eq!(active["HTTPEnable"], json!(1));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 打开一个真实事务并推到 prepared/active（Fake backend + 隔离目录，
    /// 零系统写）。注意：事务持有 journal 文件锁，存活期间同路径再 open
    /// 会 `LockHeld`——这正是槽不提供「覆盖存入」的原因。
    fn open_transaction(dir: &Path, port: u16, to_active: bool) -> SystemProxyTransaction {
        use qioqio_platform::journal::ExpectedProxy;
        let mut txn = SystemProxyTransaction::open(
            dir.join("recovery.json"),
            Arc::new(FakeSystemProxyBackend::new()),
            qioqio_platform::SystemContext {
                clock: Arc::new(qioqio_platform::FakeClock::new(100.0)),
                process: Arc::new(qioqio_platform::FakeProcessInfo::new()),
                control: Arc::new(qioqio_platform::FakeProcessControl::new()),
            },
        )
        .unwrap();
        txn.begin(qioqio_platform::BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: port,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..qioqio_platform::BeginPlan::default()
        })
        .unwrap();
        if to_active {
            txn.apply().unwrap();
            txn.activate(None).unwrap();
        }
        txn
    }

    #[test]
    fn slot_active_summary_requires_active_phase() {
        let dir = temp_dir("slot-summary");
        let slot = TransactionSlot::new();
        assert!(slot.phase().is_none(), "empty slot");
        assert!(slot.active_summary().is_none(), "empty slot");

        // prepared（未 apply）→ 不可当作已接管。
        let txn = open_transaction(&dir, 18_080, false);
        assert_eq!(txn.phase(), Phase::Prepared);
        assert!(slot.store(txn).is_none(), "store prepared txn");
        assert_eq!(slot.phase(), Some(Phase::Prepared));
        assert!(
            slot.active_summary().is_none(),
            "prepared phase must not produce an active summary"
        );
        slot.take().expect("take prepared txn");
        assert!(slot.phase().is_none(), "slot empty after take");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn slot_store_take_and_active_summary_roundtrip() {
        let dir = temp_dir("slot-active");
        let slot = TransactionSlot::new();
        let txn = open_transaction(&dir, 18_080, true);
        assert_eq!(txn.phase(), Phase::Active);
        assert!(slot.store(txn).is_none(), "store active txn");
        // store 之后 journal 已是 active（盘上真相同步）。
        let summary = slot.active_summary().expect("active summary");
        assert_eq!(summary.applied_services, vec!["Wi-Fi".to_string()]);
        assert_eq!(summary.expected_host, "127.0.0.1");
        assert_eq!(summary.expected_http_port, 18_080);
        slot.take().expect("take active txn");
        assert!(slot.phase().is_none(), "slot empty after take");
        let _ = std::fs::remove_dir_all(dir);
    }
}
