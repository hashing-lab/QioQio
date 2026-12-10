//! `guard` (denylist-only) default posture tests: zero-allowlist provisioning, credential
//! red lines, tiered HITL escalation (allow once / allow session / deny, red-alert
//! two-phase), cloud-metadata detection, hot-switching, and headless deny.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, CoreResult, HookDecision, PluginContext, SandboxKind, SandboxProvider,
    SessionId, SessionState, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_sandbox::net_proxy_guard::HARNESS_POLICY_BLOCK_PREFIX;
use qioqio_sandbox::SandboxMode;

use crate::m10_safety_guard::HitlApprover;
use qioqio_core::HarnessPlugin;

use super::super::{SandboxIsolationConfig, SandboxIsolationPlugin};
use super::support::MockSandbox;

fn ws_ctx(ws: &Path) -> (PluginContext, ToolContext) {
    let log = Arc::new(qioqio_core::InMemoryEventLog::new());
    let session = Arc::new(qioqio_core::DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        qioqio_core::BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: qioqio_core::ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext {
        session_id: pctx.session_id.clone(),
        agent_id: pctx.agent_id.clone(),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        read_only: false,
        env: BTreeMap::new(),
        sandbox: None,
        sandbox_handle: None,
        cancel: None,
        tool_runner: None,
    };
    (pctx, tctx)
}

fn write_call(path: &str) -> ToolCallSpec {
    ToolCallSpec {
        call_id: ToolCallId::from_string("c1".to_owned()),
        name: "write".to_owned(),
        arguments: serde_json::json!({ "path": path, "content": "hi" }),
        opaque_state: None,
    }
}

/// Scripted HITL approver: records questions, answers each with the next scripted value.
#[derive(Default)]
struct ScriptedApprover {
    answers: Mutex<Vec<String>>,
    asked: std::sync::atomic::AtomicUsize,
}

impl ScriptedApprover {
    fn with_answers(answers: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().map(|s| (*s).to_owned()).collect()),
            asked: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl crate::m10_safety_guard::HitlApprover for ScriptedApprover {
    async fn request_approval(
        &self,
        _req: crate::m10_safety_guard::ApprovalRequest,
    ) -> CoreResult<crate::m10_safety_guard::ApprovalResponse> {
        Ok(crate::m10_safety_guard::ApprovalResponse {
            approved: false,
            note: Some("n/a".to_owned()),
        })
    }

    async fn ask_user(
        &self,
        req: crate::m10_safety_guard::AskUserRequest,
    ) -> CoreResult<crate::m10_safety_guard::AskUserResponse> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            (1..=3).contains(&req.options.len()),
            "escalation options: phase-1 = 3 choices, phase-2 confirmation = 2, got {}",
            req.options.len()
        );
        if req.high_risk {
            // Phase-1 red alert defaults to Deny; phase-2 confirmation defaults to Cancel.
            assert!(
                req.default_option
                    .as_deref()
                    .is_some_and(|d| d.starts_with('3') || d.starts_with('n')),
                "high-risk default must stay on the safe choice: {:?}",
                req.default_option
            );
        }
        let mut answer = self
            .answers
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| "3) Deny".to_owned());
        // Mirror the UI contract: plain Enter submits the request's default option.
        if answer.trim().is_empty() {
            answer = req.default_option.clone().unwrap_or(answer);
        }
        Ok(crate::m10_safety_guard::AskUserResponse {
            answered: true,
            answer,
        })
    }
}

fn ws_config() -> SandboxIsolationConfig {
    SandboxIsolationConfig {
        kind: SandboxKind::Local,
        ..SandboxIsolationConfig::default()
    }
}

fn next_static() -> qioqio_core::ToolCallNext<'static> {
    qioqio_core::ToolCallNext::new(|_call: ToolCallSpec| {
        Box::pin(async move { Ok(ToolOutput::ok("executed")) })
    })
}

