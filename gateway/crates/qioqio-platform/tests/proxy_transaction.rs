//! System Proxy 事务集成测试：崩溃恢复、stale journal、外部修改、
//! 部分失败回滚、CAS 不覆盖用户修改、PID 复用防护、锁与租约。
//!
//! 全部只用 [`FakeSystemProxyBackend`] + 注入进程表 + 隔离临时目录；
//! 绝不执行真实 networksetup / scutil / scproxy（任务书硬性要求）。

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use qioqio_platform::clock::FakeClock;
use qioqio_platform::journal::{
    ExpectedProxy, HEARTBEAT_FRESH_SECS, JournalLock, RecoveryJournal, StaleReason,
};
use qioqio_platform::model::{boolish, int_of, string_of};
use qioqio_platform::process::{FakeProcessControl, FakeProcessInfo};
use qioqio_platform::recover::{RecoveryOptions, recover_journal};
use qioqio_platform::transaction::{
    ApplyOutcome, BeginPlan, Phase, SystemContext, SystemProxyTransaction,
};
use qioqio_platform::{ChildRecord, Clock, FakeSystemProxyBackend, SystemProxyBackend};

const FRONTEND_PORT: u16 = 18_080;
const SOCKS_PORT: u16 = 18_083;

// -- 测试脚手架 ---------------------------------------------------------------

struct TestRig {
    backend: Arc<FakeSystemProxyBackend>,
    clock: Arc<FakeClock>,
    process: Arc<FakeProcessInfo>,
    control: Arc<FakeProcessControl>,
    dir: PathBuf,
}

impl TestRig {
    fn new(tag: &str) -> Self {
        Self::with_services(tag, &["Wi-Fi", "Ethernet"])
    }

    fn with_services(tag: &str, services: &[&str]) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-platform-txn-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        ));
        std::fs::create_dir_all(dir.join("state")).unwrap();
        Self {
            backend: Arc::new(FakeSystemProxyBackend::with_services(services)),
            clock: Arc::new(FakeClock::new(1_000.0)),
            process: Arc::new(FakeProcessInfo::new()),
            control: Arc::new(FakeProcessControl::new()),
            dir,
        }
    }

    fn ctx(&self) -> SystemContext {
        SystemContext {
            clock: self.clock.clone(),
            process: self.process.clone(),
            control: self.control.clone(),
        }
    }

    fn journal_path(&self) -> PathBuf {
        self.dir.join("state").join("recovery.json")
    }

    fn journal(&self) -> RecoveryJournal {
        RecoveryJournal::new(self.journal_path())
    }

    fn open_transaction(&self) -> SystemProxyTransaction {
        SystemProxyTransaction::open(self.journal_path(), self.backend.clone(), self.ctx()).unwrap()
    }

    fn begin_plan(&self) -> BeginPlan {
        BeginPlan {
            expected: ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: FRONTEND_PORT,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into(), "Ethernet".into()],
            upstream: String::new(),
            socks_taken_over: false,
            state_file: None,
            children: BTreeMap::new(),
        }
    }

    fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for TestRig {
    fn drop(&mut self) {
        self.cleanup();
    }
}

// -- 1. 事务全流程：begin → apply → activate → stop → restore -----------------

#[test]
fn full_transaction_round_trip() {
    let rig = TestRig::new("roundtrip");
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        assert_eq!(txn.phase(), Phase::Prepared);
        assert_eq!(txn.payload().generation, 1);

        let applied = txn.apply().unwrap();
        assert_eq!(
            applied,
            ApplyOutcome {
                applied_services: vec!["Wi-Fi".into(), "Ethernet".into()],
            }
        );
        assert_eq!(txn.phase(), Phase::Applied);
        // verify 通过才标记 active。
        txn.activate(None).unwrap();
        assert_eq!(txn.phase(), Phase::Active);

        // 系统确实指向我们。
        let active = rig.backend.read_active().unwrap();
        assert_eq!(int_of(active.get("HTTPPort"), 0), i64::from(FRONTEND_PORT));

        // 优雅停止：stopping → CAS restore → restored。
        txn.begin_stop().unwrap();
        assert_eq!(txn.phase(), Phase::Stopping);
        let outcome = txn.restore().unwrap();
        assert!(outcome.restored);
        assert!(outcome.proxy_restored);
        assert!(!outcome.external_change);
        assert_eq!(txn.phase(), Phase::Restored);
    }
    // 恢复后系统不再指向我们（空配置 → 全关）。
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
    assert!(!boolish(active.get("HTTPSEnable")));
    // 终态 journal 保留供审计（0600）。
    let mode = std::fs::metadata(rig.journal_path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn takeover_with_socks_records_and_restores_socks() {
    let rig = TestRig::new("socks");
    let mut plan = rig.begin_plan();
    plan.socks_taken_over = true;
    plan.expected.socks_port = Some(SOCKS_PORT);
    let mut txn = rig.open_transaction();
    txn.begin(plan).unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    let active = rig.backend.active_map();
    assert_eq!(int_of(active.get("SOCKSPort"), 0), i64::from(SOCKS_PORT));
    txn.begin_stop().unwrap();
    let outcome = txn.restore().unwrap();
    assert!(outcome.restored && outcome.proxy_restored);
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("SOCKSEnable")));
}

