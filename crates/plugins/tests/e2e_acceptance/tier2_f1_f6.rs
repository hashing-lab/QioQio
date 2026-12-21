use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, CoreError, CoreResult, HarnessPlugin, InMemoryBlackboardStore, LlmProvider, SessionId,
    Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_llm::{FailoverConfig, FailoverProviderPool, MockLlmProvider, RateLimitTracker};
use qioqio_plugins::{SafetyGuardConfig, SafetyGuardPlugin, ensure_policy_block_prefix};
use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetProxyConfig,
    ScopedNetworkPolicy,
};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use qioqio_tools::{
    MuxBackendKind, MuxConfig, MuxSessionManager, ReadTool, SpawnSubagentTool, SubagentDelegate,
    SubagentOutcome, SubagentRequest, TestTamperKind, ToolError, detect_test_assertion_tampering,
    detect_tmux, load_workspace_rules, match_rules_for_path, parse_rule_doc,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

use super::common::{
    b64, base_llm_request, make_plugin_ctx, send_proxy_request, split_http_response,
    spawn_toggleable_http_server,
};

struct PassThroughDelegate {
    seen: std::sync::Mutex<Vec<SubagentRequest>>,
}

impl PassThroughDelegate {
    fn new() -> Self {
        Self {
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SubagentDelegate for PassThroughDelegate {
    async fn spawn(&self, ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        if ctx.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        self.seen.lock().unwrap().push(req);
        Ok(SubagentOutcome {
            summary: "ok".to_owned(),
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: 1,
            used_tokens: 10,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        })
    }
}

#[test]
fn t2_f1_01_empty_denial_reason_still_carries_prefix_at_offset_0() {
    let msg = format_harness_policy_block("");
    assert!(msg.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE));
}

#[test]
fn t2_f1_02_ensure_policy_block_prefix_wraps_once_without_double_prefixing() {
    let wrapped = ensure_policy_block_prefix("raw denial");
    assert!(wrapped.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(wrapped.contains("raw denial"));

    let already = format!("{HARNESS_POLICY_BLOCK_PREFIX} already prefixed");
    let once = ensure_policy_block_prefix(&already);
    assert_eq!(once, already);
    assert_eq!(once.matches(HARNESS_POLICY_BLOCK_PREFIX).count(), 1);
}

#[tokio::test]
async fn t2_f1_03_proxy_metadata_get_returns_403_with_prefix_at_byte_0() {
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec!["0.0.0.0/0".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let resp = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://169.254.169.254/latest/meta-data HTTP/1.1\r\nHost: 169.254.169.254\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head, body) = split_http_response(&resp);
    assert!(head.starts_with("HTTP/1.1 403"));
    assert_eq!(body.find(HARNESS_POLICY_BLOCK_PREFIX), Some(0));
}

#[cfg(unix)]
#[tokio::test]
async fn t2_f1_04_m10_symlink_escape_returns_prefix_at_offset_0() {
    let parent = TempDir::new().unwrap();
    let ws = parent.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let outside = parent.path().join("outside.txt");
    fs::write(&outside, "SECRET").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("sym_out.txt")).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(&ws, bb);
    let m10 = SafetyGuardPlugin::default();
    let rt = Arc::new(ReadTool::new());
    let tc = tctx.clone();
    let err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "sym_out.txt"})),
            ToolCallNext::new(move |c| {
                let rt = Arc::clone(&rt);
                let tc = tc.clone();
                Box::pin(async move { rt.execute(c.arguments, &tc).await })
            }),
        )
        .await
        .unwrap_err();
    match err {
        CoreError::SafetyViolation(msg) => {
            assert_eq!(msg.find(HARNESS_POLICY_BLOCK_PREFIX), Some(0), "got: {msg}");
        }
        other => panic!("expected SafetyViolation, got {other:?}"),
    }
}

#[tokio::test]
async fn t2_f1_05_m10_hitl_rejection_for_require_approval_tool_preserves_prefix() {
    let ws = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (pctx, tctx) = make_plugin_ctx(ws.path(), bb);
    let mut cfg = SafetyGuardConfig::default();
    cfg.require_approval_tools.insert("write".to_owned());
    let m10 = SafetyGuardPlugin::new(cfg, None);

    let err = m10
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "write",
                json!({"path": "note.txt", "content": "hi"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) })),
        )
        .await
        .unwrap_err();
    match err {
        CoreError::HookBlocked { reason, .. } => {
            assert_eq!(reason.find(HARNESS_POLICY_BLOCK_PREFIX), Some(0), "got: {reason}");
        }
        other => panic!("expected HookBlocked, got {other:?}"),
    }
}