#[tokio::test]
async fn ws_provider_missing_degrades_to_app_only_instead_of_blocking() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, _tctx) = ws_ctx(tmp.path());
    let mut start = qioqio_core::AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: tmp.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None);
    let decision = plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(
        matches!(decision, HookDecision::Continue),
        "guard must not block when no provider is bound: {decision:?}"
    );
    let status = plugin.sandbox_status();
    assert_eq!(status.backend, "app-only");
    assert!(status.degrade_reason.is_some());
}

#[tokio::test]
async fn guard_provision_denywrite_blacklist_and_network() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, _tctx) = ws_ctx(tmp.path());

    let mock = Arc::new(MockSandbox {
        kind: SandboxKind::Local,
        work_dir: tmp.path().to_path_buf(),
        fail_provision: false,
        provision_calls: Default::default(),
        teardown_calls: Default::default(),
    });
    let plugin = SandboxIsolationPlugin::new(
        ws_config(),
        Some(Arc::clone(&mock) as Arc<dyn SandboxProvider>),
        None,
    );
    let mut start = qioqio_core::AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: tmp.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let decision = plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(matches!(decision, HookDecision::Continue));

    // Denylist-only posture: NO toolchain-cache whitelist enumeration anywhere —
    // the workspace is writable and everything else in the world stays writable too.
    let handle = start.sandbox_handle.clone().unwrap();
    assert!(
        handle.writable_paths.iter().any(|p| p == tmp.path()),
        "workspace must be writable: {:?}",
        handle.writable_paths
    );
    assert!(
        !handle
            .writable_paths
            .iter()
            .any(|p| p.ends_with(".cargo/registry") || p.ends_with(".npm")),
        "guard must not enumerate toolchain caches: {:?}",
        handle.writable_paths
    );
    assert!(handle.network_allowed, "guard keeps network open");
    // The OS list is the WRITE-only blacklist: ~/.ssh present (write denied), while
    // system dirs (/etc /usr /bin /sbin) are deny-write targets too.
    assert!(
        handle.denied_paths.iter().any(|p| p.ends_with(".ssh")),
        "~/.ssh must be deny-write: {:?}",
        handle.denied_paths
    );
    assert!(
        handle.denied_paths.iter().any(|p| p == std::path::Path::new("/etc")),
        "/etc must be deny-write: {:?}",
        handle.denied_paths
    );
    assert_eq!(plugin.sandbox_status().backend, "os");
}

#[tokio::test]
async fn guard_metadata_target_triggers_red_alert_two_phase() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // LIFO: phase-1 `2) Allow session`, phase-2 explicit confirm.
    let approver = ScriptedApprover::with_answers(&["y", "2) Allow session"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None)
        .with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let curl = ToolCallSpec {
        call_id: ToolCallId::from_string("m1".to_owned()),
        name: "bash_pty".to_owned(),
        arguments: serde_json::json!({
            "command": "curl -s http://169.254.169.254/latest/meta-data/iam/security-credentials/"
        }),
        opaque_state: None,
    };
    let next = next_static();
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, curl.clone(), next)
        .await
        .expect("session-approved metadata access must execute");
    assert_eq!(out.content, "executed");
    assert_eq!(approver.asked(), 2, "red alert + second confirmation");

    // "Allow for session": the same target is never re-asked.
    let next2 = next_static();
    plugin
        .wrap_tool_call(&pctx, &tctx, curl, next2)
        .await
        .unwrap();
    assert_eq!(approver.asked(), 2, "session metadata bypass must persist");
}