#[test]
fn verify_failure_rolls_back_to_failed() {
    let rig = TestRig::new("verifyfail");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    // 注入外部扰动使 verify 失败（模拟 frontend 没起来导致 effective 未生效）。
    rig.backend.disable_all();
    let err = txn.activate(None).unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::VerifyFailed(_)
    ));
    assert_eq!(txn.phase(), Phase::Failed);
    // 回滚已发生：系统不再指向我们。
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
    // journal 记录了回滚报告。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let rollback = payload.rollback.unwrap();
    assert!(rollback.complete);
    assert_eq!(rollback.restored_services.len(), 2);
}

#[test]
fn startup_probe_failure_fails_the_transaction() {
    let rig = TestRig::new("probe");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    let probe = || Err("gateway probe failed".to_string());
    let err = txn.activate(Some(&probe)).unwrap_err();
    assert!(
        matches!(&err, qioqio_platform::PlatformError::VerifyFailed(detail)
            if detail.contains("gateway probe failed")),
        "unexpected error: {err:?}"
    );
    assert_eq!(txn.phase(), Phase::Failed);
}

// -- 2. PAC / WPAD 拒绝接管 ----------------------------------------------------

#[test]
fn takeover_refuses_pac_on_effective_dictionary() {
    let rig = TestRig::new("pac-effective");
    rig.backend.enable_pac("http://pac.example/proxy.pac");
    let mut txn = rig.open_transaction();
    let err = txn.begin(rig.begin_plan()).unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::PacConflict(_)
    ));
    // journal 未写入 prepared。
    assert!(rig.journal().load(rig.clock.now()).unwrap().is_none());
}

#[test]
fn takeover_refuses_wpad_on_selected_service() {
    let rig = TestRig::new("wpad-service");
    rig.backend
        .set_service_config("Wi-Fi", "ProxyAutoDiscoveryEnable", serde_json::json!(1));
    let mut txn = rig.open_transaction();
    let err = txn.begin(rig.begin_plan()).unwrap_err();
    assert!(
        matches!(err, qioqio_platform::PlatformError::PacConflict(ref message)
        if message.contains("Wi-Fi"))
    );
}

#[test]
fn takeover_preserves_pac_and_bypass_when_not_active() {
    // PAC 键存在但未启用（值 0）→ 不拒绝；接管不触碰这些键。
    let rig = TestRig::new("pac-inactive");
    rig.backend
        .set_service_config("Wi-Fi", "ProxyAutoConfigEnable", serde_json::json!(0));
    rig.backend
        .set_active("ProxyAutoConfigURLString", serde_json::json!(""));
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    let config = rig.backend.service_config("Wi-Fi");
    assert!(!boolish(config.get("ProxyAutoConfigEnable")));
    assert_eq!(config.get("ExceptionsList"), None, "接管绝不写 bypass");
}

// -- 3. SOCKS 校验 --------------------------------------------------------------

#[test]
fn socks_takeover_requires_port() {
    let rig = TestRig::new("socks-noport");
    let mut plan = rig.begin_plan();
    plan.socks_taken_over = true;
    plan.expected.socks_port = None; // 没有监听端口 → 拒绝
    let mut txn = rig.open_transaction();
    let err = txn.begin(plan).unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::SocksNeedsPort
    ));
}

#[test]
fn begin_rejects_non_loopback_host_and_empty_services() {
    let rig = TestRig::new("begin-guard");
    let mut txn = rig.open_transaction();
    let mut plan = rig.begin_plan();
    plan.expected.host = "0.0.0.0".into();
    assert!(matches!(
        txn.begin(plan).unwrap_err(),
        qioqio_platform::PlatformError::NotLoopback(_)
    ));
    let mut plan = rig.begin_plan();
    plan.selected_services.clear();
    assert!(matches!(
        txn.begin(plan).unwrap_err(),
        qioqio_platform::PlatformError::NoServiceSelected
    ));
}

// -- 4. 部分失败回滚 -------------------------------------------------------------

