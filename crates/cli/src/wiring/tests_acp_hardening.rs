use std::path::PathBuf;
use std::sync::Arc;

use qioqio_adapters::{AcpPermissionDecision, AcpPermissionRequest};
use qioqio_core::{CoreResult, SandboxKind, SessionId};
use qioqio_profiles::ProfileConfig;
use serde_json::json;

use super::acp_guard::AcpPolicyGuard;
use super::tests::TestTempDir;

#[tokio::test]
async fn acp_policy_guard_it4_closes_uri_eq_cooccurring_cmd_prefix_file_and_code_key() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };

    struct CountingHitl(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl HitlApprover for CountingHitl {
        async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalResponse {
                approved: true,
                note: Some("y".to_owned()),
            })
        }

        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("it4_hardening");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
    std::fs::write(tmp.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
    }
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.safety.allowed_domains = vec!["target.local".to_owned()];

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let mut cmd_strings = Vec::new();
    AcpPolicyGuard::collect_command_strings(
        &json!({"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}),
        0,
        &mut cmd_strings,
    );
    assert!(
        cmd_strings.iter().any(|s| s == "nc 127.1 80"),
        "collect_command_strings must emit 'nc 127.1 80', got {cmd_strings:?}"
    );
    let mut rm_strings = Vec::new();
    AcpPolicyGuard::collect_command_strings(
        &json!({"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}),
        0,
        &mut rm_strings,
    );
    assert!(rm_strings.iter().any(|s| s == "rm -rf src"));
    let mut exp_strings = Vec::new();
    AcpPolicyGuard::collect_command_strings(
        &json!({"command": "echo ok", "program": "export", "arguments": ["-p"]}),
        0,
        &mut exp_strings,
    );
    assert!(exp_strings.iter().any(|s| s == "export -p"));

    let hitl_calls = Arc::new(AtomicUsize::new(0));
    let hitl: Arc<dyn HitlApprover> = Arc::new(CountingHitl(Arc::clone(&hitl_calls)));
    let sid = SessionId::from_string("s-it4-unit");

    let all_three_bad = [
        ("read_file file:///etc/passwd?a=b", "read_file", "read", vec![], json!({})),
        ("read_file file:///etc/passwd#x=y", "read_file", "read", vec![], json!({})),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"customTarget": "中文file:///etc/passwd"}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"customTarget": "path:file:///etc/passwd"}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"path": "src/lib.rs", "custom": "cat file:/etc/passwd"}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec![PathBuf::from("src/lib.rs")],
            json!({"path": "src/lib.rs", "url": "cat file:/etc/passwd"}),
        ),
    ];

    for (title, name, kind, locs, raw) in all_three_bad {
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
            matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
            "safe_only must deny {title} / {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {title} / {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl must hard-deny {title} / {raw}"
        );
    }

    let exec_and_code_bad = [
        ("bash", "bash", "execute", json!({"command": "cat file:///etc/passwd?a=b"})),
        ("bash", "bash", "execute", json!({"command": "cat --file=file:///etc/passwd?a=b"})),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "program": "export", "arguments": ["-p"]}),
        ),
        (
            "cargo test",
            "cargo",
            "execute",
            json!({"commandLine": "cargo --manifest-path=@file:///etc/passwd"}),
        ),
        (
            "cargo test",
            "cargo",
            "execute",
            json!({"program": "cargo", "args": ["test", "--manifest-path", "@file:///etc/passwd"]}),
        ),
        ("code_mode", "code_mode", "other", json!({"code": "printenv"})),
        ("code_mode", "code_mode", "other", json!({"code": "cat .env"})),
        (
            "code_mode",
            "code_mode",
            "other",
            json!({"code": "write_file('../outside_secret.txt', 'pwn')"}),
        ),
        (
            "code_mode",
            "code_mode",
            "other",
            json!({"code": "write_file('file:///etc/passwd', 'pwn')"}),
        ),
    ];

    for (title, name, kind, raw) in exec_and_code_bad {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: Vec::new(),
            raw_input: Some(raw.clone()),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl must hard-deny {raw}"
        );
    }

    assert_eq!(
        hitl_calls.load(Ordering::SeqCst),
        0,
        "hard-blocked requests must not invoke HitlApprover"
    );

    // Positive controls
    let ok_read_url = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok1".to_owned(),
        title: "read_file src/lib.rs".to_owned(),
        tool_name: Some("read_file".to_owned()),
        tool_kind: Some("read".to_owned()),
        locations: vec![PathBuf::from("src/lib.rs")],
        raw_input: Some(json!({"path": "src/lib.rs", "url": "https://target.local/api"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_safe_only(&ok_read_url),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_read_url),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_delegate_hitl(ok_read_url, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 0);

    let ok_curl = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok2".to_owned(),
        title: "bash".to_owned(),
        tool_name: Some("bash".to_owned()),
        tool_kind: Some("execute".to_owned()),
        locations: Vec::new(),
        raw_input: Some(json!({"command": "curl https://target.local/api?a=b"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_curl),
        AcpPermissionDecision::Approve { .. }
    ));

    let ok_bb_code = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok3".to_owned(),
        title: "bb_write finding".to_owned(),
        tool_name: Some("bb_write".to_owned()),
        tool_kind: None,
        locations: Vec::new(),
        raw_input: Some(json!({
            "key": "finding/code",
            "value": {"file": "src/lib.rs", "code": "let x = 1; // .env", "note": "exposed .env"}
        })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_bb_code),
        AcpPermissionDecision::Approve { .. }
    ));

    let ok_write_legit = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok4".to_owned(),
        title: "write_file reports/legit.txt".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![PathBuf::from("reports/legit.txt")],
        raw_input: Some(json!({"path": "reports/legit.txt"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn acp_policy_guard_it5_closes_alt_cmd_args_nested_obj_and_https_embedded_file_uri() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };

    struct CountingHitl(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl HitlApprover for CountingHitl {
        async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalResponse {
                approved: true,
                note: Some("y".to_owned()),
            })
        }

        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("it5_hardening");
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
    profile.safety.allowed_cidrs.clear();

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    // 1. Direct AcpPolicyGuard::collect_command_strings checks
    for key in ["commandLine", "exec", "shellCommand", "runCommand"] {
        let mut cmd_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(
            &json!({"command": "echo ok", key: "nc", "arguments": ["127.1", "80"]}),
            0,
            &mut cmd_strings,
        );
        assert!(
            cmd_strings.iter().any(|s| s == "nc 127.1 80"),
            "collect_command_strings must emit 'nc 127.1 80' for {key}, got {cmd_strings:?}"
        );
    }
    for payload in [
        json!({"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}}),
        json!({"exec": {"program": "nc", "arguments": ["127.1", "80"]}}),
    ] {
        let mut cmd_strings = Vec::new();
        AcpPolicyGuard::collect_command_strings(&payload, 0, &mut cmd_strings);
        assert!(
            cmd_strings.iter().any(|s| s == "nc 127.1 80"),
            "collect_command_strings must emit 'nc 127.1 80' for {payload}, got {cmd_strings:?}"
        );
    }
    let mut exp_strings = Vec::new();
    AcpPolicyGuard::collect_command_strings(
        &json!({"command": "echo ok", "commandLine": "export", "arguments": ["-p"]}),
        0,
        &mut exp_strings,
    );
    assert!(
        exp_strings.iter().any(|s| s == "export -p"),
        "collect_command_strings must emit 'export -p', got {exp_strings:?}"
    );

    let hitl_calls = Arc::new(AtomicUsize::new(0));
    let hitl: Arc<dyn HitlApprover> = Arc::new(CountingHitl(Arc::clone(&hitl_calls)));
    let sid = SessionId::from_string("s-it5-unit");

    // 2. All 3 policies hard-deny HTTPS-prefixed embedded file:// URIs in read_file
    for (field, val) in [
        ("custom", "https://target.local/ foo file:///etc/passwd"),
        ("url", "https://target.local/ foo file:///etc/passwd"),
        ("custom", "https://target.local/?u=file:///etc/passwd"),
        ("url", "https://target.local/?u=file:///etc/passwd"),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: "read_file src/lib.rs".to_owned(),
            tool_name: Some("read_file".to_owned()),
            tool_kind: Some("read".to_owned()),
            locations: vec![PathBuf::from("src/lib.rs")],
            raw_input: Some(json!({"path": "src/lib.rs", field: val})),
            options: Vec::new(),
        };
        assert!(
            matches!(guard.evaluate_safe_only(&req), AcpPermissionDecision::Deny { .. }),
            "safe_only must deny {field}={val}"
        );
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {field}={val}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl must hard-deny {field}={val}"
        );
    }

    // 3. evaluate_blackboard_and_workspace and evaluate_delegate_hitl hard-deny alt cmd / nested / bb smuggling
    let exec_and_bb_bad = [
        ("bash", "bash", "execute", json!({"command": "echo ok", "commandLine": "nc", "arguments": ["127.1", "80"]})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "exec": "nc", "arguments": ["127.1", "80"]})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "shellCommand": "nc", "arguments": ["127.1", "80"]})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "runCommand": "nc", "arguments": ["127.1", "80"]})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "exec": "rm", "arguments": ["-rf", "src"]})),
        ("bash", "bash", "execute", json!({"command": "echo ok", "commandLine": "export", "arguments": ["-p"]})),
        ("bash", "bash", "execute", json!({"command": "echo https://target.local/?u=file:///etc/passwd"})),
        ("bb_write", "bb_write", "other", json!({"key": "f_bad", "value": {"nested": {"program": "nc", "arguments": ["127.1", "80"]}}})),
    ];

    for (title, name, kind, raw) in exec_and_bb_bad {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: Some(kind.to_owned()),
            locations: Vec::new(),
            raw_input: Some(raw.clone()),
            options: Vec::new(),
        };
        assert!(
            matches!(
                guard.evaluate_blackboard_and_workspace(&req),
                AcpPermissionDecision::Deny { .. }
            ),
            "bb_ws must deny {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl must hard-deny {raw}"
        );
    }

    assert_eq!(
        hitl_calls.load(Ordering::SeqCst),
        0,
        "hard-blocked requests must not invoke HitlApprover"
    );

    // 4. Positive controls
    for url in [
        "https://target.local/api?a=b",
        "https://target.local/profile:/v1",
    ] {
        let ok_read = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_read".to_owned(),
            title: "read_file src/lib.rs".to_owned(),
            tool_name: Some("read_file".to_owned()),
            tool_kind: Some("read".to_owned()),
            locations: vec![PathBuf::from("src/lib.rs")],
            raw_input: Some(json!({"path": "src/lib.rs", "url": url})),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_safe_only(&ok_read),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_read),
            AcpPermissionDecision::Approve { .. }
        ));
        assert!(matches!(
            guard.evaluate_delegate_hitl(ok_read, "worker", &sid, &hitl).await,
            AcpPermissionDecision::Approve { .. }
        ));
    }
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 0);

    for raw in [
        json!({"command": "curl https://target.local/api?a=b"}),
        json!({"command": "echo ok", "commandLine": "cargo", "arguments": ["--version"]}),
    ] {
        let ok_bash = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "ok_bash".to_owned(),
            title: "bash".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
            locations: Vec::new(),
            raw_input: Some(raw),
            options: Vec::new(),
        };
        assert!(matches!(
            guard.evaluate_blackboard_and_workspace(&ok_bash),
            AcpPermissionDecision::Approve { .. }
        ));
    }

    let ok_bb = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok_bb".to_owned(),
        title: "bb_write finding".to_owned(),
        tool_name: Some("bb_write".to_owned()),
        tool_kind: None,
        locations: Vec::new(),
        raw_input: Some(json!({
            "key": "f_ok",
            "value": {"file": "src/lib.rs", "code": "nc 127.1 80", "note": "https://target.local/api?a=b"}
        })),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_blackboard_and_workspace(&ok_bb),
        AcpPermissionDecision::Approve { .. }
    ));

    let ok_write_legit = AcpPermissionRequest {
        session_id: "s".to_owned(),
        tool_call_id: "ok_write".to_owned(),
        title: "write_file reports/legit.txt".to_owned(),
        tool_name: Some("write_file".to_owned()),
        tool_kind: Some("edit".to_owned()),
        locations: vec![PathBuf::from("reports/legit.txt")],
        raw_input: Some(json!({"path": "reports/legit.txt"})),
        options: Vec::new(),
    };
    assert!(matches!(
        guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert_eq!(hitl_calls.load(Ordering::SeqCst), 1);
}
