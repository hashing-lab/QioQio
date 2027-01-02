use super::*;

#[test]
fn schedule_file_fallback_crud_and_validation() {
    let dir = std::env::temp_dir().join(format!("qioqio_sched_tool_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let now_ms = 1_800_000_000_000i64;

    let created = with_locked_schedules_file(&dir, |doc| {
        let trig = parse_trigger_args(
            &json!({ "trigger_kind": "interval", "interval": "15m" }),
            now_ms,
            0,
        )?;
        let next = compute_next_run_ms(&trig, now_ms, 0);
        let task = ScheduledTask {
            id: "sched-1".into(),
            project_id: "proj-x".into(),
            project_root: None,
            thread_id: Some("thr-x".into()),
            session_dir: None,
            session_mode: None,
            title: "Check CI".into(),
            prompt: "Check CI status".into(),
            trigger: trig,
            work_mode: ScheduleWorkMode::Act,
            enabled: true,
            tz_offset_secs: 0,
            next_run_at_ms: next,
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: None,
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        doc.schedules.push(task.clone());
        Ok((json!(task), true))
    })
    .expect("create in file");
    assert_eq!(created["id"], json!("sched-1"));

    let listed = with_locked_schedules_file(&dir, |doc| Ok((json!(doc.schedules.len()), false)))
        .expect("list");
    assert_eq!(listed, json!(1));

    assert!(
        parse_trigger_args(&json!({ "trigger_kind": "interval", "every_secs": 10 }), now_ms, 0)
            .is_err()
    );
    let test_ctx = qioqio_core::ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        dir.clone(),
    );
    // Escalated work_mode asks for session-level approval instead of silently downgrading.
    assert!(
        schedule_escalation_reason("create", &json!({ "work_mode": "auto" }), &test_ctx).is_some()
    );
    assert!(
        schedule_escalation_reason("create", &json!({ "work_mode": "full_access" }), &test_ctx)
            .is_some()
    );
    assert!(
        schedule_escalation_reason("create", &json!({ "work_mode": "act" }), &test_ctx).is_none()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_schedules_json_fails_closed_without_wiping() {
    let dir = std::env::temp_dir().join(format!("qioqio_sched_corrupt_{}", Uuid::new_v4()));
    let cfg_dir = dir.join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let path = cfg_dir.join("schedules.json");
    std::fs::write(&path, "{not-valid-json").unwrap();
    let res = with_locked_schedules_file(&dir, |doc| Ok((json!(doc.schedules.len()), true)));
    assert!(res.is_err(), "corrupt schedules.json must fail closed");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{not-valid-json",
        "corrupt file must not be overwritten"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn safety_guard_requests_session_approval_for_schedule_and_mission_escalations() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use async_trait::async_trait;
    use qioqio_core::{
        AgentId, BudgetLimits, CoreResult, DefaultSessionState, ExecutorKind, HarnessPlugin,
        InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId, ToolCallId,
        ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };

    use crate::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
        SafetyGuardConfig, SafetyGuardPlugin,
    };

    struct ToggleApprover {
        approve: AtomicBool,
        calls: AtomicUsize,
        last_reason: tokio::sync::Mutex<Option<String>>,
    }

    #[async_trait]
    impl HitlApprover for ToggleApprover {
        async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_reason.lock().await = Some(req.reason);
            Ok(ApprovalResponse {
                approved: self.approve.load(Ordering::SeqCst),
                note: None,
            })
        }

        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: false,
                answer: String::new(),
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("qioqio_sched_hitl_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let approver = Arc::new(ToggleApprover {
        approve: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        last_reason: tokio::sync::Mutex::new(None),
    });
    let plugin = SafetyGuardPlugin::new(
        SafetyGuardConfig::default(),
        Some(Arc::clone(&approver) as Arc<dyn HitlApprover>),
    );
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let aid = AgentId::new();
    let plugin_ctx = PluginContext {
        session_id: sid.clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.clone(),
        work_dir: dir.clone(),
        session: Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        )),
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tool_ctx = ToolContext::new(sid, aid, dir.clone());

    // 1. Schedule work_mode="auto" -> denied returns explicit error (no silent downgrade); approved proceeds inside one-shot scope.
    let sched_call = ToolCallSpec::new(
        ToolCallId::from_string("c1"),
        "schedule",
        json!({
            "action": "create",
            "prompt": "check status",
            "trigger_kind": "interval",
            "interval": "30m",
            "work_mode": "auto"
        }),
    );
    let next_sched = ToolCallNext::new(|_call| {
        Box::pin(async {
            if is_schedule_escalation_approved() {
                Ok(ToolOutput::ok(json!({ "workMode": "auto" }).to_string()))
            } else {
                Ok(ToolOutput::err(
                    "schedule_approval_required: elevated work_mode",
                ))
            }
        })
    });
    let denied = plugin
        .wrap_tool_call(&plugin_ctx, &tool_ctx, sched_call.clone(), next_sched.clone())
        .await
        .expect("wrap returns ToolOutput");
    assert!(
        denied.is_error,
        "denied schedule escalation must return explicit error ToolOutput"
    );
    assert!(denied.content.contains("User denied"));
    assert_eq!(approver.calls.load(Ordering::SeqCst), 1);
    assert!(
        approver
            .last_reason
            .lock()
            .await
            .as_deref()
            .is_some_and(|r| r.starts_with("High-risk action:")),
        "reason must classify as HighRisk approval card"
    );

    approver.approve.store(true, Ordering::SeqCst);
    let approved = plugin
        .wrap_tool_call(&plugin_ctx, &tool_ctx, sched_call, next_sched)
        .await
        .expect("approved schedule escalation should proceed");
    assert!(!approved.is_error);
    assert!(approved.content.contains("\"workMode\":\"auto\""));

    // 2. mission_enqueue under read-only -> asks for HighRisk approval, proceeds when approved.
    let mission_call = ToolCallSpec::new(
        ToolCallId::from_string("c2"),
        "mission_enqueue",
        json!({ "title": "Nightly audit" }),
    );
    let next_mission = ToolCallNext::new(|_call| {
        Box::pin(async {
            if qioqio_tools::is_mission_escalation_approved() {
                Ok(ToolOutput::ok(json!({ "enqueued": true }).to_string()))
            } else {
                Ok(ToolOutput::err(
                    "mission_approval_required: read-only session",
                ))
            }
        })
    });
    let mission_ok = plugin
        .wrap_tool_call(&plugin_ctx, &tool_ctx, mission_call, next_mission)
        .await
        .expect("approved mission_enqueue should succeed");
    assert!(!mission_ok.is_error);
    assert!(mission_ok.content.contains("\"enqueued\":true"));
    assert_eq!(approver.calls.load(Ordering::SeqCst), 3);

    let _ = std::fs::remove_dir_all(&dir);
}
