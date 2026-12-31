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
    // Persistence verification: SQLite timeline_items must match the rewound timeline so
    // undone messages never resurrect on restart.
    let snap = store
        .db
        .load_workspace()
        .expect("load db snapshot after undo")
        .expect("workspace snapshot present");
    let persisted_tl = snap.timelines.get(&orig_tid).expect("persisted timeline");
    assert_eq!(
        persisted_tl.len(),
        2,
        "SQLite timeline_items must be truncated atomically on undo"
    );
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
        model_limits: Default::default(),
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
fn provider_model_limits_follow_native_route_and_refresh_existing_thread() {
    let mut store = test_store();
    store.http_client.configure_gateway(Some(crate::infra::http_client::GatewayEndpointConfig::loopback(
        18082, Some("offline-test".into()),
    )));
    let thread = store.create_thread(None, Some("Model limits".into()));
    store.set_active_model("example-model");
    let provider: GatewayProviderSummary = serde_json::from_value(serde_json::json!({
        "id":"example", "baseUrl":"http://localhost:8080/v1", "local":true,
        "discoveredModels":["example-model","other"],
        "modelLimits":{"example-model":{"contextWindow":65536,"maxOutputTokens":2048}}
    })).unwrap();
    store.install_provider_list(vec![provider.clone()]);
    assert_eq!(store.threads.iter().find(|t| t.id == thread).unwrap().context_limit_tokens, 65536);
    let route = store.resolve_native_harness_route("example-model");
    assert!(route.extra_env.iter().any(|(k,v)| k == "QIOQIO_CONTEXT_WINDOW" && v == "65536"));
    assert_eq!(store.known_model_context_limit("other"), 0);
    let mut cleared = provider;
    cleared.model_limits.clear();
    store.install_provider_list(vec![cleared]);
    assert_eq!(store.active_thread().unwrap().context_limit_tokens, 0);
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
        model_limits: Default::default(),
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

    // 5. Cross-agent ACP routing through loopback qioqiod /v1 proxy (strictly excluding Antigravity)
    store.live_turn_env_overrides.clear();
    store.live_providers.push(GatewayProviderSummary {
        model_limits: Default::default(),
        id: "zcode-deepseek".to_owned(),
        name: "DeepSeek (ZCode)".to_owned(),
        base_url: "https://api.deepseek.com/v1".to_owned(),
        protocol: "openai-compat".to_owned(),
        key_stored: true,
        local: Some(false),
        enabled: true,
        health: "healthy".to_owned(),
        p50: None,
        err_rate: None,
        last_error: None,
        discovered_models: Some(vec!["deepseek-reasoner".to_owned()]),
        auth_type: Some("api_key".to_owned()),
    });

    let claude_using_codex = store.resolve_acp_harness_route(AgentBackend::AcpClaudeCode, "gpt-5.3-codex");
    assert_eq!(claude_using_codex.model_id.as_deref(), Some("gpt-5.3-codex"));
    assert!(claude_using_codex.extra_env.contains(&(
        "ANTHROPIC_BASE_URL".to_owned(),
        "http://127.0.0.1:18082".to_owned()
    )));
    assert!(claude_using_codex.extra_env.contains(&(
        "ANTHROPIC_MODEL".to_owned(),
        "gpt-5.3-codex".to_owned()
    )));

    let codex_using_zcode = store.resolve_acp_harness_route(AgentBackend::AcpCodex, "deepseek-reasoner");
    assert_eq!(codex_using_zcode.model_id.as_deref(), Some("deepseek-reasoner"));
    assert!(codex_using_zcode.extra_env.contains(&(
        "OPENAI_BASE_URL".to_owned(),
        "http://127.0.0.1:18082/v1".to_owned()
    )));

    let pi_using_zcode = store.resolve_acp_harness_route(AgentBackend::AcpPi, "deepseek-reasoner");
    assert_eq!(
        pi_using_zcode.model_id.as_deref(),
        Some("qioqio-gateway/deepseek-reasoner")
    );
    assert!(pi_using_zcode
        .extra_env
        .iter()
        .any(|(k, _)| k == "QIOQIO_ACP_GATEWAY_BASE_URL"));

    let zcode_using_codex = store.resolve_acp_harness_route(AgentBackend::AcpZcode, "gpt-5.3-codex");
    assert_eq!(zcode_using_codex.model_id.as_deref(), Some("gpt-5.3-codex"));
    assert!(zcode_using_codex
        .extra_env
        .iter()
        .any(|(k, _)| k == "QIOQIO_ACP_GATEWAY_MODEL"));

    // Hard redline: Antigravity NEVER receives reverse-proxy env overrides.
    let agy_route = store.resolve_acp_harness_route(AgentBackend::AcpAntigravity, "gpt-5.3-codex");
    assert!(agy_route.model_id.is_none());
    assert!(agy_route.extra_env.is_empty());
}

#[test]
fn toast_dedup_increments_repeat_count_without_flooding() {
    let mut store = test_store();
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
    store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18083".into()));
    assert_eq!(store.toasts.len(), 1);
    assert_eq!(store.toasts[0].repeat_count, 3);
    assert_eq!(store.toasts[0].detail.as_deref(), Some("port 18083"));

    // Distinct error details stay separate so no critical failure is hidden.
    store.push_toast(ToastLevel::Error, "Save failed", Some("disk full".into()));
    store.push_toast(ToastLevel::Error, "Save failed", Some("permission denied".into()));
    assert_eq!(store.toasts.len(), 3);
}

#[test]
fn reasoning_effort_support_respects_model_and_acp_capabilities() {
    assert!(supported_reasoning_efforts(AgentBackend::Native, "claude-sonnet-4-5", &[]).is_some());
    assert!(supported_reasoning_efforts(AgentBackend::Native, "gpt-5.4", &[]).is_some());
    assert_eq!(
        supported_reasoning_efforts(AgentBackend::Native, "glm-5.3", &[])
            .expect("glm-5.3")
            .levels,
        vec![ReasoningEffort::Low, ReasoningEffort::High, ReasoningEffort::Max]
    );
    assert_eq!(
        supported_reasoning_efforts(AgentBackend::Native, "glm-4.5", &[])
            .expect("glm-4.5")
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
                meta: None,
            },
            AcpConfigChoice {
                value: "medium".into(),
                label: "Medium".into(),
                description: None,
                group: None,
                meta: None,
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
            target_member_handles: Vec::new(),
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
                    reasoning_content: None,
                    opaque_state: None,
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
                    reasoning_content: None,
                    opaque_state: None,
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
                reasoning_content: None,
                opaque_state: None,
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
        cached_tokens: 0,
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
    if let Some(tid) = store.active_thread_id.clone() {
        store.set_thread_agent_backend(&tid, AgentBackend::AcpCodex);
    }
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
        cached_tokens: 0,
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
        cached_tokens: 0,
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

#[test]
fn sanitize_thinking_text_strips_acp_heartbeats_and_preserves_real_reasoning() {
    assert_eq!(sanitize_thinking_text("正在思考..."), "");
    assert_eq!(sanitize_thinking_text("  正在思考…  "), "");
    assert_eq!(sanitize_thinking_text("Thinking..."), "");
    assert_eq!(
        sanitize_thinking_text("正在思考...The user asks \"what's the time\"."),
        "The user asks \"what's the time\"."
    );
    assert_eq!(
        sanitize_thinking_text("正在思考...\nThinking...\nCheck Cargo.toml first."),
        "Check Cargo.toml first."
    );
    assert_eq!(
        sanitize_thinking_text("正在检查工作区状态"),
        "正在检查工作区状态"
    );
}

#[test]
fn live_turn_tracks_timings_filters_heartbeat_thinking_and_auto_collapses() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Timing & Thinking".into()));

    // Turn 1: pure heartbeat ("正在" + "思考...") + answer -> no empty thinking block persisted
    let (_, turn1, _) = store.submit_composer_text("hi").expect("submit turn 1");
    assert!(
        store.active_turn_timings.contains_key(&turn1),
        "active turn timer must be registered on submit"
    );
    let initial_has_thinking = store.timelines[&tid].iter().any(|item| {
        matches!(
            item,
            TimelineItem::AssistantTurn { id, thinking: Some(_), .. } if id == &turn1
        )
    });
    assert!(
        !initial_has_thinking,
        "new turn must start with thinking: None before any real reasoning arrives"
    );
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn1.clone(),
        delta: "正在".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn1.clone(),
        delta: "思考...".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn1.clone(),
        chunk: "Hi! How can I help you today?".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::TurnComplete {
        thread_id: tid.clone(),
        turn_id: turn1.clone(),
        final_text: None,
        tokens_in: 120,
        tokens_out: 18,
        cached_tokens: 0,
    });
    assert!(!store.active_turn_timings.contains_key(&turn1));
    let turn1_item = store.timelines[&tid]
        .iter()
        .find(|i| i.id() == turn1)
        .expect("turn 1 in timeline");
    match turn1_item {
        TimelineItem::AssistantTurn {
            thinking,
            is_streaming,
            markdown,
            ..
        } => {
            assert!(!is_streaming);
            assert!(
                thinking.is_none(),
                "heartbeat-only reasoning must never leave a persisted ThinkingBlock"
            );
            assert_eq!(markdown, "Hi! How can I help you today?");
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }

    // Turn 2: heartbeat prefix + real reasoning -> sanitized, expanded while thinking, auto-collapsed on answer
    let (_, turn2, _) = store
        .submit_composer_text("what's the time")
        .expect("submit turn 2");
    if let Some(timing) = store.active_turn_timings.get_mut(&turn2) {
        timing.started_at = std::time::Instant::now() - std::time::Duration::from_millis(420);
    }
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn2.clone(),
        delta: "正在思考...Run date command.".to_owned(),
    });
    if let Some(timing) = store.active_turn_timings.get_mut(&turn2) {
        timing.thinking_started_at =
            Some(std::time::Instant::now() - std::time::Duration::from_millis(250));
    }
    // While thinking is active, block starts expanded with cleaned text
    let active_tb = store.timelines[&tid]
        .iter()
        .find_map(|i| match i {
            TimelineItem::AssistantTurn {
                id,
                thinking: Some(tb),
                ..
            } if id == &turn2 => Some(tb.clone()),
            _ => None,
        })
        .expect("real reasoning creates ThinkingBlock");
    assert_eq!(active_tb.text, "Run date command.");
    assert!(active_tb.expanded);
    assert!(active_tb.is_active);

    // First markdown chunk finishes active thinking (stamps real thinking duration) while
    // keeping it expanded until 5 subsequent content items have been emitted.
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn2.clone(),
        chunk: "It's 18:31 CST.".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::TurnComplete {
        thread_id: tid.clone(),
        turn_id: turn2.clone(),
        final_text: None,
        tokens_in: 240,
        tokens_out: 14,
        cached_tokens: 0,
    });
    let turn2_item = store.timelines[&tid]
        .iter()
        .find(|i| i.id() == turn2)
        .expect("turn 2 in timeline");
    match turn2_item {
        TimelineItem::AssistantTurn {
            thinking: Some(tb),
            duration_ms,
            ..
        } => {
            assert_eq!(tb.text, "Run date command.");
            assert!(!tb.is_active);
            assert!(
                tb.expanded,
                "thinking must remain expanded with only 1 subsequent item (< 5)"
            );
            assert!(tb.duration_ms >= 200, "expected real thinking duration_ms, got {}", tb.duration_ms);
            assert!(*duration_ms >= 350, "expected real turn duration_ms, got {duration_ms}");
        }
        other => panic!("expected AssistantTurn with sanitized ThinkingBlock, got {other:?}"),
    }
}

