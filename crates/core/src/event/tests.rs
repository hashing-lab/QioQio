use super::*;
use crate::blackboard::BlackboardEntryKind;
use serde_json::json;
use uuid::Uuid;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn make_event(parent_id: Option<EventId>, msg: &str) -> EventEnvelope {
    EventEnvelope::new(
        parent_id,
        AgentId::from_string("agent-1"),
        ExecutorKind::Native,
        EventPayload::UserInput {
            content: msg.to_owned(),
            metadata: BTreeMap::new(),
        },
    )
}

#[test]
fn event_payload_all_11_variants_serde_roundtrip() {
    let _ = BlackboardEntryKind::Fact;
    let variants = vec![
        EventPayload::UserInput {
            content: "hello".to_owned(),
            metadata: BTreeMap::from([("k".to_owned(), json!(1))]),
        },
        EventPayload::SteeringInject {
            content: "stop".to_owned(),
            source: "user".to_owned(),
        },
        EventPayload::ModelRequest {
            model: "claude".to_owned(),
            static_prefix_hash: "abc".to_owned(),
            message_count: 3,
            visible_tools: vec!["read".to_owned()],
            reasoning_effort: Some(ReasoningEffort::High),
        },
        EventPayload::ModelResponse {
            model: "claude".to_owned(),
            content: "ok".to_owned(),
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "read",
                json!({"path": "a.rs"}),
            )],
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                cached_tokens: 2,
                cache_creation_tokens: 1,
                reasoning_tokens: 3,
            },
            finish_reason: FinishReason::ToolCalls,
            reasoning_content: None,
            opaque_state: None,
        },
        EventPayload::ToolCall {
            call_id: ToolCallId::from_string("c1"),
            tool_name: "read".to_owned(),
            arguments: json!({"path": "a.rs"}),
        },
        EventPayload::ToolResult {
            call_id: ToolCallId::from_string("c1"),
            tool_name: "read".to_owned(),
            output: ToolOutput::ok("contents"),
            duration_ms: 12,
        },
        EventPayload::HookDecision {
            stage: HookStage::OnStop,
            plugin_id: "m07".to_owned(),
            decision: "retry".to_owned(),
            reason: Some("tests failed".to_owned()),
        },
        EventPayload::ExternalAgentOutput {
            executor_id: "pi-acp".to_owned(),
            stream: "stdout".to_owned(),
            content: "done".to_owned(),
            is_final: true,
        },
        EventPayload::BlackboardMutation {
            op: BlackboardOp::Write,
            key: "finding/1".to_owned(),
            layer: BlackboardLayer::Working,
            author: AgentId::from_string("agent-2"),
        },
        EventPayload::CompactionCheckpoint {
            summary: "summary".to_owned(),
            pruned_up_to: EventId::from_string("ev-1"),
            pinned_constraints_hash: "hash123".to_owned(),
            kept_messages: vec![ChatMessage::user("recent")],
            request_id: Some("req-1".to_owned()),
        },
        EventPayload::VerificationResult {
            verifier: "cargo_test".to_owned(),
            passed: true,
            summary: "all pass".to_owned(),
            diagnostics: vec!["0 failed".to_owned()],
        },
    ];

    assert_eq!(variants.len(), 11);
    for payload in variants {
        let val = serde_json::to_value(&payload).unwrap();
        assert!(val.get("type").is_some());
        let decoded: EventPayload = serde_json::from_value(val).unwrap();
        assert_eq!(decoded, payload);
    }

    // Backward compatibility: legacy CompactionCheckpoint JSON without `kept_messages`
    let legacy_json = json!({
        "type": "compaction_checkpoint",
        "summary": "old summary",
        "pruned_up_to": "ev-legacy",
        "pinned_constraints_hash": "abc"
    });
    let legacy_decoded: EventPayload = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(
        legacy_decoded,
        EventPayload::CompactionCheckpoint {
            summary: "old summary".to_owned(),
            pruned_up_to: EventId::from_string("ev-legacy"),
            pinned_constraints_hash: "abc".to_owned(),
            kept_messages: Vec::new(),
            request_id: None,
        }
    );
}

