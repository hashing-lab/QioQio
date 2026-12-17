//! End-to-end integration tests for `ExtensionResearchBroker` Control API routes
//! and scoped extension privilege isolation.

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;

use support::{
    ArcRuntime, StartedPorts, cleanup, http_request, http_request_with_headers, temp_home,
};

struct Running {
    rt: ArcRuntime,
    ports: StartedPorts,
    token: String,
    home: PathBuf,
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
    let started = qioqio_gateway_daemon::start_runtime(support::test_options(&home))
        .await
        .expect("daemon start");
    let rt = ArcRuntime(started.runtime.clone());
    let ports = StartedPorts {
        control: started.ports.control,
        frontend: started.ports.frontend,
        mitm: started.ports.mitm,
    };
    let join = tokio::spawn(started.run_until_shutdown());
    let token =
        std::fs::read_to_string(home.join("runtime/router/state/control-api-token")).unwrap();
    Running {
        rt,
        ports,
        token: token.trim().to_string(),
        home,
        join,
    }
}

async fn stop(running: Running) {
    running.rt.0.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), running.join)
        .await
        .expect("graceful stop within 10s")
        .expect("main loop join")
        .expect("graceful run");
    assert_eq!(code, 0);
    cleanup(&running.home);
}

async fn pair_extension(running: &Running, origin: &str) -> String {
    let start_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/start",
        None,
        Some(r#"{"extensionName":"QioQio Research Test","browserHint":"Chrome"}"#),
        &[("Origin", origin)],
    )
    .await;
    assert_eq!(start_res.status, 200, "{}", start_res.body);
    let started = start_res.json();
    let pair_id = started["pairId"].as_str().unwrap().to_string();
    let poll_secret = started["pollSecret"].as_str().unwrap().to_string();

    let approve_res = http_request(
        running.port(),
        "POST",
        "/api/extension/pair/approve",
        Some(running.token()),
        Some(&json!({ "pairId": pair_id }).to_string()),
    )
    .await;
    assert_eq!(approve_res.status, 200, "{}", approve_res.body);

    let poll_res = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/pair/poll",
        None,
        Some(&json!({ "pairId": pair_id, "pollSecret": poll_secret }).to_string()),
        &[("Origin", origin)],
    )
    .await;
    assert_eq!(poll_res.status, 200, "{}", poll_res.body);
    poll_res.json()["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn research_broker_offline_fast_fail_and_status() {
    let running = boot("research-offline").await;
    let ext_origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";

    // Initially unpaired and offline.
    let status = http_request(
        running.port(),
        "GET",
        "/api/v1/research/extension-status",
        Some(running.token()),
        None,
    )
    .await;
    assert_eq!(status.status, 200, "{}", status.body);
    let sj = status.json();
    assert_eq!(sj["paired"], false);
    assert_eq!(sj["online"], false);
    assert_eq!(sj["researchEnabled"], false);
    assert_eq!(sj["pendingTasks"], 0);
    assert_eq!(sj["inFlightTasks"], 0);

    // Submitting a task when offline must fail fast (< 1s) with 503 extension_offline.
    let start = Instant::now();
    let resp = http_request(
        running.port(),
        "POST",
        "/api/v1/research/browser-tasks",
        Some(running.token()),
        Some(
            &json!({
                "kind": "page_extract",
                "url": "https://example.com/article",
                "timeoutMs": 30_000,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 503, "{}", resp.body);
    assert_eq!(resp.json()["code"], "extension_offline");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "offline fast-fail took too long: {:?}",
        start.elapsed()
    );

    // Pair extension, send heartbeat with researchEnabled=false -> still 503 fast-fail.
    let scoped_token = pair_extension(&running, ext_origin).await;
    let disabled_claim = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/research/tasks/claim",
        Some(&scoped_token),
        Some(&json!({ "waitMs": 200, "researchEnabled": false }).to_string()),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(disabled_claim.status, 200, "{}", disabled_claim.body);
    assert!(disabled_claim.json()["task"].is_null());

    let status2 = http_request(
        running.port(),
        "GET",
        "/api/v1/research/extension-status",
        Some(running.token()),
        None,
    )
    .await;
    let sj2 = status2.json();
    assert_eq!(sj2["paired"], true);
    assert_eq!(sj2["online"], true);
    assert_eq!(sj2["researchEnabled"], false);

    let resp2 = http_request(
        running.port(),
        "POST",
        "/api/v1/research/browser-tasks",
        Some(running.token()),
        Some(
            &json!({
                "kind": "serp_search",
                "query": "rust tokio notify",
                "engine": "duckduckgo",
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(resp2.status, 503, "{}", resp2.body);
    assert_eq!(resp2.json()["code"], "extension_offline");

    stop(running).await;
}

#[tokio::test]
async fn research_broker_claim_complete_roundtrip_and_human_action_passthrough() {
    let running = boot("research-roundtrip").await;
    let ext_origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
    let scoped_token = pair_extension(&running, ext_origin).await;

    // Seed initial heartbeat so submitter sees extension online & enabled;
    // ensure forbidden "antigravity" is stripped from activeWebAiSites.
    let seed = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/research/tasks/claim",
        Some(&scoped_token),
        Some(
            &json!({
                "waitMs": 100,
                "researchEnabled": true,
                "activeWebAiSites": ["perplexity", "deepseek", "antigravity", "agy"],
                "capabilities": ["serp_search", "page_extract", "web_ai_query"],
            })
            .to_string(),
        ),
        &[("Origin", ext_origin)],
    )
    .await;
    assert_eq!(seed.status, 200, "{}", seed.body);

    let st = http_request(
        running.port(),
        "GET",
        "/api/v1/research/extension-status",
        Some(running.token()),
        None,
    )
    .await
    .json();
    assert_eq!(st["paired"], true);
    assert_eq!(st["online"], true);
    assert_eq!(st["researchEnabled"], true);
    assert_eq!(st["activeWebAiSites"], json!(["perplexity", "deepseek"]));

    // 1. End-to-end long-poll wakeup + large (>1 MiB, <4 MiB) sanitized completion roundtrip.
    let port = running.port();
    let ext_token_clone = scoped_token.clone();
    let worker = tokio::spawn(async move {
        let claim = http_request_with_headers(
            port,
            "POST",
            "/api/extension/research/tasks/claim",
            Some(&ext_token_clone),
            Some(&json!({ "waitMs": 5_000, "researchEnabled": true }).to_string()),
            &[("Origin", ext_origin)],
        )
        .await;
        assert_eq!(claim.status, 200, "{}", claim.body);
        let task = claim.json()["task"].clone();
        let task_id = task["taskId"].as_str().unwrap().to_string();
        assert_eq!(task["kind"], "serp_search");
        assert_eq!(task["engine"], "google");
        assert_eq!(task["query"], "qioqio deep research");

        // Build >1.2 MiB markdown payload with control chars to verify 4 MiB cap + sanitization.
        let large_md = format!("# Results\x00\u{200B}\n{}", "a".repeat(1_250_000));
        let complete = http_request_with_headers(
            port,
            "POST",
            &format!("/api/extension/research/tasks/{task_id}/complete"),
            Some(&ext_token_clone),
            Some(
                &json!({
                    "status": "ok",
                    "finalUrl": "https://www.google.com/search?q=qioqio",
                    "title": "Google\x07 Search",
                    "markdown": large_md,
                    "hits": [
                        {
                            "title": "Docs\x00",
                            "url": "https://docs.rs/tokio",
                            "snippet": "Async runtime\u{202E}",
                        }
                    ],
                    "citations": [
                        {
                            "title": "Tokio",
                            "url": "https://tokio.rs",
                        }
                    ]
                })
                .to_string(),
            ),
            &[("Origin", ext_origin)],
        )
        .await;
        assert_eq!(complete.status, 200, "{}", complete.body);
        assert_eq!(complete.json()["ok"], true);
        assert_eq!(complete.json()["taskId"], task_id);
    });

    tokio::time::sleep(Duration::from_millis(80)).await;
    let submit = http_request(
        running.port(),
        "POST",
        "/api/v1/research/browser-tasks",
        Some(running.token()),
        Some(
            &json!({
                "kind": "serp_search",
                "query": "qioqio deep research",
                "engine": "google",
                "maxResults": 5,
                "timeoutMs": 10_000,
            })
            .to_string(),
        ),
    )
    .await;
    worker.await.unwrap();

    assert_eq!(submit.status, 200, "{}", submit.body);
    let body = submit.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["kind"], "serp_search");
    assert_eq!(body["title"], "Google Search");
    assert!(!body["markdown"].as_str().unwrap().contains('\0'));
    assert!(!body["markdown"].as_str().unwrap().contains('\u{200B}'));
    assert!(body["markdown"].as_str().unwrap().len() > 1_200_000);
    assert_eq!(body["hits"][0]["title"], "Docs");
    assert_eq!(body["hits"][0]["snippet"], "Async runtime");
    assert_eq!(body["citations"][0]["url"], "https://tokio.rs");

    // 2. Honest human_action_required passthrough (never bypassed).
    let ext_token_clone2 = scoped_token.clone();
    let challenge_worker = tokio::spawn(async move {
        let claim = http_request_with_headers(
            port,
            "POST",
            "/api/extension/research/tasks/claim",
            Some(&ext_token_clone2),
            Some(&json!({ "waitMs": 5_000, "researchEnabled": true }).to_string()),
            &[("Origin", ext_origin)],
        )
        .await;
        let task_id = claim.json()["task"]["taskId"].as_str().unwrap().to_string();
        let complete = http_request_with_headers(
            port,
            "POST",
            &format!("/api/extension/research/tasks/{task_id}/complete"),
            Some(&ext_token_clone2),
            Some(
                &json!({
                    "status": "human_action_required",
                    "finalUrl": "https://example.com/verify",
                    "title": "Just a moment...",
                    "challenge": {
                        "kind": "challenge",
                        "url": "https://example.com/verify",
                        "tabId": 77,
                    }
                })
                .to_string(),
            ),
            &[("Origin", ext_origin)],
        )
        .await;
        assert_eq!(complete.status, 200, "{}", complete.body);
    });

    tokio::time::sleep(Duration::from_millis(80)).await;
    let challenge_res = http_request(
        running.port(),
        "POST",
        "/api/v1/research/browser-tasks",
        Some(running.token()),
        Some(
            &json!({
                "kind": "page_extract",
                "url": "https://example.com/verify",
                "timeoutMs": 10_000,
            })
            .to_string(),
        ),
    )
    .await;
    challenge_worker.await.unwrap();

    assert_eq!(challenge_res.status, 200, "{}", challenge_res.body);
    let cj = challenge_res.json();
    assert_eq!(cj["status"], "human_action_required");
    assert_eq!(cj["challenge"]["kind"], "challenge");
    assert_eq!(cj["challenge"]["url"], "https://example.com/verify");
    assert_eq!(cj["challenge"]["tabId"], 77);

    stop(running).await;
}

#[tokio::test]
async fn research_broker_enforces_domain_intranet_antigravity_and_scope_guards() {
    let running = boot("research-guards").await;
    let ext_origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
    let other_origin = "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let scoped_token = pair_extension(&running, ext_origin).await;

    // 1. Antigravity rejection (webAiSite and URL) -> 403.
    for payload in [
        json!({ "kind": "web_ai_query", "query": "test", "webAiSite": "antigravity" }),
        json!({ "kind": "web_ai_query", "query": "test", "webAiSite": "agy" }),
        json!({ "kind": "page_extract", "url": "https://antigravity.google/app" }),
    ] {
        let res = http_request(
            running.port(),
            "POST",
            "/api/v1/research/browser-tasks",
            Some(running.token()),
            Some(&payload.to_string()),
        )
        .await;
        assert_eq!(res.status, 403, "payload={payload}, body={}", res.body);
        assert_eq!(res.json()["code"], "antigravity_forbidden");
        assert_eq!(res.json()["requiresApproval"], false);
    }

    // 2. Hard-blocked intranet / loopback / cloud-metadata / non-HTTP URLs -> 403.
    for blocked_url in [
        "http://127.0.0.1:18082/api/health",
        "http://localhost:8080/",
        "http://[::1]/",
        "http://10.0.0.1/secret",
        "http://172.16.0.1/",
        "http://192.168.1.10/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.100.100.200/latest/meta-data/",
        "http://metadata.google.internal/",
        "chrome://settings",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hi",
    ] {
        let res = http_request(
            running.port(),
            "POST",
            "/api/v1/research/browser-tasks",
            Some(running.token()),
            Some(&json!({ "kind": "page_extract", "url": blocked_url }).to_string()),
        )
        .await;
        assert_eq!(res.status, 403, "url={blocked_url}, body={}", res.body);
        assert_eq!(res.json()["requiresApproval"], false);
    }

    // 3. High-sensitivity domains & billing/security paths -> 403 sensitive_domain_blocked with requiresApproval=true.
    for sensitive_url in [
        "https://wiki.corp/docs",
        "https://mail.google.com/mail/",
        "https://console.aws.amazon.com/",
        "https://vault.bitwarden.com/",
        "https://online.bankofamerica.com/",
        "https://www.paypal.com/",
        "https://github.com/settings/tokens",
        "https://example.com/billing",
    ] {
        let res = http_request(
            running.port(),
            "POST",
            "/api/v1/research/browser-tasks",
            Some(running.token()),
            Some(&json!({ "kind": "page_extract", "url": sensitive_url }).to_string()),
        )
        .await;
        assert_eq!(res.status, 403, "url={sensitive_url}, body={}", res.body);
        let j = res.json();
        assert_eq!(j["code"], "sensitive_domain_blocked");
        assert_eq!(j["requiresApproval"], true);
    }

    // 4. Scoped extension credential privilege isolation.
    // Extension credential MUST NOT access /api/v1/research/* or management routes.
    for (method, path, body) in [
        (
            "POST",
            "/api/v1/research/browser-tasks",
            Some(r#"{"kind":"page_extract","url":"https://example.com"}"#),
        ),
        ("GET", "/api/v1/research/extension-status", None),
        ("GET", "/api/providers", None),
        ("GET", "/api/schedules", None),
    ] {
        let res = http_request_with_headers(
            running.port(),
            method,
            path,
            Some(&scoped_token),
            body,
            &[("Origin", ext_origin)],
        )
        .await;
        assert_eq!(
            res.status, 401,
            "scoped extension credential must be rejected on {method} {path}: {}",
            res.body
        );
    }

    // Scoped extension token presented without Origin cannot masquerade as management token.
    let no_origin_scoped = http_request(
        running.port(),
        "GET",
        "/api/v1/research/extension-status",
        Some(&scoped_token),
        None,
    )
    .await;
    assert_eq!(no_origin_scoped.status, 401);

    // Wrong extension Origin presenting scoped token is rejected.
    let wrong_origin = http_request_with_headers(
        running.port(),
        "POST",
        "/api/extension/research/tasks/claim",
        Some(&scoped_token),
        Some(r#"{"waitMs":100}"#),
        &[("Origin", other_origin)],
    )
    .await;
    assert_eq!(wrong_origin.status, 401);

    // Non-extension caller (even with management token) cannot hit extension-only claim/complete routes.
    let mgmt_claim = http_request(
        running.port(),
        "POST",
        "/api/extension/research/tasks/claim",
        Some(running.token()),
        Some(r#"{"waitMs":100}"#),
    )
    .await;
    assert_eq!(mgmt_claim.status, 403);

    let mgmt_complete = http_request(
        running.port(),
        "POST",
        "/api/extension/research/tasks/rtask-none/complete",
        Some(running.token()),
        Some(r#"{"status":"ok"}"#),
    )
    .await;
    assert_eq!(mgmt_complete.status, 403);

    stop(running).await;
}