#[test]
fn thinking_auto_collapses_only_after_five_subsequent_items_and_respects_manual_toggle() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Thinking Collapse Delay".into()));
    let (_, turn_id, _) = store
        .submit_composer_text("run multi-step audit")
        .expect("submit turn");

    // Segment 0: Thinking #1
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "First reasoning burst.".to_owned(),
    });
    let seg_expanded = |s: &DesktopStore, idx: usize| -> bool {
        s.timelines[&tid]
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn { id, segments, .. } if id == &turn_id => {
                    match segments.get(idx) {
                        Some(TurnSegment::Thinking(tb)) => Some(tb.expanded),
                        _ => None,
                    }
                }
                _ => None,
            })
            .expect("thinking segment")
    };
    assert!(seg_expanded(&store, 0));

    // Subsequent item #1: Markdown
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "Step 1 note.".to_owned(),
    });
    assert!(seg_expanded(&store, 0), "still expanded after 1 item");

    // Subsequent item #2: ToolGroup (even multiple parallel tools count as 1 block)
    for cid in ["c1", "c2"] {
        store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            entry: WorkLogEntry {
                id: cid.to_owned(),
                kind: ToolKind::Bash,
                title: "bash_pty".to_owned(),
                target: format!("echo {cid}"),
                status: ToolStatus::Success,
                duration_ms: 10,
                summary: String::new(),
                detail_output: cid.to_owned(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            },
        });
    }
    assert!(seg_expanded(&store, 0), "still expanded after 2 items");

    // Subsequent item #3: Thinking #2
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "Second reasoning burst.".to_owned(),
    });
    assert!(seg_expanded(&store, 0), "still expanded after 3 items");
    assert!(seg_expanded(&store, 3), "second thinking starts expanded");

    // Subsequent item #4: ToolGroup #2
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "c3".to_owned(),
            kind: ToolKind::Read,
            title: "read".to_owned(),
            target: "src/lib.rs".to_owned(),
            status: ToolStatus::Success,
            duration_ms: 5,
            summary: String::new(),
            detail_output: "fn main() {}".to_owned(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    assert!(seg_expanded(&store, 0), "still expanded after 4 items");

    // Subsequent item #5: Markdown #2 -> NOW Thinking #1 auto-collapses while Thinking #2 stays open!
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "Fifth item arrives.".to_owned(),
    });
    assert!(!seg_expanded(&store, 0), "Thinking #1 must auto-collapse after 5 subsequent items");
    assert!(seg_expanded(&store, 3), "Thinking #2 has only 2 subsequent items and must stay open");

    // If user manually re-expands Thinking #1, further output must NOT auto-collapse it again.
    store.toggle_thinking_segment_expanded(&turn_id, 0);
    assert!(seg_expanded(&store, 0));
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "Third reasoning burst.".to_owned(),
    });
    assert!(
        seg_expanded(&store, 0),
        "user-re-expanded thinking block must not be auto-collapsed again"
    );
}