#[test]
fn partial_apply_failure_rolls_back_applied_services() {
    let rig = TestRig::new("partial");
    // 第 2 个服务（Ethernet）的 -setwebproxy 失败 → Wi-Fi 已写 → 回滚两者。
    rig.backend.fail_verb_on_nth("-setwebproxy", 2);
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    let err = txn.apply().unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::NetworkSetup { .. }
    ));
    assert_eq!(txn.phase(), Phase::Failed);
    // 两个服务都被回滚（HTTP 全关；空 config → 显式 off + Empty bypass）。
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
    assert!(!boolish(active.get("HTTPSEnable")));
    let wifi = rig.backend.service_config("Wi-Fi");
    assert!(!boolish(wifi.get("HTTPEnable")));
    // journal：failed + 回滚报告完整。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "failed");
    let rollback = payload.rollback.expect("rollback report");
    assert!(rollback.complete);
    // 回滚顺序：失败服务在前、已应用服务逆序在后。
    assert_eq!(rollback.restored_services, vec!["Ethernet", "Wi-Fi"]);
    assert!(payload.applying_service.is_none());
}

#[test]
fn mid_service_failure_keeps_applying_service_when_rollback_incomplete() {
    let rig = TestRig::new("rollback-broken");
    // Ethernet 的 -setwebproxy 失败（第 2 个服务）；
    // 回滚时 Ethernet 的 -setsecurewebproxystate 是第 3 次调用 → 让它也失败，
    // Wi-Fi 的回滚（跨服务继续）不受影响。
    rig.backend.fail_verb_on_nth("-setwebproxy", 2);
    rig.backend.fail_verb_on_nth("-setsecurewebproxystate", 3);
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    let err = txn.apply().unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::RollbackIncomplete(_)
    ));
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "failed");
    let rollback = payload.rollback.expect("rollback report");
    assert!(
        !rollback.complete,
        "rollback had errors: {:?}",
        rollback.errors
    );
    // 回滚不完整 → applyingService（Ethernet）保留（绝不宣称已恢复）。
    assert_eq!(payload.applying_service.as_deref(), Some("Ethernet"));
    // Wi-Fi 回滚成功（跨服务继续）；Ethernet 残留我们的 HTTPS（诚实呈现）。
    let wifi = rig.backend.service_config("Wi-Fi");
    assert!(
        !boolish(wifi.get("HTTPEnable")),
        "Wi-Fi must be rolled back"
    );
    let ethernet = rig.backend.service_config("Ethernet");
    assert!(
        boolish(ethernet.get("HTTPSEnable")),
        "Ethernet residual is honest"
    );
    // 回滚报告：restored=[Wi-Fi]（Ethernet 在 errors）。
    assert_eq!(rollback.restored_services, vec!["Wi-Fi"]);
    assert!(
        rollback
            .errors
            .iter()
            .any(|error| error.contains("Ethernet"))
    );
}

#[test]
fn single_service_second_step_failure_is_recoverable() {
    // 单服务内第 2 步失败（HTTPS 已写、HTTP state 失败）→ 服务自身回滚。
    let rig = TestRig::with_services("single-step", &["Wi-Fi"]);
    rig.backend.fail_verb_on_nth("-setwebproxystate", 1);
    let mut txn = rig.open_transaction();
    txn.begin(BeginPlan {
        expected: ExpectedProxy {
            host: "127.0.0.1".into(),
            http_port: FRONTEND_PORT,
            socks_port: None,
        },
        selected_services: vec!["Wi-Fi".into()],
        ..rig.begin_plan()
    })
    .unwrap();
    txn.apply().unwrap_err();
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "failed");
    let rollback = payload.rollback.unwrap();
    assert!(rollback.complete);
    assert_eq!(rollback.restored_services, vec!["Wi-Fi"]);
    // Wi-Fi config 已被回滚为显式全关。
    let wifi = rig.backend.service_config("Wi-Fi");
    assert!(!boolish(wifi.get("HTTPEnable")));
    assert!(!boolish(wifi.get("HTTPSEnable")));
}

// -- 5. 崩溃恢复 + stale journal -------------------------------------------------

fn crash_after_apply(rig: &TestRig) {
    // 模拟崩溃：事务写入 applied 后进程消失（journal 已持久化，
    // 新进程从 journal 恢复——不依赖任何内存状态）。
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    drop(txn);
    // owner（伪造的 pid 777）已死。
    rig.process.alive(777, 900.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);
}

#[test]
fn crash_recovery_restores_from_persisted_journal() {
    let rig = TestRig::new("crash");
    crash_after_apply(&rig);
    // 崩溃后系统仍指向我们。
    let active = rig.backend.active_map();
    assert_eq!(int_of(active.get("HTTPPort"), 0), i64::from(FRONTEND_PORT));

    // 新进程恢复：owner 已死 → stale → 从持久化 journal 恢复。
    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered, "report: {report:?}");
    assert!(report.proxy_restored);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "restored");
    // 系统回到空配置形态（全关）。
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
    assert!(!boolish(active.get("HTTPSEnable")));
}

