//! 本地系统代理恢复（daemon 离线/崩溃时复用 `qioqio-platform`）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_platform::backend::SystemProxyBackend;
use qioqio_platform::{
    RecoveryJournal, RecoveryOptions, RecoveryReport, ScProxySystemProxyBackend, StaleReason,
    SystemContext, recover_journal,
};
use serde::Serialize;

use crate::error::CliError;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRecoveryInspect {
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub active: bool,
    pub owner_alive: bool,
    pub stale_reason: String,
    pub services: Vec<String>,
    pub journal_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRecoveryOutcome {
    pub status: String,
    pub recovered: bool,
    pub external_change: bool,
    pub proxy_restored: bool,
    pub reason: String,
    pub restored_services: Vec<String>,
    pub errors: Vec<String>,
    pub terminated_children: Vec<u32>,
}

/// 解析 `<home>/runtime/router/state/recovery.json`。
#[must_use]
pub fn journal_path_for(home: &Path) -> PathBuf {
    home.join("runtime/router/state/recovery.json")
}

/// 解析 `scproxy` 后端（优先复用已安装 helper，缺省按需编译到 `<home>/runtime/bin`）。
pub fn resolve_scproxy_backend(home: &Path) -> Result<Arc<dyn SystemProxyBackend>, CliError> {
    let bin_dir = home.join("runtime/bin");
    let resolved = ScProxySystemProxyBackend::resolve_helper_path(&bin_dir);
    if resolved.is_file() {
        return Ok(Arc::new(ScProxySystemProxyBackend::new(resolved)));
    }
    if let Ok(user_home) = std::env::var("HOME") {
        let installed = PathBuf::from(user_home).join(".local/share/qioqio/bin/scproxy");
        if installed.is_file() {
            return Ok(Arc::new(ScProxySystemProxyBackend::new(installed)));
        }
    }
    let built = ScProxySystemProxyBackend::ensure_embedded_helper(&bin_dir)
        .map_err(|e| CliError::Local(format!("prepare scproxy helper: {e}")))?;
    Ok(Arc::new(ScProxySystemProxyBackend::new(built)))
}

/// 只读检查本地 journal 状态。
pub fn inspect_local_recovery(home: &Path) -> Result<LocalRecoveryInspect, CliError> {
    let path = journal_path_for(home);
    let journal = RecoveryJournal::new(path.clone());
    let ctx = SystemContext::real();
    let now = ctx.clock.now();
    let payload = journal
        .load(now)
        .map_err(|e| CliError::Local(format!("read recovery journal: {e}")))?;
    let Some(payload) = payload else {
        return Ok(LocalRecoveryInspect {
            exists: false,
            phase: None,
            active: false,
            owner_alive: false,
            stale_reason: "no_journal".to_string(),
            services: Vec::new(),
            journal_path: path.display().to_string(),
        });
    };
    let stale = journal.staleness(ctx.clock.as_ref(), ctx.process.as_ref());
    let stale_str = match &stale {
        StaleReason::NoJournal => "no_journal".to_string(),
        StaleReason::TerminalPhase(p) => format!("terminal:{p}"),
        StaleReason::OwnerDead => "owner_dead".to_string(),
        StaleReason::PidReused => "pid_reused".to_string(),
        StaleReason::HeartbeatStale => "heartbeat_stale".to_string(),
        StaleReason::OwnerAlive => "owner_alive".to_string(),
    };
    let services = if payload.applied_services.is_empty() {
        payload.selected_services.clone()
    } else {
        payload.applied_services.clone()
    };
    Ok(LocalRecoveryInspect {
        exists: true,
        phase: Some(payload.phase.clone()),
        active: !payload.is_terminal(),
        owner_alive: stale == StaleReason::OwnerAlive,
        stale_reason: stale_str,
        services,
        journal_path: path.display().to_string(),
    })
}

/// 执行本地 CAS 系统代理恢复（不依赖运行中的 Daemon）。
pub fn run_local_recovery(
    journal_path: &Path,
    backend: Arc<dyn SystemProxyBackend>,
    ctx: &SystemContext,
    force: bool,
) -> Result<LocalRecoveryOutcome, CliError> {
    let journal = RecoveryJournal::new(journal_path.to_path_buf());
    let report: RecoveryReport = recover_journal(&journal, backend, ctx, RecoveryOptions { force })
        .map_err(|e| CliError::Local(format!("recover journal: {e}")))?;

    let status = if report.external_change {
        "conflict"
    } else if report.reason == "owner_alive" {
        "owner_alive"
    } else if report.reason == "no_journal" || report.reason.starts_with("phase_") {
        "already_clean"
    } else if report.recovered {
        "restored"
    } else {
        "failed"
    };

    Ok(LocalRecoveryOutcome {
        status: status.to_string(),
        recovered: report.recovered,
        external_change: report.external_change,
        proxy_restored: report.proxy_restored,
        reason: report.reason,
        restored_services: report.restored_services,
        errors: report.errors,
        terminated_children: report.terminated_children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::journal::{ExpectedProxy, JournalBegin, OwnerInfo};
    use qioqio_platform::{
        FakeClock, FakeProcessControl, FakeProcessInfo, FakeSystemProxyBackend, ProxySnapshot,
    };

    #[test]
    fn local_recovery_restores_and_respects_external_conflict() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-cli-recover-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("runtime/router/state")).unwrap();
        let jpath = journal_path_for(&dir);

        let backend = Arc::new(FakeSystemProxyBackend::with_services(&["Wi-Fi"]));
        backend.set_active("HTTPEnable", serde_json::json!(0));

        let ctx = SystemContext {
            clock: Arc::new(FakeClock::new(200.0)),
            process: Arc::new(FakeProcessInfo::new()),
            control: Arc::new(FakeProcessControl::new()),
        };

        // 无 journal -> already_clean
        let clean = run_local_recovery(&jpath, backend.clone(), &ctx, false).unwrap();
        assert_eq!(clean.status, "already_clean");

        // 构造一个已接管但 owner 已死的 journal
        let mut txn =
            qioqio_platform::SystemProxyTransaction::open(&jpath, backend.clone(), ctx.clone())
                .unwrap();
        txn.begin(qioqio_platform::BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..Default::default()
        })
        .unwrap();
        txn.apply().unwrap();
        txn.activate(None).unwrap();
        drop(txn);

        // 模拟用户外部篡改系统代理 -> 必须返回 conflict 且绝不覆盖用户代理
        backend.set_active("HTTPEnable", serde_json::json!(1));
        backend.set_active("HTTPProxy", serde_json::json!("127.0.0.1"));
        backend.set_active("HTTPPort", serde_json::json!(7890));

        let conflict = run_local_recovery(&jpath, backend.clone(), &ctx, true).unwrap();
        assert_eq!(conflict.status, "conflict");
        assert!(conflict.external_change);
        assert_eq!(
            backend.read_active().unwrap()["HTTPPort"],
            serde_json::json!(7890)
        );

        // 再建一个未篡改的场景 -> restored + 幂等
        let journal = RecoveryJournal::new(jpath.clone());
        journal
            .begin(JournalBegin {
                expected: ExpectedProxy {
                    host: "127.0.0.1".into(),
                    http_port: 18080,
                    socks_port: None,
                },
                selected_services: vec!["Wi-Fi".into()],
                snapshot: ProxySnapshot::default(),
                owner: OwnerInfo {
                    pid: 999_999,
                    start_time: None,
                },
                now: 200.0,
                ..Default::default()
            })
            .unwrap();
        let _ = std::fs::remove_file(&jpath);
        let backend2 = Arc::new(FakeSystemProxyBackend::with_services(&["Wi-Fi"]));
        backend2.set_active("HTTPEnable", serde_json::json!(0));
        let mut txn2 =
            qioqio_platform::SystemProxyTransaction::open(&jpath, backend2.clone(), ctx.clone())
                .unwrap();
        txn2.begin(qioqio_platform::BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: 18080,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            ..Default::default()
        })
        .unwrap();
        txn2.apply().unwrap();
        txn2.activate(None).unwrap();
        drop(txn2);

        let restored = run_local_recovery(&jpath, backend2.clone(), &ctx, true).unwrap();
        assert_eq!(restored.status, "restored");
        assert!(restored.recovered);
        assert_eq!(restored.restored_services, vec!["Wi-Fi".to_string()]);
        // 第二次幂等调用 -> already_clean
        let again = run_local_recovery(&jpath, backend2, &ctx, true).unwrap();
        assert_eq!(again.status, "already_clean");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