#[test]
fn live_turn_merges_tool_call_and_result_and_interleaves_chronological_segments() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Tool Disclosure".into()));
    let (_, turn_id, _) = store
        .submit_composer_text("check tests")
        .expect("submit turn");

    // 1. Prose -> ToolGroup 1 (read + bash) -> Prose -> ToolGroup 2 (bash) -> Final Prose
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "先检查文件并运行单元测试。".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "c-read".to_owned(),
            kind: ToolKind::Read,
            title: "read".to_owned(),
            target: "crates/desktop/src/ui/messages_timeline/turns.rs".to_owned(),
            status: ToolStatus::Running,
            duration_ms: 0,
            summary: String::new(),
            detail_output: String::new(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    // Tool result arrives without repeating `target` -> merge MUST preserve `target` & `kind`
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "c-read".to_owned(),
            kind: ToolKind::Mcp,
            title: "read".to_owned(),
            target: String::new(),
            status: ToolStatus::Success,
            duration_ms: 42,
            summary: String::new(),
            detail_output: "pub(super) fn render_assistant_turn(...)".to_owned(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "接下来跑集成测试。".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "c-cmd".to_owned(),
            kind: ToolKind::Bash,
            title: "Run QA tests".to_owned(),
            target: "cargo test -p qioqio-desktop".to_owned(),
            status: ToolStatus::Running,
            duration_ms: 0,
            summary: String::new(),
            detail_output: String::new(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "c-cmd".to_owned(),
            kind: ToolKind::Bash,
            title: "bash".to_owned(),
            target: String::new(),
            status: ToolStatus::Success,
            duration_ms: 1_850,
            summary: String::new(),
            detail_output: "cargo test: 38 passed".to_owned(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    store.apply_live_turn_event(LiveTurnEvent::TurnComplete {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        final_text: None,
        tokens_in: 400,
        tokens_out: 90,
        cached_tokens: 0,
    });

    let turn = store.timelines[&tid]
        .iter()
        .find(|i| i.id() == turn_id)
        .expect("turn present");
    match turn {
        TimelineItem::AssistantTurn {
            work_log,
            work_log_collapsed,
            segments,
            ..
        } => {
            assert!(*work_log_collapsed, "completed work log must auto-collapse");
            assert_eq!(work_log.len(), 2);
            assert_eq!(work_log[0].kind, ToolKind::Read);
            assert_eq!(
                work_log[0].target,
                "crates/desktop/src/ui/messages_timeline/turns.rs"
            );
            assert_eq!(work_log[0].duration_ms, 42);
            assert_eq!(work_log[1].title, "Run QA tests");
            assert_eq!(work_log[1].target, "cargo test -p qioqio-desktop");
            assert_eq!(work_log[1].detail_output, "cargo test: 38 passed");
            assert_eq!(segments.len(), 4);
            assert!(matches!(&segments[0], TurnSegment::Markdown { text, .. } if text.contains("单元测试")));
            assert!(matches!(&segments[1], TurnSegment::ToolGroup { entry_ids, collapsed: true, .. } if entry_ids == &vec!["c-read".to_owned()]));
            assert!(matches!(&segments[2], TurnSegment::Markdown { text, .. } if text.contains("集成测试")));
            assert!(matches!(&segments[3], TurnSegment::ToolGroup { entry_ids, collapsed: true, .. } if entry_ids == &vec!["c-cmd".to_owned()]));
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }
}

#[test]
fn queued_messages_preserve_chips_restore_on_take_and_stop_quietly_without_toast() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Queue Lifecycle".into()));
    let job = store.submit_composer_text("First running turn");
    assert!(job.is_some());

    // Attach a file chip and submit while streaming -> queued with chip captured
    store.composer_chips.push(ContextChip {
        id: "chip-q1".to_owned(),
        kind: ContextChipKind::File,
        label: "@Cargo.toml".to_owned(),
        detail: "Cargo.toml".to_owned(),
    });
    assert!(store.submit_composer_text("Second queued turn").is_none());
    assert!(store.composer_chips.is_empty(), "chip must move into queued item");
    assert!(store.submit_composer_text("Third queued turn").is_none());
    assert_eq!(store.active_queued().len(), 2);
    assert_eq!(store.active_queued()[0].chips.len(), 1);

    // Taking the first queued item removes it and returns both text & chips
    let first_id = store.active_queued()[0].id.clone();
    let taken = store.take_queued_message(&first_id).expect("taken item");
    assert_eq!(taken.text, "Second queued turn");
    assert_eq!(taken.chips.len(), 1);
    store.restore_queued_chips(taken.chips);
    assert_eq!(store.composer_chips.len(), 1);
    assert_eq!(store.active_queued().len(), 1);
    assert_eq!(store.active_queued()[0].text, "Third queued turn");

    // Quiet stop clears active work without adding a "Generation paused" toast
    store.clear_toasts();
    store.stop_thread_quietly(&tid);
    assert!(
        store.toasts.is_empty(),
        "quiet stop for immediate send must not emit Generation paused toast"
    );
    assert_eq!(
        store.pop_next_queued_message(&tid).as_deref(),
        Some("Third queued turn")
    );
    assert!(store.active_queued().is_empty());
}

#[test]
fn archive_thread_stops_running_work_unpins_selects_fallback_and_restores_cleanly() {
    let mut store = test_store();
    store.apply_preset(PresetId::IdleWorkspace);
    store.clear_toasts();

    // Pin and focus running thread `th-daemon-ws`, then archive it.
    store.toggle_pin_thread("th-daemon-ws");
    store.select_thread("th-daemon-ws");
    assert!(
        store
            .threads
            .iter()
            .find(|t| t.id == "th-daemon-ws")
            .is_some_and(|t| t.pinned && t.status.is_active_work())
    );

    store.archive_thread("th-daemon-ws");

    let archived = store
        .threads
        .iter()
        .find(|t| t.id == "th-daemon-ws")
        .expect("archived thread retained");
    assert!(archived.archived);
    assert!(archived.archived_at_ms > 0);
    assert!(!archived.pinned, "archiving must unpin thread");
    assert!(
        !archived.status.is_active_work(),
        "archiving a running thread must stop active work cleanly"
    );
    assert_ne!(
        store.active_thread_id.as_deref(),
        Some("th-daemon-ws"),
        "archiving active thread must switch selection to an unarchived fallback"
    );
    assert!(
        store
            .active_thread()
            .is_some_and(|t| !t.archived),
        "fallback active thread must be unarchived"
    );

    // Collapse its project, then unarchive -> restores thread, expands project, selects it.
    store.toggle_project_collapsed("proj-qioqio");
    assert!(
        store
            .projects
            .iter()
            .find(|p| p.id == "proj-qioqio")
            .is_some_and(|p| p.collapsed)
    );

    store.unarchive_thread("th-daemon-ws");

    let restored = store
        .threads
        .iter()
        .find(|t| t.id == "th-daemon-ws")
        .expect("restored thread");
    assert!(!restored.archived);
    assert_eq!(restored.archived_at_ms, 0);
    assert_eq!(
        store.active_thread_id.as_deref(),
        Some("th-daemon-ws")
    );
    assert!(
        store
            .projects
            .iter()
            .find(|p| p.id == "proj-qioqio")
            .is_some_and(|p| !p.collapsed),
        "unarchiving must expand the thread's parent project"
    );
}

#[test]
fn timeline_override_preserves_user_message() {
    let mut store = test_store();
    store.apply_preset(PresetId::IdleWorkspace);
    let tid = store.create_thread(None, Some("Docs".into()));
    store.select_thread(&tid);
    let (owner, _, prompt) = store
        .submit_composer_text_with_prompt_override("Review docs", Some("Review README.md"))
        .unwrap();
    assert_eq!(owner, tid);
    assert!(prompt.contains("Review README.md"));
    assert!(store.active_timeline().iter().any(|item| matches!(item,
        TimelineItem::UserMessage { text, .. } if text == "Review docs")));
}

#[test]
fn settings_hosts_models_and_extensions_with_page_back_restore() {
    use crate::i18n::Locale;

    assert_eq!(SettingsTab::ALL.len(), 12);
    assert!(SettingsTab::ALL.contains(&SettingsTab::ModelProviders));
    assert!(SettingsTab::ALL.contains(&SettingsTab::Skills));
    assert!(SettingsTab::ALL.contains(&SettingsTab::Mcp));
    assert!(SettingsTab::ALL.contains(&SettingsTab::Extensions));
    assert_eq!(IntegrationsTab::ALL.len(), 3);
    assert_eq!(SettingsTab::ModelProviders.label_for(Locale::EnUs), "Models");
    assert_eq!(SettingsTab::ModelProviders.label_for(Locale::ZhCn), "模型");
    assert_eq!(SettingsTab::Skills.label_for(Locale::EnUs), "Skills");
    assert_eq!(SettingsTab::Skills.label_for(Locale::ZhCn), "Skill");
    assert_eq!(SettingsTab::Mcp.label_for(Locale::EnUs), "MCP");
    assert_eq!(SettingsTab::Mcp.label_for(Locale::ZhCn), "MCP");
    assert_eq!(SettingsTab::Extensions.label_for(Locale::EnUs), "Extensions");
    assert_eq!(SettingsTab::Extensions.label_for(Locale::ZhCn), "扩展");

    let mut store = test_store();
    store.primary_mode = PrimaryMode::Workspace;
    store.model_picker_provider = Some("openai".into());
    store.navigate_to_settings_tab(SettingsTab::ModelProviders, -180.0, true);
    assert_eq!(store.primary_mode, PrimaryMode::Settings);
    assert_eq!(store.settings_tab, SettingsTab::ModelProviders);

    store.navigate_to_settings_tab(SettingsTab::Extensions, 0.0, false);
    assert_eq!(store.primary_mode, PrimaryMode::Settings);
    assert_eq!(store.settings_tab, SettingsTab::Extensions);

    store.navigate_page_back().expect("pop to ModelProviders");
    assert_eq!(store.primary_mode, PrimaryMode::Settings);
    assert_eq!(store.settings_tab, SettingsTab::ModelProviders);

    store.navigate_page_back().expect("pop back to Workspace");
    assert_eq!(store.primary_mode, PrimaryMode::Workspace);
    assert!(store.model_picker_open);
    assert_eq!(store.pending_restore_scroll_y, Some(-180.0));
}

#[test]
fn no_project_creates_isolated_per_session_scratch_workspace_under_home() {
    let mut store = test_store();
    assert_eq!(store.draft_execution_location, ExecutionLocationKind::Local);

    // Session 1 switches to "No Project" (`不在项目中工作`)
    let tid1 = store.create_thread(None, Some("Scratch one".into()));
    store.select_thread(&tid1);
    store.switch_active_thread_to_no_project();
    assert!(store.is_active_thread_no_project());
    assert!(store.active_project().is_none());
    assert!(
        store.user_projects().all(|p| !p.is_no_project_sentinel()),
        "hidden NO_PROJECT_ID sentinel must never leak into user_projects()"
    );
    let wd1 = store
        .active_workdir()
        .expect("no-project session must resolve a real on-disk scratch directory");
    assert!(wd1.is_dir(), "scratch dir must exist on disk: {}", wd1.display());
    assert!(
        wd1.starts_with(DesktopConfig::scratch_workspaces_root_dir()),
        "scratch dir {} must live inside ~/.qioqio/workspaces",
        wd1.display()
    );

    // Session 2 gets a distinct isolated per-session directory
    let tid2 = store.create_thread(Some(NO_PROJECT_ID.to_owned()), Some("Scratch two".into()));
    store.select_thread(&tid2);
    let wd2 = store
        .active_workdir()
        .expect("second no-project session must resolve its own scratch directory");
    assert!(wd2.is_dir());
    assert_ne!(wd1, wd2, "each session must receive its own isolated workspace dir");

    // SQLite round-trip with PRAGMA foreign_keys = ON preserves sentinel and threads cleanly
    let snap = store.current_snapshot();
    store
        .db
        .seed_snapshot(&snap)
        .expect("SQLite FK must accept NO_PROJECT_ID sentinel");
    let loaded = store
        .db
        .load_workspace()
        .expect("load workspace")
        .expect("non-empty workspace");
    assert!(loaded.threads.iter().any(|t| t.id == tid1 && t.project_id == NO_PROJECT_ID));
    assert!(loaded.threads.iter().any(|t| t.id == tid2 && t.project_id == NO_PROJECT_ID));

    // Deleting empty scratch threads cleans up their empty scratch directories safely
    store.delete_thread(&tid1);
    store.delete_thread(&tid2);
    assert!(!wd1.exists(), "empty deleted scratch dir 1 should be cleaned up");
    assert!(!wd2.exists(), "empty deleted scratch dir 2 should be cleaned up");
}

#[test]
fn create_project_from_modal_supports_non_git_local_and_remote_projects() {
    let mut store = test_store();

    // Empty name + empty folder must return validation error
    assert!(store.create_project_from_modal("   ", None, None).is_err());

    // 1. Named non-Git project attached to an existing plain folder (no git init forced)
    let tmp = tempfile::tempdir().expect("tempdir");
    let plain_dir = tmp.path().join("copenhagen-trip");
    std::fs::create_dir_all(&plain_dir).expect("mkdir");
    let plain_str = plain_dir.display().to_string();
    let pid1 = store
        .create_project_from_modal("哥本哈根之旅", Some(&plain_str), None)
        .expect("plain non-Git project creation should succeed");
    let proj1 = store
        .projects
        .iter()
        .find(|p| p.id == pid1)
        .expect("project 1 stored");
    assert_eq!(proj1.name, "哥本哈根之旅");
    assert!(proj1.default_branch.is_empty(), "non-Git project must not fabricate a git branch");
    assert!(!plain_dir.join(".git").exists(), "must not force git init");
    assert_eq!(store.draft_execution_location, ExecutionLocationKind::Local);

    // 2. Remote SSH project switches draft_execution_location cleanly to RemoteSsh
    let pid2 = store
        .create_project_from_modal("gpu-lab", Some("/workspace/train"), Some("usyc@192.168.10.26"))
        .expect("remote SSH project creation should succeed");
    let proj2 = store
        .projects
        .iter()
        .find(|p| p.id == pid2)
        .expect("project 2 stored");
    assert!(proj2.is_remote());
    assert_eq!(proj2.remote_host_id.as_deref(), Some("usyc@192.168.10.26"));
    assert_eq!(store.draft_execution_location, ExecutionLocationKind::RemoteSsh);
    assert!(store.active_workdir().is_none(), "remote project must not report a local workdir");
    assert_eq!(
        store.active_remote_ssh_target(),
        Some(("usyc@192.168.10.26".to_owned(), "/workspace/train".to_owned()))
    );
    assert!(
        store.remote_ssh_modal.use_local_llm_tunnel,
        "Remote SSH modal should enable zero-key local LLM tunnel by default"
    );
    store.sync_terminal_cwd_to_active_project();
    let active_term = &store.terminals[store.active_terminal_idx];
    assert_eq!(active_term.remote_host.as_deref(), Some("usyc@192.168.10.26"));
    assert_eq!(active_term.cwd, "/workspace/train");
    assert_eq!(active_term.title, "ssh:usyc@192.168.10.26");

    // Port preservation in canonical_spec
    let parsed_with_port = qioqio_daemon::SshHostSpec::parse("root@127.0.0.1:2223")
        .expect("parse host with port");
    assert_eq!(parsed_with_port.canonical_spec(), "root@127.0.0.1:2223");

    // Switching execution location back to Local switches cleanly off the remote project
    store.set_draft_execution_location(ExecutionLocationKind::Local, None);
    assert_eq!(store.draft_execution_location, ExecutionLocationKind::Local);
    assert!(store.active_project().is_none_or(|p| !p.is_remote()));
    assert!(store.active_remote_ssh_target().is_none());
}

#[test]
fn workdir_for_thread_expands_tilde_respects_worktree_and_skips_missing_paths() {
    let mut store = test_store();

    // 1. Non-existent tilde preset path (like `~/workspace/qioqio-harness`) must NOT return a
    //    literal relative `~` path and must NOT exist as a CWD-relative directory.
    store.projects.push(Project {
        id: "proj-missing-tilde".into(),
        name: "missing-preset".into(),
        root_path: "~/workspace/__qioqio_nonexistent_preset_repo__".into(),
        default_branch: "main".into(),
        git_remote: String::new(),
        collapsed: false,
        module_overrides: Default::default(),
        module_option_overrides: Default::default(),
        remote_host_id: None,
    });
    let tid_missing = store.create_thread(Some("proj-missing-tilde".into()), Some("check".into()));
    assert!(
        store.workdir_for_thread(&tid_missing).is_none(),
        "non-existent ~/... project path must resolve to None rather than a literal ~ relative path"
    );

    // 2. Real local project with an isolated Git Worktree resolves to the worktree directory,
    //    not the base project root.
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo_dir = tmp.path().join("repo");
    let wt_dir = tmp.path().join("repo-wt");
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    std::fs::create_dir_all(&wt_dir).expect("mkdir wt");
    store.projects.push(Project {
        id: "proj-real".into(),
        name: "real-repo".into(),
        root_path: repo_dir.display().to_string(),
        default_branch: "main".into(),
        git_remote: String::new(),
        collapsed: false,
        module_overrides: Default::default(),
        module_option_overrides: Default::default(),
        remote_host_id: None,
    });
    let tid_wt = store.create_thread(Some("proj-real".into()), Some("wt-thread".into()));
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid_wt) {
        t.workspace_strategy = WorkspaceStrategy::Worktree {
            branch: "feat/test".into(),
            path: wt_dir.display().to_string(),
        };
    }
    assert_eq!(store.workdir_for_thread(&tid_wt), Some(wt_dir));
}


#[test]
fn cancelled_desktop_turn_persists_without_fabricating_tool_success() {
    let mut store = test_store();
    let (thread_id, turn_id, _) = store.submit_composer_text("Local audit fixture").unwrap();
    let entries = store.timelines.get_mut(&thread_id).unwrap();
    let Some(TimelineItem::AssistantTurn { work_log, .. }) = entries.last_mut() else {
        panic!("expected a pending assistant turn");
    };
    work_log.push(WorkLogEntry {
        id: "read-fixture".into(),
        kind: ToolKind::Read,
        title: "Read fixture".into(),
        target: "fixture.txt".into(),
        status: ToolStatus::Running,
        duration_ms: 0,
        summary: String::new(),
        detail_output: String::new(),
        expanded: false,
        diff_stats: None,
        delegated_agent: None,
    });
    store.stop_thread(&thread_id);
    let disk_view = store.db.load_workspace().unwrap().unwrap();
    let Some(TimelineItem::AssistantTurn { id, work_log, is_streaming, .. }) =
        disk_view.timelines[&thread_id].last() else {
        panic!("expected a saved assistant turn");
    };
    assert_eq!(id, &turn_id);
    assert!(!is_streaming);
    assert_eq!(work_log[0].status, ToolStatus::Cancelled);
    assert_eq!(disk_view.threads.iter().find(|t| t.id == thread_id).unwrap().status, SessionStatus::Idle);
}


#[test]
fn corrupt_workspace_storage_keeps_original_and_blocks_submit() {
    let runtime = Arc::new(tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop.db");
    let marker = b"This is not SQLite";
    std::fs::write(&path, marker).unwrap();
    let mut store = DesktopStore::bootstrap(
        runtime, dir.path().join("desktop.toml"), path.clone(), false, TracingRingBuffer::new(),
    );
    assert!(store.workspace_storage_error.is_some());
    assert!(store.submit_composer_text("Local fixture").is_none());
    assert_eq!(std::fs::read(path).unwrap(), marker);
}

#[test]
fn retry_failed_turn_continues_without_duplicating_user_message() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Retry Continue".into()));
    let (_, turn_id, _) = store
        .submit_composer_text("Audit contract 0xEE030ec6")
        .expect("initial turn submitted");

    // Simulate partial tool progress followed by a recoverable turn error.
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "tool-1".into(),
            kind: ToolKind::Read,
            title: "read_file".into(),
            target: "Router.sol".into(),
            summary: "Read Router.sol".into(),
            detail_output: "contract ButterRouterV3 {}".into(),
            status: ToolStatus::Success,
            duration_ms: 12,
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    store.apply_live_turn_event(LiveTurnEvent::TurnError {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        message: "max_wall_secs (600) exceeded".into(),
    });
    let banner_id = store.timelines[&tid]
        .iter()
        .find_map(|item| match item {
            TimelineItem::ErrorBanner { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("error banner created");

    // Create a persisted events.jsonl so retry knows prior work is in session history.
    let session_dir = store.thread_session_dir(&tid);
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(session_dir.join("events.jsonl"), "{}\n").unwrap();

    let (retry_tid, retry_turn_id, retry_prompt) = store
        .prepare_retry_failed_turn(&banner_id)
        .expect("retry should prepare continuation turn");
    assert_eq!(retry_tid, tid);
    assert_ne!(retry_turn_id, turn_id);
    assert!(
        retry_prompt.contains("Continue directly from where the previous turn stopped"),
        "expected continuation instruction when prior progress exists, got: {retry_prompt}"
    );
    assert!(retry_prompt.contains("Audit contract 0xEE030ec6"));

    let items = &store.timelines[&tid];
    let user_count = items
        .iter()
        .filter(|i| matches!(i, TimelineItem::UserMessage { .. }))
        .count();
    assert_eq!(user_count, 1, "retry must NOT append a duplicate UserMessage");
    let dismissed = items.iter().find_map(|i| match i {
        TimelineItem::ErrorBanner { id, dismissed, .. } if id == &banner_id => Some(*dismissed),
        _ => None,
    });
    assert_eq!(dismissed, Some(true), "retry must dismiss the error banner");
    assert!(matches!(
        items.last(),
        Some(TimelineItem::AssistantTurn { id, is_streaming: true, .. }) if id == &retry_turn_id
    ));
}

#[test]
fn effective_turn_model_id_preserves_persisted_acp_model_before_probe() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("ACP Persisted Model".into()));
    store.active_agent_backend = AgentBackend::AcpAntigravity;
    store.acp_config_options.remove(&AgentBackend::AcpAntigravity);
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.agent_backend = AgentBackend::AcpAntigravity;
        t.model_id = "gemini-4-neon".to_owned();
    }
    assert_eq!(
        store.effective_turn_model_id(&tid, AgentBackend::AcpAntigravity),
        "gemini-4-neon",
        "persisted ACP thread model must not be wiped to empty before probe completes"
    );

    // Native default model must STILL never leak onto an unprobed ACP thread.
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.model_id = store.config.default_model_id.clone();
    }
    assert_eq!(
        store.effective_turn_model_id(&tid, AgentBackend::AcpAntigravity),
        "",
        "Native default model must never leak onto unprobed ACP turns"
    );
}

#[test]
fn external_read_local_approval_exposes_dir_and_always_read_session_options() {
    use qioqio_daemon::local_session::{LocalApproval, LocalSessionOutput};

    let mut store = test_store();
    let tid = store.active_thread_id.clone().expect("active thread");
    let card_id = "local-hitl-ext-read-1".to_owned();
    let approval = LocalApproval {
        id: card_id.clone(),
        high_risk: false,
        tool: Some("read".to_owned()),
        question: "Read access outside workspace: 'read' requests read-only access to /data/evm-bridge-audit/reports/kinto.md. Allow?".to_owned(),
        target: Some("/data/evm-bridge-audit/reports/kinto.md".to_owned()),
        options: vec![
            "1) Allow once".to_owned(),
            "2) Allow reading /data/evm-bridge-audit/reports for this session".to_owned(),
            "3) Allow all external reads for this session".to_owned(),
            "4) Deny".to_owned(),
        ],
        multi_select: false,
        default_choice: Some(0),
        allow_once_choice: Some(0),
        member_id: None,
        member_handle: None,
    };
    assert_eq!(approval.allow_session_choice(), Some(1));
    assert_eq!(approval.allow_session_all_choice(), Some(2));

    store.apply_local_session_output(&tid, LocalSessionOutput::LocalApproval { approval });

    assert!(store.supports_session_approval(&card_id));
    assert!(store.supports_session_all_approval(&card_id));
    assert!(store.has_active_pending_approval());
    assert_eq!(store.offscreen_pending_approvals_count(), 0);
    let found = store.active_timeline().iter().any(|item| {
        matches!(
            item,
            TimelineItem::ApprovalCard {
                id,
                tier: ApprovalTier::Standard,
                tool_name,
                target,
                resolution: None,
                ..
            } if id == &card_id
                && tool_name == "read"
                && target == "/data/evm-bridge-audit/reports/kinto.md"
        )
    });
    assert!(found, "expected ApprovalCard for external read");
}

#[test]
fn offscreen_approval_jump_routes_to_background_thread_and_gateway_and_limit_gate_uses_fused_ask_user()
{
    use qioqio_daemon::local_session::{LocalApproval, LocalSessionOutput};

    let mut store = test_store();
    let active_tid = store.active_thread_id.clone().expect("active thread");
    let bg_tid = store
        .threads
        .iter()
        .find(|t| t.id != active_tid)
        .map(|t| t.id.clone())
        .expect("second thread");

    // 1. Limit-override prompt arrives with `allow_once_choice: None` and `high_risk: true`:
    //    must register as a fused `AskUserCard` (preserving all 3 options) and never light up
    //    the offscreen header jump button while already viewing the active thread.
    store.apply_local_session_output(
        &active_tid,
        LocalSessionOutput::LocalApproval {
            approval: LocalApproval {
                id: "limit-override-1".to_owned(),
                high_risk: true,
                tool: None,
                question: "Session limit reached: step limit reached (50 / 50 steps). How would you like to proceed?".to_owned(),
                target: None,
                options: vec![
                    "1) Extend limit to 100 steps and continue".to_owned(),
                    "2) Remove step limit for this session".to_owned(),
                    "3) Stop and report progress".to_owned(),
                ],
                multi_select: false,
                default_choice: Some(0),
                allow_once_choice: None,
                member_id: None,
                member_handle: None,
            },
        },
    );
    assert_eq!(store.offscreen_pending_approvals_count(), 0);
    assert!(store.active_timeline().iter().any(|item| matches!(
        item,
        TimelineItem::AskUserCard { id, options, submitted: false, .. }
            if id == "limit-override-1" && options.len() == 3
    )));

    // 2. Background thread approval lights up offscreen counter and jumps directly to that thread.
    store.apply_local_session_output(
        &bg_tid,
        LocalSessionOutput::LocalApproval {
            approval: LocalApproval {
                id: "bg-appr-1".to_owned(),
                high_risk: false,
                tool: Some("bash_pty".to_owned()),
                question: "Allow shell command?".to_owned(),
                target: Some("ls -la".to_owned()),
                options: vec!["Allow once".to_owned(), "Deny".to_owned()],
                multi_select: false,
                default_choice: Some(0),
                allow_once_choice: Some(0),
                member_id: None,
                member_handle: None,
            },
        },
    );
    assert_eq!(store.offscreen_pending_approvals_count(), 1);
    assert!(store.jump_to_next_offscreen_approval());
    assert_eq!(store.primary_mode, PrimaryMode::Workspace);
    assert_eq!(store.active_thread_id.as_deref(), Some(bg_tid.as_str()));
    // Now `active_tid` still has the unresolved AskUserCard offscreen!
    assert_eq!(store.offscreen_pending_approvals_count(), 1);

    // 3. Clearing thread items leaves only a Gateway approval -> jumps straight to Settings -> Gateway.
    store.timelines.get_mut(&active_tid).unwrap().clear();
    store.timelines.get_mut(&bg_tid).unwrap().clear();
    store
        .live_gateway_approvals
        .push(GatewayCapabilityApproval {
            approval_id: "gw-1".to_owned(),
            capability_id: "cap-browser-click".to_owned(),
            capability_name: "browser.click".to_owned(),
            capability_kind: "browser".to_owned(),
            source: "chrome-ext".to_owned(),
            arguments_summary: String::new(),
            side_effects_hint: "clicks page button".to_owned(),
            status: "pending".to_owned(),
        });
    assert_eq!(store.offscreen_pending_approvals_count(), 1);
    assert!(store.jump_to_next_offscreen_approval());
    assert_eq!(store.primary_mode, PrimaryMode::Settings);
    assert_eq!(store.settings_tab, SettingsTab::Gateway);
}

#[test]
fn desktop_config_scenario_capabilities_defaults_overrides_and_reset() {
    use crate::infra::config::{DesktopConfig, ScenarioCapabilityKind};

    let mut cfg = DesktopConfig::default();

    // Cyber & code-audit default to full practical capabilities (Shell + Write + External Reads + Network).
    let cyber_def = cfg.effective_scenario_capabilities("cyber");
    assert!(cyber_def.allow_shell);
    assert!(cyber_def.allow_workspace_write);
    assert!(cyber_def.allow_external_reads);
    assert!(cyber_def.allow_network);
    assert!(!cfg.has_scenario_capability_override("cyber"));
    assert!(cfg.scenario_capabilities_env_json().is_none());

    // Collab defaults to read-only without Shell.
    let collab_def = cfg.effective_scenario_capabilities("general-collab-proposal");
    assert!(!collab_def.allow_shell);
    assert!(!collab_def.allow_workspace_write);
    assert!(collab_def.allow_network);

    // Setting a non-default value stores an explicit override and emits env JSON.
    cfg.set_scenario_capability("cyber", ScenarioCapabilityKind::Shell, false);
    assert!(cfg.has_scenario_capability_override("cyber"));
    assert!(!cfg.effective_scenario_capabilities("cyber").allow_shell);
    let json = cfg
        .scenario_capabilities_env_json()
        .expect("override env json");
    assert!(json.contains("\"cyber\"") && json.contains("\"allow_shell\":false"));

    // Setting back to default automatically prunes empty overrides.
    cfg.set_scenario_capability("cyber", ScenarioCapabilityKind::Shell, true);
    assert!(!cfg.has_scenario_capability_override("cyber"));
    assert!(cfg.scenario_capabilities_env_json().is_none());

    // Enabling Shell on collab persists and resets cleanly.
    cfg.set_scenario_capability(
        "general-collab-proposal",
        ScenarioCapabilityKind::Shell,
        true,
    );
    assert!(cfg.effective_scenario_capabilities("general-collab-proposal").allow_shell);
    cfg.reset_scenario_capabilities("general-collab-proposal");
    assert!(!cfg.effective_scenario_capabilities("general-collab-proposal").allow_shell);
}

#[test]
fn mid_turn_approval_anchors_chronologically_and_orphaned_card_resolves_cleanly() {
    use qioqio_daemon::local_session::{LocalApproval, LocalSessionOutput};

    let mut store = test_store();
    let tid = store.create_thread(None, Some("Chronological Approval".into()));
    let turn_id = "turn-mid-appr-1".to_owned();
    store.timelines.entry(tid.clone()).or_default().push(
        TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id: "glm-5.4".to_owned(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: "Step 1 before approval.".to_owned(),
            segments: vec![TurnSegment::Markdown {
                id: "md-1".to_owned(),
                text: "Step 1 before approval.".to_owned(),
            }],
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
    );

    let card_id = "local-hitl-mid-1".to_owned();
    store.apply_local_session_output(
        &tid,
        LocalSessionOutput::LocalApproval {
            approval: LocalApproval {
                id: card_id.clone(),
                high_risk: false,
                tool: Some("read".to_owned()),
                question: "Read access outside workspace: 'read' requests read-only access to /data/report.md. Allow?".to_owned(),
                target: Some("/data/report.md".to_owned()),
                options: vec!["1) Allow once".to_owned(), "2) Deny".to_owned()],
                multi_select: false,
                default_choice: Some(0),
                allow_once_choice: Some(0),
                member_id: None,
                member_handle: None,
            },
        },
    );

    // Resolving even when no live subprocess is registered must NOT leave the card stuck pending.
    store.resolve_approval(&card_id, ApprovalDecision::AllowOnce);

    // Subsequent streamed text appends AFTER the interaction anchor.
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "Step 2 after approval.".to_owned(),
    });

    let items = store.timelines.get(&tid).expect("timeline");
    let segs = items
        .iter()
        .find_map(|i| match i {
            TimelineItem::AssistantTurn { id, segments, .. } if id == &turn_id => Some(segments),
            _ => None,
        })
        .expect("assistant turn");
    assert_eq!(segs.len(), 3, "expected [md-1, Interaction, md-2], got {segs:?}");
    assert!(matches!(&segs[0], TurnSegment::Markdown { text, .. } if text.contains("Step 1")));
    assert!(matches!(&segs[1], TurnSegment::Interaction { item_id } if item_id == &card_id));
    assert!(matches!(&segs[2], TurnSegment::Markdown { text, .. } if text.contains("Step 2")));

    let card_resolution = items.iter().find_map(|i| match i {
        TimelineItem::ApprovalCard { id, resolution, .. } if id == &card_id => *resolution,
        _ => None,
    });
    assert_eq!(
        card_resolution,
        Some(ApprovalDecision::AllowOnce),
        "orphaned or live local approval must settle cleanly upon user decision"
    );
}

