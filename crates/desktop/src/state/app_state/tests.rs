use super::*;

fn test_store() -> DesktopStore {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new())
}

#[test]
fn presets_injectors_approvals_and_slash_commands() {
    let mut store = test_store();
    assert!(!store.projects.is_empty());
    assert!(!store.threads.is_empty());

    store.apply_preset(PresetId::PendingHighRiskApproval);
    assert_eq!(
        store.active_thread().expect("thread").status,
        SessionStatus::PendingApproval
    );
    let appr_id = store
        .active_timeline()
        .iter()
        .find_map(|item| match item {
            TimelineItem::ApprovalCard { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("approval card");
    store.resolve_approval(&appr_id, ApprovalDecision::Deny);
    assert_eq!(store.active_thread().expect("thread").status, SessionStatus::Idle);

    store.apply_preset(PresetId::PlanModeReview);
    assert_eq!(store.active_thread().expect("thread").work_mode, WorkMode::Plan);
    let plan_id = store
        .active_timeline()
        .iter()
        .find_map(|item| match item {
            TimelineItem::ProposedPlanCard { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("plan card");
    store.resolve_plan(&plan_id, true);
    assert_eq!(store.active_thread().expect("thread").work_mode, WorkMode::Act);

    // Synchronous store /compact must never destructively mutate local timeline or fake token drops
    store.set_context_usage_percent(72);
    let before_pct = store.active_thread().expect("thread").context_percent();
    let before_items = store.active_timeline().len();
    assert!(store.submit_composer_text("/compact").is_none());
    let after_pct = store.active_thread().expect("thread").context_percent();
    assert_eq!(after_pct, before_pct);
    assert_eq!(store.active_timeline().len(), before_items);

    // Prompt submit triggers stream job and queues follow-ups while streaming
    let job = store.submit_composer_text("Refactor worktree merge queue");
    assert!(job.is_some());
    assert!(store.submit_composer_text("Also add benchmarks").is_none());
    assert_eq!(store.active_queued().len(), 1);

    // Dev panel injectors
    store.stop_active_stream();
    store.inject_ask_user();
    store.inject_checkpoint_and_diff();
    store.inject_terminal_burst();
    assert!(store.terminal_open);
    assert!(store.right_dock_open);
}

#[test]
fn single_empty_new_thread_draft_is_reused() {
    let mut store = test_store();
    let initial_len = store.threads.len();

    // First New Thread creates one empty draft
    let first_draft = store.create_thread(None, None);
    assert_eq!(store.threads.len(), initial_len + 1);
    assert_eq!(store.active_thread_id.as_deref(), Some(first_draft.as_str()));
    assert_eq!(store.active_thread().expect("draft").title, "New thread");

    // Repeated New Thread calls reuse the same empty draft instead of duplicating
    let second_call = store.create_thread(None, None);
    assert_eq!(second_call, first_draft);
    assert_eq!(store.threads.len(), initial_len + 1);

    // Switching project via New Thread updates the single draft's project instead of creating another
    let other_proj = store
        .projects
        .last()
        .expect("second project")
        .id
        .clone();
    let third_call = store.create_thread(Some(other_proj.clone()), Some("New thread".into()));
    assert_eq!(third_call, first_draft);
    assert_eq!(store.threads.len(), initial_len + 1);
    assert_eq!(store.active_thread().expect("draft").project_id, other_proj);

    // Once the user submits a message in the draft, a new draft can be created
    assert!(store.submit_composer_text("Implement single draft guard").is_some());
    assert_eq!(
        store.active_thread().expect("active").title,
        "Implement single draft guard"
    );
    let next_draft = store.create_thread(None, None);
    assert_ne!(next_draft, first_draft);
    assert_eq!(store.threads.len(), initial_len + 2);
}

#[test]
fn distill_active_thread_writes_valid_skill_md_and_refreshes_index() {
    let mut store = test_store();
    let ws = tempfile::tempdir().expect("ws");
    store.add_project_from_path(ws.path());
    assert!(
        store
            .submit_composer_text("Verify cargo clippy and test workspace")
            .is_some()
    );
    let skill_path = store
        .distill_active_thread_to_skill("My Release Check!")
        .expect("distill skill");
    assert!(skill_path.is_file());
    let raw = std::fs::read_to_string(&skill_path).expect("read SKILL.md");
    assert!(raw.contains("name: my-release-check"));
    assert!(raw.contains("Verify cargo clippy and test workspace"));
    assert!(
        store
            .local_skills
            .iter()
            .any(|sk| sk.name == "my-release-check")
    );
}

#[test]
fn fork_and_revert_thread_timeline_work_cleanly() {
    let mut store = test_store();
    store.create_thread(None, Some("Fork Test".into()));
    assert_eq!(store.active_timeline().len(), 0);
    assert!(store.submit_composer_text("First prompt").is_some());
    store.stop_active_stream();
    assert!(store.submit_composer_text("Second prompt").is_some());
    store.stop_active_stream();
    assert_eq!(store.active_timeline().len(), 4);

    let items = store.active_timeline().to_vec();
    let first_turn_id = items
        .iter()
        .find_map(|i| match i {
            TimelineItem::AssistantTurn { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("first turn");
    let second_user_id = items
        .iter()
        .rev()
        .find_map(|i| match i {
            TimelineItem::UserMessage { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("second user msg");

    let orig_tid = store.active_thread_id.clone().unwrap();
    let forked_tid = store
        .fork_thread_at_item(&first_turn_id)
        .expect("forked thread");
    assert_ne!(forked_tid, orig_tid);
    assert_eq!(store.active_timeline().len(), 2);

    store.select_thread(&orig_tid);
    let restored = store
        .revert_thread_to_user_message(&second_user_id)
        .expect("reverted text");
    assert_eq!(restored.text, "Second prompt");
    assert_eq!(store.active_timeline().len(), 2);
}

#[test]
fn agent_switch_requires_confirmation_and_compresses_session_handoff() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Agent Lock Test".into()));
    assert!(!store.active_thread_has_messages());

    // Empty thread switches directly with zero modal
    assert!(store.request_agent_backend_switch(AgentBackend::AcpClaudeCode));
    assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
    assert!(store.pending_agent_switch.is_none());

    // Once a message is sent, the session is bound to Claude Code
    assert!(store.submit_composer_text("Audit the auth handler").is_some());
    store.stop_active_stream();
    assert!(store.active_thread_has_messages());

    // Requesting Codex must NOT mutate the current session; opens secondary confirmation
    assert!(!store.request_agent_backend_switch(AgentBackend::AcpCodex));
    assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
    let pending = store
        .pending_agent_switch
        .clone()
        .expect("pending agent switch confirmation");
    assert_eq!(pending.from_backend, AgentBackend::AcpClaudeCode);
    assert_eq!(pending.to_backend, AgentBackend::AcpCodex);
    assert_eq!(pending.source_thread_id, tid);
    assert!(pending.preview_summary.contains("Audit the auth handler"));
    assert!(pending.preview_summary.contains("Claude Code → Codex"));

    // Cancel preserves current agent & clears modal
    store.cancel_agent_backend_switch();
    assert!(store.pending_agent_switch.is_none());
    assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
}

#[test]
fn resolve_native_provider_prefers_ready_gateway_and_infers_model_provider() {
    let mut store = test_store();
    // Explicit model with no gateway providers infers canonical provider
    assert_eq!(
        store.resolve_native_provider_and_model("deepseek-reasoner"),
        (
            Some("deepseek".to_owned()),
            Some("deepseek-reasoner".to_owned())
        )
    );
    // Ready Gateway provider overrides untouched placeholder default
    store.live_providers.push(GatewayProviderSummary {
        id: "zhipu-main".to_owned(),
        name: "Zhipu GLM".to_owned(),
        base_url: "https://open.bigmodel.cn/api/paas/v4".to_owned(),
        protocol: "openai-compat".to_owned(),
        enabled: true,
        local: Some(false),
        auth_type: None,
        key_stored: true,
        health: "ok".to_owned(),
        p50: Some(120.0),
        err_rate: None,
        last_error: None,
        discovered_models: Some(vec!["glm-5.3-flash".to_owned()]),
    });
    assert_eq!(
        store.resolve_native_provider_and_model("claude-sonnet-4-5"),
        (Some("zhipu-main".to_owned()), None)
    );
    assert_eq!(
        store.resolve_native_provider_and_model("glm-5.3-flash"),
        (
            Some("zhipu-main".to_owned()),
            Some("glm-5.3-flash".to_owned())
        )
    );

    let _ = store.create_thread(None, Some("Retry Check".into()));
    assert!(store.submit_composer_text("Explain this error").is_some());
    assert_eq!(
        store.last_user_prompt().as_deref(),
        Some("Explain this error")
    );
}

#[test]
fn resolve_native_harness_route_proxies_via_qioqiod_for_keychain_providers_and_oauth() {
    let mut store = test_store();
    store.http_client.configure_gateway(Some(
        crate::infra::http_client::GatewayEndpointConfig {
            base_url: "http://127.0.0.1:18082".to_owned(),
            bearer_token: Some("ctrl-secret-token".to_owned()),
        },
    ));
    store.live_providers.push(GatewayProviderSummary {
        id: "claude-code-settings".to_owned(),
        name: "Claude Code (settings.json)".to_owned(),
        base_url: "https://open.bigmodel.cn/api/anthropic".to_owned(),
        protocol: "anthropic".to_owned(),
        enabled: true,
        local: Some(false),
        auth_type: None,
        key_stored: true,
        health: "ok".to_owned(),
        p50: Some(130.0),
        err_rate: None,
        last_error: None,
        discovered_models: Some(vec!["glm-5.3-flash".to_owned(), "glm-5.4".to_owned()]),
    });
    store.live_subscriptions.push(
        serde_json::from_value(serde_json::json!({
            "id": "codex-chatgpt-oauth",
            "providerId": "codex-oauth",
            "adapterId": "openai_chatgpt",
            "label": "Codex / ChatGPT OAuth",
            "enabled": true,
            "availability": "available",
            "accountIdentity": "dev@example.com",
            "planType": "plus",
            "authMethod": "oauth_pkce",
            "authStatus": "active",
            "availableModels": ["gpt-5.3-codex", "gpt-5.4"],
            "health": "ok",
            "tokenStored": true,
            "createdAt": 1700000000.0,
            "updatedAt": 1700000000.0
        }))
        .expect("valid SubscriptionAccount JSON"),
    );

    // 1. Anthropic-protocol Keychain provider (`claude-code-settings`) routes via /v1/messages
    let glm_route = store.resolve_native_harness_route("glm-5.3-flash");
    assert_eq!(glm_route.provider.as_deref(), Some("anthropic"));
    assert_eq!(glm_route.model_id.as_deref(), Some("glm-5.3-flash"));
    assert!(
        glm_route
            .extra_env
            .contains(&("ANTHROPIC_BASE_URL".to_owned(), "http://127.0.0.1:18082".to_owned()))
    );
    assert!(
        glm_route
            .extra_env
            .contains(&("ANTHROPIC_API_KEY".to_owned(), "ctrl-secret-token".to_owned()))
    );

    // 2. Default claude-sonnet-4-5 also routes via Anthropic-protocol qioqiod proxy (never raw provider id)
    let claude_route = store.resolve_native_harness_route("claude-sonnet-4-5");
    assert_eq!(claude_route.provider.as_deref(), Some("anthropic"));
    assert_eq!(claude_route.model_id.as_deref(), Some("claude-sonnet-4-5"));
    assert!(
        claude_route
            .extra_env
            .iter()
            .any(|(k, v)| k == "ANTHROPIC_BASE_URL" && v == "http://127.0.0.1:18082")
    );

    // 3. Codex OAuth subscription model routes via OpenAI-compat /v1/chat/completions
    let codex_route = store.resolve_native_harness_route("gpt-5.3-codex");
    assert_eq!(codex_route.provider.as_deref(), Some("openai"));
    assert_eq!(codex_route.model_id.as_deref(), Some("gpt-5.3-codex"));
    assert!(
        codex_route.extra_env.contains(&(
            "OPENAI_BASE_URL".to_owned(),
            "http://127.0.0.1:18082/v1".to_owned()
        ))
    );
    assert!(
        codex_route
            .extra_env
            .contains(&("OPENAI_API_KEY".to_owned(), "ctrl-secret-token".to_owned()))
    );

    // 4. Explicit direct API key override bypasses qioqiod proxy injection
    store.live_turn_env_overrides = vec![("OPENROUTER_API_KEY".to_owned(), "sk-or-test".to_owned())];
    let direct_route = store.resolve_native_harness_route("openrouter/free");
    assert_eq!(direct_route.provider.as_deref(), Some("openrouter"));
    assert_eq!(direct_route.model_id.as_deref(), Some("openrouter/free"));
    assert!(direct_route.extra_env.is_empty());
}

#[test]
fn toast_dedup_increments_repeat_count_without_flooding() {
    let mut store = test_store();
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
    assert_eq!(store.toasts.len(), 1);
    assert_eq!(store.toasts[0].repeat_count, 3);
}

#[test]
fn reasoning_effort_support_respects_model_and_acp_capabilities() {
    assert!(supported_reasoning_efforts(AgentBackend::Native, "claude-sonnet-4-5", &[]).is_some());
    assert!(supported_reasoning_efforts(AgentBackend::Native, "gpt-5.4", &[]).is_some());
    assert_eq!(
        supported_reasoning_efforts(AgentBackend::Native, "glm-5.3", &[])
            .expect("glm-5.3")
            .levels,
        vec![ReasoningEffort::Low, ReasoningEffort::High]
    );
    assert!(supported_reasoning_efforts(AgentBackend::Native, "deepseek-chat", &[]).is_none());
    assert!(supported_reasoning_efforts(AgentBackend::Native, "openrouter/free", &[]).is_none());

    // ACP relies strictly on dynamic configOptions (`thought_level` / effort option)
    assert!(supported_reasoning_efforts(AgentBackend::AcpCodex, "gpt-5.3-codex", &[]).is_none());
    let opts = vec![AcpDynamicConfigOption {
        id: "thought_level".into(),
        name: "Thinking".into(),
        category: Some("thought_level".into()),
        current_value: Some("medium".into()),
        choices: vec![
            AcpConfigChoice {
                value: "low".into(),
                label: "Low".into(),
                description: None,
                group: None,
            },
            AcpConfigChoice {
                value: "medium".into(),
                label: "Medium".into(),
                description: None,
                group: None,
            },
        ],
    }];
    let acp_sup = supported_reasoning_efforts(AgentBackend::AcpCodex, "gpt-5.3-codex", &opts)
        .expect("acp thought_level");
    assert_eq!(acp_sup.levels, vec![ReasoningEffort::Low, ReasoningEffort::Medium]);
    assert_eq!(acp_sup.default, ReasoningEffort::Medium);
}

#[test]
fn page_navigation_back_preserves_state_and_streaming_activity_does_not_reorder() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Streaming check".into()));
    let before_ms = store
        .threads
        .iter()
        .find(|t| t.id == tid)
        .expect("thread")
        .last_activity_ms;

    store.model_picker_provider = Some("anthropic".into());
    store.model_picker_query = "sonnet".into();
    store.navigate_to_mode(PrimaryMode::Resources, -240.0, true);
    assert_eq!(store.primary_mode, PrimaryMode::Resources);
    assert_eq!(store.page_nav_stack.len(), 1);

    // Token/tool deltas must NOT rewrite `last_activity_ms`
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: "missing".into(),
        chunk: "token".into(),
    });
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .last_activity_ms,
        before_ms
    );

    let restored = store.navigate_page_back().expect("pop nav snapshot");
    assert_eq!(restored.primary_mode, PrimaryMode::Workspace);
    assert_eq!(store.primary_mode, PrimaryMode::Workspace);
    assert_eq!(store.model_picker_provider.as_deref(), Some("anthropic"));
    assert_eq!(store.model_picker_query, "sonnet");
    assert!(store.model_picker_open);
    assert_eq!(store.pending_restore_scroll_y, Some(-240.0));
}

#[test]
fn compaction_preserves_original_timeline_appends_card_and_rolls_back_on_db_error() {
    let mut store = test_store();
    store.apply_preset(PresetId::IdleWorkspace);
    let tid = store.active_thread_id.clone().expect("active thread");
    let before_ids: Vec<String> = store
        .active_timeline()
        .iter()
        .map(|item| item.id().to_owned())
        .collect();
    assert!(!before_ids.is_empty());

    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.last_input_tokens = Some(12_345);
        t.active_context_tokens_est = Some(9_000);
    }

    let ok_outcome = HarnessCompactOutcome {
        compacted: true,
        checkpoint_event_id: Some("ckpt-e2e-12345678".to_owned()),
        pruned_up_to: None,
        summary: Some("Compacted early turns safely.".to_owned()),
        before_messages: 8,
        after_messages: 3,
        kept_messages_count: 2,
        before_estimated_tokens: 9_000,
        after_estimated_tokens: 1_850,
        reason: None,
        idempotent_replay: false,
    };
    store.apply_compaction_outcome(&tid, Ok(ok_outcome));

    let after_timeline = store.active_timeline();
    assert_eq!(after_timeline.len(), before_ids.len() + 1);
    let preserved_prefix: Vec<String> = after_timeline[..before_ids.len()]
        .iter()
        .map(|item| item.id().to_owned())
        .collect();
    assert_eq!(preserved_prefix, before_ids);
    assert!(matches!(
        after_timeline.last(),
        Some(TimelineItem::ContextCompaction {
            checkpoint_event_id,
            before_messages: 8,
            after_messages: 3,
            after_estimated_tokens: Some(1_850),
            ..
        }) if checkpoint_event_id == "ckpt-e2e-12345678"
    ));
    let thread_after = store.active_thread().expect("thread");
    assert_eq!(thread_after.active_context_tokens_est, Some(1_850));
    assert_eq!(thread_after.last_input_tokens, Some(12_345));

    // Inject SQLite persistence error -> in-memory timeline card and token updates must roll back
    store.clear_toasts();
    store.db.inject_timeline_write_failure_for_test();
    let len_before_err = store.active_timeline().len();
    let rollback_outcome = HarnessCompactOutcome {
        compacted: true,
        checkpoint_event_id: Some("ckpt-should-rollback".to_owned()),
        pruned_up_to: None,
        summary: Some("Should fail DB write.".to_owned()),
        before_messages: 6,
        after_messages: 2,
        kept_messages_count: 2,
        before_estimated_tokens: 1_850,
        after_estimated_tokens: 600,
        reason: None,
        idempotent_replay: false,
    };
    store.apply_compaction_outcome(&tid, Ok(rollback_outcome));
    assert_eq!(store.active_timeline().len(), len_before_err);
    assert_eq!(
        store.active_thread().expect("thread").active_context_tokens_est,
        Some(1_850)
    );
    assert!(
        store
            .toasts
            .iter()
            .any(|t| t.level == ToastLevel::Error),
        "expected Error toast after DB rollback"
    );
}

#[test]
fn compaction_capability_blocks_streaming_and_unknown_context_never_fabricates() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Unknown Window".into()));
    let unknown_limit = store.known_model_context_limit("custom/local-unknown-model");
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.model_id = "custom/local-unknown-model".to_owned();
        t.context_limit_tokens = unknown_limit;
        t.status = SessionStatus::Streaming;
        t.last_input_tokens = Some(4_321);
        t.active_context_tokens_est = Some(2_100);
    }

    let thread = store.active_thread().expect("thread");
    assert_eq!(thread.context_limit_tokens, 0);
    let view = thread.context_usage_view();
    assert_eq!(view.limit_tokens, None);
    assert_eq!(view.percent, None);
    assert_eq!(view.last_input_tokens, Some(4_321));
    assert_eq!(view.active_context_est_tokens, Some(2_100));

    let cap = store.active_compaction_capability();
    assert!(
        !cap.can_run_now,
        "running turn must never permit concurrent compaction"
    );
    if cap.support == CompactionSupport::Supported {
        assert!(cap.blocked_reason.is_some());
    }
}

#[test]
fn projection_recovery_backfills_runtime_committed_compaction_after_sqlite_failure_and_reopen() {
    use qioqio_core::{
        AgentId, ChatMessage, EventEnvelope, EventId, EventLog, EventPayload, ExecutorKind,
        JsonlTreeEventLog, TokenUsage,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));

    let mut store = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path.clone(),
        db_path.clone(),
        false,
        TracingRingBuffer::new(),
    );
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    store.add_project_from_path(&proj_dir);
    let tid = store.create_thread(None, Some("Recovery Session".into()));
    store.timelines.entry(tid.clone()).or_default().push(
        TimelineItem::UserMessage {
            id: "u-orig-1".to_owned(),
            text: "Original user message must survive".to_owned(),
            chips: Vec::new(),
            timestamp: "10:00".to_owned(),
        },
    );
    {
        let th = store.threads.iter().find(|t| t.id == tid).expect("th").clone();
        let tl = store.timelines.get(&tid).expect("tl").clone();
        store.db.commit_thread_and_timeline(&th, &tl).expect("seed thread");
    }

    // Write real committed runtime events (incl. CompactionCheckpoint) to <dir>/sessions/<tid>/events.jsonl
    let session_dir = store.thread_session_dir(&tid);
    std::fs::create_dir_all(&session_dir).expect("mkdir session");
    let log_path = session_dir.join("events.jsonl");
    let ckpt_id_str = "01999999-aaaa-bbbb-cccc-111111111111";
    let pre_ckpt_id = rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        let e1 = log
            .append(EventEnvelope::new(
                None,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "Original user message must survive".to_owned(),
                    metadata: Default::default(),
                },
            ))
            .await
            .expect("e1");
        let e2 = log
            .append(EventEnvelope::new(
                Some(e1.clone()),
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "gpt-4o-mini".to_owned(),
                    content: "Initial reply".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 321,
                        output_tokens: 45,
                        ..TokenUsage::default()
                    },
                    finish_reason: qioqio_core::FinishReason::Stop,
                },
            ))
            .await
            .expect("e2");
        let mut ckpt_env = EventEnvelope::new(
            Some(e2.clone()),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::CompactionCheckpoint {
                summary: "Recovered runtime compaction summary".to_owned(),
                pruned_up_to: e1,
                pinned_constraints_hash: "h".to_owned(),
                kept_messages: vec![ChatMessage::assistant("Initial reply")],
                request_id: Some("req-recover-1".to_owned()),
            },
        );
        ckpt_env.id = EventId::from_string(ckpt_id_str);
        log.append(ckpt_env).await.expect("ckpt");
        e2
    });

    // Simulate SQLite write failure right after runtime committed compaction
    store.db.inject_timeline_write_failure_for_test();
    store.apply_compaction_outcome(
        &tid,
        Ok(HarnessCompactOutcome {
            compacted: true,
            checkpoint_event_id: Some(ckpt_id_str.to_owned()),
            pruned_up_to: None,
            summary: Some("Recovered runtime compaction summary".to_owned()),
            before_messages: 2,
            after_messages: 2,
            kept_messages_count: 1,
            before_estimated_tokens: 900,
            after_estimated_tokens: 240,
            reason: None,
            idempotent_replay: false,
        }),
    );
    assert!(
        store
            .timelines
            .get(&tid)
            .expect("tl")
            .iter()
            .all(|i| !matches!(i, TimelineItem::ContextCompaction { .. })),
        "failed DB commit must roll back uncommitted UI card"
    );
    store.db.clear_timeline_write_failure_for_test();
    drop(store);

    // Reopen Desktop store from disk -> automatic runtime lineage reconciliation must backfill the card
    let mut reopened = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    let recovered_tl = reopened.timelines.get(&tid).expect("reopened timeline");
    assert!(
        recovered_tl
            .iter()
            .any(|i| matches!(i, TimelineItem::UserMessage { id, .. } if id == "u-orig-1")),
        "original user history must remain intact"
    );
    let compactions: Vec<_> = recovered_tl
        .iter()
        .filter_map(|i| match i {
            TimelineItem::ContextCompaction {
                id,
                checkpoint_event_id,
                summary,
                ..
            } => Some((id.clone(), checkpoint_event_id.clone(), summary.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(compactions.len(), 1);
    assert_eq!(compactions[0].0, format!("compact-{ckpt_id_str}"));
    assert_eq!(compactions[0].1, ckpt_id_str);
    assert_eq!(compactions[0].2, "Recovered runtime compaction summary");

    // Verify SQLite itself persisted the reconciled card (not only in-memory)
    let loaded = reopened.db.load_workspace().expect("load").expect("snap");
    let db_compactions = loaded
        .timelines
        .get(&tid)
        .expect("db tl")
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(db_compactions, 1);

    // Roll back runtime head before checkpoint -> reconciliation drops off-branch card, preserves UserMessage
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        log.set_head(Some(pre_ckpt_id)).await.expect("rollback head");
    });
    assert!(reopened.reconcile_thread_projection_from_runtime(&tid));
    let after_rollback_tl = reopened.timelines.get(&tid).expect("after rollback tl");
    assert!(
        after_rollback_tl
            .iter()
            .any(|i| matches!(i, TimelineItem::UserMessage { id, .. } if id == "u-orig-1"))
    );
    assert_eq!(
        after_rollback_tl
            .iter()
            .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
            .count(),
        0
    );
}

#[test]
fn daemon_compaction_replay_is_idempotent_in_memory_and_sqlite_and_preserves_full_id() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Daemon Replay".into()));
    let full_id_a = "sharedprefix-aaaa-1111-2222-333333333333".to_owned();
    let full_id_b = "sharedprefix-bbbb-4444-5555-666666666666".to_owned();

    // Replay the exact same checkpoint twice (simulating CompactResult + EventDelta or reconnect replay)
    for _ in 0..2 {
        store.apply_harness_delta(HarnessUiDelta::CompactionRecorded {
            thread_id: tid.clone(),
            checkpoint_event_id: full_id_a.clone(),
            request_id: None,
            summary: "First daemon compaction".to_owned(),
            kept_messages_count: 2,
            active_context_tokens_est: 420,
            is_historical: false,
        });
    }
    let ui_count_after_replay = store
        .timelines
        .get(&tid)
        .expect("tl")
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    let db_count_after_replay = store
        .db
        .load_workspace()
        .expect("load")
        .expect("snap")
        .timelines
        .get(&tid)
        .expect("db tl")
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(ui_count_after_replay, 1, "UI must deduplicate replayed checkpoint");
    assert_eq!(db_count_after_replay, 1, "SQLite must match UI count == 1");

    // Distinct checkpoint sharing the same 12-char prefix must NOT collide
    store.apply_harness_delta(HarnessUiDelta::CompactionRecorded {
        thread_id: tid.clone(),
        checkpoint_event_id: full_id_b.clone(),
        request_id: None,
        summary: "Second daemon compaction".to_owned(),
        kept_messages_count: 2,
        active_context_tokens_est: 310,
        is_historical: false,
    });
    let ids: Vec<String> = store
        .timelines
        .get(&tid)
        .expect("tl")
        .iter()
        .filter_map(|i| match i {
            TimelineItem::ContextCompaction { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ids,
        vec![
            format!("compact-{full_id_a}"),
            format!("compact-{full_id_b}"),
        ]
    );
}

#[test]
fn multi_request_turn_separates_last_request_from_turn_total_and_daemon_status_sync_updates_est() {
    use qioqio_core::{
        AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, FinishReason,
        JsonlTreeEventLog, TokenUsage,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    let mut store = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    store.add_project_from_path(&proj_dir);
    let tid = store.create_thread(None, Some("Usage Separation".into()));

    // Write a multi-step tool turn with TWO HTTP requests of 321 input tokens each (turn total 642)
    let session_dir = store.thread_session_dir(&tid);
    std::fs::create_dir_all(&session_dir).expect("mkdir session");
    let log_path = session_dir.join("events.jsonl");
    rt.block_on(async {
        let log = JsonlTreeEventLog::open(&log_path).expect("open log");
        let u1 = log
            .append(EventEnvelope::new(
                None,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "Run tool and answer".to_owned(),
                    metadata: Default::default(),
                },
            ))
            .await
            .expect("u1");
        let r1 = log
            .append(EventEnvelope::new(
                Some(u1),
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "gpt-4o-mini".to_owned(),
                    content: String::new(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage {
                        input_tokens: 321,
                        output_tokens: 20,
                        ..TokenUsage::default()
                    },
                    finish_reason: FinishReason::ToolCalls,
                },
            ))
            .await
            .expect("r1");
        log.append(EventEnvelope::new(
            Some(r1),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "gpt-4o-mini".to_owned(),
                content: "Tool finished".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 321,
                    output_tokens: 30,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::Stop,
            },
        ))
        .await
        .expect("r2");
    });

    // LiveTurnEvent::TurnComplete reports cumulative tokens_in = 642
    store.apply_live_turn_event(LiveTurnEvent::TurnComplete {
        thread_id: tid.clone(),
        turn_id: "turn-1".to_owned(),
        final_text: Some("Tool finished".to_owned()),
        tokens_in: 642,
        tokens_out: 50,
    });
    let view = store.active_thread().expect("thread").context_usage_view();
    assert_eq!(
        view.last_input_tokens,
        Some(321),
        "Last request input must reflect the single latest model request (321), not cumulative 642"
    );
    assert_eq!(
        view.last_turn_input_tokens,
        Some(642),
        "Last turn total input must preserve the cumulative turn sum (642)"
    );

    // Daemon live StatusSynced immediately updates active_context_tokens_est (e.g. 355 -> 792)
    store.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(355),
        last_input_tokens: Some(321),
        last_turn_input_tokens: Some(642),
        context_limit_tokens: Some(128_000),
    });
    assert_eq!(
        store.active_thread().expect("t").active_context_tokens_est,
        Some(355)
    );
    store.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid,
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(792),
        last_input_tokens: Some(780),
        last_turn_input_tokens: Some(780),
        context_limit_tokens: Some(128_000),
    });
    let updated = store.active_thread().expect("t").context_usage_view();
    assert_eq!(updated.active_context_est_tokens, Some(792));
    assert_eq!(updated.last_input_tokens, Some(780));
    assert_eq!(updated.limit_tokens, Some(128_000));
}

