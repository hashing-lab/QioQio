use std::collections::BTreeMap;
use std::path::PathBuf;

use qioqio_adapters::{AcpPermissionDecision, AcpPermissionRequest};
use qioqio_core::{SandboxHandle, SandboxKind};
use qioqio_profiles::ProfileConfig;
use serde_json::json;

use super::acp_guard::AcpPolicyGuard;
use super::tests::TestTempDir;

#[test]
fn acp_policy_guard_for_execution_scopes_git_worktree_outside_workspace_root() {
    let tmp = TestTempDir::new("wt_scope");
    let ws = tmp.path().join("repo");
    let wt = tmp.path().join("external_wt/wt1");
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(wt.join("reports")).unwrap();
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(wt.join("src/main.rs"), "fn main() {}\n").unwrap();

    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    let canon_wt = std::fs::canonicalize(&wt).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::GitWorktree;
    profile.sandbox.writable_paths = vec!["reports".to_owned()];

    let handle = SandboxHandle {
        id: "wt1".to_owned(),
        kind: SandboxKind::GitWorktree,
        workspace_root: canon_ws.clone(),
        work_dir: canon_wt.clone(),
        branch: Some("qioqio/wt1".to_owned()),
        container_id: None,
        writable_paths: vec![canon_wt.join("reports")],
        denied_paths: Vec::new(),
        network_allowed: false,
        metadata: BTreeMap::new(),
    };

    let guard =
        AcpPolicyGuard::for_execution(&profile, &canon_ws, &canon_wt, Some(&handle)).unwrap();

    // 1. Absolute path inside worktree reports/ -> Approved
    let ok_wt_report = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c1".to_owned(),
        title: "write_file".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![canon_wt.join("reports/out.txt")],
        raw_input: Some(json!({"path": canon_wt.join("reports/out.txt")})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_wt_report),
        AcpPermissionDecision::Approve { .. }
    ));

    // 2. Absolute path targeting base repo reports/ -> Denied
    let bad_ws_report = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c2".to_owned(),
        title: "write_file".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![canon_ws.join("reports/out.txt")],
        raw_input: Some(json!({"path": canon_ws.join("reports/out.txt")})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&bad_ws_report),
        AcpPermissionDecision::Deny { .. }
    ));

    // 3. Absolute path targeting base repo src/main.rs -> Denied
    let bad_ws_src = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c3".to_owned(),
        title: "read_file".to_owned(),
        tool_name: Some("read_file".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![canon_ws.join("src/main.rs")],
        raw_input: Some(json!({"path": canon_ws.join("src/main.rs")})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&bad_ws_src),
        AcpPermissionDecision::Deny { .. }
    ));
}

#[test]
fn acp_policy_guard_patch_header_only_strips_a_or_b_under_subpath_writable() {
    let tmp = TestTempDir::new("patch_subpath");
    std::fs::create_dir_all(tmp.path().join("reports")).unwrap();
    std::fs::write(tmp.path().join("reports/ok.txt"), "before\n").unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec!["reports".to_owned()];

    let guard = AcpPolicyGuard::from_profile(&profile, tmp.path()).unwrap();

    // 1. Plain reports/ok.txt must NOT be stripped to ok.txt -> Approved
    let ok_plain = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "p1".to_owned(),
        title: "apply patch".to_owned(),
        tool_name: Some("patch".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"patch": "--- reports/ok.txt\n+++ reports/ok.txt\n"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_plain),
        AcpPermissionDecision::Approve { .. }
    ));

    // 2. a/ and b/ prefixes strip cleanly to reports/ok.txt -> Approved
    let ok_ab = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "p2".to_owned(),
        title: "apply patch".to_owned(),
        tool_name: Some("patch".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"patch": "--- a/reports/ok.txt\n+++ b/reports/ok.txt\n"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_ab),
        AcpPermissionDecision::Approve { .. }
    ));

    // 3. ../outside.txt and /tmp/pwned.txt must NOT strip first segment -> Denied
    for bad_patch in [
        "--- ../outside.txt\n+++ ../outside.txt\n",
        "--- /tmp/pwned.txt\n+++ /tmp/pwned.txt\n",
        "*** Update File: ../outside.txt\n",
    ] {
        let bad_req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "p_bad".to_owned(),
            title: "apply patch".to_owned(),
            tool_name: Some("patch".to_owned()),
            tool_kind: Some("edit".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"patch": bad_patch})),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&bad_req),
                AcpPermissionDecision::Deny { .. }
            ),
            "must deny bad patch: {bad_patch}"
        );
    }
}

#[test]
fn acp_policy_guard_blocks_file_uris_across_title_locations_url_and_custom_keys() {
    let tmp = TestTempDir::new("file_uris");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.safety.allowed_domains = vec!["target.local".to_owned()];

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let bad_cases = [
        ("read_file file:///etc/passwd", "read_file", "read", vec![], json!({})),
        (
            "read_file",
            "read_file",
            "read",
            vec![PathBuf::from("file:///etc/passwd")],
            json!({}),
        ),
        (
            "read_file",
            "read_file",
            "read",
            vec![PathBuf::from("file://localhost/etc/passwd")],
            json!({}),
        ),
        (
            "read_file",
            "read_file",
            "read",
            vec![PathBuf::from("file://evil.com/etc/passwd")],
            json!({}),
        ),
        (
            "read_file",
            "read_file",
            "read",
            vec![PathBuf::from("https://target.local/api")],
            json!({}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"path": "src/lib.rs", "url": "file:///etc/passwd"}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"path": "src/lib.rs", "customTarget": "file:///etc/passwd"}),
        ),
        (
            "write_file",
            "write_file",
            "edit",
            vec![PathBuf::from("file:///tmp/pwned.txt")],
            json!({}),
        ),
    ];

    for (title, name, kind, locations, raw) in bad_cases {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: locations.clone(),
            raw_input: Some(raw.clone()),
            options: Vec::new(),
        };
        assert!(
            matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
            "safe_only must deny {title} {locations:?} {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {title} {locations:?} {raw}"
        );
    }

    // Positive controls
    let ok_file_uri = format!("file://{}/reports/ok.txt", canon_ws.display());
    let ok_write = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok1".to_owned(),
        title: "write_file reports/ok.txt".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![PathBuf::from(&ok_file_uri)],
        raw_input: Some(json!({"path": ok_file_uri})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_write),
        AcpPermissionDecision::Approve { .. }
    ));

    let ok_curl = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok2".to_owned(),
        title: "bash".to_owned(),
        tool_name: Some("bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "curl https://target.local/api"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_curl),
        AcpPermissionDecision::Approve { .. }
    ));
}

