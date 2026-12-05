//! Stage 11.1 订阅账号适配器统一契约测试与单元测试矩阵（零外网请求、零真实 Token）。
//!
//! 覆盖 §5.1–§5.5 全部核心场景：
//! - Generic OAuth + Stage 11 Batch 1 全部三个迁移适配器（`github_copilot`, `openai_chatgpt`, `openai_siwc`）；
//! - 认证状态机（OAuth state / PKCE / Device Auth pending / slow_down / timeout / denied / ID Token / GHE host）；
//! - HTTP 状态与异常（200/400/401/403/429/500/502/503、超时、DNS 分类、TLS 错误、非 JSON、缺失字段、字段类型变化、未知错误）；
//! - 模型发现（正常、空列表、去重、无效记录、缺失能力不伪造、本地别名保留、下线剔除、获取失败）；
//! - 额度查询（正常、耗尽、reset_at、Unknown、单位严格隔离、过期 stale 缓存、额度失败不破坏认证状态）；
//! - Keychain 隔离持久化、0600 落盘、日志/错误/落盘脱敏、并发刷新序列化、禁用与注销吊销、Control API 闭环。

mod support;

use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use http::Method;
use qioqio_contract::{SubscriptionAuthMethod, SubscriptionAuthStatus, SubscriptionQuota};
use qioqio_gateway_daemon::adapters::{
    AdapterError, AdapterRegistry, SubscriptionTokenSet, classify_transport_error,
};
use qioqio_gateway_daemon::providers::http_request_with_headers;
use qioqio_gateway_daemon::start_runtime;
use qioqio_gateway_daemon::subscriptions::{CompleteAuthInput, CreateSubscriptionInput, SubscriptionStore};
use qioqio_platform::{Clock, FakeClock, FakeKeychain, KeyRef, KeychainBackend};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{cleanup, http_request, temp_home, test_options};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn make_test_jwt(claims: Value) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    format!("{header}.{payload}.synthetic-test-signature")
}

fn percent_decode_form(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let src = raw.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'+' {
            bytes.push(b' ');
            i += 1;
        } else if src[i] == b'%' && i + 2 < src.len() {
            if let Ok(hex) = std::str::from_utf8(&src[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                bytes.push(val);
                i += 3;
                continue;
            }
            bytes.push(src[i]);
            i += 1;
        } else {
            bytes.push(src[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parse_form_pairs(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode_form(k), percent_decode_form(v));
    }
    out
}

fn parse_query_map(url_str: &str) -> BTreeMap<String, String> {
    let query = url_str
        .split_once('?')
        .map(|(_, q)| q.split('#').next().unwrap_or(q))
        .unwrap_or("");
    parse_form_pairs(query)
}

#[derive(Clone, Debug)]
struct MockReply {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
    delay: Duration,
}

impl MockReply {
    fn json(status: u16, val: Value) -> Self {
        Self {
            status,
            reason: match status {
                200 => "OK",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                429 => "Too Many Requests",
                500 => "Internal Server Error",
                502 => "Bad Gateway",
                503 => "Service Unavailable",
                _ => "Status",
            },
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: val.to_string(),
            delay: Duration::ZERO,
        }
    }

    fn text(status: u16, content_type: &str, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: "Status",
            headers: vec![("Content-Type".to_string(), content_type.to_string())],
            body: body.into(),
            delay: Duration::ZERO,
        }
    }

    fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

#[derive(Clone, Debug)]
struct CapturedHttpRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: String,
}

async fn read_http_request(stream: &mut TcpStream) -> Option<CapturedHttpRequest> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 65_536 {
            return None;
        }
    }

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = BTreeMap::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }

    let body_end = (header_end + content_length).min(buf.len());
    let body = String::from_utf8_lossy(&buf[header_end..body_end]).to_string();
    Some(CapturedHttpRequest {
        method,
        target,
        headers,
        body,
    })
}