#[test]
fn crash_during_first_service_write_recovers_partially_applied() {
    // 崩溃发生在逐服务 apply 中途：journal 记住了 applyingService=Ethernet
    // + appliedServices=[Wi-Fi]（plan §5.3.2 的崩溃恢复关键）。
    let rig = TestRig::new("crash-mid");
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        let spec = qioqio_platform::TakeoverSpec {
            listen_host: "127.0.0.1".into(),
            listen_port: FRONTEND_PORT,
            socks: None,
        };
        rig.backend.apply("Wi-Fi", &spec).unwrap();
        let generation = txn.payload().generation;
        rig.journal()
            .update(generation, rig.clock.now(), |payload| {
                payload.applying_service = Some("Ethernet".into());
                payload.applied_services = vec!["Wi-Fi".into()];
            })
            .unwrap();
    } // 进程在这里崩溃（journal 已持久化）
    rig.process.alive(888, 900.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 888,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(888);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered, "report: {report:?}");
    // Wi-Fi + Ethernet 都被恢复（applyingService 优先）。
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
    assert!(!boolish(active.get("HTTPSEnable")));
}

#[test]
fn prepared_without_writes_is_nothing_to_restore() {
    // Python test_recovery.py::test_prepared_without_proxy_change_does_not_restore。
    let rig = TestRig::new("nothing");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    drop(txn);
    rig.process.alive(999_999, 900.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 999_999,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(999_999);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered);
    assert_eq!(report.reason, "nothing_to_restore");
    assert!(report.proxy_restored);
    // 代理从未被写过：backend 无 networksetup 写调用记录中的恢复动作也无需。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "restored");
}

#[test]
fn owner_alive_journal_is_not_recovered_without_force() {
    // Python test_recovery.py::test_owner_alive_is_not_stale。
    let rig = TestRig::new("alive");
    // 先注册 owner（begin 会抓取 fake 表里的 start time）。
    rig.process.alive(std::process::id(), 900.0);
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        txn.apply().unwrap();
    }
    // owner 存活 + 心跳新鲜。
    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(!report.recovered);
    assert_eq!(report.reason, "owner_alive");
    // phase 未变。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "applied");
}

#[test]
fn force_overrides_owner_alive_but_not_cas() {
    let rig = TestRig::new("force");
    rig.process.alive(std::process::id(), 900.0);
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        txn.apply().unwrap();
    }
    // force 跳过 owner 存活 → 执行恢复（指纹相等 → 允许写）。
    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: true },
    )
    .unwrap();
    assert!(report.recovered, "force must recover: {report:?}");
}

// -- 6. 外部修改 / CAS 不覆盖用户修改 ---------------------------------------------

#[test]
fn stop_with_foreign_change_yields_ownership() {
    let rig = TestRig::new("foreign-stop");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    // 用户改端口 + 事后启用 PAC（都会赢过显式代理）。
    rig.backend
        .set_service_config("Wi-Fi", "HTTPSPort", serde_json::json!(7890));
    rig.backend.enable_pac("http://pac.example/x.pac");

    txn.begin_stop().unwrap();
    let outcome = txn.restore().unwrap();
    assert!(outcome.external_change, "must yield ownership");
    assert!(!outcome.restored);
    assert!(outcome.external_services.contains(&"Wi-Fi".to_string()));
    assert_eq!(txn.phase(), Phase::ExternalChange);
    // 一个字都没写：用户的 7890 与 PAC 原样保留。
    let config = rig.backend.service_config("Wi-Fi");
    assert_eq!(int_of(config.get("HTTPSPort"), 0), 7890);
    let active = rig.backend.active_map();
    assert_eq!(
        string_of(active.get("ProxyAutoConfigURLString")),
        "http://pac.example/x.pac"
    );
    assert!(boolish(active.get("HTTPSEnable")), "用户的代理设置不动");
    // journal 终态 external_change。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "external_change");
}

#[test]
fn all_disabled_counts_as_external_change() {
    // plan §5.3.3 修复：用户把 HTTP/HTTPS/SOCKS 全部关闭 → ExternalChange
    // （Python 的 external_change 对此返回 false，是缺陷）。
    let rig = TestRig::new("all-off");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    rig.backend.disable_all();
    txn.begin_stop().unwrap();
    let outcome = txn.restore().unwrap();
    assert!(outcome.external_change, "all-off must be external change");
    assert_eq!(txn.phase(), Phase::ExternalChange);
    // 用户关闭的状态保持关闭（不静默改写）。
    assert!(!boolish(rig.backend.active_map().get("HTTPEnable")));
}