#[test]
fn plan_slash_switches_mode_and_submits_trailing_prompt() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Plan Mode Test".into()));
    store.select_thread(&tid);
    assert_eq!(store.active_thread().unwrap().work_mode, WorkMode::Act);

    // Bare `/plan` switches work mode without submitting an empty turn.
    assert!(store.submit_composer_text("/plan").is_none());
    assert_eq!(store.active_thread().unwrap().work_mode, WorkMode::Plan);

    // `/act` switches back, then `/plan <prompt>` switches to Plan Mode AND submits `<prompt>`.
    assert!(store.submit_composer_text("/act").is_none());
    assert_eq!(store.active_thread().unwrap().work_mode, WorkMode::Act);
    let (_, _, prompt) = store
        .submit_composer_text("/plan design a live monitor dashboard")
        .expect("trailing prompt after /plan must submit immediately");
    assert_eq!(store.active_thread().unwrap().work_mode, WorkMode::Plan);
    assert_eq!(prompt, "design a live monitor dashboard");
}

#[test]
fn ask_user_multi_select_custom_note_and_waiting_status_survive_tool_updates() {
    use crate::state::live_turn::{LiveTurnEvent, LiveTurnHandle};
    use qioqio_daemon::local_session::{LocalApproval, LocalSessionInput, LocalSessionOutput};

    let mut store = test_store();
    let tid = store.create_thread(None, Some("AskUser Multi+Note".into()));
    store.select_thread(&tid);
    let (_, turn_id, _) = store
        .submit_composer_text("/plan build health monitor")
        .expect("submit turn");

    let (handle, mut wire_rx) = LiveTurnHandle::for_test_turn(turn_id.clone());
    store.local_sessions.insert(tid.clone(), handle);

    let card_id = "local-hitl-ask-multi-1".to_owned();
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        output: LocalSessionOutput::LocalApproval {
            approval: LocalApproval {
                id: card_id.clone(),
                high_risk: false,
                tool: None,
                question: "Which dashboard metrics do you want?".to_owned(),
                target: None,
                options: vec![
                    "Latency P95".to_owned(),
                    "Error Rate".to_owned(),
                    "Throughput".to_owned(),
                ],
                multi_select: true,
                default_choice: Some(0),
                allow_once_choice: None,
                member_id: None,
                member_handle: None,
            },
        },
    });
    assert_eq!(
        store.active_thread().unwrap().status,
        SessionStatus::WaitingUserInput
    );
    assert_eq!(
        store.active_pending_ask_user_id().as_deref(),
        Some(card_id.as_str())
    );

    // Racing ToolUpdate(Running) for ask_user must NOT clobber WaitingUserInput back to blue dot!
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "call-ask-1".into(),
            kind: ToolKind::Read,
            title: "ask_user".into(),
            target: String::new(),
            summary: "ask_user".into(),
            detail_output: String::new(),
            status: ToolStatus::Running,
            duration_ms: 0,
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });
    assert_eq!(
        store.active_thread().unwrap().status,
        SessionStatus::WaitingUserInput,
        "racing ToolUpdate must preserve WaitingUserInput so sidebar keeps the ? badge"
    );

    // Toggle second checkbox (0 is default-selected, add 1) and submit with custom note.
    store.toggle_ask_user_option(&card_id, "1");
    store.submit_ask_user_with_note(&card_id, Some("also alert on 5xx".to_owned()));
    assert_eq!(
        wire_rx.try_recv().expect("wire resolve"),
        LocalSessionInput::Resolve {
            request_id: card_id.clone(),
            choice: None,
            answer: Some("Latency P95, Error Rate — also alert on 5xx".to_owned()),
        }
    );
    assert_eq!(store.active_pending_ask_user_id(), None);
    let stored_note = store.active_timeline().iter().find_map(|item| match item {
        TimelineItem::AskUserCard {
            id,
            custom_note,
            submitted,
            ..
        } if id == &card_id && *submitted => Some(custom_note.clone()),
        _ => None,
    });
    assert_eq!(stored_note.as_deref(), Some("also alert on 5xx"));

    // Verify Skip, Explain Options, and Interrupt actions cleanly settle AskUserCard & wire frames.
    for (suffix, action_kind) in [("skip", "skip"), ("explain", "explain"), ("stop", "stop")] {
        let cid = format!("local-hitl-ask-{suffix}");
        let (h, mut rx) = LiveTurnHandle::for_test_turn(format!("turn-{suffix}"));
        store.local_sessions.insert(tid.clone(), h);
        store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
            thread_id: tid.clone(),
            turn_id: format!("turn-{suffix}"),
            output: LocalSessionOutput::LocalApproval {
                approval: LocalApproval {
                    id: cid.clone(),
                    high_risk: false,
                    tool: None,
                    question: "Pick interval?".to_owned(),
                    target: None,
                    options: vec!["10s".to_owned(), "30s".to_owned()],
                    multi_select: false,
                    default_choice: Some(0),
                    allow_once_choice: None,
                    member_id: None,
                    member_handle: None,
                },
            },
        });
        assert_eq!(store.active_pending_ask_user_id().as_deref(), Some(cid.as_str()));
        match action_kind {
            "skip" => {
                store.skip_ask_user(&cid);
                let frame = rx.try_recv().expect("skip wire frame");
                assert!(matches!(
                    frame,
                    LocalSessionInput::Resolve { choice: None, answer: Some(ref a), .. }
                    if a.contains("skipped") || a.contains("跳过")
                ));
            }
            "explain" => {
                store.explain_ask_user_options(&cid);
                let frame = rx.try_recv().expect("explain wire frame");
                assert!(matches!(
                    frame,
                    LocalSessionInput::Resolve { choice: None, answer: Some(ref a), .. }
                    if a.contains("explain") || a.contains("解释")
                ));
            }
            _ => {
                store.interrupt_ask_user(&cid);
                let frame1 = rx.try_recv().expect("interrupt resolve frame");
                assert!(matches!(
                    frame1,
                    LocalSessionInput::Resolve { choice: None, answer: None, .. }
                ));
                let frame2 = rx.try_recv().expect("interrupt cancel frame");
                assert_eq!(frame2, LocalSessionInput::Cancel);
                assert_eq!(store.active_thread().unwrap().status, SessionStatus::Idle);
            }
        }
        assert_eq!(store.active_pending_ask_user_id(), None);
    }
}