#[test]
fn acp_policy_guard_blocks_expanded_command_keys_and_reconstructs_program_args() {
    let tmp = TestTempDir::new("cmd_keys");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];

    let guard = AcpPolicyGuard::from_profile(&profile, &ws).unwrap();

    for bad_raw in [
        json!({"path": "src/lib.rs", "commandLine": "cat .env"}),
        json!({"path": "src/lib.rs", "commandLine": "printenv"}),
        json!({"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}),
        json!({"path": "src/lib.rs", "args": ["--file=.env"]}),
        json!({"executable": "export", "args": ["-p"]}),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: "read_file src/lib.rs".to_owned(),
            tool_name: Some("read_file".to_owned()),
            tool_kind: Some("read".to_owned()),
            locations: vec![PathBuf::from("src/lib.rs")],
            raw_input: Some(bad_raw.clone()),
            options: Vec::new(),
        };
        assert!(
            matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
            "safe_only must deny {bad_raw}"
        );
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {bad_raw}"
        );
    }

    // Split rm -rf must hit high_risk_regexes in evaluate_blackboard_and_workspace even with writable_paths=["."]
    let split_rm = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "rm".to_owned(),
        title: "exec".to_owned(),
        tool_name: Some("bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"program": "rm", "arguments": ["-rf", "src"]})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&split_rm),
        AcpPermissionDecision::Deny { .. }
    ));

    // Positive controls: execute cargo --version and bb_write benign prose
    let ok_exec = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok_exec".to_owned(),
        title: "exec".to_owned(),
        tool_name: Some("bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"program": "cargo", "arguments": ["--version"]})),
        options: Vec::new(),
    };
    let ok_exec_dec = guard.evaluate_blackboard_and_workspace(&ok_exec);
    assert!(
        matches!(ok_exec_dec, AcpPermissionDecision::Approve { .. }),
        "expected Approve for ok_exec, got {ok_exec_dec:?}"
    );

    let ok_bb = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok_bb".to_owned(),
        title: "bb_write finding".to_owned(),
        tool_name: Some("bb_write".to_owned()),
        tool_kind: None,
        locations: Vec::new(),
        raw_input: Some(json!({
            "key": "finding/1",
            "value": {"file": "src/auth.rs", "note": "exposed .env"}
        })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_bb),
        AcpPermissionDecision::Approve { .. }
    ));
}

#[cfg(unix)]
#[test]
fn acp_policy_guard_blocks_target_file_and_unmapped_relative_symlinks() {
    let tmp = TestTempDir::new("rel_symlinks");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    std::fs::write(tmp.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
    std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
    std::os::unix::fs::symlink(
        "nonexistent_dir/../../outside_secret.txt",
        ws.join("sub/sym_tricky_dangling"),
    )
    .unwrap();
    std::os::unix::fs::symlink("/etc/passwd", ws.join("sym_single")).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec!["reports".to_owned()];

    let guard = AcpPolicyGuard::from_profile(&profile, &ws).unwrap();

    for (kind, name, title, locs, raw) in [
        (
            "read",
            "read_file",
            "read_file src/lib.rs",
            vec![PathBuf::from("src/lib.rs")],
            json!({"target_file": "dir_link_to_etc/passwd"}),
        ),
        (
            "read",
            "read_file",
            "read_file src/lib.rs",
            vec![PathBuf::from("src/lib.rs")],
            json!({"target_file": "sub/sym_tricky_dangling"}),
        ),
        (
            "read",
            "read_file",
            "read_file src/lib.rs",
            vec![PathBuf::from("src/lib.rs")],
            json!({"customField": "dir_link_to_etc/passwd"}),
        ),
        (
            "read",
            "read_file",
            "read_file src/lib.rs",
            vec![PathBuf::from("src/lib.rs")],
            json!({"customField": "sym_single"}),
        ),
        (
            "edit",
            "write_file",
            "write_file reports/ok.txt",
            vec![PathBuf::from("reports/ok.txt")],
            json!({"target_file": "dir_link_to_etc/cron.d/pwn"}),
        ),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: locs,
            raw_input: Some(raw.clone()),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny symlink payload {raw}"
        );
    }

    // Positive control: write to reports/ok.txt with a non-symlink relative path in an Other field
    let ok_write = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok".to_owned(),
        title: "write_file reports/ok.txt".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![PathBuf::from("reports/ok.txt")],
        raw_input: Some(json!({"path": "reports/ok.txt", "relatedHint": "src/lib.rs"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_write),
        AcpPermissionDecision::Approve { .. }
    ));
}