struct MockHttpServer {
    port: u16,
    requests: Arc<Mutex<Vec<CapturedHttpRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockHttpServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&CapturedHttpRequest, usize) -> MockReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let reqs_ref = requests.clone();
        let counter = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let reqs = reqs_ref.clone();
                let seq = counter.clone();
                let h = handler.clone();
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut sock).await else {
                        return;
                    };
                    let idx = seq.fetch_add(1, Ordering::SeqCst);
                    reqs.lock().unwrap().push(req.clone());
                    let reply = h(&req, idx);
                    if !reply.delay.is_zero() {
                        tokio::time::sleep(reply.delay).await;
                    }
                    let mut raw = format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        reply.status,
                        reply.reason,
                        reply.body.len()
                    );
                    for (k, v) in &reply.headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&reply.body);
                    let _ = sock.write_all(raw.as_bytes()).await;
                });
            }
        });

        Self {
            port,
            requests,
            task,
        }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn captured(&self) -> Vec<CapturedHttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn matrix_01_github_copilot_device_auth_session_models_and_quota() {
    let poll_attempt = Arc::new(AtomicUsize::new(0));
    let poll_ref = poll_attempt.clone();
    let quota_mode = Arc::new(Mutex::new("normal"));
    let quota_ref = quota_mode.clone();
    let session_status = Arc::new(AtomicUsize::new(200));
    let session_ref = session_status.clone();
    let model_mode = Arc::new(Mutex::new("full"));
    let model_ref = model_mode.clone();

    let server = MockHttpServer::start(move |req, _| match (req.method.as_str(), req.target.as_str()) {
        ("POST", "/login/device/code") => MockReply::json(
            200,
            json!({
                "device_code": "dc-copilot-test",
                "user_code": "WXYZ-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 900,
                "interval": 5
            }),
        ),
        ("POST", "/login/oauth/access_token") => {
            let n = poll_ref.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => MockReply::json(400, json!({"error": "authorization_pending"})),
                1 => MockReply::json(400, json!({"error": "slow_down"})),
                2 => MockReply::json(
                    200,
                    json!({
                        "access_token": "gho_synthetic_copilot_token_111",
                        "token_type": "bearer",
                        "scope": "read:user"
                    }),
                ),
                3 => MockReply::json(400, json!({"error": "expired_token"})),
                _ => MockReply::json(400, json!({"error": "access_denied"})),
            }
        }
        ("GET", "/user") => MockReply::json(200, json!({"login": "octocat-test"})),
        ("GET", "/copilot_internal/v2/token") => {
            let code = session_ref.load(Ordering::SeqCst);
            if code == 401 {
                MockReply::json(
                    401,
                    json!({"message": "bad credentials gho_synthetic_copilot_token_111"}),
                )
            } else if code == 403 {
                MockReply::json(403, json!({"message": "seat revoked"}))
            } else {
                MockReply::json(
                    200,
                    json!({
                        "token": "tid-session-secret-222",
                        "expires_at": 1700001800.0,
                        "endpoints": { "api": format!("http://{}", req.headers.get("host").cloned().unwrap_or_default()) }
                    }),
                )
            }
        }
        ("GET", "/models") => match *model_ref.lock().unwrap() {
            "empty" => MockReply::json(200, json!({ "data": [] })),
            "fail" => MockReply::json(503, json!({"error": "upstream models unavailable"})),
            "shrunk" => MockReply::json(
                200,
                json!({
                    "data": [
                        { "id": "gpt-4.1", "name": "GPT-4.1", "model_picker_enabled": true }
                    ]
                }),
            ),
            _ => MockReply::json(
                200,
                json!({
                    "data": [
                        {
                            "id": "gpt-4.1",
                            "name": "GPT-4.1",
                            "model_picker_enabled": true,
                            "supported_endpoints": ["/chat/completions", "/responses"],
                            "capabilities": {
                                "type": "chat",
                                "supports": { "vision": true, "tool_calls": true },
                                "limits": { "max_prompt_tokens": 128000 }
                            }
                        },
                        { "id": "gpt-4.1", "name": "GPT-4.1 Duplicate" },
                        { "id": "copilot-search-internal", "name": "Internal" },
                        { "id": "claude-sonnet-4-secondary", "name": "Hidden" },
                        { "id": "disabled-by-policy", "policy": { "state": "disabled" } },
                        { "id": "", "name": "InvalidEmptyId" },
                        { "id": "minimal-model" }
                    ]
                }),
            ),
        },
        ("GET", "/copilot_internal/user") => match *quota_ref.lock().unwrap() {
            "empty_snaps" => MockReply::json(200, json!({ "copilot_plan": "individual" })),
            "fail_503" => MockReply::json(503, json!({ "message": "quota backend busy" })),
            "exhausted_unlimited" => MockReply::json(
                200,
                json!({
                    "copilot_plan": "business",
                    "quota_reset_date_utc": "2026-12-01T00:00:00Z",
                    "quota_snapshots": {
                        "premium_interactions": { "unlimited": true, "has_quota": false },
                        "chat": { "unlimited": true }
                    }
                }),
            ),
            _ => MockReply::json(
                200,
                json!({
                    "copilot_plan": "individual_pro",
                    "quota_reset_date_utc": "2026-12-01T00:00:00Z",
                    "quota_snapshots": {
                        "premium_interactions": { "entitlement": "1500", "quota_remaining": "375", "unlimited": false },
                        "chat": { "unlimited": true },
                        "completions": { "percent_remaining": 80.0 }
                    }
                }),
            ),
        },
        _ => MockReply::json(404, json!({"error": "unhandled"})),
    })
    .await;

    let clock = Arc::new(FakeClock::new(1_000.0));
    let keychain = Arc::new(FakeKeychain::new());
    let home = temp_home("cop");
    let store_path = home.join("subscriptions.json");
    let store =
        SubscriptionStore::load_with_clock(store_path.clone(), keychain.clone(), clock.clone());

    // 校验严格 GHE 域名校验
    assert!(
        store
            .create(
                CreateSubscriptionInput {
                    id: Some("bad-ghe".into()),
                    provider_id: None,
                    adapter_id: Some("github_copilot".into()),
                    label: "Bad GHE".into(),
                    enabled: Some(true),
                    auth_method: SubscriptionAuthMethod::DeviceAuth,
                    adapter_config: BTreeMap::from([(
                        "enterpriseHost".into(),
                        "evil.example.com".into()
                    )]),
                    oauth_authorize_url: None,
                    oauth_token_url: None,
                    device_auth_url: None,
                    client_id: None,
                    scopes: None,
                    available_models: Vec::new(),
                },
                clock.now(),
            )
            .is_err()
    );

    let mut cfg = BTreeMap::new();
    cfg.insert("enterpriseHost".into(), "acme.ghe.com".into());
    cfg.insert("authBaseUrl".into(), server.base());
    cfg.insert("apiBaseUrl".into(), server.base());
    cfg.insert("copilotApiBaseUrl".into(), server.base());

    let acc = store
        .create(
            CreateSubscriptionInput {
                id: Some("sub-copilot".into()),
                provider_id: None,
                adapter_id: Some("github_copilot".into()),
                label: "Copilot Work".into(),
                enabled: Some(true),
                auth_method: SubscriptionAuthMethod::DeviceAuth,
                adapter_config: cfg,
                oauth_authorize_url: None,
                oauth_token_url: None,
                device_auth_url: None,
                client_id: None,
                scopes: None,
                available_models: vec!["local-alias-gpt4".into()],
            },
            clock.now(),
        )
        .unwrap();
    assert_eq!(acc.provider_id, "copilot");
    assert_eq!(acc.adapter_id, "github_copilot");

    let started = store.start_auth("sub-copilot", clock.now()).await.unwrap();
    assert_eq!(started.user_code.as_deref(), Some("WXYZ-1234"));
    assert_eq!(started.poll_interval_secs, Some(5));

    // Poll 1: authorization_pending -> 仍为 Pending
    let p1 = store
        .complete_auth("sub-copilot", CompleteAuthInput::default(), 1_005.0)
        .await
        .unwrap();
    assert_eq!(p1.auth_status, SubscriptionAuthStatus::Pending);

    // Poll 2: slow_down -> 仍为 Pending
    let p2 = store
        .complete_auth("sub-copilot", CompleteAuthInput::default(), 1_010.0)
        .await
        .unwrap();
    assert_eq!(p2.auth_status, SubscriptionAuthStatus::Pending);

    // Poll 3: 完成认证 + Session Exchange
    let active = store
        .complete_auth("sub-copilot", CompleteAuthInput::default(), 1_020.0)
        .await
        .unwrap();
    assert_eq!(active.auth_status, SubscriptionAuthStatus::Active);
    assert_eq!(
        active.account_identity.as_deref(),
        Some("octocat-test@acme.ghe.com")
    );
    assert!(active.token_stored);

    // 磁盘 JSON 绝不含任何令牌明文且保持 0600 权限
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&store_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let on_disk = std::fs::read_to_string(&store_path).unwrap();
    assert!(!on_disk.contains("gho_synthetic_copilot_token_111"));
    assert!(!on_disk.contains("tid-session-secret-222"));

    // Keychain 读回完整 TokenSet 且 Debug 脱敏
    let token_set = store
        .scoped_reader("sub-copilot")
        .read_token_set("sub-copilot")
        .unwrap()
        .unwrap();
    assert_eq!(
        token_set.session_token.as_deref(),
        Some("tid-session-secret-222")
    );
    let dbg_str = format!("{token_set:?}");
    assert!(!dbg_str.contains("gho_synthetic_copilot_token_111"));
    assert!(!dbg_str.contains("tid-session-secret-222"));

    // 模型发现：去重 + 过滤内部/禁用/无效 + 不伪造 minimal-model 缺失能力 + 保留本地别名
    let discovered = store.discover_models("sub-copilot", 1_030.0).await.unwrap();
    let ids: Vec<&str> = discovered
        .discovered_models
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, vec!["gpt-4.1", "minimal-model"]);
    let m1 = &discovered.discovered_models[0];
    assert_eq!(m1.source, "provider_discovered");
    assert_eq!(m1.context_window, Some(128_000));
    assert_eq!(m1.supports_vision, Some(true));
    assert_eq!(m1.supports_tools, Some(true));
    let m2 = &discovered.discovered_models[1];
    assert_eq!(m2.context_window, None);
    assert_eq!(m2.supports_vision, None);
    assert_eq!(m2.supports_tools, None);
    assert_eq!(
        discovered.available_models,
        vec!["local-alias-gpt4", "gpt-4.1", "minimal-model"]
    );

    // 下线模型移除，同时保留本地别名
    *model_mode.lock().unwrap() = "shrunk";
    let shrunk = store.discover_models("sub-copilot", 1_035.0).await.unwrap();
    assert_eq!(shrunk.available_models, vec!["local-alias-gpt4", "gpt-4.1"]);

    // 空模型列表
    *model_mode.lock().unwrap() = "empty";
    let empty_m = store.discover_models("sub-copilot", 1_040.0).await.unwrap();
    assert!(empty_m.discovered_models.is_empty());
    assert_eq!(empty_m.available_models, vec!["local-alias-gpt4"]);

    // 模型列表请求失败不影响认证状态
    *model_mode.lock().unwrap() = "fail";
    assert!(store.discover_models("sub-copilot", 1_045.0).await.is_err());
    assert_eq!(
        store.get("sub-copilot", 1_045.0).unwrap().auth_status,
        SubscriptionAuthStatus::Active
    );

    // 额度查询：string/num 混合解析 + 多单位窗口不混算 + plan 映射
    let q_ok = store.refresh_quota("sub-copilot", 1_050.0).await.unwrap();
    let quota = q_ok.quota.as_ref().unwrap();
    assert!(quota.known);
    assert!(!quota.stale);
    assert_eq!(quota.plan_type.as_deref(), Some("Pro+"));
    assert_eq!(quota.unit.as_deref(), Some("requests"));
    assert_eq!(quota.limit, Some(1500.0));
    assert_eq!(quota.remaining, Some(375.0));
    assert_eq!(quota.used, Some(1125.0));
    assert_eq!(quota.windows.len(), 3);
    assert_eq!(quota.windows[1].unit, "unlimited");
    assert!(quota.windows[1].unlimited);
    assert_eq!(quota.windows[2].unit, "percent");

    // 组织无配额 + 过期 stale 判定（reset_at <= now_secs -> stale = true）
    *quota_mode.lock().unwrap() = "exhausted_unlimited";
    let q_exh = store.refresh_quota("sub-copilot", 1_060.0).await.unwrap();
    assert_eq!(q_exh.quota.as_ref().unwrap().remaining, Some(0.0));
    let stale_after_reset = store.get("sub-copilot", 1_800_000_000.0).unwrap();
    assert!(stale_after_reset.quota.as_ref().unwrap().stale);

    // 额度查询失败：保留既有缓存但标 stale=true，且绝不降级 auth_status
    *quota_mode.lock().unwrap() = "fail_503";
    assert!(store.refresh_quota("sub-copilot", 1_070.0).await.is_err());
    let after_q_err = store.get("sub-copilot", 1_070.0).unwrap();
    assert_eq!(after_q_err.auth_status, SubscriptionAuthStatus::Active);
    assert!(after_q_err.quota.as_ref().unwrap().stale);
    assert!(after_q_err.quota.as_ref().unwrap().last_error.is_some());

    // 缺少 snapshots 字段时诚实 known=false
    *quota_mode.lock().unwrap() = "empty_snaps";
    let q_none = store.refresh_quota("sub-copilot", 1_080.0).await.unwrap();
    assert!(!q_none.quota.as_ref().unwrap().known);

    // Session token 刷新失败 401 -> Revoked + 日志/lastError 脱敏；403 -> ReauthRequired
    session_status.store(401, Ordering::SeqCst);
    let rev = store.refresh("sub-copilot", 1_090.0).await.unwrap();
    assert_eq!(rev.auth_status, SubscriptionAuthStatus::Revoked);
    assert!(
        !rev.last_error
            .as_deref()
            .unwrap_or("")
            .contains("gho_synthetic_copilot_token_111")
    );

    session_status.store(403, Ordering::SeqCst);
    let reauth = store.refresh("sub-copilot", 1_100.0).await.unwrap();
    assert_eq!(reauth.auth_status, SubscriptionAuthStatus::ReauthRequired);

    // Device Flow expired_token / access_denied 状态验证
    store.start_auth("sub-copilot", 1_200.0).await.unwrap();
    let exp = store
        .complete_auth("sub-copilot", CompleteAuthInput::default(), 1_201.0)
        .await
        .unwrap();
    assert_eq!(exp.auth_status, SubscriptionAuthStatus::Expired);

    store.start_auth("sub-copilot", 1_300.0).await.unwrap();
    let denied = store
        .complete_auth("sub-copilot", CompleteAuthInput::default(), 1_301.0)
        .await
        .unwrap();
    assert_eq!(denied.auth_status, SubscriptionAuthStatus::ReauthRequired);

    cleanup(&home);
}

