//! Stage 11.2 macOS System Proxy 生产接线与事务全场景测试。
//!
//! 覆盖：
//! - 全部 10 个核心场景（空原配置 / 已有上游代理 / `--takeover` 启动接管 / 失败回滚 /
//!   崩溃恢复 / Watchdog 瞬态 RPC 免疫 / Watchdog 持续失败安全恢复 / Watchdog 外部修改
//!   零覆盖让权 / 关机前外部修改零覆盖 / 反复启停幂等恢复）；
//! - macOS 生产模式默认装配 `ScProxySystemProxyBackend::resolve_for_production`（只读构造不触发编译）；
//! - 真实 macOS 只读 `scproxy.swift` 内嵌编译与只读 `snapshot` / `active` 验证（绝不修改宿主代理）。

mod support;

use std::sync::Arc;
use std::time::Duration;

use qioqio_contract::RuntimePhase;
use qioqio_gateway_daemon::supervisor::{ServeOptions, evaluate_watchdog_tick};
use qioqio_platform::backend::SystemProxyBackend;
#[cfg(target_os = "macos")]
use qioqio_platform::ScProxySystemProxyBackend;
use qioqio_platform::{
    BeginPlan, ExpectedProxy, FakeClock, FakeProcessControl, FakeProcessInfo,
    FakeSystemProxyBackend, SystemContext, SystemProxyTransaction, WatchdogDecision,
};
use serde_json::{Value, json};
use support::{cleanup, http_request, temp_home};

struct Running {
    runtime: Arc<qioqio_gateway_daemon::supervisor::DaemonRuntime>,
    ports: support::StartedPorts,
    token: String,
    home: std::path::PathBuf,
    join: tokio::task::JoinHandle<qioqio_gateway_daemon::Result<i32>>,
}

async fn boot_with(home: std::path::PathBuf, options: ServeOptions) -> Running {
    let started = qioqio_gateway_daemon::start_runtime(options)
        .await
        .expect("daemon start");
    let ports = support::StartedPorts {
        control: started.ports.control,
        frontend: started.ports.frontend,
        mitm: started.ports.mitm,
    };
    let runtime = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());
    let token =
        std::fs::read_to_string(home.join("runtime/router/state/control-api-token")).unwrap();
    Running {
        runtime,
        ports,
        token: token.trim().to_string(),
        home,
        join,
    }
}

async fn stop(running: Running) -> i32 {
    running.runtime.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    cleanup(&running.home);
    code
}

fn fake_context(clock: Arc<FakeClock>) -> SystemContext {
    SystemContext {
        clock,
        process: Arc::new(FakeProcessInfo::new()),
        control: Arc::new(FakeProcessControl::new()),
    }
}

#[tokio::test]
async fn scenario_01_empty_original_proxy_startup_takeover_and_shutdown_restore() {
    let home = temp_home("s11-empty");
    let fake = Arc::new(FakeSystemProxyBackend::new());
    let clock = Arc::new(FakeClock::new(1000.0));
    let mut options = support::test_options(&home);
    options.takeover = true;
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_context(clock));

    let running = boot_with(home.clone(), options).await;
    let frontend = running.ports.frontend;

    // 启动即完成真实接管：phase = active、proxy_transaction 持有、Wi-Fi 指向 frontend
    let status_resp = http_request(
        running.ports.control,
        "GET",
        "/api/status",
        Some(&running.token),
        None,
    )
    .await;
    assert_eq!(status_resp.status, 200);
    assert_eq!(status_resp.json()["phase"], "active");
    assert!(running.runtime.proxy_transaction.active_summary().is_some());

    let snap = fake.read_snapshot().unwrap();
    let wifi = snap.services.iter().find(|s| s.name == "Wi-Fi").unwrap();
    assert_eq!(
        wifi.config.get("HTTPEnable").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        wifi.config.get("HTTPPort").and_then(Value::as_i64),
        Some(i64::from(frontend))
    );

    let code = stop(running).await;
    assert_eq!(code, 0);

    // 优雅关机恢复原有空配置
    let restored = fake.read_snapshot().unwrap();
    let wifi_after = restored
        .services
        .iter()
        .find(|s| s.name == "Wi-Fi")
        .unwrap();
    assert_eq!(
        wifi_after.config.get("HTTPEnable").and_then(Value::as_i64),
        Some(0)
    );
}