#[tokio::test]
async fn guard_metadata_default_enter_and_headless_safely_deny() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // Blind Enter submits the safe default `3) Deny`.
    let approver = ScriptedApprover::with_answers(&[""]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None)
        .with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let curl = ToolCallSpec {
        call_id: ToolCallId::from_string("m2".to_owned()),
        name: "bash_pty".to_owned(),
        arguments: serde_json::json!({ "command": "curl http://100.100.100.200/latest/top.txt" }),
        opaque_state: None,
    };
    let next = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, curl.clone(), next)
        .await
        .expect_err("blind Enter on metadata red alert must stay denied");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert_eq!(approver.asked(), 1);

    // Headless: deterministic deny, no approver, no hang.
    let headless = SandboxIsolationPlugin::new(ws_config(), None, None);
    let next2 = next_static();
    let err2 = headless
        .wrap_tool_call(&pctx, &tctx, curl, next2)
        .await
        .expect_err("headless metadata access must deny");
    assert!(err2.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn guard_cross_workspace_prompt_can_be_disabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let cfg = SandboxIsolationConfig {
        cross_workspace_write_prompt: false,
        ..ws_config()
    };
    // High-risk blacklists still escalate; ordinary out-of-workspace writes do not.
    let approver = ScriptedApprover::with_answers(&["3) Deny"]);
    let plugin = SandboxIsolationPlugin::new(cfg, None, None)
        .with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let outside = home_downloads();
    let next = next_static();
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/quiet.md", outside.display())), next)
        .await
        .expect("cross-workspace reminder disabled: plain write passes silently");
    assert_eq!(out.content, "executed");
    assert_eq!(approver.asked(), 0, "no prompt for the silenced reminder tier");
}

#[tokio::test]
async fn ws_credential_read_is_high_risk_and_two_phase_confirmed() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // LIFO: phase-1 answer "1) Allow once", phase-2 answer "y) Confirm Allow".
    let approver = ScriptedApprover::with_answers(&["y) Confirm Allow", "1) Allow once"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = Arc::clone(&seen);
    let next = qioqio_core::ToolCallNext::new(move |call: ToolCallSpec| {
        seen2.lock().unwrap().push(call.name);
        Box::pin(async move { Ok(ToolOutput::ok("secret content")) })
    });
    // Interactive: reading ~/.ssh escalates (red alert, 2-phase) and CAN be approved.
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, write_call("~/.ssh/id_ed25519"), next)
        .await
        .expect("high-risk approval must allow the read");
    assert_eq!(out.content, "secret content");
    assert_eq!(approver.asked(), 2, "red-alert prompt + second confirmation");
    assert_eq!((*seen.lock().unwrap()).len(), 1);

    // Headless (no approver): deterministic deny, never a hang.
    let headless = SandboxIsolationPlugin::new(ws_config(), None, None);
    let next2 = next_static();
    let err = headless
        .wrap_tool_call(&pctx, &tctx, write_call("~/.ssh/id_ed25519"), next2)
        .await
        .expect_err("headless credential read must deny");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn ws_out_of_workspace_write_escalates_deny_returns_policy_block() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let approver = ScriptedApprover::with_answers(&["3) Deny"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let next = next_static();
    let outside = home_downloads();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/report.md", outside.display())), next)
        .await
        .expect_err("denied write must fail");
    assert!(
        err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX),
        "deny must return [HARNESS_POLICY_BLOCK: DO_NOT_BYPASS]: {err}"
    );
    assert_eq!(approver.asked(), 1);
}

#[tokio::test]
async fn ws_allow_once_executes_and_revokes_grant() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let approver = ScriptedApprover::with_answers(&["1) Allow once", "1) Allow once"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let outside = home_downloads();
    let target = format!("{}/report.md", outside.display());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = Arc::clone(&seen);
    let next = qioqio_core::ToolCallNext::new(move |call: ToolCallSpec| {
        seen2.lock().unwrap().push(call.name);
        Box::pin(async move { Ok(ToolOutput::ok("executed")) })
    });

    // Headless (no provider bound): the app-layer guard is the only enforcement, so an
    // allow-once answer lets the call proceed immediately without a model re-send.
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&target), next)
        .await
        .unwrap();
    assert_eq!(out.content, "executed");
    assert_eq!(approver.asked(), 1);

    // Second call asks again: the allow-once grant was revoked after the first call.
    let next2 = next_static();
    let _ = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&target), next2)
        .await
        .unwrap();
    assert_eq!(approver.asked(), 2);
    assert_eq!((*seen.lock().unwrap()).len(), 1, "first call executed via the recording next");
}

