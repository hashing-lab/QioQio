use std::sync::Arc;

use qioqio_core::{
    AgentId, EventEnvelope, EventLog as _, EventPayload, ExecutorKind, FinishReason,
    JsonlTreeEventLog, TokenUsage, ToolCallId, ToolOutput,
};
use serde_json::json;

use crate::domain::{
    ScheduleRunStatus, ScheduleSessionMode, ScheduleTrigger, ScheduleWorkMode, ScheduledTask,
    TimelineItem, TurnSegment, format_scheduled_trigger_prompt,
};
use crate::infra::logging::TracingRingBuffer;
use crate::state::DesktopStore;

fn runtime() -> Arc<tokio::runtime::Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    )
}

#[test]
fn offline_background_events_backfill_is_idempotent_marks_unread_and_preserves_local_turns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let rt = runtime();

    let mut store = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path.clone(),
        db_path.clone(),
        false,
        TracingRingBuffer::new(),
    );
    let tid = store.create_thread(None, Some("Daily Patrol".into()));
    let other_tid = store.create_thread(None, Some("Active Coding".into()));
    assert_eq!(store.active_thread_id.as_deref(), Some(other_tid.as_str()));

    let sdir = store.thread_session_dir(&tid);
    std::fs::create_dir_all(&sdir).expect("session dir");
    let log_path = sdir.join("events.jsonl");

    // 1. Seed 1 local turn already present in Desktop timeline + events.jsonl.
    let aid = AgentId::new();
    let local_head = rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        let u1 = log
            .append(EventEnvelope::new(
                None,
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "Initial manual check".into(),
                    metadata: Default::default(),
                },
            ))
            .await
            .unwrap();
        log.append(EventEnvelope::new(
            Some(u1),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "claude-sonnet-4-5".into(),
                content: "Initial manual reply".into(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap()
    });

    store.timelines.insert(
        tid.clone(),
        vec![
            TimelineItem::UserMessage {
                id: "u-local-1".into(),
                text: "Initial manual check".into(),
                chips: Vec::new(),
                timestamp: "2026-12-22T08:00:00Z".into(),
                target_member_handles: Vec::new(),
            },
            TimelineItem::AssistantTurn {
                id: "a-local-1".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(crate::infra::service::AgentBackend::Native),
                participant: None,
                task_worktree_id: None,
                thinking: None,
                work_log: Vec::new(),
                work_log_collapsed: true,
                markdown: "Initial manual reply".into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 500,
                tokens_in: 0,
                tokens_out: 0,
                cached_tokens: 0,
                cost_usd: 0.0,
            },
        ],
    );
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.synced_event_head_id = Some(local_head.as_str().to_owned());
        t.unread = false;
        let cloned = t.clone();
        let tl = store.timelines.get(&tid).cloned().unwrap_or_default();
        store.db.commit_thread_and_timeline(&cloned, &tl).unwrap();
    }

    // Reconciling right now may sync token stats, but MUST NOT duplicate Desktop's own turn
    // or mark the thread unread; a subsequent reconcile must be a strict no-op.
    store.reconcile_thread_projection_from_runtime(&tid);
    assert_eq!(store.timelines.get(&tid).unwrap().len(), 2);
    assert!(!store.threads.iter().find(|t| t.id == tid).unwrap().unread);
    assert!(!store.reconcile_thread_projection_from_runtime(&tid));

    // 2. Simulate `qioqiod` headless execution appending a scheduled turn + tool call + compaction.
    let scheduled_prompt = format_scheduled_trigger_prompt(
        "每日巡检",
        "检查 git status 并汇总风险",
        1_797_901_200_000,
        8 * 3600,
    );
    let (bg_user_id, ckpt_id) = rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        let u2 = log
            .append(EventEnvelope::new(
                Some(local_head.clone()),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: scheduled_prompt.clone(),
                    metadata: Default::default(),
                },
            ))
            .await
            .unwrap();
        let tc = log
            .append(EventEnvelope::new(
                Some(u2.clone()),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string("call-git-1"),
                    tool_name: "bash_pty".into(),
                    arguments: json!({ "command": "git status -sb" }),
                },
            ))
            .await
            .unwrap();
        let tr = log
            .append(EventEnvelope::new(
                Some(tc),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::from_string("call-git-1"),
                    tool_name: "bash_pty".into(),
                    output: ToolOutput::ok("## main\nClean tree"),
                    duration_ms: 42,
                },
            ))
            .await
            .unwrap();
        let a2 = log
            .append(EventEnvelope::new(
                Some(tr),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "claude-sonnet-4-5".into(),
                    content: "巡检正常：工作树干净。".into(),
                    reasoning_content: Some("Checking git status output".into()),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 1200,
                        output_tokens: 80,
                        ..TokenUsage::default()
                    },
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();
        let ckpt = log
            .append(EventEnvelope::new(
                Some(a2.clone()),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::CompactionCheckpoint {
                    summary: "Prior patrol summary".into(),
                    pruned_up_to: u2.clone(),
                    pinned_constraints_hash: String::new(),
                    kept_messages: Vec::new(),
                    request_id: Some("auto-sched-run-1".into()),
                },
            ))
            .await
            .unwrap();
        (u2, ckpt)
    });

    // 3. Reconcile from runtime -> must backfill the external turn + compaction card and mark unread!
    assert!(store.reconcile_thread_projection_from_runtime(&tid));
    let tl = store.timelines.get(&tid).expect("reconciled timeline");
    // Original 2 items + 2 backfilled turn items + 1 compaction card = 5
    assert_eq!(tl.len(), 5, "expected 2 local + 2 backfilled + 1 compaction card");
    assert!(matches!(&tl[0], TimelineItem::UserMessage { id, .. } if id == "u-local-1"));
    assert!(matches!(&tl[2], TimelineItem::UserMessage { id, text, .. }
        if id == &format!("ext-u-{}", bg_user_id.as_str()) && text == &scheduled_prompt));
    match &tl[3] {
        TimelineItem::AssistantTurn {
            id,
            markdown,
            thinking,
            work_log,
            work_log_collapsed,
            segments,
            ..
        } => {
            assert_eq!(id, &format!("ext-a-{}", bg_user_id.as_str()));
            assert_eq!(markdown, "巡检正常：工作树干净。");
            assert!(thinking.as_ref().is_some_and(|t| !t.expanded && t.text.contains("Checking git status")));
            assert_eq!(work_log.len(), 1);
            assert_eq!(work_log[0].target, "git status -sb");
            assert!(*work_log_collapsed);
            assert!(segments.iter().any(|s| matches!(s, TurnSegment::ToolGroup { collapsed: true, .. })));
        }
        other => panic!("expected backfilled AssistantTurn, got {other:?}"),
    }
    assert!(matches!(&tl[4], TimelineItem::ContextCompaction { checkpoint_event_id, .. }
        if checkpoint_event_id == ckpt_id.as_str()));

    let updated_thread = store.threads.iter().find(|t| t.id == tid).unwrap();
    assert!(updated_thread.unread, "non-focused thread must be marked unread");
    assert_eq!(
        updated_thread.synced_event_head_id.as_deref(),
        Some(ckpt_id.as_str())
    );

    // 4. Second reconcile & disk reopen must be 100% idempotent with zero duplicates.
    assert!(!store.reconcile_thread_projection_from_runtime(&tid));
    drop(store);

    let reopened = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    assert_eq!(reopened.timelines.get(&tid).unwrap().len(), 5);
    assert_eq!(
        reopened
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .synced_event_head_id
            .as_deref(),
        Some(ckpt_id.as_str())
    );
}