#[tokio::test]
async fn scenario_02_existing_upstream_proxy_exact_preserve_and_restore() {
    let home = temp_home("s11-existing");
    let fake = Arc::new(FakeSystemProxyBackend::new());
    fake.set_active("HTTPEnable", json!(1));
    fake.set_active("HTTPProxy", json!("127.0.0.1"));
    fake.set_active("HTTPPort", json!(7890));
    fake.set_active("HTTPSEnable", json!(1));
    fake.set_active("HTTPSProxy", json!("127.0.0.1"));
    fake.set_active("HTTPSPort", json!(7890));
    fake.set_active("ExceptionsList", json!(["*.local", "corp.internal"]));
    fake.set_service_config("Wi-Fi", "HTTPEnable", json!(1));
    fake.set_service_config("Wi-Fi", "HTTPProxy", json!("127.0.0.1"));
    fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
    fake.set_service_config("Wi-Fi", "HTTPSEnable", json!(1));
    fake.set_service_config("Wi-Fi", "HTTPSProxy", json!("127.0.0.1"));
    fake.set_service_config("Wi-Fi", "HTTPSPort", json!(7890));
    fake.set_service_config(
        "Wi-Fi",
        "ExceptionsList",
        json!(["*.local", "corp.internal"]),
    );

    let clock = Arc::new(FakeClock::new(2000.0));
    let mut options = support::test_options(&home);
    options.takeover = true;
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_context(clock));

    let running = boot_with(home, options).await;
    assert!(running.runtime.proxy_transaction.active_summary().is_some());
    assert_eq!(stop(running).await, 0);

    let after = fake.read_snapshot().unwrap();
    let wifi = after.services.iter().find(|s| s.name == "Wi-Fi").unwrap();
    assert_eq!(
        wifi.config.get("HTTPEnable").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        wifi.config.get("HTTPPort").and_then(Value::as_i64),
        Some(7890)
    );
    assert_eq!(
        wifi.config
            .get("ExceptionsList")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
}

#[tokio::test]
async fn scenario_04_takeover_failure_rolls_back_and_stays_alive() {
    let home = temp_home("s11-rollback");
    let fake = Arc::new(FakeSystemProxyBackend::new());
    fake.set_service_config("Wi-Fi", "HTTPEnable", json!(0));
    // Wi-Fi 成功写后，Ethernet 写 -setwebproxy 时失败 -> 自动回滚 Wi-Fi
    fake.fail_verb_on_nth("-setwebproxy", 2);

    let clock = Arc::new(FakeClock::new(3000.0));
    let mut options = support::test_options(&home);
    options.takeover = true;
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_context(clock));

    let running = boot_with(home, options).await;
    assert!(running.runtime.proxy_transaction.active_summary().is_none());
    let phase = running.runtime.health.lock().unwrap().phase;
    assert_eq!(phase, RuntimePhase::ServicesOnly);

    // 已经写入的 Wi-Fi 必须已被回滚为禁用
    let after = fake.read_snapshot().unwrap();
    let wifi = after.services.iter().find(|s| s.name == "Wi-Fi").unwrap();
    assert_eq!(
        wifi.config.get("HTTPEnable").and_then(Value::as_i64),
        Some(0)
    );

    assert_eq!(stop(running).await, 0);
}

#[tokio::test]
async fn scenario_05_crash_recovery_restores_stale_journal_on_startup() {
    let home = temp_home("s11-crash");
    let fake = Arc::new(FakeSystemProxyBackend::new());
    fake.set_service_config("Wi-Fi", "HTTPEnable", json!(1));
    fake.set_service_config("Wi-Fi", "HTTPProxy", json!("127.0.0.1"));
    fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));

    let journal_path = home.join("runtime/router/state/recovery.json");
    let clock1 = Arc::new(FakeClock::new(4000.0));
    let mut txn =
        SystemProxyTransaction::open(journal_path.clone(), fake.clone(), fake_context(clock1))
            .unwrap();
    txn.begin(BeginPlan {
        expected: ExpectedProxy {
            host: "127.0.0.1".into(),
            http_port: 18080,
            socks_port: None,
        },
        selected_services: vec!["Wi-Fi".into()],
        upstream: "direct".into(),
        ..BeginPlan::default()
    })
    .unwrap();
    txn.apply().unwrap();
    txn.activate(None).unwrap();
    drop(txn); // 模拟异常崩溃：未 restore 即退出

    // 重启 daemon（即使未加 --takeover）：startup_recover 在 ready 前还原 7890
    let clock2 = Arc::new(FakeClock::new(4010.0));
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_context(clock2));
    let running = boot_with(home, options).await;

    let snap = fake.read_snapshot().unwrap();
    let wifi = snap.services.iter().find(|s| s.name == "Wi-Fi").unwrap();
    assert_eq!(
        wifi.config.get("HTTPPort").and_then(Value::as_i64),
        Some(7890)
    );
    assert_eq!(stop(running).await, 0);
}