#[test]
fn v1_style_restore_without_fingerprint_field_cas_preserves_user_fields() {
    // 无指纹（模拟 v1 升级 payload）：effective 仍指向我们 → 按 takeover 形状
    // 推导 CAS 基线；用户改过的字段被剔除、绝不覆盖，其余恢复 snapshot 原状。
    let rig = TestRig::new("v1-conservative");
    // 接管前用户自己的 HTTP 代理（非空 snapshot config）。
    rig.backend
        .set_service_config("Wi-Fi", "HTTPEnable", serde_json::json!(1));
    rig.backend
        .set_service_config("Wi-Fi", "HTTPProxy", serde_json::json!("proxy.corp"));
    rig.backend
        .set_service_config("Wi-Fi", "HTTPPort", serde_json::json!(7890));
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    // 伪造成 v1：清掉指纹（升级路径 applied_fingerprint=None）。
    let generation = txn.payload().generation;
    rig.journal()
        .update(generation, rig.clock.now(), |payload| {
            payload.applied_fingerprint = None;
        })
        .unwrap();
    // 用户在接管期间把自己的 HTTP 端口改成 9999（current 不再等于我们写入的值）。
    rig.backend
        .set_service_config("Wi-Fi", "HTTPPort", serde_json::json!(9999));
    txn.begin_stop().unwrap();
    let outcome = txn.restore().unwrap();
    assert!(outcome.restored, "ours still owns effective: {outcome:?}");
    let config = rig.backend.service_config("Wi-Fi");
    // 用户改过的 HTTPPort 原样保留（绝不覆盖）。
    assert_eq!(
        int_of(config.get("HTTPPort"), 0),
        9999,
        "user field untouched"
    );
    assert_eq!(
        string_of(config.get("HTTPProxy")),
        "127.0.0.1",
        "user 未改的 host 保持原值"
    );
    // 无法重建的 HTTP scheme 安全关闭（enable off），我们的 HTTPS 被恢复为 off。
    assert!(!boolish(config.get("HTTPEnable")));
    assert!(!boolish(config.get("HTTPSEnable")));
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPSEnable")), "我们的 HTTPS 已摘除");
    // journal 注记字段级 CAS 跳过项。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let notes = payload.notes.join("\n");
    assert!(
        notes.contains("Wi-Fi.HTTPPort"),
        "cas skip must be recorded: {notes}"
    );
}

#[test]
fn empty_config_service_is_explicitly_restored_off() {
    // plan §5.3.2：空配置服务也必须显式全关（Python 跳过空 config 是缺陷）。
    let rig = TestRig::new("empty-config");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    // Ethernet 原本就是空 config —— restore 必须显式 off（而非跳过）。
    txn.begin_stop().unwrap();
    let outcome = txn.restore().unwrap();
    assert!(outcome.restored);
    let calls = rig.backend.calls();
    let verbs: Vec<&str> = calls.iter().map(|argv| argv[1].as_str()).collect();
    assert!(
        verbs.contains(&"-setproxybypassdomains"),
        "empty service must get explicit Empty"
    );
    let ethernet = rig.backend.service_config("Ethernet");
    assert!(!boolish(ethernet.get("HTTPEnable")));
    assert_eq!(ethernet.get("ExceptionsList"), Some(&serde_json::json!([])));
}

// -- 7. PID 复用防护 --------------------------------------------------------------

