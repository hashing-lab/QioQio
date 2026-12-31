use super::*;
use crate::state::live_turn::parse_stream_json_line;

fn store(dir: &tempfile::TempDir) -> DesktopStore {
    DesktopStore::bootstrap(
        Arc::new(tokio::runtime::Runtime::new().unwrap()),
        dir.path().join("desktop.toml"),
        dir.path().join("desktop.db"),
        true,
        TracingRingBuffer::new(),
    )
}

#[test]
fn delegation_progress_updates_independent_entries_and_keeps_spill_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(&dir);
    let (thread_id, turn_id, _) = store.submit_composer_text("Read local documents").unwrap();
    for frame in [
        r#"{"type":"tool_call","call_id":"one","name":"spawn_subagent","arguments":{"task":"Read the first document"}}"#,
        r#"{"type":"tool_call","call_id":"two","name":"spawn_subagent","arguments":{"task":"Read the second document"}}"#,
        r#"{"type":"subagent_progress","call_id":"two","step":2}"#,
        r#"{"type":"subagent_settled","call_id":"one","failed":false}"#,
    ] {
        store.apply_live_turn_event(parse_stream_json_line(frame, &thread_id, &turn_id).unwrap());
    }
    fn entries<'a>(store: &'a DesktopStore, turn_id: &str) -> &'a [WorkLogEntry] {
        store
            .active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. } if id == turn_id => {
                    Some(work_log.as_slice())
                }
                _ => None,
            })
            .unwrap()
    }
    assert_eq!(entries(&store, &turn_id)[0].status, ToolStatus::Success);
    assert_eq!(entries(&store, &turn_id)[1].status, ToolStatus::Running);
    assert!(entries(&store, &turn_id)[1].summary.ends_with("2"));

    let result = r#"{"type":"tool_result","call_id":"one","name":"spawn_subagent","duration_ms":5,"output":"Complete fixture output","spill_path":".spills/one.txt"}"#;
    store.apply_live_turn_event(parse_stream_json_line(result, &thread_id, &turn_id).unwrap());
    let first = &entries(&store, &turn_id)[0];
    assert!(first.detail_output.contains("Complete fixture output"));
    assert!(first.detail_output.contains(".spills/one.txt"));
    assert!(!first.expanded);
}

#[test]
fn repeated_default_confirmation_never_allows_high_risk() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(&dir);
    store.apply_preset(PresetId::PendingHighRiskApproval);
    assert!(store.resolve_active_approval_key("enter"));
    assert!(store.resolve_active_approval_key("enter"));
    assert!(store.active_timeline().iter().any(|item| matches!(
        item,
        TimelineItem::ApprovalCard {
            tier: ApprovalTier::HighRisk,
            resolution: Some(ApprovalDecision::Deny),
            ..
        }
    )));
}