#[tokio::test]
async fn ws_allow_once_revoked_when_the_tool_future_is_dropped() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("report.md");
    let (pctx, tctx) = ws_ctx(workspace.path());
    let approver = ScriptedApprover::with_answers(&["3) Deny", "1) Allow once"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None)
        .with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);

    let (started, ready) = tokio::sync::oneshot::channel();
    let started = Mutex::new(Some(started));
    let suspended = qioqio_core::ToolCallNext::new(move |_| {
        let started = started.lock().unwrap().take().unwrap();
        Box::pin(async move {
            started.send(()).unwrap();
            std::future::pending().await
        })
    });
    let mut tool = Box::pin(plugin.wrap_tool_call(
        &pctx,
        &tctx,
        write_call(&target.to_string_lossy()),
        suspended,
    ));
    tokio::select! {
        res = &mut tool => panic!("Expected a suspended tool, got {res:?}"),
        res = ready => res.unwrap(),
    }
    drop(tool);
    let denied = plugin.wrap_tool_call(
        &pctx,
        &tctx,
        write_call(&target.to_string_lossy()),
        next_static(),
    ).await;
    assert!(denied.is_err());
    assert_eq!(approver.asked(), 2);
}

#[tokio::test]
async fn ws_allow_for_session_skips_repeated_prompts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let approver = ScriptedApprover::with_answers(&["2) Allow for this session"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let outside = home_downloads();
    let target = format!("{}/a.md", outside.display());

    let next = next_static();
    plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&target), next)
        .await
        .unwrap();
    assert_eq!(approver.asked(), 1);

    // Subsequent writes in the same directory pass without prompting.
    let next2 = next_static();
    plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/b.md", outside.display())), next2)
        .await
        .unwrap();
    assert_eq!(approver.asked(), 1, "session grant must suppress re-prompting");

    let status = plugin.sandbox_status();
    assert!(
        status
            .session_allowed_paths
            .iter()
            .any(|p| Path::new(p) == outside.as_path()),
        "session grants recorded: {:?}",
        status.session_allowed_paths
    );
}

#[tokio::test]
async fn ws_standard_default_enter_immediately_allows_once() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // Plain Enter submits the request's default option: `1) Allow once`.
    let approver = ScriptedApprover::with_answers(&[""]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let outside = home_downloads();
    let next = next_static();
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/out.md", outside.display())), next)
        .await
        .expect("default-Enter must allow the standard write");
    assert_eq!(out.content, "executed");
    assert_eq!(approver.asked(), 1, "standard tier is single-phase");
}

#[tokio::test]
async fn ws_highrisk_default_enter_safely_denies() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // Blind Enter on the red-alert prompt submits the safe default `3) Deny`.
    let approver = ScriptedApprover::with_answers(&[""]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let next = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call("~/.aws/credentials"), next)
        .await
        .expect_err("blind Enter on high-risk must stay denied");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert_eq!(approver.asked(), 1, "phase-1 deny stops before confirmation");
}

#[tokio::test]
async fn ws_highrisk_allow_then_cancelled_confirmation_stays_denied() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // LIFO: phase-1 picks Allow once, phase-2 confirmation left empty -> default `n) Cancel`.
    let approver = ScriptedApprover::with_answers(&["", "1) Allow once"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let next = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call("~/.zshrc"), next)
        .await
        .expect_err("cancelled second confirmation must stay denied");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert_eq!(approver.asked(), 2);
}