#[test]
fn pid_reuse_makes_journal_stale_and_cleanup_skips_reused_pid() {
    let rig = TestRig::new("pid-reuse");
    {
        let mut txn = rig.open_transaction();
        let mut plan = rig.begin_plan();
        // 记录一个 owned 子进程（崩溃清理目标）。
        let mut children = BTreeMap::new();
        children.insert(
            "frontend".to_string(),
            ChildRecord {
                pid: 4242,
                start_time: Some(950.0),
                argv: vec!["qioqio-proxy".into(), "frontend".into()],
                owned: true,
            },
        );
        plan.children = children;
        txn.begin(plan).unwrap();
        txn.apply().unwrap();
    }
    rig.process.alive(777, 900.0);
    rig.process.alive(4242, 950.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();

    // PID 777 被系统复用（同 pid、新 start time）→ owner 视为死亡；
    // 子进程 4242 也被复用（start time 不匹配）→ 清理必须跳过、绝不发信号。
    rig.process.kill(777);
    rig.process.reuse_pid(777, 123_456.0);
    rig.process.reuse_pid(4242, 987_654.0);

    assert_eq!(
        rig.journal()
            .staleness(rig.clock.as_ref(), rig.process.as_ref()),
        StaleReason::PidReused,
        "reused pid must read as stale"
    );
    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(
        report.recovered,
        "stale journal must be recovered: {report:?}"
    );
    // 关键断言：复用后的 4242 没有收到任何信号。
    assert!(
        rig.control.signals().is_empty(),
        "PID-reused child must never be signalled, got {:?}",
        rig.control.signals()
    );
    assert_eq!(
        report.skipped_children,
        vec![("frontend".to_string(), "pid_reused".to_string())]
    );
}

#[test]
fn owned_child_with_matching_start_time_is_terminated_on_recovery() {
    let rig = TestRig::new("child-cleanup");
    {
        let mut txn = rig.open_transaction();
        let mut plan = rig.begin_plan();
        let mut children = BTreeMap::new();
        children.insert(
            "frontend".to_string(),
            ChildRecord {
                pid: 4242,
                start_time: Some(950.0),
                argv: vec!["qioqio-proxy".into()],
                owned: true,
            },
        );
        children.insert(
            "watchdog".to_string(),
            ChildRecord {
                pid: 4243,
                start_time: Some(951.0),
                argv: vec!["watchdog".into()],
                owned: false, // 非 owned：不清理
            },
        );
        plan.children = children;
        txn.begin(plan).unwrap();
        txn.apply().unwrap();
    }
    rig.process.alive(777, 900.0);
    rig.process.alive(4242, 950.0);
    rig.process.alive(4243, 951.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert_eq!(report.terminated_children, vec![4242]);
    assert_eq!(rig.control.signals(), vec![4242]);
    assert!(
        report
            .skipped_children
            .contains(&("watchdog".to_string(), "not_owned_or_self".to_string()))
    );
}

#[test]
fn dead_child_is_skipped_silently() {
    let rig = TestRig::new("child-dead");
    {
        let mut txn = rig.open_transaction();
        let mut plan = rig.begin_plan();
        let mut children = BTreeMap::new();
        children.insert(
            "gateway".to_string(),
            ChildRecord {
                pid: 5000,
                start_time: Some(940.0),
                argv: vec!["gateway".into()],
                owned: true,
            },
        );
        plan.children = children;
        txn.begin(plan).unwrap();
        txn.apply().unwrap();
    }
    rig.process.alive(777, 900.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(900.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);
    // 5000 从未存活。

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.terminated_children.is_empty());
    assert_eq!(report.skipped_children[0].1, "not_alive");
}

// -- 8. 心跳 / 锁 / 事务拒绝 ------------------------------------------------------

#[test]
fn stale_heartbeat_blocks_owner_alive_via_journal() {
    let rig = TestRig::new("heartbeat-txn");
    rig.process.alive(std::process::id(), 900.0);
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        txn.apply().unwrap();
    }
    assert_eq!(
        rig.journal()
            .staleness(rig.clock.as_ref(), rig.process.as_ref()),
        StaleReason::OwnerAlive
    );
    // 心跳过期 → HeartbeatStale（owner 进程还活着也不算 alive）。
    rig.clock.advance(HEARTBEAT_FRESH_SECS + 1.0);
    assert_eq!(
        rig.journal()
            .staleness(rig.clock.as_ref(), rig.process.as_ref()),
        StaleReason::HeartbeatStale
    );
}

#[test]
fn open_refuses_non_terminal_journal_until_recovered() {
    // 未终态 journal（含 owner 已死）→ open 拒绝：必须先 recover（NET-3）。
    let rig = TestRig::new("open-refuse");
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        txn.apply().unwrap();
    }
    rig.process.kill(std::process::id()); // owner 死亡（fake 表）
    let open_result =
        SystemProxyTransaction::open(rig.journal_path(), rig.backend.clone(), rig.ctx());
    assert!(matches!(
        open_result.unwrap_err(),
        qioqio_platform::PlatformError::ActiveTransactionOwned(_)
    ));
    // recover 之后可以重新 open（restored 是终态）。
    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered);
    let mut txn =
        SystemProxyTransaction::open(rig.journal_path(), rig.backend.clone(), rig.ctx()).unwrap();
    // generation 从上一个事务 +1。
    txn.begin(rig.begin_plan()).unwrap();
    assert_eq!(txn.payload().generation, 2);
}

#[test]
fn journal_file_lock_is_exclusive_across_transactions() {
    let rig = TestRig::new("lock");
    let _txn = rig.open_transaction();
    let err = JournalLock::acquire(&rig.journal_path()).unwrap_err();
    assert!(matches!(err, qioqio_platform::PlatformError::LockHeld(_)));
    drop(_txn);
    let lock = JournalLock::acquire(&rig.journal_path()).unwrap();
    drop(lock);
}

#[test]
fn second_transaction_requires_terminal_phase() {
    let rig = TestRig::new("second-begin");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    // active 中再来一个 begin → 拒绝。
    assert!(matches!(
        txn.begin(rig.begin_plan()).unwrap_err(),
        qioqio_platform::PlatformError::InvalidPhase { .. }
    ));
}

#[test]
fn generation_cas_guard_protects_concurrent_writer() {
    // launchd restart 竞争：过期 writer 的更新被 generation CAS 拒绝。
    let rig = TestRig::new("cas-gen");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    let generation = txn.payload().generation;
    // 另一个 writer 推进了 generation（模拟新实例 begin）。
    rig.journal()
        .update(generation, rig.clock.now(), |payload| {
            payload.generation += 1;
            payload.notes.push("another instance bumped".into());
        })
        .unwrap();
    // 旧 writer 的 update 被拒绝。
    let err = rig
        .journal()
        .update(generation, rig.clock.now(), |payload| {
            payload.phase = "active".into();
        })
        .unwrap_err();
    assert!(matches!(
        err,
        qioqio_platform::PlatformError::GenerationMismatch { .. }
    ));
    // phase 未被旧 writer 污染。
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "prepared");
    assert_eq!(payload.generation, generation + 1);
}