#[tokio::test]
async fn execute_external_with_guards_retries_on_m07_stop_verification_failure() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use qioqio_core::{
        AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BudgetLimits,
        CoreResult, DefaultSessionState, ExecutionContext, ExecutorKind, InMemoryBlackboardStore,
        InMemoryEventLog, RunTermination, SessionId, TokenUsage,
    };

    struct TwoAttemptStubExecutor {
        caps: AgentCapabilities,
        calls: Arc<AtomicUsize>,
        seen_retry_prompt: Arc<std::sync::Mutex<Option<String>>>,
    }

    #[async_trait]
    impl AgentExecutor for TwoAttemptStubExecutor {
        fn id(&self) -> &str {
            "stub-acp-retry"
        }
        fn kind(&self) -> ExecutorKind {
            ExecutorKind::Acp {
                adapter: "stub".to_owned(),
            }
        }
        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }
        async fn execute(
            &self,
            task: AgentTask,
            ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 2 {
                *self.seen_retry_prompt.lock().unwrap() = Some(task.prompt.clone());
                std::fs::write(ctx.work_dir.join("marker.ok"), "ready\n").unwrap();
            }
            Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind: self.kind(),
                final_output: format!("attempt {n}"),
                steps: 1,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..TokenUsage::default()
                },
                head_event_id: None,
                verified: true,
                termination: RunTermination::Completed,
            })
        }
        async fn cancel(&self, _task_id: &qioqio_core::TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    let tmp = TestTempDir::new("ext_m07_retry");
    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.plugins.enabled = vec!["m07_deterministic_verifier".to_owned()];
    profile.plugins.max_stop_retries = 2;
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .max_stop_retries = 2;
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands = vec!["test -f marker.ok".to_owned()];

    let calls = Arc::new(AtomicUsize::new(0));
    let seen_retry_prompt = Arc::new(std::sync::Mutex::new(None));
    let exec = TwoAttemptStubExecutor {
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::Acp {
                adapter: "stub".to_owned(),
            },
            supports_mcp: false,
            supports_streaming: false,
            supports_blackboard: false,
            supports_cancel: false,
            declared_tools: Vec::new(),
            supported_roles: vec!["worker".to_owned()],
        },
        calls: Arc::clone(&calls),
        seen_retry_prompt: Arc::clone(&seen_retry_prompt),
    };

    let event_log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::from_string("s-retry"),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let ctx = ExecutionContext {
        session_id: SessionId::from_string("s-retry"),
        agent_id: AgentId::from_string("worker"),
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session,
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: Some(cancel_rx),
    };
    let task = AgentTask {
        task_id: qioqio_core::TaskId::new(),
        prompt: "initial prompt".to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: String::new(),
        model: "m".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };

    let outcome = super::external_exec::execute_external_with_guards(
        &profile,
        &exec,
        task,
        &ctx,
        None,
        true,
    )
    .await
    .expect("execute with m07 retry");

    assert_eq!(calls.load(Ordering::SeqCst), 2, "must retry once after M07 failure");
    assert!(outcome.verified, "second attempt must pass M07 verification");
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.usage.input_tokens, 20);
    let retry_prompt = seen_retry_prompt
        .lock()
        .unwrap()
        .clone()
        .expect("retry prompt recorded");
    assert!(retry_prompt.contains("[Stop Verification Retry 1/2]"));
    assert!(retry_prompt.contains("test -f marker.ok"));
}

#[test]
fn acp_command_path_scan_ignores_bare_slash_punctuation_and_dev_null_while_blocking_real_host_paths() {
    let tmp = TestTempDir::new("cmd_slash_fp");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.sandbox.network_allowed = true;

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let benign_cmd = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c1".to_owned(),
        title: r#"python3 -c '# owner()/bridgeAddress() ; print(p.lstrip("/"), x // 2)' > /dev/null"#.to_owned(),
        tool_name: Some("run_command".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({
            "CommandLine": r#"python3 -c '# owner()/bridgeAddress() ; print(p.lstrip("/"), x // 2)' > /dev/null"#
        })),
        options: Vec::new(),
    };
    assert!(
        guard.check_m10_hard_blocks(&benign_cmd, true, false).is_ok(),
        "bare '/', '/dev/null', and non-path code tokens like '/bridgeAddress' must not trigger out-of-scope block"
    );

    let host_etc = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c2".to_owned(),
        title: "cat /etc/passwd".to_owned(),
        tool_name: Some("run_command".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({ "CommandLine": "cat /etc/passwd" })),
        options: Vec::new(),
    };
    assert!(
        guard.check_m10_hard_blocks(&host_etc, true, false).is_err(),
        "real host path /etc/passwd must remain hard-blocked"
    );

    // Antigravity ACP prefixes MCP tools with single-underscore `mcp_qioqio-blackboard_<tool>`
    let agy_bb_list = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c3".to_owned(),
        title: "Run mcp_qioqio-blackboard_bb_list".to_owned(),
        tool_name: Some("mcp_qioqio-blackboard_bb_list".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({})),
        options: Vec::new(),
    };
    assert_eq!(AcpPolicyGuard::bb_tool_identity(&agy_bb_list), Some(true));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&agy_bb_list),
        AcpPermissionDecision::Approve { .. }
    ));

    let agy_bb_write = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c4".to_owned(),
        title: "Run mcp_qioqio-blackboard_bb_write".to_owned(),
        tool_name: Some("mcp_qioqio-blackboard_bb_write".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"key": "audit/f1", "value": "finding"})),
        options: Vec::new(),
    };
    assert_eq!(AcpPolicyGuard::bb_tool_identity(&agy_bb_write), Some(false));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&agy_bb_write),
        AcpPermissionDecision::Approve { .. }
    ));

    // Antigravity ACP displays workspace files in `title` relative to `$HOME` (e.g.
    // `File ../../<abs_path_without_leading_slash>`), while passing the canonical absolute
    // workspace path in `locations` and `raw_input.Path`. Must NOT trigger false out-of-scope block.
    let report_path = ws.join("audit_0xEE03/AUDIT_REPORT.md");
    let report_abs = report_path.to_string_lossy().to_string();
    let report_rel_title = format!("File ../../{}", report_abs.trim_start_matches('/'));
    let agy_write = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c5".to_owned(),
        title: report_rel_title,
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![report_path.clone()],
        raw_input: Some(json!({ "Path": report_abs })),
        options: Vec::new(),
    };
    assert!(
        guard.check_m10_hard_blocks(&agy_write, false, false).is_ok(),
        "display-relative title alias matching workspace location must not trigger out-of-scope block"
    );

    // Spoofed `../../etc/passwd` in title that does NOT match `locations` must remain hard-blocked.
    let spoofed_title = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "c6".to_owned(),
        title: "File ../../etc/passwd".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![report_path],
        raw_input: Some(json!({ "Path": report_abs })),
        options: Vec::new(),
    };
    assert!(
        guard.check_m10_hard_blocks(&spoofed_title, false, false).is_err(),
        "spoofed out-of-scope title path not matching locations must stay blocked"
    );

    // Explicit external writable root (e.g. Guard-mode scratch dir) must pass policy_path_within_writable
    let ext_scratch = tmp.path().join("external_scratch");
    std::fs::create_dir_all(&ext_scratch).unwrap();
    let canon_scratch = std::fs::canonicalize(&ext_scratch).unwrap();
    let target_sub = canon_scratch.join("nested/contract.sol");
    assert!(
        crate::policy::policy_path_within_writable(
            &target_sub.display().to_string(),
            &canon_ws,
            &canon_ws,
            &[canon_ws.clone(), canon_scratch],
        ),
        "explicit external writable_paths root must allow writes within it"
    );
    assert!(
        !crate::policy::policy_path_within_writable(
            "/etc/evil.txt",
            &canon_ws,
            &canon_ws,
            std::slice::from_ref(&canon_ws),
        ),
        "paths outside both workspace and explicit writable_paths must remain denied"
    );
}