#[test]
fn acp_probe_failure_reports_probe_failed_distinct_from_unsupported() {
    let mut store = test_store();
    store.active_agent_backend = AgentBackend::AcpCodex;
    store.acp_config_options.remove(&AgentBackend::AcpCodex);
    store.acp_probe_errors.remove(&AgentBackend::AcpCodex);
    assert_eq!(
        store.active_compaction_capability().support,
        CompactionSupport::Unknown
    );

    store.acp_probe_errors.insert(
        AgentBackend::AcpCodex,
        "codex-acp timed out during initialize".to_owned(),
    );
    let failed_cap = store.active_compaction_capability();
    assert_eq!(failed_cap.support, CompactionSupport::ProbeFailed);
    assert!(!failed_cap.can_run_now);
    assert!(failed_cap.reason.contains("timed out"));

    store
        .acp_config_options
        .insert(AgentBackend::AcpCodex, Vec::new());
    assert_eq!(
        store.active_compaction_capability().support,
        CompactionSupport::Unsupported
    );
}

#[test]
fn desktop_queues_new_turn_while_compaction_in_flight_and_drains_after_completion() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Queue During Compact".into()));
    store.compaction_in_flight = Some(tid.clone());

    // New user prompt submitted during in-flight compaction must be queued, never dispatched concurrently
    assert!(
        store
            .submit_composer_text("Follow-up during compaction")
            .is_none(),
        "must not start a live turn while compaction is in flight"
    );
    assert_eq!(store.queued_messages.get(&tid).map(Vec::len), Some(1));
    assert_eq!(
        store.pop_next_queued_message(&tid),
        None,
        "must not drain queued turns while compaction is still in flight"
    );

    // Once compaction completes, the queued follow-up drains cleanly
    store.apply_compaction_outcome(
        &tid,
        Ok(HarnessCompactOutcome {
            compacted: true,
            checkpoint_event_id: Some("ckpt-queue-1".to_owned()),
            pruned_up_to: None,
            summary: Some("Compacted".to_owned()),
            before_messages: 6,
            after_messages: 3,
            kept_messages_count: 2,
            before_estimated_tokens: 2_000,
            after_estimated_tokens: 700,
            reason: None,
            idempotent_replay: false,
        }),
    );
    assert_eq!(
        store.pop_next_queued_message(&tid).as_deref(),
        Some("Follow-up during compaction")
    );
    assert!(!store.queued_messages.contains_key(&tid));
}