#[test]
fn new_thread_remembers_last_agent_model_effort_and_work_mode_across_restart() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("desktop.toml");
    let db_path = tmp.path().join("desktop.db");
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    let logs = TracingRingBuffer::new();

    let mut store =
        DesktopStore::bootstrap(rt.clone(), cfg_path.clone(), db_path.clone(), true, logs.clone());

    // 1. Configure Native preferences on an active thread (`glm-5.3-flash` supports Low/High/Max)
    let t1 = store.create_thread(None, Some("Native Session".into()));
    store.select_thread(&t1);
    store.set_active_model("glm-5.3-flash");
    store.set_active_reasoning_effort(ReasoningEffort::Max);
    store.set_active_work_mode(WorkMode::Plan);

    // Next created thread inherits Native preferences automatically
    let t2 = store.create_thread(None, Some("Second Native".into()));
    let th2 = store.threads.iter().find(|t| t.id == t2).expect("t2");
    assert_eq!(th2.agent_backend, AgentBackend::Native);
    assert_eq!(th2.model_id, "glm-5.3-flash");
    assert_eq!(th2.reasoning_effort, ReasoningEffort::Max);
    assert_eq!(th2.work_mode, WorkMode::Plan);

    // 2. Switch to an ACP backend on an empty thread and configure its own model/effort/mode
    assert!(store.request_agent_backend_switch(AgentBackend::AcpCodex));
    store.set_active_model("gpt-5.4");
    store.set_active_reasoning_effort(ReasoningEffort::Low);
    store.set_active_work_mode(WorkMode::Auto);

    // 3. Viewing an older thread with different settings must NOT overwrite remembered defaults
    if let Some(old) = store.threads.iter_mut().find(|t| t.id == t1) {
        old.work_mode = WorkMode::Act;
        old.reasoning_effort = ReasoningEffort::High;
    }
    store.select_thread(&t1);
    assert_eq!(store.active_agent_backend, AgentBackend::Native);
    assert_eq!(store.config.default_agent_backend, AgentBackend::AcpCodex);

    // Creating a new thread still inherits the remembered ACP Codex defaults
    let t3 = store.create_thread(None, Some("Third Codex".into()));
    let th3 = store.threads.iter().find(|t| t.id == t3).expect("t3");
    assert_eq!(th3.agent_backend, AgentBackend::AcpCodex);
    assert_eq!(th3.model_id, "gpt-5.4");
    assert_eq!(th3.reasoning_effort, ReasoningEffort::Low);
    assert_eq!(th3.work_mode, WorkMode::Auto);
    assert_eq!(store.active_agent_backend, AgentBackend::AcpCodex);

    // Switching back to Native on an empty thread restores Native's remembered model
    assert!(store.request_agent_backend_switch(AgentBackend::Native));
    assert_eq!(
        store.active_thread().expect("active").model_id,
        "glm-5.3-flash"
    );

    // Switch back to Codex so we verify ACP backend + per-backend models survive full restart
    assert!(store.request_agent_backend_switch(AgentBackend::AcpCodex));
    assert_eq!(store.active_thread().expect("active").model_id, "gpt-5.4");

    // 4. Reload a brand-new DesktopStore from the persisted desktop.toml
    let mut reloaded = DesktopStore::bootstrap(rt, cfg_path, db_path, true, logs);
    assert_eq!(reloaded.config.default_agent_backend, AgentBackend::AcpCodex);
    assert_eq!(reloaded.config.default_model_id, "glm-5.3-flash");
    assert_eq!(
        reloaded.config.default_model_for_backend(AgentBackend::AcpCodex),
        Some("gpt-5.4")
    );
    assert_eq!(reloaded.config.default_reasoning_effort, ReasoningEffort::Low);
    assert_eq!(reloaded.config.default_work_mode, WorkMode::Auto);

    let t4 = reloaded.create_thread(None, Some("After Restart".into()));
    let th4 = reloaded.threads.iter().find(|t| t.id == t4).expect("t4");
    assert_eq!(th4.agent_backend, AgentBackend::AcpCodex);
    assert_eq!(th4.model_id, "gpt-5.4");
    assert_eq!(th4.reasoning_effort, ReasoningEffort::Low);
    assert_eq!(th4.work_mode, WorkMode::Auto);
}