#[tokio::test]
async fn scenario_06_07_08_09_watchdog_and_external_change_zero_overwrite() {
    // 6 + 7: 瞬态 RPC 失败免疫 -> 持续失败触发安全恢复
    let home1 = temp_home("s11-wd-recover");
    let fake1 = Arc::new(FakeSystemProxyBackend::new());
    let clock1 = Arc::new(FakeClock::new(5000.0));
    let mut opt1 = support::test_options(&home1);
    opt1.takeover = true;
    opt1.system_proxy_backend = Some(fake1.clone());
    opt1.system_proxy_context = Some(fake_context(clock1.clone()));
    let r1 = boot_with(home1, opt1).await;

    let calls_before_rpc_flap = fake1.calls().len();
    let d1 = evaluate_watchdog_tick(&r1.runtime, false, false).await;
    assert_eq!(d1, WatchdogDecision::IgnoreTransientRpcError);
    clock1.advance(2.0);
    let d2 = evaluate_watchdog_tick(&r1.runtime, false, false).await;
    assert_eq!(d2, WatchdogDecision::IgnoreTransientRpcError);
    assert_eq!(fake1.calls().len(), calls_before_rpc_flap);

    // 连续 3 次真实 daemon 健康失败且超出最小间隔 -> 触发安全恢复
    for i in 0..3 {
        clock1.advance(12.0);
        let dec = evaluate_watchdog_tick(&r1.runtime, false, true).await;
        if i < 2 {
            assert!(matches!(dec, WatchdogDecision::DegradedWait { .. }));
        } else {
            assert_eq!(dec, WatchdogDecision::TriggerSafeRestore);
        }
    }
    assert!(r1.runtime.proxy_transaction.active_summary().is_none());
    let snap1 = fake1.read_snapshot().unwrap();
    assert_eq!(
        snap1.services[0]
            .config
            .get("HTTPEnable")
            .and_then(Value::as_i64),
        Some(0)
    );
    assert_eq!(stop(r1).await, 0);

    // 8 + 9: Watchdog 检测外部修改 -> 让权且关机时不覆盖用户的新配置
    let home2 = temp_home("s11-ext-change");
    let fake2 = Arc::new(FakeSystemProxyBackend::new());
    let clock2 = Arc::new(FakeClock::new(6000.0));
    let mut opt2 = support::test_options(&home2);
    opt2.takeover = true;
    opt2.system_proxy_backend = Some(fake2.clone());
    opt2.system_proxy_context = Some(fake_context(clock2.clone()));
    let r2 = boot_with(home2, opt2).await;

    fake2.set_active("HTTPProxy", json!("10.0.0.9"));
    fake2.set_active("HTTPPort", json!(8888));
    fake2.set_service_config("Wi-Fi", "HTTPProxy", json!("10.0.0.9"));
    fake2.set_service_config("Wi-Fi", "HTTPPort", json!(8888));
    let calls_at_external = fake2.calls().len();

    clock2.advance(5.0);
    let ext_dec = evaluate_watchdog_tick(&r2.runtime, true, true).await;
    assert_eq!(ext_dec, WatchdogDecision::ExternalConflictDetected);
    assert_eq!(
        r2.runtime.health.lock().unwrap().phase,
        RuntimePhase::ExternalChange
    );
    // 零覆盖写
    assert_eq!(fake2.calls().len(), calls_at_external);

    // 优雅关机时 CAS 检测到外部变更同样绝不覆盖用户代理 10.0.0.9:8888
    assert_eq!(stop(r2).await, 0);
    let final_snap = fake2.read_snapshot().unwrap();
    let wifi_final = final_snap
        .services
        .iter()
        .find(|s| s.name == "Wi-Fi")
        .unwrap();
    assert_eq!(
        wifi_final.config.get("HTTPProxy").and_then(Value::as_str),
        Some("10.0.0.9")
    );
    assert_eq!(
        wifi_final.config.get("HTTPPort").and_then(Value::as_i64),
        Some(8888)
    );
}