#[test]
fn daemon_compaction_sqlite_failure_blocks_standalone_status_bypass_and_commits_atomically_on_recovery() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Daemon Atomic Fault".into()));
    store.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(925),
        last_input_tokens: Some(810),
        last_turn_input_tokens: Some(810),
        context_limit_tokens: None,
    });
    assert_eq!(
        store.threads.iter().find(|t| t.id == tid).unwrap().active_context_tokens_est,
        Some(925)
    );

    // Block timeline_items inserts (simulating Codex's SQLite trigger on context_compaction)
    store.db.inject_timeline_write_failure_for_test();
    store.compaction_in_flight = Some(tid.clone());
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.pending_compaction_request_id = Some("req-daemon-atomic-1".to_owned());
        let clone = t.clone();
        store.db.upsert_thread(&clone).unwrap();
    }

    // 1. Live CompactionRecorded fails SQLite commit -> rolls back card & usage, retains pending_req
    store.apply_harness_delta(HarnessUiDelta::CompactionRecorded {
        thread_id: tid.clone(),
        checkpoint_event_id: "ckpt-atomic-1".to_owned(),
        request_id: Some("req-daemon-atomic-1".to_owned()),
        summary: "Compacted summary".to_owned(),
        kept_messages_count: 2,
        active_context_tokens_est: 447,
        is_historical: false,
    });
    assert!(store.toasts.iter().any(|t| t.level == ToastLevel::Error));

    // 2. Subsequent standalone StatusUpdate MUST NOT overwrite SQLite threads.active_context_tokens_est
    store.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(447),
        last_input_tokens: Some(810),
        last_turn_input_tokens: Some(810),
        context_limit_tokens: None,
    });

    let snap_during_fault = store.db.load_workspace().unwrap().unwrap();
    let db_thread_fault = snap_during_fault
        .threads
        .iter()
        .find(|t| t.id == tid)
        .unwrap();
    let db_cards_fault = snap_during_fault
        .timelines
        .get(&tid)
        .map(|tl| {
            tl.iter()
                .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(db_cards_fault, 0);
    assert_eq!(
        db_thread_fault.active_context_tokens_est,
        Some(925),
        "standalone StatusUpdate must NOT persist 447 in SQLite when paired compaction card failed"
    );
    assert_eq!(
        db_thread_fault.pending_compaction_request_id.as_deref(),
        Some("req-daemon-atomic-1")
    );

    // 3. Clear DB fault -> next StatusUpdate (or reconnect Welcome) commits BOTH card and 447 atomically
    store.db.clear_timeline_write_failure_for_test();
    store.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(447),
        last_input_tokens: Some(810),
        last_turn_input_tokens: Some(810),
        context_limit_tokens: None,
    });
    let snap_recovered = store.db.load_workspace().unwrap().unwrap();
    let db_thread_ok = snap_recovered
        .threads
        .iter()
        .find(|t| t.id == tid)
        .unwrap();
    let db_cards_ok = snap_recovered.timelines[&tid]
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(db_cards_ok, 1, "paired compaction card must commit atomically upon recovery");
    assert_eq!(db_thread_ok.active_context_tokens_est, Some(447));
    assert_eq!(db_thread_ok.pending_compaction_request_id, None);
}