#[test]
fn materializes_daemon_dedicated_schedule_thread_and_backfills_offline_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let rt = runtime();

    let mut store = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    let active_before = store.active_thread_id.clone();
    let proj_id = store.projects.first().map(|p| p.id.clone()).unwrap_or_default();

    let dedicated_tid = "th-sched-abcd1234".to_owned();
    let sdir = store.thread_session_dir(&dedicated_tid);
    std::fs::create_dir_all(&sdir).unwrap();
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(sdir.join("events.jsonl")).unwrap();
        let u = log
            .append(EventEnvelope::new(
                None,
                AgentId::new(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "[Scheduled · 2026-12-22 09:00 · 后台巡检]\n检查日志".into(),
                    metadata: Default::default(),
                },
            ))
            .await
            .unwrap();
        log.append(EventEnvelope::new(
            Some(u),
            AgentId::new(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "claude-sonnet-4-5".into(),
                content: "日志无异常。".into(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap();
    });

    store.scheduled_tasks.push(ScheduledTask {
        id: "sched-daemon-1".into(),
        project_id: proj_id.clone(),
        project_root: None,
        thread_id: Some(dedicated_tid.clone()),
        session_dir: Some(sdir.display().to_string()),
        session_mode: Some(ScheduleSessionMode::ReuseThread),
        title: "后台巡检".into(),
        prompt: "检查日志".into(),
        trigger: ScheduleTrigger::Interval { every_secs: 3600 },
        work_mode: ScheduleWorkMode::Plan,
        enabled: true,
        tz_offset_secs: 8 * 3600,
        next_run_at_ms: None,
        last_run_at_ms: None,
        active_run_id: None,
        last_status: ScheduleRunStatus::Succeeded,
        last_error: None,
        run_count: 1,
        max_runs: None,
        model: Some("claude-sonnet-4-5".into()),
        provider: None,
        profile: Some("code-audit".into()),
        executor: None,
        max_retries: 0,
        retry_count: 0,
        retry_backoff_secs: None,
        webhook_url: None,
        created_at_ms: 1,
        updated_at_ms: 2,
    });

    let created_count = store.materialize_and_reconcile_schedule_threads();
    assert_eq!(created_count, 1);
    assert_eq!(store.active_thread_id, active_before, "materializing must not steal focus");
    let th = store
        .threads
        .iter()
        .find(|t| t.id == dedicated_tid)
        .expect("materialized thread");
    assert_eq!(th.title, "后台巡检");
    assert_eq!(th.scenario_id.as_deref(), Some("code-audit"));
    assert!(th.unread);
    assert_eq!(store.timelines.get(&dedicated_tid).unwrap().len(), 2);
}