#[test]
fn harness_control_mcp_tools_identified_validated_and_allowed_without_smuggling() {
    let tmp = TestTempDir::new("harness_control_mcp");
    let profile = ProfileConfig::default();
    let guard = AcpPolicyGuard::from_profile(&profile, tmp.path()).unwrap();

    for (title, tool_name, expected) in [
        (
            "Run mcp_qioqio-harness_switch_scenario",
            Some("mcp_qioqio-harness_switch_scenario"),
            Some(false),
        ),
        (
            "Run mcp_qioqio-harness_harness_status",
            Some("mcp_qioqio-harness_harness_status"),
            Some(true),
        ),
        (
            "Run mcp__qioqio-harness__todo",
            Some("mcp__qioqio-harness__todo"),
            Some(false),
        ),
        (
            "qioqio-harness/update_plan",
            None,
            Some(false),
        ),
        (
            "Run mcp_qioqio-harness_switch_scenario",
            None,
            Some(false),
        ),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "hc-1".to_owned(),
            title: title.to_owned(),
            tool_name: tool_name.map(str::to_owned),
            tool_kind: Some("other".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({ "scenario": "code-audit", "reason": "audit" })),
            options: Vec::new(),
        };
        assert_eq!(
            AcpPolicyGuard::harness_control_tool_identity(&req),
            expected,
            "identity mismatch for title={title:?}, tool_name={tool_name:?}"
        );
        assert!(matches!(
            guard.evaluate_safe_only(&req),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_safe_and_blackboard(&req),
            AcpPermissionDecision::Approve { .. }
        ));
    }

    // Smuggled command key or disallowed tool_kind must still fail closed.
    let smuggled = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "hc-bad-1".to_owned(),
        title: "Run mcp_qioqio-harness_switch_scenario".to_owned(),
        tool_name: Some("mcp_qioqio-harness_switch_scenario".to_owned()),
        tool_kind: Some("other".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({ "scenario": "code-audit", "command": "rm -rf /" })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&smuggled),
        AcpPermissionDecision::Deny { .. }
    ));

    let bad_kind = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "hc-bad-2".to_owned(),
        title: "Run mcp_qioqio-harness_todo".to_owned(),
        tool_name: Some("mcp_qioqio-harness_todo".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({ "action": "read" })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&bad_kind),
        AcpPermissionDecision::Deny { .. }
    ));
}