#[test]
fn streaming_tool_updates_persist_incrementally_and_survive_cold_restart_with_resume_pending() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());

    let (thread_id, turn_id) = {
        let mut s = DesktopStore::bootstrap(
            rt.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        s.create_thread(None, Some("Long running audit".to_owned()));
        let (tid, turn_id, _) = s.submit_composer_text("Run multi-step audit").unwrap();
        s.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            delta: "Inspecting workspace targets before executing tools.".to_owned(),
        });
        s.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            chunk: "Step 1 findings confirmed.".to_owned(),
        });
        s.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            entry: WorkLogEntry {
                id: "call-1".to_owned(),
                kind: ToolKind::Bash,
                status: ToolStatus::Success,
                title: "bash_pty".to_owned(),
                target: "uname -a".to_owned(),
                duration_ms: 42,
                summary: "Linux x86_64".to_owned(),
                detail_output: "Linux x86_64".to_owned(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        });
        s.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            entry: WorkLogEntry {
                id: "call-2".to_owned(),
                kind: ToolKind::Bash,
                status: ToolStatus::Running,
                title: "bash_pty".to_owned(),
                target: "make test".to_owned(),
                duration_ms: 0,
                summary: String::new(),
                detail_output: String::new(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        });
        // Simulate abrupt process crash (drop without TurnComplete).
        (tid, turn_id)
    };

    // Cold restart #1: interrupted turn's history must remain intact and thread marked resume_pending.
    let reopened = DesktopStore::bootstrap(
        rt.clone(),
        cfg_path.clone(),
        db_path.clone(),
        false,
        TracingRingBuffer::new(),
    );
    let th = reopened
        .threads
        .iter()
        .find(|t| t.id == thread_id)
        .expect("persisted thread");
    assert_eq!(th.status, SessionStatus::Idle);
    assert!(th.resume_pending, "interrupted active thread must set resume_pending");
    let tl = reopened.timelines.get(&thread_id).expect("timeline");
    let asst = tl
        .iter()
        .find_map(|item| match item {
            TimelineItem::AssistantTurn {
                id,
                is_streaming,
                markdown,
                work_log,
                ..
            } if id == &turn_id => Some((*is_streaming, markdown.clone(), work_log.clone())),
            _ => None,
        })
        .expect("in-flight assistant turn must survive cold restart");
    assert!(!asst.0, "cold restart settles is_streaming to false");
    assert!(asst.1.contains("Step 1 findings confirmed."));
    assert_eq!(asst.2.len(), 2);
    assert_eq!(asst.2[0].status, ToolStatus::Success);
    assert_eq!(asst.2[1].status, ToolStatus::Failed);
    drop(reopened);

    // Cold restart #2: resume_pending stays persisted across multiple restarts until resumed/dismissed.
    let mut reopened2 = DesktopStore::bootstrap(
        rt,
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    assert!(
        reopened2
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .unwrap()
            .resume_pending
    );
    let job = reopened2
        .prepare_resume_interrupted_thread(&thread_id, true)
        .expect("prepare resume")
        .expect("dispatch job");
    assert_eq!(job.0, thread_id);
    let th_after = reopened2
        .threads
        .iter()
        .find(|t| t.id == thread_id)
        .unwrap();
    assert!(!th_after.resume_pending);
    assert_eq!(th_after.work_mode, WorkMode::FullAccess);
    assert_eq!(th_after.status, SessionStatus::Streaming);
}

