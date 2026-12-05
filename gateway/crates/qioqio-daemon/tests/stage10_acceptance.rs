//! Stage 10 端到端全链路集成验收与真实进程性能基准测试。
//!
//! 严格安全边界：
//! - 全部测试仅运行于隔离临时 `QIOQIO_HOME`、临时端口与 `127.0.0.1` loopback。
//! - 系统代理采用 `FakeSystemProxyBackend` + `FakeClock`/`FakeProcessInfo`/`FakeProcessControl`。
//! - Keychain 采用 `test_keychain = true` / `--insecure-test-keychain` 内存隔离桩。
//! - 绝不触碰宿主机真实系统代理、Keychain 或外网。

mod support;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_gateway_daemon::supervisor::evaluate_watchdog_tick;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use support::{cleanup, http_request, temp_home};

fn fake_system_context() -> qioqio_platform::SystemContext {
    qioqio_platform::SystemContext {
        clock: Arc::new(qioqio_platform::FakeClock::new(100.0)),
        process: Arc::new(qioqio_platform::FakeProcessInfo::new()),
        control: Arc::new(qioqio_platform::FakeProcessControl::new()),
    }
}

async fn read_http_req_str(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let mut expected_total: Option<usize> = None;
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if expected_total.is_none()
            && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&buf[..hdr_end]);
            let is_chunked = head.lines().any(|line| {
                line.split_once(':').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("transfer-encoding")
                        && v.to_ascii_lowercase().contains("chunked")
                })
            });
            if is_chunked {
                if buf[hdr_end + 4..].windows(5).any(|w| w == b"0\r\n\r\n")
                    || buf[hdr_end + 4..].starts_with(b"0\r\n\r\n")
                {
                    break;
                }
            } else {
                let cl = head
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                expected_total = Some(hdr_end + 4 + cl);
            }
        }
        if let Some(total) = expected_total
            && buf.len() >= total
        {
            break;
        }
        if buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .is_some_and(|h| {
                String::from_utf8_lossy(&buf[..h])
                    .to_ascii_lowercase()
                    .contains("transfer-encoding: chunked")
                    && buf[h + 4..].windows(5).any(|w| w == b"0\r\n\r\n")
            })
        {
            break;
        }
    }
    if buf.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&buf).into_owned())
    }
}

async fn spawn_mock_llm_and_oauth_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Some(req) = read_http_req_str(&mut sock).await else {
                    return;
                };
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let raw_target = parts.next().unwrap_or("");
                let req_path = if let Some(rest) = raw_target.strip_prefix("http://") {
                    rest.find('/').map_or("/", |idx| &rest[idx..])
                } else {
                    raw_target
                };
                if method == "POST"
                    && req_path.starts_with("/v1/chat/completions")
                    && (req.contains("\"stream\":true") || req.contains("\"stream\": true"))
                {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                    let chunk1 = "data: {\"id\":\"chatcmpl-s10\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
                    if sock.write_all(head.as_bytes()).await.is_err()
                        || sock.write_all(chunk1.as_bytes()).await.is_err()
                        || sock.flush().await.is_err()
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let chunk2 = "data: {\"id\":\"chatcmpl-s10\",\"choices\":[{\"delta\":{\"content\":\"!\"}}],\"usage\":{\"prompt_tokens\":1200,\"completion_tokens\":300,\"total_tokens\":1500}}\n\ndata: [DONE]\n\n";
                    let _ = sock.write_all(chunk2.as_bytes()).await;
                    let _ = sock.flush().await;
                    let _ = sock.shutdown().await;
                    return;
                }

                let (status, body) = if method == "GET" && req_path.starts_with("/v1/models") {
                    if req.contains("Bearer sk-stage10-valid-key") {
                        (
                            "200 OK",
                            r#"{"data":[{"id":"gpt-4o"},{"id":"claude-sonnet-4"}]}"#,
                        )
                    } else {
                        ("401 Unauthorized", r#"{"error":"unauthorized"}"#)
                    }
                } else if method == "POST" && req_path.starts_with("/oauth/device/code") {
                    (
                        "200 OK",
                        r#"{"device_code":"dev-s10","user_code":"S10-CODE","verification_uri":"https://auth.example.test/device","expires_in":600}"#,
                    )
                } else if method == "POST" && req_path.starts_with("/oauth/token") {
                    (
                        "200 OK",
                        r#"{"access_token":"tok-s10-access","refresh_token":"tok-s10-refresh","expires_in":3600}"#,
                    )
                } else if method == "POST" && req_path.starts_with("/v1/chat/completions") {
                    (
                        "200 OK",
                        r#"{"id":"chatcmpl-s10-sync","model":"claude-sonnet-4","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100000,"completion_tokens":20000,"total_tokens":120000}}"#,
                    )
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#)
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, handle)
}