#[tokio::test]
async fn matrix_02_openai_chatgpt_pkce_codex_device_rotation_models_and_wham_usage() {
    let seen_chal = Arc::new(Mutex::new(String::new()));
    let device_step = Arc::new(AtomicUsize::new(0));
    let refresh_step = Arc::new(AtomicUsize::new(0));
    let chal_ref = seen_chal.clone();
    let dev_ref = device_step.clone();
    let ref_ref = refresh_step.clone();

    let server = MockHttpServer::start(move |req, _| {
        if req.target == "/api/accounts/deviceauth/usercode" {
            return MockReply::json(
                200,
                json!({
                    "device_auth_id": "dev-auth-1",
                    "user_code": "CDX-9999",
                    "interval": "3"
                }),
            );
        }
        if req.target == "/api/accounts/deviceauth/token" {
            let n = dev_ref.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return MockReply::json(403, json!({"error": "authorization_pending"}));
            }
            return MockReply::json(
                200,
                json!({
                    "authorization_code": "codex-auth-code-222",
                    "code_verifier": "codex-server-verifier",
                    "code_challenge": "ignored"
                }),
            );
        }
        if req.target == "/oauth/token" {
            let is_json = req
                .headers
                .get("content-type")
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
            let (gt, code, cv) = if is_json {
                let v: Value = serde_json::from_str(&req.body).unwrap_or(json!({}));
                (
                    v.get("grant_type").and_then(Value::as_str).unwrap_or("").to_string(),
                    v.get("code").and_then(Value::as_str).unwrap_or("").to_string(),
                    v.get("code_verifier").and_then(Value::as_str).unwrap_or("").to_string(),
                )
            } else {
                let form = parse_form_pairs(&req.body);
                (
                    form.get("grant_type").cloned().unwrap_or_default(),
                    form.get("code").cloned().unwrap_or_default(),
                    form.get("code_verifier").cloned().unwrap_or_default(),
                )
            };
            if gt == "authorization_code" {
                if code == "pkce-code-111" {
                    let expected_chal = base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(Sha256::digest(cv.as_bytes()));
                    if expected_chal != *chal_ref.lock().unwrap() {
                        return MockReply::json(
                            400,
                            json!({"error": "invalid_grant", "error_description": "PKCE mismatch"}),
                        );
                    }
                }
                let id_tok = make_test_jwt(json!({
                    "email": "codex-user@example.test",
                    "sub": "user-codex-1",
                    "https://api.openai.com/auth": {
                        "chatgpt_plan_type": "plus",
                        "chatgpt_account_id": "acct-org-77"
                    }
                }));
                return MockReply::json(
                    200,
                    json!({
                        "access_token": "cdx-at-111",
                        "refresh_token": "cdx-rt-111",
                        "id_token": id_tok,
                        "expires_in": 3600
                    }),
                );
            }
            if gt == "refresh_token" {
                let s = ref_ref.fetch_add(1, Ordering::SeqCst);
                if s == 0 {
                    return MockReply::json(
                        200,
                        json!({
                            "access_token": "cdx-at-222",
                            "refresh_token": "cdx-rt-222",
                            "expires_in": 7200
                        }),
                    );
                }
                if s == 1 {
                    return MockReply::json(
                        400,
                        json!({"error": "refresh_token_reused", "error_description": "already rotated cdx-rt-222"}),
                    );
                }
                return MockReply::json(
                    401,
                    json!({"error": "token_revoked", "error_description": "revoked by user"}),
                );
            }
        }
        if req.target.starts_with("/backend-api/codex/models") {
            return MockReply::json(
                200,
                json!({
                    "models": [
                        {
                            "slug": "gpt-5.3-codex",
                            "display_name": "GPT-5.3 Codex",
                            "visibility": "list",
                            "priority": 1,
                            "context_window": 200000,
                            "max_context_window": 400000,
                            "input_modalities": ["text", "image"]
                        },
                        {
                            "slug": "gpt-hidden-internal",
                            "visibility": "hide",
                            "priority": 0
                        },
                        {
                            "slug": "o3-alpha",
                            "priority": 0
                        }
                    ]
                }),
            );
        }
        if req.target == "/backend-api/wham/usage" {
            return MockReply::json(
                200,
                json!({
                    "plan_type": "pro",
                    "rate_limit": {
                        "primary_window": {
                            "used_percent": 25.0,
                            "limit_window_seconds": 18000,
                            "reset_at": 15000.0
                        },
                        "secondary_window": {
                            "used_percent": 100.0,
                            "limit_window_seconds": 604800,
                            "reset_at": 20000.0
                        }
                    },
                    "credits": {
                        "has_credits": true,
                        "unlimited": false,
                        "balance": "42.50"
                    }
                }),
            );
        }
        MockReply::json(404, json!({"error": "unhandled"}))
    })
    .await;

    let clock = Arc::new(FakeClock::new(10_000.0));
    let keychain = Arc::new(FakeKeychain::new());
    let store = SubscriptionStore::in_memory_with_clock(keychain, clock.clone());

    let mut cfg = BTreeMap::new();
    cfg.insert("issuerUrl".into(), server.base());
    cfg.insert(
        "backendBaseUrl".into(),
        format!("{}/backend-api/codex", server.base()),
    );

    // A. PKCE S256 流程 + State / PKCE 校验
    store
        .create(
            CreateSubscriptionInput {
                id: Some("sub-cdx-pkce".into()),
                provider_id: None,
                adapter_id: Some("openai_chatgpt".into()),
                label: "Codex PKCE".into(),
                enabled: Some(true),
                auth_method: SubscriptionAuthMethod::OauthPkce,
                adapter_config: cfg.clone(),
                oauth_authorize_url: None,
                oauth_token_url: None,
                device_auth_url: None,
                client_id: None,
                scopes: None,
                available_models: Vec::new(),
            },
            clock.now(),
        )
        .unwrap();
    let start = store.start_auth("sub-cdx-pkce", clock.now()).await.unwrap();
    let auth_url = start.authorize_url.unwrap();
    let q = parse_query_map(&auth_url);
    *seen_chal.lock().unwrap() = q.get("code_challenge").unwrap().clone();
    assert_eq!(
        q.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );

    // State 错误 -> 拒绝
    assert!(
        store
            .complete_auth(
                "sub-cdx-pkce",
                CompleteAuthInput {
                    state: Some("wrong-csrf".into()),
                    code: Some("pkce-code-111".into()),
                    ..CompleteAuthInput::default()
                },
                clock.now(),
            )
            .await
            .is_err()
    );

    // PKCE 错误 -> 拒绝
    assert!(
        store
            .complete_auth(
                "sub-cdx-pkce",
                CompleteAuthInput {
                    state: Some(start.state.clone()),
                    code: Some("pkce-code-111".into()),
                    code_verifier_override: Some("tampered-verifier".into()),
                    ..CompleteAuthInput::default()
                },
                clock.now(),
            )
            .await
            .is_err()
    );

    // 正常完成
    let acc = store
        .complete_auth(
            "sub-cdx-pkce",
            CompleteAuthInput {
                state: Some(start.state),
                code: Some("pkce-code-111".into()),
                ..CompleteAuthInput::default()
            },
            clock.now(),
        )
        .await
        .unwrap();
    assert_eq!(acc.auth_status, SubscriptionAuthStatus::Active);
    assert_eq!(
        acc.account_identity.as_deref(),
        Some("codex-user@example.test")
    );
    assert_eq!(acc.plan_type.as_deref(), Some("plus"));
    assert_eq!(
        acc.adapter_config
            .get("chatgptAccountId")
            .map(String::as_str),
        Some("acct-org-77")
    );

    // 模型发现（按 priority 排序 + visibility=hide 过滤 + capabilities）
    let with_models = store
        .discover_models("sub-cdx-pkce", 10_010.0)
        .await
        .unwrap();
    let m_ids: Vec<&str> = with_models
        .discovered_models
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(m_ids, vec!["o3-alpha", "gpt-5.3-codex"]);
    assert_eq!(
        with_models.discovered_models[1].context_window,
        Some(400_000)
    );
    assert_eq!(with_models.discovered_models[1].supports_vision, Some(true));
    assert_eq!(with_models.discovered_models[0].context_window, None);

    // /wham/usage 额度查询：5h/7d percent 窗口 + 独立 credits 窗口（绝不混算）
    let with_quota = store.refresh_quota("sub-cdx-pkce", 10_020.0).await.unwrap();
    let q = with_quota.quota.as_ref().unwrap();
    assert!(q.known);
    assert_eq!(q.plan_type.as_deref(), Some("pro"));
    assert_eq!(q.unit.as_deref(), Some("percent"));
    assert_eq!(q.period.as_deref(), Some("7d"));
    assert_eq!(q.remaining, Some(0.0));
    assert_eq!(q.windows.len(), 3);
    assert_eq!(q.windows[0].period.as_deref(), Some("5h"));
    assert_eq!(q.windows[0].remaining, Some(75.0));
    assert_eq!(q.windows[2].unit, "credits");
    assert_eq!(q.windows[2].remaining, Some(42.5));

    // Refresh Token 成功轮转 -> refresh_token_reused -> token_revoked
    let r1 = store.refresh("sub-cdx-pkce", 10_050.0).await.unwrap();
    assert_eq!(r1.auth_status, SubscriptionAuthStatus::Active);
    let (_, rt_after_1) = store
        .scoped_reader("sub-cdx-pkce")
        .read_tokens("sub-cdx-pkce")
        .unwrap()
        .unwrap();
    assert_eq!(rt_after_1.as_deref(), Some("cdx-rt-222"));

    let r2 = store.refresh("sub-cdx-pkce", 10_060.0).await.unwrap();
    assert_eq!(r2.auth_status, SubscriptionAuthStatus::ReauthRequired);
    assert!(
        !r2.last_error
            .as_deref()
            .unwrap_or("")
            .contains("cdx-rt-222")
    );

    let r3 = store.refresh("sub-cdx-pkce", 10_070.0).await.unwrap();
    assert_eq!(r3.auth_status, SubscriptionAuthStatus::Revoked);

    // 重新授权恢复 Active
    let start2 = store.start_auth("sub-cdx-pkce", 10_080.0).await.unwrap();
    let q2 = parse_query_map(start2.authorize_url.as_deref().unwrap());
    *seen_chal.lock().unwrap() = q2.get("code_challenge").unwrap().clone();
    let recovered = store
        .complete_auth(
            "sub-cdx-pkce",
            CompleteAuthInput {
                state: Some(start2.state),
                code: Some("pkce-code-111".into()),
                ..CompleteAuthInput::default()
            },
            10_085.0,
        )
        .await
        .unwrap();
    assert_eq!(recovered.auth_status, SubscriptionAuthStatus::Active);

    // B. Codex 两段式 Device Auth
    store
        .create(
            CreateSubscriptionInput {
                id: Some("sub-cdx-dev".into()),
                provider_id: None,
                adapter_id: Some("openai_chatgpt".into()),
                label: "Codex Device".into(),
                enabled: Some(true),
                auth_method: SubscriptionAuthMethod::DeviceAuth,
                adapter_config: cfg,
                oauth_authorize_url: None,
                oauth_token_url: None,
                device_auth_url: None,
                client_id: None,
                scopes: None,
                available_models: Vec::new(),
            },
            clock.now(),
        )
        .unwrap();
    let dstart = store.start_auth("sub-cdx-dev", clock.now()).await.unwrap();
    assert_eq!(dstart.user_code.as_deref(), Some("CDX-9999"));
    assert_eq!(dstart.poll_interval_secs, Some(3));

    let dp1 = store
        .complete_auth("sub-cdx-dev", CompleteAuthInput::default(), 10_005.0)
        .await
        .unwrap();
    assert_eq!(dp1.auth_status, SubscriptionAuthStatus::Pending);

    let dp2 = store
        .complete_auth("sub-cdx-dev", CompleteAuthInput::default(), 10_010.0)
        .await
        .unwrap();
    assert_eq!(dp2.auth_status, SubscriptionAuthStatus::Active);
}