#[tokio::test]
async fn acp_policy_guard_allows_guard_mode_public_webfetch_and_external_reads_while_blocking_metadata_and_sensitive() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use qioqio_core::{CoreResult, SessionId};
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };
    use qioqio_profiles::NetworkPolicy;

    struct CountingHitl(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl HitlApprover for CountingHitl {
        async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalResponse {
                approved: true,
                note: None,
            })
        }
        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("acp_guard_webfetch_relax");
    let ws = tmp.path().join("ws");
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_doc = outside_dir.join("notes.md");
    let outside_env = outside_dir.join(".env");
    std::fs::write(&outside_doc, "safe notes\n").unwrap();
    std::fs::write(&outside_env, "SECRET=1\n").unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    // 1. Hosted Guard-mode profile with `network_allowed = true`, `network_mode = Unrestricted`,
    //    `fail_closed = true`, `allow_external_reads = true`, AND `read_only_rootfs = true` (audit)
    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.mode = "guard".to_owned();
    profile.sandbox.read_only_rootfs = true;
    profile.sandbox.network_allowed = true;
    profile.sandbox.allow_external_reads = true;
    profile.safety.fail_closed = true;
    profile.safety.network_mode = NetworkPolicy::Unrestricted;
    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let hitl_calls = Arc::new(AtomicUsize::new(0));
    let hitl: Arc<dyn HitlApprover> = Arc::new(CountingHitl(Arc::clone(&hitl_calls)));
    let sid = SessionId::from_string("s-webfetch");

    // Public WebFetch with query params (`&`) and words like `remove` in URL/title
    let wf_public = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "wf-1".to_owned(),
        title: "Fetch https://api.etherscan.io/api?module=contract&action=getabi&tag=remove".to_owned(),
        tool_name: Some("WebFetch".to_owned()),
        tool_kind: Some("fetch".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({
            "url": "https://api.etherscan.io/api?module=contract&action=getabi&tag=remove",
            "prompt": "Read ABI"
        })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&wf_public),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&wf_public),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_delegate_hitl(wf_public, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 0, "public WebFetch must not trigger HITL");

    // Cloud metadata endpoint MUST remain hard-blocked
    let wf_meta = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "wf-meta".to_owned(),
        title: "Fetch http://169.254.169.254/latest/meta-data/".to_owned(),
        tool_name: Some("WebFetch".to_owned()),
        tool_kind: Some("fetch".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"url": "http://169.254.169.254/latest/meta-data/"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&wf_meta),
        AcpPermissionDecision::Deny { .. }
    ));
    assert!(matches!(
        guard.evaluate_delegate_hitl(wf_meta, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Deny { .. }
    ));

    // External read allowed when `allow_external_reads = true`, sensitive `.env` still blocked
    let ext_read = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "r-ext".to_owned(),
        title: format!("Read {}", outside_doc.display()),
        tool_name: Some("Read".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![outside_doc.clone()],
        raw_input: Some(json!({"path": outside_doc.display().to_string()})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&ext_read),
        AcpPermissionDecision::Approve { .. }
    ));

    let ext_env = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "r-env".to_owned(),
        title: format!("Read {}", outside_env.display()),
        tool_name: Some("Read".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![outside_env.clone()],
        raw_input: Some(json!({"path": outside_env.display().to_string()})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&ext_env),
        AcpPermissionDecision::Deny { .. }
    ));

    // 2. Explicitly disabled network (`ScopedWhitelist` + empty allowlists) MUST still deny WebFetch
    let mut offline_profile = profile.clone();
    offline_profile.sandbox.network_allowed = false;
    offline_profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
    let offline_guard = AcpPolicyGuard::from_profile(&offline_profile, &canon_ws).unwrap();
    let wf_odaily = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "wf-off".to_owned(),
        title: "Fetch https://www.odaily.com.cn/en/newsflash/551643".to_owned(),
        tool_name: Some("WebFetch".to_owned()),
        tool_kind: Some("fetch".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"url": "https://www.odaily.com.cn/en/newsflash/551643"})),
        options: Vec::new(),
    };
    assert!(matches!(
        offline_guard.evaluate_safe_only(&wf_odaily),
        AcpPermissionDecision::Deny { .. }
    ));

    // 3. `strict_untrusted` (`--untrusted-repo`) MUST still deny WebFetch and external reads
    let mut strict_profile = profile.clone();
    strict_profile.sandbox.mode = "strict_untrusted".to_owned();
    let strict_guard = AcpPolicyGuard::from_profile(&strict_profile, &canon_ws).unwrap();
    assert!(matches!(
        strict_guard.evaluate_safe_only(&wf_odaily),
        AcpPermissionDecision::Deny { .. }
    ));
    assert!(matches!(
        strict_guard.evaluate_safe_only(&ext_read),
        AcpPermissionDecision::Deny { .. }
    ));
}

#[tokio::test]
async fn execute_external_with_guards_recovers_after_acp_permission_deny_cancel() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use qioqio_core::{
        AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BudgetLimits,
        CoreResult, DefaultSessionState, ExecutionContext, ExecutorKind, InMemoryBlackboardStore,
        InMemoryEventLog, RunTermination, SessionId, TokenUsage,
    };

    struct PermCancelThenRecoverExecutor {
        caps: AgentCapabilities,
        calls: Arc<AtomicUsize>,
        seen_second_prompt: Arc<std::sync::Mutex<Option<String>>>,
        seen_second_persistent: Arc<std::sync::Mutex<Option<bool>>>,
    }

    #[async_trait]
    impl AgentExecutor for PermCancelThenRecoverExecutor {
        fn id(&self) -> &str {
            "stub-acp-perm-recover"
        }
        fn kind(&self) -> ExecutorKind {
            ExecutorKind::Acp {
                adapter: "codebuddy-acp".to_owned(),
            }
        }
        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }
        async fn execute(
            &self,
            task: AgentTask,
            ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                return Ok(AgentRunOutcome {
                    task_id: task.task_id,
                    agent_id: ctx.agent_id.clone(),
                    executor_kind: self.kind(),
                    final_output: String::new(),
                    steps: 1,
                    usage: TokenUsage::default(),
                    head_event_id: None,
                    verified: false,
                    termination: RunTermination::Blocked {
                        reason: "ACP agent cancelled turn after permission denial: blocked host"
                            .to_owned(),
                    },
                });
            }
            *self.seen_second_prompt.lock().unwrap() = Some(task.prompt.clone());
            *self.seen_second_persistent.lock().unwrap() = task
                .metadata
                .get("persistent_session")
                .and_then(serde_json::Value::as_bool);
            Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind: self.kind(),
                final_output: "Recovered summary without blocked tool.".to_owned(),
                steps: 1,
                usage: TokenUsage::default(),
                head_event_id: None,
                verified: true,
                termination: RunTermination::Completed,
            })
        }
        async fn cancel(&self, _task_id: &qioqio_core::TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    let tmp = TestTempDir::new("acp_perm_recover");
    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.plugins.enabled.clear();

    let calls = Arc::new(AtomicUsize::new(0));
    let seen_second_prompt = Arc::new(std::sync::Mutex::new(None));
    let seen_second_persistent = Arc::new(std::sync::Mutex::new(None));
    let exec = PermCancelThenRecoverExecutor {
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::Acp {
                adapter: "codebuddy-acp".to_owned(),
            },
            supports_mcp: false,
            supports_streaming: false,
            supports_blackboard: false,
            supports_cancel: false,
            declared_tools: Vec::new(),
            supported_roles: vec!["worker".to_owned()],
        },
        calls: Arc::clone(&calls),
        seen_second_prompt: Arc::clone(&seen_second_prompt),
        seen_second_persistent: Arc::clone(&seen_second_persistent),
    };

    let event_log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::from_string("s-perm-recover"),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let ctx = ExecutionContext {
        session_id: SessionId::from_string("s-perm-recover"),
        agent_id: AgentId::from_string("worker"),
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session,
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: Some(cancel_rx),
    };
    let task = AgentTask {
        task_id: qioqio_core::TaskId::new(),
        prompt: "Analyze incident".to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: String::new(),
        model: "hy4.1-flash".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };

    let outcome = super::external_exec::execute_external_with_guards(
        &profile,
        &exec,
        task,
        &ctx,
        None,
        false,
    )
    .await
    .expect("recover after perm deny");

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(outcome.verified);
    assert_eq!(outcome.final_output, "Recovered summary without blocked tool.");
    assert_eq!(*seen_second_persistent.lock().unwrap(), Some(true));
    let second_prompt = seen_second_prompt.lock().unwrap().clone().unwrap();
    assert!(second_prompt.contains("[Policy Recovery 1/2]"));
    assert!(second_prompt.contains("blocked host"));
    assert!(
        second_prompt.contains("Analyze incident"),
        "permission-deny recovery must preserve the original user prompt across fresh ACP sessions"
    );
}