#[test]
fn daemon_historical_replay_backfills_card_without_rewinding_newer_welcome_estimate() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Historical Replay".into()));

    // Welcome advertises newer post-turn active context estimate (1357) and last_input_tokens (890)
    store.apply_harness_delta(HarnessUiDelta::Connected {
        session_id: qioqio_core::SessionId::from_string("s-replay"),
        head_seq: 9,
        awaiting_catchup: true,
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(1_357),
        last_input_tokens: Some(890),
        last_turn_input_tokens: Some(890),
        context_limit_tokens: None,
    });

    // Historical catch-up replay streams an older ModelResponse (120) and older CompactionCheckpoint (403)
    store.apply_harness_delta(HarnessUiDelta::TurnComplete {
        thread_id: tid.clone(),
        turn_id: "hist-turn-1".to_owned(),
        tokens_in: 120,
        is_historical: true,
    });
    store.apply_harness_delta(HarnessUiDelta::CompactionRecorded {
        thread_id: tid.clone(),
        checkpoint_event_id: "ckpt-hist-5".to_owned(),
        request_id: Some("req-old-5".to_owned()),
        summary: "Earlier compaction".to_owned(),
        kept_messages_count: 2,
        active_context_tokens_est: 403,
        is_historical: true,
    });
    store.apply_harness_delta(HarnessUiDelta::InitialSyncComplete {
        thread_id: tid.clone(),
    });

    let th = store.threads.iter().find(|t| t.id == tid).unwrap();
    assert_eq!(
        th.active_context_tokens_est,
        Some(1_357),
        "historical checkpoint replay must NOT rewind Welcome's newer estimate (1357 -> 403)"
    );
    assert_eq!(
        th.last_input_tokens,
        Some(890),
        "historical TurnComplete replay must NOT rewind Welcome's last_input_tokens"
    );

    let snap = store.db.load_workspace().unwrap().unwrap();
    let db_th = snap.threads.iter().find(|t| t.id == tid).unwrap();
    assert_eq!(db_th.active_context_tokens_est, Some(1_357));
    assert_eq!(db_th.last_input_tokens, Some(890));
    let cards = snap.timelines[&tid]
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(cards, 1, "historical replay must still backfill missing compaction card");
}