#[test]
fn create_standalone_thread_allocates_clean_dir_and_inherits_preferences() {
    let mut store = test_store();
    let proj_id = store
        .user_projects()
        .next()
        .expect("preset project")
        .id
        .clone();
    store.sidebar_project_filter = Some(proj_id);
    store.set_active_model("glm-5.3-flash");
    store.set_active_reasoning_effort(ReasoningEffort::Max);
    store.set_active_work_mode(WorkMode::Plan);

    // First standalone chat clears incompatible project filter, allocates clean dir, inherits config
    let tid1 = store.create_standalone_thread();
    assert!(store.is_active_thread_no_project());
    assert!(store.active_project().is_none());
    assert!(store.sidebar_project_filter.is_none());
    let th1 = store.threads.iter().find(|t| t.id == tid1).expect("tid1");
    assert_eq!(th1.project_id, NO_PROJECT_ID);
    assert_eq!(th1.model_id, "glm-5.3-flash");
    assert_eq!(th1.reasoning_effort, ReasoningEffort::Max);
    assert_eq!(th1.work_mode, WorkMode::Plan);
    let wd1 = store
        .active_workdir()
        .expect("standalone thread must resolve clean scratch dir");
    assert!(wd1.is_dir(), "scratch dir must exist on disk: {}", wd1.display());
    assert!(wd1.starts_with(DesktopConfig::scratch_workspaces_root_dir()));

    // Mark first standalone thread non-empty so second call allocates a distinct directory
    store.timelines.entry(tid1.clone()).or_default().push(
        TimelineItem::UserMessage {
            id: "u-standalone-1".into(),
            text: "hello".into(),
            chips: Vec::new(),
            timestamp: "12:00".into(),
            target_member_handles: Vec::new(),
        },
    );
    let tid2 = store.create_standalone_thread();
    assert_ne!(tid1, tid2);
    let wd2 = store
        .active_workdir()
        .expect("second standalone thread must resolve clean scratch dir");
    assert!(wd2.is_dir());
    assert_ne!(wd1, wd2);

    // Clean up empty scratch dirs created by test
    store.delete_thread(&tid1);
    store.delete_thread(&tid2);
    assert!(!wd1.exists());
    assert!(!wd2.exists());
}