#[tokio::test]
async fn in_memory_log_append_tree_fork_and_lineage() {
    let log = InMemoryEventLog::new();
    let e1 = make_event(None, "1");
    let e1_id = log.append(e1).await.unwrap();
    let e2 = make_event(Some(e1_id.clone()), "2");
    let e2_id = log.append(e2).await.unwrap();
    let e3 = make_event(Some(e2_id.clone()), "3");
    let e3_id = log.append(e3).await.unwrap();

    log.set_head(Some(e1_id.clone())).await.unwrap();
    let e4 = make_event(Some(e1_id.clone()), "4");
    let e4_id = log.append(e4).await.unwrap();

    assert_eq!(log.head().await.unwrap(), Some(e4_id.clone()));

    let lin4: Vec<EventId> = log
        .lineage(&e4_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(lin4, vec![e1_id.clone(), e4_id.clone()]);

    let lin3: Vec<EventId> = log
        .lineage(&e3_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(lin3, vec![e1_id.clone(), e2_id.clone(), e3_id]);

    assert_eq!(
        log.children(Some(&e1_id)).await.unwrap(),
        vec![e2_id, e4_id]
    );
}

#[tokio::test]
async fn event_log_rejects_duplicate_id_and_missing_parent() {
    let log = InMemoryEventLog::new();
    let e1 = make_event(None, "1");
    let e1_id = log.append(e1.clone()).await.unwrap();

    assert!(matches!(
        log.append(e1).await,
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        log.append(make_event(Some(EventId::from_string("missing")), "x"))
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        log.set_head(Some(EventId::from_string("missing"))).await,
        Err(CoreError::NotFound(_))
    ));

    let mut self_parent = make_event(None, "self");
    self_parent.parent_id = Some(self_parent.id.clone());
    assert!(matches!(
        log.append(self_parent).await,
        Err(CoreError::InvalidState(_))
    ));

    assert_eq!(log.head().await.unwrap(), Some(e1_id));
}

#[tokio::test]
async fn jsonl_tree_log_immutability_and_crash_reload() {
    let dir = TempDirGuard::new("qioqio-jsonl");
    let path = dir.path.join("events.jsonl");

    let (e1_id, e2_id, e3_id) = {
        let log = JsonlTreeEventLog::open(&path).unwrap();
        let e1 = log.append(make_event(None, "1")).await.unwrap();
        let e2 = log.append(make_event(Some(e1.clone()), "2")).await.unwrap();
        let e3 = log.append(make_event(Some(e2.clone()), "3")).await.unwrap();
        log.set_head(Some(e1.clone())).await.unwrap();
        (e1, e2, e3)
    };

    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(raw.lines().count(), 3);

    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.head().await.unwrap(), Some(e1_id.clone()));
    assert_eq!(reopened.all_events().await.unwrap().len(), 3);
    let lin: Vec<EventId> = reopened
        .lineage(&e3_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(lin, vec![e1_id, e2_id, e3_id]);
}

#[tokio::test]
async fn jsonl_tree_log_recovers_truncated_trailing_line() {
    let dir = TempDirGuard::new("qioqio-trunc");
    let path = dir.path.join("events.jsonl");

    let e1_id = {
        let log = JsonlTreeEventLog::open(&path).unwrap();
        log.append(make_event(None, "1")).await.unwrap()
    };

    // Simulate crash mid-append without trailing newline
    {
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"id":"broken","truncated":"#).unwrap();
    }

    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.all_events().await.unwrap().len(), 1);
    assert_eq!(reopened.head().await.unwrap(), Some(e1_id));

    // Corrupt middle line (with newline) must fail closed
    let bad_middle = dir.path.join("bad_middle.jsonl");
    std::fs::write(&bad_middle, "{broken}\n").unwrap();
    assert!(matches!(
        JsonlTreeEventLog::open(&bad_middle),
        Err(CoreError::EventLog(_))
    ));
}

#[tokio::test]
async fn lineage_detects_cycle_and_missing_ancestor() {
    let dir = TempDirGuard::new("qioqio-cycle");
    let path = dir.path.join("events.jsonl");

    let id1 = EventId::from_string("e1");
    let id2 = EventId::from_string("e2");
    let mut ev1 = make_event(Some(id2.clone()), "1");
    ev1.id = id1.clone();
    let mut ev2 = make_event(Some(id1.clone()), "2");
    ev2.id = id2.clone();

    let mut ev3 = make_event(Some(EventId::from_string("missing-anc")), "3");
    ev3.id = EventId::from_string("e3");

    let content = format!(
        "{}\n{}\n{}\n",
        serde_json::to_string(&ev1).unwrap(),
        serde_json::to_string(&ev2).unwrap(),
        serde_json::to_string(&ev3).unwrap(),
    );
    std::fs::write(&path, content).unwrap();

    let log = JsonlTreeEventLog::open(&path).unwrap();
    assert!(matches!(
        log.lineage(&id1).await,
        Err(CoreError::InvalidState(_))
    ));
    assert!(matches!(
        log.lineage(&ev3.id).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn jsonl_tree_log_recovers_truncated_multibyte_utf8_trailing_line() {
    let dir = TempDirGuard::new("qioqio-trunc-utf8");
    let path = dir.path.join("events.jsonl");

    let e1_id = {
        let log = JsonlTreeEventLog::open(&path).unwrap();
        log.append(make_event(None, "1")).await.unwrap()
    };

    // Simulate crash mid-multi-byte UTF-8 sequence without trailing newline
    {
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"id\":\"p\",\"content\":\"\xE4\xB8").unwrap();
    }

    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.all_events().await.unwrap().len(), 1);
    assert_eq!(reopened.head().await.unwrap(), Some(e1_id));

    // Append after recovery must succeed cleanly
    let e2_id = reopened
        .append(make_event(reopened.head().await.unwrap(), "2"))
        .await
        .unwrap();
    let reopened_again = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened_again.all_events().await.unwrap().len(), 2);
    assert_eq!(reopened_again.head().await.unwrap(), Some(e2_id));

    // Sole truncated multi-byte UTF-8 line recovers to empty log
    let sole_path = dir.path.join("sole_utf8.jsonl");
    std::fs::write(&sole_path, b"{\"id\":\"p\",\"content\":\"\xE4\xB8").unwrap();
    let sole = JsonlTreeEventLog::open(&sole_path).unwrap();
    assert!(sole.all_events().await.unwrap().is_empty());
    assert_eq!(std::fs::metadata(&sole_path).unwrap().len(), 0);

    // Newline-terminated invalid UTF-8 line must still fail closed
    let terminated_bad = dir.path.join("terminated_utf8.jsonl");
    std::fs::write(&terminated_bad, b"{\"id\":\"p\",\"content\":\"\xE4\xB8\n").unwrap();
    assert!(matches!(
        JsonlTreeEventLog::open(&terminated_bad),
        Err(CoreError::EventLog(_))
    ));
}

#[tokio::test]
async fn jsonl_tree_log_appends_cleanly_after_valid_last_line_without_trailing_newline() {
    let dir = TempDirGuard::new("qioqio-no-nl");
    let path = dir.path.join("events.jsonl");

    let ev1 = make_event(None, "first");
    let ev1_id = ev1.id.clone();
    let json1 = serde_json::to_string(&ev1).unwrap();
    std::fs::write(&path, json1.as_bytes()).unwrap();

    let log = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(log.all_events().await.unwrap().len(), 1);
    assert_eq!(log.head().await.unwrap(), Some(ev1_id.clone()));

    let ev2_id = log.append(make_event(Some(ev1_id.clone()), "second")).await.unwrap();
    let ev3_id = log.append(make_event(Some(ev2_id.clone()), "third")).await.unwrap();
    drop(log);

    let reopened = JsonlTreeEventLog::open(&path).unwrap();
    assert_eq!(reopened.all_events().await.unwrap().len(), 3);
    assert_eq!(reopened.head().await.unwrap(), Some(ev3_id.clone()));
    let lin: Vec<EventId> = reopened
        .lineage(&ev3_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(lin, vec![ev1_id, ev2_id, ev3_id]);
}

#[tokio::test]
async fn session_write_lock_blocks_aliases_and_symlinks_and_read_only_never_mutates() {
    let dir = TempDirGuard::new("qioqio-lock-alias");
    let log_path = dir.path.join("events.jsonl");

    // Seed one event via exclusive lock
    {
        let log = JsonlTreeEventLog::open_exclusive(
            &log_path,
            crate::SessionOwnerInfo::current("test-owner", Some("s1")),
        )
        .unwrap();
        let e1 = log.append(make_event(None, "first")).await.unwrap();
        assert_eq!(log.head().await.unwrap(), Some(e1));

        // Relative dot-alias resolves to same canonical lock path -> Conflict
        let dot_alias = dir.path.join(".").join("events.jsonl");
        let conflict = JsonlTreeEventLog::open_exclusive(
            &dot_alias,
            crate::SessionOwnerInfo::current("other-writer", Some("s1")),
        );
        assert!(matches!(conflict, Err(CoreError::Conflict(_))));

        // Symlink alias on Unix resolves to exact same canonical lock path -> Conflict
        #[cfg(unix)]
        {
            let sym_path = dir.path.join("events_symlink.jsonl");
            std::os::unix::fs::symlink(&log_path, &sym_path).unwrap();
            let sym_conflict = JsonlTreeEventLog::open_exclusive(
                &sym_path,
                crate::SessionOwnerInfo::current("sym-writer", Some("s1")),
            );
            assert!(matches!(sym_conflict, Err(CoreError::Conflict(_))));
        }

        // Read-only inspector opens cleanly while locked, but fails closed on writes
        let ro = JsonlTreeEventLog::open_read_only(&log_path).unwrap();
        assert_eq!(ro.all_events().await.unwrap().len(), 1);
        assert!(matches!(
            ro.append(make_event(ro.head().await.unwrap(), "ro-write")).await,
            Err(CoreError::InvalidState(_))
        ));
        assert!(matches!(
            ro.set_head(None).await,
            Err(CoreError::InvalidState(_))
        ));

        // Explicit release() frees lock immediately even while handle stays in scope,
        // and stale handle refuses subsequent writes
        log.write_lock().unwrap().release();
        assert!(matches!(
            log.append(make_event(log.head().await.unwrap(), "post-release"))
                .await,
            Err(CoreError::InvalidState(_))
        ));
        let reacquired = JsonlTreeEventLog::open_exclusive(
            &log_path,
            crate::SessionOwnerInfo::current("next-owner", Some("s1")),
        )
        .expect("lock must be re-acquirable immediately after release()");
        let e2 = reacquired
            .append(make_event(reacquired.head().await.unwrap(), "second"))
            .await
            .unwrap();
        assert_eq!(reacquired.head().await.unwrap(), Some(e2));
    }
}

#[tokio::test]
async fn uncommitted_trailing_event_is_not_promoted_over_valid_head_and_corrupt_head_fails_closed() {
    let dir = TempDirGuard::new("qioqio-head-commit-safety");
    let log_path = dir.path.join("events.jsonl");

    let e1_id = {
        let log = JsonlTreeEventLog::open_exclusive(
            &log_path,
            crate::SessionOwnerInfo::current("writer", None),
        )
        .unwrap();
        log.append(make_event(None, "committed-1")).await.unwrap()
    };

    // Simulate a crash after appending a valid JSONL record to `events.jsonl` but BEFORE
    // atomically updating `events.jsonl.head`: the trailing record sits on disk with `.head`
    // still pointing at `e1_id`.
    let uncommitted = make_event(Some(e1_id.clone()), "uncommitted-2");
    {
        let mut f = OpenOptions::new().append(true).open(&log_path).unwrap();
        let line = format!("{}\n", serde_json::to_string(&uncommitted).unwrap());
        f.write_all(line.as_bytes()).unwrap();
    }

    let reopened = JsonlTreeEventLog::open_read_only(&log_path).unwrap();
    assert_eq!(
        reopened.head().await.unwrap(),
        Some(e1_id.clone()),
        "reopen must preserve committed .head and never silently promote uncommitted tail"
    );
    let lin = reopened.lineage(&e1_id).await.unwrap();
    assert_eq!(lin.len(), 1);
    assert_eq!(lin[0].id, e1_id);

    // Corrupt `.head` JSON must fail closed instead of silently adopting the tail event
    let head_path = dir.path.join("events.jsonl.head");
    std::fs::write(&head_path, b"{not valid json").unwrap();
    assert!(matches!(
        JsonlTreeEventLog::open_read_only(&log_path),
        Err(CoreError::EventLog(_))
    ));

    // `.head` referencing a non-existent event ID must fail closed
    std::fs::write(&head_path, br#"{"head":"ev-missing-id"}"#).unwrap();
    assert!(matches!(
        JsonlTreeEventLog::open_read_only(&log_path),
        Err(CoreError::EventLog(_))
    ));
}

#[tokio::test]
async fn compact_messages_with_request_id_is_idempotent_on_retry_and_permits_fresh_compactions() {
    use crate::{
        DefaultSessionState, DefaultToolDispatcher, EngineConfig, HarnessEngine,
        InMemoryBlackboardStore, LlmRequest, LlmResponse, PluginContext, PluginManager,
        ToolRegistry,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock};

    struct OfflineLlm;
    #[async_trait::async_trait]
    impl crate::LlmProvider for OfflineLlm {
        fn provider_id(&self) -> &str {
            "offline"
        }
        async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
            Err(CoreError::InvalidState("offline".to_owned()))
        }
    }

    let dir = TempDirGuard::new("qioqio-compact-idem");
    let log_path = dir.path.join("events.jsonl");
    let log: Arc<dyn EventLog> = Arc::new(
        JsonlTreeEventLog::open_exclusive(
            &log_path,
            crate::SessionOwnerInfo::current("compact-test", None),
        )
        .unwrap(),
    );
    let session = Arc::new(DefaultSessionState::new(
        crate::SessionId::from_string("s-idem"),
        Arc::clone(&log),
        crate::BudgetLimits::default(),
        vec!["[PINNED] keep clean".to_owned()],
    ));
    let mut parent = None;
    for idx in 0..4 {
        let id = log
            .append(EventEnvelope::new(
                parent.clone(),
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: format!("turn {idx} payload"),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        parent = Some(id);
    }

    let engine = HarnessEngine::new(
        Arc::new(OfflineLlm),
        Arc::new(PluginManager::new(1)),
        Arc::new(RwLock::new(ToolRegistry::new())),
        Arc::new(DefaultToolDispatcher),
    )
    .with_config(EngineConfig {
        compaction_keep_recent: 2,
        compaction_target_tokens: 120,
        ..EngineConfig::default()
    });
    let plugin_ctx = PluginContext {
        session_id: crate::SessionId::from_string("s-idem"),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path.clone(),
        work_dir: dir.path.clone(),
        session: session.clone(),
        event_log: Arc::clone(&log),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut msgs = vec![
        ChatMessage::user("turn 0"),
        ChatMessage::assistant("reply 0"),
        ChatMessage::user("turn 1"),
        ChatMessage::assistant("reply 1"),
        ChatMessage::user("turn 2"),
        ChatMessage::assistant("reply 2"),
    ];

    let (ckpt1, replay1) = engine
        .compact_messages_with_request_id(
            &plugin_ctx,
            session.as_ref(),
            &mut msgs,
            Some("req-idem-42".to_owned()),
        )
        .await
        .unwrap();
    let ckpt1 = ckpt1.expect("first compact commits checkpoint");
    assert!(!replay1);

    // Retry with the exact same request_id -> idempotent replay returning ckpt1, no second checkpoint
    let mut retry_msgs = msgs.clone();
    let (ckpt_retry, replay_retry) = engine
        .compact_messages_with_request_id(
            &plugin_ctx,
            session.as_ref(),
            &mut retry_msgs,
            Some("req-idem-42".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(ckpt_retry, Some(ckpt1.clone()));
    assert!(replay_retry);
    let ckpt_count_after_retry = log
        .all_events()
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(ckpt_count_after_retry, 1);

    // Fresh user compaction with a new request_id after more turns commits a second checkpoint
    msgs.push(ChatMessage::user("turn 3"));
    msgs.push(ChatMessage::assistant("reply 3"));
    let (ckpt2, replay2) = engine
        .compact_messages_with_request_id(
            &plugin_ctx,
            session.as_ref(),
            &mut msgs,
            Some("req-idem-43".to_owned()),
        )
        .await
        .unwrap();
    let ckpt2 = ckpt2.expect("fresh compact commits second checkpoint");
    assert!(!replay2);
    assert_ne!(ckpt2, ckpt1);
    let ckpt_count_after_fresh = log
        .all_events()
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(ckpt_count_after_fresh, 2);
}

#[tokio::test]
async fn fresh_log_persists_empty_head_and_rejects_branched_headless_legacy_log() {
    let dir = TempDirGuard::new("qioqio-fresh-empty-head");
    let log_path = dir.path.join("events.jsonl");
    let head_path = dir.path.join("events.jsonl.head");

    // 1. Opening a brand-new writable log immediately materializes `{"head": null}` before first append
    {
        let log = JsonlTreeEventLog::open_exclusive(
            &log_path,
            crate::SessionOwnerInfo::current("fresh-init", None),
        )
        .unwrap();
        assert!(head_path.is_file(), "fresh writable log must persist empty .head");
        let head_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&head_path).unwrap()).unwrap();
        assert_eq!(head_json["head"], serde_json::Value::Null);
        assert_eq!(log.head().await.unwrap(), None);
    }

    // 2. Simulate crash after writing Event 1 to `events.jsonl` but BEFORE updating `.head`
    let uncommitted_first = make_event(None, "UNCOMMITTED_FIRST_EVENT");
    let uncommitted_id = uncommitted_first.id.clone();
    {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        writeln!(f, "{}", serde_json::to_string(&uncommitted_first).unwrap()).unwrap();
    }

    // Reopen must see head == None (never promote uncommitted Event 1), while preserving raw log record
    let reopened = JsonlTreeEventLog::open_exclusive(
        &log_path,
        crate::SessionOwnerInfo::current("recovery-owner", None),
    )
    .unwrap();
    assert_eq!(reopened.head().await.unwrap(), None);
    assert_eq!(reopened.all_events().await.unwrap().len(), 1);
    assert_eq!(reopened.all_events().await.unwrap()[0].id, uncommitted_id);

    // Subsequent clean append starts at None parent and excludes uncommitted Event 1 from active lineage
    let committed_id = reopened
        .append(make_event(reopened.head().await.unwrap(), "CLEAN_FIRST_TURN"))
        .await
        .unwrap();
    assert_eq!(reopened.head().await.unwrap(), Some(committed_id.clone()));
    let lineage = reopened.lineage(&committed_id).await.unwrap();
    assert_eq!(lineage.len(), 1);
    assert_eq!(lineage[0].id, committed_id);
    assert_eq!(
        reopened.all_events().await.unwrap().len(),
        2,
        "uncommitted event must remain preserved in append-only JSONL"
    );

    // 3. Valid linear legacy headless log (no `.head`) still recovers cleanly
    let legacy_linear = dir.path.join("legacy_linear.jsonl");
    let l1 = make_event(None, "legacy-1");
    let l2 = make_event(Some(l1.id.clone()), "legacy-2");
    std::fs::write(
        &legacy_linear,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&l1).unwrap(),
            serde_json::to_string(&l2).unwrap()
        ),
    )
    .unwrap();
    let linear_ro = JsonlTreeEventLog::open_read_only(&legacy_linear).unwrap();
    assert_eq!(linear_ro.head().await.unwrap(), Some(l2.id.clone()));
    assert!(
        !dir.path.join("legacy_linear.jsonl.head").exists(),
        "open_read_only must never create sidecar files"
    );

    // 4. Branched legacy headless log (no `.head`, ambiguous fork) must fail closed
    let legacy_branched = dir.path.join("legacy_branched.jsonl");
    let b1 = make_event(None, "root");
    let b2a = make_event(Some(b1.id.clone()), "branch-a");
    let b2b = make_event(Some(b1.id.clone()), "branch-b");
    std::fs::write(
        &legacy_branched,
        format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&b1).unwrap(),
            serde_json::to_string(&b2a).unwrap(),
            serde_json::to_string(&b2b).unwrap()
        ),
    )
    .unwrap();
    assert!(
        matches!(
            JsonlTreeEventLog::open_read_only(&legacy_branched),
            Err(CoreError::EventLog(_))
        ),
        "ambiguous branched headless log must fail closed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn file_symlink_and_dangling_file_symlink_share_single_canonical_head_and_lock() {
    let dir = TempDirGuard::new("qioqio-file-symlink-head");
    let canonical_dir = dir.path.join("canonical");
    let alias_dir = dir.path.join("alias");
    std::fs::create_dir_all(&canonical_dir).unwrap();
    std::fs::create_dir_all(&alias_dir).unwrap();

    let canonical_log = canonical_dir.join("events.jsonl");
    let alias_log = alias_dir.join("events.jsonl");

    // 1. Existing file symlink: write via canonical, then write via file symlink
    let e1_id = {
        let log = JsonlTreeEventLog::open_exclusive(
            &canonical_log,
            crate::SessionOwnerInfo::current("canon-1", None),
        )
        .unwrap();
        log.append(make_event(None, "from-canonical")).await.unwrap()
    };
    std::os::unix::fs::symlink(&canonical_log, &alias_log).unwrap();

    let e2_id = {
        let log = JsonlTreeEventLog::open_exclusive(
            &alias_log,
            crate::SessionOwnerInfo::current("alias-writer", None),
        )
        .unwrap();
        assert_eq!(log.head().await.unwrap(), Some(e1_id.clone()));
        log.append(make_event(Some(e1_id.clone()), "from-file-symlink"))
            .await
            .unwrap()
    };

    assert!(
        !alias_dir.join("events.jsonl.head").exists(),
        "file symlink must NEVER create a second .head in alias directory"
    );
    assert!(
        !alias_dir.join("events.jsonl.lock").exists(),
        "file symlink must NEVER create a second .lock in alias directory"
    );

    let canonical_ro = JsonlTreeEventLog::open_read_only(&canonical_log).unwrap();
    assert_eq!(
        canonical_ro.head().await.unwrap(),
        Some(e2_id.clone()),
        "canonical reopen must observe the head committed via file symlink"
    );

    // 2. Dangling file symlink (target not yet created) resolves to canonical parent
    let fresh_target_dir = dir.path.join("fresh_target");
    let dangling_dir = dir.path.join("dangling_alias");
    std::fs::create_dir_all(&fresh_target_dir).unwrap();
    std::fs::create_dir_all(&dangling_dir).unwrap();
    let fresh_target_log = fresh_target_dir.join("events.jsonl");
    let dangling_alias_log = dangling_dir.join("events.jsonl");
    std::os::unix::fs::symlink(&fresh_target_log, &dangling_alias_log).unwrap();

    let e_dangling = {
        let log = JsonlTreeEventLog::open_exclusive(
            &dangling_alias_log,
            crate::SessionOwnerInfo::current("dangling-writer", None),
        )
        .unwrap();
        log.append(make_event(None, "via-dangling-link"))
            .await
            .unwrap()
    };
    assert!(!dangling_dir.join("events.jsonl.head").exists());
    assert!(fresh_target_dir.join("events.jsonl.head").is_file());
    let reopened_fresh = JsonlTreeEventLog::open_read_only(&fresh_target_log).unwrap();
    assert_eq!(reopened_fresh.head().await.unwrap(), Some(e_dangling));
}

#[test]
fn model_response_preserves_reasoning_and_opaque_state_and_accepts_legacy_json() {
    let payload = EventPayload::ModelResponse {
        model: "glm-5.3".to_owned(),
        content: "Checking file".to_owned(),
        reasoning_content: Some("Let me inspect the entry point.".to_owned()),
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from_string("call_1"),
            name: "read".to_owned(),
            arguments: json!({"path": "main.rs"}),
            opaque_state: Some(json!({"thought_signatures": ["sig-1"]})),
        }],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: Some(json!({
            "state_v": 1,
            "parts": [
                {"ThoughtSignature": "sig-1"},
                {"ReasoningContent": "Let me inspect the entry point."}
            ],
            "response_id": "msg_123"
        })),
    };

    let serialized = serde_json::to_string(&payload).unwrap();
    let round_tripped: EventPayload = serde_json::from_str(&serialized).unwrap();
    assert_eq!(round_tripped, payload);

    // Legacy events.jsonl entries omit `reasoning_content` and `opaque_state`.
    let legacy = json!({
        "type": "model_response",
        "model": "glm-5.3",
        "content": "legacy",
        "tool_calls": [],
        "usage": {
            "input_tokens": 10,
            "output_tokens": 4,
            "cached_tokens": 0,
            "cache_creation_tokens": 0,
            "reasoning_tokens": 0
        },
        "finish_reason": "stop"
    });
    let parsed_legacy: EventPayload = serde_json::from_value(legacy).unwrap();
    match parsed_legacy {
        EventPayload::ModelResponse {
            reasoning_content,
            opaque_state,
            ..
        } => {
            assert_eq!(reasoning_content, None);
            assert_eq!(opaque_state, None);
        }
        other => panic!("unexpected variant: {other:?}"),
    }
}