#[test]
fn compaction_outcome_distinguishes_unknown_vs_definitive_rejection_for_request_id_retention() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Retry RequestId".into()));

    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.pending_compaction_request_id = Some("req-retry-keep-1".to_owned());
        let clone = t.clone();
        store.db.upsert_thread(&clone).unwrap();
    }

    // 1. UnknownOutcome (lost stdout / signal kill / dropped channel) -> RETAINS pending_compaction_request_id
    store.apply_compaction_outcome(
        &tid,
        Err(CompactionInvokeError::UnknownOutcome(
            "lost stdout JSON".to_owned(),
        )),
    );
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .pending_compaction_request_id
            .as_deref(),
        Some("req-retry-keep-1")
    );
    let db_snap = store.db.load_workspace().unwrap().unwrap();
    assert_eq!(
        db_snap
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .pending_compaction_request_id
            .as_deref(),
        Some("req-retry-keep-1")
    );

    // 2. Confirmed compaction whose SQLite commit fails -> rolls back and RETAINS pending_compaction_request_id
    store.db.inject_timeline_write_failure_for_test();
    store.apply_compaction_outcome(
        &tid,
        Ok(HarnessCompactOutcome {
            compacted: true,
            checkpoint_event_id: Some("ckpt-db-fail".to_owned()),
            pruned_up_to: None,
            summary: Some("Summary".to_owned()),
            before_messages: 6,
            after_messages: 3,
            kept_messages_count: 2,
            before_estimated_tokens: 1_500,
            after_estimated_tokens: 500,
            reason: None,
            idempotent_replay: false,
        }),
    );
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .pending_compaction_request_id
            .as_deref(),
        Some("req-retry-keep-1")
    );
    store.db.clear_timeline_write_failure_for_test();

    // 3. DefinitiveRejection (when runtime did NOT commit req) -> CLEARS pending_compaction_request_id
    store.apply_compaction_outcome(
        &tid,
        Err(CompactionInvokeError::DefinitiveRejection(
            "session locked by another writer".to_owned(),
        )),
    );
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .pending_compaction_request_id,
        None
    );
}

