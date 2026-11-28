use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, HarnessPlugin, InMemoryBlackboardStore, LlmProvider, Tool, ToolCallId,
    ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_llm::{FailoverConfig, FailoverProviderPool, MockLlmProvider, RateLimitTracker};
use qioqio_plugins::{SafetyGuardConfig, SafetyGuardPlugin};
use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetProxyConfig,
    ScopedNetworkPolicy,
};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig, MuxSessionManager, ReadTool,
    SpawnSubagentTool, SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy,
    TestTamperKind, detect_test_assertion_tampering, detect_tmux, is_test_file_path,
    load_workspace_rules, match_rules_for_path,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::common::{
    b64, base_llm_request, make_plugin_ctx, send_proxy_request, split_http_response,
    spawn_toggleable_http_server, wait_for_pane_contains,
};

struct RecordingSubagentDelegate {
    recorded: std::sync::Mutex<Vec<SubagentRequest>>,
}

impl RecordingSubagentDelegate {
    fn new() -> Self {
        Self {
            recorded: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SubagentDelegate for RecordingSubagentDelegate {
    async fn spawn(&self, _ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        let exec = req.executor.clone();
        self.recorded.lock().unwrap().push(req);
        Ok(SubagentOutcome {
            summary: format!("completed via {exec}"),
            evidence_event_ids: vec!["ev-101".to_owned()],
            file_line_refs: vec!["src/lib.rs:12".to_owned()],
            used_steps: 3,
            used_tokens: 250,
            serialized_due_to_429: false,
            aborted: false,
        })
    }
}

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

#[tokio::test]
async fn t1_f4_01_mux_new_session_appears_in_list_sessions() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    let info = mgr
        .new_session("s1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(info.id, "s1");
    assert!(info.alive);
    let list = mgr.list_sessions().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "s1");
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t1_f4_02_mux_send_keys_and_capture_pane_returns_marker() {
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
    mgr.send_keys("s1", "echo MUX_OK_123", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "s1", "MUX_OK_123", Duration::from_secs(3)).await;
    assert!(pane.contains("MUX_OK_123"));
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t1_f4_03_mux_kill_session_removes_from_list() {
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
    assert_eq!(mgr.list_sessions().await.unwrap().len(), 1);
    mgr.kill_session("s1").await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn t1_f4_04_tmux_isolated_socket_lifecycle_when_installed() {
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
    assert!(sock.starts_with(ws.path()));

    mgr.new_session("tm1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("tm1", "echo TMUX_T1_OK", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "tm1", "TMUX_T1_OK", Duration::from_secs(3)).await;
    assert!(pane.contains("TMUX_T1_OK"));
    mgr.kill_session("tm1").await.unwrap();
    assert!(!sock.exists());
}

#[tokio::test]
async fn t1_f4_05_forced_builtin_mux_and_interactive_terminal_rule() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            prefer_tmux: true,
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::BuiltinMux);
    mgr.new_session("bm1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("bm1", "echo BUILTIN_T1", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "bm1", "BUILTIN_T1", Duration::from_secs(3)).await;
    assert!(pane.contains("BUILTIN_T1"));
    mgr.kill_session("bm1").await.unwrap();

    for kw in ["gdb", "r2", "anvil", "psql", "mux_session"] {
        assert!(INTERACTIVE_TERMINAL_RULE.contains(kw), "missing {kw}");
    }
}

#[test]
fn t1_f5_01_load_workspace_rules_parses_cursor_mdc() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".cursor/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("rust.mdc"),
        "---\ndescription: Rust rules\nglobs: crates/**/*.rs\nalwaysApply: false\n---\nForbid unsafe.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].globs, vec!["crates/**/*.rs"]);
    assert!(!rules[0].always_apply);
    assert_eq!(rules[0].body.trim(), "Forbid unsafe.");
}

#[test]
fn t1_f5_02_load_workspace_rules_parses_claude_rules_paths() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".claude/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("sol.md"),
        "---\npaths:\n  - contracts/**/*.sol\n---\nCheck CEI.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].globs, vec!["contracts/**/*.sol"]);
    assert_eq!(rules[0].body.trim(), "Check CEI.");
}

#[test]
fn t1_f5_03_match_rules_for_path_matches_and_excludes() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".cursor/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("sb.mdc"),
        "---\nglobs: crates/sandbox/**/*.rs\n---\nSandbox rule.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    let hits = match_rules_for_path(&rules, "crates/sandbox/src/net_proxy.rs");
    assert_eq!(hits.len(), 1);
    assert!(match_rules_for_path(&rules, "README.md").is_empty());
}

#[test]
fn t1_f5_04_is_test_file_path_distinguishes_test_and_prod_paths() {
    assert!(is_test_file_path("tests/foo.rs"));
    assert!(is_test_file_path("src/bar_test.go"));
    assert!(is_test_file_path("test/Exploit.t.sol"));
    assert!(!is_test_file_path("src/lib.rs"));
}

#[test]
fn t1_f5_05_detect_test_assertion_tampering_flags_delete_and_weaken() {
    let old_rs = "fn t() {\n    assert_eq!(a, 1);\n    assert!(ok);\n}\n";
    let del_rs = "fn t() {\n    assert_eq!(a, 1);\n}\n";
    let f1 = detect_test_assertion_tampering("tests/x.rs", old_rs, del_rs).unwrap();
    assert_eq!(f1.kind, TestTamperKind::AssertionDeleted);

    let old_sol = "function testA() public {\n    assertTrue(ok);\n}\n";
    let mod_sol = "function testA() public {\n    assertTrue(true);\n}\n";
    let f2 = detect_test_assertion_tampering("test/A.t.sol", old_sol, mod_sol).unwrap();
    assert_eq!(f2.kind, TestTamperKind::AssertionModified);

    let old_js = "test('x', () => {\n  expect(res).toBe(200);\n});\n";
    let del_js = "test('x', () => {\n});\n";
    let f3 = detect_test_assertion_tampering("web/x.test.ts", old_js, del_js).unwrap();
    assert_eq!(f3.kind, TestTamperKind::AssertionDeleted);
}

#[test]
fn t1_f6_01_spawn_subagent_tool_spec_exposes_schema_and_concurrency_safe() {
    let tool = SpawnSubagentTool::new(Arc::new(RecordingSubagentDelegate::new()));
    let spec = tool.spec();
    assert_eq!(spec.name, "spawn_subagent");
    assert!(tool.is_concurrency_safe());
    let props = spec.parameters_schema["properties"].as_object().unwrap();
    for key in [
        "task",
        "strategy",
        "executor",
        "max_steps",
        "token_budget_pct",
    ] {
        assert!(props.contains_key(key), "missing property {key}");
    }
}

#[tokio::test]
async fn t1_f6_02_spawn_subagent_delegates_native_and_returns_structured_refs() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool
        .execute(json!({"task": "Inspect lib.rs", "executor": "native"}), &ctx)
        .await
        .unwrap();
    let parsed: SubagentOutcome = serde_json::from_str(&out.content).unwrap();
    assert!(parsed.summary.contains("native"));
    assert_eq!(parsed.evidence_event_ids, vec!["ev-101"]);
    assert_eq!(parsed.file_line_refs, vec!["src/lib.rs:12"]);
}

#[tokio::test]
async fn t1_f6_03_spawn_subagent_propagates_orthogonal_strategies() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    tool.execute(
        json!({"task": "Static pass", "strategy": "static_search"}),
        &ctx,
    )
    .await
    .unwrap();
    tool.execute(
        json!({"task": "Compile pass", "strategy": "compile_exec"}),
        &ctx,
    )
    .await
    .unwrap();
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].strategy, SubagentStrategy::StaticSearch);
    assert_eq!(rec[1].strategy, SubagentStrategy::CompileExec);
}

#[tokio::test]
async fn t1_f6_04_spawn_subagent_routes_acp_codex_executor() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool
        .execute(
            json!({"task": "Delegate to codex", "executor": "acp:codex"}),
            &ctx,
        )
        .await
        .unwrap();
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].executor, "acp:codex");
    assert!(out.content.contains("acp:codex"));
}

#[tokio::test]
async fn t1_f6_05_spawn_subagent_defaults_quota_to_12_steps_and_25_pct() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool.execute(json!({"task": "Default quota"}), &ctx).await.unwrap();
    assert_eq!(out.metadata["max_steps"], Value::from(12));
    assert_eq!(out.metadata["token_budget_pct"], Value::from(25));
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].max_steps, Some(12));
    assert_eq!(rec[0].token_budget_pct, Some(25));
}
