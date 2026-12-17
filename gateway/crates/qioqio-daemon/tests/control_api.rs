//! Control API 集成测试：真实起 daemon（临时 QIOQIO_HOME + 临时端口 +
//! 内存 Keychain），raw HTTP 验证 health 形状、token 强制、501 信封、
//! config 原子写与 0600、SSE 心跳与续传、单实例锁与优雅退出。
//! 绝不触碰真实系统设置/Keychain。

mod support;

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use qioqio_gateway_daemon::supervisor::{DaemonRuntime, ResolvedPorts};
use serde_json::{Value, json};

use support::{
    ArcRuntime, StartedPorts, cleanup, http_request, http_request_with_headers,
    http_request_with_host, sse_connect, temp_home,
};

/// 测试上下文：runtime + 端口 + token + home + 真实主循环句柄。
struct Running {
    runtime: ArcRuntime,
    ports: StartedPorts,
    token: String,
    home: std::path::PathBuf,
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

async fn boot(tag: &str) -> Running {
    let home = temp_home(tag);
    let options = support::test_options(&home);
    boot_with(home, options).await
}

/// 以给定选项启动（测试注入 backend / 生产形状用例走这里）。
async fn boot_with(
    home: std::path::PathBuf,
    options: qioqio_gateway_daemon::supervisor::ServeOptions,
) -> Running {
    let started = qioqio_gateway_daemon::start_runtime(options)
        .await
        .expect("daemon start");
    let runtime = ArcRuntime(started.runtime.clone());
    let ports = StartedPorts {
        control: started.ports.control,
        frontend: started.ports.frontend,
        mitm: started.ports.mitm,
    };
    // 真实主循环（Control accept loop + 信号 + 监督任务）。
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
    running.runtime.0.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    cleanup(&running.home);
    code
}

fn file_mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn health_is_anonymous_with_contract_shape() {
    let running = boot("health").await;
    let response = http_request(running.port(), "GET", "/api/health", None, None).await;
    assert_eq!(response.status, 200, "anonymous health: {}", response.body);
    assert_eq!(
        response.header("X-QioQio-Contract"),
        Some("1"),
        "contract header present"
    );
    let body = response.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "qioqio-daemon");
    assert!(body["pid"].as_u64().is_some());
    assert!(
        body["checked_at"].as_f64().is_some(),
        "checked_at snake_case"
    );
    assert_eq!(body["contractVersion"], 1);
    assert!(body["summary"].is_object());
    assert_eq!(body["summary"]["phase"], "services_only");
    // token 文件 0600。
    let token_file = running.home.join("runtime/router/state/control-api-token");
    assert_eq!(file_mode(&token_file), 0o600, "token file must be 0600");
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// Host 门 fail-closed（t-host-header）：缺失 / 无端口 / 错主机一律 403，
/// 绝不放行（原实现在 Host 头缺失/无端口时 fail-open 回 200）。
#[tokio::test]
async fn host_header_gate_is_fail_closed() {
    let running = boot("host-gate").await;
    let port = running.port();

    // 无 Host 头（HTTP/1.1；hyper 解析层不拦，会打到 handle_request）。
    let response = http_request_with_host(port, "GET", "/api/health", None, None, None).await;
    assert_eq!(
        response.status, 403,
        "no Host must be rejected: {response:?}"
    );
    let body = response.json();
    assert_eq!(body["error"], "bad_request");
    assert_eq!(
        body["detail"],
        "host header must match the loopback control port"
    );
    assert_eq!(body["contractVersion"], 1);

    // Host 无端口（隐含 80；control 端口合法下界 1024）。
    let response =
        http_request_with_host(port, "GET", "/api/health", Some("127.0.0.1"), None, None).await;
    assert_eq!(response.status, 403, "portless Host must be rejected");
    assert_eq!(response.json()["error"], "bad_request");

    // 端口对但主机不对（DNS rebinding 形状）。
    let response =
        http_request_with_host(port, "GET", "/api/health", Some("evil.example"), None, None).await;
    assert_eq!(response.status, 403, "wrong host must be rejected");

    // `localhost:{port}` 与 `127.0.0.1:{port}` 都合法 → 200。
    let localhost = format!("localhost:{port}");
    let loopback = format!("127.0.0.1:{port}");
    for host in [localhost.as_str(), loopback.as_str()] {
        let response =
            http_request_with_host(port, "GET", "/api/health", Some(host), None, None).await;
        assert_eq!(response.status, 200, "host {host} must pass");
        assert_eq!(response.json()["status"], "ok");
    }

    // Host 门是 handle_request 第一步：无 Host 打需 token 的路由也是 403
    // （不是 401 —— 止步于 Host 门，先于鉴权）。
    let response = http_request_with_host(
        port,
        "GET",
        "/api/status",
        None,
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(
        response.status, 403,
        "token alone must not bypass the host gate"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn token_is_enforced_on_every_non_health_route() {
    let running = boot("auth").await;
    // 无 token → 401 信封。
    let response = http_request(running.port(), "GET", "/api/status", None, None).await;
    assert_eq!(response.status, 401);
    let body = response.json();
    assert_eq!(body["error"], "unauthorized");
    assert_eq!(body["contractVersion"], 1);
    // 错 token → 401。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some("wrong-token"),
        None,
    )
    .await;
    assert_eq!(response.status, 401);
    // 正确 token → 200 RuntimeStatus。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    for key in [
        "gateway",
        "frontend",
        "socks",
        "mitm",
        "systemProxy",
        "upstream",
        "internet",
        "watchdog",
    ] {
        assert!(body[key].is_object(), "status.{key} present");
    }
    assert_eq!(body["phase"], "services_only");
    assert_eq!(body["gateway"]["state"], "ok");
    assert_eq!(body["frontend"]["state"], "ok");
    assert_eq!(body["mitm"]["state"], "ok");
    assert_eq!(body["socks"]["state"], "disabled");
    // frontend/mitm 端口是解析后的真实端口。
    assert_eq!(body["frontend"]["port"], running.ports.frontend as u64);
    assert_eq!(body["mitm"]["port"], running.ports.mitm as u64);
    // chunked body 拒绝。
    let response = http_request_with_headers(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        None,
        &[("Transfer-Encoding", "chunked")],
    )
    .await;
    assert_eq!(response.status, 400, "chunked rejected");
    // 非 JSON content-type 拒绝。
    let response = http_request_with_headers(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        None,
        &[("Content-Type", "text/plain")],
    )
    .await;
    assert_eq!(response.status, 400, "non-JSON content type rejected");
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn config_get_patch_atomic_0600_and_restart_required() {
    let running = boot("config").await;
    let config_file = running.home.join("config.json");
    assert_eq!(file_mode(&config_file), 0o600, "config.json must be 0600");

    // GET 形状。
    let response = http_request(
        running.port(),
        "GET",
        "/api/config",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["ports"]["control"], 18082);
    assert_eq!(body["upstream"]["url"], "auto");
    assert!(body["ingress"].is_array());
    assert_eq!(body["launchAtLogin"], false);

    // PATCH launchAtLogin → 200 + 落盘。
    let response = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(&json!({"launchAtLogin": true}).to_string()),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_file).unwrap()).unwrap();
    assert_eq!(saved["launchAtLogin"], true);
    assert_eq!(file_mode(&config_file), 0o600, "still 0600 after save");

    // PATCH 非法端口 → 400 invalid_config（detail 带冲突码）。
    let bad_ports = json!({
        "ports": {"frontend": 18080, "mitm": 18081, "gateway": 80, "control": 18082,
                  "socks": 18083, "launchPool": [18100, 18199], "upstream": "auto"}
    });
    let response = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(&bad_ports.to_string()),
    )
    .await;
    assert_eq!(response.status, 400);
    assert_eq!(response.json()["error"], "invalid_config");
    assert!(
        response.json()["detail"]
            .as_str()
            .unwrap()
            .contains("port_range")
    );

    // PATCH 冲突端口 → 400（port_conflict）。
    let conflict_ports = json!({
        "ports": {"frontend": 18080, "mitm": 18080, "gateway": 8787, "control": 18082,
                  "socks": 18083, "launchPool": [18100, 18199], "upstream": "auto"}
    });
    let response = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(&conflict_ports.to_string()),
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(
        response.json()["detail"]
            .as_str()
            .unwrap()
            .contains("port_conflict")
    );