#[test]
fn cold_start_initial_daemon_sync_is_atomic_under_sqlite_fault_and_preserves_newer_owner_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("cold-start.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    DesktopConfig {
        auto_start_daemon: false,
        use_in_memory_db: false,
        ..DesktopConfig::default()
    }
    .save(&cfg_path)
    .unwrap();

    // 1. Original DesktopStore persists pre-compaction state (925 tokens, 0 cards), then exits completely
    let proj_dir = dir.path().join("proj");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    let tid = {
        let mut orig = DesktopStore::bootstrap(
            Arc::clone(&rt),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        orig.disable_auto_acp_probe = true;
        orig.add_project_from_path(&proj_dir);
        let tid = orig.ensure_live_session_thread("cold-ext-daemon");
        orig.apply_harness_delta(HarnessUiDelta::StatusSynced {
            thread_id: tid.clone(),
            compaction_capability: qioqio_daemon::SessionCapability::Supported,
            active_context_tokens_est: Some(925),
            last_input_tokens: Some(810),
            last_turn_input_tokens: Some(810),
            context_limit_tokens: None,
        });
        tid
    };

    // 2. Install SQLite fault blocking `context_compaction` inserts BEFORE cold-starting a brand-new DesktopStore
    let conn = rusqlite::Connection::open(&db_path).expect("open db");
    conn.execute_batch(
        "CREATE TRIGGER reject_cold_card BEFORE INSERT ON timeline_items \
         WHEN NEW.payload_json LIKE '%context_compaction%' \
         BEGIN SELECT RAISE(ABORT, 'cold-start sqlite fault'); END;",
    )
    .expect("install trigger");

    // 3. Brand-new DesktopStore cold-starts (empty in-memory unpersisted_compaction_projections!)
    //    and receives Welcome (newer owner usage 1357) + historical CompactionCheckpoint (403) + InitialSyncComplete
    let mut cold = DesktopStore::bootstrap(
        Arc::clone(&rt),
        cfg_path,
        db_path,
        false,
        TracingRingBuffer::new(),
    );
    cold.disable_auto_acp_probe = true;
    let reselected = cold.ensure_live_session_thread("cold-ext-daemon");
    assert_eq!(reselected, tid);

    cold.apply_harness_delta(HarnessUiDelta::Connected {
        session_id: qioqio_core::SessionId::from_string("cold-ext-daemon"),
        head_seq: 9,
        awaiting_catchup: true,
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(1_357),
        last_input_tokens: Some(990),
        last_turn_input_tokens: Some(990),
        context_limit_tokens: None,
    });
    // Mid-catchup (before InitialSyncComplete): SQLite MUST still hold 925
    assert_eq!(
        cold.db
            .load_workspace()
            .unwrap()
            .unwrap()
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .active_context_tokens_est,
        Some(925)
    );

    cold.apply_harness_delta(HarnessUiDelta::CompactionRecorded {
        thread_id: tid.clone(),
        checkpoint_event_id: "ckpt-cold-1".to_owned(),
        request_id: Some("req-cold-1".to_owned()),
        summary: "Cold compaction summary".to_owned(),
        kept_messages_count: 2,
        active_context_tokens_est: 403,
        is_historical: true,
    });
    cold.apply_harness_delta(HarnessUiDelta::InitialSyncComplete {
        thread_id: tid.clone(),
    });

    // Initial sync failed atomically: SQLite & memory MUST remain at 925 with 0 cards
    assert!(cold.toasts.iter().any(|t| t.level == ToastLevel::Error));
    let snap_fault = cold.db.load_workspace().unwrap().unwrap();
    let db_th_fault = snap_fault.threads.iter().find(|t| t.id == tid).unwrap();
    let db_cards_fault = snap_fault
        .timelines
        .get(&tid)
        .map(|tl| {
            tl.iter()
                .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(db_cards_fault, 0);
    assert_eq!(
        db_th_fault.active_context_tokens_est,
        Some(925),
        "cold-start Welcome MUST NOT persist 1357 in SQLite when paired historical compaction card fails"
    );

    // 4. Subsequent live StatusUpdate while fault persists MUST also stay blocked
    cold.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(1_420),
        last_input_tokens: Some(1_050),
        last_turn_input_tokens: Some(1_050),
        context_limit_tokens: None,
    });
    assert_eq!(
        cold.db
            .load_workspace()
            .unwrap()
            .unwrap()
            .threads
            .iter()
            .find(|t| t.id == tid)
            .unwrap()
            .active_context_tokens_est,
        Some(925)
    );

    // 5. Clear SQLite fault -> next StatusUpdate commits card + latest owner usage (1420) atomically
    conn.execute_batch("DROP TRIGGER reject_cold_card;")
        .expect("drop trigger");
    cold.apply_harness_delta(HarnessUiDelta::StatusSynced {
        thread_id: tid.clone(),
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(1_420),
        last_input_tokens: Some(1_050),
        last_turn_input_tokens: Some(1_050),
        context_limit_tokens: None,
    });
    let snap_ok = cold.db.load_workspace().unwrap().unwrap();
    let db_th_ok = snap_ok.threads.iter().find(|t| t.id == tid).unwrap();
    let db_cards_ok = snap_ok.timelines[&tid]
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(db_cards_ok, 1, "missing historical card commits atomically once DB recovers");
    assert_eq!(
        db_th_ok.active_context_tokens_est,
        Some(1_420),
        "latest authoritative owner usage must be preserved (never rewound to 403)"
    );
    assert_eq!(db_th_ok.last_input_tokens, Some(1_050));

    // 6. Ordinary session without historical compaction records commits cleanly on InitialSyncComplete
    let plain_tid = cold.ensure_live_session_thread("plain-no-compaction");
    cold.apply_harness_delta(HarnessUiDelta::Connected {
        session_id: qioqio_core::SessionId::from_string("plain-no-compaction"),
        head_seq: 2,
        awaiting_catchup: true,
        compaction_capability: qioqio_daemon::SessionCapability::Supported,
        active_context_tokens_est: Some(333),
        last_input_tokens: Some(222),
        last_turn_input_tokens: Some(222),
        context_limit_tokens: None,
    });
    cold.apply_harness_delta(HarnessUiDelta::TurnComplete {
        thread_id: plain_tid.clone(),
        turn_id: "plain-1".to_owned(),
        tokens_in: 111,
        is_historical: true,
    });
    cold.apply_harness_delta(HarnessUiDelta::InitialSyncComplete {
        thread_id: plain_tid.clone(),
    });
    let plain_db = cold
        .db
        .load_workspace()
        .unwrap()
        .unwrap()
        .threads
        .into_iter()
        .find(|t| t.id == plain_tid)
        .unwrap();
    assert_eq!(plain_db.active_context_tokens_est, Some(333));
    assert_eq!(plain_db.last_input_tokens, Some(222));
}