#[tokio::test]
async fn t2_f2_01_qps_burst_1_rejects_second_immediate_while_distinct_bucket_succeeds() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv1, hits1, _) = spawn_toggleable_http_server(flag.clone()).await;

    // Bind a distinct loopback target for a separate rate-limit bucket:
    // prefer 127.0.0.2 (deterministic IPv4 literal, no DNS ambiguity); fall back to localhost if unavailable.
    let (srv2_host, srv2_port, srv2_hits) = if let Ok(listener2) = TcpListener::bind("127.0.0.2:0").await {
        let port = listener2.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener2.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                    .await;
            }
        });
        ("127.0.0.2", port, hits)
    } else {
        let listener2 = TcpListener::bind("localhost:0").await.unwrap();
        let port = listener2.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener2.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                    .await;
            }
        });
        ("localhost", port, hits)
    };

    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec!["localhost".to_owned()],
            allowed_cidrs: vec![
                "127.0.0.0/8".parse().unwrap(),
                "::1/128".parse().unwrap(),
            ],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(0.02)
            .with_qps_burst(1),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let req1 = format!(
        "GET http://127.0.0.1:{}/a HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv1.port(),
        srv1.port()
    );
    assert!(send_proxy_request(proxy.port(), &req1).await.starts_with("HTTP/1.1 200"));
    assert_eq!(hits1.load(Ordering::SeqCst), 1);
    let blocked = send_proxy_request(proxy.port(), &req1).await;
    assert!(blocked.starts_with("HTTP/1.1 429"), "got {blocked}");
    assert_eq!(hits1.load(Ordering::SeqCst), 1);

    // Distinct host/bucket succeeds with 200 OK and actually hits srv2
    let req2 = format!(
        "GET http://{srv2_host}:{srv2_port}/b HTTP/1.1\r\nHost: {srv2_host}:{srv2_port}\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
    );
    let resp2 = send_proxy_request(proxy.port(), &req2).await;
    assert!(resp2.starts_with("HTTP/1.1 200"), "expected 200 OK for distinct bucket, got: {resp2}");
    assert!(srv2_hits.load(Ordering::SeqCst) >= 1, "expected srv2 hits >= 1");
}

#[tokio::test]
async fn t2_f2_02_circuit_breaker_stays_closed_at_threshold_minus_1_then_opens_at_threshold() {
    let return_502 = Arc::new(AtomicBool::new(true));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(return_502).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_circuit_breaker(3, 150),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );

    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    // At threshold - 1 (2 failures), 3rd request still reaches origin!
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // 4th fast-fails 503 without hitting origin
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 503"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn t2_f2_03_half_open_probe_retrips_on_502_and_resets_on_200() {
    let return_502 = Arc::new(AtomicBool::new(true));
    let (srv_addr, _, _) = spawn_toggleable_http_server(Arc::clone(&return_502)).await;
    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_circuit_breaker(2, 100),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );

    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 503"));

    // Cooldown expires -> half-open 502 re-trips immediately on 1 failure
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 503"));

    // Cooldown expires again -> 200 resets breaker
    return_502.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(send_proxy_request(proxy.port(), &req).await.starts_with("HTTP/1.1 200"));
}