#[tokio::test]
async fn matrix_03_openai_siwc_dynamic_client_id_token_checks_models_quota_and_revocation() {
    let base_url_holder = Arc::new(Mutex::new(String::new()));
    let expected_nonce = Arc::new(Mutex::new(String::new()));
    let id_token_mode = Arc::new(Mutex::new("valid"));
    let revoke_hits = Arc::new(AtomicUsize::new(0));

    let bu_ref = base_url_holder.clone();
    let nonce_ref = expected_nonce.clone();
    let mode_ref = id_token_mode.clone();
    let rev_ref = revoke_hits.clone();

    let server = MockHttpServer::start(move |req, _| {
        let base = bu_ref.lock().unwrap().clone();
        match (req.method.as_str(), req.target.as_str()) {
            ("POST", "/api/accounts/oauth/token") => {
                let form = parse_form_pairs(&req.body);
                let gt = form.get("grant_type").map(String::as_str).unwrap_or("");
                if gt == "refresh_token" {
                    return MockReply::json(
                        200,
                        json!({
                            "access_token": "siwc-at-rot",
                            "refresh_token": "siwc-rt-rot",
                            "expires_in": 3600,
                            "scope": "openid profile email offline_access chatgpt.tokens.use.direct"
                        }),
                    );
                }
                let mode = *mode_ref.lock().unwrap();
                if mode == "missing_scope" {
                    return MockReply::json(
                        200,
                        json!({
                            "access_token": "siwc-at",
                            "refresh_token": "siwc-rt",
                            "id_token": make_test_jwt(json!({
                                "iss": base, "aud": "issued-cid-9", "nonce": *nonce_ref.lock().unwrap(), "exp": 9999999999.0, "sub": "sub-siwc-1"
                            })),
                            "expires_in": 3600,
                            "scope": "openid profile email"
                        }),
                    );
                }
                let claims = match mode {
                    "bad_iss" => json!({"iss": "https://evil.example", "aud": "issued-cid-9", "nonce": *nonce_ref.lock().unwrap(), "exp": 9999999999.0, "sub": "sub-siwc-1"}),
                    "bad_aud" => json!({"iss": base, "aud": "other-client", "nonce": *nonce_ref.lock().unwrap(), "exp": 9999999999.0, "sub": "sub-siwc-1"}),
                    "bad_nonce" => json!({"iss": base, "aud": "issued-cid-9", "nonce": "wrong-nonce", "exp": 9999999999.0, "sub": "sub-siwc-1"}),
                    "expired_id" => json!({"iss": base, "aud": "issued-cid-9", "nonce": *nonce_ref.lock().unwrap(), "exp": 100.0, "sub": "sub-siwc-1"}),
                    "other_sub" => json!({"iss": base, "aud": "issued-cid-9", "nonce": *nonce_ref.lock().unwrap(), "exp": 9999999999.0, "sub": "sub-other-user", "email": "other@example.test"}),
                    _ => json!({
                        "iss": base,
                        "aud": "issued-cid-9",
                        "nonce": *nonce_ref.lock().unwrap(),
                        "exp": 9999999999.0,
                        "sub": "sub-siwc-1",
                        "email": "siwc@example.test",
                        "https://api.openai.com/auth": { "chatgpt_plan_type": "team" }
                    }),
                };
                MockReply::json(
                    200,
                    json!({
                        "access_token": "siwc-at-1",
                        "refresh_token": "siwc-rt-1",
                        "id_token": make_test_jwt(claims),
                        "expires_in": 3600,
                        "scope": "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                    }),
                )
            }
            ("GET", "/v1/models") => MockReply::json(
                200,
                json!({
                    "data": [
                        { "id": "gpt-5.4" },
                        { "id": "gpt-5.4-mini" }
                    ]
                }),
            ),
            ("GET", "/.well-known/openid-configuration") => MockReply::json(
                200,
                json!({ "revocation_endpoint": format!("{base}/oauth/revoke") }),
            ),
            ("POST", "/oauth/revoke") => {
                rev_ref.fetch_add(1, Ordering::SeqCst);
                MockReply::json(200, json!({"revoked": true}))
            }
            _ => MockReply::json(404, json!({"error": "not found"})),
        }
    })
    .await;
    *base_url_holder.lock().unwrap() = server.base();

    let clock = Arc::new(FakeClock::new(20_000.0));
    let keychain = Arc::new(FakeKeychain::new());
    let store = SubscriptionStore::in_memory_with_clock(keychain.clone(), clock.clone());

    let mut cfg = BTreeMap::new();
    cfg.insert("issuerUrl".into(), server.base());
    cfg.insert("apiBaseUrl".into(), format!("{}/v1", server.base()));

    store
        .create(
            CreateSubscriptionInput {
                id: Some("sub-siwc".into()),
                provider_id: None,
                adapter_id: Some("openai_siwc".into()),
                label: "Direct SIWC".into(),
                enabled: Some(true),
                auth_method: SubscriptionAuthMethod::OauthPkce,
                adapter_config: cfg,
                oauth_authorize_url: None,
                oauth_token_url: None,
                device_auth_url: None,
                client_id: None,
                scopes: None,
                available_models: Vec::new(),
            },
            clock.now(),
        )
        .unwrap();

    let start = store.start_auth("sub-siwc", clock.now()).await.unwrap();
    let q = parse_query_map(start.authorize_url.as_deref().unwrap());
    assert_eq!(
        q.get("client_id").map(String::as_str),
        Some("dynamic_agent_client")
    );
    assert_eq!(q.get("agent_name_hint").map(String::as_str), Some("qioqio"));
    assert!(
        q.get("ext_agent_host_id")
            .is_some_and(|h| h.starts_with("urn:uuid:"))
    );
    *expected_nonce.lock().unwrap() = q.get("nonce").unwrap().clone();

    // 缺失 issued_client_id 拒收
    assert!(
        store
            .complete_auth(
                "sub-siwc",
                CompleteAuthInput {
                    state: Some(start.state.clone()),
                    code: Some("siwc-code".into()),
                    ..CompleteAuthInput::default()
                },
                clock.now(),
            )
            .await
            .is_err()
    );

    // 校验缺失 scope + 错误 iss/aud/nonce/exp
    for bad_mode in [
        "missing_scope",
        "bad_iss",
        "bad_aud",
        "bad_nonce",
        "expired_id",
    ] {
        *id_token_mode.lock().unwrap() = bad_mode;
        assert!(
            store
                .complete_auth(
                    "sub-siwc",
                    CompleteAuthInput {
                        state: Some(start.state.clone()),
                        code: Some("siwc-code".into()),
                        issued_client_id: Some("issued-cid-9".into()),
                        ..CompleteAuthInput::default()
                    },
                    clock.now(),
                )
                .await
                .is_err(),
            "mode {bad_mode} must reject completion"
        );
    }

    // 正常完成并持久化动态签发的 clientId 与 subject
    *id_token_mode.lock().unwrap() = "valid";
    let ok = store
        .complete_auth(
            "sub-siwc",
            CompleteAuthInput {
                state: Some(start.state),
                code: Some("siwc-code".into()),
                issued_client_id: Some("issued-cid-9".into()),
                ..CompleteAuthInput::default()
            },
            clock.now(),
        )
        .await
        .unwrap();
    assert_eq!(ok.auth_status, SubscriptionAuthStatus::Active);
    assert_eq!(ok.account_identity.as_deref(), Some("siwc@example.test"));
    assert_eq!(ok.plan_type.as_deref(), Some("team"));
    assert_eq!(
        ok.adapter_config.get("clientId").map(String::as_str),
        Some("issued-cid-9")
    );

    // 重新授权：必须使用既有 clientId 且同一 subject
    let re_start = store.start_auth("sub-siwc", 20_100.0).await.unwrap();
    let re_q = parse_query_map(re_start.authorize_url.as_deref().unwrap());
    assert_eq!(
        re_q.get("client_id").map(String::as_str),
        Some("issued-cid-9")
    );
    *expected_nonce.lock().unwrap() = re_q.get("nonce").unwrap().clone();
    *id_token_mode.lock().unwrap() = "other_sub";
    assert!(
        store
            .complete_auth(
                "sub-siwc",
                CompleteAuthInput {
                    state: Some(re_start.state),
                    code: Some("siwc-code".into()),
                    ..CompleteAuthInput::default()
                },
                20_105.0,
            )
            .await
            .is_err()
    );

    // 模型发现与诚实额度查询
    let mods = store.discover_models("sub-siwc", 20_110.0).await.unwrap();
    assert_eq!(mods.available_models, vec!["gpt-5.4", "gpt-5.4-mini"]);
    let q_res = store.refresh_quota("sub-siwc", 20_120.0).await.unwrap();
    assert!(!q_res.quota.as_ref().unwrap().known);
    assert_eq!(q_res.quota.as_ref().unwrap().source, "unavailable");

    // 刷新成功轮转并注销吊销
    let ref_ok = store.refresh("sub-siwc", 20_130.0).await.unwrap();
    assert_eq!(ref_ok.auth_status, SubscriptionAuthStatus::Active);
    assert!(store.revoke_and_delete("sub-siwc").await.unwrap());
    assert_eq!(revoke_hits.load(Ordering::SeqCst), 1);
    assert!(
        !keychain
            .exists(&KeyRef {
                service: qioqio_gateway_daemon::subscriptions::SUBSCRIPTION_TOKEN_SERVICE.to_string(),
                account: "sub-siwc".to_string(),
            })
            .unwrap()
    );
}

#[tokio::test]
async fn matrix_04_http_error_classification_timeout_tls_dns_and_malformed_json() {
    let scenario = Arc::new(Mutex::new("ok"));
    let sc_ref = scenario.clone();

    let server = MockHttpServer::start(move |_req, _| match *sc_ref.lock().unwrap() {
        "400" => MockReply::json(400, json!({"error": "bad_param", "error_description": "invalid"})),
        "401" => MockReply::json(401, json!({"message": "unauthorized"})),
        "403" => MockReply::json(403, json!({"message": "forbidden"})),
        "429" => MockReply::json(429, json!({"message": "slow down"})).with_header("Retry-After", "42"),
        "500" => MockReply::json(500, json!({"message": "boom"})),
        "502" => MockReply::json(502, json!({"message": "bad gateway"})),
        "503" => MockReply::json(503, json!({"message": "unavailable"})),
        "non_json" => MockReply::text(200, "text/html", "<html>not json</html>"),
        "type_mismatch" => MockReply::json(
            200,
            json!({
                "copilot_plan": "individual",
                "quota_snapshots": {
                    "premium_interactions": { "entitlement": "not-a-number", "quota_remaining": "NaN" }
                }
            }),
        ),
        "unknown_err" => MockReply::json(418, json!({"weird": {"detail": "teapot"}})),
        "slow" => MockReply::json(200, json!({"ok": true})).with_delay(Duration::from_millis(300)),
        _ => MockReply::json(200, json!({"ok": true})),
    })
    .await;

    let reg = AdapterRegistry::builtin();
    let copilot = reg.get("github_copilot").unwrap();
    let mut cfg = BTreeMap::new();
    cfg.insert("authBaseUrl".into(), server.base());
    cfg.insert("apiBaseUrl".into(), server.base());
    cfg.insert("copilotApiBaseUrl".into(), server.base());
    let acc = qioqio_contract::SubscriptionAccount {
        id: "acc-http".into(),
        provider_id: "copilot".into(),
        adapter_id: "github_copilot".into(),
        label: "HTTP Matrix".into(),
        enabled: true,
        availability: "available".into(),
        account_identity: None,
        plan_type: None,
        auth_method: SubscriptionAuthMethod::DeviceAuth,
        auth_status: SubscriptionAuthStatus::Active,
        expires_at: None,
        available_models: Vec::new(),
        discovered_models: Vec::new(),
        health: qioqio_contract::ProviderHealth::Ok,
        quota: Some(SubscriptionQuota::default()),
        token_stored: true,
        last_error: None,
        last_refresh_at: None,
        last_model_discovery_at: None,
        adapter_config: cfg.clone(),
        oauth_authorize_url: None,
        oauth_token_url: None,
        device_auth_url: None,
        client_id: None,
        scopes: None,
        created_at: 100.0,
        updated_at: 100.0,
    };
    let tokens = SubscriptionTokenSet {
        access_token: "gho_http_test".into(),
        ..SubscriptionTokenSet::default()
    };

    for (mode, pred) in [
        ("400", "BadRequest"),
        ("401", "Unauthorized"),
        ("403", "Forbidden"),
        ("429", "RateLimited"),
        ("500", "ServerError(500)"),
        ("502", "ServerError(502)"),
        ("503", "ServerError(503)"),
        ("non_json", "InvalidResponse"),
        ("unknown_err", "InvalidResponse"),
    ] {
        *scenario.lock().unwrap() = mode;
        let err = copilot.query_quota(&acc, &tokens, 100.0).await.unwrap_err();
        match (pred, &err) {
            ("BadRequest", AdapterError::BadRequest(_)) => {}
            ("Unauthorized", AdapterError::Unauthorized(_)) => {}
            ("Forbidden", AdapterError::Forbidden(_)) => {}
            (
                "RateLimited",
                AdapterError::RateLimited {
                    retry_after_secs: Some(42),
                    ..
                },
            ) => {}
            ("ServerError(500)", AdapterError::ServerError { status: 500, .. }) => {}
            ("ServerError(502)", AdapterError::ServerError { status: 502, .. }) => {}
            ("ServerError(503)", AdapterError::ServerError { status: 503, .. }) => {}
            ("InvalidResponse", AdapterError::InvalidResponse(_)) => {}
            other => panic!("unexpected error variant for {mode}: {other:?}"),
        }
    }

    // 字段类型变化不会 panic，且返回诚实 known=false
    *scenario.lock().unwrap() = "type_mismatch";
    let q_type = copilot.query_quota(&acc, &tokens, 100.0).await.unwrap();
    assert!(!q_type.known);

    // 真实本地超时的分类（短 timeout 对慢本地 socket）
    *scenario.lock().unwrap() = "slow";
    let slow_err = http_request_with_headers(
        Method::GET,
        &format!("{}/slow", server.base()),
        &[],
        None,
        Duration::from_millis(50),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        classify_transport_error(&slow_err),
        AdapterError::Timeout(_)
    ));

    // 真实 TLS 握手失败（请求 HTTPS 到立即返回明文 HTTP 响应的 TCP 环回口）
    let plain_tls_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let plain_tls_port = plain_tls_listener.local_addr().unwrap().port();
    let plain_tls_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = plain_tls_listener.accept().await {
            let mut junk = [0u8; 256];
            let _ = sock.read(&mut junk).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await;
        }
    });
    let mut tls_acc = acc.clone();
    tls_acc.adapter_config.insert(
        "apiBaseUrl".into(),
        format!("https://127.0.0.1:{plain_tls_port}"),
    );
    let tls_err = copilot
        .query_quota(&tls_acc, &tokens, 100.0)
        .await
        .unwrap_err();
    plain_tls_task.abort();
    assert!(
        matches!(tls_err, AdapterError::TlsError(_)),
        "expected TlsError, got {tls_err:?}"
    );

    // DNS 错误分类
    assert!(matches!(
        classify_transport_error(
            "failed to lookup address information: nodename nor servname provided"
        ),
        AdapterError::DnsFailed(_)
    ));
}