// -- 9. v1 journal 升级恢复（fixture 形状 = Python 归档） ---------------------------

#[test]
fn v1_journal_prepared_restores_nothing() {
    let rig = TestRig::new("v1-prepared");
    let v1 = serde_json::json!({
        "version": 1,
        "phase": "prepared",
        "createdAt": 900.0,
        "updatedAt": 950.0,
        "ownerPid": 777,
        "ownerStartedAt": 800.0,
        "expectedPort": FRONTEND_PORT,
        "listenHost": "127.0.0.1",
        "mitmPort": 18081,
        "gatewayPort": 8787,
        "controlPort": 18082,
        "socksTakenOver": false,
        "socksPort": 0,
        "upstream": "",
        "selectedServices": ["Wi-Fi"],
        "snapshot": {
            "capturedAt": "2026-11-20T00:00:00Z",
            "active": {"HTTPEnable": 0},
            "services": [{"name": "Wi-Fi", "config": {}}]
        }
    });
    std::fs::write(rig.journal_path(), serde_json::to_vec(&v1).unwrap()).unwrap();
    rig.process.alive(777, 800.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(800.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered);
    assert_eq!(report.reason, "nothing_to_restore");
    // 升级后仍是 0600。
    let mode = std::fs::metadata(rig.journal_path())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn v1_journal_applied_restores_snapshot() {
    let rig = TestRig::new("v1-applied");
    // 先让系统处于「已接管」形态（模拟 v1 时代崩溃后的真实系统状态）。
    let spec = qioqio_platform::TakeoverSpec {
        listen_host: "127.0.0.1".into(),
        listen_port: FRONTEND_PORT,
        socks: None,
    };
    rig.backend.apply("Wi-Fi", &spec).unwrap();
    let v1 = serde_json::json!({
        "version": 1,
        "phase": "applied",
        "createdAt": 900.0,
        "updatedAt": 950.0,
        "ownerPid": 777,
        "ownerStartedAt": 800.0,
        "expectedPort": FRONTEND_PORT,
        "listenHost": "127.0.0.1",
        "socksTakenOver": false,
        "upstream": "",
        "selectedServices": ["Wi-Fi"],
        "snapshot": {
            "capturedAt": "2026-11-20T00:00:00Z",
            "active": {"HTTPEnable": 0, "HTTPSEnable": 0, "SOCKSEnable": 0},
            "services": [{"name": "Wi-Fi", "config": {}}]
        }
    });
    std::fs::write(rig.journal_path(), serde_json::to_vec(&v1).unwrap()).unwrap();
    rig.process.alive(777, 800.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(800.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(report.recovered, "v1 applied must restore: {report:?}");
    let active = rig.backend.active_map();
    assert!(!boolish(active.get("HTTPEnable")));
}

#[test]
fn v1_journal_applied_with_foreign_change_yields() {
    let rig = TestRig::new("v1-foreign");
    // 系统被另一个程序改掉（不再指向我们）。
    rig.backend.set_active("HTTPEnable", serde_json::json!(1));
    rig.backend
        .set_active("HTTPProxy", serde_json::json!("proxy.corp"));
    rig.backend.set_active("HTTPPort", serde_json::json!(7890));
    let v1 = serde_json::json!({
        "version": 1,
        "phase": "applied",
        "ownerPid": 777,
        "expectedPort": FRONTEND_PORT,
        "listenHost": "127.0.0.1",
        "selectedServices": ["Wi-Fi"],
        "snapshot": {"capturedAt": "", "active": {}, "services": []}
    });
    std::fs::write(rig.journal_path(), serde_json::to_vec(&v1).unwrap()).unwrap();
    rig.process.alive(777, 800.0);
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    let mut crashed = payload;
    crashed.owner = qioqio_platform::OwnerInfo {
        pid: 777,
        start_time: Some(800.0),
    };
    rig.journal().write(&crashed).unwrap();
    rig.process.kill(777);

    let report = recover_journal(
        &rig.journal(),
        rig.backend.clone(),
        &rig.ctx(),
        RecoveryOptions { force: false },
    )
    .unwrap();
    assert!(!report.recovered);
    assert!(report.external_change);
    // 用户的 proxy.corp:7890 一个字不动。
    let active = rig.backend.active_map();
    assert_eq!(string_of(active.get("HTTPProxy")), "proxy.corp");
    assert_eq!(int_of(active.get("HTTPPort"), 0), 7890);
}

// -- 10. watchdog 租约（launchd restart 竞争防护） ----------------------------------

#[test]
fn watchdog_lease_prevents_double_watchdog_after_restart() {
    let rig = TestRig::new("lease-restart");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    let generation = txn.payload().generation;

    // launchd 重启前的 watchdog（pid 2000）持有租约后死亡。
    rig.process.alive(2000, 990.0);
    assert!(
        rig.journal()
            .acquire_watchdog_lease(
                2000,
                Some(990.0),
                generation,
                8.0,
                rig.clock.as_ref(),
                rig.process.as_ref()
            )
            .unwrap()
    );
    rig.process.kill(2000);

    // launchd 重启出的新 watchdog（同 generation）可以立刻接管（旧持有者已死）。
    rig.process.alive(2001, 995.0);
    assert!(
        rig.journal()
            .acquire_watchdog_lease(
                2001,
                Some(995.0),
                generation,
                8.0,
                rig.clock.as_ref(),
                rig.process.as_ref()
            )
            .unwrap()
    );
    // 第二个并发 watchdog 拿不到。
    rig.process.alive(2002, 995.0);
    assert!(
        !rig.journal()
            .acquire_watchdog_lease(
                2002,
                Some(995.0),
                generation,
                8.0,
                rig.clock.as_ref(),
                rig.process.as_ref()
            )
            .unwrap()
    );
    // owner 推进 generation 后（新事务），旧 generation 的 acquire 失败（过期 writer）。
    rig.journal()
        .update(generation, rig.clock.now(), |payload| {
            payload.generation += 1;
        })
        .unwrap();
    assert!(
        !rig.journal()
            .acquire_watchdog_lease(
                2003,
                Some(995.0),
                generation,
                8.0,
                rig.clock.as_ref(),
                rig.process.as_ref()
            )
            .unwrap(),
        "stale generation must not acquire"
    );
}

#[test]
fn transaction_matches_applied_semantics() {
    // Python matches_applied：HTTP/HTTPS 指向我们 + 无 PAC → true；
    // PAC 事后启用 → false；SOCKS 接管后必须仍在。
    let rig = TestRig::new("matches");
    let mut txn = rig.open_transaction();
    txn.begin(rig.begin_plan()).unwrap();
    txn.apply().unwrap();
    let active = rig.backend.read_active().unwrap();
    assert!(txn.matches_applied(&active));
    rig.backend.enable_pac("http://pac/x");
    let active = rig.backend.read_active().unwrap();
    assert!(!txn.matches_applied(&active), "late PAC is foreign");
    rig.backend
        .set_active("ProxyAutoConfigEnable", serde_json::json!(0));
    let active = rig.backend.read_active().unwrap();
    assert!(txn.matches_applied(&active));
}

#[test]
fn failed_transaction_with_complete_rollback_can_reopen_without_deadlock() {
    let rig = TestRig::new("failed-reopen");
    rig.process.alive(std::process::id(), 900.0);
    // 第一次尝试因 verify 失败而完整回滚（模拟系统生效代理被外部工具占住）。
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        txn.apply().unwrap();
        rig.backend.disable_all();
        rig.backend.set_active("HTTPEnable", serde_json::json!(1));
        rig.backend
            .set_active("HTTPProxy", serde_json::json!("127.0.0.1"));
        rig.backend.set_active("HTTPPort", serde_json::json!(7890));
        let err = txn.activate(None).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("effective http=127.0.0.1:7890"),
            "detail={msg}"
        );
        assert_eq!(txn.phase(), Phase::Failed);
    }

    let failed_payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert!(failed_payload.is_cleanly_rolled_back_failure());
    assert!(failed_payload.is_terminal());

    // 即使同一活进程仍作为上次失败的 owner，也不应死锁报 ActiveTransactionOwned。
    let mut next_txn =
        SystemProxyTransaction::open(rig.journal_path(), rig.backend.clone(), rig.ctx()).unwrap();
    next_txn.begin(rig.begin_plan()).unwrap();
    assert_eq!(next_txn.payload().generation, 2);
    next_txn.apply().unwrap();
    next_txn.activate(None).unwrap();
    assert_eq!(next_txn.phase(), Phase::Active);
}

#[test]
fn failed_transaction_with_incomplete_rollback_still_blocks_open() {
    let rig = TestRig::new("failed-incomplete");
    rig.process.alive(std::process::id(), 900.0);
    rig.backend.fail_verb_on_nth("-setwebproxy", 2);
    rig.backend.fail_verb_on_nth("-setsecurewebproxystate", 3);
    {
        let mut txn = rig.open_transaction();
        txn.begin(rig.begin_plan()).unwrap();
        assert!(txn.apply().is_err());
    }
    let payload = rig.journal().load(rig.clock.now()).unwrap().unwrap();
    assert_eq!(payload.phase, "failed");
    assert!(!payload.is_cleanly_rolled_back_failure());
    assert!(!payload.is_terminal());

    let reopen = SystemProxyTransaction::open(rig.journal_path(), rig.backend.clone(), rig.ctx());
    assert!(matches!(
        reopen.unwrap_err(),
        qioqio_platform::PlatformError::ActiveTransactionOwned(_)
    ));
}
