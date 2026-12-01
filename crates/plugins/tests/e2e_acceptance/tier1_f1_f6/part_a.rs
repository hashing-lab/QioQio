use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use qioqio_core::{
    CoreError, HarnessPlugin, InMemoryBlackboardStore, LlmProvider, Tool, ToolCallId,
    ToolCallNext, ToolCallSpec, ToolOutput,
};
use qioqio_llm::{FailoverConfig, FailoverProviderPool, MockLlmProvider, RateLimitTracker};
use qioqio_plugins::{SafetyGuardConfig, SafetyGuardPlugin};
use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetProxyConfig,
    ScopedNetworkPolicy,
};
use qioqio_tools::ReadTool;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::common::{
    b64, base_llm_request, make_plugin_ctx, send_proxy_request, split_http_response,
    spawn_toggleable_http_server,
};

#[test]
fn t1_f1_01_harness_policy_block_prefix_constant_matches_spec() {
    assert_eq!(
        HARNESS_POLICY_BLOCK_PREFIX,
        "[HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]"
    );
    assert!(HARNESS_POLICY_BLOCK_NOTE.contains("NOT target WAF/server error"));
    assert!(HARNESS_POLICY_BLOCK_NOTE.contains("Do not attempt bypass"));
}

#[tokio::test]
async fn t1_f1_02_scoped_net_proxy_domain_denial_carries_prefix_and_note() {
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["allowed.local".to_owned()],
        allowed_cidrs: vec!["0.0.0.0/0".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut rx = proxy.subscribe_blocked();

    let resp = send_proxy_request(
        proxy.port(),
        &format!("CONNECT evil.invalid:443 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
    )
    .await;
    let (head, body) = split_http_response(&resp);
    assert!(head.starts_with("HTTP/1.1 403"), "got {resp}");
    assert!(body.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(body.contains(HARNESS_POLICY_BLOCK_NOTE));

    let ev = rx.recv().await.unwrap();
    assert_eq!(ev.target, "evil.invalid:443");
    assert!(ev.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn t1_f1_03_m10_path_guard_blocked_read_returns_prefix() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(".env"), "SECRET_KEY=abc123\n").unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(dir.path(), bb);
    let m10 = SafetyGuardPlugin::default();
    let read_tool = Arc::new(ReadTool::new());
    let tc = tctx.clone();

    let err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": ".env"})),
            ToolCallNext::new(move |c| {
                let rt = Arc::clone(&read_tool);
                let tc = tc.clone();
                Box::pin(async move { rt.execute(c.arguments, &tc).await })
            }),
        )
        .await
        .unwrap_err();
    match err {
        CoreError::SafetyViolation(msg) => {
            assert!(msg.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "got: {msg}");
        }
        other => panic!("expected SafetyViolation, got {other:?}"),
    }
}

#[tokio::test]
async fn t1_f1_04_m10_bash_policy_denial_includes_prefix_and_note() {
    let dir = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(dir.path(), bb);
    let m10 = SafetyGuardPlugin::new(
        SafetyGuardConfig {
            denied_command_patterns: vec![r"\bforbidden_cmd\b".to_owned()],
            ..Default::default()
        },
        None,
    );

    let err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "bash_pty",
                json!({"command": "forbidden_cmd --flag"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ran")) })),
        )
        .await
        .unwrap_err();
    match err {
        CoreError::SafetyViolation(msg) => {
            assert!(msg.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "got: {msg}");
            assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "got: {msg}");
        }
        other => panic!("expected SafetyViolation, got {other:?}"),
    }
}

#[tokio::test]
async fn t1_f1_05_m10_fail_closed_hitl_rejection_carries_prefix() {
    let dir = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(dir.path(), bb);
    let m10 = SafetyGuardPlugin::new(SafetyGuardConfig::default(), None);

    let err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "bash_pty",
                json!({"command": "rm -rf target"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ran")) })),
        )
        .await
        .unwrap_err();
    match err {
        CoreError::HookBlocked { reason, .. } => {
            assert!(reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "got: {reason}");
            assert!(reason.contains(HARNESS_POLICY_BLOCK_NOTE), "got: {reason}");
        }
        other => panic!("expected HookBlocked, got {other:?}"),
    }
}

#[tokio::test]
async fn t1_f2_01_allowlisted_http_get_succeeds_through_proxy() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(flag).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default(),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let resp = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/ok HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200"), "got {resp}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn t1_f2_02_per_domain_token_bucket_shapes_and_rejects_excess_backlog() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(flag).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(5.0)
            .with_qps_burst(2),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let started = Instant::now();
    for i in 0..4 {
        let resp = send_proxy_request(
            proxy.port(),
            &format!(
                "GET http://127.0.0.1:{}/p{i} HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
                srv_addr.port()
            ),
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 200"), "got {resp}");
    }
    assert!(started.elapsed() >= Duration::from_millis(350));
    assert_eq!(hits.load(Ordering::SeqCst), 4);

    let tight = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(0.02)
            .with_qps_burst(1),
    )
    .await
    .unwrap();
    let tight_auth = b64(&format!("qioqio:{}", tight.token()));
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {tight_auth}\r\n\r\n",
        srv_addr.port()
    );
    assert!(send_proxy_request(tight.port(), &req).await.starts_with("HTTP/1.1 200"));
    let second = send_proxy_request(tight.port(), &req).await;
    assert!(second.starts_with("HTTP/1.1 429"), "got {second}");
    assert!(second.contains("Retry-After:"));
}

#[tokio::test]
async fn t1_f2_03_circuit_breaker_opens_on_502_threshold() {
    let return_502 = Arc::new(AtomicBool::new(true));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(return_502).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_circuit_breaker(2, 250),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut rx = proxy.subscribe_blocked();
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );

    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    let ev = rx.recv().await.unwrap();
    assert!(ev.reason.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));

    let fast_fail = send_proxy_request(proxy.port(), &req).await;
    assert!(fast_fail.starts_with("HTTP/1.1 503"), "got {fast_fail}");
    assert!(fast_fail.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn t1_f2_04_plaintext_http_receives_x_harness_session_header() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, _, captured) = spawn_toggleable_http_server(flag).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_session_header("sess-e2e-42"),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    let resp = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/hdr HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200"));
    let raw = captured.lock().unwrap()[0].clone();
    assert!(raw.contains("X-Harness-Session: sess-e2e-42\r\n"), "got {raw}");
}