fn write_loopback_http_endpoint_config(home: &std::path::Path, mock_port: u16) {
    let config_dir = home.join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let doc = json!({
        "version": 1,
        "endpoints": [
            {
                "id": "mock-openai-local",
                "provider": "mock-openai",
                "hosts": ["127.0.0.1"],
                "ports": [mock_port],
                "protocols": ["http"],
                "adapter": "openai_chat",
                "enabled": true,
                "routes": [
                    { "path": "/v1/chat/completions", "methods": ["POST"] }
                ]
            }
        ]
    });
    std::fs::write(
        config_dir.join("endpoints.json"),
        serde_json::to_vec_pretty(&doc).unwrap(),
    )
    .unwrap();
}

async fn send_proxy_http_post(
    frontend_port: u16,
    mock_port: u16,
    path: &str,
    body: &str,
) -> (u16, String, Duration, Duration) {
    let started = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", frontend_port))
        .await
        .expect("connect frontend");
    let raw_req = format!(
        "POST http://127.0.0.1:{mock_port}{path} HTTP/1.1\r\nHost: 127.0.0.1:{mock_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAuthorization: Bearer sk-client-dummy-token-1234\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let mut raw_resp = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let mut first_payload_at: Option<Duration> = None;
    let mut header_end: Option<usize> = None;
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp))
            .await
            .expect("proxy response timeout")
            .expect("read proxy response");
        if n == 0 {
            break;
        }
        raw_resp.extend_from_slice(&tmp[..n]);
        if header_end.is_none()
            && let Some(pos) = raw_resp.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
        }
        if first_payload_at.is_none()
            && let Some(hend) = header_end
            && raw_resp.len() > hend
        {
            first_payload_at = Some(started.elapsed());
        }
    }
    let total = started.elapsed();
    let parsed = support::parse_response(&raw_resp);
    (
        parsed.status,
        parsed.body,
        first_payload_at.unwrap_or(total),
        total,
    )
}

async fn send_direct_http_post(mock_port: u16, path: &str, body: &str) -> (u16, Duration) {
    let started = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", mock_port))
        .await
        .expect("connect direct mock");
    let raw_req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{mock_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut raw_resp = Vec::with_capacity(2048);
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw_resp))
        .await
        .expect("direct read timeout")
        .expect("direct read");
    let elapsed = started.elapsed();
    let parsed = support::parse_response(&raw_resp);
    (parsed.status, elapsed)
}