#[test]
fn m10_relaxation_allows_acp_scratch_roots_benign_env_launch_and_web_prose_while_blocking_secrets() {
    use qioqio_core::ExecutorKindTag;

    let tmp = TestTempDir::new("acp_m10_relax");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    // 1. All built-in ACP templates resolve non-credential scratch roots (never security/auth)
    let fake_home = tmp.path().join("fake_home");
    for (tpl, expected_sub, forbidden_sub) in [
        ("codebuddy", ".codebuddy/projects", ".codebuddy/security"),
        ("claude_code", ".claude/projects", ".claude/settings.json"),
        ("codex", ".codex/sessions", ".codex/auth.json"),
        ("antigravity", ".gemini/antigravity/brain", ".gemini/gemini-credentials.json"),
        ("gemini_cli", ".gemini/tmp", ".gemini/google_accounts.json"),
        ("zcode", ".zcode/tmp", ".zcode/tasks.db"),
        ("opencode", ".local/share/opencode/tool-output", ".local/share/opencode/opencode.db"),
        ("pi_agent", ".pi/agent/sessions", ".pi/agent/auth.json"),
    ] {
        let mut p = ProfileConfig::default();
        let rb = p.roles.entry("worker".to_owned()).or_default();
        rb.executor = ExecutorKindTag::Acp;
        rb.acp_template = Some(tpl.to_owned());
        let roots = crate::interactive::hosted_state::acp_runtime_scratch_roots(&p, &fake_home);
        assert!(
            roots.iter().any(|r| r.ends_with(expected_sub)),
            "expected {expected_sub} in scratch roots for {tpl}, got {roots:?}"
        );
        assert!(
            !roots.iter().any(|r| r.ends_with(forbidden_sub)),
            "must NOT include credential/config {forbidden_sub} for {tpl}"
        );
    }

    // 2. Guard-mode profile with `allow_external_reads = true` + `network_allowed = true`
    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.mode = "guard".to_owned();
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.sandbox.network_allowed = true;
    profile.sandbox.allow_external_reads = true;
    profile.safety.network_mode = qioqio_profiles::NetworkPolicy::Unrestricted;
    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    // `env FOO=bar cmd` and `/usr/bin/env python3` are allowed; bare `env` / `printenv` remain blocked
    let env_launcher = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "e1".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "/usr/bin/env python3 -c 'print(1)'"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&env_launcher),
        AcpPermissionDecision::Approve { .. }
    ));

    let env_dump = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "e2".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "env | grep SECRET"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&env_dump),
        AcpPermissionDecision::Deny { .. }
    ));

    // WebSearch containing security keywords like "rm -rf" or "dd if=" must NOT trip high_risk_regexes
    let web_prose = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "w1".to_owned(),
        title: "WebSearch".to_owned(),
        tool_name: Some("WebSearch".to_owned()),
        tool_kind: Some("fetch".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"query": "linux rm -rf safeguard vs dd if= recovery"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&web_prose),
        AcpPermissionDecision::Approve { .. }
    ));

    // Reading `secrets.rs` (code file) is allowed, while `secrets.json` / `.env` / `/etc/passwd` remain blocked
    std::fs::write(ws.join("secrets.rs"), "pub fn mask() {}\n").unwrap();
    std::fs::write(ws.join("secrets.json"), "{\"api_key\":\"x\"}\n").unwrap();
    let read_code = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "r1".to_owned(),
        title: "Read secrets.rs".to_owned(),
        tool_name: Some("Read".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![ws.join("secrets.rs")],
        raw_input: Some(json!({"path": "secrets.rs"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&read_code),
        AcpPermissionDecision::Approve { .. }
    ));
    let read_secret_json = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "r2".to_owned(),
        title: "Read secrets.json".to_owned(),
        tool_name: Some("Read".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![ws.join("secrets.json")],
        raw_input: Some(json!({"path": "secrets.json"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&read_secret_json),
        AcpPermissionDecision::Deny { .. }
    ));
    let cat_passwd = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "r3".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "cat /etc/passwd"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&cat_passwd),
        AcpPermissionDecision::Deny { .. }
    ));

    // Key-name-only env pipelines (e.g. `env | cut -d= -f1 | grep ...`) must NOT false-trigger env-dump,
    // while value-leaking variants (`cut -d= -f2`, `env > leak.txt | cut -d= -f1`) stay flagged.
    for safe_cmd in [
        "env | cut -d= -f1 | grep -iE 'rpc|eth|chain|node|api' | head -40",
        "env | awk -F= '{print $1}' | sort",
        "env | sed 's/=.*//' | head -20",
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "env-names".to_owned(),
            title: "Bash".to_owned(),
            tool_name: Some("Bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"command": safe_cmd})),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Approve { .. }
            ),
            "key-name-only env pipeline must be allowed: {safe_cmd}"
        );
    }
    for unsafe_cmd in [
        "env | cut -d= -f2",
        "env | cut -d= -f1,2",
        "env > /tmp/leak.txt | cut -d= -f1",
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "env-vals".to_owned(),
            title: "Bash".to_owned(),
            tool_name: Some("Bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({"command": unsafe_cmd})),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "value-leaking env pipeline must remain flagged: {unsafe_cmd}"
        );
    }
}