#[test]
fn cold_restart_recovers_missing_and_truncated_turns_from_events_jsonl() {
    use qioqio_core::{
        AgentId, EventEnvelope, EventLog as _, EventPayload, ExecutorKind, FinishReason,
        JsonlTreeEventLog, TokenUsage, ToolOutput,
    };

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let session_dir = dir.path().join("session");
    std::fs::create_dir_all(&session_dir).unwrap();
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());

    // Build authoritative events.jsonl containing two turns:
    // Turn 1: interleaved markdown -> tool -> final markdown (whose DB assistant turn was lost)
    // Turn 2: interrupted mid-tool (whose DB assistant turn is an empty placeholder)
    let aid = AgentId::new();
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(session_dir.join("events.jsonl")).unwrap();
        let u1 = EventEnvelope::new(
            None,
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "Check all four distros".to_owned(),
                metadata: Default::default(),
            },
        );
        let u1_id = log.append(u1).await.unwrap();
        let m1 = EventEnvelope::new(
            Some(u1_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: "Starting distro matrix check.".to_owned(),
                reasoning_content: Some("Plan checks".to_owned()),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
        );
        let m1_id = log.append(m1).await.unwrap();
        let tc1 = EventEnvelope::new(
            Some(m1_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: "c1".into(),
                tool_name: "bash_pty".to_owned(),
                arguments: serde_json::json!({"command": "docker ps"}),
            },
        );
        let tc1_id = log.append(tc1).await.unwrap();
        let tr1 = EventEnvelope::new(
            Some(tc1_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: "c1".into(),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("containers up"),
                duration_ms: 120,
            },
        );
        let tr1_id = log.append(tr1).await.unwrap();
        let m1_end = EventEnvelope::new(
            Some(tr1_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: "All containers ready.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        );
        let m1_end_id = log.append(m1_end).await.unwrap();

        let u2 = EventEnvelope::new(
            Some(m1_end_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "continue".to_owned(),
                metadata: Default::default(),
            },
        );
        let u2_id = log.append(u2).await.unwrap();
        let m2 = EventEnvelope::new(
            Some(u2_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: "Running exploit probe.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            },
        );
        let m2_id = log.append(m2).await.unwrap();
        let tc2 = EventEnvelope::new(
            Some(m2_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: "c2".into(),
                tool_name: "bash_pty".to_owned(),
                arguments: serde_json::json!({"command": "python3 exploit.py"}),
            },
        );
        log.append(tc2).await.unwrap();
    });

    let mut store = DesktopStore::bootstrap(
        rt,
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    store.create_thread(None, Some("Recovery test".to_owned()));
    let tid = store.active_thread_id.clone().unwrap();
    // Seed DB with exact broken shape: Turn 1 has ONLY UserMessage (missing AssistantTurn),
    // Turn 2 has UserMessage + empty AssistantTurn placeholder.
    let broken_timeline = vec![
        TimelineItem::UserMessage {
            id: "u-1".to_owned(),
            text: "Check all four distros".to_owned(),
            chips: Vec::new(),
            timestamp: "2026-12-30T17:33:49Z".to_owned(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::UserMessage {
            id: "u-2".to_owned(),
            text: "continue".to_owned(),
            chips: Vec::new(),
            timestamp: "2026-12-30T17:41:52Z".to_owned(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::AssistantTurn {
            id: "turn-empty".to_owned(),
            model_id: "glm-5.3".to_owned(),
            agent_backend: Some(AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
    ];
    store.timelines.insert(tid.clone(), broken_timeline.clone());
    store.db.replace_thread_timeline(&tid, &broken_timeline).unwrap();

    assert!(store.reconcile_thread_projection_from_session_dir(&tid, &session_dir));
    let tl = store.timelines.get(&tid).unwrap();
    assert_eq!(tl.len(), 4, "missing Turn 1 AssistantTurn must be inserted right after u-1");
    match &tl[1] {
        TimelineItem::AssistantTurn {
            markdown,
            work_log,
            segments,
            ..
        } => {
            assert!(markdown.contains("Starting distro matrix check."));
            assert!(markdown.contains("All containers ready."));
            assert_eq!(work_log.len(), 1);
            assert_eq!(work_log[0].status, ToolStatus::Success);
            assert!(
                segments.len() >= 3,
                "chronological segments must preserve interleaved prose & tool group: {segments:?}"
            );
        }
        other => panic!("expected recovered Turn 1 AssistantTurn at index 1, got {other:?}"),
    }
    match &tl[3] {
        TimelineItem::AssistantTurn {
            id,
            markdown,
            work_log,
            ..
        } => {
            assert_eq!(id, "turn-empty", "existing placeholder id should be preserved on hydrate");
            assert!(markdown.contains("Running exploit probe."));
            assert_eq!(work_log.len(), 1);
            assert_eq!(
                work_log[0].status,
                ToolStatus::Failed,
                "unfinished tool_call without tool_result must be marked Failed, not Success"
            );
        }
        other => panic!("expected hydrated Turn 2 AssistantTurn at index 3, got {other:?}"),
    }
    assert!(
        store.threads.iter().find(|t| t.id == tid).unwrap().resume_pending,
        "unfinished tail tool_call in events.jsonl must set resume_pending"
    );
    // Strict idempotence: second reconcile is a no-op.
    assert!(!store.reconcile_thread_projection_from_session_dir(&tid, &session_dir));
}

#[test]
fn identical_retry_prompt_does_not_steal_later_turn_assistant_reply() {
    use qioqio_core::{
        AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, FinishReason,
        JsonlTreeEventLog, TokenUsage,
    };

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("desktop.toml");
    let db_path = tmp.path().join("desktop.db");
    let session_dir = tmp.path().join("session");
    std::fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join("events.jsonl");

    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).unwrap();
        let aid = AgentId::new();
        // First identical prompt was interrupted before any ModelResponse landed.
        let u1 = EventEnvelope::new(
            None,
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "Which symbols do you need?".to_owned(),
                metadata: Default::default(),
            },
        );
        let u1_id = log.append(u1).await.unwrap();
        // Second identical prompt succeeded with a real answer.
        let u2 = EventEnvelope::new(
            Some(u1_id),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "Which symbols do you need?".to_owned(),
                metadata: Default::default(),
            },
        );
        let u2_id = log.append(u2).await.unwrap();
        let m2 = EventEnvelope::new(
            Some(u2_id),
            aid,
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: "Only two symbol offsets are needed.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        );
        log.append(m2).await.unwrap();
    });

    let mut store = DesktopStore::bootstrap(
        rt,
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    store.create_thread(None, Some("Identical retry test".to_owned()));
    let tid = store.active_thread_id.clone().unwrap();
    let initial = vec![
        TimelineItem::UserMessage {
            id: "u-first".to_owned(),
            text: "Which symbols do you need?".to_owned(),
            chips: Vec::new(),
            timestamp: "2026-12-30T17:10:00Z".to_owned(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::UserMessage {
            id: "u-second".to_owned(),
            text: "Which symbols do you need?".to_owned(),
            chips: Vec::new(),
            timestamp: "2026-12-30T17:11:00Z".to_owned(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::AssistantTurn {
            id: "turn-second".to_owned(),
            model_id: "glm-5.3".to_owned(),
            agent_backend: Some(AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: "Only two symbol offsets are needed.".to_owned(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
    ];
    store.timelines.insert(tid.clone(), initial.clone());
    store.db.replace_thread_timeline(&tid, &initial).unwrap();

    let _ = store.reconcile_thread_projection_from_session_dir(&tid, &session_dir);
    let tl = store.timelines.get(&tid).unwrap();
    assert_eq!(
        tl.len(),
        3,
        "interrupted first duplicate prompt must not duplicate the second prompt's reply: {tl:?}"
    );
}

#[test]
fn resume_unanswered_interrupted_prompt_continues_in_place_without_duplicate_user_bubble() {
    use qioqio_core::{
        AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, FinishReason,
        JsonlTreeEventLog, TokenUsage,
    };

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("desktop.toml");
    let db_path = tmp.path().join("desktop.db");
    let session_dir = tmp.path().join("session");
    std::fs::create_dir_all(&session_dir).unwrap();
    let log_path = session_dir.join("events.jsonl");

    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let mut store = DesktopStore::bootstrap(
        rt.clone(),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    store.create_thread(None, Some("In-place resume".to_owned()));
    let tid = store.active_thread_id.clone().unwrap();
    let initial = vec![TimelineItem::UserMessage {
        id: "u-q".to_owned(),
        text: "每次换su都得重新量地址？".to_owned(),
        chips: Vec::new(),
        timestamp: "2026-12-31T01:42:53Z".to_owned(),
        target_member_handles: Vec::new(),
    }];
    store.timelines.insert(tid.clone(), initial.clone());
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.resume_pending = true;
        t.status = SessionStatus::Idle;
    }
    store.db.replace_thread_timeline(&tid, &initial).unwrap();

    let (_, turn_id, prompt) = store
        .prepare_resume_interrupted_thread(&tid, false)
        .unwrap()
        .expect("must dispatch resumed turn");
    assert_eq!(prompt, "每次换su都得重新量地址？");
    let tl = store.timelines.get(&tid).unwrap();
    assert_eq!(tl.len(), 2, "must not inject a duplicate UserMessage bubble: {tl:?}");
    assert!(matches!(&tl[0], TimelineItem::UserMessage { id, .. } if id == "u-q"));
    assert!(matches!(
        &tl[1],
        TimelineItem::AssistantTurn { id, is_streaming: true, .. } if id == &turn_id
    ));

    // Simulate the retried turn finishing in `events.jsonl` while the DB turn was settled empty,
    // and confirm reconciliation binds the retried reply directly onto the single UserMessage.
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).unwrap();
        let aid = AgentId::new();
        let u1 = log
            .append(EventEnvelope::new(
                None,
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "每次换su都得重新量地址？".to_owned(),
                    metadata: Default::default(),
                },
            ))
            .await
            .unwrap();
        let u2 = log
            .append(EventEnvelope::new(
                Some(u1),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "每次换su都得重新量地址？".to_owned(),
                    metadata: Default::default(),
                },
            ))
            .await
            .unwrap();
        log.append(EventEnvelope::new(
            Some(u2),
            aid,
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: "每个版本量一次即可。".to_owned(),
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
    if let Some(items) = store.timelines.get_mut(&tid)
        && let Some(TimelineItem::AssistantTurn { is_streaming, .. }) = items.get_mut(1)
    {
        *is_streaming = false;
    }
    assert!(store.reconcile_thread_projection_from_session_dir(&tid, &session_dir));
    let tl_after = store.timelines.get(&tid).unwrap();
    assert_eq!(tl_after.len(), 2, "reconcile must hydrate in-place without duplicating user turns");
    match &tl_after[1] {
        TimelineItem::AssistantTurn { markdown, .. } => {
            assert!(markdown.contains("每个版本量一次即可。"));
        }
        other => panic!("expected hydrated AssistantTurn, got {other:?}"),
    }
}

#[test]
fn daemon_updates_persist_streaming_markdown_and_tools_incrementally() {
    use crate::state::harness_bridge::HarnessUiDelta;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("desktop.toml");
    let db_path = tmp.path().join("desktop.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().unwrap());

    let tid = {
        let mut s = DesktopStore::bootstrap(
            rt.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        s.create_thread(None, Some("Daemon stream resilience".to_owned()));
        let tid = s.active_thread_id.clone().unwrap();
        let (_, turn_id, _) = s
            .prepare_turn_for_thread(&tid, "Run build audit")
            .unwrap()
            .unwrap();
        s.apply_harness_delta(HarnessUiDelta::MarkdownChunk {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            chunk: "Inspecting workspace crates...".to_owned(),
            tokens_out: 6,
        });
        s.apply_harness_delta(HarnessUiDelta::ToolUpdate {
            thread_id: tid.clone(),
            turn_id,
            entry: WorkLogEntry {
                id: "d-tool-1".to_owned(),
                kind: ToolKind::Bash,
                status: ToolStatus::Success,
                title: "bash_pty".to_owned(),
                target: "cargo check".to_owned(),
                duration_ms: 85,
                summary: "ok".to_owned(),
                detail_output: "Finished dev".to_owned(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        });
        // Simulate abrupt restart without TurnComplete.
        tid
    };

    let reloaded = DesktopStore::bootstrap(
        rt,
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    let tl = reloaded.timelines.get(&tid).expect("thread timeline exists");
    assert_eq!(tl.len(), 2);
    match &tl[1] {
        TimelineItem::AssistantTurn {
            is_streaming,
            markdown,
            work_log,
            ..
        } => {
            assert!(!*is_streaming);
            assert!(markdown.contains("Inspecting workspace crates..."));
            assert_eq!(work_log.len(), 1);
            assert_eq!(work_log[0].id, "d-tool-1");
        }
        other => panic!("expected preserved daemon streaming turn, got {other:?}"),
    }
    assert!(
        reloaded.threads.iter().find(|t| t.id == tid).unwrap().resume_pending,
        "interrupted daemon turn must be marked resume_pending"
    );
}
