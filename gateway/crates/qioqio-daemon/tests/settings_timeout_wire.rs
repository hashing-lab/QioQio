//! t-settings-wire 集成测试：settings.timeout 经 supervisor 真实派生
//! `GatewayConfig.timeouts`（配置传递 + 消费点取值 + PATCH 启动快照语义）。
//!
//! 断言面（acceptance 对齐）：
//! 1. 预置 `settings.json {"timeout": 7}` 启动 → supervisor 存下的
//!    `listeners.config_template`（传给 bind_gateway 的同一份 GatewayConfig）
//!    `timeouts.upstream_connect == 7s`（收紧方向真实生效），
//!    head/mitm_handshake 保持历史默认；
//! 2. `GET /api/settings` 回显 timeout 与持久化及网关接线一致；
//! 3. `PATCH {"timeout": 9}` → 持久化 + 回显，但运行时 gateway 仍是启动
//!    快照（**无热重载**）→ 重启同一 home 后 upstream_connect == 9s
//!    （「PATCH 后下次 daemon 启动生效」的行为披露）；
//! 4. 默认 settings（无 settings.json，timeout=30）→ `Timeouts::default()`
//!    零回归。
//!
//! 硬边界（与全部既有 daemon 集成测试一致）：临时 QIOQIO_HOME + 临时端口
//! （ephemeral）+ 内存 Keychain + Fake SystemProxy backend；绝不触碰真实
//! 系统设置/Keychain，也不 kill 18080-18082 的既有进程。

mod support;

use std::sync::Arc;
use std::time::Duration;

use qioqio_gateway_daemon::supervisor::DaemonRuntime;
use qioqio_gateway::config::Timeouts;
use serde_json::{Value, json};

use support::{cleanup, http_request, temp_home};

/// 测试上下文（同 control_api.rs / takeover_recovery.rs 的 Running；
/// home 由调用方持有——重启用例复用同一目录）。
struct Running {
    runtime: Arc<DaemonRuntime>,
    ports: support::StartedPorts,
    token: String,
    join: tokio::task::JoinHandle<qioqio_gateway_daemon::Result<i32>>,
}

impl Running {
    fn port(&self) -> u16 {
        self.ports.control
    }

    fn token(&self) -> &str {
        &self.token
    }
}

async fn boot_at(home: std::path::PathBuf) -> Running {
    let options = support::test_options(&home);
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
        join,
    }
}

/// 优雅停机（**不清理 home**：重启用例要复用同一 home；结束由调用方 cleanup）。
async fn stop(running: Running) -> i32 {
    running.runtime.request_shutdown();
    // 解构拿出 join / runtime：join 完成后显式丢弃最后的 runtime 引用，
    // 保证 InstanceLock（flock）在重启用例 boot 前释放。
    let Running {
        runtime,
        join,
        ports: _,
        token: _,
    } = running;
    let code = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    drop(runtime);
    code
}

/// supervisor 传给 bind_gateway 的同一份 GatewayConfig 的超时窗口
/// （frontend/mitm 消费点读取的就是这份值）。
fn gateway_timeouts(runtime: &DaemonRuntime) -> Timeouts {
    let listeners = runtime.listeners.lock().unwrap();
    listeners
        .config_template
        .as_ref()
        .expect("gateway bound → config_template present")
        .timeouts
        .clone()
}

fn saved_settings(home: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(home.join("settings.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn settings_timeout_flows_into_gateway_timeouts_and_applies_next_start() {
    // 1) 预置 timeout=7（serde default 补齐其余字段）→ 启动即派生 7s。
    let home = temp_home("settings-wire");
    std::fs::write(home.join("settings.json"), "{\"timeout\": 7}\n").unwrap();
    let running = boot_at(home.clone()).await;

    let timeouts = gateway_timeouts(&running.runtime);
    assert_eq!(
        timeouts.upstream_connect,
        Duration::from_secs(7),
        "timeout=7 → upstream_connect 7s（收紧方向真实生效，消费点 frontend UpstreamConnector）"
    );
    assert_eq!(
        timeouts.head,
        Timeouts::default().head,
        "head 保持 gateway 历史默认（不在「上游超时」语义内）"
    );
    assert_eq!(
        timeouts.mitm_handshake,
        Timeouts::default().mitm_handshake,
        "mitm_handshake 保持 gateway 历史默认"
    );

    // 2) GET 回显与持久化、网关接线一致（acceptance #3）。
    let response = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["timeout"], 7);
    assert_eq!(saved_settings(&home)["timeout"], 7);

    // 3) PATCH timeout=9：持久化 + 回显，但 gateway 是启动快照——运行时不
    //    变（「需重启生效」的行为面披露）。
    let response = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(&json!({"timeout": 9}).to_string()),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["timeout"], 9);
    assert_eq!(
        gateway_timeouts(&running.runtime).upstream_connect,
        Duration::from_secs(7),
        "gateway config 是启动快照：PATCH 不热重载，运行时窗口不变"
    );
    assert_eq!(saved_settings(&home)["timeout"], 9, "PATCH 已持久化");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");

    // 4) 重启同一 home：9s 派生值真实生效（PATCH 下次 daemon 启动生效）。
    let rebooted = boot_at(home.clone()).await;
    assert_eq!(
        gateway_timeouts(&rebooted.runtime).upstream_connect,
        Duration::from_secs(9),
        "重启后 settings.timeout=9 派生 upstream_connect=9s"
    );
    let code = stop(rebooted).await;
    assert_eq!(code, 0, "graceful exit");
    cleanup(&home);
}

#[tokio::test]
async fn default_settings_keep_gateway_timeout_defaults() {
    // 无 settings.json → SettingsDocument::default()（timeout=30）
    // → 与既有 Timeouts::default() 完全一致（默认行为零回归）。
    let home = temp_home("settings-wire-default");
    let running = boot_at(home.clone()).await;
    assert_eq!(
        gateway_timeouts(&running.runtime),
        Timeouts::default(),
        "default settings (timeout=30) must derive historical Timeouts::default()"
    );
    let response = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["timeout"], 30);
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
    cleanup(&home);
}