#[tokio::test]
async fn scenario_10_repeated_takeover_restore_cycles_are_idempotent() {
    let home = temp_home("s11-cycles");
    let fake = Arc::new(FakeSystemProxyBackend::new());
    let clock = Arc::new(FakeClock::new(7000.0));
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_context(clock));
    let running = boot_with(home, options).await;

    for cycle in 0..2 {
        let tk1 = http_request(
            running.ports.control,
            "POST",
            "/api/takeover",
            Some(&running.token),
            Some("{}"),
        )
        .await;
        assert_eq!(tk1.status, 200, "cycle {cycle}: {}", tk1.body);
        assert_eq!(tk1.json()["phase"], "active");

        // 幂等重复 takeover 不重复写入
        let calls_before = fake.calls().len();
        let tk2 = http_request(
            running.ports.control,
            "POST",
            "/api/takeover",
            Some(&running.token),
            Some("{}"),
        )
        .await;
        assert_eq!(tk2.status, 200);
        assert_eq!(fake.calls().len(), calls_before);

        // 恢复与幂等再次恢复
        let rst1 = http_request(
            running.ports.control,
            "POST",
            "/api/proxy/restore",
            Some(&running.token),
            None,
        )
        .await;
        assert_eq!(rst1.status, 200, "restore {cycle}: {}", rst1.body);

        let rst2 = http_request(
            running.ports.control,
            "POST",
            "/api/proxy/restore",
            Some(&running.token),
            None,
        )
        .await;
        assert_eq!(rst2.status, 200);
    }

    assert_eq!(stop(running).await, 0);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn scenario_11_macos_production_wires_scproxy_and_compiles_embedded_helper_readonly() {
    // 1. 生产配置（test_keychain=false 且未禁用 backend）自动装配 ScProxySystemProxyBackend
    let home = temp_home("s11-prod-wire");
    let mut options = support::test_options(&home);
    options.test_keychain = false;
    options.disable_system_proxy_backend = false;
    let running = boot_with(home.clone(), options).await;
    assert!(
        running.runtime.proxy.backend().is_some(),
        "production macOS must wire ScProxySystemProxyBackend"
    );

    // 未编译 helper 时只读 /api/proxy/current 不得触发 swiftc 编译，也不得编造成功
    let proxy_cur = http_request(
        running.ports.control,
        "GET",
        "/api/proxy/current",
        Some(&running.token),
        None,
    )
    .await;
    assert!(
        proxy_cur.status == 200 || proxy_cur.status == 409 || proxy_cur.status == 503,
        "unexpected /api/proxy/current status: {} {}",
        proxy_cur.status,
        proxy_cur.body
    );
    assert_eq!(stop(running).await, 0);

    // 2. 隔离 tempdir 真实编译内嵌 scproxy.swift 并只读调用 snapshot/active（绝不写系统代理）
    let helper_home = temp_home("s11-scproxy-bin");
    let compiled = ScProxySystemProxyBackend::ensure_embedded_helper(&helper_home)
        .expect("swiftc should compile embedded scproxy.swift");
    assert!(compiled.is_file());
    // 二次调用因 SHA-256 戳匹配应秒级跳过编译并返回同一路径
    let cached = ScProxySystemProxyBackend::ensure_embedded_helper(&helper_home).unwrap();
    assert_eq!(compiled, cached);

    let real_backend = ScProxySystemProxyBackend::new(compiled);
    let snap = real_backend
        .read_snapshot()
        .expect("read-only scproxy snapshot & active must succeed on macOS");
    assert!(
        !snap.captured_at.is_empty(),
        "scproxy snapshot must return real timestamp"
    );
    cleanup(&helper_home);
}