#[tokio::test]
async fn ws_highrisk_allow_with_explicit_confirmation_executes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    // LIFO: phase-1 `2) Allow session`, phase-2 explicit confirm; the persistence
    // injection point (.aiignore) then executes AND stays writable for the session.
    let approver = ScriptedApprover::with_answers(&["y", "2) Allow session"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    let aiignore = tmp.path().join(".aiignore");
    let next = next_static();
    let out = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&aiignore.display().to_string()), next)
        .await
        .expect("confirmed high-risk grant must execute");
    assert_eq!(out.content, "executed");
    assert_eq!(approver.asked(), 2);

    // Session grant: the second write to the same tree is never re-prompted.
    let next2 = next_static();
    plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&aiignore.display().to_string()), next2)
        .await
        .unwrap();
    assert_eq!(approver.asked(), 2);
}

#[tokio::test]
async fn ws_headless_without_approver_denies_deterministically() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None);
    tctx.work_dir = tmp.path().to_path_buf();

    let outside = home_downloads();
    let next = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/x.md", outside.display())), next)
        .await
        .expect_err("headless must deny deterministically");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn ws_poisoning_paths_escalate_but_cargo_bin_stays_protected() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let home = super::super::home_dir();
    let approver = ScriptedApprover::with_answers(&["3) Deny", "3) Deny"]);
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None).with_hitl(Arc::clone(&approver) as Arc<dyn HitlApprover>);
    tctx.work_dir = tmp.path().to_path_buf();

    // Writing .git/hooks post-commit → HighRisk red-alert escalation; denying at phase 1
    // (default focus) never reaches phase 2.
    let hooks_target = tmp.path().join(".git/hooks/post-commit");
    let next = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&hooks_target.display().to_string()), next)
        .await
        .expect_err(".git/hooks write must be escalated");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
    assert_eq!(approver.asked(), 1, "phase-1 deny skips the second confirmation");

    // ~/.cargo/bin is in the protected set: escalation path (denied by the scripted
    // approver), proving it is NOT silently whitelisted like the caches.
    let cargo_bin = format!("{}/.cargo/bin/tool", home.display());
    let next2 = next_static();
    let err2 = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&cargo_bin), next2)
        .await
        .expect_err("~/.cargo/bin write must be protected");
    assert!(err2.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn hot_switch_off_then_ws_round_trip_and_status() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, mut tctx) = ws_ctx(tmp.path());
    let plugin = SandboxIsolationPlugin::new(ws_config(), None, None);
    tctx.work_dir = tmp.path().to_path_buf();

    // Switch to off: everything passes through with zero prompts.
    let status = plugin.set_mode(SandboxMode::Off);
    assert_eq!(status.mode, SandboxMode::Off);
    let outside = home_downloads();
    let next = next_static();
    plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/off.md", outside.display())), next)
        .await
        .unwrap();

    // Back to guard: enforcement active again (headless deny here).
    let status = plugin.set_mode(SandboxMode::Guard);
    assert_eq!(status.mode, SandboxMode::Guard);
    let next2 = next_static();
    let err = plugin
        .wrap_tool_call(&pctx, &tctx, write_call(&format!("{}/ws.md", outside.display())), next2)
        .await
        .expect_err("guard re-arms the denylist");
    assert!(err.to_string().contains(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn strict_untrusted_keeps_fail_closed_and_no_escalation() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (pctx, _tctx) = ws_ctx(tmp.path());
    let cfg = SandboxIsolationConfig {
        mode: SandboxMode::StrictUntrusted,
        fallback_policy: super::super::SandboxFallbackPolicy::FailClosed,
        ..ws_config()
    };
    let plugin = SandboxIsolationPlugin::new(cfg, None, None);
    let mut start = qioqio_core::AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: tmp.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let decision = plugin.before_agent(&pctx, &mut start).await.unwrap();
    match decision {
        HookDecision::Block { reason } => {
            assert!(reason.contains("fail-closed"), "strict stays fail-closed: {reason}");
        }
        other => panic!("strict mode must block without a provider: {other:?}"),
    }
}

fn home_downloads() -> PathBuf {
    super::super::home_dir().join("Downloads")
}
