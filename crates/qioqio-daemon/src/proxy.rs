//! System Proxy 只读视图（t-takeover-inject）：daemon 持有
//! `Arc<dyn SystemProxyBackend>` 与 recovery journal 句柄，供
//! `GET /api/proxy/current|backup` 只读端点消费。
//!
//! 注入范式与 Keychain 一致（supervisor.rs 的
//! `options.test_keychain ? Fake : 真实后端`），但**真实
//! `ScProxySystemProxyBackend` 本阶段不接线**：
//! - 测试（`ServeOptions::system_proxy_backend` 显式注入，或
//!   `test_keychain` 门自动造 Fake）→ 纯内存
//!   [`qioqio_platform::FakeSystemProxyBackend`]，绝不触碰
//!   networksetup / scutil / scproxy；
//! - 生产 → `backend = None`，读端点如实 501 `not_implemented`。
//!
//! 事务句柄：[`RecoveryJournal`]（`<state>/recovery.json`，只读）。
//! 真正的 [`qioqio_platform::transaction::SystemProxyTransaction`] 在
//! stage-5 takeover 接线时用同一对（journal 路径 + backend）打开；
//! 本阶段视图绝不写 journal、绝不写系统代理。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_platform::backend::SystemProxyBackend;
use qioqio_platform::error::Result;
use qioqio_platform::journal::{JournalPayload, RecoveryJournal};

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
}