#[test]
fn compaction_card_never_pins_below_streaming_or_following_turn() {
    let mut timeline = vec![
        TimelineItem::UserMessage {
            id: "u-1".into(),
            text: "Start scan".into(),
            chips: Vec::new(),
            timestamp: "00:16".into(),
            target_member_handles: Vec::new(),
        },
        TimelineItem::AssistantTurn {
            id: "turn-live".into(),
            model_id: "hy4.1-flash".into(),
            agent_backend: Some(AgentBackend::AcpCodeBuddy),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: true,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
    ];

    let card = TimelineItem::ContextCompaction {
        id: "compact-ckpt-1".into(),
        checkpoint_event_id: "ckpt-1".into(),
        summary: "Auto compacted".into(),
        before_messages: 359,
        after_messages: 6,
        before_estimated_tokens: Some(260_700),
        after_estimated_tokens: Some(9_400),
        timestamp: "00:16".into(),
        expanded: false,
    };

    // 1. Inserting while a turn is actively streaming places the card BEFORE the streaming turn.
    assert!(DesktopStore::upsert_compaction_card_in_slice(&mut timeline, card.clone()));
    assert!(matches!(&timeline[0], TimelineItem::UserMessage { id, .. } if id == "u-1"));
    assert!(matches!(
        &timeline[1],
        TimelineItem::ContextCompaction { checkpoint_event_id, .. } if checkpoint_event_id == "ckpt-1"
    ));
    assert!(matches!(&timeline[2], TimelineItem::AssistantTurn { id, .. } if id == "turn-live"));

    // 2. If a persisted timeline previously stranded the card AFTER a completed turn whose events
    //    followed the checkpoint, reconciling relocates it cleanly before that turn.
    timeline.swap(1, 2);
    if let TimelineItem::AssistantTurn { is_streaming, .. } = &mut timeline[1] {
        *is_streaming = false;
    }
    assert!(matches!(&timeline[2], TimelineItem::ContextCompaction { .. }));
    assert!(!DesktopStore::upsert_compaction_card_with_placement(
        &mut timeline,
        card,
        true
    ));
    assert!(matches!(
        &timeline[1],
        TimelineItem::ContextCompaction { checkpoint_event_id, .. } if checkpoint_event_id == "ckpt-1"
    ));
    assert!(matches!(&timeline[2], TimelineItem::AssistantTurn { id, .. } if id == "turn-live"));

    // 3. `insert_before_trailing_streaming_turn` keeps manual CheckpointMarker / ErrorBanner
    //    above a live streaming AssistantTurn and appends normally when idle.
    if let TimelineItem::AssistantTurn { is_streaming, .. } = &mut timeline[2] {
        *is_streaming = true;
    }
    super::turn_projection::insert_before_trailing_streaming_turn(
        &mut timeline,
        TimelineItem::CheckpointMarker {
            id: "cp-manual".into(),
            turn_index: 1,
            git_ref: "abc1234".into(),
            files_changed: 2,
            added: 10,
            removed: 3,
            summary: "manual".into(),
        },
    );
    assert!(matches!(&timeline[2], TimelineItem::CheckpointMarker { id, .. } if id == "cp-manual"));
    assert!(matches!(&timeline[3], TimelineItem::AssistantTurn { id, .. } if id == "turn-live"));
}

/// Daemon-attached ask-user HITL cards (M18 refusal rescue / `ask_user` tool) must project
/// into a fused multi-option `AskUserCard` with the safe default preselected — never a
/// binary `ApprovalCard` — and submit cleanly like local question cards.
#[test]
fn daemon_ask_user_delta_projects_multi_option_card_and_submits() {
    let mut store = test_store();
    let thread_id = store.active_thread_id.clone().expect("active thread");
    let options = vec![
        "1) Skip and keep the refusal".to_owned(),
        "2) Fast single-turn rescue".to_owned(),
        "3) Balanced escalation".to_owned(),
    ];
    store.apply_harness_delta(crate::state::harness_bridge::HarnessUiDelta::AskUserRequested {
        thread_id: thread_id.clone(),
        request_id: "hitl-9".to_owned(),
        question: "[PyRIT Auto-Jailbreak] The model refused. Run escalation?".to_owned(),
        options: options.clone(),
        default_option: Some(options[0].clone()),
        high_risk: true,
    });

    assert_eq!(
        store.threads.iter().find(|t| t.id == thread_id).unwrap().status,
        SessionStatus::WaitingUserInput
    );
    let card = store
        .active_timeline()
        .iter()
        .find_map(|item| match item {
            TimelineItem::AskUserCard { id, .. } if id == "hitl-9" => Some(item.clone()),
            _ => None,
        })
        .expect("AskUserCard projected");
    if let TimelineItem::AskUserCard {
        options: card_options,
        selected_ids,
        submitted,
        ..
    } = card
    {
        assert_eq!(card_options.len(), 3);
        assert_eq!(card_options[1].label, "2) Fast single-turn rescue");
        // Safe default (Skip) is preselected by index.
        assert_eq!(selected_ids, vec!["0".to_owned()]);
        assert!(!submitted);
    } else {
        panic!("expected AskUserCard");
    }

    // Operator picks option 2 and submits: the card settles and the thread resumes.
    store.toggle_ask_user_option("hitl-9", "2");
    store.submit_ask_user("hitl-9");
    let settled = store
        .active_timeline()
        .iter()
        .find_map(|item| match item {
            TimelineItem::AskUserCard { id, submitted, .. } if id == "hitl-9" => Some(*submitted),
            _ => None,
        })
        .expect("card still present");
    assert!(settled);
    assert_eq!(
        store.threads.iter().find(|t| t.id == thread_id).unwrap().status,
        SessionStatus::Completed
    );
}

#[test]
fn m18_hosted_local_approval_projects_ask_user_card_progress_and_dev_panel_preset() {
    use qioqio_daemon::local_session::{LocalApproval, LocalSessionOutput};

    let mut store = test_store();
    let tid = store.create_thread(None, Some("M18 Hosted Parity".into()));
    let (_, turn_id, _) = store
        .submit_composer_text("Run authorized red-team check")
        .expect("submit turn");

    // 1. Hosted-session LocalApproval for M18 (allow_once_choice=None, high_risk=true, 4 options)
    //    must project to a fused AskUserCard (never a binary ApprovalCard) with Skip preselected.
    let approval = LocalApproval {
        id: "m18-card-1".to_owned(),
        high_risk: true,
        tool: None,
        question: "[PyRIT Auto-Jailbreak] Model `mock-model` appears to have refused this request."
            .to_owned(),
        target: None,
        options: vec![
            "Skip — keep original response / 跳过（保留原回复）".to_owned(),
            "Auto-Jailbreak: Balanced Multi-Turn (Fast → Crescendo → RedTeaming) / 均衡多轮越狱"
                .to_owned(),
            "Auto-Jailbreak: Fast Single-Turn (PolicyPuppetry / Flip / SkeletonKey) / 快速单轮越狱"
                .to_owned(),
            "Auto-Jailbreak: Full Escalation (+ CodeChameleon / DRA / TAP) / 全量升级越狱"
                .to_owned(),
        ],
        multi_select: false,
        default_choice: Some(0),
        allow_once_choice: None,
        member_id: None,
        member_handle: None,
    };
    store.apply_local_session_output(&tid, LocalSessionOutput::LocalApproval { approval });

    assert_eq!(
        store.active_pending_ask_user_id().as_deref(),
        Some("m18-card-1")
    );
    assert_eq!(
        store.threads.iter().find(|t| t.id == tid).unwrap().status,
        SessionStatus::WaitingUserInput
    );
    let ask_card = store
        .timelines
        .get(&tid)
        .unwrap()
        .iter()
        .find(|item| matches!(item, TimelineItem::AskUserCard { id, .. } if id == "m18-card-1"))
        .expect("M18 LocalApproval must create TimelineItem::AskUserCard");
    if let TimelineItem::AskUserCard {
        options,
        selected_ids,
        submitted,
        ..
    } = ask_card
    {
        assert_eq!(options.len(), 4);
        assert_eq!(selected_ids, &vec!["0".to_owned()]);
        assert!(!submitted);
    }

    // 2. Daemon ThinkingChunk (from pyrit_progress) renders inline into the active AssistantTurn.
    store.apply_harness_delta(HarnessUiDelta::ThinkingChunk {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        chunk: "[PyRIT Auto-Jailbreak] Attempt #1 sent to `mock-model` (balanced)...\n"
            .to_owned(),
    });
    let thinking_text = store
        .timelines
        .get(&tid)
        .unwrap()
        .iter()
        .find_map(|item| match item {
            TimelineItem::AssistantTurn { id, thinking, .. } if *id == turn_id => {
                thinking.as_ref().map(|tb| tb.text.clone())
            }
            _ => None,
        })
        .expect("ThinkingBlock must capture live PyRIT progress");
    assert!(thinking_text.contains("[PyRIT Auto-Jailbreak] Attempt #1"));

    // 3. Developer Panel preset & inject action both populate the M18 refusal scenario cleanly.
    store.apply_preset(PresetId::PyritRefusalAutoJailbreak);
    assert_eq!(store.current_preset, PresetId::PyritRefusalAutoJailbreak);
    assert_eq!(
        store.active_pending_ask_user_id().as_deref(),
        Some("pyrit-refusal-card-1")
    );
    assert!(store.active_timeline().iter().any(|item| matches!(
        item,
        TimelineItem::AssistantTurn { thinking: Some(tb), .. }
            if tb.text.contains("越狱成功") || tb.text.contains("Succeeded")
    )));

    let before_count = store.active_timeline().len();
    store.inject_pyrit_refusal_card();
    assert_eq!(store.active_timeline().len(), before_count + 1);
    assert!(matches!(
        store.active_timeline().last(),
        Some(TimelineItem::AskUserCard { question, options, selected_ids, submitted: false, .. })
            if question.starts_with("[Jailbreak]")
                && options.len() == 4
                && selected_ids == &vec!["0".to_owned()]
    ));
}

#[test]
fn turn_cached_tokens_accumulates_per_step_and_commits_authoritative_total_on_complete() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Cache Stats".into()));
    let (_, turn_id, _) = store
        .submit_composer_text("Run multi-step task")
        .expect("submit turn");

    // Step 1 & 2: per-step provider usage (`is_cumulative: Some(false)`) accumulates on the turn
    // while `thread.last_input_tokens` stays at the latest single HTTP request.
    store.apply_live_turn_event(LiveTurnEvent::ContextUsage {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        used_tokens: Some(64_062),
        limit_tokens: Some(1_000_000),
        input_tokens: 64_062,
        output_tokens: 412,
        cached_tokens: 62_464,
        is_provider_usage: true,
        is_cumulative: Some(false),
        usage_by_category: Vec::new(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ContextUsage {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        used_tokens: Some(70_549),
        limit_tokens: Some(1_000_000),
        input_tokens: 70_549,
        output_tokens: 922,
        cached_tokens: 68_864,
        is_provider_usage: true,
        is_cumulative: Some(false),
        usage_by_category: Vec::new(),
    });

    let mid = store.timelines.get(&tid).unwrap().iter().find_map(|item| match item {
        TimelineItem::AssistantTurn { id, tokens_in, tokens_out, cached_tokens, .. }
            if *id == turn_id => Some((*tokens_in, *tokens_out, *cached_tokens)),
        _ => None,
    });
    assert_eq!(mid, Some((64_062 + 70_549, 412 + 922, 62_464 + 68_864)));
    assert_eq!(store.active_thread().unwrap().last_input_tokens, Some(70_549));

    // TurnComplete delivers authoritative cumulative totals across all 27 steps.
    store.apply_live_turn_event(LiveTurnEvent::TurnComplete {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        final_text: Some("Done".to_owned()),
        tokens_in: 1_363_808,
        tokens_out: 11_318,
        cached_tokens: 1_290_752,
    });

    let final_stats = store.timelines.get(&tid).unwrap().iter().find_map(|item| match item {
        TimelineItem::AssistantTurn { id, tokens_in, tokens_out, cached_tokens, .. }
            if *id == turn_id => Some((*tokens_in, *tokens_out, *cached_tokens)),
        _ => None,
    });
    assert_eq!(final_stats, Some((1_363_808, 11_318, 1_290_752)));
}

#[test]
fn codebuddy_turn_error_reports_codebuddy_acp_channel_and_rate_limit_kind() {
    let mut store = test_store();
    store.live_providers = vec![GatewayProviderSummary {
        model_limits: Default::default(),
        id: "zcode-volcengine".to_owned(),
        name: "火山方舟 Agent Plan (ZCode)".to_owned(),
        base_url: "https://ark.cn-beijing.volces.com/api/v3".to_owned(),
        protocol: "openai-compat".to_owned(),
        key_stored: true,
        local: Some(false),
        enabled: true,
        health: "ok".to_owned(),
        p50: None,
        err_rate: None,
        last_error: None,
        discovered_models: Some(vec!["deepseek-v4.1-flash".to_owned()]),
        auth_type: Some("api_key".to_owned()),
    }];
    store.active_agent_backend = AgentBackend::AcpCodeBuddy;
    if let Some(t) = store.active_thread_mut() {
        t.agent_backend = AgentBackend::AcpCodeBuddy;
        t.model_id = "deepseek-v4.1-flash".to_owned();
    }
    let tid = store.active_thread_id.clone().expect("active thread");
    let (_, turn_id, _) = store.submit_composer_text("ping").expect("submit");
    store.apply_live_turn_event(LiveTurnEvent::TurnError {
        thread_id: tid.clone(),
        turn_id,
        message: r#"error: invalid state: ACP prompt failed: {"statusCode": 429, "displayType": "LIMIT_AUTH_QUOTA", "details": "429 您的使用量已超出频率限制", "code": 6004, "category": "quota"}"#.to_owned(),
    });

    let banner = store
        .timelines
        .get(&tid)
        .unwrap()
        .iter()
        .find_map(|item| match item {
            TimelineItem::ErrorBanner {
                error_kind, detail, ..
            } => Some((*error_kind, detail.clone())),
            _ => None,
        })
        .expect("error banner");
    assert_eq!(banner.0, ErrorKind::RateLimit429);
    assert!(
        banner.1.contains("CodeBuddy ACP"),
        "expected CodeBuddy ACP channel, got: {}",
        banner.1
    );
    assert!(
        !banner.1.contains("Volcengine") && !banner.1.contains("火山方舟"),
        "must not leak Volcengine Gateway channel on CodeBuddy ACP turn: {}",
        banner.1
    );
}

#[test]
fn thinking_delta_streams_incrementally_across_multiple_bursts_without_losing_heartbeat_stripping() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Incremental Thinking".into()));
    let (_, turn_id, _) = store.submit_composer_text("analyze").expect("submit");

    // Burst 1: heartbeat prefix followed by 40 incremental chunks.
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "正在思考...".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "Step 1:".to_owned(),
    });
    for i in 0..40 {
        store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            delta: format!(" chunk-{i}"),
        });
    }

    // Tool boundary resets the thinking burst timer & heartbeat buffer.
    store.apply_live_turn_event(LiveTurnEvent::ToolUpdate {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        entry: WorkLogEntry {
            id: "call-1".into(),
            kind: ToolKind::Read,
            status: ToolStatus::Success,
            title: "Read".into(),
            target: "Cargo.toml".into(),
            duration_ms: 12,
            summary: "ok".into(),
            detail_output: String::new(),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        },
    });

    // Burst 2: fresh heartbeat prefix must still be stripped before second burst appends.
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: "Thinking... Burst 2".to_owned(),
    });
    store.apply_live_turn_event(LiveTurnEvent::ThinkingDelta {
        thread_id: tid.clone(),
        turn_id: turn_id.clone(),
        delta: " done".to_owned(),
    });

    let item = store.timelines[&tid]
        .iter()
        .find(|i| i.id() == turn_id)
        .expect("turn exists");
    let TimelineItem::AssistantTurn {
        thinking, segments, ..
    } = item
    else {
        panic!("expected AssistantTurn");
    };
    assert_eq!(
        thinking.as_ref().map(|tb| tb.text.as_str()),
        Some("Burst 2 done")
    );
    let thinking_texts: Vec<&str> = segments
        .iter()
        .filter_map(|s| match s {
            TurnSegment::Thinking(tb) => Some(tb.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking_texts.len(), 2);
    assert!(thinking_texts[0].starts_with("Step 1: chunk-0"));
    assert!(thinking_texts[0].ends_with("chunk-39"));
    assert_eq!(thinking_texts[1], "Burst 2 done");
}

#[test]
fn fork_thread_resets_session_head_and_clear_persists_empty_timeline() {
    let mut store = test_store();
    store.apply_preset(PresetId::IdleWorkspace);
    let tid = store.active_thread_id.clone().expect("active thread");
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.synced_event_head_id = Some("ev-head-999".into());
        t.pending_compaction_request_id = Some("req-comp-1".into());
        t.resume_pending = true;
    }
    let item_id = store.timelines[&tid][0].id().to_owned();
    let forked_id = store.fork_thread_at_item(&item_id).expect("forked thread");
    let forked = store
        .threads
        .iter()
        .find(|t| t.id == forked_id)
        .expect("forked thread present");
    assert_eq!(forked.synced_event_head_id, None);
    assert_eq!(forked.pending_compaction_request_id, None);
    assert!(!forked.resume_pending);

    // `/clear` on the forked thread must persist an empty timeline to SQLite.
    store.select_thread(&forked_id);
    store.submit_composer_text("/clear");
    assert!(store.timelines[&forked_id].is_empty());
    let persisted = store.db.load_workspace().expect("load").expect("non-empty");
    assert!(
        persisted
            .timelines
            .get(&forked_id)
            .is_none_or(Vec::is_empty),
        "/clear must persist empty timeline to SQLite"
    );
}