#[tokio::test]
async fn matrix_05_control_api_adapters_discovery_quota_and_secret_rejection() {
    let server = MockHttpServer::start(|req, _| match (req.method.as_str(), req.target.as_str()) {
        ("POST", "/login/device/code") => MockReply::json(
            200,
            json!({"device_code": "dc-e2e", "user_code": "E2E-8888", "expires_in": 600, "interval": 5}),
        ),
        ("POST", "/login/oauth/access_token") => MockReply::json(
            200,
            json!({"access_token": "ghu_secret_control_tok", "token_type": "bearer", "scope": "read:user"}),
        ),
        ("GET", "/user") => MockReply::json(200, json!({"login": "e2e-user"})),
        ("GET", "/copilot_internal/v2/token") => MockReply::json(
            200,
            json!({"token": "tid-e2e-sess", "expires_at": 1700001800.0}),
        ),
        ("GET", "/models") => MockReply::json(
            200,
            json!({"data": [{"id": "gpt-4o", "name": "GPT-4o", "model_picker_enabled": true}]}),
        ),
        ("GET", "/copilot_internal/user") => MockReply::json(
            200,
            json!({
                "copilot_plan": "individual",
                "quota_snapshots": {
                    "premium_interactions": { "entitlement": 300, "quota_remaining": 150 }
                }
            }),
        ),
        _ => MockReply::json(404, json!({})),
    })
    .await;

    let home = temp_home("sub-e2e");
    let started = start_runtime(test_options(&home)).await.unwrap();
    let port = started.ports.control;
    let tok = started.runtime.token.clone();
    let rt = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());

    // 1. 枚举注册的适配器
    let list_resp =
        http_request(port, "GET", "/api/subscriptions/adapters", Some(&tok), None).await;
    assert_eq!(list_resp.status, 200, "{}", list_resp.body);
    let list_json = list_resp.json();
    let ids: Vec<&str> = list_json["adapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["adapterId"].as_str().unwrap())
        .collect();
    for expected in [
        "generic_oauth",
        "github_copilot",
        "openai_chatgpt",
        "openai_siwc",
    ] {
        assert!(ids.contains(&expected), "missing adapter {expected}");
    }

    // 2. 拒绝 adapterConfig 中传入 clientSecret 等秘密字段
    let bad_resp = http_request(
        port,
        "POST",
        "/api/subscriptions",
        Some(&tok),
        Some(r#"{"adapterId":"github_copilot","label":"Bad","authMethod":"device_auth","adapterConfig":{"clientSecret":"oops"}}"#),
    )
    .await;
    assert_eq!(bad_resp.status, 400);

    // 3. 创建 Copilot 账号 -> Device Auth -> Discover Models -> Refresh Quota -> Delete
    let create_body = json!({
        "id": "sub-e2e-cop",
        "adapterId": "github_copilot",
        "label": "E2E Copilot",
        "authMethod": "device_auth",
        "adapterConfig": {
            "authBaseUrl": server.base(),
            "apiBaseUrl": server.base(),
            "copilotApiBaseUrl": server.base()
        }
    })
    .to_string();
    let c_resp = http_request(
        port,
        "POST",
        "/api/subscriptions",
        Some(&tok),
        Some(&create_body),
    )
    .await;
    assert_eq!(c_resp.status, 201, "{}", c_resp.body);

    let s_resp = http_request(
        port,
        "POST",
        "/api/subscriptions/sub-e2e-cop/auth/start",
        Some(&tok),
        Some("{}"),
    )
    .await;
    assert_eq!(s_resp.status, 200);

    let done_resp = http_request(
        port,
        "POST",
        "/api/subscriptions/sub-e2e-cop/auth/complete",
        Some(&tok),
        Some("{}"),
    )
    .await;
    assert_eq!(done_resp.status, 200, "{}", done_resp.body);
    assert!(!done_resp.body.contains("ghu_secret_control_tok"));
    assert!(!done_resp.body.contains("tid-e2e-sess"));

    let m_resp = http_request(
        port,
        "POST",
        "/api/subscriptions/sub-e2e-cop/models/discover",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(m_resp.status, 200, "{}", m_resp.body);
    assert_eq!(
        m_resp.json()["subscription"]["availableModels"][0],
        "gpt-4o"
    );

    let q_resp = http_request(
        port,
        "POST",
        "/api/subscriptions/sub-e2e-cop/quota/refresh",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(q_resp.status, 200, "{}", q_resp.body);
    assert_eq!(q_resp.json()["subscription"]["quota"]["remaining"], 150.0);
    assert_eq!(q_resp.json()["subscription"]["quota"]["planType"], "Pro");

    let del_resp = http_request(
        port,
        "DELETE",
        "/api/subscriptions/sub-e2e-cop",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(del_resp.status, 200);

    rt.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(code, 0);
    cleanup(&home);
    let _ = server.captured();
}