#[tokio::test]
async fn stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h() {
    let (mock_port, mock_server) = spawn_mock_llm_and_oauth_server().await;
    let home = temp_home("stage10-e2e");
    write_loopback_http_endpoint_config(&home, mock_port);

    let fake_proxy = Arc::new(qioqio_platform::FakeSystemProxyBackend::new());
    let mut opts = support::test_options(&home);
    opts.system_proxy_backend = Some(fake_proxy.clone());
    opts.system_proxy_context = Some(fake_system_context());
    let started = qioqio_gateway_daemon::start_runtime(opts)
        .await
        .expect("start daemon runtime");
    let rt = started.runtime.clone();
    let control_port = started.ports.control;
    let frontend_port = started.ports.frontend;
    let token = started.runtime.token.clone();
    let join = tokio::spawn(started.run_until_shutdown());

    // === A. Agent 接入与清理 ===
    let disc = http_request(control_port, "GET", "/api/discovery", Some(&token), None).await;
    assert_eq!(disc.status, 200);
    let created_app = http_request(
        control_port,
        "POST",
        "/api/applications",
        Some(&token),
        Some(r#"{"name":"Stage10 CLI","kind":"cli","path":"/bin/sh","endpoint":"127.0.0.1"}"#),
    )
    .await;
    assert_eq!(created_app.status, 201, "{}", created_app.body);
    let app_id = created_app.json()["application"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let launched = http_request(
        control_port,
        "POST",
        "/api/launch",
        Some(&token),
        Some(r#"{"executable":"/bin/sh","args":["-c","sleep 20"],"name":"Stage10 Shell"}"#),
    )
    .await;
    assert_eq!(launched.status, 201, "{}", launched.body);
    let launch_id = launched.json()["id"].as_str().unwrap().to_string();
    let stopped_launch = http_request(
        control_port,
        "POST",
        &format!("/api/launch/{launch_id}/stop"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(stopped_launch.status, 200);
    assert_eq!(stopped_launch.json()["status"], "stopped");

    // === B. Provider / Model + 凭据脱敏 + 真实模型发现 + 价格登记 ===
    let create_prov = http_request(
        control_port,
        "POST",
        "/api/providers",
        Some(&token),
        Some(&format!(
            r#"{{"id":"mock-openai","name":"Mock OpenAI","baseUrl":"http://127.0.0.1:{mock_port}","protocol":"openai-chat","local":true}}"#
        )),
    )
    .await;
    assert_eq!(create_prov.status, 201, "{}", create_prov.body);
    let put_key = http_request(
        control_port,
        "PUT",
        "/api/providers/mock-openai/key",
        Some(&token),
        Some(r#"{"key":"sk-stage10-valid-key"}"#),
    )
    .await;
    assert_eq!(put_key.status, 204);
    let list_prov = http_request(control_port, "GET", "/api/providers", Some(&token), None).await;
    assert_eq!(list_prov.status, 200);
    assert!(!list_prov.body.contains("sk-stage10-valid-key"));
    let test_prov = http_request(
        control_port,
        "POST",
        "/api/providers/mock-openai/test",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(test_prov.status, 200);
    assert_eq!(test_prov.json()["ok"], true);
    assert_eq!(test_prov.json()["discoveredModels"][1], "claude-sonnet-4");

    let priced_model = http_request(
        control_port,
        "POST",
        "/api/models/catalog",
        Some(&token),
        Some(
            r#"{"id":"claude-sonnet-4","label":"Claude Sonnet 4","context":"200K","providers":["mock-openai"],"enabled":true,"providerEntries":[{"providerId":"mock-openai","providerModelId":"claude-sonnet-4","contextWindow":200000,"priceInPer1m":3.0,"priceOutPer1m":15.0,"priceSource":"official_pricing","priceVerified":true,"enabled":true}]}"#,
        ),
    )
    .await;
    assert_eq!(priced_model.status, 201, "{}", priced_model.body);

    // === C. Subscription + Unknown Quota 诚实性 ===
    let create_sub = http_request(
        control_port,
        "POST",
        "/api/subscriptions",
        Some(&token),
        Some(&format!(
            r#"{{"id":"sub-s10","providerId":"mock-openai","label":"Stage10 Device","authMethod":"device_auth","deviceAuthUrl":"http://127.0.0.1:{mock_port}/oauth/device/code","oauthTokenUrl":"http://127.0.0.1:{mock_port}/oauth/token","clientId":"qio-s10"}}"#
        )),
    )
    .await;
    assert_eq!(create_sub.status, 201);
    let sub_start = http_request(
        control_port,
        "POST",
        "/api/subscriptions/sub-s10/auth/start",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(sub_start.json()["userCode"], "S10-CODE");
    let sub_done = http_request(
        control_port,
        "POST",
        "/api/subscriptions/sub-s10/auth/complete",
        Some(&token),
        Some("{}"),
    )
    .await;
    assert_eq!(sub_done.status, 200);
    assert_eq!(sub_done.json()["subscription"]["quota"]["known"], false);
    assert!(!sub_done.body.contains("tok-s10-access"));

    // === D & E. Routing Group / Rule / Explain / Session Affinity & Failover Guard ===
    let p_down = http_request(
        control_port,
        "POST",
        "/api/providers",
        Some(&token),
        Some(r#"{"id":"p-down-s10","name":"Down","baseUrl":"http://127.0.0.1:9","protocol":"openai-chat","local":true}"#),
    )
    .await;
    assert_eq!(p_down.status, 201);
    let _ = http_request(
        control_port,
        "PATCH",
        "/api/providers/p-down-s10",
        Some(&token),
        Some(r#"{"health":"down"}"#),
    )
    .await;

    let create_group = http_request(
        control_port,
        "POST",
        "/api/routing/groups",
        Some(&token),
        Some(
            r#"{"id":"g-s10","name":"Stage10 Pool","strategy":"in_order","affinityMode":"session","candidates":[{"id":"c-down","providerId":"p-down-s10","modelId":"claude-sonnet-4","enabled":true},{"id":"c-ok","providerId":"mock-openai","modelId":"claude-sonnet-4","enabled":true}]}"#,
        ),
    )
    .await;
    assert_eq!(create_group.status, 201, "{}", create_group.body);

    let create_rule = http_request(
        control_port,
        "POST",
        "/api/rules",
        Some(&token),
        Some(
            r#"{"id":"r-s10","name":"Stage10 Local Route","enabled":true,"origin":"custom","match":{"endpoint":"mock-openai-local"},"action":{"kind":"route","model":"claude-sonnet-4","provider":"mock-openai"}}"#,
        ),
    )
    .await;
    assert_eq!(create_rule.status, 201, "{}", create_rule.body);

    let sim_partial = http_request(
        control_port,
        "POST",
        "/api/routing/simulate-failover",
        Some(&token),
        Some(r#"{"groupId":"g-s10","bytesDelivered":64,"simulatedFailures":["response_aborted"],"simulatedNowSecs":510.0}"#),
    )
    .await;
    assert_eq!(sim_partial.status, 200);
    assert_eq!(sim_partial.json()["failoverUsed"], false);

    // 删除被规则引用的 Provider 必须返回 409
    let del_in_use = http_request(
        control_port,
        "DELETE",
        "/api/providers/mock-openai",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(del_in_use.status, 409);

    // === F. Middleware & Plugins 隔离 / 权限边界 ===
    let create_mw = http_request(
        control_port,
        "POST",
        "/api/middleware",
        Some(&token),
        Some(r#"{"id":"mw-s10","name":"Safe Temp","kind":"param_transform","phase":"request","enabled":true,"order":10,"timeoutMs":50,"errorPolicy":"fail_open","config":{"overrides":{"temperature":0.2}}}"#),
    )
    .await;
    assert_eq!(create_mw.status, 201, "{}", create_mw.body);
    let bad_plugin = http_request(
        control_port,
        "POST",
        "/api/plugins/validate",
        Some(&token),
        Some(r#"{"pluginId":"bad.mcp.hub","name":"Bad","version":"1.0.0","pluginApiVersion":999,"supportedQioqioVersions":">=0.1.0","capabilities":["mcp_tool_runtime"],"requestedPermissions":["bypass_tls_verification","read_other_provider_keys"],"configSchema":{"type":"object"}}"#),
    )
    .await;
    assert_eq!(bad_plugin.status, 200);
    assert_eq!(bad_plugin.json()["valid"], false);

    // === G. System Proxy Takeover / 不覆盖用户修改 / QUIC 境界 / 上游 Loop Guard ===
    let takeover = http_request(
        control_port,
        "POST",
        "/api/takeover",
        Some(&token),
        Some("{}"),
    )
    .await;
    assert_eq!(takeover.status, 200, "{}", takeover.body);
    fake_proxy.set_active("HTTPSPort", json!(7890));
    fake_proxy.set_service_config("Wi-Fi", "HTTPSPort", json!(7890));
    let wd = evaluate_watchdog_tick(&rt, true, true).await;
    assert_eq!(
        wd,
        qioqio_platform::WatchdogDecision::ExternalConflictDetected
    );
    assert_eq!(fake_proxy.active_map()["HTTPSPort"], json!(7890));

    let ch = qioqio_capture::build_sample_quic_tls_client_hello("api.anthropic.com", "h3");
    let qpkt = qioqio_capture::seal_quic_initial_packet_fixture(
        qioqio_capture::QuicVersion::V1,
        &[1, 2, 3, 4, 5, 6, 7, 8],
        0,
        &[(0, &ch)],
        1200,
    );
    let mut hex = String::with_capacity(qpkt.len() * 2);
    for b in qpkt {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    let q_ins = http_request(
        control_port,
        "POST",
        "/api/network/quic/inspect",
        Some(&token),
        Some(&json!({"datagramsHex": [hex]}).to_string()),
    )
    .await;
    assert_eq!(q_ins.json()["fingerprintStatus"], "captured");
    assert_eq!(q_ins.json()["mitmStatus"], "passthrough_only");

    let loop_probe = http_request(
        control_port,
        "POST",
        "/api/network/upstream/probe",
        Some(&token),
        Some(&format!(
            r#"{{"upstream":"http://127.0.0.1:{frontend_port}"}}"#
        )),
    )
    .await;
    assert_eq!(loop_probe.json()["failureKind"], "proxy_loop");

    // === H. 真实 HTTP + SSE 流量穿越 FrontendServer -> MitmServer -> MockUpstream，验证 Request Monitor / Usage / Sessions ===
    let (st_sync, body_sync, _, _) = send_proxy_http_post(
        frontend_port,
        mock_port,
        "/v1/chat/completions",
        r#"{"model":"claude-sonnet-4","stream":false,"messages":[{"role":"user","content":"hello"}]}"#,
    )
    .await;
    assert_eq!(st_sync, 200, "proxied sync response: {body_sync}");
    assert!(body_sync.contains("chatcmpl-s10-sync"));

    let (st_sse, body_sse, sse_first_chunk, sse_total) = send_proxy_http_post(
        frontend_port,
        mock_port,
        "/v1/chat/completions",
        r#"{"model":"claude-sonnet-4","stream":true,"messages":[{"role":"user","content":"stream"}]}"#,
    )
    .await;
    assert_eq!(st_sse, 200, "proxied SSE response: {body_sse}");
    assert!(body_sse.contains("data: [DONE]"));
    assert!(
        sse_total.saturating_sub(sse_first_chunk) >= Duration::from_millis(80)
            && sse_first_chunk < Duration::from_millis(500)
            && sse_total >= Duration::from_millis(100),
        "SSE first chunk must stream immediately without full buffering: ttft={sse_first_chunk:?} total={sse_total:?}"
    );

    // 验证列表剥离正文 + 单条详情 + 真实用量核算 + Unknown 缺省 + 会话追溯
    tokio::time::sleep(Duration::from_millis(60)).await;
    let reqs_res = http_request(
        control_port,
        "GET",
        "/api/requests?limit=20",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(reqs_res.status, 200);
    let rlist = reqs_res.json()["requests"].as_array().unwrap().clone();
    assert!(
        rlist.len() >= 2,
        "expected at least 2 proxied flows: {}",
        reqs_res.body
    );
    let priced_row = rlist
        .iter()
        .find(|r| r["protocol"] == "http" && r["actualModel"] == "claude-sonnet-4")
        .expect("priced http flow recorded");
    assert!(priced_row.get("requestBody").is_none());
    assert!(priced_row.get("responseBody").is_none());
    // 100k input @ $3/1M ($0.30) + 20k output @ $15/1M ($0.30) = $0.60
    assert!((priced_row["costEstimate"].as_f64().unwrap() - 0.60).abs() < 1e-6);

    let priced_id = priced_row["id"].as_str().unwrap();
    let detail_res = http_request(
        control_port,
        "GET",
        &format!("/api/requests/{priced_id}"),
        Some(&token),
        None,
    )
    .await
    .json();
    assert!(!detail_res["events"].as_array().unwrap().is_empty());

    let usage_res = http_request(
        control_port,
        "GET",
        "/api/usage?groupBy=provider",
        Some(&token),
        None,
    )
    .await
    .json();
    assert!(
        usage_res["coverage"]["observedUsageRequests"]
            .as_u64()
            .unwrap()
            >= 2
    );

    let sess_res = http_request(control_port, "GET", "/api/sessions", Some(&token), None).await;
    assert_eq!(sess_res.status, 200);
    assert!(!sess_res.json()["sessions"].as_array().unwrap().is_empty());

    // 清理 custom app 验证删除路径正常
    let _ = http_request(
        control_port,
        "DELETE",
        &format!("/api/applications/{app_id}"),
        Some(&token),
        None,
    )
    .await;

    mock_server.abort();
    rt.request_shutdown();
    let exit_code = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("shutdown within 10s")
        .unwrap()
        .unwrap();
    assert_eq!(exit_code, 0);
    cleanup(&home);
}

struct LiveBinaryDaemon {
    child: Child,
    control: u16,
    frontend: u16,
    token: String,
}

impl Drop for LiveBinaryDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_live_binary_daemon(home: &std::path::Path) -> LiveBinaryDaemon {
    let bin = env!("CARGO_BIN_EXE_qioqio-daemon");
    let mut child = Command::new(bin)
        .args(["serve", "--ephemeral-ports", "--insecure-test-keychain"])
        .env("QIOQIO_HOME", home)
        .env("QIOQIO_LOG_LEVEL", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn live qioqio-daemon binary");

    let ports_path = home.join("runtime/router/state/runtime-ports.json");
    let tok_path = home.join("runtime/router/state/control-api-token");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let (Ok(p_txt), Ok(t_txt)) = (
            std::fs::read_to_string(&ports_path),
            std::fs::read_to_string(&tok_path),
        ) && let Ok(pv) = serde_json::from_str::<Value>(&p_txt)
        {
            let control = pv["control"].as_u64().unwrap_or(0) as u16;
            let frontend = pv["frontend"].as_u64().unwrap_or(0) as u16;
            let token = t_txt.trim().to_string();
            if control > 0 && frontend > 0 && !token.is_empty() {
                return LiveBinaryDaemon {
                    child,
                    control,
                    frontend,
                    token,
                };
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("live daemon failed to publish runtime-ports/token");
}

fn read_rss_kib(pid: u32) -> Option<u64> {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
}

fn percentile_ms(samples: &[f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test]
async fn stage10_live_binary_gateway_performance_benchmark() {
    let (mock_port, mock_server) = spawn_mock_llm_and_oauth_server().await;
    let home = temp_home("stage10-perf");
    write_loopback_http_endpoint_config(&home, mock_port);

    let mut daemon = spawn_live_binary_daemon(&home);
    let pid = daemon.child.id();
    let health = http_request(daemon.control, "GET", "/api/health", None, None).await;
    assert_eq!(health.status, 200);

    let idle_rss_kib = read_rss_kib(pid).unwrap_or(0);
    let req_body = r#"{"model":"claude-sonnet-4","stream":false,"messages":[{"role":"user","content":"bench"}]}"#;

    // 1. Direct loopback baseline (40 reqs)
    let mut direct_ms = Vec::with_capacity(40);
    for _ in 0..40 {
        let (st, dur) = send_direct_http_post(mock_port, "/v1/chat/completions", req_body).await;
        assert_eq!(st, 200);
        direct_ms.push(dur.as_secs_f64() * 1000.0);
    }

    // 2. Proxied through live QioQio Gateway (40 reqs)
    let mut proxy_ms = Vec::with_capacity(40);
    for _ in 0..40 {
        let (st, _, _, dur) =
            send_proxy_http_post(daemon.frontend, mock_port, "/v1/chat/completions", req_body)
                .await;
        assert_eq!(st, 200);
        proxy_ms.push(dur.as_secs_f64() * 1000.0);
    }

    // 3. Concurrent throughput (80 reqs @ concurrency 8)
    let conc_started = Instant::now();
    let mut handles = Vec::with_capacity(8);
    for _ in 0..8 {
        let fp = daemon.frontend;
        let mp = mock_port;
        handles.push(tokio::spawn(async move {
            for _ in 0..10 {
                let (st, _, _, _) =
                    send_proxy_http_post(fp, mp, "/v1/chat/completions", req_body).await;
                assert_eq!(st, 200);
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    let conc_elapsed_secs = conc_started.elapsed().as_secs_f64();
    let throughput_rps = 80.0 / conc_elapsed_secs.max(0.0001);

    // 4. Streaming SSE TTFT (5 reqs)
    let sse_body =
        r#"{"model":"claude-sonnet-4","stream":true,"messages":[{"role":"user","content":"sse"}]}"#;
    let mut sse_ttft_ms = Vec::with_capacity(5);
    let mut sse_total_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let (st, body, ttft, tot) =
            send_proxy_http_post(daemon.frontend, mock_port, "/v1/chat/completions", sse_body)
                .await;
        assert_eq!(st, 200);
        assert!(body.contains("data: [DONE]"));
        assert!(
            ttft < Duration::from_millis(90),
            "SSE first event delayed ({ttft:?})"
        );
        sse_ttft_ms.push(ttft.as_secs_f64() * 1000.0);
        sse_total_ms.push(tot.as_secs_f64() * 1000.0);
    }

    let post_load_rss_kib = read_rss_kib(pid).unwrap_or(0);
    let dir_p50 = percentile_ms(&direct_ms, 0.50);
    let dir_p95 = percentile_ms(&direct_ms, 0.95);
    let prx_p50 = percentile_ms(&proxy_ms, 0.50);
    let prx_p95 = percentile_ms(&proxy_ms, 0.95);
    let overhead_p50 = (prx_p50 - dir_p50).max(0.0);
    let ttft_p50 = percentile_ms(&sse_ttft_ms, 0.50);
    let sse_tot_p50 = percentile_ms(&sse_total_ms, 0.50);

    println!(
        "STAGE10_PERF_REPORT direct_p50_ms={dir_p50:.2} direct_p95_ms={dir_p95:.2} proxy_p50_ms={prx_p50:.2} proxy_p95_ms={prx_p95:.2} gateway_overhead_p50_ms={overhead_p50:.2} throughput_rps={throughput_rps:.1} sse_ttft_p50_ms={ttft_p50:.2} sse_total_p50_ms={sse_tot_p50:.2} idle_rss_mib={:.2} post_load_rss_mib={:.2}",
        idle_rss_kib as f64 / 1024.0,
        post_load_rss_kib as f64 / 1024.0,
    );

    mock_server.abort();
    let shut = http_request(
        daemon.control,
        "POST",
        "/api/shutdown",
        Some(&daemon.token),
        None,
    )
    .await;
    assert_eq!(shut.status, 202);
    let exit_status = daemon.child.wait().unwrap();
    assert_eq!(exit_status.code(), Some(0));
    cleanup(&home);
}