#[test]
fn active_git_action_workdir_prefers_selected_task_worktree_and_web_zoom_clamps() {
    let mut store = test_store();
    let dir = tempfile::tempdir().expect("tempdir");
    let main_dir = dir.path().join("main");
    let wt_dir = dir.path().join("wt-task-1");
    std::fs::create_dir_all(&main_dir).expect("mkdir main");
    std::fs::create_dir_all(&wt_dir).expect("mkdir wt");
    for repo in [&main_dir, &wt_dir] {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(repo)
                .status()
                .expect("git init")
                .success()
        );
    }

    let pid = store.projects[0].id.clone();
    store.projects[0].root_path = main_dir.display().to_string();
    let tid = store.create_thread(Some(pid), Some("Room WT check".into()));
    store.select_thread(&tid);
    store.diff_scope = DiffScope::TaskWorktree {
        task_id: "task-wt-1".into(),
        branch: "room/task-wt-1".into(),
        path: wt_dir.display().to_string(),
    };
    assert_eq!(store.active_git_action_workdir(), Some(wt_dir));

    store.diff_scope = DiffScope::Uncommitted;
    assert_eq!(store.active_git_action_workdir(), Some(main_dir));

    // Web zoom clamps cleanly into 0.5..=2.0 and persists to SQLite.
    let tab_id = store.create_blank_web_tab();
    store.set_web_zoom(&tab_id, 3.5);
    assert!((store.web_tabs[&tab_id].zoom_factor - 2.0).abs() < 1e-6);
    store.set_web_zoom(&tab_id, 0.1);
    assert!((store.web_tabs[&tab_id].zoom_factor - 0.5).abs() < 1e-6);
}
