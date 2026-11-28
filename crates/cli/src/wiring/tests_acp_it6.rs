use std::path::PathBuf;
use std::sync::Arc;

use qioqio_adapters::{AcpPermissionDecision, AcpPermissionRequest};
use qioqio_core::{CoreResult, SandboxKind, SessionId};
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};

use super::acp_guard::AcpPolicyGuard;
use super::tests::TestTempDir;

#[tokio::test]
async fn acp_policy_guard_it6_closes_multi_file_uri_chaining() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    };

    struct CountingHitl(Arc<AtomicUsize>, bool);

    #[async_trait::async_trait]
    impl HitlApprover for CountingHitl {
        async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalResponse {
                approved: self.1,
                note: Some(if self.1 { "y" } else { "eof" }.to_owned()),
            })
        }

        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: true,
                answer: "ok".to_owned(),
            })
        }
    }

    let tmp = TestTempDir::new("it6_hardening");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = vec![".".to_owned()];
    profile.safety.allowed_domains = vec!["target.local".to_owned()];
    profile.safety.allowed_cidrs.clear();

    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let hitl_yes_calls = Arc::new(AtomicUsize::new(0));
    let hitl_yes: Arc<dyn HitlApprover> =
        Arc::new(CountingHitl(Arc::clone(&hitl_yes_calls), true));
    let hitl_eof_calls = Arc::new(AtomicUsize::new(0));
    let hitl_eof: Arc<dyn HitlApprover> =
        Arc::new(CountingHitl(Arc::clone(&hitl_eof_calls), false));
    let sid = SessionId::from_string("s-it6-unit");

    let read_chained = [
        ("url", format!("https://target.local/?a={ws_uri}#file:///etc/passwd")),
        ("url", format!("https://target.local/?a={ws_uri}?b=file:///etc/passwd")),
        ("custom", format!("{ws_uri} file:///etc/passwd")),
        ("custom", format!("{ws_uri}#file:///etc/passwd")),
        ("uri", format!("{ws_uri}#file:///etc/passwd")),
        ("path", format!("{ws_uri}#file:///etc/passwd")),
        ("url", format!("{ws_uri}+file:/etc/passwd")),
    ];

    for (field, val) in read_chained {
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
                guard.evaluate_delegate_hitl(req.clone(), "worker", &sid, &hitl_eof).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl EOF must hard-deny {field}={val}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl_yes).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl y must hard-deny {field}={val}"
        );
    }

    for raw in [
        json!({"command": format!("echo https://target.local/?a={ws_uri}#file:///etc/passwd")}),
        json!({"command": format!("echo a={ws_uri}+file:///etc/passwd")}),
    ] {
        let req = AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: "bash".to_owned(),
            tool_name: Some("bash".to_owned()),
            tool_kind: Some("execute".to_owned()),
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
                guard.evaluate_delegate_hitl(req.clone(), "worker", &sid, &hitl_eof).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl EOF must hard-deny {raw}"
        );
        assert!(
            matches!(
                guard.evaluate_delegate_hitl(req, "worker", &sid, &hitl_yes).await,
                AcpPermissionDecision::Deny { .. }
            ),
            "delegate_hitl y must hard-deny {raw}"
        );
    }

    assert_eq!(hitl_eof_calls.load(Ordering::SeqCst), 0);
    assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 0);

    // Positive controls
    for url in [
        format!("{ws_uri}?v=1"),
        "https://target.local/api?a=b".to_owned(),
        "https://target.local/profile:/v1".to_owned(),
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
            guard.evaluate_delegate_hitl(ok_read, "worker", &sid, &hitl_yes).await,
            AcpPermissionDecision::Approve { .. }
        ));
    }
    assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 0);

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
        guard.evaluate_delegate_hitl(ok_write_legit, "worker", &sid, &hitl_yes).await,
        AcpPermissionDecision::Approve { .. }
    ));
    assert_eq!(hitl_yes_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn acp_policy_guard_evaluate_safe_and_blackboard_works() {
    let tmp = TestTempDir::new("acp_safe_bb");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("lib.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(ws.join(".env"), "KEY=secret\n").unwrap();
    let canon_ws = std::fs::canonicalize(&ws).unwrap();

    let mut profile = ProfileConfig::default();
    profile.sandbox.kind = SandboxKind::Local;
    profile.sandbox.writable_paths = Vec::new();
    let guard = AcpPolicyGuard::from_profile(&profile, &canon_ws).unwrap();

    let mk = |title: &str, name: &str, kind: Option<&str>, locs: Vec<PathBuf>, raw: Option<Value>| {
        AcpPermissionRequest {
            session_id: "s".to_owned(),
            tool_call_id: "c".to_owned(),
            title: title.to_owned(),
            tool_name: Some(name.to_owned()),
            tool_kind: kind.map(str::to_owned),
            locations: locs,
            raw_input: raw,
            options: Vec::new(),
        }
    };

    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&mk("read_file lib.rs", "read_file", Some("read"), vec![PathBuf::from("lib.rs")], None)),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&mk("bb_write", "bb_write", None, vec![], Some(json!({"key": "f/1", "value": "ok"})))),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&mk("bb_claim_intent", "bb_claim_intent", None, vec![], Some(json!({"key": "t/1", "owner": "r"})))),
        AcpPermissionDecision::Approve { .. }
    ));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&mk("write_file lib.rs", "write_file", Some("edit"), vec![PathBuf::from("lib.rs")], None)),
        AcpPermissionDecision::Deny { .. }
    ));
    assert!(matches!(
        guard.evaluate_safe_and_blackboard(&mk("bash", "bash", Some("execute"), vec![], Some(json!({"command": "echo hi"})))),
        AcpPermissionDecision::Deny { .. }
    ));
}