    // PATCH 可用但需重启的端口 → 409 restart_required（已保存）。
    let changed_ports = json!({
        "ports": {"frontend": 18090, "mitm": 18091, "gateway": 8787, "control": 18082,
                  "socks": 18083, "launchPool": [18100, 18199], "upstream": "auto"}
    });
    let response = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(&changed_ports.to_string()),
    )
    .await;
    assert_eq!(response.status, 409);
    assert_eq!(response.json()["error"], "restart_required");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_file).unwrap()).unwrap();
    assert_eq!(
        saved["ports"]["frontend"], 18090,
        "port change persisted for next start"
    );
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn settings_get_patch_roundtrip() {
    let running = boot("settings").await;
    let response = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    for key in [
        "launchAtLogin",
        "closeBehavior",
        "appearance",
        "menubarIcon",
        "ingress",
        "ports",
        "storeBodies",
        "logRetention",
        "redact",
        "devMode",
        "timeout",
        "retries",
        "concurrency",
        "telemetry",
        "httpsInspection",
    ] {
        assert!(
            body.get(key).is_some(),
            "settings.{key} present: {}",
            response.body
        );
    }
    // 开发模式默认关（默认记录形状不变）。
    assert_eq!(body["devMode"], false);
    let settings_file = running.home.join("settings.json");

    let response = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(
            &json!({
                "redact": false,
                "devMode": true,
                "timeout": 45,
                "appearance": "dark"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    // PATCH 落盘后 settings.json 存在且 0600。
    assert_eq!(file_mode(&settings_file), 0o600, "settings.json 0600");
    let body = response.json();
    assert_eq!(body["redact"], false);
    assert_eq!(body["devMode"], true);
    assert_eq!(body["timeout"], 45);
    assert_eq!(body["appearance"], "dark");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(saved["redact"], false);
    assert_eq!(saved["devMode"], true, "devMode 持久化为 camelCase");

    let cream_res = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(&json!({ "appearance": "cream" }).to_string()),
    )
    .await;
    assert_eq!(cream_res.status, 200, "{}", cream_res.body);
    assert_eq!(cream_res.json()["appearance"], "cream");
    let saved_cream: Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(saved_cream["appearance"], "cream");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn dev_mode_detail_carries_full_request_response_and_list_stays_light() {
    // 开发模式（devMode）：gateway 的 FlowRecord.dev + 未截断正文经同一条
    // FlowSink 管线落到单条详情；列表保持纯元数据（开发模式正文不截断，
    // 列表带全文会随行数线性膨胀）。
    let running = boot("devmode").await;
    let runtime: &std::sync::Arc<DaemonRuntime> = &running.runtime.0;
    let bridge = runtime.flow_bridge();
    // 远超默认 64KiB 截断上限的正文，原样保留。
    let body = "x".repeat(200 * 1024);
    let record = qioqio_gateway::flow::FlowRecord {
        connection_id: "conn-dev-1".into(),
        listener: "mitm",
        kind: qioqio_contract::FlowKind::Http,
        endpoint_id: "anthropic-messages-bigmodel".into(),
        adapter: "anthropic_messages".into(),
        decision: "keep".into(),
        reason: "default".into(),
        selected_rule_id: "default".into(),
        rule_name: String::new(),
        trace: vec![],
        method: "POST".into(),
        host: "open.bigmodel.cn".into(),
        port: 443,
        path: "/api/anthropic/v1/messages".into(),
        app: "claude".into(),
        session_id: String::new(),
        original_model: "glm-5.3".into(),
        actual_model: String::new(),
        model_source: "keep".into(),
        provider: String::new(),
        fallback: None,
        request_modified: false,
        status: 200,
        streaming: true,
        ttft_ms: Some(323),
        first_event_ms: Some(340),
        duration_ms: 4200,
        bytes_to_upstream: body.len() as u64,
        bytes_to_client: 44_850,
        usage: None,
        outcome: qioqio_gateway::flow::FlowOutcome::Completed,
        detail: String::new(),
        request_body: Some(body.clone()),
        response_body: Some("event: message_start\ndata: {}\n\n".into()),
        dev: Some(qioqio_contract::DevCapture {
            query: Some("beta=1&api_key=abcd…5678".into()),
            upstream_url: "https://open.bigmodel.cn/api/anthropic/v1/messages?beta=1".into(),
            request_headers: vec![
                qioqio_contract::HeaderPair {
                    name: "authorization".into(),
                    value: "Bearer sk-a…7890".into(),
                },
                qioqio_contract::HeaderPair {
                    name: "anthropic-beta".into(),
                    value: "prompt-caching-2024-07-31".into(),
                },
            ],
            upstream_request_headers: vec![qioqio_contract::HeaderPair {
                name: "host".into(),
                value: "open.bigmodel.cn".into(),
            }],
            response_headers: vec![qioqio_contract::HeaderPair {
                name: "content-type".into(),
                value: "text/event-stream".into(),
            }],
        }),
        ..qioqio_gateway::flow::FlowRecord::default()
    };
    qioqio_gateway::flow::FlowSink::record(&bridge, record);

    // 列表：轻量。
    let response = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=10",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let list = response.json();
    let row = &list["requests"][0];
    assert_eq!(row["endpointId"], "anthropic-messages-bigmodel");
    assert_eq!(row["strategy"], "keep");
    assert_eq!(row["code"], 200);
    for absent in ["requestBody", "responseBody", "dev"] {
        assert!(
            row.get(absent).is_none(),
            "{absent} must not ride the list: {row}"
        );
    }
    assert!(
        response.body.len() < 4 * 1024,
        "列表不得携带正文：{} bytes",
        response.body.len()
    );

    // 单条：完整请求 + 完整响应 + dev 全字段。
    let request_id = row["id"].as_str().unwrap().to_string();
    let response = http_request(
        running.port(),
        "GET",
        &format!("/api/requests/{request_id}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let single = response.json();
    let request_body = single["requestBody"]
        .as_str()
        .expect("requestBody is a string");
    assert_eq!(request_body.len(), body.len(), "正文不被 64KiB 截断");
    assert_eq!(single["responseBody"], "event: message_start\ndata: {}\n\n");
    let dev = &single["dev"];
    assert_eq!(dev["reason"], "default", "{dev}");
    assert_eq!(dev["modelSource"], "keep");
    assert_eq!(dev["adapter"], "anthropic_messages");
    assert_eq!(dev["connectionId"], "conn-dev-1");
    assert_eq!(dev["listener"], "mitm");
    assert_eq!(dev["streaming"], true);
    assert_eq!(dev["firstEventMs"], 340);
    assert_eq!(dev["bytesToUpstream"], body.len() as u64);
    assert_eq!(dev["bytesToClient"], 44_850);
    assert_eq!(dev["query"], "beta=1&api_key=abcd…5678");
    assert_eq!(
        dev["upstreamUrl"],
        "https://open.bigmodel.cn/api/anthropic/v1/messages?beta=1"
    );
    assert_eq!(dev["requestHeaders"][0]["name"], "authorization");
    assert_eq!(dev["requestHeaders"][0]["value"], "Bearer sk-a…7890");
    assert_eq!(
        dev["requestHeaders"][1]["value"],
        "prompt-caching-2024-07-31"
    );
    assert_eq!(
        dev["upstreamRequestHeaders"][0]["value"],
        "open.bigmodel.cn"
    );
    assert_eq!(dev["responseHeaders"][0]["name"], "content-type");
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn unimplemented_contract_routes_return_501_envelope() {
    // 生产形状（backend=None；t-takeover-apply 起 `POST /api/takeover` 不再
    // 恒 501——其 501 只来自 backend 未接线，需在本形状下断言；
    // t-takeover-restore 起 proxy/restore|retake|conflict/resolve 同理，
    // GET /api/recovery 是纯 journal 只读视图、不再 501，见
    // takeover_recovery.rs 的 backend=None 用例）。Keychain 为惰性构造，
    // 本用例不做 Provider Key 操作，不触碰真实钥匙串。
    let home = temp_home("envelope");
    let mut options = support::test_options(&home);
    options.test_keychain = false;
    options.disable_system_proxy_backend = true;
    let running = boot_with(home, options).await;
    let cases: Vec<(&str, &str, Option<&str>)> = vec![
        ("GET", "/api/proxy/current", None),
        ("POST", "/api/takeover", Some("{}")),
        ("POST", "/api/proxy/restore", Some("{}")),
        ("POST", "/api/proxy/retake", Some("{}")),
        ("POST", "/api/proxy/conflict/resolve", Some("{}")),
    ];
    for (method, path, body) in cases {
        let response =
            http_request(running.port(), method, path, Some(running.token()), body).await;
        assert_eq!(response.status, 501, "{method} {path}: {}", response.body);
        assert_eq!(response.header("X-QioQio-Contract"), Some("1"));
        let body = response.json();
        assert_eq!(body["error"], "not_implemented", "{method} {path}");
        assert_eq!(body["contractVersion"], 1, "{method} {path}");
        assert!(body["detail"].is_string(), "{method} {path}");
    }
    // takeover 在 backend=None 下的 501 detail 是「未接线」而非「未实现链」。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    let parsed = response.json();
    let detail = parsed["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("not wired"),
        "backend-None takeover must report the wiring boundary: {detail}"
    );
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn proxy_current_echoes_preset_fake_active_and_backup_reads_journal() {
    let home = temp_home("proxyview");
    // 预置 active 的内存 Fake（显式注入；绝不触碰真实系统代理）。
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    fake.set_active("HTTPEnable", json!(1));
    fake.set_active("HTTPProxy", json!("127.0.0.1"));
    fake.set_active("HTTPPort", json!(18_080));
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    let running = boot_with(home, options).await;

    // GET /api/proxy/current：回显预置的 effective dictionary。
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/current",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.header("X-QioQio-Contract"), Some("1"));
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["current"]["HTTPEnable"], 1, "{}", response.body);
    assert_eq!(body["current"]["HTTPProxy"], "127.0.0.1");
    assert_eq!(body["current"]["HTTPPort"], 18_080);

    // 活视图：fake 再改，端点即时反映（无缓存）。
    fake.set_active("HTTPSEnable", json!(1));
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/current",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["current"]["HTTPSEnable"], 1);

    // 只读性证据：读端点全程不产生任何 networksetup 形状的 backend 调用。
    assert!(
        fake.calls().is_empty(),
        "read endpoints must not invoke backend verbs: {:?}",
        fake.calls()
    );

    // GET /api/proxy/backup：无事务 → 空/none 形状。
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["backup"], Value::Null, "{}", response.body);
    assert_eq!(body["journalPhase"], Value::Null);

    // 写一个真实事务 journal（begin → active）→ backup 返回快照。
    let journal = qioqio_platform::journal::RecoveryJournal::new(
        running.runtime.0.proxy.journal_path().to_owned(),
    );
    let frontend_port = running.ports.frontend;
    let payload = journal
        .begin(qioqio_platform::journal::JournalBegin {
            expected: qioqio_platform::journal::ExpectedProxy {
                host: "127.0.0.1".into(),
                http_port: frontend_port,
                socks_port: None,
            },
            selected_services: vec!["Wi-Fi".into()],
            snapshot: qioqio_platform::ProxySnapshot {
                captured_at: "2026-11-21T00:00:00Z".into(),
                active: serde_json::from_value(json!({
                    "HTTPEnable": 1,
                    "HTTPProxy": "127.0.0.1",
                    "HTTPPort": frontend_port,
                }))
                .unwrap(),
                services: vec![qioqio_platform::ServiceSnapshot {
                    name: "Wi-Fi".into(),
                    service_id: "svc-0".into(),
                    device: "en0".into(),
                    enabled: true,
                    protocol_enabled: true,
                    config: serde_json::from_value(json!({"HTTPEnable": 1})).unwrap(),
                }],
            },
            owner: qioqio_platform::journal::OwnerInfo::default(),
            now: 100.0,
            ..qioqio_platform::journal::JournalBegin::default()
        })
        .unwrap();
    journal
        .update(payload.generation, 110.0, |p| p.phase = "active".into())
        .unwrap();

    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["journalPhase"], "active");
    assert_eq!(body["backup"]["capturedAt"], "2026-11-21T00:00:00Z");
    assert_eq!(body["backup"]["active"]["HTTPProxy"], "127.0.0.1");
    assert_eq!(body["backup"]["active"]["HTTPPort"], frontend_port);
    assert_eq!(body["backup"]["services"][0]["name"], "Wi-Fi");
    assert_eq!(body["backup"]["services"][0]["serviceId"], "svc-0");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn proxy_current_default_fake_reports_initial_all_off_shape() {
    // 不显式注入：test_keychain 门自动造 Fake（supervisor 注入范式）。
    let running = boot("proxydefault").await;
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/current",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["current"]["HTTPEnable"], 0);
    assert_eq!(body["current"]["HTTPSEnable"], 0);
    assert_eq!(body["current"]["ExceptionsList"], json!(["*.local"]));
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn proxy_current_without_backend_is_501_and_backup_still_reads_journal() {
    // 生产形状：test_keychain=false 且无注入 → backend=None。
    // （SecurityCliKeychain 仅惰性构造，本用例不做任何 Provider Key 操作，
    // 全程不触碰真实 Keychain/系统代理。）
    let home = temp_home("proxyprod");
    let mut options = support::test_options(&home);
    options.test_keychain = false;
    options.disable_system_proxy_backend = true;
    let running = boot_with(home, options).await;

    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/current",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 501, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "not_implemented");
    assert_eq!(body["contractVersion"], 1);
    assert!(body["detail"].is_string());

    // backup 只读 journal 文件，不依赖 backend → none 形状可用。
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["backup"], Value::Null);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn takeover_dry_run_previews_without_any_write() {
    let home = temp_home("takendry");
    // 显式注入内存 Fake（硬约束：绝不构造真实后端/触碰系统设置）。
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    let running = boot_with(home, options).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    // POST /api/takeover {"dryRun":true} → 200 dryRun 形状。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"dryRun":true}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.header("X-QioQio-Contract"), Some("1"));
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["dryRun"], true, "{}", response.body);
    assert!(body["conflicts"].is_array(), "{}", response.body);
    // preview 含将接管的服务（Fake 初始态：Wi-Fi + Ethernet 均为 active）。
    assert_eq!(body["preview"]["services"], json!(["Wi-Fi", "Ethernet"]));
    assert_eq!(body["preview"]["listenHost"], "127.0.0.1");
    assert_eq!(
        body["preview"]["frontendPort"],
        running.ports.frontend as u64
    );
    assert_eq!(body["preview"]["mitmPort"], running.ports.mitm as u64);
    assert_eq!(body["preview"]["socks"], false);
    assert_eq!(body["preview"]["socksPort"], Value::Null);
    assert_eq!(
        body["preview"]["upstream"],
        Value::Null,
        "auto upstream 不编造"
    );

    // 验收①：dry-run 后 FakeBackend.calls() 无任何写动词（read_* 不记录，
    // 出现任何记录都意味着越界写）。
    assert!(
        fake.calls().is_empty(),
        "dry-run must not invoke backend verbs: {:?}",
        fake.calls()
    );
    // 验收②：journal 文件未被创建。
    assert!(
        !journal_file.exists(),
        "dry-run must not create the recovery journal"
    );
    // 系统态零变化（Fake effective dictionary 全关如初）。
    let active = fake.active_map();
    assert_eq!(active["HTTPEnable"], json!(0));
    assert_eq!(active["HTTPSEnable"], json!(0));
    assert_eq!(active["SOCKSEnable"], json!(0));

    // takeoverSocks:true → preview 带 socks 端口；SOCKS 前端本阶段不在本
    // daemon 手里 → conflicts 里如实给出台账条目（holder 未知 → null）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"dryRun":true,"takeoverSocks":true}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["dryRun"], true);
    assert_eq!(body["preview"]["socks"], true);
    assert_eq!(body["preview"]["socksPort"], 18_083);
    assert!(
        body["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["port"] == 18_083),
        "socks target not held by this daemon must be listed: {}",
        response.body
    );

    // 两轮 dry-run 后零副作用复核（正式 apply 链已接线——t-takeover-apply，
    // 其行为见 takeover_apply_* 用例；dry-run 自身仍绝不写）。
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!journal_file.exists());
    // 只读视图（proxy/backup）依旧无 journal。
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["journalPhase"], Value::Null);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn takeover_dry_run_reports_pac_conflict_instead_of_continuing() {
    let home = temp_home("takendrypac");
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    // 预置 effective 级 PAC（fake.rs enable_pac：绝不触碰真实系统）。
    fake.enable_pac("http://pac.example/proxy.pac");
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    let running = boot_with(home, options).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"dryRun":true}"#),
    )
    .await;
    assert_eq!(response.status, 409, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "pac_conflict", "{}", response.body);
    assert_eq!(body["contractVersion"], 1);
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("effective route"),
        "rejection reason must name the source: {detail}"
    );
    // 拒绝路径同样零副作用。
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!journal_file.exists());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");

    // service 级 PAC：持久化 config 启用 → 拒绝并点名服务。
    let home = temp_home("takendrypacsvc");
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    fake.set_service_config("Wi-Fi", "ProxyAutoConfigEnable", json!(1));
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    let running = boot_with(home, options).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"dryRun":true}"#),
    )
    .await;
    assert_eq!(response.status, 409, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "pac_conflict");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("Wi-Fi"),
        "service-level PAC must name the service: {detail}"
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(!journal_file.exists());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn takeover_without_backend_is_501_for_all_request_shapes() {
    // 生产形状（backend 未接线）：dryRun 预览与正式链（dryRun 缺席/false）
    // 都不伪装成功，也绝不产生 journal。
    let home = temp_home("takendryprod");
    let mut options = support::test_options(&home);
    options.test_keychain = false;
    options.disable_system_proxy_backend = true;
    options.system_proxy_backend = None;
    let running = boot_with(home, options).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    for body in [r#"{"dryRun":true}"#, "{}", r#"{"dryRun":false}"#] {
        let response = http_request(
            running.port(),
            "POST",
            "/api/takeover",
            Some(running.token()),
            Some(body),
        )
        .await;
        assert_eq!(response.status, 501, "body {body}: {}", response.body);
        let parsed = response.json();
        assert_eq!(parsed["error"], "not_implemented");
        assert_eq!(parsed["contractVersion"], 1);
        assert!(
            parsed["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("not wired"),
            "backend-None 501 must report the wiring boundary: {parsed}"
        );
        assert!(!journal_file.exists(), "no journal on the 501 path");
    }

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 事务上下文（FakeClock/FakeProcessInfo/FakeProcessControl；零系统写，
/// platform lib.rs 导出的注入字面量）。
fn fake_system_context() -> qioqio_platform::SystemContext {
    qioqio_platform::SystemContext {
        clock: std::sync::Arc::new(qioqio_platform::FakeClock::new(100.0)),
        process: std::sync::Arc::new(qioqio_platform::FakeProcessInfo::new()),
        control: std::sync::Arc::new(qioqio_platform::FakeProcessControl::new()),
    }
}

/// 以显式注入的内存 Fake + fake 事务上下文启动（绝不触碰真实系统代理）。
async fn boot_takeover(
    tag: &str,
    fake: &std::sync::Arc<qioqio_platform::FakeSystemProxyBackend>,
) -> Running {
    let home = temp_home(tag);
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake.clone());
    options.system_proxy_context = Some(fake_system_context());
    boot_with(home, options).await
}

/// t-takeover-apply 成功链 + 幂等 + 关机恢复（同一收尾代码覆盖
/// `POST /api/shutdown`、SIGTERM、SIGINT 三条关机路径）。
#[tokio::test]
async fn takeover_apply_full_chain_then_shutdown_restores() {
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_takeover("takeapply", &fake).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");
    let frontend_port = running.ports.frontend;

    // POST /api/takeover {} → 200 Applied 形状。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.header("X-QioQio-Contract"), Some("1"));
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["systemProxy"]["state"], "ok", "{}", response.body);
    assert_eq!(
        body["systemProxy"]["services"],
        json!(["Wi-Fi", "Ethernet"]),
        "{}",
        response.body
    );
    assert_eq!(body["phase"], "active");
    assert!(body.get("dryRun").is_none(), "{}", response.body);

    // 系统确实指向本 daemon frontend（本次运行的真实临时端口）。
    let active = fake.active_map();
    assert_eq!(active["HTTPProxy"], json!("127.0.0.1"));
    assert_eq!(active["HTTPSProxy"], json!("127.0.0.1"));
    assert_eq!(active["HTTPPort"], json!(frontend_port as i64));
    assert_eq!(active["HTTPSPort"], json!(frontend_port as i64));
    let calls_after_apply = fake.calls().len();
    assert!(calls_after_apply > 0, "apply must invoke backend verbs");

    // GET /api/status：phase=active + systemProxy ok。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["phase"], "active");
    assert_eq!(body["systemProxy"]["state"], "ok");
    assert_eq!(
        body["systemProxy"]["services"],
        json!(["Wi-Fi", "Ethernet"])
    );

    // GET /api/proxy/backup：journalPhase=active。
    let response = http_request(
        running.port(),
        "GET",
        "/api/proxy/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["journalPhase"], "active");

    // 幂等：重复 POST {} → 同形状 200；backend 零新调用（零副作用）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["systemProxy"]["state"], "ok");
    assert_eq!(body["phase"], "active");
    assert_eq!(
        fake.calls().len(),
        calls_after_apply,
        "idempotent repeat must not invoke backend verbs"
    );

    // {"dryRun":false} 与 {} 同义 → 同样幂等命中。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"dryRun":false}"#),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json()["phase"], "active");
    assert_eq!(fake.calls().len(), calls_after_apply);

    // 关机：request_shutdown → run_until_shutdown（与 POST /api/shutdown、
    // SIGTERM/SIGINT 同一收尾）→ 先 begin_stop→restore 再停监听 → exit 0。
    running.runtime.0.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    assert_eq!(code, 0);

    // 恢复证据：系统代理全关；journal 终态 restored；出现恢复动词。
    let active = fake.active_map();
    assert_eq!(active["HTTPEnable"], json!(0), "HTTP must be off");
    assert_eq!(active["HTTPSEnable"], json!(0), "HTTPS must be off");
    let journal: Value =
        serde_json::from_str(&std::fs::read_to_string(&journal_file).unwrap()).unwrap();
    assert_eq!(journal["phase"], "restored", "{}", journal);
    let calls = fake.calls();
    assert!(
        calls.iter().any(|argv| {
            argv.len() > 3
                && (argv[1] == "-setwebproxystate" || argv[1] == "-setsecurewebproxystate")
                && argv[3] == "off"
        }),
        "restore verbs must appear in calls: {calls:?}"
    );
    cleanup(&running.home);
}

/// t-takeover-apply 失败回滚：第 2 次 `-setwebproxystate` 失败 = 第 2 个
/// 服务（Ethernet）apply 中途失败 → 500 信封 + 逆序回滚 + journal failed。
#[tokio::test]
async fn takeover_apply_failure_rolls_back_and_marks_journal_failed() {
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    fake.fail_verb_on_nth("-setwebproxystate", 2);
    let running = boot_takeover("takefail", &fake).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert!(
        (500..=599).contains(&response.status),
        "write failure must be a 5xx envelope: {} {}",
        response.status,
        response.body
    );
    let body = response.json();
    assert_eq!(body["error"], "internal", "{}", response.body);
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(!detail.is_empty(), "detail must explain the failure");
    assert!(
        body.get("systemProxy").is_none(),
        "error response must not claim an applied shape: {}",
        response.body
    );
    assert_ne!(body["phase"], json!("active"));

    // journal 记 failed（含回滚报告）。
    let journal: Value =
        serde_json::from_str(&std::fs::read_to_string(&journal_file).unwrap()).unwrap();
    assert_eq!(journal["phase"], "failed", "{}", journal);
    assert_eq!(journal["rollback"]["complete"], true, "{}", journal);

    // 已写入的 Wi-Fi（第 1 个服务）被逆序恢复 → 系统代理全关。
    let active = fake.active_map();
    assert_eq!(
        active["HTTPEnable"],
        json!(0),
        "{}",
        serde_json::json!(active)
    );
    assert_eq!(active["HTTPSEnable"], json!(0));

    // 运行态如实回 services_only（回滚完整），systemProxy 非 ok。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    let body = response.json();
    assert_ne!(body["phase"], json!("active"), "{}", body);
    assert_eq!(body["phase"], "services_only");
    assert_eq!(body["systemProxy"]["state"], "disabled");

    // 回滚完整后的 failed journal 不得死锁后续恢复与重试接管。
    let restore_resp = http_request(
        running.port(),
        "POST",
        "/api/proxy/restore",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(restore_resp.status, 200, "{}", restore_resp.body);

    let retry_resp = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(retry_resp.status, 200, "{}", retry_resp.body);
    assert_eq!(retry_resp.json()["phase"], "active");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// t-takeover-apply 前置守卫：零写入拒绝（无 journal、无 backend 调用）。
#[tokio::test]
async fn takeover_apply_guards_reject_without_side_effects() {
    let fake = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let running = boot_takeover("takeguard", &fake).await;
    let journal_file = running.home.join("runtime/router/state/recovery.json");

    // takeoverSocks:true → 409 services_not_running（本 daemon 无 SOCKS
    // 监听，绝不把系统 SOCKS 指向死端口）。
    let response = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some(r#"{"takeoverSocks":true}"#),
    )
    .await;
    assert_eq!(response.status, 409, "{}", response.body);
    let body = response.json();
    assert_eq!(body["error"], "services_not_running");
    assert_eq!(body["contractVersion"], 1);
    assert!(
        body.get("systemProxy").is_none(),
        "guard rejection must not look applied: {}",
        response.body
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    assert!(
        !journal_file.exists(),
        "guard must not create the recovery journal"
    );

    // 拒绝后运行态仍是 services_only。
    let response = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.json()["phase"], "services_only");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn unknown_route_is_404_envelope() {
    let running = boot("notfound").await;
    let response = http_request(
        running.port(),
        "GET",
        "/api/definitely-not-a-route",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 404);
    let body = response.json();
    assert_eq!(body["error"], "not_found");
    assert_eq!(body["contractVersion"], 1);
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn requests_usage_providers_and_policy_shapes() {
    let running = boot("views").await;
    let runtime: &std::sync::Arc<DaemonRuntime> = &running.runtime.0;

    // 注入一条 FlowRecord（与 MITM FlowSink 同一管线）。
    let bridge = runtime.flow_bridge();
    let record = qioqio_gateway::flow::FlowRecord {
        connection_id: "conn-it-1".into(),
        listener: "mitm",
        kind: qioqio_contract::FlowKind::Http,
        endpoint_id: "ep-anthropic".into(),
        adapter: "anthropic_messages".into(),
        decision: "route".into(),
        reason: "rule:it".into(),
        selected_rule_id: "rule-it".into(),
        rule_name: "IT rule".into(),
        trace: vec![qioqio_contract::TraceStep {
            rule_id: "rule-it".into(),
            name: "IT rule".into(),
            matched: true,
            note: "matched: endpoint=ep-anthropic".into(),
        }],
        method: "POST".into(),
        host: "api.anthropic.com".into(),
        port: 443,
        path: "/v1/messages".into(),
        app: "claude".into(),
        session_id: String::new(),
        original_model: "claude-x".into(),
        actual_model: "mock-strong".into(),
        model_source: "rule".into(),
        provider: "mock".into(),
        fallback: None,
        request_modified: true,
        status: 200,
        streaming: false,
        ttft_ms: Some(42),
        first_event_ms: None,
        duration_ms: 800,
        bytes_to_upstream: 100,
        bytes_to_client: 500,
        usage: Some(qioqio_contract::Usage::counts(
            11,
            7,
            3,
            qioqio_contract::UsageQuality::Upstream,
        )),
        outcome: qioqio_gateway::flow::FlowOutcome::Completed,
        detail: String::new(),
        request_body: Some("{\"prompt\":\"hi\"}".into()),
        response_body: None,
        dev: None,
        ..qioqio_gateway::flow::FlowRecord::default()
    };
    qioqio_gateway::flow::FlowSink::record(&bridge, record);

    // /api/requests。
    let response = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=10",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["requests"].as_array().unwrap().len(), 1);
    let log = &body["requests"][0];
    assert_eq!(log["endpointId"], "ep-anthropic");
    assert_eq!(log["strategy"], "route");
    assert_eq!(log["status"], "ok");
    assert_eq!(log["provider"], "mock");
    assert_eq!(log["usage"]["tokensIn"], 11);
    assert_eq!(log["usage"]["quality"], "upstream");
    // 规则身份与评估轨迹随 /api/requests（含单条）透出——不再恒空。
    assert_eq!(log["ruleId"], "rule-it");
    assert_eq!(log["ruleName"], "IT rule");
    assert_eq!(log["trace"].as_array().unwrap().len(), 1);
    assert_eq!(log["trace"][0]["ruleId"], "rule-it");
    assert_eq!(log["trace"][0]["matched"], true);
    // 列表只给元数据：正文（与开发模式字段）不随列表，走单条详情。
    for absent in ["requestBody", "responseBody", "dev"] {
        assert!(
            log.get(absent).is_none(),
            "{absent} must not ride the list: {log}"
        );
    }
    let request_id = log["id"].as_str().unwrap().to_string();
    // 单条 + 404。
    let response = http_request(
        running.port(),
        "GET",
        &format!("/api/requests/{request_id}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let single = response.json();
    assert_eq!(single["trace"].as_array().unwrap().len(), 1, "{single}");
    assert_eq!(single["trace"][0]["ruleId"], "rule-it");
    // storeBodies（2026-11-23 默认开）：正文在单条详情透出；未捕获侧缺席。
    assert_eq!(single["requestBody"], "{\"prompt\":\"hi\"}");
    assert!(
        single.get("responseBody").is_none(),
        "未捕获侧缺席而非 null"
    );
    assert!(
        single.get("dev").is_none(),
        "默认模式无开发模式采集：{single}"
    );
    let response = http_request(
        running.port(),
        "GET",
        "/api/requests/req-999",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 404);

    // /api/usage。
    let response = http_request(
        running.port(),
        "GET",
        "/api/usage?groupBy=model",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["buckets"].as_array().unwrap().len(), 1);
    assert_eq!(body["buckets"][0]["tokensIn"], 11);
    assert_eq!(body["buckets"][0]["requests"], 1);
    assert!(
        body["buckets"][0].get("costEstimate").is_none(),
        "无价格数据 → costEstimate 缺席"
    );

    // /api/providers（无 key）。
    let response = http_request(
        running.port(),
        "GET",
        "/api/providers",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let text = response.body.clone();
    let body = response.json();
    assert!(body["providers"].is_array());
    assert!(
        !text.contains("\"apiKey\""),
        "provider 视图绝不携带 key 字段: {text}"
    );

    // /api/policy。
    let response = http_request(
        running.port(),
        "GET",
        "/api/policy",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert!(body["rules"].is_object());
    assert!(body["endpoints"]["endpoints"].is_array());
    assert!(body["providers"].is_object());
    assert!(body["bypass"].is_object());

    // /api/ingress。
    let response = http_request(
        running.port(),
        "GET",
        "/api/ingress",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    assert!(response.json()["ingress"].is_array());
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// 经 frontend 的 pre-TLS passthrough CONNECT 隧道必须落 `status=tunnel`
/// 行（真实 agent 流量可见性的根因修复；契约 §1.10）。
#[tokio::test]
async fn tunnel_connect_surfaces_in_requests_and_skips_usage() {
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let running = boot("tunnel").await;

    // 本地假 origin：收到字节原样回显（全部 127.0.0.1，无公网依赖）。
    let origin = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin_port = origin.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if sock.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });

    // 经 frontend CONNECT 127.0.0.1:{origin}（非 QioQio 服务端口 → 放行）。
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", running.ports.frontend))
        .await
        .unwrap();
    let connect_request = format!(
        "CONNECT 127.0.0.1:{origin_port} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n"
    );
    stream.write_all(connect_request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte).await.unwrap();
        assert!(n > 0, "CONNECT head eof");
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"),
        "tunnel established: {}",
        String::from_utf8_lossy(&head)
    );
    // 隧道内交换几字节后断开（relay 结束 → 隧道行落盘）。
    stream.write_all(b"ping").await.unwrap();
    let mut echo = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut echo))
        .await
        .expect("echo within 5s")
        .expect("echo read");
    assert_eq!(&echo, b"ping", "bytes must round-trip the raw tunnel");
    drop(stream);

    // /api/requests?status=tunnel 轮询到该行。
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut page = None;
    while Instant::now() < deadline {
        let response = http_request(
            running.port(),
            "GET",
            "/api/requests?status=tunnel&limit=10",
            Some(running.token()),
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.body);
        let body = response.json();
        if body["requests"].as_array().map(Vec::len).unwrap_or(0) >= 1 {
            page = Some(body);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let body = page.expect("tunnel row must appear in /api/requests");
    let log = &body["requests"][0];
    assert_eq!(log["status"], "tunnel");
    assert_eq!(log["strategy"], "passthrough");
    assert_eq!(log["method"], "CONNECT");
    assert_eq!(log["host"], "127.0.0.1");
    // 契约 RequestLog 无 port 字段（端口在 gateway FlowRecord 层留痕，
    // gateway_proxy::connect_unknown_endpoint_records_exactly_one_tunnel_flow
    // 已断言 host/port 与 CONNECT authority 一致）。
    assert_eq!(log["path"], "");
    assert_eq!(log.get("code"), None, "tunnel 行无 HTTP code");
    assert_eq!(log.get("ttft"), None, "tunnel 行无 TTFT");
    assert_eq!(log.get("usage"), None, "tunnel 行无 usage");
    assert!(log["bytes"].as_u64().unwrap_or(0) > 0, "{log}");
    assert!(log["latency"].as_f64().is_some(), "{log}");
    // pre-TLS 决策轨迹随隧道行透出（未知 endpoint → endpoint-registry 未命中）；
    // /api/requests/{id}.trace 不再恒空。
    let trace = log["trace"].as_array().expect("trace array on tunnel row");
    assert!(
        trace
            .iter()
            .any(|step| step["ruleId"] == "endpoint-registry" && step["matched"] == false),
        "tunnel row trace must explain the registry miss: {trace:?}"
    );
    assert!(
        log.get("ruleId").is_none() || log["ruleId"].is_null(),
        "unknown endpoint 无命中规则: {log}"
    );

    // 无过滤的全量列表恰好这 1 行（status 查询参数与行内容一致）。
    let response = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=10",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["requests"].as_array().unwrap().len(), 1);
    assert_eq!(body["requests"][0]["status"], "tunnel");

    // modelOnly=true 过滤非模型调用流量（CONNECT 隧道不返回）。
    let response = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=10&modelOnly=true",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["requests"].as_array().unwrap().len(), 0);

    // /api/usage：隧道行不产生桶、不计 requests。
    let response = http_request(
        running.port(),
        "GET",
        "/api/usage?groupBy=model",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(
        body["buckets"].as_array().unwrap().len(),
        0,
        "tunnel rows must not create usage buckets: {}",
        response.body
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn dry_run_two_phase_decision() {
    let running = boot("dryrun").await;
    let input = json!({
        "host": "api.anthropic.com",
        "port": 443,
        "path": "/v1/messages",
        "method": "POST",
        "ingressMode": "system_proxy"
    });
    let response = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(&input.to_string()),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    assert_eq!(body["contractVersion"], 1);
    assert_eq!(body["phase"], "request");
    assert!(body["phases"]["pre_tls"].is_object());
    assert_eq!(body["phases"]["pre_tls"]["phase"], "pre_tls");
    // 内置 endpoint → gateway 侧决策（keep 默认）。
    assert_eq!(body["phases"]["pre_tls"]["decision"], "keep");
    assert_eq!(body["decision"], "keep");
    assert!(body["trace"].is_array());
    // 未知 endpoint → passthrough。
    let unknown =
        json!({"host": "nowhere.example.invalid", "port": 443, "ingressMode": "system_proxy"});
    let response = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(&unknown.to_string()),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["decision"], "passthrough");
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn diagnostics_checks_report_real_results() {
    let running = boot("diag").await;
    let response = http_request(
        running.port(),
        "POST",
        "/api/diagnostics/checks",
        Some(running.token()),
        Some(&json!({"checks": ["ports", "config_file", "ca"]}).to_string()),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.body);
    let body = response.json();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    let ids: Vec<&str> = results.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"ports"));
    assert!(ids.contains(&"config_file"));
    assert!(ids.contains(&"ca"));
    for result in results {
        assert_eq!(result["ok"], true, "check {}: {}", result["id"], result);
    }
    // 未知 check id → 如实 warn，不是假 ok。
    let response = http_request(
        running.port(),
        "POST",
        "/api/diagnostics/checks",
        Some(running.token()),
        Some(&json!({"checks": ["made-up-check"]}).to_string()),
    )
    .await;
    let body = response.json();
    assert_eq!(body["results"][0]["ok"], false);
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn sse_streams_replay_and_heartbeat() {
    let running = boot("sse").await;
    let runtime: &std::sync::Arc<DaemonRuntime> = &running.runtime.0;

    // 1. 无 Last-Event-ID：从当前 seq 开始，只收后续事件 + 心跳。
    let mut stream = sse_connect(running.port(), running.token(), None).await;
    // 等订阅者就绪（handler task 建立 broadcast 订阅）。
    tokio::time::sleep(Duration::from_millis(150)).await;
    runtime.publish_health_event("manual-test-event");
    let frame = stream.read_frame().await;
    assert!(frame.contains("event: runtime"), "frame prefix: {frame}");
    assert!(frame.contains("id: evt-"), "frame id: {frame}");
    assert!(
        frame.contains("manual-test-event"),
        "live event delivered: {frame}"
    );
    // 心跳（300ms 注入窗口）。
    let heartbeat = stream.read_frame().await;
    assert_eq!(
        heartbeat.trim(),
        ": ping",
        "heartbeat comment frame: {heartbeat}"
    );
    drop(stream);

    // 2. Last-Event-ID 续传：回放 ring 中 evt-0 之后的事件。
    let mut replay = sse_connect(running.port(), running.token(), Some("evt-0")).await;
    let first = replay.read_frame().await;
    assert!(
        first.contains("id: evt-1"),
        "replay starts at evt-1: {first}"
    );
    drop(replay);
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn shutdown_endpoint_responds_202_then_exits_gracefully() {
    let running = boot("shutdown").await;
    // 等待 listener 就绪。
    tokio::time::sleep(Duration::from_millis(150)).await;
    let response = http_request(
        running.port(),
        "POST",
        "/api/shutdown",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(response.status, 202, "{}", response.body);
    assert_eq!(response.json()["status"], "shutting_down");
    // shutdown handler 自身触发 request_shutdown → 主循环退出。
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful shutdown within 10s")
        .expect("join")
        .expect("run ok");
    assert_eq!(code, 0, "graceful exit code 0");
    cleanup(&running.home);
}

#[tokio::test]
async fn graceful_request_shutdown_returns_zero() {
    let running = boot("graceful").await;
    // SIGTERM 等价路径：request_shutdown（真实信号由 spawn_binary.rs 覆盖）。
    running.runtime.0.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful within 10s")
        .expect("join")
        .expect("run");
    assert_eq!(code, 0);
    cleanup(&running.home);
}

#[tokio::test]
async fn single_instance_lock_rejects_second_runtime() {
    let home = temp_home("single");
    let started = qioqio_gateway_daemon::start_runtime(support::test_options(&home))
        .await
        .expect("daemon start");
    let runtime = ArcRuntime(started.runtime);
    tokio::spawn(async {
        // 不进入主循环也可以；锁已由 start_runtime 获取。
    });
    // 同一 home 再起一个 → InstanceHeld。
    let second = qioqio_gateway_daemon::start_runtime(support::test_options(&home)).await;
    match second {
        Err(qioqio_gateway_daemon::DaemonError::InstanceHeld { pid }) => {
            assert_eq!(pid, std::process::id());
        }
        Err(err) => panic!("expected InstanceHeld, got {err}"),
        Ok(_) => panic!("second runtime on same home must be rejected"),
    }
    runtime.0.request_shutdown();
    cleanup(&home);
}

/// SIGTERM 风格：直接验证 request_shutdown 后 run loop 退出码 0（真实信号
/// 由 spawn_binary.rs 的进程级测试覆盖）。
#[tokio::test]
async fn resolved_ports_written_to_runtime_ports_file() {
    let running = boot("portsfile").await;
    let text =
        std::fs::read_to_string(running.home.join("runtime/router/state/runtime-ports.json"))
            .unwrap();
    let ports: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(ports["control"], running.ports.control as u64);
    assert_eq!(ports["frontend"], running.ports.frontend as u64);
    assert_eq!(ports["mitm"], running.ports.mitm as u64);
    let state_file = running.home.join("runtime/router/state/daemon-state.json");
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    assert_eq!(state["pid"], u64::from(std::process::id()));
    assert_eq!(state["phase"], "services_only");
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

/// ResolvedPorts re-export 形状检查（daemon crate 公共 API 稳定面）。
#[test]
fn resolved_ports_shape_is_public() {
    let ports = ResolvedPorts::default();
    assert_eq!(ports.control, 0);
}

#[tokio::test]
async fn storage_endpoints_and_log_storage_limit_mb_work_end_to_end() {
    use base64::Engine as _;

    let running = boot("storage_e2e").await;

    // 1. 默认 settings.logStorageLimitMb = 5120 (5 GiB)，且校验上下界。
    let settings_resp = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(settings_resp.status, 200);
    assert_eq!(settings_resp.json()["logStorageLimitMb"], 5120);

    let bad_patch = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"logStorageLimitMb": 10}"#),
    )
    .await;
    assert_eq!(bad_patch.status, 400, "below 64 MiB must return 400");

    let ok_patch = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"logStorageLimitMb": 1024}"#),
    )
    .await;
    assert_eq!(ok_patch.status, 200);
    assert_eq!(ok_patch.json()["logStorageLimitMb"], 1024);

    // 2. 注入含内联 base64 PNG + 周围文本的请求日志。
    let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    for i in 0..5000 {
        png.push(((i * 41 + 9) % 256) as u8);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let req_json = serde_json::json!({
        "model": "claude-sonnet-4",
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "请检查这张图"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
        ]}]
    })
    .to_string();

    let runtime: &std::sync::Arc<DaemonRuntime> = &running.runtime.0;
    let bridge = runtime.flow_bridge();
    qioqio_gateway::flow::FlowSink::record(
        &bridge,
        qioqio_gateway::flow::FlowRecord {
            connection_id: "conn-storage-1".into(),
            listener: "mitm",
            kind: qioqio_contract::FlowKind::Http,
            endpoint_id: "ep-anthropic".into(),
            adapter: "anthropic_messages".into(),
            decision: "keep".into(),
            reason: "default".into(),
            method: "POST".into(),
            host: "api.anthropic.com".into(),
            port: 443,
            path: "/v1/messages".into(),
            app: "claude".into(),
            status: 200,
            bytes_to_upstream: req_json.len() as u64,
            bytes_to_client: 64,
            request_body: Some(req_json),
            response_body: Some("{\"content\":\"已收到图像\"}".into()),
            ..qioqio_gateway::flow::FlowRecord::default()
        },
    );

    // 3. 查询 /api/storage 反映新上限与独立媒体占用。
    let stats_resp = http_request(
        running.port(),
        "GET",
        "/api/storage",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(stats_resp.status, 200);
    let stats = stats_resp.json();
    assert_eq!(stats["limitBytes"], 1024u64 * 1024 * 1024);
    assert_eq!(stats["requestCount"], 1);
    assert_eq!(stats["mediaCount"], 1);
    assert!(stats["mediaBytes"].as_u64().unwrap() > 0);

    // 4. 详情含剥离占位符文本与 mediaRefs，且可通过 /api/storage/media/{sha256} 取回原图。
    let detail_resp = http_request(
        running.port(),
        "GET",
        "/api/requests/req-1",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(detail_resp.status, 200);
    let detail = detail_resp.json();
    assert!(
        detail["requestBody"]
            .as_str()
            .unwrap()
            .contains("请检查这张图")
    );
    assert!(
        detail["requestBody"]
            .as_str()
            .unwrap()
            .contains("[qioqio:media sha256=")
    );
    let sha = detail["mediaRefs"][0]["sha256"]
        .as_str()
        .unwrap()
        .to_string();

    let media_resp = http_request(
        running.port(),
        "GET",
        &format!("/api/storage/media/{sha}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(media_resp.status, 200);

    // 5. 仅清空媒体：释放媒体空间，完整保留请求/响应文本。
    let clear_media = http_request(
        running.port(),
        "POST",
        "/api/storage/clear-media",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(clear_media.status, 200);
    assert_eq!(clear_media.json()["stats"]["mediaBytes"], 0);
    assert_eq!(clear_media.json()["clearedItems"], 1);

    let after_clear_detail = http_request(
        running.port(),
        "GET",
        "/api/requests/req-1",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert_eq!(after_clear_detail["mediaRefs"][0]["evicted"], true);
    assert!(
        after_clear_detail["requestBody"]
            .as_str()
            .unwrap()
            .contains("请检查这张图")
    );
    assert_eq!(
        after_clear_detail["responseBody"],
        "{\"content\":\"已收到图像\"}"
    );

    // 6. 清空全部正文：正文被清但元数据仍在；clear-all 清空元数据。
    let clear_bodies = http_request(
        running.port(),
        "POST",
        "/api/storage/clear-bodies",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(clear_bodies.status, 200);
    assert_eq!(clear_bodies.json()["stats"]["textBodiesBytes"], 0);
    assert_eq!(clear_bodies.json()["stats"]["requestCount"], 1);

    let clear_all = http_request(
        running.port(),
        "POST",
        "/api/storage/clear-all",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(clear_all.status, 200);
    assert_eq!(clear_all.json()["stats"]["requestCount"], 0);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn experimental_babeltele_defaults_off_persists_and_syncs_runtime() {
    let running = boot("babeltele").await;
    let settings_file = running.home.join("settings.json");

    // 1. 默认全部关闭。
    let get_resp = http_request(
        running.port(),
        "GET",
        "/api/experimental/babeltele",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(get_resp.status, 200, "{}", get_resp.body);
    let initial = get_resp.json();
    assert_eq!(initial["agents"], json!({}));
    assert!(initial["cache"]["capacity"].as_u64().unwrap() > 0);
    assert!(running.runtime.0.babeltele.agents_map().is_empty());

    // 2. 为单个 Agent 开启 Mode A (direct) 并持久化到 settings.json (0600)。
    let patch_resp = http_request(
        running.port(),
        "PATCH",
        "/api/experimental/babeltele",
        Some(running.token()),
        Some(&json!({"agent": "claude", "mode": "direct"}).to_string()),
    )
    .await;
    assert_eq!(patch_resp.status, 200, "{}", patch_resp.body);
    assert_eq!(patch_resp.json()["agents"], json!({"claude": "direct"}));
    assert_eq!(file_mode(&settings_file), 0o600);
    assert_eq!(
        running
            .runtime
            .0
            .babeltele
            .agents_map()
            .get("claude")
            .copied(),
        Some(qioqio_contract::BabelTeleMode::Direct)
    );

    // 3. /api/settings 回显同一 babelTeleAgents 映射，settings.json 持久化一致。
    let settings_resp = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(settings_resp.status, 200);
    assert_eq!(
        settings_resp.json()["babelTeleAgents"],
        json!({"claude": "direct"})
    );

    // 4. 设回 off 后从活跃映射移除；PATCH /api/settings 也能同步运行时。
    let off_resp = http_request(
        running.port(),
        "PATCH",
        "/api/experimental/babeltele",
        Some(running.token()),
        Some(&json!({"agent": "claude", "mode": "off"}).to_string()),
    )
    .await;
    assert_eq!(off_resp.status, 200);
    assert_eq!(off_resp.json()["agents"], json!({}));

    let batch_resp = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(&json!({"babelTeleAgents": {"claude": "decoder", "codex": "observe"}}).to_string()),
    )
    .await;
    assert_eq!(batch_resp.status, 200, "{}", batch_resp.body);
    assert_eq!(
        batch_resp.json()["babelTeleAgents"],
        json!({"claude": "decoder", "codex": "observe"})
    );
    let live = running.runtime.0.babeltele.agents_map();
    assert_eq!(
        live.get("claude").copied(),
        Some(qioqio_contract::BabelTeleMode::Decoder)
    );
    assert_eq!(
        live.get("codex").copied(),
        Some(qioqio_contract::BabelTeleMode::Observe)
    );

    // 5. 更新并持久化 Round 2 compressionBackend 与模型选项。
    let opts_resp = http_request(
        running.port(),
        "PATCH",
        "/api/experimental/babeltele",
        Some(running.token()),
        Some(
            &json!({
                "options": {
                    "compressionBackend": "llm",
                    "llmMinSegmentTokens": 1500,
                    "compressorModel": "deepseek-v4.1-flash",
                    "decoderModel": "deepseek-v4.1-flash"
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(opts_resp.status, 200, "{}", opts_resp.body);
    let opts_json = opts_resp.json();
    assert_eq!(opts_json["options"]["compressionBackend"], "llm");
    assert_eq!(opts_json["options"]["llmMinSegmentTokens"], 1500);
    assert_eq!(
        opts_json["options"]["compressorModel"],
        "deepseek-v4.1-flash"
    );
    assert_eq!(opts_json["options"]["decoderModel"], "deepseek-v4.1-flash");

    let live_opts = running.runtime.0.babeltele.options();
    assert_eq!(
        live_opts.compression_backend,
        qioqio_contract::BabelTeleCompressionBackend::Llm
    );
    assert_eq!(live_opts.llm_min_segment_tokens, 1500);
    assert_eq!(
        live_opts.compressor_model.as_deref(),
        Some("deepseek-v4.1-flash")
    );

    let settings_after = http_request(
        running.port(),
        "GET",
        "/api/settings",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(settings_after.status, 200);
    assert_eq!(
        settings_after.json()["babelTeleOptions"]["compressionBackend"],
        "llm"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn egress_tls_profiles_crud_validation_persistence_and_settings_sync() {
    let running = boot("egress-tls").await;
    let settings_file = running.home.join("settings.json");

    let initial = http_request(
        running.port(),
        "GET",
        "/api/fingerprints/egress",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(initial.status, 200, "{}", initial.body);
    let init_json = initial.json();
    assert_eq!(init_json["profiles"], json!({}));
    assert!(
        init_json["availablePresets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "chrome_131")
    );

    // Invalid profile rejected with 400
    let invalid = http_request(
        running.port(),
        "PATCH",
        "/api/fingerprints/egress",
        Some(running.token()),
        Some(
            &json!({
                "target": "provider:openai",
                "binding": {
                    "enabled": true,
                    "profile": "totally_unknown_profile",
                    "fallbackMode": "strict"
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(invalid.status, 400, "{}", invalid.body);

    // Valid target binding persists atomically to 0600 settings.json and updates runtime
    let patched = http_request(
        running.port(),
        "PATCH",
        "/api/fingerprints/egress",
        Some(running.token()),
        Some(
            &json!({
                "target": "Provider:OpenAI",
                "binding": {
                    "enabled": true,
                    "profile": "chrome_131",
                    "fallbackMode": "compatibility"
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(
        patched.json()["profiles"]["provider:openai"]["profile"],
        "chrome_131"
    );
    assert_eq!(
        patched.json()["profiles"]["provider:openai"]["fallbackMode"],
        "compatibility"
    );
    assert_eq!(file_mode(&settings_file), 0o600);
    assert!(
        running
            .runtime
            .0
            .egress
            .snapshot()
            .contains_key("provider:openai")
    );

    // PATCH /api/settings syncs egressTlsProfiles into runtime too
    let settings_patch = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(
            &json!({
                "egressTlsProfiles": {
                    "endpoint:anthropic-messages": {
                        "enabled": true,
                        "profile": "safari_18",
                        "fallbackMode": "strict"
                    }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(settings_patch.status, 200, "{}", settings_patch.body);
    assert!(
        running
            .runtime
            .0
            .egress
            .snapshot()
            .contains_key("endpoint:anthropic-messages")
    );
    assert!(
        !running
            .runtime
            .0
            .egress
            .snapshot()
            .contains_key("provider:openai")
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn fingerprint_profiles_bindings_collision_conflict_and_legacy_compat() {
    let running = boot("fp-attrib").await;
    let profiles_file = running.home.join("config/fingerprint-profiles.json");

    // 1. 初始快照如实报告 QUIC 为 unobservable（且 parserReady = true, liveCaptureActive = false）
    let init = http_request(
        running.port(),
        "GET",
        "/api/fingerprints/profiles",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(init.status, 200, "{}", init.body);
    let init_json = init.json();
    assert_eq!(init_json["quicCapability"]["status"], "unobservable");
    assert_eq!(init_json["quicCapability"]["parserReady"], true);
    assert_eq!(init_json["quicCapability"]["liveCaptureActive"], false);

    // 2. 经 FlowBridge 注入强 socket 归因的 node 与 pi 碰撞同一 JA4
    let shared_ja4 = "t13d5212h1_b262b3658495_e44827223d20";
    let claude_ja4 = "t13d1713h1_5b57614c22b0_7f527383e249";
    let bridge = running.runtime.0.flow_bridge();
    let mk_tls = |ja4: &str| qioqio_contract::IngressTlsInfo {
        transport: Some("tcp".to_string()),
        tls_version: Some("TLS 1.3".to_string()),
        alpn: Some("http/1.1".to_string()),
        sni_present: Some(true),
        ja3: Some("209633c917b89d87ebf00565d15105b5".to_string()),
        ja3_raw: None,
        ja4: Some(ja4.to_string()),
        capture_status: "captured".to_string(),
        capture_point: "frontend_connect_mitm".to_string(),
        observed_at: Some(1_000),
        parser_version: Some("qioqio-tls-fp/1".to_string()),
    };

    use qioqio_gateway::flow::{FlowOutcome, FlowRecord, FlowSink};
    bridge.record(FlowRecord {
        connection_id: "c-node".into(),
        endpoint_id: "anthropic-messages".into(),
        adapter: "anthropic".into(),
        decision: "keep".into(),
        method: "POST".into(),
        host: "api.anthropic.com".into(),
        port: 443,
        path: "/v1/messages".into(),
        app: "node".into(),
        identity_source: qioqio_contract::AttributionSource::SocketAttribution,
        identity_confidence: qioqio_contract::AttributionConfidence::BestEffort,
        identity_key: "exec:/opt/homebrew/bin/node".into(),
        client_pid: Some(35501),
        status: 200,
        outcome: FlowOutcome::Completed,
        ingress_tls: Some(mk_tls(shared_ja4)),
        ..FlowRecord::default()
    });
    bridge.record(FlowRecord {
        connection_id: "c-pi".into(),
        endpoint_id: "openai-chat".into(),
        adapter: "openai".into(),
        decision: "keep".into(),
        method: "POST".into(),
        host: "open.bigmodel.cn".into(),
        port: 443,
        path: "/api/coding/paas/v4/chat/completions".into(),
        app: "pi".into(),
        identity_source: qioqio_contract::AttributionSource::SocketAttribution,
        identity_confidence: qioqio_contract::AttributionConfidence::BestEffort,
        identity_key: "exec:/opt/@earendil-works/pi-coding-agent/cli.js".into(),
        client_pid: Some(36700),
        status: 200,
        outcome: FlowOutcome::Completed,
        ingress_tls: Some(mk_tls(shared_ja4)),
        ..FlowRecord::default()
    });
    // 无 PID 命中同一共享 JA4 → 必须降级 shared_fingerprint（unknown + candidates）
    bridge.record(FlowRecord {
        connection_id: "c-unk-shared".into(),
        endpoint_id: "openai-chat".into(),
        adapter: "openai".into(),
        decision: "keep".into(),
        method: "POST".into(),
        host: "open.bigmodel.cn".into(),
        port: 443,
        path: "/api/coding/paas/v4/chat/completions".into(),
        app: "unknown".into(),
        status: 200,
        outcome: FlowOutcome::Completed,
        ingress_tls: Some(mk_tls(shared_ja4)),
        ..FlowRecord::default()
    });

    // 3. 手工绑定接口校验（非法 400 / 合法 PUT 落盘 0600 / DELETE 不存在 404）
    let bad_put = http_request(
        running.port(),
        "PUT",
        "/api/fingerprints/bindings",
        Some(running.token()),
        Some(&json!({"ja4": "not-a-ja4", "appName": "claude"}).to_string()),
    )
    .await;
    assert_eq!(bad_put.status, 400, "{}", bad_put.body);

    let put_ok = http_request(
        running.port(),
        "PUT",
        "/api/fingerprints/bindings",
        Some(running.token()),
        Some(&json!({"ja4": claude_ja4, "appName": "claude", "note": "manual pin"}).to_string()),
    )
    .await;
    assert_eq!(put_ok.status, 200, "{}", put_ok.body);
    assert_eq!(file_mode(&profiles_file), 0o600);

    // 手工绑定指向 claude，而强 PID 指向 pi → 必须保留 pi 并标记 conflict = true
    bridge.record(FlowRecord {
        connection_id: "c-conflict".into(),
        endpoint_id: "anthropic-messages".into(),
        adapter: "anthropic".into(),
        decision: "keep".into(),
        method: "POST".into(),
        host: "api.anthropic.com".into(),
        port: 443,
        path: "/v1/messages".into(),
        app: "pi".into(),
        identity_source: qioqio_contract::AttributionSource::SocketAttribution,
        identity_confidence: qioqio_contract::AttributionConfidence::BestEffort,
        identity_key: "exec:/usr/local/bin/pi".into(),
        client_pid: Some(41234),
        status: 200,
        outcome: FlowOutcome::Completed,
        ingress_tls: Some(mk_tls(claude_ja4)),
        ..FlowRecord::default()
    });

    let snap = http_request(
        running.port(),
        "GET",
        "/api/fingerprints/profiles",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(snap.status, 200);
    let snap_json = snap.json();
    let shared_prof = snap_json["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["ja4"] == shared_ja4)
        .expect("shared profile");
    assert_eq!(shared_prof["ambiguous"], true);
    assert_eq!(shared_prof["observedApps"], json!(["node", "pi"]));

    // GET /api/requests?agentId=pi 能命中强归因融合为 pi 的记录
    let pi_reqs = http_request(
        running.port(),
        "GET",
        "/api/requests?agentId=pi",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(pi_reqs.status, 200);
    let items = pi_reqs.json()["requests"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "both c-pi and c-conflict resolved to pi");
    assert!(
        items
            .iter()
            .any(|it| it["applicationAttribution"]["conflict"] == true)
    );

    // 确认无 PID 的 c-unk-shared 被归为 shared_fingerprint + candidates
    let all_reqs = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=20",
        Some(running.token()),
        None,
    )
    .await;
    let unk_shared = all_reqs.json()["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == "req-3")
        .cloned()
        .expect("req-3");
    assert_eq!(unk_shared["applicationAttribution"]["appName"], "unknown");
    assert_eq!(
        unk_shared["applicationAttribution"]["attributionSource"],
        "shared_fingerprint"
    );
    assert_eq!(unk_shared["applicationAttribution"]["ambiguous"], true);
    assert_eq!(
        unk_shared["applicationAttribution"]["candidateApps"],
        json!(["node", "pi"])
    );

    // 撤销 binding 后重复撤销返回 404
    let del_ok = http_request(
        running.port(),
        "DELETE",
        &format!("/api/fingerprints/bindings/{claude_ja4}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_ok.status, 200, "{}", del_ok.body);
    let del_missing = http_request(
        running.port(),
        "DELETE",
        &format!("/api/fingerprints/bindings/{claude_ja4}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_missing.status, 404, "{}", del_missing.body);

    // 旧版历史 RequestLog JSON（无 applicationAttribution / ingressTls / egressTlsProfile）反序列化兼容且不做历史回填
    let legacy_json = json!({
        "id": "req-legacy-1",
        "ts": 1000,
        "agentLabel": "claude",
        "host": "api.anthropic.com",
        "path": "/v1/messages",
        "originalModel": null,
        "actualModel": null,
        "provider": "anthropic",
        "strategy": "keep",
        "trace": [],
        "status": "ok",
        "requestModified": false
    });
    let legacy_parsed: qioqio_contract::RequestLog =
        serde_json::from_value(legacy_json).expect("legacy RequestLog deserializes cleanly");
    assert!(legacy_parsed.application_attribution.is_none());
    assert!(legacy_parsed.ingress_tls.is_none());
    assert!(legacy_parsed.egress_tls_profile.is_none());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn socket_process_attribution_via_frontend_connect_end_to_end() {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let home = temp_home("socket-attrib-e2e");
    let fake_sock = Arc::new(qioqio_platform::FakeSocketProcessResolver::new());
    let mut opts = support::test_options(&home);
    opts.socket_process =
        Some(Arc::clone(&fake_sock) as Arc<dyn qioqio_platform::SocketProcessResolver>);
    let running = boot_with(home, opts).await;

    // 绑定一个纯本地 TCP echo/close 端口作为 passthrough 目标（绝不触外网）
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = target.local_addr().unwrap().port();
    let accept_task = tokio::spawn(async move {
        if let Ok((mut s, _)) = target.accept().await {
            let mut buf = [0u8; 16];
            let _ = s.read(&mut buf).await;
        }
    });

    // 通过预先 bind 拿固定客户端端口注入 FakeSocketProcessResolver
    let sock = tokio::net::TcpSocket::new_v4().unwrap();
    sock.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let client_port = sock.local_addr().unwrap().port();
    fake_sock.insert_for_listener(
        running.ports.frontend,
        client_port,
        qioqio_platform::SocketPeerProcess {
            pid: 36700,
            ppid: Some(100),
            start_time: Some(1234.0),
            comm: "node".into(),
            executable: "/opt/homebrew/bin/node".into(),
            script_path: "/opt/@earendil-works/pi-coding-agent/cli.js".into(),
            signing_identifier: None,
            app_name: "pi".into(),
            is_known_agent: true,
        },
    );

    let mut conn = sock
        .connect(
            format!("127.0.0.1:{}", running.ports.frontend)
                .parse()
                .unwrap(),
        )
        .await
        .unwrap();
    let req = format!(
        "CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\n\r\n"
    );
    conn.write_all(req.as_bytes()).await.unwrap();
    let mut resp = vec![0u8; 128];
    let n = conn.read(&mut resp).await.unwrap();
    assert!(
        String::from_utf8_lossy(&resp[..n]).contains("200"),
        "CONNECT response: {}",
        String::from_utf8_lossy(&resp[..n])
    );
    conn.shutdown().await.unwrap();
    drop(conn);
    let _ = accept_task.await;

    // 轮询直到隧道流记录落库（< 1s）
    let mut found = None;
    for _ in 0..30 {
        let page = http_request(
            running.port(),
            "GET",
            "/api/requests?limit=10",
            Some(running.token()),
            None,
        )
        .await;
        let items = page.json()["requests"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !items.is_empty() {
            found = Some(items[0].clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let rec = found.expect("tunnel request logged");
    assert_eq!(rec["agentLabel"], "pi");
    assert_eq!(rec["applicationAttribution"]["appName"], "pi");
    assert_eq!(
        rec["applicationAttribution"]["attributionSource"],
        "authoritative"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage02_agents_unknown_triage_profiles_and_launch_lifecycle() {
    use qioqio_gateway::FlowSink;
    use std::os::unix::fs::PermissionsExt;

    let home = temp_home("stage02-agents");
    let opts = support::test_options(&home);
    let running = boot_with(home.clone(), opts).await;

    // 1. 注册手动 Agent 并通过 PATCH 修改策略 -> PolicyPlane dry-run 同步生效
    let created = http_request(
        running.port(),
        "POST",
        "/api/applications",
        Some(running.token()),
        Some(r#"{"name":"Custom Agent","kind":"custom","path":"/usr/local/bin/custom-agent","endpoint":"api.openai.com"}"#),
    )
    .await;
    assert_eq!(created.status, 201, "create app: {}", created.body);
    let app_id = created.json()["application"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let stable_key = created.json()["application"]["stableKey"]
        .as_str()
        .unwrap()
        .to_string();

    let patched = http_request(
        running.port(),
        "PATCH",
        &format!("/api/applications/{app_id}"),
        Some(running.token()),
        Some(r#"{"pinned":true,"strategy":{"kind":"passthrough"}}"#),
    )
    .await;
    assert_eq!(patched.status, 200, "patch app: {}", patched.body);
    assert_eq!(
        patched.json()["application"]["strategyOverride"],
        "passthrough"
    );

    let dry = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(&format!(
            r#"{{"appStableKey":"{stable_key}","host":"api.openai.com","port":443,"method":"POST","path":"/v1/responses","ingressMode":"system_proxy"}}"#
        )),
    )
    .await;
    assert_eq!(dry.status, 200, "dry-run failed: {}", dry.body);
    assert_eq!(dry.json()["decision"], "passthrough");

    // 2. Agent Profiles：保存并应用（仅改变路由策略，不影响凭据或系统代理）
    let prof = http_request(
        running.port(),
        "POST",
        "/api/agents/profiles",
        Some(running.token()),
        Some(r#"{"name":"Keep Default","strategy":{"kind":"keep"}}"#),
    )
    .await;
    assert_eq!(prof.status, 201, "create profile: {}", prof.body);
    let prof_id = prof.json()["profile"]["id"].as_str().unwrap().to_string();

    let applied = http_request(
        running.port(),
        "POST",
        &format!("/api/applications/{app_id}/profile"),
        Some(running.token()),
        Some(&format!(r#"{{"profileId":"{prof_id}"}}"#)),
    )
    .await;
    assert_eq!(applied.status, 200, "apply profile: {}", applied.body);
    assert_eq!(applied.json()["application"]["strategyOverride"], "keep");
    assert_eq!(applied.json()["application"]["activeProfileId"], prof_id);

    // 3. 观测一条未知进程流 -> /api/agents/unknown 准确显示启发式等级（绝不标 authoritative）-> 忽略/转正
    running
        .runtime
        .0
        .flow_bridge()
        .record(qioqio_gateway::flow::FlowRecord {
            app: "mystery-tool".into(),
            identity_key: "exec:/opt/mystery-tool".into(),
            client_pid: Some(42420),
            host: "api.anthropic.com".into(),
            endpoint_id: "anthropic".into(),
            identity_source: qioqio_contract::AttributionSource::SocketAttribution,
            identity_confidence: qioqio_contract::AttributionConfidence::Authoritative,
            ..qioqio_gateway::flow::FlowRecord::default()
        });
    let unk = http_request(
        running.port(),
        "GET",
        "/api/agents/unknown",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(unk.status, 200, "unknown list: {}", unk.body);
    let arr = unk.json().as_array().cloned().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["verificationLevel"], "best_effort");
    let uid = arr[0]["id"].as_str().unwrap().to_string();

    let ig = http_request(
        running.port(),
        "POST",
        &format!("/api/agents/unknown/{uid}/ignore"),
        Some(running.token()),
        Some(r#"{"ignored":true}"#),
    )
    .await;
    assert_eq!(ig.status, 200);
    let conv = http_request(
        running.port(),
        "POST",
        &format!("/api/agents/unknown/{uid}/convert"),
        Some(running.token()),
        Some(r#"{"name":"Mystery CLI","kind":"cli","bypass":true}"#),
    )
    .await;
    assert_eq!(conv.status, 200, "convert unknown: {}", conv.body);
    assert_eq!(conv.json()["application"]["strategyOverride"], "bypass");

    // 4. Console Launch：权限不足测试（0644 非可执行文件返回 403 且不泄漏会话）
    let non_exec = home.join("non-exec-script.sh");
    std::fs::write(&non_exec, "#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
    let denied = http_request(
        running.port(),
        "POST",
        "/api/launch",
        Some(running.token()),
        Some(&format!(r#"{{"executable":"{}"}}"#, non_exec.display())),
    )
    .await;
    assert_eq!(
        denied.status, 403,
        "non-executable should yield 403: {}",
        denied.body
    );

    // 5. Console Launch：真实无害子进程（/bin/sh）+ 脱敏 args + stop 清理
    let launched = http_request(
        running.port(),
        "POST",
        "/api/launch",
        Some(running.token()),
        Some(r#"{"executable":"/bin/sh","args":["-c","sleep 30","--api-key","sk-secret-value-123456"],"name":"Test Shell"}"#),
    )
    .await;
    assert_eq!(launched.status, 201, "launch /bin/sh: {}", launched.body);
    let sess = launched.json();
    let sess_id = sess["id"].as_str().unwrap().to_string();
    assert_eq!(sess["status"], "running");
    assert_eq!(sess["args"][3], "[REDACTED]");

    let stopped = http_request(
        running.port(),
        "POST",
        &format!("/api/launch/{sess_id}/stop"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(stopped.status, 200, "stop launch: {}", stopped.body);
    assert_eq!(stopped.json()["status"], "stopped");

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage03_provider_model_subscription_end_to_end() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. 起本地 Mock Upstream（/v1/models + /oauth/device/code + /oauth/token）。
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let server_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let (status_line, body) = if first_line.starts_with("GET /v1/models") {
                    if req_str.contains("Bearer sk-stage03-secret-token") {
                        (
                            "200 OK",
                            r#"{"data":[{"id":"gpt-4o"},{"id":"claude-3-7-sonnet"}]}"#,
                        )
                    } else {
                        ("401 Unauthorized", r#"{"error":"invalid api key"}"#)
                    }
                } else if first_line.starts_with("POST /oauth/device/code") {
                    (
                        "200 OK",
                        r#"{"device_code":"dev-code-123","user_code":"ABCD-EFGH","verification_uri":"https://auth.example.test/device","expires_in":600}"#,
                    )
                } else if first_line.starts_with("POST /oauth/token") {
                    if req_str.contains("grant_type=refresh_token") {
                        ("400 Bad Request", r#"{"error":"invalid_grant"}"#)
                    } else {
                        (
                            "200 OK",
                            r#"{"access_token":"tok-access-xyz-999","refresh_token":"tok-refresh-abc-888","expires_in":3600}"#,
                        )
                    }
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let running = boot("stage03").await;
    let home = running.home.clone();

    // 2. Provider 创建拒绝明文 key，Key 通过 Keychain API 独立写入。
    let bad_create = http_request(
        running.port(),
        "POST",
        "/api/providers",
        Some(running.token()),
        Some(r#"{"id":"bad","baseUrl":"http://127.0.0.1:9999","key":"sk-leak"}"#),
    )
    .await;
    assert_eq!(bad_create.status, 400);

    let created = http_request(
        running.port(),
        "POST",
        "/api/providers",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"mock-openai","name":"Mock OpenAI","baseUrl":"http://127.0.0.1:{mock_port}","protocol":"openai-compat","local":true}}"#
        )),
    )
    .await;
    assert_eq!(created.status, 201, "create provider: {}", created.body);

    let set_key = http_request(
        running.port(),
        "PUT",
        "/api/providers/mock-openai/key",
        Some(running.token()),
        Some(r#"{"key":"sk-stage03-secret-token"}"#),
    )
    .await;
    assert_eq!(set_key.status, 204);

    let list_p = http_request(
        running.port(),
        "GET",
        "/api/providers",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(list_p.status, 200);
    assert!(!list_p.body.contains("sk-stage03-secret-token"));
    let mock_p = list_p.json()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "mock-openai")
        .cloned()
        .expect("mock-openai listed");
    assert_eq!(mock_p["keyStored"], true);

    let providers_disk = std::fs::read_to_string(home.join("config/providers.json")).unwrap();
    assert!(!providers_disk.contains("sk-stage03-secret-token"));
    let key_meta_disk = std::fs::read_to_string(home.join("config/key-meta.json")).unwrap();
    assert!(!key_meta_disk.contains("sk-stage03-secret-token"));

    // 3. 真实探测与模型发现 + Unknown 诚实性（绝不伪造价格/能力）。
    let tested = http_request(
        running.port(),
        "POST",
        "/api/providers/mock-openai/test",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(tested.status, 200, "test provider: {}", tested.body);
    let tested_j = tested.json();
    assert_eq!(tested_j["ok"], true);
    let disc = tested_j["discoveredModels"].as_array().unwrap();
    assert!(disc.iter().any(|v| v == "gpt-4o"));
    assert!(disc.iter().any(|v| v == "claude-3-7-sonnet"));

    let catalog = http_request(
        running.port(),
        "GET",
        "/api/models/catalog",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(catalog.status, 200);
    let gpt4o = catalog.json()["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "gpt-4o")
        .cloned()
        .expect("discovered gpt-4o in catalog");
    assert_eq!(gpt4o["context"], "Unknown");
    let first_entry = &gpt4o["providerEntries"][0];
    assert_eq!(first_entry["providerId"], "mock-openai");
    assert!(
        first_entry.get("priceInPer1m").is_none_or(Value::is_null),
        "must not invent price: {first_entry}"
    );
    assert!(
        first_entry.get("capabilities").is_none_or(Value::is_null),
        "must not invent capabilities: {first_entry}"
    );

    // 4. 同一模型 ID 挂载多个 Provider + Key 脱敏失败测试。
    let created_second = http_request(
        running.port(),
        "POST",
        "/api/providers",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"mock-second","name":"Mock Second","baseUrl":"http://127.0.0.1:{mock_port}","protocol":"openai-chat"}}"#
        )),
    )
    .await;
    assert_eq!(created_second.status, 201);
    let bad_key = http_request(
        running.port(),
        "PUT",
        "/api/providers/mock-second/key",
        Some(running.token()),
        Some(r#"{"key":"sk-bad-secret-value"}"#),
    )
    .await;
    assert_eq!(bad_key.status, 204);
    let bad_probe = http_request(
        running.port(),
        "POST",
        "/api/providers/mock-second/test",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(bad_probe.status, 200);
    assert_eq!(bad_probe.json()["ok"], false);
    assert!(!bad_probe.body.contains("sk-bad-secret-value"));

    let multi_model = http_request(
        running.port(),
        "POST",
        "/api/models/catalog",
        Some(running.token()),
        Some(
            r#"{"id":"gpt-4o","label":"GPT-4o","context":"128K","providers":["mock-second"],"enabled":true,"providerEntries":[{"providerId":"mock-second","providerModelId":"gpt-4o-2024-11-20","contextWindow":128000,"priceInPer1m":2.5,"priceOutPer1m":10.0,"priceSource":"manual","priceVerified":true,"capabilities":{"streaming":true,"toolCalling":true,"verified":true},"enabled":true}]}"#,
        ),
    )
    .await;
    assert_eq!(
        multi_model.status, 201,
        "upsert multi: {}",
        multi_model.body
    );
    let merged_providers = multi_model.json()["model"]["providerEntries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(merged_providers, 2, "same model id should hold 2 providers");

    // 5. 悬空引用防护：规则引用 Provider → DELETE 返回 409；?force=true 迁移降级并允许删除。
    let mut rules_doc = running.runtime.0.plane.rules().to_document();
    rules_doc.rules.insert(
        0,
        qioqio_policy::rules::RoutingRule {
            id: "r-mock-route".to_string(),
            name: "Route Mock".to_string(),
            enabled: true,
            origin: qioqio_contract::RuleOrigin::Custom,
            order: 1,
            match_: qioqio_contract::RuleMatch::default(),
            action: qioqio_contract::RuleAction::Route {
                model: "gpt-4o".to_string(),
                provider: "mock-openai".to_string(),
                fallback_provider: None,
            },
            hits24h: 0,
            last_hit_at: None,
            updated_at: None,
        },
    );
    running
        .runtime
        .0
        .plane
        .update_rules(qioqio_policy::rules::OrderedRuleStore::from_document(&rules_doc).unwrap());
    let del_blocked = http_request(
        running.port(),
        "DELETE",
        "/api/providers/mock-openai",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(
        del_blocked.status, 409,
        "dangling delete must fail: {}",
        del_blocked.body
    );
    assert_eq!(del_blocked.json()["error"], "provider_in_use");

    let del_forced = http_request(
        running.port(),
        "DELETE",
        "/api/providers/mock-openai?force=true",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_forced.status, 200, "force delete: {}", del_forced.body);
    let rules_after = running.runtime.0.plane.rules();
    let migrated_rule = rules_after
        .ordered_rules()
        .iter()
        .find(|r| r.id == "r-mock-route")
        .unwrap();
    assert_eq!(migrated_rule.action, qioqio_contract::RuleAction::Keep);

    // 6. PUT /api/models 更新 selection 并落盘。
    let put_sel = http_request(
        running.port(),
        "PUT",
        "/api/models",
        Some(running.token()),
        Some(
            r#"{"version":1,"default":{"provider":"mock-second","model":"gpt-4o"},"allowed_models":["gpt-4o","claude-3-7-sonnet"]}"#,
        ),
    )
    .await;
    assert_eq!(
        put_sel.status, 200,
        "put models selection: {}",
        put_sel.body
    );
    let get_sel = http_request(
        running.port(),
        "GET",
        "/api/models",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(get_sel.status, 200);
    assert_eq!(get_sel.json()["default"]["model"], "gpt-4o");
    assert_eq!(get_sel.json()["allowed_models"][0], "gpt-4o");

    // 7. Subscriptions：禁止注入明文 Token + OAuth PKCE CSRF 防护 + Device Auth + invalid_grant -> reauth_required。
    let bad_sub = http_request(
        running.port(),
        "POST",
        "/api/subscriptions",
        Some(running.token()),
        Some(r#"{"providerId":"openai","label":"Bad","authMethod":"oauth_pkce","accessToken":"raw"}"#),
    )
    .await;
    assert_eq!(bad_sub.status, 400);

    let pkce_sub = http_request(
        running.port(),
        "POST",
        "/api/subscriptions",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"sub-pkce","providerId":"mock-second","label":"Official Work","authMethod":"oauth_pkce","oauthAuthorizeUrl":"http://127.0.0.1:{mock_port}/oauth/authorize","oauthTokenUrl":"http://127.0.0.1:{mock_port}/oauth/token","clientId":"qio-test","availableModels":["gpt-4o"]}}"#
        )),
    )
    .await;
    assert_eq!(pkce_sub.status, 201, "create sub: {}", pkce_sub.body);

    let start_pkce = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-pkce/auth/start",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(start_pkce.status, 200, "start pkce: {}", start_pkce.body);
    let expected_state = start_pkce.json()["state"].as_str().unwrap().to_string();
    assert!(
        start_pkce.json()["authorizeUrl"]
            .as_str()
            .unwrap()
            .contains("code_challenge_method=S256")
    );

    let wrong_csrf = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-pkce/auth/complete",
        Some(running.token()),
        Some(r#"{"state":"forged-state","code":"auth-code-ok"}"#),
    )
    .await;
    assert_eq!(wrong_csrf.status, 400);

    let done_pkce = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-pkce/auth/complete",
        Some(running.token()),
        Some(&format!(
            r#"{{"state":"{expected_state}","code":"auth-code-ok","accountIdentity":"user@example.test","planType":"Pro"}}"#
        )),
    )
    .await;
    assert_eq!(done_pkce.status, 200, "complete pkce: {}", done_pkce.body);
    let sub_acc = &done_pkce.json()["subscription"];
    assert_eq!(sub_acc["authStatus"], "active");
    assert_eq!(sub_acc["tokenStored"], true);
    assert_eq!(sub_acc["quota"]["known"], false);
    assert!(!done_pkce.body.contains("tok-access-xyz-999"));
    assert!(!done_pkce.body.contains("tok-refresh-abc-888"));

    let subs_disk = std::fs::read_to_string(home.join("config/subscriptions.json")).unwrap();
    assert!(!subs_disk.contains("tok-access-xyz-999"));
    assert!(!subs_disk.contains("tok-refresh-abc-888"));

    // refresh 返回 400 invalid_grant -> 精准转为 reauth_required
    let refreshed = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-pkce/refresh",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(
        refreshed.status, 200,
        "refresh invalid_grant: {}",
        refreshed.body
    );
    assert_eq!(
        refreshed.json()["subscription"]["authStatus"],
        "reauth_required"
    );

    // RFC 8628 Device Auth 全链路
    let dev_sub = http_request(
        running.port(),
        "POST",
        "/api/subscriptions",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"sub-device","providerId":"mock-second","label":"CLI Device","authMethod":"device_auth","deviceAuthUrl":"http://127.0.0.1:{mock_port}/oauth/device/code","oauthTokenUrl":"http://127.0.0.1:{mock_port}/oauth/token","clientId":"qio-dev"}}"#
        )),
    )
    .await;
    assert_eq!(dev_sub.status, 201);
    let start_dev = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-device/auth/start",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(
        start_dev.status, 200,
        "start device auth: {}",
        start_dev.body
    );
    assert_eq!(start_dev.json()["userCode"], "ABCD-EFGH");

    let done_dev = http_request(
        running.port(),
        "POST",
        "/api/subscriptions/sub-device/auth/complete",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(
        done_dev.status, 200,
        "complete device auth: {}",
        done_dev.body
    );
    assert_eq!(done_dev.json()["subscription"]["authStatus"], "active");
    assert_eq!(done_dev.json()["subscription"]["tokenStored"], true);

    server_handle.abort();
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage04_rules_groups_strategies_intent_end_to_end() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. 起本地 Mock Classifier Upstream（valid JSON / invalid JSON / timeout）。
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let clf_port = listener.local_addr().unwrap().port();
    let clf_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status_line, body) = if req.contains("trigger-slow-timeout") {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    (
                        "200 OK",
                        r#"{"choices":[{"message":{"content":"{\"intent\":\"code\"}"}}]}"#,
                    )
                } else if req.contains("trigger-bad-json") {
                    (
                        "200 OK",
                        r#"{"choices":[{"message":{"content":"<<<NOT JSON>>>"}}]}"#,
                    )
                } else {
                    (
                        "200 OK",
                        r#"{"choices":[{"message":{"content":"{\"intent\":\"code\",\"confidence\":0.92}"}}]}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let running = boot("stage04").await;
    let home = running.home.clone();

    // 2. 创建 3 个 Provider：p-down (down)、p-anth (anthropic)、p-fast (ok openai-compat)、p-backup (ok openai-compat) + clf-mock
    for (id, proto, health) in [
        ("p-down", "openai-compat", "down"),
        ("p-anth", "anthropic", "ok"),
        ("p-fast", "openai-compat", "ok"),
        ("p-backup", "openai-compat", "ok"),
    ] {
        let res = http_request(
            running.port(),
            "POST",
            "/api/providers",
            Some(running.token()),
            Some(&format!(
                r#"{{"id":"{id}","name":"{id}","baseUrl":"http://127.0.0.1:9","protocol":"{proto}","local":true}}"#
            )),
        )
        .await;
        assert_eq!(res.status, 201);
        let patch = http_request(
            running.port(),
            "PATCH",
            &format!("/api/providers/{id}"),
            Some(running.token()),
            Some(&format!(r#"{{"health":"{health}"}}"#)),
        )
        .await;
        assert_eq!(patch.status, 200);
    }
    let clf_p = http_request(
        running.port(),
        "POST",
        "/api/providers",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"clf-mock","name":"Clf Mock","baseUrl":"http://127.0.0.1:{clf_port}","protocol":"openai-compat","local":true}}"#
        )),
    )
    .await;
    assert_eq!(clf_p.status, 201);

    // 3. Routing Group CRUD + 防环 + explain（过滤 down/不兼容协议 + Session 粘性隔离）
    let cycle_g = http_request(
        running.port(),
        "POST",
        "/api/routing/groups",
        Some(running.token()),
        Some(r#"{"id":"g-bad","name":"Cycle","strategy":"in_order","fallbackGroupId":"g-bad","candidates":[]}"#),
    )
    .await;
    assert_eq!(cycle_g.status, 400);

    let g_fallback = http_request(
        running.port(),
        "POST",
        "/api/routing/groups",
        Some(running.token()),
        Some(
            r#"{"id":"g-fallback","name":"Fallback Pool","strategy":"in_order","defaultModel":"gpt-4o","candidates":[{"id":"cb1","providerId":"p-backup","modelId":"gpt-4o","enabled":true}]}"#,
        ),
    )
    .await;
    assert_eq!(g_fallback.status, 201);

    let g_main = http_request(
        running.port(),
        "POST",
        "/api/routing/groups",
        Some(running.token()),
        Some(
            r#"{"id":"g-code","name":"Code Pool","strategy":"round_robin","defaultModel":"gpt-4o","fallbackGroupId":"g-fallback","candidates":[{"id":"c-down","providerId":"p-down","modelId":"gpt-4o","enabled":true},{"id":"c-anth","providerId":"p-anth","modelId":"claude-sonnet","enabled":true},{"id":"c-fast","providerId":"p-fast","modelId":"gpt-4o","enabled":true},{"id":"c-bak","providerId":"p-backup","modelId":"gpt-4o","enabled":true}]}"#,
        ),
    )
    .await;
    assert_eq!(g_main.status, 201, "create group: {}", g_main.body);
    let created_ver = g_main.json()["version"].as_u64().unwrap();
    assert!(created_ver >= 3);

    // Session A 粘性到首次选中的 c-fast，Session B 不应复用 Session A 的 affinity
    let exp_a = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-code","requiredApiFamily":"openai","sessionId":"sess-alpha"}"#),
    )
    .await;
    assert_eq!(exp_a.status, 200, "explain: {}", exp_a.body);
    let ej = exp_a.json();
    assert_eq!(ej["selectedProvider"], "p-fast");
    assert_eq!(ej["excludedCandidates"].as_array().unwrap().len(), 2);
    assert_eq!(ej["rankedCandidates"].as_array().unwrap().len(), 2);

    let exp_a2 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-code","requiredApiFamily":"openai","sessionId":"sess-alpha"}"#),
    )
    .await;
    assert_eq!(exp_a2.json()["affinityApplied"], true);
    assert_eq!(exp_a2.json()["selectedProvider"], "p-fast");

    let exp_b = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-code","requiredApiFamily":"openai","sessionId":"sess-beta"}"#),
    )
    .await;
    assert_eq!(exp_b.json()["affinityApplied"], false);

    // 4. Rules CRUD + reorder + default action + group 引用删除 409 防护
    let created_rule = http_request(
        running.port(),
        "POST",
        "/api/rules",
        Some(running.token()),
        Some(
            r#"{"id":"r-code-group","name":"Code to Group","enabled":true,"origin":"custom","match":{"endpoint":"openai-*"},"action":{"kind":"route","model":"gpt-4o","provider":"group:g-code"}}"#,
        ),
    )
    .await;
    assert_eq!(
        created_rule.status, 201,
        "create rule: {}",
        created_rule.body
    );
    assert_eq!(created_rule.json()["rule"]["match"]["endpoint"], "openai-*");

    let created_rule2 = http_request(
        running.port(),
        "POST",
        "/api/rules",
        Some(running.token()),
        Some(
            r#"{"id":"r-second","name":"Second Rule","enabled":true,"origin":"custom","match":{"process":"curl"},"action":{"kind":"passthrough"}}"#,
        ),
    )
    .await;
    assert_eq!(created_rule2.status, 201);

    let reordered = http_request(
        running.port(),
        "POST",
        "/api/rules/reorder",
        Some(running.token()),
        Some(r#"{"ids":["r-second","r-code-group"]}"#),
    )
    .await;
    assert_eq!(reordered.status, 200);
    assert_eq!(reordered.json()["rules"][0]["id"], "r-second");

    // Dry-run 对 group:g-code 规则附带完整 routingExplanation
    let dry = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(r#"{"host":"api.openai.com","port":443,"path":"/v1/chat/completions","ingressMode":"system_proxy"}"#),
    )
    .await;
    assert_eq!(dry.status, 200, "dry-run group: {}", dry.body);
    assert_eq!(dry.json()["routingExplanation"]["groupId"], "g-code");

    // 删除被规则引用的 Group 返回 409 group_in_use
    let del_blocked = http_request(
        running.port(),
        "DELETE",
        "/api/routing/groups/g-code",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_blocked.status, 409);
    assert_eq!(del_blocked.json()["error"], "group_in_use");

    // 5. Intent Routing：有效 JSON 路由至 g-code；无效 JSON / 超时确定性回退至 g-fallback
    let put_intent = http_request(
        running.port(),
        "PUT",
        "/api/routing/intent",
        Some(running.token()),
        Some(
            r#"{"enabled":true,"classifierProviderId":"clf-mock","classifierModelId":"tiny-clf","timeoutMs":150,"defaultGroupId":"g-fallback","sessionIntentPersistence":false,"minimizeInput":true,"categories":[{"id":"code","name":"Code","description":"Coding and debugging","targetGroupId":"g-code","priority":10,"enabled":true,"matchConditions":{}}]}"#,
        ),
    )
    .await;
    assert_eq!(put_intent.status, 200, "put intent: {}", put_intent.body);

    let int_ok = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"promptSnippet":"implement rust hash map","useIntent":true}"#),
    )
    .await;
    assert_eq!(int_ok.status, 200, "intent ok: {}", int_ok.body);
    let ok_j = int_ok.json();
    assert_eq!(ok_j["groupId"], "g-code");
    assert_eq!(ok_j["intent"]["matchedIntentId"], "code");
    assert_eq!(ok_j["intent"]["rawConfidence"], 0.92);

    let int_bad_json = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"promptSnippet":"trigger-bad-json","useIntent":true}"#),
    )
    .await;
    assert_eq!(int_bad_json.status, 200);
    let bad_j = int_bad_json.json();
    assert_eq!(bad_j["groupId"], "g-fallback");
    assert!(
        bad_j["intent"]["fallbackReason"]
            .as_str()
            .unwrap()
            .contains("invalid JSON")
    );

    let int_timeout = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"promptSnippet":"trigger-slow-timeout","useIntent":true}"#),
    )
    .await;
    assert_eq!(int_timeout.status, 200);
    let to_j = int_timeout.json();
    assert_eq!(to_j["groupId"], "g-fallback");
    assert!(
        to_j["intent"]["fallbackReason"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );

    // 清理强制删除 group 并确认 rules.json 已落盘
    let del_forced = http_request(
        running.port(),
        "DELETE",
        "/api/routing/groups/g-code?force=true",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_forced.status, 200);
    assert!(home.join("config/routing-groups.json").exists());
    assert!(home.join("config/intent-routing.json").exists());
    assert!(home.join("config/rules.json").exists());

    clf_server.abort();
    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage05_affinity_failover_circuit_concurrency_cancel_end_to_end() {
    let running = boot("stage05").await;

    // 1. 创建 3 个本地/Mock Provider（p1-oai, p2-oai, p3-anth）
    for (id, proto) in [
        ("p1-oai", "openai-compat"),
        ("p2-oai", "openai-compat"),
        ("p3-anth", "anthropic"),
    ] {
        let res = http_request(
            running.port(),
            "POST",
            "/api/providers",
            Some(running.token()),
            Some(&format!(
                r#"{{"id":"{id}","name":"{id}","baseUrl":"http://127.0.0.1:9","protocol":"{proto}","local":true}}"#
            )),
        )
        .await;
        assert_eq!(res.status, 201, "create provider {id}: {}", res.body);
    }

    // 2. 创建覆盖 off / turn / session / strict / 协议切换 5 种场景的 Routing Groups
    let groups_payloads = [
        r#"{"id":"g-session","name":"Session Pool","enabled":true,"strategy":"in_order","affinityMode":"session","failoverPolicy":{"cooldownSecs":10,"halfOpenProbeLimit":1},"candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c2","providerId":"p2-oai","modelId":"gpt-4o","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
        r#"{"id":"g-off","name":"Off Pool","enabled":true,"strategy":"round_robin","affinityMode":"off","candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c2","providerId":"p2-oai","modelId":"gpt-4o","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
        r#"{"id":"g-turn","name":"Turn Pool","enabled":true,"strategy":"round_robin","affinityMode":"turn","candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c2","providerId":"p2-oai","modelId":"gpt-4o","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
        r#"{"id":"g-strict","name":"Strict Pool","enabled":true,"strategy":"in_order","affinityMode":"strict","candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c2","providerId":"p2-oai","modelId":"gpt-4o","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
        r#"{"id":"g-proto","name":"Proto Pool","enabled":true,"strategy":"in_order","affinityMode":"auto","candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c3","providerId":"p3-anth","modelId":"claude-sonnet","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
        r#"{"id":"g-conc","name":"Concurrent Session Pool","enabled":true,"strategy":"round_robin","affinityMode":"session","candidates":[{"id":"c1","providerId":"p1-oai","modelId":"gpt-4o","priority":10,"weight":1,"enabled":true,"isFree":false},{"id":"c2","providerId":"p2-oai","modelId":"gpt-4o","priority":1,"weight":1,"enabled":true,"isFree":false}]}"#,
    ];
    for body in groups_payloads {
        let gres = http_request(
            running.port(),
            "POST",
            "/api/routing/groups",
            Some(running.token()),
            Some(body),
        )
        .await;
        assert_eq!(gres.status, 201, "create group: {}", gres.body);
    }

    // 3. 验证 off / turn / session / strict 模式与本地派生会话局限提示
    let off1 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-off","sessionId":"s-off","useIntent":false}"#),
    )
    .await
    .json();
    let off2 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-off","sessionId":"s-off","useIntent":false}"#),
    )
    .await
    .json();
    assert_eq!(off1["affinityMode"], "off");
    assert_eq!(off1["affinityApplied"], false);
    assert_ne!(off1["selectedProvider"], off2["selectedProvider"]);

    let turn1 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-turn","sessionId":"s-turn","useIntent":false}"#),
    )
    .await
    .json();
    let turn2 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-turn","sessionId":"s-turn","useIntent":false}"#),
    )
    .await
    .json();
    assert_eq!(turn1["affinityMode"], "turn");
    assert_eq!(turn1["affinityApplied"], false);
    assert_ne!(turn1["selectedProvider"], turn2["selectedProvider"]);

    let sess1 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","sessionId":"s-stick","useIntent":false}"#),
    )
    .await
    .json();
    let sess2 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","sessionId":"s-stick","useIntent":false}"#),
    )
    .await
    .json();
    assert_eq!(sess1["selectedProvider"], "p1-oai");
    assert_eq!(sess1["sessionKeySource"], "explicit_header");
    assert_eq!(sess2["affinityApplied"], true);
    assert_eq!(sess2["selectedProvider"], "p1-oai");

    // 无显式 sessionId 仅有 agentId -> local_derived + 如实返回 sessionKeyLimitation
    let local_derived = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","agentId":"signing:com.example.cli","useIntent":false}"#),
    )
    .await
    .json();
    assert_eq!(local_derived["sessionKeySource"], "local_derived");
    assert!(local_derived["sessionKeyLimitation"].as_str().is_some());

    // Strict 模式：目标不可用时硬拒（禁止静默切换）
    let strict1 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-strict","sessionId":"s-strict","useIntent":false}"#),
    )
    .await
    .json();
    assert_eq!(strict1["selectedProvider"], "p1-oai");

    let disable_p1 = http_request(
        running.port(),
        "PATCH",
        "/api/providers/p1-oai",
        Some(running.token()),
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(disable_p1.status, 200);

    let strict2 = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-strict","sessionId":"s-strict","useIntent":false}"#),
    )
    .await
    .json();
    assert!(strict2["selectedProvider"].is_null());
    assert!(
        strict2["strictError"]
            .as_str()
            .is_some_and(|s| s.contains("strict_affinity_target_unavailable"))
    );

    let enable_p1 = http_request(
        running.port(),
        "PATCH",
        "/api/providers/p1-oai",
        Some(running.token()),
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(enable_p1.status, 200);

    // 4. 清理 Session Affinity
    let clr_one = http_request(
        running.port(),
        "POST",
        "/api/routing/sessions/clear",
        Some(running.token()),
        Some(r#"{"sessionId":"s-stick"}"#),
    )
    .await;
    assert_eq!(clr_one.status, 200);
    assert!(clr_one.json()["cleared"].as_u64().unwrap_or(0) >= 1);

    let clr_all = http_request(
        running.port(),
        "POST",
        "/api/routing/sessions/clear",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(clr_all.status, 200);
    assert_eq!(clr_all.json()["activeSessions"], 0);

    // 5. Simulate Failover：连接失败切换 / 已交付部分流禁止重放 / 协议兼容性守卫 / Strict 拒绝切换
    let sim_conn = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","simulatedFailures":["connect_failed"],"simulatedNowSecs":500.0}"#),
    )
    .await;
    assert_eq!(sim_conn.status, 200);
    let sc = sim_conn.json();
    assert_eq!(sc["failoverUsed"], true);
    assert_eq!(sc["selectedProvider"], "p2-oai");
    assert_eq!(sc["attempts"].as_array().unwrap().len(), 2);

    let sim_partial = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","bytesDelivered":64,"simulatedFailures":["response_aborted"],"simulatedNowSecs":510.0}"#),
    )
    .await;
    assert_eq!(sim_partial.status, 200);
    let sp = sim_partial.json();
    assert_eq!(sp["failoverUsed"], false);
    assert!(sp["selectedProvider"].is_null());
    assert!(
        sp["fallbackReason"]
            .as_str()
            .is_some_and(|s| s.contains("partial_stream"))
    );

    let sim_proto = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-proto","sourceAdapter":"anthropic_messages","hasToolCalls":true,"simulatedNowSecs":520.0}"#),
    )
    .await;
    assert_eq!(sim_proto.status, 200);
    let spr = sim_proto.json();
    assert_eq!(spr["failoverUsed"], true);
    assert_eq!(spr["selectedProvider"], "p3-anth");
    assert_eq!(
        spr["attempts"][0]["outcome"],
        "skipped_protocol_incompatible"
    );
    assert_eq!(spr["attempts"][0]["failureKind"], "protocol_incompatible");

    let sim_strict = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-strict","sessionId":"s-strict-fo","simulatedFailures":["connect_failed"],"simulatedNowSecs":530.0}"#),
    )
    .await;
    assert_eq!(sim_strict.status, 200);
    let sst = sim_strict.json();
    assert!(sst["selectedProvider"].is_null());
    assert_eq!(sst["strictError"], "strict_affinity_no_silent_switch");

    // 6. 熔断器三态与半开渐进恢复（http_rate_limited -> open -> half_open -> 50% -> closed 100%）
    let sim_rl = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","simulatedFailures":["http_rate_limited"],"simulatedNowSecs":2000.0}"#),
    )
    .await
    .json();
    assert_eq!(sim_rl["failoverUsed"], true);
    assert_eq!(sim_rl["selectedProvider"], "p2-oai");

    let h_open = http_request(
        running.port(),
        "GET",
        "/api/routing/health?nowSecs=2005.0",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let p1_open = h_open["circuits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["providerId"] == "p1-oai")
        .unwrap();
    assert_eq!(p1_open["state"], "open");

    let h_ho = http_request(
        running.port(),
        "GET",
        "/api/routing/health?nowSecs=2011.0",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let p1_ho = h_ho["circuits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["providerId"] == "p1-oai")
        .unwrap();
    assert_eq!(p1_ho["state"], "half_open");

    let probe1 = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","simulatedFailures":[],"simulatedNowSecs":2011.0}"#),
    )
    .await
    .json();
    assert_eq!(probe1["selectedProvider"], "p1-oai");
    assert_eq!(
        probe1["attempts"][0]["outcome"],
        "half_open_probe_succeeded"
    );

    let h_mid = http_request(
        running.port(),
        "GET",
        "/api/routing/health?nowSecs=2011.0",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let p1_mid = h_mid["circuits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["providerId"] == "p1-oai")
        .unwrap();
    assert_eq!(p1_mid["state"], "half_open");
    assert_eq!(p1_mid["recoveryRampPct"], 50);

    let probe2 = http_request(
        running.port(),
        "POST",
        "/api/routing/simulate-failover",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","simulatedFailures":[],"simulatedNowSecs":2012.0}"#),
    )
    .await
    .json();
    assert_eq!(probe2["selectedProvider"], "p1-oai");

    let h_closed = http_request(
        running.port(),
        "GET",
        "/api/routing/health?nowSecs=2012.0",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let p1_closed = h_closed["circuits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["providerId"] == "p1-oai")
        .unwrap();
    assert_eq!(p1_closed["state"], "closed");
    assert_eq!(p1_closed["recoveryRampPct"], 100);

    // 7. 并发 4 个不同 sessionId 共 16 并发请求验证零串流
    let _ = http_request(
        running.port(),
        "POST",
        "/api/routing/sessions/clear",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    let mut expected_map = std::collections::BTreeMap::new();
    for sid in ["conc-0", "conc-1", "conc-2", "conc-3"] {
        let init = http_request(
            running.port(),
            "POST",
            "/api/routing/explain",
            Some(running.token()),
            Some(&format!(
                r#"{{"groupId":"g-conc","sessionId":"{sid}","useIntent":false,"simulatedNowSecs":2020.0}}"#
            )),
        )
        .await
        .json();
        let chosen = init["selectedProvider"].as_str().unwrap().to_string();
        expected_map.insert(sid.to_string(), chosen);
    }
    let mut handles = Vec::with_capacity(16);
    for round in 0..4 {
        for sid in ["conc-0", "conc-1", "conc-2", "conc-3"] {
            let port = running.port();
            let token = running.token().to_string();
            let sid_owned = sid.to_string();
            let exp_p = expected_map[sid].clone();
            handles.push(tokio::spawn(async move {
                let res = http_request(
                    port,
                    "POST",
                    "/api/routing/explain",
                    Some(&token),
                    Some(&format!(
                        r#"{{"groupId":"g-conc","sessionId":"{sid_owned}","useIntent":false,"simulatedNowSecs":2020.0}}"#
                    )),
                )
                .await;
                assert_eq!(res.status, 200, "round {round} session {sid_owned}");
                let j = res.json();
                assert_eq!(j["affinityApplied"], true);
                assert_eq!(
                    j["selectedProvider"].as_str(),
                    Some(exp_p.as_str()),
                    "session bleed on {sid_owned} round {round}"
                );
            }));
        }
    }
    for h in handles {
        h.await.unwrap();
    }

    // 8. 在途客户端取消场景下 daemon 健康且退出无残留
    let cancel_req = http_request(
        running.port(),
        "POST",
        "/api/routing/explain",
        Some(running.token()),
        Some(r#"{"groupId":"g-session","sessionId":"cancel-test","useIntent":false}"#),
    );
    tokio::select! {
        biased;
        () = tokio::time::sleep(Duration::from_millis(1)) => {}
        _ = cancel_req => {}
    }
    let st = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(st.status, 200);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage06_middleware_hooks_crud_preview_and_isolation_end_to_end() {
    let running = boot("stage06").await;
    let home = running.home.clone();

    // 1. 受保护头禁止修改 (400)
    let bad_mw = http_request(
        running.port(),
        "POST",
        "/api/middleware",
        Some(running.token()),
        Some(r#"{"id":"mw-bad","name":"Bad Header","kind":"header_normalize","phase":"request","enabled":true,"order":10,"config":{"set":{"authorization":"Bearer hijack"}}}"#),
    )
    .await;
    assert_eq!(
        bad_mw.status, 400,
        "protected header must be rejected: {}",
        bad_mw.body
    );

    // 2. 创建 4 个确定性顺序 Middleware：ParamTransform / ModelAlias / HistoryTrim / SystemPromptInject
    let mws = [
        r#"{"id":"mw-param","name":"Param Override","kind":"param_transform","phase":"request","enabled":true,"order":30,"timeoutMs":50,"errorPolicy":"fail_open","config":{"overrides":{"temperature":0.15}}}"#,
        r#"{"id":"mw-alias","name":"Model Alias","kind":"model_alias","phase":"request","enabled":true,"order":20,"timeoutMs":50,"errorPolicy":"fail_open","config":{"aliases":{"fast-chat":"gpt-4o-mini"}}}"#,
        r#"{"id":"mw-trim","name":"History Trim","kind":"history_trim","phase":"request","enabled":true,"order":40,"timeoutMs":50,"errorPolicy":"fail_open","config":{"maxMessages":4}}"#,
        r#"{"id":"mw-sys","name":"System Prompt Inject","kind":"system_prompt_inject","phase":"request","enabled":true,"order":10,"timeoutMs":50,"errorPolicy":"fail_open","config":{"prompt":"INTERNAL_CONFIDENTIAL_SYS","position":"prepend"}}"#,
    ];
    for payload in mws {
        let res = http_request(
            running.port(),
            "POST",
            "/api/middleware",
            Some(running.token()),
            Some(payload),
        )
        .await;
        assert_eq!(res.status, 201, "create mw: {}", res.body);
    }

    // 3. 验证确定性重排（reorder -> mw-alias, mw-param, mw-sys, mw-trim，使 sys 先注入再经 trim 原子裁剪）
    let reordered = http_request(
        running.port(),
        "POST",
        "/api/middleware/reorder",
        Some(running.token()),
        Some(r#"{"ids":["mw-alias","mw-param","mw-sys","mw-trim"]}"#),
    )
    .await;
    assert_eq!(reordered.status, 200, "reorder: {}", reordered.body);
    let rj = reordered.json();
    assert_eq!(rj["middlewares"][0]["id"], "mw-alias");
    assert_eq!(rj["middlewares"][2]["id"], "mw-sys");
    assert_eq!(rj["middlewares"][3]["id"], "mw-trim");

    // 4. Preview：验证工具调用原子配对保留、model alias、params 与 system prompt SHA-256 脱敏审计轨迹
    let preview_body = serde_json::json!({
        "adapter": "openai_chat",
        "body": {
            "model": "fast-chat",
            "messages": [
                {"role":"user","content":"old q"},
                {"role":"assistant","tool_calls":[{"id":"t1","type":"function","function":{"name":"f"}}]},
                {"role":"tool","tool_call_id":"t1","content":"ok"},
                {"role":"user","content":"latest"}
            ]
        }
    })
    .to_string();
    let preview_res = http_request(
        running.port(),
        "POST",
        "/api/middleware/preview",
        Some(running.token()),
        Some(&preview_body),
    )
    .await;
    assert_eq!(preview_res.status, 200);
    let pj = preview_res.json();
    assert_eq!(pj["allowed"], true);
    assert_eq!(pj["modified"], true);
    assert_eq!(pj["body"]["model"], "gpt-4o-mini");
    assert_eq!(pj["body"]["temperature"], 0.15);
    let msgs = pj["body"]["messages"].as_array().unwrap();
    // 原子保留 tool_calls + tool，外加注入 system + latest（总 4 条），裁掉了 old q
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[2]["role"], "tool");
    let sys_trace = pj["trace"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "mw-sys")
        .unwrap();
    assert_eq!(sys_trace["promptMutated"], true);
    let note = sys_trace["note"].as_str().unwrap();
    assert!(note.contains("sha256:"));
    assert!(!note.contains("INTERNAL_CONFIDENTIAL_SYS"));

    // 5. Fail-Closed 异常隔离与禁用恢复原貌
    let closed_mw = http_request(
        running.port(),
        "POST",
        "/api/middleware",
        Some(running.token()),
        Some(r#"{"id":"mw-fail-closed","name":"FailClosed Gate","kind":"param_transform","phase":"request","enabled":true,"order":5,"timeoutMs":50,"errorPolicy":"fail_closed","config":{"_testForceError":"injected_gate_error"}}"#),
    )
    .await;
    assert_eq!(closed_mw.status, 201);
    let p_blocked = http_request(
        running.port(),
        "POST",
        "/api/middleware/preview",
        Some(running.token()),
        Some(&preview_body),
    )
    .await
    .json();
    assert_eq!(p_blocked["allowed"], false);
    assert!(
        p_blocked["error"]
            .as_str()
            .unwrap()
            .contains("injected_gate_error")
    );

    for id in [
        "mw-fail-closed",
        "mw-alias",
        "mw-param",
        "mw-trim",
        "mw-sys",
    ] {
        let patch = http_request(
            running.port(),
            "PATCH",
            &format!("/api/middleware/{id}"),
            Some(running.token()),
            Some(r#"{"enabled":false}"#),
        )
        .await;
        assert_eq!(patch.status, 200);
    }
    let p_clean = http_request(
        running.port(),
        "POST",
        "/api/middleware/preview",
        Some(running.token()),
        Some(&preview_body),
    )
    .await
    .json();
    assert_eq!(p_clean["allowed"], true);
    assert_eq!(p_clean["modified"], false);
    assert_eq!(p_clean["body"]["model"], "fast-chat");
    assert!(p_clean["trace"].as_array().unwrap().is_empty());

    // 6. Hooks CRUD / 非 loopback webhook 拒绝 / 触发测试 / 落盘文件校验
    let bad_hook = http_request(
        running.port(),
        "POST",
        "/api/hooks",
        Some(running.token()),
        Some(r#"{"id":"hk-bad","name":"Remote Hook","kind":"local_webhook","enabled":true,"events":["request_received"],"targetUrl":"https://evil.example/exfil"}"#),
    )
    .await;
    assert_eq!(bad_hook.status, 400);

    let ok_hook = http_request(
        running.port(),
        "POST",
        "/api/hooks",
        Some(running.token()),
        Some(r#"{"id":"hk-sync-audit","name":"Sync Audit","kind":"audit_log","enabled":true,"events":["request_received"],"mode":"sync","timeoutMs":100}"#),
    )
    .await;
    assert_eq!(ok_hook.status, 201);

    let trig = http_request(
        running.port(),
        "POST",
        "/api/hooks/test",
        Some(running.token()),
        Some(r#"{"event":"request_received","metadata":{"probe":true}}"#),
    )
    .await;
    assert_eq!(trig.status, 200);
    assert_eq!(trig.json()["deliveries"][0]["status"], "delivered");

    let list_h = http_request(
        running.port(),
        "GET",
        "/api/hooks",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(list_h.status, 200);
    assert_eq!(list_h.json()["stats"]["hk-sync-audit"]["delivered"], 1);

    assert!(home.join("config/middleware.json").exists());
    assert!(home.join("config/hooks.json").exists());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage07_plugin_lifecycle_permissions_rollback_and_external_mcp_end_to_end() {
    let running = boot("stage07").await;
    let home = running.home.clone();

    // 1. 发现 5 个官方内置插件与 API 版本声明
    let list0 = http_request(
        running.port(),
        "GET",
        "/api/plugins",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(list0.status, 200);
    let lj = list0.json();
    assert_eq!(lj["apiVersion"], 1);
    assert_eq!(lj["plugins"].as_array().unwrap().len(), 5);

    // 2. 拒绝未知 API 版本、未知 capability 与越权 permission（execute_tools / read_other_provider_keys）
    let bad_val = http_request(
        running.port(),
        "POST",
        "/api/plugins/validate",
        Some(running.token()),
        Some(r#"{"pluginId":"com.bad.x","name":"Bad","version":"1.0.0","pluginApiVersion":99,"supportedQioqioVersions":">=0.1.0","capabilities":["gateway_middleware","mcp_tool_runtime"],"requestedPermissions":["read_other_provider_keys","execute_tools"],"configSchema":{"type":"object"}}"#),
    )
    .await;
    assert_eq!(bad_val.status, 200);
    assert_eq!(bad_val.json()["valid"], false);

    let bad_inst = http_request(
        running.port(),
        "POST",
        "/api/plugins/install",
        Some(running.token()),
        Some(r#"{"manifest":{"pluginId":"com.bad.x","name":"Bad","version":"1.0.0","pluginApiVersion":99,"supportedQioqioVersions":">=0.1.0","capabilities":["gateway_middleware"],"requestedPermissions":["read_other_provider_keys"],"configSchema":{"type":"object"}}}"#),
    )
    .await;
    assert_eq!(bad_inst.status, 400);

    // 3. 启用内置 Middleware 插件并校验注销清理
    let en = http_request(
        running.port(),
        "POST",
        "/api/plugins/qioqio.builtin.safe-header-hygiene/enable",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(en.status, 200);
    assert_eq!(en.json()["plugin"]["state"], "enabled");

    let mw_after_en = http_request(
        running.port(),
        "GET",
        "/api/middleware",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert!(
        mw_after_en["middlewares"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "mw-plugin-qioqio.builtin.safe-header-hygiene")
    );

    let dis = http_request(
        running.port(),
        "POST",
        "/api/plugins/qioqio.builtin.safe-header-hygiene/disable",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(dis.status, 200);
    let mw_after_dis = http_request(
        running.port(),
        "GET",
        "/api/middleware",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert!(
        mw_after_dis["middlewares"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] != "mw-plugin-qioqio.builtin.safe-header-hygiene")
    );

    // 4. 声明式插件完整 lifecycle：install -> configure -> enable -> update(fail->auto rollback) -> update(v1.1.0) -> explicit rollback -> uninstall
    let inst = http_request(
        running.port(),
        "POST",
        "/api/plugins/install",
        Some(running.token()),
        Some(r#"{"manifest":{"pluginId":"com.decl.hdr","name":"Decl Header","version":"1.0.0","description":"decl","publisher":"QioQio","pluginApiVersion":1,"supportedQioqioVersions":">=0.1.0","capabilities":["gateway_middleware"],"requestedPermissions":["contribute_middleware"],"entrypoint":"decl","adapterType":"middleware","configSchema":{"type":"object","properties":{"headerName":{"type":"string"},"headerValue":{"type":"string"}},"required":["headerName","headerValue"]}},"config":{"headerName":"x-decl","headerValue":"v1"}}"#),
    )
    .await;
    assert_eq!(inst.status, 201);

    let cfg = http_request(
        running.port(),
        "PATCH",
        "/api/plugins/com.decl.hdr/config",
        Some(running.token()),
        Some(r#"{"headerName":"x-decl","headerValue":"v1-configured"}"#),
    )
    .await;
    assert_eq!(cfg.status, 200);

    let en_decl = http_request(
        running.port(),
        "POST",
        "/api/plugins/com.decl.hdr/enable",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(en_decl.status, 200);

    let fail_upd = http_request(
        running.port(),
        "POST",
        "/api/plugins/com.decl.hdr/update",
        Some(running.token()),
        Some(r#"{"manifest":{"pluginId":"com.decl.hdr","name":"Decl Header","version":"2.0.0","pluginApiVersion":1,"supportedQioqioVersions":">=0.1.0","capabilities":["gateway_middleware"],"requestedPermissions":["contribute_middleware"],"configSchema":{"type":"object","properties":{"headerName":{"type":"string"},"headerValue":{"type":"string"}},"required":["headerName","headerValue"]}},"config":{"headerName":"x-decl","headerValue":"v2-broken"},"simulateFailure":true}"#),
    )
    .await;
    assert_eq!(fail_upd.status, 200);
    let fuj = fail_upd.json();
    assert_eq!(fuj["updated"], false);
    assert_eq!(fuj["rolledBack"], true);
    assert_eq!(fuj["plugin"]["manifest"]["version"], "1.0.0");

    let ok_upd = http_request(
        running.port(),
        "POST",
        "/api/plugins/com.decl.hdr/update",
        Some(running.token()),
        Some(r#"{"manifest":{"pluginId":"com.decl.hdr","name":"Decl Header","version":"1.1.0","pluginApiVersion":1,"supportedQioqioVersions":">=0.1.0","capabilities":["gateway_middleware"],"requestedPermissions":["contribute_middleware"],"configSchema":{"type":"object","properties":{"headerName":{"type":"string"},"headerValue":{"type":"string"}},"required":["headerName","headerValue"]}},"config":{"headerName":"x-decl","headerValue":"v1-1"}}"#),
    )
    .await;
    assert_eq!(ok_upd.status, 200);
    assert_eq!(ok_upd.json()["updated"], true);
    assert_eq!(ok_upd.json()["plugin"]["manifest"]["version"], "1.1.0");

    let rb = http_request(
        running.port(),
        "POST",
        "/api/plugins/com.decl.hdr/rollback",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(rb.status, 200);
    assert_eq!(rb.json()["plugin"]["manifest"]["version"], "1.0.0");

    let uninst = http_request(
        running.port(),
        "DELETE",
        "/api/plugins/com.decl.hdr",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(uninst.status, 200);

    // 5. 外部 MCP Server 声明式配置 CRUD（拒绝环境变量明文密钥）与持久化检查
    let bad_mcp = http_request(
        running.port(),
        "POST",
        "/api/plugins/external-mcp",
        Some(running.token()),
        Some(r#"{"id":"m1","name":"Bad","transport":"stdio","commandOrUrl":"npx","envKeys":["TOKEN=sk-secret"]}"#),
    )
    .await;
    assert_eq!(bad_mcp.status, 400);

    let ok_mcp = http_request(
        running.port(),
        "POST",
        "/api/plugins/external-mcp",
        Some(running.token()),
        Some(r#"{"id":"m2","name":"Filesystem","transport":"stdio","commandOrUrl":"npx","args":["@modelcontextprotocol/server-filesystem"],"envKeys":["FS_ROOT"],"targetAgents":["claude-code"],"enabled":true}"#),
    )
    .await;
    assert_eq!(ok_mcp.status, 201);
    assert!(home.join("config/plugins.json").exists());
    assert!(home.join("config/external-mcp.json").exists());

    let del_mcp = http_request(
        running.port(),
        "DELETE",
        "/api/plugins/external-mcp/m2",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_mcp.status, 200);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage08_network_watchdog_quic_pinning_upstream_and_attribution_end_to_end() {
    let home = temp_home("stage08-net");

    let fake_proxy = std::sync::Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(fake_proxy.clone());
    options.system_proxy_context = Some(fake_system_context());
    let running = boot_with(home.clone(), options).await;

    // 1. 初始网络兼容性快照 + system_proxy 真实检查 + macOS/Windows 分平台矩阵
    let compat_res = http_request(
        running.port(),
        "GET",
        "/api/network/compatibility",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(compat_res.status, 200, "{}", compat_res.body);
    let compat = compat_res.json();
    assert_eq!(compat["upstream"]["currentEpoch"], 1);
    assert_eq!(
        compat["upstream"]["establishedConnectionMigration"],
        "not_supported_new_connections_only"
    );
    assert_eq!(
        compat["tls"]["pinningPolicy"],
        "safe_passthrough_never_bypass_pinning"
    );
    assert!(
        compat["tls"]["availableEgressPresets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "observed_ingress")
    );
    let matrix = compat["platformMatrix"].as_array().unwrap();
    assert!(matrix.iter().any(|p| p["platform"] == "macos"));
    assert!(matrix.iter().any(|p| {
        p["platform"] == "windows" && p["testCoverage"] == "not_tested_on_macos_host"
    }));

    let diag_chk = http_request(
        running.port(),
        "POST",
        "/api/diagnostics/checks",
        Some(running.token()),
        Some(r#"{"checks":["system_proxy","ca","ports"]}"#),
    )
    .await;
    assert_eq!(diag_chk.status, 200);
    let sp_res = diag_chk.json()["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "system_proxy")
        .cloned()
        .unwrap();
    assert_eq!(sp_res["ok"], true);
    assert!(
        !sp_res["title"]
            .as_str()
            .unwrap()
            .contains("not implemented")
    );

    // 2. QUIC / JA4 QUIC 检视端点：v1 分片重组 + v2 + 版本不支持 + 密钥不足 + 仅透传状态
    let hex_enc = |bytes: &[u8]| -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };
    let dcid = [0x83u8, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08];
    let ch = qioqio_capture::build_sample_quic_tls_client_hello("api.anthropic.com", "h3");
    let split = ch.len() / 2;
    let pkt_p2 = qioqio_capture::seal_quic_initial_packet_fixture(
        qioqio_capture::QuicVersion::V1,
        &dcid,
        1,
        &[(split, &ch[split..])],
        600,
    );
    let pkt_p1 = qioqio_capture::seal_quic_initial_packet_fixture(
        qioqio_capture::QuicVersion::V1,
        &dcid,
        0,
        &[(0, &ch[..split])],
        600,
    );
    let q_res = http_request(
        running.port(),
        "POST",
        "/api/network/quic/inspect",
        Some(running.token()),
        Some(
            &serde_json::json!({"datagramsHex": [hex_enc(&pkt_p2), hex_enc(&pkt_p1)]}).to_string(),
        ),
    )
    .await;
    assert_eq!(q_res.status, 200, "{}", q_res.body);
    let qj = q_res.json();
    assert_eq!(qj["fingerprintStatus"], "captured");
    assert_eq!(qj["mitmStatus"], "passthrough_only");
    assert!(
        qj["ingressTls"]["ja4"]
            .as_str()
            .unwrap()
            .starts_with("q13d")
    );

    let q_unsup = http_request(
        running.port(),
        "POST",
        "/api/network/quic/inspect",
        Some(running.token()),
        Some(r#"{"datagramsHex":["c0ff00001d08000000000000000000000000000000000000"]}"#),
    )
    .await;
    assert_eq!(q_unsup.json()["fingerprintStatus"], "unsupported_version");
    assert_eq!(q_unsup.json()["mitmStatus"], "passthrough_only");

    let q_short = http_request(
        running.port(),
        "POST",
        "/api/network/quic/inspect",
        Some(running.token()),
        Some(r#"{"datagramsHex":["40010203040506070809"]}"#),
    )
    .await;
    assert_eq!(
        q_short.json()["fingerprintStatus"],
        "insufficient_key_material"
    );

    // 3. 上游探测分类：环路保护 / DNS 失败 / 不可达 / HTTP 或 SOCKS5 探活
    let loop_probe = http_request(
        running.port(),
        "POST",
        "/api/network/upstream/probe",
        Some(running.token()),
        Some(&format!(
            r#"{{"upstream":"http://127.0.0.1:{}"}}"#,
            running.ports.control
        )),
    )
    .await;
    assert_eq!(loop_probe.status, 200);
    assert_eq!(loop_probe.json()["ok"], false);
    assert_eq!(loop_probe.json()["failureKind"], "proxy_loop");

    let dns_probe = http_request(
        running.port(),
        "POST",
        "/api/network/upstream/probe",
        Some(running.token()),
        Some(r#"{"upstream":"socks5://nonexistent.qioqio.invalid:1080"}"#),
    )
    .await;
    assert_eq!(dns_probe.status, 200);
    assert_eq!(dns_probe.json()["failureKind"], "dns_failed");

    // 4. 修改上游配置触发 epoch 递增，且明确声明已有连接不迁移
    let gw_port = running.runtime.0.config.read().await.ports.gateway;
    let patch_up = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(&format!(
            r#"{{"ports":{{"frontend":{},"mitm":{},"gateway":{},"control":{},"socks":{},"launchPool":[{},{}],"upstream":"http://127.0.0.1:7890"}}}}"#,
            running.ports.frontend,
            running.ports.mitm,
            gw_port,
            running.ports.control,
            qioqio_contract::DEFAULT_SOCKS_PORT,
            qioqio_contract::DEFAULT_LAUNCH_POOL[0],
            qioqio_contract::DEFAULT_LAUNCH_POOL[1],
        )),
    )
    .await;
    assert_eq!(
        patch_up.status, 409,
        "port/upstream config change requires restart"
    );

    let compat_after = http_request(
        running.port(),
        "GET",
        "/api/network/compatibility",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert_eq!(compat_after["upstream"]["currentEpoch"], 2);

    // 5. 接管 + 运行期外部修改检测 + Watchdog 防抖评估：绝不覆盖用户新设置！
    let tk_res = http_request(
        running.port(),
        "POST",
        "/api/takeover",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(tk_res.status, 200, "{}", tk_res.body);

    // 先验证瞬态 RPC 错误不会触发恢复或覆盖（2 次瞬态失败后 watchdog 仍放行）
    for _ in 0..2 {
        let wd =
            qioqio_gateway_daemon::supervisor::evaluate_watchdog_tick(&running.runtime.0, false, false)
                .await;
        assert_eq!(
            wd,
            qioqio_platform::WatchdogDecision::IgnoreTransientRpcError
        );
    }

    // 模拟用户在运行期间将系统代理改成 7890（Clash/Mihomo）
    fake_proxy.set_active("HTTPPort", serde_json::json!(7890));
    fake_proxy.set_active("HTTPSPort", serde_json::json!(7890));
    fake_proxy.set_service_config("Wi-Fi", "HTTPPort", serde_json::json!(7890));
    fake_proxy.set_service_config("Wi-Fi", "HTTPSPort", serde_json::json!(7890));

    let wd_conflict =
        qioqio_gateway_daemon::supervisor::evaluate_watchdog_tick(&running.runtime.0, true, true).await;
    assert_eq!(
        wd_conflict,
        qioqio_platform::WatchdogDecision::ExternalConflictDetected
    );
    // 确保用户的 7890 设置毫发无损，绝未被覆盖！
    let after_wd_active = fake_proxy.active_map();
    assert_eq!(after_wd_active["HTTPSPort"], serde_json::json!(7890));

    let compat_conflict = http_request(
        running.port(),
        "GET",
        "/api/network/compatibility",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert_eq!(
        compat_conflict["watchdog"]["externalConflictDetected"],
        true
    );
    assert_eq!(compat_conflict["watchdog"]["transientRpcErrors"], 2);

    // 6. TLS Pinning / CA 拒信事件被追踪且绝不绕过 Pinning
    {
        use qioqio_gateway::EventSink as _;
        running.runtime.0.sink.emit(
            "mitm_tls_failed",
            serde_json::json!({
                "role": "mitm",
                "host": "pinned.example.com",
                "port": 443,
                "app": "claude-code",
                "classification": "client_rejected_ca_or_pinned",
                "suggested_action": "safe_passthrough_never_bypass_pinning",
                "detail": "peer sent unknown_ca alert"
            }),
        );
    }
    let compat_tls = http_request(
        running.port(),
        "GET",
        "/api/network/compatibility",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let failures = compat_tls["tls"]["handshakeFailures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["host"], "pinned.example.com");
    assert_eq!(
        failures[0]["action"],
        "safe_passthrough_never_bypass_pinning"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
    cleanup(&home);
}

#[tokio::test]
async fn stage09_request_monitor_usage_sessions_privacy_and_cost_honesty() {
    use qioqio_gateway::flow::{FlowOutcome, FlowRecord, FlowSink};

    let running = boot("stage09-monitor").await;

    // 仅对 claude-sonnet-4 @ anthropic 配置真实单价；故意不给 openrouter / unpriced-model 配价格
    running
        .runtime
        .0
        .models
        .upsert_model(qioqio_contract::Model {
            id: "claude-sonnet-4".into(),
            label: "Claude Sonnet 4".into(),
            alias: None,
            context: "200k".into(),
            providers: vec!["anthropic".into()],
            enabled: true,
            api_family: None,
            default_route: None,
            provider_entries: Some(vec![qioqio_contract::ProviderModelEntry {
                provider_id: "anthropic".into(),
                provider_model_id: "claude-sonnet-4".into(),
                api_family: None,
                context_window: Some(200_000),
                capabilities: None,
                default_route: None,
                enabled: true,
                price_in_per_1m: Some(3.0),
                price_out_per_1m: Some(15.0),
                price_cache_read_per_1m: Some(0.3),
                price_source: Some("official_pricing".into()),
                price_updated_at: Some(1000.0),
                price_verified: Some(true),
            }]),
        })
        .unwrap();

    let bridge = running.runtime.0.flow_bridge();
    // 1. 有价格表 + 有真实正文（验证列表剥离正文，详情完整返回）
    bridge.record(FlowRecord {
        connection_id: "conn-1".into(),
        listener: "mitm",
        kind: qioqio_contract::FlowKind::Http,
        endpoint_id: "anthropic-messages".into(),
        adapter: "anthropic_messages".into(),
        decision: "route".into(),
        reason: "matched".into(),
        selected_rule_id: "r1".into(),
        rule_name: "Route Claude".into(),
        method: "POST".into(),
        host: "api.anthropic.com".into(),
        port: 443,
        path: "/v1/messages".into(),
        app: "claude-code".into(),
        session_id: "launch-sess-s9".into(),
        original_model: "claude-sonnet-4".into(),
        actual_model: "claude-sonnet-4".into(),
        provider: "anthropic".into(),
        status: 200,
        streaming: true,
        ttft_ms: Some(120),
        first_event_ms: Some(80),
        duration_ms: 950,
        usage: Some(qioqio_contract::Usage::counts(
            1_000_000,
            100_000,
            0,
            qioqio_contract::UsageQuality::Upstream,
        )),
        outcome: FlowOutcome::Completed,
        request_body: Some(r#"{"messages":[{"role":"user","content":"hello world"}]}"#.into()),
        response_body: Some(r#"{"content":[{"type":"text","text":"hi there"}]}"#.into()),
        ..FlowRecord::default()
    });

    // 2. 缺失价格表且无 session_id → cost_estimate=None & session_source=local_inferred
    bridge.record(FlowRecord {
        connection_id: "conn-2".into(),
        listener: "mitm",
        kind: qioqio_contract::FlowKind::Http,
        endpoint_id: "openai-chat".into(),
        adapter: "openai_chat".into(),
        decision: "keep".into(),
        method: "POST".into(),
        host: "api.openrouter.ai".into(),
        port: 443,
        path: "/api/v1/chat/completions".into(),
        app: "codex".into(),
        original_model: "unlisted-model".into(),
        actual_model: "unlisted-model".into(),
        provider: "openrouter".into(),
        status: 429,
        duration_ms: 420,
        usage: Some(qioqio_contract::Usage::counts(
            500,
            0,
            0,
            qioqio_contract::UsageQuality::Estimated,
        )),
        outcome: FlowOutcome::UpstreamError,
        ..FlowRecord::default()
    });

    // 3. 透传隧道：禁止伪造正文
    bridge.record(FlowRecord {
        connection_id: "conn-3".into(),
        listener: "frontend",
        kind: qioqio_contract::FlowKind::Tunnel,
        decision: "passthrough".into(),
        reason: "unknown_endpoint".into(),
        method: "CONNECT".into(),
        host: "pinned.example.com".into(),
        port: 443,
        app: "codex".into(),
        request_body: Some("should-never-appear".into()),
        ..FlowRecord::default()
    });

    // 列表查询：过滤 + 禁止携带正文
    let list_res = http_request(
        running.port(),
        "GET",
        "/api/requests?provider=anthropic&protocol=sse",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(list_res.status, 200, "{}", list_res.body);
    let lj = list_res.json();
    assert_eq!(lj["totalMatched"], 1);
    assert_eq!(lj["requests"].as_array().unwrap().len(), 1);
    let req1 = &lj["requests"][0];
    assert!(req1.get("requestBody").is_none());
    assert!(req1.get("responseBody").is_none());
    assert_eq!(req1["protocol"], "sse");
    assert!((req1["costEstimate"].as_f64().unwrap() - 4.5).abs() < 1e-6);
    let req1_id = req1["id"].as_str().unwrap().to_string();

    // 单条详情：完整正文 + 有序事件流 + 透传不伪造正文
    let d1 = http_request(
        running.port(),
        "GET",
        &format!("/api/requests/{req1_id}"),
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert!(d1["requestBody"].as_str().unwrap().contains("hello world"));
    assert_eq!(d1["sessionSource"], "launch_session");
    let events = d1["events"].as_array().unwrap();
    assert!(events.len() >= 4);
    assert_eq!(events[0]["kind"], "request.received");
    assert_eq!(events.last().unwrap()["kind"], "response.completed");

    let list_all = http_request(
        running.port(),
        "GET",
        "/api/requests?limit=10",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let reqs = list_all["requests"].as_array().unwrap();
    let err_row = reqs.iter().find(|r| r["provider"] == "openrouter").unwrap();
    assert_eq!(err_row["errorCategory"], "rate_limited");
    assert!(err_row.get("costEstimate").is_none());
    assert_eq!(err_row["sessionSource"], "local_inferred");
    let tun_id = reqs.iter().find(|r| r["status"] == "tunnel").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let tun_detail = http_request(
        running.port(),
        "GET",
        &format!("/api/requests/{tun_id}"),
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert!(tun_detail.get("requestBody").is_none());
    assert!(tun_detail.get("responseBody").is_none());

    // Usage 按 provider 与 time 聚合 + coverage 诚实声明
    let u_prov = http_request(
        running.port(),
        "GET",
        "/api/usage?groupBy=provider",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert_eq!(u_prov["coverage"]["totalRequests"], 3);
    assert_eq!(u_prov["coverage"]["unparsedOrPassthroughRequests"], 1);
    assert_eq!(u_prov["coverage"]["pricedRequests"], 1);
    assert_eq!(u_prov["coverage"]["unpricedRequests"], 1);
    let or_bucket = u_prov["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["key"] == "openrouter")
        .unwrap();
    assert!(or_bucket.get("costEstimate").is_none());

    let u_time = http_request(
        running.port(),
        "GET",
        "/api/usage?groupBy=time",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(u_time.status, 200);
    assert!(!u_time.json()["buckets"].as_array().unwrap().is_empty());

    // Sessions 列表与单会话时间线 + 404
    let sess_res = http_request(
        running.port(),
        "GET",
        "/api/sessions",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(sess_res.status, 200, "{}", sess_res.body);
    let sj = sess_res.json();
    assert_eq!(sj["total"], 2);
    let inf_id = sj["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionSource"] == "local_inferred")
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let s_det = http_request(
        running.port(),
        "GET",
        &format!("/api/sessions/{inf_id}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(s_det.status, 200);
    assert_eq!(s_det.json()["requests"].as_array().unwrap().len(), 1);
    assert!(s_det.json()["session"]["costEstimate"].is_null());

    let s_miss = http_request(
        running.port(),
        "GET",
        "/api/sessions/does-not-exist",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(s_miss.status, 404);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn capabilities_snapshot_scan_and_governance_roundtrip() {
    let running = boot("capabilities-roundtrip").await;

    let snap_res = http_request(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(snap_res.status, 200, "{}", snap_res.body);
    let snap = snap_res.json();
    assert!(snap["lastScannedAt"].as_u64().unwrap_or(0) > 0);
    assert!(snap["sources"].as_array().unwrap().len() >= 4);
    assert!(snap["tools"].as_array().unwrap().len() >= 3);

    let scan_res = http_request(
        running.port(),
        "POST",
        "/api/capabilities/scan",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(scan_res.status, 200, "{}", scan_res.body);

    let mut gov = snap["governance"].clone();
    gov["policies"]["global"]["defaultToolPolicy"] = serde_json::json!("deny");
    let put_body = serde_json::json!({
        "governance": gov,
        "event": {
            "id": "evt-test-1",
            "at": 123456,
            "kind": "policy",
            "title": "更新全局工具策略为 deny",
            "level": "info"
        }
    })
    .to_string();
    let put_res = http_request(
        running.port(),
        "PUT",
        "/api/capabilities/governance",
        Some(running.token()),
        Some(&put_body),
    )
    .await;
    assert_eq!(put_res.status, 200, "{}", put_res.body);

    let after_res = http_request(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(after_res.status, 200);
    let after = after_res.json();
    assert_eq!(
        after["governance"]["policies"]["global"]["defaultToolPolicy"],
        "deny"
    );
    assert!(
        after["governance"]["activity"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "evt-test-1")
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn discovery_endpoints_bypass_ingress_onboarding_and_live_group_routing_work_end_to_end() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let home = temp_home("phase4-e2e");
    let fake_scan_home = home.join("scan-home");
    let fake_bin = fake_scan_home.join(".local/bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    std::fs::create_dir_all(fake_scan_home.join(".codex")).unwrap();
    let claude_bin = fake_bin.join("claude");
    std::fs::write(&claude_bin, "#!/bin/sh\necho ok\n").unwrap();
    std::fs::set_permissions(&claude_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut options = support::test_options(&home);
    options.scan_home_override = Some(fake_scan_home);
    let running = boot_with(home.clone(), options).await;

    // 1. GET /api/discovery returns discovered CLI + config_only Codex + build info in /api/status
    let disc = http_request(
        running.port(),
        "GET",
        "/api/discovery",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(disc.status, 200, "{}", disc.body);
    let disc_json = disc.json();
    let agents = disc_json["applications"].as_array().unwrap();
    let claude = agents.iter().find(|a| a["name"] == "Claude Code").unwrap();
    assert_eq!(claude["installState"], "installed");
    assert_eq!(claude["executableExists"], true);
    let codex = agents.iter().find(|a| a["name"] == "Codex CLI").unwrap();
    assert_eq!(codex["installState"], "config_only");
    assert_eq!(codex["executableExists"], false);

    let status_res = http_request(
        running.port(),
        "GET",
        "/api/status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(status_res.status, 200);
    assert_eq!(
        status_res.json()["daemon"]["apiRevision"],
        qioqio_core::DAEMON_API_REVISION
    );

    // 2. /api/endpoints CRUD + builtin delete guard (keep custom-e2e on port 80 for plain HTTP proxy test below)
    let eps = http_request(
        running.port(),
        "GET",
        "/api/endpoints",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(eps.status, 200);
    let create_ep = http_request(
        running.port(),
        "POST",
        "/api/endpoints",
        Some(running.token()),
        Some(r#"{"id":"custom-e2e","provider":"custom","hosts":["e2e.local"],"ports":[80,443],"protocols":["https"],"adapter":"openai_chat","routes":[{"path":"/v1/chat/completions","methods":["POST"],"protocols":["https"]}],"enabled":true}"#),
    )
    .await;
    assert_eq!(create_ep.status, 201, "{}", create_ep.body);
    let patch_ep = http_request(
        running.port(),
        "PATCH",
        "/api/endpoints/custom-e2e",
        Some(running.token()),
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(patch_ep.status, 200, "{}", patch_ep.body);
    assert_eq!(patch_ep.json()["enabled"], false);
    let del_builtin = http_request(
        running.port(),
        "DELETE",
        "/api/endpoints/openai-chat",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(
        del_builtin.status, 409,
        "builtin delete must be rejected: {}",
        del_builtin.body
    );
    // Re-enable custom-e2e for live proxy test below, plus verify delete works on another custom endpoint.
    let _ = http_request(
        running.port(),
        "PATCH",
        "/api/endpoints/custom-e2e",
        Some(running.token()),
        Some(r#"{"enabled":true}"#),
    )
    .await;
    let create_tmp = http_request(
        running.port(),
        "POST",
        "/api/endpoints",
        Some(running.token()),
        Some(r#"{"id":"custom-del","provider":"custom","hosts":["del.local"],"ports":[443],"protocols":["https"],"adapter":"openai_chat","routes":[{"path":"/v1/chat/completions","methods":["POST"],"protocols":["https"]}],"enabled":true}"#),
    )
    .await;
    assert_eq!(create_tmp.status, 201, "{}", create_tmp.body);
    let del_custom = http_request(
        running.port(),
        "DELETE",
        "/api/endpoints/custom-del",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_custom.status, 200, "{}", del_custom.body);

    // 3. /api/bypass CRUD + overrides persistence
    let add_bp = http_request(
        running.port(),
        "POST",
        "/api/bypass",
        Some(running.token()),
        Some(r#"{"id":"new","scope":"global","host":"internal.corp.local","policy":"bypass","enabled":true}"#),
    )
    .await;
    assert_eq!(add_bp.status, 201, "{}", add_bp.body);
    let bp_id = add_bp.json()["id"].as_str().unwrap().to_string();
    let list_bp = http_request(
        running.port(),
        "GET",
        "/api/bypass",
        Some(running.token()),
        None,
    )
    .await;
    assert!(
        list_bp.json()["global"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h == "internal.corp.local")
    );
    let del_bp = http_request(
        running.port(),
        "DELETE",
        &format!("/api/bypass/{bp_id}"),
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_bp.status, 200, "{}", del_bp.body);

    // 4. /api/ingress & /api/onboarding/*
    let patch_cli_ing = http_request(
        running.port(),
        "PATCH",
        "/api/ingress/cli_wrapper",
        Some(running.token()),
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(patch_cli_ing.status, 200, "{}", patch_cli_ing.body);
    let patch_sys_ing = http_request(
        running.port(),
        "PATCH",
        "/api/ingress/system_proxy",
        Some(running.token()),
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(
        patch_sys_ing.status, 409,
        "system_proxy toggle without takeover must return 409"
    );

    let env_check = http_request(
        running.port(),
        "POST",
        "/api/onboarding/env-check",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(env_check.status, 200, "{}", env_check.body);
    let backup = http_request(
        running.port(),
        "POST",
        "/api/onboarding/backup",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(backup.status, 200, "{}", backup.body);
    assert!(std::path::Path::new(backup.json()["snapshotPath"].as_str().unwrap()).is_file());

    // 5. Live Gateway Routing Group + ModelCatalog remap + live rule hits
    let upstream_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let upstream_port = upstream_listener.local_addr().unwrap().port();
    let seen_upstream = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_clone = std::sync::Arc::clone(&seen_upstream);
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = upstream_listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut target_len: Option<usize> = None;
            loop {
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if target_len.is_none()
                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let hdr_end = pos + 4;
                    let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                    let cl = hdrs
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    target_len = Some(hdr_end + cl);
                }
                if let Some(total) = target_len
                    && raw.len() >= total
                {
                    break;
                }
            }
            seen_clone
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&raw).into_owned());
            let body = r#"{"id":"chatcmpl-1","model":"provider-gpt4o-mapped","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let ob_prov = http_request(
        running.port(),
        "POST",
        "/api/onboarding/provider",
        Some(running.token()),
        Some(&format!(
            r#"{{"provider":{{"id":"mock-group-oa","name":"Mock Group OA","baseUrl":"http://127.0.0.1:{upstream_port}","protocol":"openai_chat","enabled":true,"local":true}},"key":"sk-group-secret"}}"#
        )),
    )
    .await;
    assert_eq!(ob_prov.status, 200, "{}", ob_prov.body);

    let add_cat = http_request(
        running.port(),
        "POST",
        "/api/models/catalog",
        Some(running.token()),
        Some(r#"{"id":"logical-fast","label":"Logical Fast","enabled":true,"providers":["mock-group-oa"],"providerEntries":[{"providerId":"mock-group-oa","providerModelId":"provider-gpt4o-mapped","enabled":true}]}"#),
    )
    .await;
    assert_eq!(add_cat.status, 201, "{}", add_cat.body);

    let add_grp = http_request(
        running.port(),
        "POST",
        "/api/routing/groups",
        Some(running.token()),
        Some(r#"{"id":"grp-live","name":"Live Group","enabled":true,"strategy":"in_order","candidates":[{"id":"c1","providerId":"mock-group-oa","modelId":"logical-fast","priority":10,"weight":1,"enabled":true}]}"#),
    )
    .await;
    assert_eq!(add_grp.status, 201, "{}", add_grp.body);

    let add_rule = http_request(
        running.port(),
        "POST",
        "/api/rules",
        Some(running.token()),
        Some(r#"{"id":"r-live-grp","name":"Live Group Rule","enabled":true,"origin":"custom","order":1,"match":{"endpoint":"custom-e2e"},"action":{"kind":"route","model":"","provider":"group:grp-live"}}"#),
    )
    .await;
    assert_eq!(add_rule.status, 201, "{}", add_rule.body);

    let gw_test = http_request(
        running.port(),
        "POST",
        "/api/gateway/test-request",
        Some(running.token()),
        Some(r#"{"providerId":"mock-group-oa","dryRun":true}"#),
    )
    .await;
    assert_eq!(gw_test.status, 200, "{}", gw_test.body);
    assert_eq!(gw_test.json()["ok"], true);

    // Send real HTTP proxy request via live frontend listener -> group:grp-live -> mock upstream!
    let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", running.ports.frontend))
        .await
        .unwrap();
    let payload = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    let raw_req = format!(
        "POST http://e2e.local/v1/chat/completions HTTP/1.1\r\nHost: e2e.local\r\nAuthorization: Bearer origin-must-not-leak\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    sock.write_all(raw_req.as_bytes()).await.unwrap();
    let mut raw_resp = Vec::new();
    sock.read_to_end(&mut raw_resp).await.unwrap();
    let resp_text = String::from_utf8_lossy(&raw_resp);
    assert!(
        resp_text.starts_with("HTTP/1.1 200"),
        "unexpected proxy response: {resp_text}"
    );
    let captured = seen_upstream.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert!(
        captured[0].contains("provider-gpt4o-mapped"),
        "must rewrite to providerModelId: {}",
        captured[0]
    );
    assert!(
        captured[0].contains("Bearer sk-group-secret"),
        "must inject group provider key: {}",
        captured[0]
    );
    assert!(!captured[0].contains("origin-must-not-leak"));

    // Verify /api/rules now reflects hits24h >= 1 for r-live-grp
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let rules_after = http_request(
        running.port(),
        "GET",
        "/api/rules",
        Some(running.token()),
        None,
    )
    .await;
    let hit_rule = rules_after.json()["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "r-live-grp")
        .unwrap()
        .clone();
    assert!(
        hit_rule["hits24h"].as_u64().unwrap() >= 1,
        "expected hit stats: {hit_rule}"
    );

    // Partial PATCH /api/config preserves omitted ports + https_inspection toggle updates PolicyPlane
    let before_fe = running.runtime.0.config.read().await.ports.frontend;
    let cfg_patch = http_request(
        running.port(),
        "PATCH",
        "/api/config",
        Some(running.token()),
        Some(r#"{"ports":{"upstream":"http://127.0.0.1:19999"}}"#),
    )
    .await;
    assert_eq!(
        cfg_patch.status, 409,
        "port change must return 409 restart_required: {}",
        cfg_patch.body
    );
    assert_eq!(
        running.runtime.0.config.read().await.ports.frontend,
        before_fe
    );

    let set_https_off = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"httpsInspection":false}"#),
    )
    .await;
    assert_eq!(set_https_off.status, 200, "{}", set_https_off.body);
    assert!(!running.runtime.0.plane.https_inspection());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn global_traffic_mode_switches_without_mutating_agent_or_default_rules() {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let running = boot("traffic-modes").await;
    let seen_upstream: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_upstream);
    let origin_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin_port = origin_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&seen_clone);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut target_len: Option<usize> = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if target_len.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        target_len = Some(hdr_end + cl);
                    }
                    if let Some(total) = target_len
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                seen.lock().unwrap().push(text);
                let resp =
                    r#"{"id":"m1","choices":[{"message":{"role":"assistant","content":"ok"}}]}"#;
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                );
                let _ = sock.write_all(http.as_bytes()).await;
            });
        }
    });

    // 注册自定义 Provider 与 80 端口 Endpoint，确保可在 HTTP 上直测 route / keep / bypass
    let add_ep = http_request(
        running.port(),
        "POST",
        "/api/endpoints",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"ep-mode-test","provider":"custom","hosts":["127.0.0.1"],"ports":[{origin_port}],"protocols":["https"],"adapter":"openai_chat","routes":[{{"path":"/v1/chat/completions","methods":["POST"],"protocols":["https"]}}],"enabled":true}}"#
        )),
    )
    .await;
    assert_eq!(add_ep.status, 201, "{}", add_ep.body);

    let add_prov = http_request(
        running.port(),
        "POST",
        "/api/providers",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"prov-mode","name":"ModeTest","baseUrl":"http://127.0.0.1:{origin_port}","protocol":"openai-chat","local":true,"enabled":true}}"#
        )),
    )
    .await;
    assert_eq!(add_prov.status, 201, "{}", add_prov.body);
    let set_key = http_request(
        running.port(),
        "PUT",
        "/api/providers/prov-mode/key",
        Some(running.token()),
        Some(r#"{"key":"sk-mode-secret"}"#),
    )
    .await;
    assert_eq!(set_key.status, 204, "{}", set_key.body);

    // 创建一个独立 Agent 与专属 Agent 路由规则，验证全局模式切换同样约束并保留独立 Agent 规则
    let create_agent = http_request(
        running.port(),
        "POST",
        "/api/applications",
        Some(running.token()),
        Some(r#"{"name":"ModeTestCli","kind":"cli","path":"/usr/local/bin/mode-test-cli"}"#),
    )
    .await;
    assert_eq!(create_agent.status, 201, "{}", create_agent.body);
    let mode_agent_id = create_agent.json()["application"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let patch_agent = http_request(
        running.port(),
        "PATCH",
        &format!("/api/applications/{mode_agent_id}"),
        Some(running.token()),
        Some(r#"{"strategy":{"kind":"route","model":"rewritten-agent-model","provider":"prov-mode"}}"#),
    )
    .await;
    assert_eq!(patch_agent.status, 200, "{}", patch_agent.body);

    // 设置 Default 规则为 route，同时添加一条 custom rule 与 SystemPromptInject middleware
    let patch_def = http_request(
        running.port(),
        "PATCH",
        "/api/rules/default",
        Some(running.token()),
        Some(r#"{"action":{"kind":"route","model":"rewritten-default-model","provider":"prov-mode"}}"#),
    )
    .await;
    assert_eq!(patch_def.status, 200, "{}", patch_def.body);

    let add_custom = http_request(
        running.port(),
        "POST",
        "/api/rules",
        Some(running.token()),
        Some(r#"{"id":"r-mode-custom","name":"ModeCustom","enabled":true,"origin":"custom","match":{"endpoint":"ep-mode-test"},"action":{"kind":"route","model":"rewritten-custom-model","provider":"prov-mode"}}"#),
    )
    .await;
    assert_eq!(add_custom.status, 201, "{}", add_custom.body);

    let add_mw = http_request(
        running.port(),
        "POST",
        "/api/middleware",
        Some(running.token()),
        Some(r#"{"id":"mw-mode-inject","name":"ModeInject","enabled":true,"phase":"request","kind":"system_prompt_inject","order":10,"errorPolicy":"fail_open","timeoutMs":500,"config":{"prompt":"MODE_INJECTED_MARKER","position":"prepend"}}"#),
    )
    .await;
    assert_eq!(add_mw.status, 201, "{}", add_mw.body);

    let send_via_proxy = |fe_port: u16| async move {
        let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", fe_port))
            .await
            .unwrap();
        let payload =
            r#"{"model":"orig-client-model","messages":[{"role":"user","content":"hello"}]}"#;
        let raw_req = format!(
            "POST http://127.0.0.1:{origin_port}/v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nAuthorization: Bearer client-origin-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        sock.write_all(raw_req.as_bytes()).await.unwrap();
        let mut raw_resp = Vec::new();
        sock.read_to_end(&mut raw_resp).await.unwrap();
        String::from_utf8_lossy(&raw_resp).to_string()
    };

    // 1) NormalRouting：应命中 custom rule 改写模型、注入 provider key，且注入 middleware marker
    let r1 = send_via_proxy(running.ports.frontend).await;
    assert!(r1.starts_with("HTTP/1.1 200"), "{r1}");
    {
        let cap = seen_upstream.lock().unwrap();
        assert_eq!(cap.len(), 1);
        assert!(cap[0].contains("rewritten-custom-model"), "{}", cap[0]);
        assert!(cap[0].contains("sk-mode-secret"), "{}", cap[0]);
        assert!(cap[0].contains("MODE_INJECTED_MARKER"), "{}", cap[0]);
    }

    // 2) LlmPassthrough：停止路由改写与能力增强，保持兼容代理转发
    let set_pt = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"trafficMode":"llm_passthrough"}"#),
    )
    .await;
    assert_eq!(set_pt.status, 200, "{}", set_pt.body);
    assert_eq!(set_pt.json()["trafficMode"], "llm_passthrough");

    let dry_agent_pt = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(r#"{"appStableKey":"exec:/usr/local/bin/mode-test-cli","host":"api.openai.com","port":443,"path":"/v1/chat/completions","method":"POST","ingressMode":"system_proxy"}"#),
    )
    .await;
    assert_eq!(dry_agent_pt.status, 200, "{}", dry_agent_pt.body);
    assert_eq!(
        dry_agent_pt.json()["decision"],
        "keep",
        "{}",
        dry_agent_pt.body
    );
    assert_eq!(
        dry_agent_pt.json()["reason"],
        "global_llm_passthrough",
        "{}",
        dry_agent_pt.body
    );

    let r2 = send_via_proxy(running.ports.frontend).await;
    assert!(r2.starts_with("HTTP/1.1 200"), "{r2}");
    {
        let cap = seen_upstream.lock().unwrap();
        assert_eq!(cap.len(), 2);
        assert!(
            cap[1].contains("orig-client-model"),
            "must keep original model: {}",
            cap[1]
        );
        assert!(
            cap[1].contains("client-origin-token"),
            "must keep original auth: {}",
            cap[1]
        );
        assert!(!cap[1].contains("rewritten-custom-model"));
        assert!(!cap[1].contains("MODE_INJECTED_MARKER"));
    }

    // 3) FullBypass：完全绕过 MITM/内容处理（pre-TLS 与 request 皆 bypass）
    let set_fb = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"trafficMode":"full_bypass"}"#),
    )
    .await;
    assert_eq!(set_fb.status, 200, "{}", set_fb.body);
    let dry_fb = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(&format!(
            r#"{{"host":"127.0.0.1","port":{origin_port},"path":"/v1/chat/completions","method":"POST","ingressMode":"system_proxy"}}"#
        )),
    )
    .await;
    assert_eq!(dry_fb.status, 200, "{}", dry_fb.body);
    assert_eq!(
        dry_fb.json()["phases"]["pre_tls"]["decision"],
        "bypass",
        "{}",
        dry_fb.body
    );
    assert_eq!(dry_fb.json()["decision"], "bypass", "{}", dry_fb.body);

    let r3 = send_via_proxy(running.ports.frontend).await;
    assert!(r3.starts_with("HTTP/1.1 200"), "{r3}");
    {
        let cap = seen_upstream.lock().unwrap();
        assert_eq!(cap.len(), 3);
        assert!(cap[2].contains("orig-client-model"), "{}", cap[2]);
        assert!(!cap[2].contains("MODE_INJECTED_MARKER"));
    }

    // 4) 切回 NormalRouting：所有持久化规则（default + custom）完整恢复！
    let set_norm = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"trafficMode":"normal_routing"}"#),
    )
    .await;
    assert_eq!(set_norm.status, 200, "{}", set_norm.body);

    let rules_after = http_request(
        running.port(),
        "GET",
        "/api/rules",
        Some(running.token()),
        None,
    )
    .await
    .json();
    let def_rule = rules_after["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["origin"] == "default")
        .unwrap();
    assert_eq!(def_rule["action"]["kind"], "route");
    assert_eq!(def_rule["action"]["model"], "rewritten-default-model");
    let agent_rule = rules_after["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["origin"] == "agent" && r["match"]["app"] == "exec:/usr/local/bin/mode-test-cli"
        })
        .unwrap();
    assert_eq!(agent_rule["action"]["kind"], "route");
    assert_eq!(agent_rule["action"]["model"], "rewritten-agent-model");

    let dry_agent_norm = http_request(
        running.port(),
        "POST",
        "/api/rules/dry-run",
        Some(running.token()),
        Some(r#"{"appStableKey":"exec:/usr/local/bin/mode-test-cli","host":"api.openai.com","port":443,"path":"/v1/chat/completions","method":"POST","ingressMode":"system_proxy"}"#),
    )
    .await;
    assert_eq!(dry_agent_norm.status, 200, "{}", dry_agent_norm.body);
    assert_eq!(
        dry_agent_norm.json()["decision"],
        "route",
        "{}",
        dry_agent_norm.body
    );
    assert_eq!(
        dry_agent_norm.json()["actualModel"],
        "rewritten-agent-model",
        "{}",
        dry_agent_norm.body
    );

    let r4 = send_via_proxy(running.ports.frontend).await;
    assert!(r4.starts_with("HTTP/1.1 200"), "{r4}");
    {
        let cap = seen_upstream.lock().unwrap();
        assert_eq!(cap.len(), 4);
        assert!(cap[3].contains("rewritten-custom-model"), "{}", cap[3]);
        assert!(cap[3].contains("MODE_INJECTED_MARKER"), "{}", cap[3]);
    }

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn web_agent_templates_observed_sites_inspect_path_and_routing_work_end_to_end() {
    let running = boot("web-agent-e2e").await;

    // 1. 列出内置模板（包含 10 个内置 Web AI 网站模板）
    let tpls = http_request(
        running.port(),
        "GET",
        "/api/agents/templates",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(tpls.status, 200, "{}", tpls.body);
    let tpl_arr = tpls.json()["templates"].as_array().unwrap().clone();
    let web_tpls: Vec<_> = tpl_arr.iter().filter(|t| t["kind"] == "web").collect();
    assert_eq!(web_tpls.len(), 10);
    assert!(web_tpls.iter().any(|t| t["id"] == "deepseek-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "doubao-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "chatgpt-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "claude-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "gemini-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "kimi-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "qwen-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "yuanbao-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "perplexity-web"));
    assert!(web_tpls.iter().any(|t| t["id"] == "grok-web"));

    // 2. 通过模板创建 DeepSeek Web Agent：默认 mitmAuthorized=false，capabilityPolicy=inherit，不自动启用 MITM
    let create_ds = http_request(
        running.port(),
        "POST",
        "/api/applications",
        Some(running.token()),
        Some(r#"{"name":"DeepSeek Web","kind":"web","templateId":"deepseek-web","siteUrl":"https://chat.deepseek.com"}"#),
    )
    .await;
    assert_eq!(create_ds.status, 201, "{}", create_ds.body);
    let ds_app = create_ds.json()["application"].clone();
    let ds_id = ds_app["id"].as_str().unwrap().to_string();
    assert_eq!(ds_app["kind"], "web");
    assert_eq!(ds_app["stableKey"], "web:chat.deepseek.com");
    assert_eq!(ds_app["mitmAuthorized"], false);
    assert_eq!(ds_app["capabilityPolicy"], "inherit");
    assert_eq!(ds_app["installState"], "web");

    // 重复添加同一网站 URL 自动去重，不创建第二个 Agent
    let create_ds_dup = http_request(
        running.port(),
        "POST",
        "/api/applications",
        Some(running.token()),
        Some(r#"{"name":"DeepSeek Other Tab","kind":"web","path":"https://chat.deepseek.com/a/chat/s/99"}"#),
    )
    .await;
    assert_eq!(create_ds_dup.status, 201, "{}", create_ds_dup.body);
    assert_eq!(create_ds_dup.json()["application"]["id"], ds_id);

    // 3. 更新策略 & capabilityPolicy，验证独立规则与 /api/rules/dry-run 生效
    let patch_ds = http_request(
        running.port(),
        "PATCH",
        &format!("/api/applications/{ds_id}"),
        Some(running.token()),
        Some(r#"{"capabilityPolicy":"enabled","strategy":{"kind":"keep"}}"#),
    )
    .await;
    assert_eq!(patch_ds.status, 200, "{}", patch_ds.body);
    assert_eq!(
        patch_ds.json()["application"]["capabilityPolicy"],
        "enabled"
    );
    assert_eq!(patch_ds.json()["application"]["strategyOverride"], "keep");

    // Web Agent 统一禁止指定改写模型
    let patch_route_ds = http_request(
        running.port(),
        "PATCH",
        &format!("/api/applications/{ds_id}"),
        Some(running.token()),
        Some(r#"{"strategy":{"kind":"route","model":"gpt-4o","provider":"openai"}}"#),
    )
    .await;
    assert_eq!(patch_route_ds.status, 400, "{}", patch_route_ds.body);

    // 4. 校验 /api/agents/inspect-path 与 /api/agents/observed-sites 可正常响应
    let inspect_missing = http_request(
        running.port(),
        "POST",
        "/api/agents/inspect-path",
        Some(running.token()),
        Some(r#"{"path":"/tmp/definitely-missing-agent-bin"}"#),
    )
    .await;
    assert_eq!(inspect_missing.status, 200, "{}", inspect_missing.body);
    assert_eq!(inspect_missing.json()["exists"], false);

    let inspect_sh = http_request(
        running.port(),
        "POST",
        "/api/agents/inspect-path",
        Some(running.token()),
        Some(r#"{"path":"/bin/sh"}"#),
    )
    .await;
    assert_eq!(inspect_sh.status, 200, "{}", inspect_sh.body);
    assert_eq!(inspect_sh.json()["exists"], true);
    assert_eq!(inspect_sh.json()["kind"], "cli");

    let observed = http_request(
        running.port(),
        "GET",
        "/api/agents/observed-sites",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(observed.status, 200, "{}", observed.body);
    assert!(observed.json()["sites"].as_array().unwrap().is_empty());

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn mcp_server_and_streamable_http_client_end_to_end_with_revocation() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Start local loopback Streamable HTTP mock MCP server (returning SSE on tools/call)
    let mock_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let mock_port = mock_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = mock_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut target_len: Option<usize> = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if target_len.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        target_len = Some(hdr_end + cl);
                    }
                    if let Some(total) = target_len
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw);
                let body_part = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                if text.starts_with("DELETE ") {
                    let resp =
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    return;
                }
                let req: serde_json::Value =
                    serde_json::from_str(body_part).unwrap_or(serde_json::json!({}));
                let method = req["method"].as_str().unwrap_or("");
                let id = req["id"].clone();
                let http = match method {
                    "initialize" => {
                        let b = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2024-11-05",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock-http-mcp", "version": "1.0" }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: remote-sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            b.len(),
                            b
                        )
                    }
                    "notifications/initialized" => {
                        "HTTP/1.1 202 Accepted\r\nMcp-Session-Id: remote-sess-1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    }
                    "tools/list" => {
                        let b = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "remote_ping",
                                    "description": "Ping remote HTTP MCP",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "msg": { "type": "string" } },
                                        "required": ["msg"]
                                    }
                                }]
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: remote-sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            b.len(),
                            b
                        )
                    }
                    "tools/call" => {
                        let msg = req["params"]["arguments"]["msg"].as_str().unwrap_or("");
                        let rpc = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "pong": msg }
                        })
                        .to_string();
                        let sse = format!("event: message\ndata: {rpc}\n\n");
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: remote-sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse.len(),
                            sse
                        )
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = sock.write_all(http.as_bytes()).await;
            });
        }
    });

    let running = boot("mcp-http-e2e").await;

    // 1. Snippets endpoint returns read-only snippets without modifying external files
    let snippets = http_request(
        running.port(),
        "GET",
        "/api/mcp/client-snippets",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(snippets.status, 200, "{}", snippets.body);
    assert_eq!(snippets.json()["readOnlyExternalConfigs"], true);

    // 2. Register Streamable HTTP MCP in QioQio own config & connect real MCP Client
    let mcp_cfg = serde_json::json!({
        "id": "http-mock",
        "name": "http_mock",
        "transport": "streamable_http",
        "commandOrUrl": format!("http://127.0.0.1:{mock_port}/mcp"),
        "args": [],
        "envKeys": [],
        "targetAgents": [],
        "enabled": true
    })
    .to_string();
    let add_mcp = http_request(
        running.port(),
        "POST",
        "/api/plugins/external-mcp",
        Some(running.token()),
        Some(&mcp_cfg),
    )
    .await;
    assert_eq!(add_mcp.status, 201, "{}", add_mcp.body);

    let connected = running
        .runtime
        .0
        .mcp_client
        .connect("http-mock")
        .await
        .unwrap();
    assert_eq!(connected.connection_status, "connected");
    assert_eq!(connected.declared_tools.len(), 1);

    // 3. Initialize MCP HTTP session bound to claude-code, open SSE stream, and test Ask enforcement
    let init_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "initialize"
    })
    .to_string();
    let init_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/mcp",
        Some(running.token()),
        Some(&init_body),
        &[("X-QioQio-Agent-Id", "claude-code")],
    )
    .await;
    assert_eq!(init_res.status, 200, "{}", init_res.body);
    let sid = init_res
        .header("Mcp-Session-Id")
        .expect("Mcp-Session-Id returned from initialize")
        .to_string();

    // Verify GET /api/mcp SSE connects cleanly and receives list_changed when capability toggles
    let mut sse_sock = tokio::net::TcpStream::connect(("127.0.0.1", running.port()))
        .await
        .unwrap();
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let sse_req = format!(
            "GET /api/mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nMcp-Session-Id: {sid}\r\n\r\n",
            running.port(),
            running.token()
        );
        sse_sock.write_all(sse_req.as_bytes()).await.unwrap();
        let mut hdr_buf = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(2), sse_sock.read(&mut hdr_buf))
            .await
            .unwrap()
            .unwrap();
        let hdr_text = String::from_utf8_lossy(&hdr_buf[..n]);
        assert!(hdr_text.contains("200 OK"), "{hdr_text}");
    }

    // Spoofing agent header on initialized session is strictly forbidden
    let spoof_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/mcp",
        Some(running.token()),
        Some(r#"{"jsonrpc":"2.0","id":101,"method":"ping"}"#),
        &[
            ("Mcp-Session-Id", sid.as_str()),
            ("X-QioQio-Agent-Id", "codex"),
        ],
    )
    .await;
    assert_eq!(spoof_res.status, 403, "{}", spoof_res.body);

    // Under default strict Ask policy, calling remote_ping fails closed offline
    let call_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "remote_ping",
            "arguments": { "msg": "hello-stage12" }
        }
    })
    .to_string();
    let offline_call = http_request_with_headers(
        running.port(),
        "POST",
        "/api/mcp",
        Some(running.token()),
        Some(&call_body),
        &[("Mcp-Session-Id", sid.as_str())],
    )
    .await;
    assert_eq!(offline_call.status, 200, "{}", offline_call.body);
    assert_eq!(offline_call.json()["result"]["isError"], true);
    assert!(
        offline_call.json()["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("approval_required")
    );

    // Explicitly allow http-mock MCP policy -> real call succeeds
    running
        .runtime
        .0
        .capabilities
        .set_policy_decision("mcp", "http-mock", "allow", 50_000)
        .unwrap();

    let call_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/mcp",
        Some(running.token()),
        Some(&call_body),
        &[("Mcp-Session-Id", sid.as_str())],
    )
    .await;
    assert_eq!(call_res.status, 200, "{}", call_res.body);
    let call_json = call_res.json();
    assert_eq!(call_json["result"]["isError"], false, "{}", call_res.body);
    assert_eq!(
        call_json["result"]["structuredContent"]["pong"],
        "hello-stage12"
    );

    // 4. Disable server -> sync cascades disconnect, emits SSE list_changed & next /api/mcp call fails
    let (_gov, outcome) = running
        .runtime
        .0
        .capabilities
        .set_item_enabled("mcp_server", "http-mock", false, 99_000)
        .unwrap();
    running
        .runtime
        .0
        .capability_sync
        .on_capability_outcome(&outcome)
        .await;
    // Publish capabilities.updated event (HTTP toggle handler publishes it) and verify SSE receives list_changed
    running.runtime.0.bus.publish(
        "capabilities.updated",
        qioqio_contract::RuntimeEventSource::Control,
        qioqio_contract::RuntimeEventScope::System,
        serde_json::json!({ "action": "toggle_item", "capabilityRevision": outcome.snapshot.capability_revision }),
    );
    {
        use tokio::io::AsyncReadExt;
        let mut sse_chunk = [0u8; 2048];
        let mut collected = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !collected.contains("notifications/tools/list_changed")
            && tokio::time::Instant::now() < deadline
        {
            if let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(500), sse_sock.read(&mut sse_chunk))
                    .await
                && n > 0
            {
                collected.push_str(&String::from_utf8_lossy(&sse_chunk[..n]));
            }
        }
        assert!(
            collected.contains("notifications/tools/list_changed"),
            "SSE did not deliver list_changed: {collected}"
        );
    }

    let blocked_call = http_request_with_headers(
        running.port(),
        "POST",
        "/api/mcp",
        Some(running.token()),
        Some(&call_body),
        &[("Mcp-Session-Id", sid.as_str())],
    )
    .await;
    assert_eq!(blocked_call.status, 200);
    assert_eq!(blocked_call.json()["result"]["isError"], true);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn gateway_capability_tool_loop_executes_real_tools_and_respects_traffic_mode() {
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let seen_upstream: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_upstream);
    let origin_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin_port = origin_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else {
                break;
            };
            let seen = Arc::clone(&seen_clone);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut target_len: Option<usize> = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if target_len.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        target_len = Some(hdr_end + cl);
                    }
                    if let Some(total) = target_len
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                let turn_idx = {
                    let mut g = seen.lock().unwrap();
                    g.push(text.clone());
                    g.len()
                };
                let resp_json = if turn_idx == 1 {
                    assert!(text.contains("qioqio.tool.v1"), "missing preamble: {text}");
                    serde_json::json!({
                        "id": "chatcmpl-1",
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Checking status... <<<QIOQIO_TOOL_CALL>>>{\"protocol\":\"qioqio.tool.v1\",\"id\":\"c1\",\"name\":\"qioqio.runtime.status\",\"arguments\":{}}<<<END_QIOQIO_TOOL_CALL>>>"
                            }
                        }]
                    })
                    .to_string()
                } else if turn_idx == 2 {
                    assert!(
                        text.contains("QIOQIO_TOOL_RESULT"),
                        "missing tool result: {text}"
                    );
                    assert!(
                        text.contains("callableToolCount"),
                        "missing real runtime status output: {text}"
                    );
                    serde_json::json!({
                        "id": "chatcmpl-2",
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Gateway tool loop completed cleanly."
                            }
                        }]
                    })
                    .to_string()
                } else {
                    // Turn 3 is under LlmPassthrough -> must NOT have preamble!
                    assert!(
                        !text.contains("qioqio.tool.v1"),
                        "passthrough leaked preamble: {text}"
                    );
                    serde_json::json!({
                        "id": "chatcmpl-3",
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Passthrough response ok."
                            }
                        }]
                    })
                    .to_string()
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = sock.write_all(http.as_bytes()).await;
            });
        }
    });

    let running = boot("cap-loop-e2e").await;

    // Allow global operational tools so Gateway tool loop executes qioqio.runtime.status without approval hang
    let mut gov = running.runtime.0.capabilities.snapshot().governance;
    gov.policies.global.default_tool_policy = "allow".into();
    running
        .runtime
        .0
        .capabilities
        .update_governance(gov, None)
        .unwrap();

    let add_ep = http_request(
        running.port(),
        "POST",
        "/api/endpoints",
        Some(running.token()),
        Some(&format!(
            r#"{{"id":"ep-cap-loop","provider":"custom","hosts":["127.0.0.1"],"ports":[{origin_port}],"protocols":["https"],"adapter":"openai_chat","routes":[{{"path":"/v1/chat/completions","methods":["POST"],"protocols":["https"]}}],"enabled":true}}"#
        )),
    )
    .await;
    assert_eq!(add_ep.status, 201, "{}", add_ep.body);

    let send_chat = |fe_port: u16| async move {
        let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", fe_port))
            .await
            .unwrap();
        let payload =
            r#"{"model":"gpt-test","messages":[{"role":"user","content":"Check QioQio status"}]}"#;
        let raw_req = format!(
            "POST http://127.0.0.1:{origin_port}/v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nX-QioQio-Capability-Enhance: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        sock.write_all(raw_req.as_bytes()).await.unwrap();
        let mut raw_resp = Vec::new();
        sock.read_to_end(&mut raw_resp).await.unwrap();
        String::from_utf8_lossy(&raw_resp).to_string()
    };

    // NormalRouting: Turn 1 (preamble + tool call) -> real ToolRuntime execution -> Turn 2 clean text!
    let r1 = send_chat(running.ports.frontend).await;
    assert!(r1.starts_with("HTTP/1.1 200"), "{r1}");
    assert!(r1.contains("Gateway tool loop completed cleanly."), "{r1}");
    assert!(!r1.contains("QIOQIO_TOOL_CALL"), "{r1}");
    assert_eq!(seen_upstream.lock().unwrap().len(), 2);

    // Verify real execution was recorded in ToolRuntime
    let recent = running.runtime.0.tool_runtime.recent_executions(10);
    assert!(
        recent
            .iter()
            .any(|e| e.tool_name == "qioqio.runtime.status" && e.ok)
    );

    // Switch GlobalTrafficMode -> LlmPassthrough: must skip enhancement completely
    let set_pt = http_request(
        running.port(),
        "PATCH",
        "/api/settings",
        Some(running.token()),
        Some(r#"{"trafficMode":"llm_passthrough"}"#),
    )
    .await;
    assert_eq!(set_pt.status, 200, "{}", set_pt.body);

    let r2 = send_chat(running.ports.frontend).await;
    assert!(r2.contains("Passthrough response ok."), "{r2}");
    assert_eq!(seen_upstream.lock().unwrap().len(), 3);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn stage12_capability_runtime_control_api_e2e() {
    let running = boot("cap-runtime-ctrl").await;
    let tok = Some(running.token());

    // 1. Initial snapshot + 409 Conflict on stale expectedRevision
    let snap_resp = http_request(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        tok,
        None,
    )
    .await;
    assert_eq!(snap_resp.status, 200, "{}", snap_resp.body);
    let snap_json: serde_json::Value = serde_json::from_str(&snap_resp.body).unwrap();
    let gov = snap_json["governance"].clone();
    let conflict_payload = serde_json::json!({
        "governance": gov,
        "expectedRevision": 999_999u64
    })
    .to_string();
    let conflict_resp = http_request(
        running.port(),
        "PUT",
        "/api/capabilities/governance",
        tok,
        Some(&conflict_payload),
    )
    .await;
    assert_eq!(conflict_resp.status, 409, "{}", conflict_resp.body);

    // 2. QioQio Skill CRUD isolated under temp <home>/skills + search/describe/load/toggle/delete
    let create_skill_body = serde_json::json!({
        "slug": "stage12-live-skill",
        "name": "Stage 12 Live Skill",
        "description": "Stage 12 real skill runtime test",
        "version": "1.2.3",
        "body": "# Stage 12 Live Skill\n\nFollow the verified guide carefully.",
        "references": {
            "references/guide.md": "Guide Line 42"
        }
    })
    .to_string();
    let create_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/qioqio",
        tok,
        Some(&create_skill_body),
    )
    .await;
    assert_eq!(create_resp.status, 200, "{}", create_resp.body);
    let create_json: serde_json::Value = serde_json::from_str(&create_resp.body).unwrap();
    let skill_path = create_json["path"].as_str().unwrap();
    let canon_home = std::fs::canonicalize(running.runtime.0.paths.home())
        .unwrap()
        .display()
        .to_string();
    assert!(
        skill_path.starts_with(&canon_home),
        "skill must be isolated inside daemon home ({canon_home}), got {skill_path}"
    );

    let search_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/search",
        tok,
        Some(r#"{"query":"Stage 12 Live","limit":10,"callableOnly":true}"#),
    )
    .await;
    assert_eq!(search_resp.status, 200, "{}", search_resp.body);
    let search_json: serde_json::Value = serde_json::from_str(&search_resp.body).unwrap();
    let skill_id = search_json["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "Stage 12 Live Skill")
        .expect("created skill should be searchable")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let describe_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/describe",
        tok,
        Some(&serde_json::json!({ "skillId": skill_id }).to_string()),
    )
    .await;
    assert_eq!(describe_resp.status, 200, "{}", describe_resp.body);
    let describe_json: serde_json::Value = serde_json::from_str(&describe_resp.body).unwrap();
    assert_eq!(describe_json["skill"]["scriptsExecutable"], false);
    assert!(
        describe_json["skill"]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "references/guide.md")
    );

    let load_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/load",
        tok,
        Some(
            &serde_json::json!({
                "skillId": skill_id,
                "referencePath": "references/guide.md"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(load_resp.status, 200, "{}", load_resp.body);
    let load_json: serde_json::Value = serde_json::from_str(&load_resp.body).unwrap();
    assert_eq!(load_json["loaded"]["scriptsExecutable"], false);
    assert!(
        load_json["loaded"]["referenceContent"]
            .as_str()
            .unwrap()
            .contains("Guide Line 42")
    );

    let traversal_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/load",
        tok,
        Some(
            &serde_json::json!({
                "skillId": skill_id,
                "referencePath": "../escape.txt"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(traversal_resp.status, 400, "{}", traversal_resp.body);

    // Disable skill -> live load immediately blocked (403) + deltas recorded
    let toggle_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/toggle",
        tok,
        Some(
            &serde_json::json!({
                "kind": "skill",
                "id": skill_id,
                "enabled": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(toggle_resp.status, 200, "{}", toggle_resp.body);

    let blocked_load_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/skills/load",
        tok,
        Some(&serde_json::json!({ "skillId": skill_id }).to_string()),
    )
    .await;
    assert_eq!(blocked_load_resp.status, 403, "{}", blocked_load_resp.body);

    let deltas_resp = http_request(
        running.port(),
        "GET",
        "/api/capabilities/deltas?since=0",
        tok,
        None,
    )
    .await;
    assert_eq!(deltas_resp.status, 200, "{}", deltas_resp.body);
    let deltas_json: serde_json::Value = serde_json::from_str(&deltas_resp.body).unwrap();
    assert!(deltas_json["capabilityRevision"].as_u64().unwrap() > 0);
    assert!(!deltas_json["deltas"].as_array().unwrap().is_empty());

    let delete_resp = http_request(
        running.port(),
        "DELETE",
        "/api/capabilities/skills/qioqio/stage12-live-skill",
        tok,
        None,
    )
    .await;
    assert_eq!(delete_resp.status, 200, "{}", delete_resp.body);

    // 3. Tool search/schema/execute/executions
    let tool_search = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/search",
        tok,
        Some(r#"{"query":"runtime.status","callableOnly":true}"#),
    )
    .await;
    assert_eq!(tool_search.status, 200, "{}", tool_search.body);
    assert!(tool_search.body.contains("qioqio.runtime.status"));

    let tool_schema = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/schema",
        tok,
        Some(r#"{"toolId":"qioqio.runtime.status"}"#),
    )
    .await;
    assert_eq!(tool_schema.status, 200, "{}", tool_schema.body);

    // 3a. Under default Auto policy, read-only discovery/status tools execute immediately; explicit Ask tool fails closed offline
    let list_exec_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/execute",
        tok,
        Some(&serde_json::json!({ "toolId": "qioqio.capabilities.list", "args": {} }).to_string()),
    )
    .await;
    assert_eq!(list_exec_resp.status, 200, "{}", list_exec_resp.body);
    let list_exec_json: serde_json::Value = serde_json::from_str(&list_exec_resp.body).unwrap();
    assert_eq!(
        list_exec_json["result"]["ok"], true,
        "{}",
        list_exec_resp.body
    );
    assert_eq!(list_exec_json["result"]["status"], "completed");

    let status_auto_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/execute",
        tok,
        Some(&serde_json::json!({ "toolId": "qioqio.runtime.status", "args": {} }).to_string()),
    )
    .await;
    assert_eq!(status_auto_resp.status, 200, "{}", status_auto_resp.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&status_auto_resp.body).unwrap()["result"]["ok"],
        true
    );

    running
        .runtime
        .0
        .capabilities
        .set_policy_decision("tool", "tool-native-runtime-status", "ask", 50_000)
        .unwrap();

    let ask_offline_resp = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/execute",
        tok,
        Some(&serde_json::json!({ "toolId": "qioqio.runtime.status", "args": {} }).to_string()),
    )
    .await;
    assert_eq!(ask_offline_resp.status, 200, "{}", ask_offline_resp.body);
    let ask_offline_json: serde_json::Value = serde_json::from_str(&ask_offline_resp.body).unwrap();
    assert_eq!(ask_offline_json["result"]["ok"], false);
    assert_eq!(ask_offline_json["result"]["status"], "blocked");
    assert!(
        ask_offline_json["result"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("approval_required"),
        "{}",
        ask_offline_resp.body
    );

    // 3b. Interactive Ask Approval HTTP E2E: waitForApproval -> GET approvals -> POST decide(allow_once) -> completed
    let wait_port = running.port();
    let wait_tok = running.token().to_string();
    let exec_task = tokio::spawn(async move {
        http_request(
            wait_port,
            "POST",
            "/api/capabilities/tools/execute",
            Some(&wait_tok),
            Some(
                &serde_json::json!({
                    "toolId": "qioqio.runtime.status",
                    "args": {},
                    "waitForApproval": true
                })
                .to_string(),
            ),
        )
        .await
    });
    let approval_id = loop {
        let pending_resp = http_request(
            running.port(),
            "GET",
            "/api/capabilities/approvals",
            tok,
            None,
        )
        .await;
        assert_eq!(pending_resp.status, 200, "{}", pending_resp.body);
        let pj: serde_json::Value = serde_json::from_str(&pending_resp.body).unwrap();
        if let Some(first_id) = pj["pending"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v["approvalId"].as_str())
        {
            break first_id.to_string();
        }
        tokio::task::yield_now().await;
    };
    let decide_ok = http_request(
        running.port(),
        "POST",
        &format!("/api/capabilities/approvals/{approval_id}/decide"),
        tok,
        Some(r#"{"decision":"allow_once"}"#),
    )
    .await;
    assert_eq!(decide_ok.status, 200, "{}", decide_ok.body);
    let exec_done = exec_task.await.unwrap();
    assert_eq!(exec_done.status, 200, "{}", exec_done.body);
    let exec_json: serde_json::Value = serde_json::from_str(&exec_done.body).unwrap();
    assert_eq!(exec_json["result"]["ok"], true, "{}", exec_done.body);
    assert_eq!(exec_json["result"]["status"], "completed");

    // 3c. Deny decision cancels/blocks execution cleanly
    let wait_port2 = running.port();
    let wait_tok2 = running.token().to_string();
    let exec_task2 = tokio::spawn(async move {
        http_request(
            wait_port2,
            "POST",
            "/api/capabilities/tools/execute",
            Some(&wait_tok2),
            Some(
                &serde_json::json!({
                    "toolId": "qioqio.runtime.status",
                    "args": {},
                    "waitForApproval": true
                })
                .to_string(),
            ),
        )
        .await
    });
    let approval_id2 = loop {
        let pending_resp = http_request(
            running.port(),
            "GET",
            "/api/capabilities/approvals",
            tok,
            None,
        )
        .await;
        let pj: serde_json::Value = serde_json::from_str(&pending_resp.body).unwrap();
        if let Some(first_id) = pj["pending"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v["approvalId"].as_str())
        {
            break first_id.to_string();
        }
        tokio::task::yield_now().await;
    };
    let decide_deny = http_request(
        running.port(),
        "POST",
        &format!("/api/capabilities/approvals/{approval_id2}/decide"),
        tok,
        Some(r#"{"decision":"deny_once"}"#),
    )
    .await;
    assert_eq!(decide_deny.status, 200, "{}", decide_deny.body);
    let exec_denied = exec_task2.await.unwrap();
    assert_eq!(exec_denied.status, 200, "{}", exec_denied.body);
    let exec_denied_json: serde_json::Value = serde_json::from_str(&exec_denied.body).unwrap();
    assert_eq!(exec_denied_json["result"]["ok"], false);
    assert_eq!(exec_denied_json["result"]["status"], "blocked");

    let exec_list_resp = http_request(
        running.port(),
        "GET",
        "/api/capabilities/tools/executions?limit=20",
        tok,
        None,
    )
    .await;
    assert_eq!(exec_list_resp.status, 200, "{}", exec_list_resp.body);
    let exec_list_json: serde_json::Value = serde_json::from_str(&exec_list_resp.body).unwrap();
    let recent = exec_list_json["recent"].as_array().unwrap();
    assert!(
        recent
            .iter()
            .any(|r| r["toolName"] == "qioqio.runtime.status" && r["ok"] == true)
    );
    assert!(
        recent
            .iter()
            .any(|r| r["toolName"] == "qioqio.capabilities.list" && r["ok"] == true)
    );

    // 4. MCP secrets isolation (0600 file + summary redacts values)
    let put_secrets = http_request(
        running.port(),
        "PUT",
        "/api/capabilities/mcp/test-mcp-1/secrets",
        tok,
        Some(r#"{"env":{"MY_SECRET":"super-secret-value-123"},"headers":{"Authorization":"Bearer top-secret"}}"#),
    )
    .await;
    assert_eq!(put_secrets.status, 200, "{}", put_secrets.body);
    assert!(!put_secrets.body.contains("super-secret-value-123"));
    assert!(!put_secrets.body.contains("top-secret"));

    let get_secrets = http_request(
        running.port(),
        "GET",
        "/api/capabilities/mcp/test-mcp-1/secrets",
        tok,
        None,
    )
    .await;
    assert_eq!(get_secrets.status, 200, "{}", get_secrets.body);
    assert!(!get_secrets.body.contains("super-secret-value-123"));
    assert!(!get_secrets.body.contains("top-secret"));
    let sec_json: serde_json::Value = serde_json::from_str(&get_secrets.body).unwrap();
    assert_eq!(
        sec_json["summary"]["envKeys"],
        serde_json::json!(["MY_SECRET"])
    );
    assert_eq!(
        sec_json["summary"]["headerKeys"],
        serde_json::json!(["Authorization"])
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(running.runtime.0.paths.mcp_secrets_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 4. Session cancel endpoint cancels pending approval on that session cleanly
    let cancel_port = running.port();
    let cancel_tok = running.token().to_string();
    let cancel_task = tokio::spawn(async move {
        http_request(
            cancel_port,
            "POST",
            "/api/capabilities/tools/execute",
            Some(&cancel_tok),
            Some(
                &serde_json::json!({
                    "toolId": "qioqio.runtime.status",
                    "args": {},
                    "sessionId": "ext:chat.deepseek.com:99",
                    "waitForApproval": true
                })
                .to_string(),
            ),
        )
        .await
    });
    loop {
        let pending_resp = http_request(
            running.port(),
            "GET",
            "/api/capabilities/approvals",
            tok,
            None,
        )
        .await;
        let pj: serde_json::Value = serde_json::from_str(&pending_resp.body).unwrap();
        if pj["pending"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|p| p["sessionId"] == "ext:chat.deepseek.com:99"))
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    let session_cancel_res = http_request(
        running.port(),
        "POST",
        "/api/capabilities/sessions/cancel",
        tok,
        Some(r#"{"sessionId":"ext:chat.deepseek.com:99","reason":"stopped_by_user"}"#),
    )
    .await;
    assert_eq!(session_cancel_res.status, 200, "{}", session_cancel_res.body);
    assert!(session_cancel_res.json()["cancelled"].as_u64().unwrap_or(0) >= 1);
    let cancelled_exec = cancel_task.await.unwrap();
    let cancelled_json: serde_json::Value = serde_json::from_str(&cancelled_exec.body).unwrap();
    assert_eq!(cancelled_json["result"]["cancelled"], true);

    // 5. Session workspace API sets per-session default directory cleanly
    let session_ws_dir = running.home.join("session-ws");
    std::fs::create_dir_all(&session_ws_dir).unwrap();
    std::fs::write(session_ws_dir.join("marker.txt"), "ok").unwrap();
    let set_ws = http_request(
        running.port(),
        "POST",
        "/api/capabilities/sessions/workspace",
        tok,
        Some(
            &serde_json::json!({
                "sessionId": "ext:chat.deepseek.com:99",
                "path": session_ws_dir.to_string_lossy(),
                "persist": true,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(set_ws.status, 200, "{}", set_ws.body);
    let list_ws = http_request(
        running.port(),
        "POST",
        "/api/capabilities/tools/execute",
        tok,
        Some(
            &serde_json::json!({
                "toolId": "qioqio.fs.list_dir",
                "args": {},
                "sessionId": "ext:chat.deepseek.com:99"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(list_ws.status, 200, "{}", list_ws.body);
    let list_ws_json: serde_json::Value = serde_json::from_str(&list_ws.body).unwrap();
    assert_eq!(list_ws_json["result"]["ok"], true, "{}", list_ws.body);
    assert!(
        list_ws_json["result"]["output"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "marker.txt"),
        "{}",
        list_ws.body
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn concurrent_takeover_requests_are_serialized_without_false_cross_process_lock() {
    use qioqio_platform::backend::{
        SystemProxyBackend, TakeoverSpec, VerifyExpectation, VerifyReport,
    };
    use qioqio_platform::error::Result as PlatformResult;
    use qioqio_platform::model::{JsonMap, ProxySnapshot};

    struct SlowApplyBackend {
        inner: qioqio_platform::FakeSystemProxyBackend,
    }

    impl SystemProxyBackend for SlowApplyBackend {
        fn read_snapshot(&self) -> PlatformResult<ProxySnapshot> {
            self.inner.read_snapshot()
        }
        fn read_active(&self) -> PlatformResult<JsonMap> {
            self.inner.read_active()
        }
        fn apply(&self, service: &str, spec: &TakeoverSpec) -> PlatformResult<()> {
            std::thread::sleep(Duration::from_millis(200));
            self.inner.apply(service, spec)
        }
        fn restore(&self, service: &str, config: &JsonMap) -> PlatformResult<()> {
            self.inner.restore(service, config)
        }
        fn verify(&self, expected: &VerifyExpectation) -> PlatformResult<VerifyReport> {
            self.inner.verify(expected)
        }
    }

    let home = temp_home("takeconcurrent");
    let mut options = support::test_options(&home);
    options.system_proxy_backend = Some(std::sync::Arc::new(SlowApplyBackend {
        inner: qioqio_platform::FakeSystemProxyBackend::new(),
    }));
    options.system_proxy_context = Some(fake_system_context());
    let running = boot_with(home, options).await;

    let (r1, r2) = tokio::join!(
        http_request(
            running.port(),
            "POST",
            "/api/takeover",
            Some(running.token()),
            Some("{}"),
        ),
        async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            http_request(
                running.port(),
                "POST",
                "/api/takeover",
                Some(running.token()),
                Some("{}"),
            )
            .await
        }
    );

    let mut statuses = [r1.status, r2.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409], "r1={:?} r2={:?}", r1.body, r2.body);
    let conflict = if r1.status == 409 { &r1 } else { &r2 };
    let body = conflict.json();
    assert_eq!(body["error"], "transaction_conflict", "{}", conflict.body);
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("already in progress"),
        "expected inflight conflict message, got: {detail}"
    );
    assert!(
        !detail.contains("another process"),
        "must not misreport cross-process lock: {detail}"
    );

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn custom_protocols_import_syncs_endpoints_and_deletes_cleanly() {
    let home = temp_home("customproto");
    let running = boot_with(home.clone(), support::test_options(&home)).await;

    // 1. GET /api/custom-protocols returns template & empty list initially
    let list_resp = http_request(
        running.port(),
        "GET",
        "/api/custom-protocols",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(list_resp.status, 200, "{}", list_resp.body);
    let list_json = list_resp.json();
    assert_eq!(list_json["schema"], "qioqio.custom-llm-protocol/v1");
    assert!(list_json["template"]["operations"].is_array());

    // 2. Import external JSON covering chat_send, chat_edit, file_upload, file_download
    let external_json = serde_json::json!({
        "json": serde_json::json!({
            "id": "web-ai-demo",
            "name": "Web AI Demo",
            "hosts": ["chat.demo.local"],
            "ports": [443],
            "protocols": ["https"],
            "operations": [
                {
                    "id": "send",
                    "kind": "chat_send",
                    "methods": ["POST"],
                    "path": "/v2/chat/send",
                    "streaming": "sse",
                    "capabilityEnhance": true
                },
                {
                    "id": "edit",
                    "kind": "chat_edit",
                    "methods": ["PUT", "PATCH"],
                    "path": "/v2/chat/edit/*",
                    "streaming": "sse",
                    "capabilityEnhance": true
                },
                {
                    "id": "upload",
                    "kind": "file_upload",
                    "methods": ["POST"],
                    "path": "/v2/files/upload",
                    "streaming": "json"
                },
                {
                    "id": "download",
                    "kind": "file_download",
                    "methods": ["GET"],
                    "path": "/v2/files/*/download",
                    "streaming": "binary"
                }
            ]
        }).to_string()
    });
    let import_resp = http_request(
        running.port(),
        "POST",
        "/api/custom-protocols/import",
        Some(running.token()),
        Some(&external_json.to_string()),
    )
    .await;
    assert_eq!(import_resp.status, 200, "{}", import_resp.body);
    let imp_json = import_resp.json();
    assert_eq!(imp_json["imported"], 1);
    assert_eq!(imp_json["endpointsSynced"], 1);

    // 3. Verify custom_web endpoint synced into GET /api/endpoints
    let eps_resp = http_request(
        running.port(),
        "GET",
        "/api/endpoints",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(eps_resp.status, 200, "{}", eps_resp.body);
    let eps = eps_resp.json()["endpoints"].as_array().unwrap().clone();
    let synced = eps.iter().find(|e| e["id"] == "web-ai-demo").unwrap();
    assert_eq!(synced["adapter"], "custom_web");
    assert_eq!(synced["routes"].as_array().unwrap().len(), 4);

    // 4. Verify persisted on disk
    assert!(
        home.join("config/custom-protocols.json").is_file(),
        "custom-protocols.json must persist"
    );

    // 5. Delete custom protocol + removeEndpoint=true
    let del_resp = http_request(
        running.port(),
        "DELETE",
        "/api/custom-protocols/web-ai-demo?removeEndpoint=true",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(del_resp.status, 200, "{}", del_resp.body);
    assert_eq!(del_resp.json()["deleted"], true);
    assert_eq!(del_resp.json()["endpointRemoved"], true);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn local_provider_scan_and_import_masks_secrets_and_stores_keys_in_keychain() {
    let home = temp_home("local-provider-scan");
    let fake_scan_home = home.join("scan-home");
    std::fs::create_dir_all(fake_scan_home.join(".claude")).unwrap();
    std::fs::create_dir_all(fake_scan_home.join(".config/opencode")).unwrap();
    std::fs::write(
        fake_scan_home.join(".claude/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://claude-relay.local.test","ANTHROPIC_AUTH_TOKEN":"sk-ant-scan-secret-9988","ANTHROPIC_MODEL":"claude-sonnet-4-6"}}"#,
    )
    .unwrap();
    std::fs::write(
        fake_scan_home.join(".config/opencode/opencode.json"),
        r#"{"provider":{"zp":{"name":"Zhipu GLM","npm":"@ai-sdk/openai-compatible","options":{"baseURL":"https://zhipu.local.test/v1","apiKey":"sk-zp-scan-secret-7766"},"models":{"glm-4.6":{}}}}}"#,
    )
    .unwrap();

    let mut options = support::test_options(&home);
    options.scan_home_override = Some(fake_scan_home);
    let running = boot_with(home.clone(), options).await;

    let scan_res = http_request(
        running.port(),
        "POST",
        "/api/providers/scan-local",
        Some(running.token()),
        Some("{}"),
    )
    .await;
    assert_eq!(scan_res.status, 200, "{}", scan_res.body);
    assert!(!scan_res.body.contains("sk-ant-scan-secret-9988"));
    assert!(!scan_res.body.contains("sk-zp-scan-secret-7766"));

    let scan_json = scan_res.json();
    let scan_id = scan_json["scanId"].as_str().unwrap().to_string();
    let items = scan_json["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{}", scan_res.body);
    let item_ids: Vec<String> = items
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_string())
        .collect();

    let import_res = http_request(
        running.port(),
        "POST",
        "/api/providers/scan-local/import",
        Some(running.token()),
        Some(
            &serde_json::json!({
                "scanId": scan_id,
                "itemIds": item_ids,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(import_res.status, 200, "{}", import_res.body);
    assert_eq!(import_res.json()["imported"], 2);
    assert_eq!(import_res.json()["failed"], 0);

    let providers_res = http_request(
        running.port(),
        "GET",
        "/api/providers",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(providers_res.status, 200);
    let providers = providers_res.json()["providers"].as_array().unwrap().clone();
    assert!(providers.iter().any(|p| {
        p["baseUrl"] == "https://claude-relay.local.test" && p["keyStored"] == true
    }));
    assert!(
        providers
            .iter()
            .any(|p| p["baseUrl"] == "https://zhipu.local.test/v1" && p["keyStored"] == true)
    );

    let models_res = http_request(
        running.port(),
        "GET",
        "/api/models/catalog",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(models_res.status, 200);
    let models = models_res.json()["models"].as_array().unwrap().clone();
    assert!(models.iter().any(|m| m["id"] == "claude-sonnet-4-6"));
    assert!(models.iter().any(|m| m["id"] == "glm-4.6"));

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn extension_origin_cors_allows_valid_extensions_and_enforces_token() {
    let running = boot("ext-cors").await;
    let ext_origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
    let moz_origin = "moz-extension://12345678-1234-4abc-8def-1234567890ab";

    // Preflight OPTIONS and anonymous GET /api/health work for valid chrome-extension origin
    let preflight = http_request_with_headers(
        running.port(),
        "OPTIONS",
        "/api/capabilities/snapshot",
        None,
        None,
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(preflight.status, 204, "{}", preflight.body);
    assert_eq!(
        preflight.header("Access-Control-Allow-Origin"),
        Some(ext_origin)
    );

    let health = http_request_with_headers(
        running.port(),
        "GET",
        "/api/health",
        None,
        None,
        &[("Origin", moz_origin)],
    )
    .await;
    assert_eq!(health.status, 200, "{}", health.body);
    assert_eq!(health.header("Access-Control-Allow-Origin"), Some(moz_origin));

    // Protected endpoint still enforces bearer token
    let unauth = http_request_with_headers(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        None,
        None,
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(unauth.status, 401, "{}", unauth.body);
    assert_eq!(unauth.header("Access-Control-Allow-Origin"), Some(ext_origin));

    // Management token is rejected for extension origins (must use paired scoped credential)
    let mgmt_with_ext_origin = http_request_with_headers(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        Some(running.token()),
        None,
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(mgmt_with_ext_origin.status, 401, "{}", mgmt_with_ext_origin.body);

    // Paired scoped extension credential + valid extension origin succeeds with CORS header
    let pair_start = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/start",
        None,
        Some(r#"{"extensionName":"CORS Test","browserHint":"Chrome"}"#),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(pair_start.status, 200, "{}", pair_start.body);
    let pair_id = pair_start.json()["pairId"].as_str().unwrap().to_string();
    let poll_secret = pair_start.json()["pollSecret"].as_str().unwrap().to_string();
    let pair_approve = http_request(
        running.port(),
        "POST",
        "/api/extension/pair/approve",
        Some(running.token()),
        Some(&json!({ "pairId": pair_id }).to_string()),
    )
    .await;
    assert_eq!(pair_approve.status, 200, "{}", pair_approve.body);
    let pair_poll = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(pair_poll.status, 200, "{}", pair_poll.body);
    let scoped = pair_poll.json()["token"].as_str().unwrap().to_string();

    let auth = http_request_with_headers(
        running.port(),
        "GET",
        "/api/capabilities/snapshot",
        Some(&scoped),
        None,
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(auth.status, 200, "{}", auth.body);
    assert_eq!(auth.header("Access-Control-Allow-Origin"), Some(ext_origin));

    // Malformed extension origins are strictly rejected (403)
    for bad in [
        "chrome-extension://evil.com",
        "chrome-extension://abc",
        "chrome-extension://abcdefghijklmnopabcdefghijklmnop/foo",
        "chrome-extension://ABCDEFGHIJKLMNOPABCDEFGHIJKLMNOP",
        "moz-extension://not-a-uuid",
    ] {
        let res = http_request_with_headers(
            running.port(),
            "GET",
            "/api/health",
            None,
            None,
            &[("Origin", bad)],
        )
        .await;
        assert_eq!(res.status, 403, "origin {bad} must be rejected: {}", res.body);
    }

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}

#[tokio::test]
async fn extension_pairing_flow_end_to_end_and_security_guards() {
    let running = boot("ext-pair").await;
    let ext_origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
    let other_origin = "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // Non-extension origin or missing origin must be forbidden (403)
    let forbidden_no_origin = http_request(
        running.port(),
        "POST",
        "/api/extension/pair/start",
        None,
        Some("{}"),
    )
    .await;
    assert_eq!(forbidden_no_origin.status, 403);

    let forbidden_localhost = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/start",
        None,
        Some("{}"),
        &[("Origin", "http://localhost:5173")],
    )
    .await;
    assert_eq!(forbidden_localhost.status, 403);

    // Valid extension starts pairing session without bearer token
    let start_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/start",
        None,
        Some(r#"{"extensionName":"QioQio Test","browserHint":"Chrome"}"#),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(start_res.status, 200, "{}", start_res.body);
    let started = start_res.json();
    let pair_id = started["pairId"].as_str().unwrap().to_string();
    let poll_secret = started["pollSecret"].as_str().unwrap().to_string();
    let login_uri = started["loginUri"].as_str().unwrap().to_string();
    assert!(login_uri.starts_with("qioqio://extension/login?pairId="));
    assert_eq!(started["controlPort"].as_u64(), Some(u64::from(running.port())));

    // Pending/approve endpoints require bearer token
    let unauth_pending = http_request(
        running.port(),
        "GET",
        "/api/extension/pair/pending",
        None,
        None,
    )
    .await;
    assert_eq!(unauth_pending.status, 401);

    let unauth_approve = http_request(
        running.port(),
        "POST",
        "/api/extension/pair/approve",
        None,
        Some(&json!({ "pairId": pair_id }).to_string()),
    )
    .await;
    assert_eq!(unauth_approve.status, 401);

    // Authenticated pending list returns session metadata without secrets
    let pending_res = http_request(
        running.port(),
        "GET",
        "/api/extension/pair/pending",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(pending_res.status, 200, "{}", pending_res.body);
    assert!(!pending_res.body.contains(&poll_secret));
    assert!(!pending_res.body.contains(running.token()));
    let sessions = pending_res.json()["sessions"].as_array().unwrap().clone();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["pairId"], pair_id);

    // Poll before approval -> pending (no token)
    let poll_pending = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(poll_pending.status, 200);
    assert_eq!(poll_pending.json()["status"], "pending");
    assert!(poll_pending.json().get("token").is_none());

    // Wrong origin or wrong secret rejected with 404
    let wrong_origin_poll = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", other_origin)],
    )
    .await;
    assert_eq!(wrong_origin_poll.status, 404);

    // Approve from desktop (authenticated)
    let approve_res = http_request(
        running.port(),
        "POST",
        "/api/extension/pair/approve",
        Some(running.token()),
        Some(&json!({ "pairId": pair_id }).to_string()),
    )
    .await;
    assert_eq!(approve_res.status, 200, "{}", approve_res.body);
    assert_eq!(approve_res.json()["ok"], true);

    // Valid poll receives a scoped extension credential once
    let poll_approved = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(poll_approved.status, 200, "{}", poll_approved.body);
    let approved_json = poll_approved.json();
    assert_eq!(approved_json["status"], "approved");
    let scoped = approved_json["token"].as_str().expect("scoped extension credential");
    assert_ne!(scoped, running.token());
    let admin_read = http_request_with_headers(
        running.port(), "GET", "/api/extension/pair/pending", Some(scoped), None,
        &[("Origin", ext_origin)],
    ).await;
    assert_eq!(admin_read.status, 401);
    assert_eq!(approved_json["controlPort"].as_u64(), Some(u64::from(running.port())));

    // Replay poll must return 404 (single-use consumption)
    let replay = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(replay.status, 404);

    let code = stop(running).await;
    assert_eq!(code, 0, "graceful exit");
}