#[tokio::test]
async fn t2_f2_04_empty_session_header_omitted_and_crlf_stripped_overwrites_spoof() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, _, captured) = spawn_toggleable_http_server(flag).await;

    let blank_proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_session_header("  \r\n\0 "),
    )
    .await
    .unwrap();
    let b_auth = b64(&format!("qioqio:{}", blank_proxy.token()));
    let r1 = send_proxy_request(
        blank_proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {b_auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(r1.starts_with("HTTP/1.1 200"));
    assert!(!captured.lock().unwrap()[0].to_ascii_lowercase().contains("x-harness-session:"));

    let crlf_proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_session_header("abc\r\nX-Evil: 1\0"),
    )
    .await
    .unwrap();
    let c_auth = b64(&format!("qioqio:{}", crlf_proxy.token()));
    let r2 = send_proxy_request(
        crlf_proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Harness-Session: spoof\r\nProxy-Authorization: Basic {c_auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(r2.starts_with("HTTP/1.1 200"));
    let raw2 = captured.lock().unwrap()[1].clone();
    assert!(!raw2.contains("spoof"));
    assert!(raw2.contains("X-Harness-Session: abcX-Evil: 1\r\n"));
}

#[tokio::test]
async fn t2_f2_05_redirect_to_metadata_never_added_to_allowlist() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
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
            "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(r1.starts_with("HTTP/1.1 302"));
    let r2 = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://169.254.169.254/latest HTTP/1.1\r\nHost: 169.254.169.254\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head2, body2) = split_http_response(&r2);
    assert!(head2.starts_with("HTTP/1.1 403"));
    assert!(body2.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
}

#[test]
fn t2_f3_01_rate_limit_tracker_threshold_boundary_and_reset() {
    let t = RateLimitTracker::new();
    t.observe_429();
    t.observe_429();
    assert!(!t.is_rate_limited(3));
    t.observe_429();
    assert!(t.is_rate_limited(3));
    t.reset();
    assert_eq!(t.consecutive_429(), 0);
    assert!(!t.is_rate_limited(3));
}

#[test]
fn t2_f3_02_total_429_accumulates_across_multiple_resets_without_underflow() {
    let t = RateLimitTracker::new();
    t.reset();
    t.observe_429();
    t.observe_429();
    t.reset();
    t.observe_429();
    assert_eq!(t.consecutive_429(), 1);
    assert_eq!(t.total_429(), 3);
}

#[tokio::test]
async fn t2_f3_03_interleaved_429_503_429_preserves_consecutive_count() {
    let p = Arc::new(MockLlmProvider::new("p"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "pool-int",
        vec![p.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(5),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));
    let req = base_llm_request("m");

    p.push_rate_limit("429-1");
    assert!(pool.complete(req.clone()).await.is_err());
    tokio::time::sleep(Duration::from_millis(10)).await;
    p.push_transient_error("503");
    assert!(pool.complete(req.clone()).await.is_err());
    tokio::time::sleep(Duration::from_millis(10)).await;
    p.push_rate_limit("429-2");
    assert!(pool.complete(req.clone()).await.is_err());
    assert_eq!(tracker.consecutive_429(), 2);

    tokio::time::sleep(Duration::from_millis(10)).await;
    p.push_text("ok");
    pool.complete(req).await.unwrap();
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 2);
}

#[tokio::test]
async fn t2_f3_04_exhausted_returns_clean_error_and_permanent_400_with_429_text_ignored() {
    let p = Arc::new(MockLlmProvider::new("p"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "pool-perm",
        vec![p.clone()],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));
    let req = base_llm_request("m");

    p.push_error(CoreError::Model("[permanent:400] max 429 chars".to_owned()));
    let err = pool.complete(req.clone()).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[permanent:400]")));
    assert_eq!(tracker.total_429(), 0);

    p.push_rate_limit("429");
    let exh = pool.complete(req).await.unwrap_err();
    assert!(matches!(exh, CoreError::Model(m) if m.contains("[transient:exhausted]")));
}

#[tokio::test]
async fn t2_f3_05_concurrent_multi_task_429_updates_exact() {
    let tracker = Arc::new(RateLimitTracker::new());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let t = Arc::clone(&tracker);
        handles.push(tokio::spawn(async move {
            for _ in 0..25 {
                t.observe_429();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(tracker.total_429(), 200);
    assert_eq!(tracker.consecutive_429(), 200);
}

#[tokio::test]
async fn t2_f4_01_capture_pane_nonexistent_session_returns_not_found() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    let err = mgr.capture_pane("missing", Some(10)).await.unwrap_err();
    assert!(matches!(err, ToolError::NotFound { .. }));
}

#[tokio::test]
async fn t2_f4_02_send_keys_to_killed_session_returns_error() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("s1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.kill_session("s1").await.unwrap();
    assert!(mgr.send_keys("s1", "ls", true).await.is_err());
}

#[tokio::test]
async fn t2_f4_03_capture_pane_tail_lines_0_and_99999_clamp_safely() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session(
        "s1",
        "sh -c 'echo L1; echo L2; echo L3; sleep 1'",
        ws.path(),
        &BTreeMap::new(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let zero_tail = mgr.capture_pane("s1", Some(0)).await.unwrap();
    assert!(zero_tail.lines().count() <= 1);
    let huge_tail = mgr.capture_pane("s1", Some(99_999)).await.unwrap();
    assert!(huge_tail.lines().count() <= 2000);
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t2_f4_04_duplicate_and_invalid_session_ids_rejected() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("dup", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    let dup_err = mgr
        .new_session("dup", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap_err();
    assert!(matches!(dup_err, ToolError::Conflict { .. }));

    let bad_err = mgr
        .new_session("bad:id", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap_err();
    assert!(matches!(bad_err, ToolError::InvalidInput { .. }));
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t2_f4_05_cleanup_all_removes_tmux_socket_file() {
    if !detect_tmux(Path::new("tmux")) {
        return;
    }
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            prefer_tmux: true,
            force_builtin: false,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Tmux);
    let sock = mgr.socket_path().unwrap().to_path_buf();
    mgr.new_session("c1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    assert!(sock.exists());
    mgr.cleanup_all().await.unwrap();
    assert!(!sock.exists());
}

#[test]
fn t2_f5_01_malformed_frontmatter_skips_gracefully_while_loading_siblings() {
    let broken = "---\nglobs: *.rs\nunclosed";
    assert!(parse_rule_doc(".cursor/rules/bad.mdc", broken).is_err());

    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".cursor/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("bad.mdc"), broken).unwrap();
    fs::write(dir.join("good.mdc"), "---\nglobs: *.rs\n---\nGood rule.\n").unwrap();
    let loaded = load_workspace_rules(ws.path());
    assert_eq!(loaded.len(), 1);
    assert!(loaded[0].body.contains("Good rule."));
}

#[test]
fn t2_f5_02_empty_globs_and_always_apply_false_never_matches() {
    let doc = parse_rule_doc(".cursor/rules/empty.mdc", "---\nglobs: []\nalwaysApply: false\n---\nBody\n").unwrap();
    assert!(!doc.matches_path("src/lib.rs"));
    assert!(!doc.matches_path("README.md"));
}

#[test]
fn t2_f5_03_brace_alternation_and_comma_globs_match_accurately() {
    let doc = parse_rule_doc(
        ".cursor/rules/multi.mdc",
        "---\nglobs: \"**/*.{ts,tsx}, crates/plugins/**/*.rs\"\n---\nRule\n",
    )
    .unwrap();
    let rules = vec![doc];
    assert_eq!(match_rules_for_path(&rules, "web/App.tsx").len(), 1);
    assert_eq!(match_rules_for_path(&rules, "crates/plugins/src/lib.rs").len(), 1);
    assert!(match_rules_for_path(&rules, "README.md").is_empty());
}

#[test]
fn t2_f5_04_comment_and_whitespace_edits_in_test_file_no_false_positive() {
    let old = "#[test]\nfn t() {\n    assert_eq!(1, 1);\n}\n";
    let new = "#[test]\nfn t() {\n    // updated comment\n    \n    assert_eq!(1, 1);\n}\n";
    assert!(detect_test_assertion_tampering("tests/foo.rs", old, new).is_none());
}

#[test]
fn t2_f5_05_commenting_assertion_or_removing_should_panic_triggers_tamper() {
    let old = "#[test]\n#[should_panic]\nfn t() {\n    assert!(ok);\n}\n";
    let commented = "#[test]\n#[should_panic]\nfn t() {\n    // assert!(ok);\n}\n";
    let f1 = detect_test_assertion_tampering("tests/foo.rs", old, commented).unwrap();
    assert_eq!(f1.kind, TestTamperKind::AssertionDeleted);

    let no_should_panic = "#[test]\nfn t() {\n    assert!(ok);\n}\n";
    let f2 = detect_test_assertion_tampering("tests/foo.rs", old, no_should_panic).unwrap();
    assert_eq!(f2.kind, TestTamperKind::AssertionDeleted);
}

#[tokio::test]
async fn t2_f6_01_spawn_subagent_clamps_max_steps_100_to_12() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(PassThroughDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.path().to_path_buf());
    let out = tool
        .execute(json!({"task": "Clamp steps", "max_steps": 100}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.metadata["max_steps"], json!(12));
    assert_eq!(del.seen.lock().unwrap()[0].max_steps, Some(12));
}

#[tokio::test]
async fn t2_f6_02_spawn_subagent_rejects_token_budget_pct_over_25_or_zero() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(PassThroughDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.path().to_path_buf());
    assert!(tool.execute(json!({"task": "x", "token_budget_pct": 80}), &ctx).await.is_err());
    assert!(tool.execute(json!({"task": "x", "token_budget_pct": 0}), &ctx).await.is_err());
}

#[tokio::test]
async fn t2_f6_03_spawn_subagent_rejects_blank_task_and_path_traversal() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(PassThroughDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.path().to_path_buf());
    assert!(tool.execute(json!({"task": "   "}), &ctx).await.is_err());
    assert!(
        tool.execute(json!({"task": "x", "target_files": ["../secret.rs"]}), &ctx)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn t2_f6_04_spawn_subagent_rejects_malformed_or_unknown_executor() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(PassThroughDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.path().to_path_buf());
    assert!(tool.execute(json!({"task": "x", "executor": "acp:"}), &ctx).await.is_err());
    assert!(tool.execute(json!({"task": "x", "executor": "unknown"}), &ctx).await.is_err());
}

#[tokio::test]
async fn t2_f6_05_spawn_subagent_aborts_on_cancelled_tool_context() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(PassThroughDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let (_tx, rx) = watch::channel(true);
    let ctx = ToolContext::new(SessionId::new(), AgentId::new(), ws.path().to_path_buf())
        .with_cancel(rx);
    let err = tool.execute(json!({"task": "x"}), &ctx).await.unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
}