#[tokio::test]
async fn t1_f2_05_no_auto_scope_creep_on_redirect_or_link_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://evil.invalid/steal\r\nLink: <http://127.0.0.1:9999/>; rel=next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    });

    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    let r1 = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/redir HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(r1.starts_with("HTTP/1.1 302"));

    let r2 = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://evil.invalid/steal HTTP/1.1\r\nHost: evil.invalid\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head2, body2) = split_http_response(&r2);
    assert!(head2.starts_with("HTTP/1.1 403"));
    assert!(body2.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
}

#[test]
fn t1_f3_01_rate_limit_tracker_default_zeroed() {
    let tracker = RateLimitTracker::default();
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 0);
    assert!(!tracker.is_rate_limited(1));
}

#[tokio::test]
async fn t1_f3_02_failover_pool_increments_429_counters() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "p-t1",
        vec![primary.clone(), backup.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(10),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));

    primary.push_rate_limit("429 p");
    backup.push_rate_limit("429 b");
    assert!(pool.complete(base_llm_request("m")).await.is_err());
    assert_eq!(tracker.consecutive_429(), 2);
    assert_eq!(tracker.total_429(), 2);
}

#[tokio::test]
async fn t1_f3_03_recovery_resets_consecutive_keeps_total_429() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "p-t2",
        vec![primary.clone(), backup.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(10),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));

    primary.push_rate_limit("429 p");
    backup.push_rate_limit("429 b");
    assert!(pool.complete(base_llm_request("m")).await.is_err());
    tokio::time::sleep(Duration::from_millis(20)).await;

    primary.push_rate_limit("429 p2");
    backup.push_text("ok");
    let ok = pool.complete(base_llm_request("m")).await.unwrap();
    assert_eq!(ok.content, "ok");
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 3);
}

#[tokio::test]
async fn t1_f3_04_non_429_503_fails_over_without_inflating_429() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));
    let pool = FailoverProviderPool::from_providers(
        "p-503",
        vec![primary.clone(), backup.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    primary.push_transient_error("503 service unavailable");
    backup.push_text("backup ok");
    let ok = pool.complete(base_llm_request("m")).await.unwrap();
    assert_eq!(ok.content, "backup ok");
    assert_eq!(pool.rate_limit_tracker().total_429(), 0);
    assert_eq!(pool.rate_limit_tracker().consecutive_429(), 0);
}

#[tokio::test]
async fn t1_f3_05_rate_limit_tracker_shared_across_threads() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "p-shared",
        vec![primary],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));
    assert!(Arc::ptr_eq(&pool.rate_limit_tracker(), &tracker));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let t = pool.rate_limit_tracker();
        handles.push(tokio::spawn(async move {
            for _ in 0..10 {
                t.observe_429();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(tracker.total_429(), 40);
    assert_eq!(tracker.consecutive_429(), 40);
}