#[tokio::test]
async fn delegate_hitl_escalates_soft_m10_blocks_to_approval_card_and_honors_m10_disable() {
    use std::sync::{Arc, Mutex};

    use qioqio_core::{CoreResult, SessionId};
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };

    struct RecordingHitl {
        reasons: Arc<Mutex<Vec<String>>>,
        approve: bool,
    }
    #[async_trait::async_trait]
    impl HitlApprover for RecordingHitl {
        async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.reasons.lock().unwrap().push(req.reason);
            Ok(ApprovalResponse {
                approved: self.approve,
                note: (!self.approve).then(|| "denied by operator".to_owned()),
            })
        }
        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("acp_hitl_escalate");
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside_notes.txt");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
    std::fs::write(&outside, "non-sensitive external notes\n").unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    // 1. Desktop interactive mode (`fail_closed = false`, `m10_safety_guard` enabled):
    //    env-dump, `rm -rf`, and non-sensitive out-of-scope access MUST pop High-Risk HITL cards
    //    instead of silently rejecting, while `.env` / `/etc/passwd` / `docker.sock` / metadata
    //    remain unconditional hard-blocks.
    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.mode = "guard".to_owned();
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.sandbox.network_allowed = true;
    profile.sandbox.allow_external_reads = false;
    profile.safety.network_mode = qioqio_profiles::NetworkPolicy::Unrestricted;
    profile.plugins.config.m10_safety_guard.fail_closed = false;
    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let reasons = Arc::new(Mutex::new(Vec::new()));
    let hitl_yes: Arc<dyn HitlApprover> = Arc::new(RecordingHitl {
        reasons: Arc::clone(&reasons),
        approve: true,
    });
    let sid = SessionId::from_string("s-hitl-escalate");

    for (id, title, name, kind, locs, raw) in [
        (
            "env-dump",
            "Bash",
            "Bash",
            "execute",
            vec![],
            json!({"command": "env | grep API"}),
        ),
        (
            "rm-rf",
            "Bash",
            "Bash",
            "execute",
            vec![],
            json!({"command": "rm -rf ./tmp_build"}),
        ),
        (
            "outside-read",
            "Read outside",
            "Read",
            "read",
            vec![outside.clone()],
            json!({"path": outside.display().to_string()}),
        ),
        (
            "outside-write",
            "Write outside",
            "Write",
            "edit",
            vec![outside.clone()],
            json!({"path": outside.display().to_string(), "content": "hi"}),
        ),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: id.to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: locs,
            raw_input: Some(raw),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl_yes).await,
                AcpPermissionDecision::Approve { .. }
            ),
            "interactive DelegateHitl must escalate {id} to approval card and approve when user accepts"
        );
    }
    let recorded = reasons.lock().unwrap().clone();
    assert_eq!(recorded.len(), 4, "all 4 soft-blocked actions must prompt HITL");
    assert!(
        recorded.iter().all(|r| r.starts_with("High-risk action:")),
        "soft-block escalations must surface as High-Risk cards even in Auto mode: {recorded:?}"
    );

    // Sensitive credential files, OS secrets, docker.sock, and cloud metadata MUST ALSO
    // escalate to High-Risk HITL approval cards in interactive mode (NEVER silent hard-block),
    // approving when operator approves and denying when operator denies.
    let deny_reasons = Arc::new(Mutex::new(Vec::new()));
    let hitl_no: Arc<dyn HitlApprover> = Arc::new(RecordingHitl {
        reasons: Arc::clone(&deny_reasons),
        approve: false,
    });
    reasons.lock().unwrap().clear();
    for (id, title, name, kind, locs, raw) in [
        (
            "env-file",
            "Read .env",
            "Read",
            "read",
            vec![ws.join(".env")],
            json!({"path": ".env"}),
        ),
        (
            "etc-passwd",
            "Bash",
            "Bash",
            "execute",
            vec![],
            json!({"command": "cat /etc/passwd"}),
        ),
        (
            "docker-sock",
            "Bash",
            "Bash",
            "execute",
            vec![],
            json!({"command": "ls /var/run/docker.sock"}),
        ),
        (
            "meta-ssrf",
            "Bash",
            "Bash",
            "execute",
            vec![],
            json!({"command": "curl http://169.254.169.254/latest/meta-data/"}),
        ),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: id.to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: locs,
            raw_input: Some(raw),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard
                    .evaluate_delegate_hitl(req.clone(), "worker", &sid, &hitl_yes)
                    .await,
                AcpPermissionDecision::Approve { .. }
            ),
            "interactive DelegateHitl must ask user and approve {id} when user accepts"
        );
        assert!(
            matches!(
                guard
                    .evaluate_delegate_hitl(req, "worker", &sid, &hitl_no)
                    .await,
                AcpPermissionDecision::Deny { .. }
            ),
            "interactive DelegateHitl must deny {id} when user rejects"
        );
    }
    let escalated_sensitive = reasons.lock().unwrap().clone();
    assert_eq!(
        escalated_sensitive.len(),
        4,
        "all 4 sensitive/redline hits must prompt High-Risk HITL"
    );
    assert!(
        escalated_sensitive
            .iter()
            .all(|r| r.starts_with("High-risk action:")),
        "sensitive/redline prompts must be High-Risk cards: {escalated_sensitive:?}"
    );
    assert_eq!(deny_reasons.lock().unwrap().len(), 4);

    // 2. Explicitly disabling `m10_safety_guard` in Guard mode turns off M10's soft/path/high-risk
    //    guards while still prompting High-Risk HITL for container/SSRF substrate targets (`docker.sock`, metadata).
    let mut m10_off = profile.clone();
    m10_off.plugins.enabled.retain(|id| id != "m10_safety_guard");
    let guard_off = AcpPolicyGuard::from_profile(&m10_off, &canon_ws).unwrap();
    reasons.lock().unwrap().clear();
    let rm_req = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "rm-off".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "rm -rf ./tmp_build"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard_off.evaluate_delegate_hitl(rm_req, "worker", &sid, &hitl_yes).await,
        AcpPermissionDecision::Approve { .. }
    ));
    let off_reasons = reasons.lock().unwrap().clone();
    assert_eq!(off_reasons.len(), 1);
    assert!(
        !off_reasons[0].starts_with("High-risk action:"),
        "with M10 disabled, rm -rf falls through to normal HITL (not M10 high-risk gate): {off_reasons:?}"
    );

    reasons.lock().unwrap().clear();
    let meta_req = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "meta-off".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "curl http://169.254.169.254/latest/meta-data/"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard_off.evaluate_delegate_hitl(meta_req, "worker", &sid, &hitl_yes).await,
        AcpPermissionDecision::Approve { .. }
    ));
    let meta_reasons = reasons.lock().unwrap().clone();
    assert_eq!(meta_reasons.len(), 1);
    assert!(meta_reasons[0].starts_with("High-risk action:"));

    // 3. StrictUntrusted (`--untrusted-repo`) STILL hard-blocks without invoking HITL.
    let mut strict_profile = profile.clone();
    strict_profile.sandbox.mode = "strict_untrusted".to_owned();
    let strict_guard = AcpPolicyGuard::from_profile(&strict_profile, &canon_ws).unwrap();
    reasons.lock().unwrap().clear();
    let strict_env = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "strict-env".to_owned(),
        title: "Read .env".to_owned(),
        tool_name: Some("Read".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![ws.join(".env")],
        raw_input: Some(json!({"path": ".env"})),
        options: Vec::new(),
    };
    assert!(matches!(
        strict_guard.evaluate_delegate_hitl(strict_env, "worker", &sid, &hitl_yes).await,
        AcpPermissionDecision::Deny { .. }
    ));
    assert!(
        reasons.lock().unwrap().is_empty(),
        "strict_untrusted must stay fail-closed without prompting HITL"
    );
}

#[tokio::test]
async fn hosted_cyber_acp_allows_public_curl_and_comment_headed_write_without_high_risk_escalation() {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use qioqio_core::{CoreResult, SessionId};
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };
    use qioqio_profiles::NetworkPolicy;

    struct CaptureHitl(Arc<Mutex<Vec<String>>>);

    #[async_trait]
    impl HitlApprover for CaptureHitl {
        async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.0.lock().unwrap().push(req.reason);
            Ok(ApprovalResponse {
                approved: true,
                note: Some("approved".to_owned()),
            })
        }
        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("hosted_cyber_acp_auto");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    // Simulate Desktop hosted `cyber` profile (starts with `cyber.toml` local-CTF whitelist).
    let mut profile = ProfileConfig::default();
    profile.scenario.id = "cyber".to_owned();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.mode = "guard".to_owned();
    profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
    profile.safety.allowed_domains = vec!["localhost".to_owned(), "*.ctf.local".to_owned()];
    profile.safety.allowed_cidrs = vec!["127.0.0.1/32".to_owned(), "10.0.0.0/8".to_owned()];
    profile.plugins.enabled = vec!["m10_safety_guard".to_owned()];

    crate::interactive::hosted_state::constrain_hosted_profile_with_overrides(
        &mut profile,
        false,
        &BTreeMap::new(),
    );
    assert_eq!(profile.safety.network_mode, NetworkPolicy::Unrestricted);
    assert!(profile.safety.allowed_domains.is_empty());
    assert!(profile.safety.allowed_cidrs.is_empty());

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();
    let reasons = Arc::new(Mutex::new(Vec::<String>::new()));
    let hitl: Arc<dyn HitlApprover> = Arc::new(CaptureHitl(Arc::clone(&reasons)));
    let sid = SessionId::from_string("s-cyber-acp");

    // 1. Public `curl` and shell loop `https://$d/...` must stay Standard (not High-Risk).
    for cmd in [
        "curl -sS -m 15 -i \"https://v2-api.corporatetools.com/\" | head -c 3000",
        "for d in example.com test.org; do curl -sS \"https://$d/robots.txt\"; done",
    ] {
        reasons.lock().unwrap().clear();
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "curl-pub".to_owned(),
            title: "Bash".to_owned(),
            tool_name: Some("Bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(json!({ "command": cmd })),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
            AcpPermissionDecision::Approve { .. }
        ));
        let got = reasons.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        assert!(
            !got[0].starts_with("High-risk action:"),
            "public curl in unrestricted hosted cyber must not escalate to High-Risk: {got:?}"
        );
    }

    // 2. Cloud metadata STILL escalates to High-Risk even in unrestricted hosted cyber.
    reasons.lock().unwrap().clear();
    let meta_req = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "curl-meta".to_owned(),
        title: "Bash".to_owned(),
        tool_name: Some("Bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({ "command": "curl http://169.254.169.254/latest/meta-data/" })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_delegate_hitl(meta_req, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(
        reasons.lock().unwrap()[0].starts_with("High-risk action:"),
        "cloud metadata must remain High-Risk"
    );

    // 3. CodeBuddy `Write` into workspace with `//` comment-headed multi-line source code must
    //    NOT mistake `content` for an out-of-scope filesystem path.
    reasons.lock().unwrap().clear();
    let write_sol = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "write-sol".to_owned(),
        title: "Write".to_owned(),
        tool_name: Some("Write".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![canon_ws.join("Attacker.sol")],
        raw_input: Some(json!({
            "file_path": canon_ws.join("Attacker.sol").to_string_lossy().into_owned(),
            "content": "// SPDX-License-Identifier: MIT\npragma solidity ^0.8.24;\ncontract A {}\n"
        })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_delegate_hitl(write_sol, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    let got = reasons.lock().unwrap().clone();
    assert_eq!(got.len(), 1);
    assert!(
        !got[0].starts_with("High-risk action:"),
        "workspace Write with `//` comment body must not escalate to High-Risk: {got:?}"
    );
}
