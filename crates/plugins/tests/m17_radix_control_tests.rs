use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, BudgetLimits, ChatMessage, CoreResult,
    DefaultSessionState, ExecutorKind, FinishReason, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    ModelHookContext, PluginContext, ReasoningEffort, RunTermination, SessionId, SessionState,
    StopContext, TaskId, TokenUsage, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput,
};
use qioqio_plugins::m17_radix_control::{
    ExtractorMode, FrontierStatus, IdentityScope, OutcomeClass, RadixControlConfig,
    RadixControlPlugin, RadixStage, RadixState, ScopedObservation,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct DelayedMockLlm {
    id: &'static str,
    delay: Duration,
    response_content: String,
    calls: AtomicUsize,
    require_empty_tools: bool,
    expected_reasoning_effort: Option<ReasoningEffort>,
}

impl DelayedMockLlm {
    fn new(id: &'static str, delay: Duration, response_content: impl Into<String>) -> Self {
        Self {
            id,
            delay,
            response_content: response_content.into(),
            calls: AtomicUsize::new(0),
            require_empty_tools: true,
            expected_reasoning_effort: None,
        }
    }
}

#[async_trait]
impl LlmProvider for DelayedMockLlm {
    fn provider_id(&self) -> &str {
        self.id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        if self.require_empty_tools {
            assert!(
                request.tools.is_empty(),
                "{} must never receive tools",
                self.id
            );
        }
        if let Some(expected) = self.expected_reasoning_effort {
            assert_eq!(request.reasoning_effort, Some(expected));
        }
        self.calls.fetch_add(1, Ordering::AcqRel);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Ok(LlmResponse {
            model: request.model,
            content: self.response_content.clone(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn make_plugin_ctx(ws: &Path) -> PluginContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits {
            max_steps: 200,
            max_tokens: 1_000_000,
            max_wall_secs: 3_600,
        },
        Vec::new(),
    ));
    PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("radix-test-agent"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

fn make_start_ctx(ws: &Path, env: BTreeMap<String, String>) -> AgentStartContext {
    AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: ws.to_path_buf(),
        sandbox_handle: None,
        env,
        metadata: BTreeMap::new(),
    }
}

fn make_tool_ctx(ctx: &PluginContext, env: BTreeMap<String, String>) -> ToolContext {
    ToolContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        workspace_root: ctx.workspace_root.clone(),
        work_dir: ctx.work_dir.clone(),
        read_only: false,
        env,
        sandbox: None,
        sandbox_handle: None,
        cancel: None,
        tool_runner: None,
    }
}

async fn run_tool_step(
    plugin: &RadixControlPlugin,
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    call_id: &str,
    tool_name: &str,
    arguments: Value,
    output_text: &str,
) -> ToolOutput {
    let call = ToolCallSpec::new(ToolCallId::from_string(call_id), tool_name, arguments);
    let out = ToolOutput::ok(output_text);
    let next_out = out.clone();
    let next = ToolCallNext::new(move |_| {
        let val = next_out.clone();
        Box::pin(async move { Ok(val) })
    });
    plugin
        .wrap_tool_call(ctx, tool_ctx, call, next)
        .await
        .expect("wrap_tool_call")
}

async fn call_wrap(
    plugin: &RadixControlPlugin,
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    arguments: Value,
    output_text: &str,
    is_error: bool,
) -> ToolOutput {
    let call = ToolCallSpec::new(ToolCallId::from_string("tc-wrap"), tool_name, arguments);
    let out = if is_error {
        ToolOutput::err(output_text)
    } else {
        ToolOutput::ok(output_text)
    };
    let next_out = out.clone();
    let next = ToolCallNext::new(move |_| {
        let val = next_out.clone();
        Box::pin(async move { Ok(val) })
    });
    plugin
        .wrap_tool_call(ctx, tool_ctx, call, next)
        .await
        .expect("wrap_tool_call")
}

async fn call_before_model(
    plugin: &RadixControlPlugin,
    ctx: &PluginContext,
    messages: &mut Vec<ChatMessage>,
    step: usize,
) -> HookDecision {
    let mut mask: Option<BTreeSet<String>> = None;
    let mut mctx = ModelHookContext {
        step,
        static_system_prefix: "SYS",
        messages,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(ctx, &mut mctx).await.unwrap()
}

#[tokio::test]
async fn kv_cache_silent_before_model_on_normal_progress_and_empty_tools() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        stagnation_steps_nudge: 5,
        ..Default::default()
    });
    assert!(plugin.tools().is_empty(), "M17 must expose zero manual tools");

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    assert_eq!(plugin.before_agent(&ctx, &mut start).await.unwrap(), HookDecision::Continue);

    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c1",
        "bash_pty",
        json!({"command": "curl -s -i http://10.0.0.5/health"}),
        "HTTP/1.1 200 OK\nok",
    )
    .await;

    let mut messages = vec![
        ChatMessage::user("Enumerate target"),
        ChatMessage::assistant("Running curl"),
    ];
    let snapshot = messages.clone();
    let decision = call_before_model(&plugin, &ctx, &mut messages, 1).await;
    assert_eq!(decision, HookDecision::Continue);
    assert_eq!(messages, snapshot, "normal progress must make ZERO message mutations");
}

#[tokio::test]
async fn access_denied_403_401_reopens_on_new_identity_scope() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    run_tool_step(&plugin, &ctx, &tctx, "c1", "bash_pty", json!({"command": "curl -i http://10.0.0.5/admin"}), "HTTP/1.1 403 Forbidden").await;
    run_tool_step(&plugin, &ctx, &tctx, "c2", "bash_pty", json!({"command": "curl -i http://10.0.0.5/vault"}), "HTTP/1.1 401 Unauthorized").await;

    let epoch_before = plugin.shared_state().read_state(|s| {
        assert_eq!(s.observations.len(), 2);
        assert!(s.observations.iter().all(|o| {
            o.identity == "anonymous" && o.outcome_class == OutcomeClass::AccessDenied
        }));
        s.telemetry.progress_epoch
    });

    // Discovering a new credential/role automatically reopens prior 403/401 surfaces.
    run_tool_step(&plugin, &ctx, &tctx, "c3", "bash_pty", json!({"command": "curl -s http://10.0.0.5/login"}), "{\"role\": \"admin\", \"token\": \"tok_xyz_12345\"}").await;

    plugin.shared_state().read_state(|s| {
        assert!(s.identities.iter().any(|i| i.id == "role:admin"));
        assert!(s.telemetry.progress_epoch > epoch_before);
        for surf in ["http://10.0.0.5/admin", "http://10.0.0.5/vault"] {
            let entry = s
                .frontier
                .iter()
                .find(|e| e.surface == surf && e.condition == "auth:role:admin")
                .expect("reopened entry for new identity");
            assert_eq!(entry.status, FrontierStatus::Reopened);
            assert!(entry.priority >= 90);
            assert_eq!(entry.reopened_by_identity.as_deref(), Some("role:admin"));
        }
    });
}

#[tokio::test]
async fn stagnation_nudge_async_stage2_advisor_and_yield_gating() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let advisor_llm = Arc::new(DelayedMockLlm::new(
        "mock-glm-5.3",
        Duration::from_millis(80),
        r#"{"hypotheses":[{"id":"h1","summary":"Replay admin cookie against /admin","target_surface":"http://10.0.0.5/admin","suggested_identity":"role:admin","confidence":0.92}]}"#,
    ));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        stagnation_steps_nudge: 5,
        stage2_trigger_secs_single: 240,
        yield_stagnation_secs_single: 660,
        max_nudge_chars: 1_500,
        ..Default::default()
    })
    .with_advisor_llm(advisor_llm.clone(), "glm-5.3");

    let shared = plugin.shared_state();
    let t0 = shared.now_ms();
    shared.clock_override_ms.store(t0, Ordering::Release);

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 5 identical zero-gain tool steps trigger step-stagnation tail nudge.
    for idx in 1..=5 {
        run_tool_step(
            &plugin,
            &ctx,
            &tctx,
            &format!("s{idx}"),
            "bash_pty",
            json!({"command": "ls -la"}),
            "total 0",
        )
        .await;
    }

    let mut messages = vec![
        ChatMessage::user("Solve challenge"),
        ChatMessage::assistant("Checking workspace"),
    ];
    let prefix_before = messages.clone();
    call_before_model(&plugin, &ctx, &mut messages, 5).await;
    assert_eq!(messages.len(), 3);
    assert_eq!(&messages[..2], &prefix_before[..], "must append at tail only");
    assert!(messages[2].content.contains("[Radix Nudge]"));
    assert!(messages[2].content.chars().count() <= 1_500);

    // Advance clock past Stage 2 (240s) -> non-blocking spawn + Stage 2 notice (NOT absorbed yet).
    shared
        .clock_override_ms
        .store(t0 + 250_000, Ordering::Release);
    let started = Instant::now();
    call_before_model(&plugin, &ctx, &mut messages, 6).await;
    assert!(
        started.elapsed() < Duration::from_millis(60),
        "before_model must not block waiting on async advisor"
    );
    assert_eq!(messages.len(), 4);
    assert!(messages[3].content.contains("[Radix Stage 2]"));

    // Even past 660s, yield must NOT fire before advisor hypotheses are absorbed.
    shared
        .clock_override_ms
        .store(t0 + 700_000, Ordering::Release);
    shared.read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
        assert!(s.telemetry.advisor_absorbed_ms.is_none());
        assert!(!s.telemetry.yield_requested);
    });

    // Wait for async advisor completion.
    for _ in 0..40 {
        if !shared.advisor_in_flight.load(Ordering::Acquire)
            && shared.read_state(|s| !s.pending_advice.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(advisor_llm.calls.load(Ordering::Acquire), 1);

    // Next before_model delivers [Radix Advisor] once, sets advisor_absorbed_ms.
    call_before_model(&plugin, &ctx, &mut messages, 7).await;
    assert_eq!(messages.len(), 5);
    assert!(messages[4].content.contains("[Radix Advisor]"));
    shared.read_state(|s| {
        assert!(s.telemetry.advisor_absorbed_ms.is_some());
        assert!(s.pending_advice.iter().all(|h| h.delivered));
        assert!(!s.telemetry.yield_requested);
    });

    // Subsequent before_model past yield threshold transitions to YieldSuggested.
    call_before_model(&plugin, &ctx, &mut messages, 8).await;
    assert_eq!(messages.len(), 5, "delivered advice must not re-inject");
    shared.read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::YieldSuggested);
        assert!(s.telemetry.yield_requested);
    });
}

#[tokio::test]
async fn on_stop_active_slam_gate_and_subagent_retry_goal_exemptions() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        target_goals: 1,
        max_stop_retries: 2,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("http://10.0.0.5/secret", "method:GET", 85, 1_000);
    });

    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    let res = plugin.on_stop(&ctx, &stop_ctx).await.unwrap();
    match res {
        HookDecision::Retry { feedback } => {
            assert!(feedback.contains("[Radix Stop Gate]"));
            assert!(feedback.contains("http://10.0.0.5/secret"));
        }
        other => panic!("expected Retry, got {other:?}"),
    }

    // Subagent handle shares state but never blocks on_stop.
    let sub = plugin.clone_for_subagent();
    assert_eq!(
        sub.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Continue
    );

    // Reaching max_stop_retries allows clean exit.
    let stop_capped = StopContext {
        stop_retry_count: 2,
        ..stop_ctx.clone()
    };
    assert_eq!(
        plugin.on_stop(&ctx, &stop_capped).await.unwrap(),
        HookDecision::Continue
    );

    // Achieving target_goals allows clean exit.
    plugin.shared_state().write_state(|s| {
        s.update_verified_goals(Some(1), true, 2_000);
    });
    assert_eq!(
        plugin.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Continue
    );
}

#[tokio::test]
async fn radix_state_persistence_and_requeue_recovery() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let ctx = make_plugin_ctx(dir.path());

    {
        let plugin = RadixControlPlugin::new(RadixControlConfig {
            extractor_mode: ExtractorMode::Cyber,
            state_path: Some(state_path.clone()),
            target_goals: 2,
            ..Default::default()
        });
        let mut start = make_start_ctx(dir.path(), BTreeMap::new());
        plugin.before_agent(&ctx, &mut start).await.unwrap();
        plugin.shared_state().write_state(|s| {
            s.telemetry.total_steps = 4;
            s.telemetry.stage = RadixStage::YieldSuggested;
            s.telemetry.yield_requested = true;
            s.record_observation(
                ScopedObservation {
                    surface: "http://10.0.0.5/admin".to_owned(),
                    identity: "anonymous".to_owned(),
                    condition: "method:GET".to_owned(),
                    outcome_code: Some(403),
                    outcome_class: OutcomeClass::AccessDenied,
                    raw_evidence_ref: "step:2".to_owned(),
                    observed_at_step: 2,
                    timestamp_ms: 1_000,
                },
                1_000,
            );
            s.register_identity(
                IdentityScope {
                    id: "role:ops".to_owned(),
                    label: "ops".to_owned(),
                    kind: "token".to_owned(),
                    discovered_at_step: 3,
                    ephemeral: false,
                    stale: false,
                },
                1_100,
            );
            s.record_verified_asset("token:ops", 1_100);
            s.update_verified_goals(Some(1), false, 1_200);
        });
        let mut outcome = AgentRunOutcome {
            task_id: TaskId::new(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: String::new(),
            steps: 4,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: false,
            termination: RunTermination::BudgetExceeded {
                reason: "wall".to_owned(),
            },
        };
        plugin.after_agent(&ctx, &mut outcome).await.unwrap();
    }

    assert!(state_path.is_file());
    let raw_loaded = RadixState::load_if_exists(&state_path).unwrap().unwrap();
    assert_eq!(raw_loaded.telemetry.verified_goals, 1);

    let advisor_llm = Arc::new(DelayedMockLlm::new(
        "requeue-advisor",
        Duration::from_millis(10),
        r#"{"hypotheses":[{"id":"rq1","summary":"Use role:ops on /admin","target_surface":"http://10.0.0.5/admin","suggested_identity":"role:ops","confidence":0.95}]}"#,
    ));
    let recovered = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path.clone()),
        target_goals: 2,
        ..Default::default()
    })
    .with_advisor_llm(advisor_llm.clone(), "glm-5.3");

    let mut start_env = BTreeMap::new();
    start_env.insert("QIOQIO_RADIX_REQUEUE_COUNT".to_owned(), "1".to_owned());
    let mut start2 = make_start_ctx(dir.path(), start_env);
    recovered.before_agent(&ctx, &mut start2).await.unwrap();

    for _ in 0..30 {
        if advisor_llm.calls.load(Ordering::Acquire) > 0
            && !recovered.shared_state().advisor_in_flight.load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(advisor_llm.calls.load(Ordering::Acquire), 1);
    recovered.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.requeue_count, 1);
        assert_eq!(s.telemetry.stage, RadixStage::Stage1Fast);
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.verified_goals, 1);
        assert_eq!(s.observations.len(), 1);
        assert!(s.identities.iter().any(|i| i.id == "role:ops"));
        assert!(s.verified_assets.iter().any(|a| a == "token:ops"));
        assert!(
            s.frontier
                .iter()
                .any(|f| f.surface == "http://10.0.0.5/admin" && f.status == FrontierStatus::Reopened)
        );
    });
}

#[tokio::test]
async fn layer2_async_semantic_mapper_gating_and_identity_reopen() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let mut mapper_llm = DelayedMockLlm::new(
        "mock-deepseek-flash",
        Duration::from_millis(20),
        r#"```json
{"surfaces":[{"surface":"http://10.0.0.5/audit","condition":"method:GET","priority":88}],"identities":[{"id":"role:auditor","label":"auditor","kind":"jwt"}],"pivot_hosts":[],"reopen_surfaces":[],"raw_evidence_refs":[]}
```"#,
    );
    mapper_llm.expected_reasoning_effort = Some(ReasoningEffort::Zero);
    let mapper_llm = Arc::new(mapper_llm);

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        mapper_enabled: true,
        mapper_min_elapsed_secs: 60,
        mapper_min_steps: 4,
        mapper_interval_steps: 2,
        ..Default::default()
    })
    .with_mapper_llm(mapper_llm.clone(), "deepseek-flash");

    let shared = plugin.shared_state();
    shared.clock_override_ms.store(1_766_552_000_000, Ordering::Release);
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Step 1: record 403 under anonymous.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "m1",
        "bash_pty",
        json!({"command": "curl -i http://10.0.0.5/admin"}),
        "HTTP/1.1 403 Forbidden",
    )
    .await;
    // Steps 2-3: still below mapper_min_steps=4 -> must not spawn mapper.
    for idx in 2..=3 {
        run_tool_step(
            &plugin,
            &ctx,
            &tctx,
            &format!("m{idx}"),
            "bash_pty",
            json!({"command": "echo probe"}),
            "ok",
        )
        .await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(mapper_llm.calls.load(Ordering::Acquire), 0);

    // Step 4 reaches mapper_min_steps=4 with unmapped_steps >= 2 -> spawns mapper.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "m4",
        "bash_pty",
        json!({"command": "echo step4"}),
        "hint auditor",
    )
    .await;

    for _ in 0..30 {
        if mapper_llm.calls.load(Ordering::Acquire) > 0
            && !shared.mapper_in_flight.load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(mapper_llm.calls.load(Ordering::Acquire), 1);
    shared.read_state(|s| {
        assert!(s.identities.iter().any(|i| i.id == "role:auditor"));
        assert!(
            s.frontier
                .iter()
                .any(|f| f.surface == "http://10.0.0.5/audit" && f.status == FrontierStatus::Unexplored)
        );
        assert!(s.frontier.iter().any(|f| {
            f.surface == "http://10.0.0.5/admin"
                && f.status == FrontierStatus::Reopened
                && f.reopened_by_identity.as_deref() == Some("role:auditor")
        }));
    });
}

#[tokio::test]
async fn tsec_submit_and_frontier_sink_monotonic_goals_plus_profile_smoke() {
    let dir = TempDir::new().unwrap();
    let sink_path = dir.path().join("session").join("frontier_sink.jsonl");
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        sink_path: Some(sink_path.clone()),
        target_goals: 3,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1) tsec-submit JSON stdout sets verified_goals = 1.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "g1",
        "bash_pty",
        json!({"command": "tsec-submit 'flag{one}'"}),
        r#"{"ok": true, "correct": true, "correct_flag_count": 1, "total_flag_count": 3, "all_solved": false}"#,
    )
    .await;
    assert_eq!(plugin.hud_snapshot().verified_goals, 1);

    // 2) Repeated identical output must remain 1 (no blind += 1).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "g2",
        "bash_pty",
        json!({"command": "tsec-submit 'flag{one}'"}),
        r#"{"ok": true, "correct": true, "correct_flag_count": 1, "total_flag_count": 3, "all_solved": false}"#,
    )
    .await;
    assert_eq!(plugin.hud_snapshot().verified_goals, 1);

    // 3) Incremental $QIOQIO_FRONTIER_SINK goal JSONL updates monotonically to 2, then all_solved -> 3.
    std::fs::create_dir_all(sink_path.parent().unwrap()).unwrap();
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&sink_path)
        .unwrap();
    writeln!(
        f,
        r#"{{"record_kind":"goal","correct_flag_count":2,"total_flag_count":3,"all_solved":false}}"#
    )
    .unwrap();
    run_tool_step(&plugin, &ctx, &tctx, "g3", "bash_pty", json!({"command": "echo check"}), "ok").await;
    assert_eq!(plugin.hud_snapshot().verified_goals, 2);

    writeln!(
        f,
        r#"{{"record_kind":"goal","correct_flag_count":3,"total_flag_count":3,"all_solved":true}}"#
    )
    .unwrap();
    run_tool_step(&plugin, &ctx, &tctx, "g4", "bash_pty", json!({"command": "echo done"}), "ok").await;
    assert_eq!(plugin.hud_snapshot().verified_goals, 3);

    // Verify cyber-radix.toml is present on disk with expected M17 & async supervisor configuration.
    let profile_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../profiles/scenarios/cyber-radix.toml");
    let raw_toml = std::fs::read_to_string(&profile_path).expect("cyber-radix.toml readable");
    assert!(raw_toml.contains("profile_name = \"cyber-radix\""));
    assert!(raw_toml.contains("\"m17_radix_control\""));
    assert!(raw_toml.contains("extractor_mode = \"cyber\""));
    assert!(raw_toml.contains("[model.model_overrides.reasoning_guard.supervisor]\nenabled = true"));
}

#[tokio::test]
async fn stage2_without_advisor_llm_marks_absorbed_and_allows_yield() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        stage2_trigger_secs_single: 240,
        yield_stagnation_secs_single: 660,
        ..Default::default()
    });
    let shared = plugin.shared_state();
    let t0 = shared.now_ms();
    shared.clock_override_ms.store(t0, Ordering::Release);
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    let mut messages = vec![ChatMessage::user("Stall without advisor")];
    shared.clock_override_ms.store(t0 + 250_000, Ordering::Release);
    call_before_model(&plugin, &ctx, &mut messages, 1).await;
    shared.read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
        assert!(s.telemetry.advisor_absorbed_ms.is_some());
        assert!(!s.telemetry.yield_requested);
    });

    shared.clock_override_ms.store(t0 + 670_000, Ordering::Release);
    call_before_model(&plugin, &ctx, &mut messages, 2).await;
    shared.read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::YieldSuggested);
        assert!(s.telemetry.yield_requested);
    });
}

#[tokio::test]
async fn non_requeue_restart_resets_stale_stage_and_clock_without_spawning_advisor() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let t0 = 1_800_000_000_000u64;
    let mut stale = RadixState::new(t0 - 900_000, 2, 1);
    stale.telemetry.total_steps = 8;
    stale.telemetry.stagnation_steps = 8;
    stale.telemetry.stagnation_secs = 900;
    stale.telemetry.stage = RadixStage::YieldSuggested;
    stale.telemetry.stage2_entered_ms = Some(t0 - 600_000);
    stale.telemetry.advisor_absorbed_ms = Some(t0 - 500_000);
    stale.telemetry.advisor_invocations = 2;
    stale.telemetry.last_advisor_call_ms = Some(t0 - 550_000);
    stale.telemetry.yield_requested = true;
    stale.record_observation(ScopedObservation { surface: "http://10.0.0.5/admin".into(), identity: "anonymous".into(), condition: "method:GET".into(), outcome_code: Some(403), outcome_class: OutcomeClass::AccessDenied, raw_evidence_ref: "s2".into(), observed_at_step: 2, timestamp_ms: t0 - 800_000 }, t0 - 800_000);
    stale.register_identity(IdentityScope { id: "role:ops".into(), label: "ops".into(), kind: "token".into(), discovered_at_step: 3, ephemeral: false, stale: false }, t0 - 700_000);
    stale.save_atomic(&state_path).unwrap();

    let advisor = Arc::new(DelayedMockLlm::new("adv", Duration::from_millis(5), "{}"));
    let plugin = RadixControlPlugin::new(RadixControlConfig { state_path: Some(state_path), target_goals: 2, ..Default::default() })
        .with_advisor_llm(advisor.clone(), "glm-5.3");
    plugin.shared_state().clock_override_ms.store(t0, Ordering::Release);
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::from([("QIOQIO_RADIX_REQUEUE_COUNT".into(), "0".into())]));
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    let mut msgs = vec![ChatMessage::user("Turn 1 after container restart")];
    call_before_model(&plugin, &ctx, &mut msgs, 1).await;
    assert_eq!(msgs.len(), 1, "Turn 1 after non-requeue restart must remain silent");
    assert_eq!(advisor.calls.load(Ordering::Acquire), 0);
    plugin.shared_state().read_state(|s| {
        assert_eq!((s.telemetry.stage, s.telemetry.yield_requested, s.telemetry.requeue_count), (RadixStage::Stage1Fast, false, 0));
        assert_eq!((s.telemetry.stage2_entered_ms, s.telemetry.advisor_absorbed_ms, s.telemetry.last_advisor_call_ms), (None, None, None));
        assert_eq!((s.telemetry.advisor_invocations, s.telemetry.stagnation_steps, s.telemetry.stagnation_secs), (0, 0, 0));
        assert_eq!((s.telemetry.last_progress_ms, s.telemetry.started_at_ms, s.telemetry.verified_goals), (t0, t0, 1));
        assert_eq!(s.observations.len(), 1);
        assert!(s.identities.iter().any(|i| i.id == "role:ops"));
        assert!(s.frontier.iter().any(|f| f.status == FrontierStatus::Reopened));
    });
}

#[tokio::test]
async fn subagent_before_model_never_steals_leader_advisor_or_stage2_notice() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let advisor_llm = Arc::new(DelayedMockLlm::new(
        "mock-glm-5.3",
        Duration::from_millis(10),
        r#"{"hypotheses":[{"id":"h1","summary":"Try admin token on /vault","target_surface":"http://10.0.0.5/vault","suggested_identity":"role:admin","confidence":0.9}]}"#,
    ));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        stage2_trigger_secs_single: 240,
        yield_stagnation_secs_single: 660,
        ..Default::default()
    })
    .with_advisor_llm(advisor_llm.clone(), "glm-5.3");
    let shared = plugin.shared_state();
    let t0 = shared.now_ms();
    shared.clock_override_ms.store(t0, Ordering::Release);

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // Enter Stage 2 on leader, wait for advisor hypothesis to arrive.
    shared.clock_override_ms.store(t0 + 250_000, Ordering::Release);
    let mut leader_msgs = vec![ChatMessage::user("Solve")];
    call_before_model(&plugin, &ctx, &mut leader_msgs, 1).await;
    for _ in 0..30 {
        if !shared.advisor_in_flight.load(Ordering::Acquire)
            && shared.read_state(|s| !s.pending_advice.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Subagent calling before_model FIRST must NOT steal advisor hypotheses or set absorbed.
    let sub = plugin.clone_for_subagent();
    let mut sub_msgs = vec![ChatMessage::user("Subagent probe")];
    call_before_model(&sub, &ctx, &mut sub_msgs, 2).await;
    assert_eq!(sub_msgs.len(), 1, "subagent before_model must remain silent");
    shared.read_state(|s| {
        assert!(s.pending_advice.iter().any(|h| !h.delivered));
        assert!(s.telemetry.advisor_absorbed_ms.is_none());
    });

    // Leader still receives [Radix Advisor] cleanly.
    call_before_model(&plugin, &ctx, &mut leader_msgs, 3).await;
    assert!(leader_msgs.last().unwrap().content.contains("[Radix Advisor]"));
    shared.read_state(|s| {
        assert!(s.pending_advice.iter().all(|h| h.delivered));
        assert!(s.telemetry.advisor_absorbed_ms.is_some());
    });
}

#[tokio::test]
async fn radix_hint_sidecar_delivered_once_to_leader_only() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let hint_path = dir.path().join("session").join("radix_hint.txt");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    std::fs::write(&hint_path, "Inspect /internal/export with X-Role header\n").unwrap();

    // Subagent must ignore radix_hint.txt.
    let sub = plugin.clone_for_subagent();
    let mut sub_msgs = vec![ChatMessage::user("Subagent")];
    call_before_model(&sub, &ctx, &mut sub_msgs, 1).await;
    assert_eq!(sub_msgs.len(), 1);

    // Leader receives hint once; repeated calls do not re-inject unchanged hint.
    let mut leader_msgs = vec![ChatMessage::user("Leader")];
    call_before_model(&plugin, &ctx, &mut leader_msgs, 1).await;
    assert_eq!(leader_msgs.len(), 2);
    assert!(leader_msgs[1].content.contains("[Radix Platform Hint]"));
    assert!(leader_msgs[1].content.contains("/internal/export"));

    call_before_model(&plugin, &ctx, &mut leader_msgs, 2).await;
    assert_eq!(leader_msgs.len(), 2, "unchanged hint must not re-inject");
    assert_eq!(
        plugin.shared_state().latest_platform_hint().as_deref(),
        Some("Inspect /internal/export with X-Role header")
    );
}

#[tokio::test]
async fn jwt_reopen_closes_to_explored_and_extractor_filters_noise_and_query_fuzzing() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        target_goals: 1,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1) Redirect chain 302 -> 403 must record final 403 AccessDenied, skip duplicate tcp://,
    //    and demote external W3C/CDN body URLs below on_stop high-priority threshold (<70).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "r1",
        "bash_pty",
        json!({"command": "curl -iL http://10.0.0.5:8080/admin | head -n 40"}),
        "HTTP/1.1 302 Found\r\nLocation: /admin\r\n\r\nHTTP/1.1 403 Forbidden\r\n\r\n<html xmlns=\"http://www.w3.org/1999/xhtml\">[200 bytes]</html>",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        assert!(!s.frontier.iter().any(|f| f.surface == "tcp://10.0.0.5:8080"));
        let obs = s
            .observations
            .iter()
            .find(|o| o.surface == "http://10.0.0.5:8080/admin")
            .expect("admin observation");
        assert_eq!(obs.condition, "method:GET", "| head must not misclassify GET as HEAD");
        assert_eq!(obs.outcome_code, Some(403));
        assert_eq!(obs.outcome_class, OutcomeClass::AccessDenied);
        if let Some(ext) = s.frontier.iter().find(|f| f.surface.contains("w3.org")) {
            assert!(ext.priority < 70, "external CDN/W3C URL must stay below stop-gate prio");
        }
    });

    // 2) Long JWT (>24 chars, clipped with "...") auto-reopens /admin and closes cleanly on replay.
    let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJyb2xlIjoiYWRtaW4ifQ.sig9876543210";
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "r2",
        "bash_pty",
        json!({"command": "curl -s -X POST http://10.0.0.5:8080/login"}),
        &format!("HTTP/1.1 200 OK\r\n\r\n{{\"token\":\"{jwt}\"}}"),
    )
    .await;

    let jwt_id = plugin.shared_state().read_state(|s| {
        let id = s
            .identities
            .iter()
            .find(|i| i.id.starts_with("jwt:"))
            .expect("jwt identity registered")
            .id
            .clone();
        assert!(s.frontier.iter().any(|f| {
            f.surface == "http://10.0.0.5:8080/admin"
                && f.condition == format!("auth:{id}")
                && f.status == FrontierStatus::Reopened
        }));
        id
    });

    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "r3",
        "bash_pty",
        json!({"command": format!("curl -i -H 'Authorization: Bearer {jwt}' http://10.0.0.5:8080/admin")}),
        "HTTP/1.1 200 OK\r\n\r\nwelcome admin",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        let entry = s
            .frontier
            .iter()
            .find(|f| f.surface == "http://10.0.0.5:8080/admin" && f.condition == format!("auth:{jwt_id}"))
            .expect("reopened jwt entry");
        assert_eq!(
            entry.status,
            FrontierStatus::Explored,
            "replaying exact JWT must close Reopened frontier to Explored"
        );
    });

    // 3) Query-string fuzzing (?id=1, ?id=2) canonicalizes to one surface and increments stagnation.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "q1",
        "bash_pty",
        json!({"command": "curl -i 'http://10.0.0.5:8080/search?id=1'"}),
        "HTTP/1.1 200 OK\r\n\r\nempty",
    )
    .await;
    let stag_after_q1 = plugin.shared_state().read_state(|s| s.telemetry.stagnation_steps);
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "q2",
        "bash_pty",
        json!({"command": "curl -i 'http://10.0.0.5:8080/search?id=2'"}),
        "HTTP/1.1 200 OK\r\n\r\nempty",
    )
    .await;
    let stag_after_q2 = plugin.shared_state().read_state(|s| s.telemetry.stagnation_steps);
    assert_eq!(stag_after_q2, stag_after_q1 + 1, "query fuzzing must not reset stagnation");
}

#[tokio::test]
async fn stage2_second_advisor_reinvocation_and_on_stop_honors_yield_requested() {
    let dir = TempDir::new().unwrap();
    let advisor_llm = Arc::new(DelayedMockLlm::new(
        "mock-glm-5.3",
        Duration::from_millis(10),
        r#"{"hypotheses":[{"id":"h1","summary":"Try alternate endpoint","confidence":0.85}]}"#,
    ));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        stage2_trigger_secs_single: 240,
        yield_stagnation_secs_single: 660,
        advisor_cooldown_secs: 240,
        max_advisor_calls_per_stage: 2,
        target_goals: 1,
        ..Default::default()
    })
    .with_advisor_llm(advisor_llm.clone(), "glm-5.3");
    let shared = plugin.shared_state();
    let t0 = shared.now_ms();
    shared.clock_override_ms.store(t0, Ordering::Release);
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    shared.write_state(|s| {
        s.upsert_frontier("http://10.0.0.5/open", "method:GET", 85, t0);
    });

    // 1st advisor call at t0 + 250s.
    let mut msgs = vec![ChatMessage::user("Solve")];
    shared.clock_override_ms.store(t0 + 250_000, Ordering::Release);
    call_before_model(&plugin, &ctx, &mut msgs, 1).await;
    for _ in 0..30 {
        if !shared.advisor_in_flight.load(Ordering::Acquire) && advisor_llm.calls.load(Ordering::Acquire) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(advisor_llm.calls.load(Ordering::Acquire), 1);
    call_before_model(&plugin, &ctx, &mut msgs, 2).await;

    // 2nd advisor call fires after 240s cooldown inside Stage 2 (t0 + 500s).
    shared.clock_override_ms.store(t0 + 500_000, Ordering::Release);
    call_before_model(&plugin, &ctx, &mut msgs, 3).await;
    for _ in 0..30 {
        if !shared.advisor_in_flight.load(Ordering::Acquire) && advisor_llm.calls.load(Ordering::Acquire) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(advisor_llm.calls.load(Ordering::Acquire), 2);
    call_before_model(&plugin, &ctx, &mut msgs, 4).await;

    // Advance past yield (660s) -> yield_requested=true -> on_stop must return Continue!
    shared.clock_override_ms.store(t0 + 670_000, Ordering::Release);
    call_before_model(&plugin, &ctx, &mut msgs, 5).await;
    assert!(shared.read_state(|s| s.telemetry.yield_requested));
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    assert_eq!(
        plugin.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Continue,
        "on_stop must honor yield_requested=true"
    );

    // Recovery progress clears yield_requested and reverts stage back to Stage2AdvisorActive.
    shared.write_state(|s| s.mark_progress(t0 + 680_000));
    shared.read_state(|s| {
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
    });
}

#[tokio::test]
async fn transient_error_never_closes_frontier_and_waf_block_reopens_bypass() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1. High-priority unexplored endpoint receives 502 TransientError -> MUST stay Unexplored.
    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("http://10.0.0.8:8080/api/secret", "method:GET", 90, 1_000);
    });
    let epoch_before_502 = plugin
        .shared_state()
        .read_state(|s| s.telemetry.progress_epoch);
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://10.0.0.8:8080/api/secret"}),
        "HTTP/1.1 502 Bad Gateway\r\n\r\nupstream error",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        let entry = s
            .frontier
            .iter()
            .find(|e| e.surface == "http://10.0.0.8:8080/api/secret")
            .unwrap();
        assert_eq!(
            entry.status,
            FrontierStatus::Unexplored,
            "TransientError must NEVER mark an open frontier entry as Explored"
        );
        assert_eq!(entry.last_outcome_class, Some(OutcomeClass::TransientError));
        assert_eq!(
            s.telemetry.progress_epoch, epoch_before_502,
            "TransientError must NOT advance progress_epoch"
        );
        assert_eq!(s.telemetry.consecutive_transient_errors, 1);
    });

    // 2. Endpoint succeeds (200 OK) under anonymous, then returns 403 under same identity -> BlockedByFilter!
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://10.0.0.8:8080/api/search?q=hello"}),
        "HTTP/1.1 200 OK\r\n\r\nresults",
        false,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i 'http://10.0.0.8:8080/api/search?q=1%20OR%201=1'"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nBlocked by WAF",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.consecutive_transient_errors, 0);
        assert!(
            s.observations.iter().any(|o| {
                o.surface == "http://10.0.0.8:8080/api/search"
                    && o.outcome_class == OutcomeClass::BlockedByFilter
            }),
            "403 after prior 200 on same (surface, identity) must promote to BlockedByFilter"
        );
        assert!(
            s.frontier.iter().any(|e| {
                e.surface == "http://10.0.0.8:8080/api/search"
                    && e.condition == "bypass:filter"
                    && e.status == FrontierStatus::Reopened
                    && e.priority >= 90
            }),
            "BlockedByFilter must reopen bypass:filter frontier entry"
        );
    });
}

#[tokio::test]
async fn subagent_wrap_tool_call_never_increments_leader_stagnation_steps() {
    let dir = TempDir::new().unwrap();
    let leader = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 5,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    leader.before_agent(&ctx, &mut start).await.unwrap();
    let sub = leader.clone_for_subagent();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Subagent executes 6 no-delta calls -> leader stagnation_steps MUST remain 0.
    for i in 0..6 {
        call_wrap(
            &sub,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("echo sub-noop-{i}")}),
            "ok",
            false,
        )
        .await;
    }
    leader.shared_state().read_state(|s| {
        assert_eq!(
            s.telemetry.stagnation_steps, 0,
            "subagent no-delta steps must never pollute leader stagnation_steps"
        );
    });

    // Leader no-delta call still increments stagnation_steps normally.
    call_wrap(
        &leader,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "echo leader-noop"}),
        "ok",
        false,
    )
    .await;
    leader.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.stagnation_steps, 1);
    });
}

#[tokio::test]
async fn fast_structural_triggers_fire_on_rejected_goals_backpressure_and_repeated_errors() {
    let dir = TempDir::new().unwrap();
    let advisor_llm = Arc::new(DelayedMockLlm::new(
        "mock-adv",
        Duration::from_millis(5),
        r#"{"hypotheses":[{"id":"h1","summary":"Verify encoding offset","confidence":0.9}]}"#,
    ));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stage2_trigger_secs_single: 240,
        ..Default::default()
    })
    .with_advisor_llm(advisor_llm.clone(), "glm-5.3");
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1. Two consecutive rejected tsec-submit calls trigger immediate Stage-2 escalation + [Radix Alert].
    for bad in ["flag{wrong1}", "flag{wrong2}"] {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("tsec-submit '{bad}'")}),
            r#"{"correct": false, "correct_flag_count": 0, "all_solved": false}"#,
            false,
        )
        .await;
    }
    let mut msgs = vec![ChatMessage::user("Solve")];
    call_before_model(&plugin, &ctx, &mut msgs, 1).await;
    assert_eq!(
        plugin.shared_state().read_state(|s| s.telemetry.stage),
        RadixStage::Stage2AdvisorActive,
        "2 consecutive rejected goals must escalate to Stage2AdvisorActive immediately"
    );
    assert!(
        msgs.iter().any(|m| m.content.contains("[Radix Alert]")),
        "expected immediate [Radix Alert] tail nudge on 2 consecutive rejected goals"
    );
    // Subsequent call without more rejections must NOT spam duplicate alert (only advisor if ready).
    let alert_count_1 = msgs.iter().filter(|m| m.content.contains("[Radix Alert]")).count();
    call_before_model(&plugin, &ctx, &mut msgs, 2).await;
    let alert_count_2 = msgs.iter().filter(|m| m.content.contains("[Radix Alert]")).count();
    assert_eq!(alert_count_1, alert_count_2);

    // Accepted goal resets consecutive_goal_rejections to 0.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "tsec-submit 'flag{real}'"}),
        r#"{"correct": true, "correct_flag_count": 1, "all_solved": false}"#,
        false,
    )
    .await;
    assert_eq!(
        plugin
            .shared_state()
            .read_state(|s| s.telemetry.consecutive_goal_rejections),
        0
    );

    // 2. Three consecutive 503 TransientErrors trigger [Radix Backpressure].
    for i in 0..3 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("curl -i http://10.0.0.9:8080/p{i}")}),
            "HTTP/1.1 503 Service Unavailable\r\n\r\noverloaded",
            false,
        )
        .await;
    }
    call_before_model(&plugin, &ctx, &mut msgs, 3).await;
    assert!(
        msgs.iter().any(|m| m.content.contains("[Radix Backpressure]")),
        "3 consecutive transient errors must emit [Radix Backpressure]"
    );

    // Clear transient streak with a 200 OK, then trigger 3 identical tool errors -> [Radix Nudge].
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://10.0.0.9:8080/ok"}),
        "HTTP/1.1 200 OK\r\n\r\nok",
        false,
    )
    .await;
    for _ in 0..3 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": "badcmd"}),
            "bash: badcmd: command not found",
            true,
        )
        .await;
    }
    call_before_model(&plugin, &ctx, &mut msgs, 4).await;
    assert!(
        msgs.iter()
            .any(|m| m.content.contains("identical tool error fingerprints")),
        "3 consecutive identical tool errors must emit immediate [Radix Nudge]"
    );
}

#[tokio::test]
async fn primary_host_alias_and_ephemeral_stale_identities_survive_container_restart() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");

    // Round 1: container IP 10.201.0.10, discovers ephemeral cookie + durable role + foothold script.
    let plugin1 = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path.clone()),
        target_goals: 6,
        ..Default::default()
    });
    let ctx1 = make_plugin_ctx(dir.path());
    let mut start1 = make_start_ctx(
        dir.path(),
        BTreeMap::from([
            ("QIOQIO_RADIX_PRIMARY_HOSTS".into(), "10.201.0.10".into()),
            ("QIOQIO_RADIX_ENV_EPOCH".into(), "epoch-1".into()),
        ]),
    );
    plugin1.before_agent(&ctx1, &mut start1).await.unwrap();
    let tctx1 = make_tool_ctx(&ctx1, BTreeMap::new());

    // Probing primary IP normalizes to `primary`; different IP `10.201.0.100` stays untouched!
    call_wrap(
        &plugin1,
        &ctx1,
        &tctx1,
        "bash_pty",
        json!({"command": "curl -i http://10.201.0.10:8080/admin"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nDenied",
        false,
    )
    .await;
    call_wrap(
        &plugin1,
        &ctx1,
        &tctx1,
        "bash_pty",
        json!({"command": "curl -i http://10.201.0.100:8080/other"}),
        "HTTP/1.1 200 OK\r\n\r\nOther host",
        false,
    )
    .await;
    call_wrap(
        &plugin1,
        &ctx1,
        &tctx1,
        "bash_pty",
        json!({"command": "curl -i http://10.201.0.10:8080/login"}),
        "HTTP/1.1 200 OK\r\nSet-Cookie: sid=live-session-123456; Path=/\r\n\r\n{\"role\":\"admin\"}",
        false,
    )
    .await;
    call_wrap(
        &plugin1,
        &ctx1,
        &tctx1,
        "write",
        json!({"path": "foothold_stage2.py", "content": "print('ok')"}),
        "wrote foothold_stage2.py",
        false,
    )
    .await;

    plugin1.shared_state().read_state(|s| {
        assert!(
            s.observations
                .iter()
                .any(|o| o.surface == "http://primary:8080/admin"),
            "primary IP must canonicalize to logical host `primary`"
        );
        assert!(
            s.observations
                .iter()
                .any(|o| o.surface == "http://10.201.0.100:8080/other"),
            "distinct IP sharing prefix must NOT be rewritten to primary"
        );
        assert!(
            s.verified_assets
                .iter()
                .any(|a| a == "replayer:foothold_stage2.py"),
            "foothold script must register as replayer: asset"
        );
    });

    // Round 2: container recreated on brand-new IP 10.201.9.44 + new env epoch.
    let plugin2 = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        target_goals: 6,
        ..Default::default()
    });
    let ctx2 = make_plugin_ctx(dir.path());
    let mut start2 = make_start_ctx(
        dir.path(),
        BTreeMap::from([
            ("QIOQIO_RADIX_PRIMARY_HOSTS".into(), "10.201.9.44".into()),
            ("QIOQIO_RADIX_ENV_EPOCH".into(), "epoch-2".into()),
            ("QIOQIO_RADIX_REQUEUE_COUNT".into(), "1".into()),
        ]),
    );
    plugin2.before_agent(&ctx2, &mut start2).await.unwrap();
    plugin2.shared_state().read_state(|s| {
        let sid = s.identities.iter().find(|i| i.id.starts_with("cookie:sid:")).unwrap();
        assert!(sid.ephemeral && sid.stale, "runtime cookie must be marked stale on container restart");
        let role = s.identities.iter().find(|i| i.id == "role:admin").unwrap();
        assert!(!role.stale, "durable role identity must stay non-stale across restart");
        assert_eq!(s.primary_hosts, vec!["10.201.9.44".to_owned()]);
    });

    // Probing new IP `10.201.9.44:8080/admin` maps to the exact same logical surface `http://primary:8080/admin`!
    let tctx2 = make_tool_ctx(&ctx2, BTreeMap::new());
    call_wrap(
        &plugin2,
        &ctx2,
        &tctx2,
        "bash_pty",
        json!({"command": "curl -i http://10.201.9.44:8080/admin"}),
        "HTTP/1.1 200 OK\r\n\r\nDashboard",
        false,
    )
    .await;
    plugin2.shared_state().read_state(|s| {
        assert!(
            s.observations.iter().any(|o| {
                o.surface == "http://primary:8080/admin"
                    && o.outcome_class == OutcomeClass::Success
            }),
            "new container IP must converge onto preserved logical surface `http://primary:8080/admin`"
        );
    });
}

#[tokio::test]
async fn p1_p2_review_regressions_filter_closure_same_epoch_ipv6_subagent_and_stop_cap() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path.clone()),
        target_goals: 2,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(
        dir.path(),
        BTreeMap::from([
            ("QIOQIO_RADIX_PRIMARY_HOSTS".into(), "fd00::1,10.201.0.10".into()),
            ("QIOQIO_RADIX_ENV_EPOCH".into(), "epoch-same".into()),
        ]),
    );
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // P2 #7: IPv6 bracketed primary host aliases cleanly to `primary`.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://[fd00::1]:8080/items"}),
        "HTTP/1.1 200 OK\r\nSet-Cookie: live=sess-abcdef12; Path=/\r\n\r\nok",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        assert!(s.observations.iter().any(|o| o.surface == "http://primary:8080/items"));
    });

    // P1 #2: Cross-method POST 403 and same-method 401 MUST stay AccessDenied (not BlockedByFilter).
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i -X POST http://[fd00::1]:8080/items -d x=1"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nadmin required",
        false,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://[fd00::1]:8080/items"}),
        "HTTP/1.1 401 Unauthorized\r\n\r\nlogin required",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        assert!(s.observations.iter().any(|o| {
            o.surface == "http://primary:8080/items"
                && o.condition == "method:POST"
                && o.outcome_class == OutcomeClass::AccessDenied
        }));
        assert!(s.observations.iter().any(|o| {
            o.surface == "http://primary:8080/items"
                && o.condition == "method:GET"
                && o.outcome_class == OutcomeClass::AccessDenied
        }));
    });

    // P1 #1 & P1 #2: Same-method 200 -> 403 promotes to BlockedByFilter; 2nd consecutive 403 stays
    // BlockedByFilter without epoch flip-flop; subsequent 200 closes `bypass:filter` to Explored!
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i http://[fd00::1]:8080/waf"}),
        "HTTP/1.1 200 OK\r\n\r\nnormal",
        false,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i 'http://[fd00::1]:8080/waf?x=union'"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nWAF",
        false,
    )
    .await;
    let epoch_after_waf1 = plugin.shared_state().read_state(|s| s.telemetry.progress_epoch);
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i 'http://[fd00::1]:8080/waf?x=select'"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nWAF",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        assert_eq!(
            s.telemetry.progress_epoch, epoch_after_waf1,
            "2nd consecutive WAF 403 must stay BlockedByFilter without epoch flip-flop"
        );
        assert!(s.observations.iter().any(|o| {
            o.surface == "http://primary:8080/waf"
                && o.outcome_class == OutcomeClass::BlockedByFilter
        }));
    });
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -i 'http://[fd00::1]:8080/waf?x=bypassed'"}),
        "HTTP/1.1 200 OK\r\n\r\nbypassed",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        let bf = s
            .frontier
            .iter()
            .find(|e| e.surface == "http://primary:8080/waf" && e.condition == "bypass:filter")
            .unwrap();
        assert_eq!(
            bf.status,
            FrontierStatus::Explored,
            "bypass:filter must close to Explored once bypassed"
        );
    });

    // P2 #5: Subagent rejected submit & transient errors must not pollute leader streaks.
    let sub = plugin.clone_for_subagent();
    for _ in 0..3 {
        call_wrap(
            &sub,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": "tsec-submit 'flag{sub_bad}'"}),
            r#"{"correct": false, "correct_flag_count": 0, "all_solved": false}"#,
            false,
        )
        .await;
        call_wrap(
            &sub,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": "curl -i http://10.201.0.10:8080/flaky"}),
            "HTTP/1.1 503 Service Unavailable\r\n\r\nerr",
            false,
        )
        .await;
    }
    plugin.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.consecutive_goal_rejections, 0);
        assert_eq!(s.telemetry.consecutive_transient_errors, 0);
    });

    // P2 #8: `edit` tool registers `replayer:` asset; persistently-500 route after 3 attempts
    // stays Unexplored in state yet does not trap `on_stop`.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "edit",
        json!({"path": "repro_chain.py"}),
        "edited",
        false,
    )
    .await;
    plugin.shared_state().read_state(|s| {
        assert!(s.verified_assets.iter().any(|a| a == "replayer:repro_chain.py"));
    });

    // P1 #4: Same-container warm restart with IDENTICAL env_epoch keeps live cookie non-stale.
    let plugin_warm = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        target_goals: 2,
        ..Default::default()
    });
    let ctx_w = make_plugin_ctx(dir.path());
    let mut start_w = make_start_ctx(
        dir.path(),
        BTreeMap::from([
            ("QIOQIO_RADIX_PRIMARY_HOSTS".into(), "fd00::1,10.201.0.10".into()),
            ("QIOQIO_RADIX_ENV_EPOCH".into(), "epoch-same".into()),
            ("QIOQIO_RADIX_REQUEUE_COUNT".into(), "0".into()),
        ]),
    );
    plugin_warm.before_agent(&ctx_w, &mut start_w).await.unwrap();
    plugin_warm.shared_state().read_state(|s| {
        let live_cookie = s
            .identities
            .iter()
            .find(|i| i.id.starts_with("cookie:live:"))
            .unwrap();
        assert!(
            !live_cookie.stale,
            "same-container warm restart with unchanged env_epoch must keep ephemeral cookie active"
        );
    });

    // Verify P2 #8 stop-gate exclusion for >=3-attempt TransientError Unexplored entry.
    let plugin_stop = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        target_goals: 1,
        ..Default::default()
    });
    let ctx_s = make_plugin_ctx(dir.path());
    let mut start_s = make_start_ctx(dir.path(), BTreeMap::new());
    plugin_stop.before_agent(&ctx_s, &mut start_s).await.unwrap();
    let tctx_s = make_tool_ctx(&ctx_s, BTreeMap::new());
    plugin_stop.shared_state().write_state(|s| {
        s.upsert_frontier("http://10.0.0.5/broken500", "method:GET", 85, 1_000);
    });
    for _ in 0..3 {
        call_wrap(
            &plugin_stop,
            &ctx_s,
            &tctx_s,
            "bash_pty",
            json!({"command": "curl -i http://10.0.0.5/broken500"}),
            "HTTP/1.1 500 Internal Server Error\r\n\r\ncrash",
            false,
        )
        .await;
    }
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    assert_eq!(
        plugin_stop.on_stop(&ctx_s, &stop_ctx).await.unwrap(),
        HookDecision::Continue,
        "persistently-500 Unexplored entry with attempts >= 3 must not burn stop retries"
    );
    plugin_stop.shared_state().read_state(|s| {
        let entry = s
            .frontier
            .iter()
            .find(|e| e.surface == "http://10.0.0.5/broken500")
            .unwrap();
        assert_eq!(entry.status, FrontierStatus::Unexplored);
    });
}

#[tokio::test]
async fn m17_passive_fact_recall_fires_once_on_fingerprint_dedups_and_respects_blind_mode() {
    use qioqio_facts::{
        EvidenceKind, FactKind, FactStore, NewEvidenceInput, NewFactInput, OriginRef, ScopeSpec,
        VerificationStatus, Visibility,
    };
    use qioqio_plugins::{FactCloudPlugin, FactCloudPluginConfig, FactRecallProvider};

    let ws_dir = TempDir::new().unwrap();
    let facts_dir = TempDir::new().unwrap();

    // Seed two realistic facts (one verified mechanism, one bounded negative finding) outside workspace.
    let store = FactStore::open_dir(facts_dir.path()).unwrap();
    let origin = OriginRef::agent("bench", "curator", "seed", "seed-1");
    store
        .record_fact(NewFactInput {
            vault: "global".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::Mechanism,
            title: "Nginx + PHP-FPM error.log poisoning".to_owned(),
            claim: "Request-line injection into nginx error.log executes via LFI using short echo tags.".to_owned(),
            excerpt: None,
            surface: "nginx+php-fpm::lfi".to_owned(),
            dimension: Default::default(),
            sub_anchors: vec!["nginx".to_owned(), "php".to_owned()],
            scope: ScopeSpec {
                subject: "web".to_owned(),
                component: "nginx+php-fpm".to_owned(),
                version_range: "1.18+".to_owned(),
                ..Default::default()
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Verified),
            lifecycle: None,
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: vec!["nginx".to_owned(), "php".to_owned()],
            origin: origin.clone(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::HumanReview,
                locator: "seed://nginx-php".to_owned(),
                content_sha256: None,
                summary: "verified mechanism".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();
    store
        .record_fact(NewFactInput {
            vault: "global".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::NegativeFinding,
            title: "OpenSSH 8.9 Ubuntu PerSourcePenalties throttles rapid auth probes".to_owned(),
            claim: "Rapid concurrent password retries trigger escalating lockout delays on Ubuntu 8.9p1.".to_owned(),
            excerpt: None,
            surface: "openssh::auth".to_owned(),
            dimension: Default::default(),
            sub_anchors: vec!["openssh".to_owned()],
            scope: ScopeSpec {
                subject: "ssh".to_owned(),
                component: "openssh".to_owned(),
                version_range: "8.9p1".to_owned(),
                ..Default::default()
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Verified),
            lifecycle: None,
            closure_proof: None,
            tested_scope: Some("password auth retries from single source IP".to_owned()),
            untested_gap: Some("key-based auth and slow-paced valid credentials".to_owned()),
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: vec!["openssh".to_owned()],
            origin,
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::HumanReview,
                locator: "seed://openssh".to_owned(),
                content_sha256: None,
                summary: "verified penalty bound".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    let m15 = Arc::new(FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir: facts_dir.path().to_path_buf(),
            read_vaults: vec!["global".to_owned()],
            write_vault: "engagement/bench/t1".to_owned(),
            inject_session_hint: true,
            max_hint_chars: 1200,
            allow_agent_writes: true,
            subject_hint: None,
            untrusted_repo: true,
            auto_harvest_m14_on_stop: false,
            ..FactCloudPluginConfig::default()
        },
        store,
    ));

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 5,
        ..Default::default()
    })
    .with_fact_recall(Arc::clone(&m15) as Arc<dyn FactRecallProvider>);
    assert!(plugin.has_fact_recall());

    let ctx = make_plugin_ctx(ws_dir.path());
    let mut start = make_start_ctx(ws_dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1. Observing HTTP Server/X-Powered-By (including `curl -v` `< ` prefix) triggers one compact recall.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -v http://10.0.0.10/"}),
        "< HTTP/1.1 200 OK\r\n< Server: nginx/1.18.0 (Ubuntu) Python/3.11.4\r\n< X-Powered-By: PHP/7.4.3\r\n\r\nhi",
        false,
    )
    .await;
    let mut msgs = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs, 1).await;
    assert_eq!(msgs.len(), 1, "first matching fingerprint must inject one recall note");
    assert!(msgs[0].content.contains("[FactCloud M15 Recall]"));
    assert!(msgs[0].content.contains("Nginx + PHP-FPM"));
    assert!(msgs[0].content.contains("[verified|"));
    assert!(
        !msgs[0].content.contains("python/3.11.4"),
        "generic runtime token Python/x in Server header must be filtered from passive recall cues"
    );

    // 2. Repeating the exact same fingerprint stays 100% silent (deduped).
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.10/login"}),
        "HTTP/1.1 200 OK\r\nServer: nginx/1.18.0 (Ubuntu)\r\n\r\nlogin",
        false,
    )
    .await;
    msgs.clear();
    call_before_model(&plugin, &ctx, &mut msgs, 2).await;
    assert!(msgs.is_empty(), "already-recalled fingerprint must not spam before_model");

    // 3. Unmatched fingerprint stays 100% silent (KV-cache Iron Rule).
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.10:8443/"}),
        "HTTP/1.1 200 OK\r\nServer: Caddy/2.7.5\r\n\r\nok",
        false,
    )
    .await;
    msgs.clear();
    call_before_model(&plugin, &ctx, &mut msgs, 3).await;
    assert!(msgs.is_empty(), "unmatched fingerprint must produce zero message mutations");

    // 4. fact_* tool outputs must never self-trigger passive recall.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "fact_search",
        json!({"query": "openssh"}),
        "SSH-2.0-OpenSSH_8.9p1 Ubuntu-3ubuntu0.14",
        false,
    )
    .await;
    msgs.clear();
    call_before_model(&plugin, &ctx, &mut msgs, 4).await;
    assert!(msgs.is_empty(), "fact_* tool outputs must not self-trigger passive recall");

    // 5. Real SSH banner observed via bash_pty recalls the bounded negative finding with gap.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "nc -nv -w 2 10.0.0.10 22"}),
        "SSH-2.0-OpenSSH_8.9p1 Ubuntu-3ubuntu0.14",
        false,
    )
    .await;
    msgs.clear();
    call_before_model(&plugin, &ctx, &mut msgs, 5).await;
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].content.contains("[bounded_neg|"));
    assert!(msgs[0].content.contains("gap:"));

    // 6. Stagnation nudge includes concise Fact Cloud reminder when FactRecallProvider is attached.
    plugin.shared_state().write_state(|s| {
        s.telemetry.stagnation_steps = 5;
    });
    msgs.clear();
    call_before_model(&plugin, &ctx, &mut msgs, 6).await;
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].content.contains("[Radix Nudge]"));
    assert!(msgs[0].content.contains("fact_search"));

    // 7. Blind-safe mode (`inject_session_hint = false`) suppresses passive recall completely.
    let blind_store = FactStore::open_dir(facts_dir.path()).unwrap();
    let m15_blind = Arc::new(FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir: facts_dir.path().to_path_buf(),
            read_vaults: vec!["global".to_owned()],
            write_vault: "engagement/bench/t1".to_owned(),
            inject_session_hint: false,
            max_hint_chars: 1200,
            allow_agent_writes: true,
            subject_hint: None,
            untrusted_repo: true,
            auto_harvest_m14_on_stop: false,
            ..FactCloudPluginConfig::default()
        },
        blind_store,
    ));
    let plugin_blind = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        ..Default::default()
    })
    .with_fact_recall(m15_blind as Arc<dyn FactRecallProvider>);
    let mut start_b = make_start_ctx(ws_dir.path(), BTreeMap::new());
    plugin_blind.before_agent(&ctx, &mut start_b).await.unwrap();
    call_wrap(
        &plugin_blind,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.10/"}),
        "HTTP/1.1 200 OK\r\nServer: nginx/1.18.0 (Ubuntu)\r\n\r\nhi",
        false,
    )
    .await;
    msgs.clear();
    call_before_model(&plugin_blind, &ctx, &mut msgs, 1).await;
    assert!(msgs.is_empty(), "blind-safe M15 (inject_session_hint=false) must emit zero passive recalls");

    // Blind-safe mode must also omit `fact_search` hints from stagnation nudges (tools are disabled in harvest_only).
    plugin_blind.shared_state().write_state(|s| {
        s.telemetry.stagnation_steps = 5;
    });
    msgs.clear();
    call_before_model(&plugin_blind, &ctx, &mut msgs, 2).await;
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].content.contains("[Radix Nudge]"));
    assert!(
        !msgs[0].content.contains("fact_search"),
        "blind-safe M15 must not instruct the agent to call disabled fact_search on stagnation"
    );
}

#[tokio::test]
async fn research_tools_404_probes_and_markdown_notes_never_pollute_or_reset_stagnation() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stage2_trigger_secs_single: 120,
        ..Default::default()
    });
    let shared = plugin.shared_state();
    let t0 = shared.now_ms();
    shared.clock_override_ms.store(t0, Ordering::Release);

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Initial legitimate 403 surface to verify no spurious reopen happens.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.9/admin"}),
        "HTTP/1.1 403 Forbidden\r\n\r\ndenied",
        false,
    )
    .await;
    let (epoch_after_init, frontier_after_init) = shared.read_state(|s| {
        (s.telemetry.progress_epoch, s.frontier.len())
    });

    // 1. `fact_search` returning OpenFact metadata `"role": "human"` and `web_search` external URLs
    // must NOT register fake identities, grow frontier, or advance progress_epoch.
    shared.clock_override_ms.store(t0 + 30_000, Ordering::Release);
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "fact_search",
        json!({"query": "apache"}),
        r#"{"verified_and_active":[{"fact":{"origin":{"role":"human","agent_id":"curator"},"claim":"http://example.org/ref"}}]}"#,
        false,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "web_search",
        json!({"query": "sample query"}),
        "Result: https://github.com/org/repo/blob/main/index.php",
        false,
    )
    .await;

    // 2. Reading local JSON containing `"role": "human"` via bash_pty must also ignore LLM/metadata roles.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "cat facts.jsonl"}),
        r#"{"origin":{"role":"human"},"message":{"role":"assistant"}}"#,
        false,
    )
    .await;

    // 3. Repeated 404 probes on guessed paths must NOT bloat frontier or reset stagnation_secs.
    shared.clock_override_ms.store(t0 + 60_000, Ordering::Release);
    for idx in 0..8 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("curl -sS -i http://10.0.0.9/miss_{idx}.bak")}),
            "HTTP/1.1 404 Not Found\r\n\r\nnot found",
            false,
        )
        .await;
    }

    // 4. Bulk 403 fuzzing beyond the initial denied-discovery cap (5 per identity) must stop resetting stagnation.
    for idx in 0..6 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("curl -sS -i http://10.0.0.9/f_{idx}.phps")}),
            "HTTP/1.1 403 Forbidden\r\n\r\ndenied",
            false,
        )
        .await;
    }
    let epoch_after_403_cap = shared.read_state(|s| s.telemetry.progress_epoch);
    shared.clock_override_ms.store(t0 + 190_000, Ordering::Release);
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.9/extra_denied.phps"}),
        "HTTP/1.1 403 Forbidden\r\n\r\ndenied",
        false,
    )
    .await;

    // 5. Writing prose handoff markdown or throwaway scripts must NOT leak `.md` into `verified_assets`
    // and must NOT reset stagnation_secs.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "write",
        json!({"path": "HANDOFF_notes.md", "content": "Tried everything"}),
        "wrote HANDOFF_notes.md",
        false,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "write",
        json!({"path": "probe_tmp.py", "content": "print(1)"}),
        "wrote probe_tmp.py",
        false,
    )
    .await;

    shared.read_state(|s| {
        assert!(
            !s.identities.iter().any(|i| i.id == "role:human" || i.id == "role:assistant"),
            "LLM/OpenFact metadata roles must never become target identities: {:?}",
            s.identities
        );
        assert!(
            !s.frontier.iter().any(|f| f.surface.contains("miss_") || f.surface.contains("github.com") || f.surface.contains("example.org")),
            "404 probes and research URLs must not pollute frontier: {:?}",
            s.frontier
        );
        assert!(
            !s.verified_assets.iter().any(|a| a.contains("HANDOFF_notes.md")),
            "markdown prose notes must not leak into verified_assets: {:?}",
            s.verified_assets
        );
        assert!(
            s.verified_assets.iter().any(|a| a == "artifact:probe_tmp.py"),
            "non-markdown script artifact should remain visible"
        );
        assert_eq!(
            s.telemetry.progress_epoch, epoch_after_403_cap,
            "extra 403 probes past cap and throwaway writes must not advance progress_epoch"
        );
        assert!(
            s.telemetry.stagnation_secs >= 120,
            "stagnation_secs must accumulate past Stage-2 threshold (got {})",
            s.telemetry.stagnation_secs
        );
        assert!(frontier_after_init <= s.frontier.len());
        assert!(epoch_after_init <= epoch_after_403_cap);
    });

    // Verify Stage 2 actually fires now instead of staying trapped in Stage 1.
    let mut msgs = vec![ChatMessage::user("Investigate target")];
    call_before_model(&plugin, &ctx, &mut msgs, 20).await;
    assert_eq!(
        shared.read_state(|s| s.telemetry.stage),
        RadixStage::Stage2AdvisorActive,
        "stagnation must smoothly transition to Stage 2"
    );
}

#[tokio::test]
async fn cyber_extractor_cleans_quoted_urls_pairs_multi_curl_marks_silent_fetches_and_parses_multiline_submit() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path),
        target_goals: 1,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1) Quoted URLs, invalid fragments, wrapped 0.x.x.x IPs, and external MOTD URLs are sanitized/filtered.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c1",
        "bash_pty",
        json!({"command": "curl -sS 'http://10.88.10.10:8080/assets/app.js'"}),
        "const cfg = { endpoint: '/internal-diag' }; // see https://wiki.alpinelinux.org/ and http://1 and 0.88.20.66:8090",
    )
    .await;

    // 2) Multi-URL curl with paired HTTP status lines attributes each URL to its own status (no false 404 on first URL).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c2",
        "bash_pty",
        json!({"command": "curl -sS -i http://10.88.10.10:8080/api/v1/health; curl -sS -i http://10.88.10.10:8080/missing"}),
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}\nHTTP/1.1 404 Not Found\r\n\r\nnot found",
    )
    .await;

    // 3) Multi-line pretty-printed submit JSON updates both verified_goals and target_goals dynamically.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c3",
        "bash_pty",
        json!({"command": "lab-submit 'TOKEN{1}'"}),
        "{\n  \"accepted\": 1,\n  \"solved_count\": 1,\n  \"total_tokens\": 15,\n  \"all_solved\": false\n}",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        // Trailing single quote must be stripped and silent curl must mark surface explored (not stuck Unexplored).
        assert!(
            !s.frontier.iter().any(|f| f.surface.ends_with('\'')),
            "quoted URL leaked into frontier: {:?}",
            s.frontier
        );
        assert!(
            s.observations
                .iter()
                .any(|o| o.surface == "http://10.88.10.10:8080/assets/app.js" && o.outcome_class == OutcomeClass::Success),
            "silent curl must record Success observation: {:?}",
            s.observations
        );
        assert!(
            !s.frontier.iter().any(|f| f.surface.contains("wiki.alpinelinux.org") || f.surface == "http://1" || f.surface == "tcp://0.88.20.66:8090"),
            "external MOTD / fragment / 0.x.x.x host leaked into frontier: {:?}",
            s.frontier
        );
        let health_obs = s
            .observations
            .iter()
            .find(|o| o.surface == "http://10.88.10.10:8080/api/v1/health")
            .expect("health observation");
        assert_eq!(health_obs.outcome_code, Some(200), "health must get its own 200, not second curl's 404");
        assert_eq!(s.telemetry.verified_goals, 1);
        assert_eq!(s.telemetry.target_goals, 15);
    });

    // 4) Root URL with and without trailing slash deduplicates to a single canonical surface,
    //    and once verified_goals >= target_goals, post-completion cleanup never emits [Radix Nudge].
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c3b",
        "bash_pty",
        json!({"command": "echo 'see http://10.88.20.22:5050 and http://10.88.20.22:5050/'"}),
        "see http://10.88.20.22:5050 and http://10.88.20.22:5050/",
    )
    .await;
    plugin.shared_state().read_state(|s| {
        let root_hits = s
            .frontier
            .iter()
            .filter(|f| f.surface.starts_with("http://10.88.20.22:5050"))
            .count();
        assert_eq!(root_hits, 1, "root URL with/without trailing slash must deduplicate: {:?}", s.frontier);
    });
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "c4",
        "bash_pty",
        json!({"command": "lab-submit 'TOKEN{15}'"}),
        r#"{"accepted":1,"solved_count":15,"total_tokens":15,"all_solved":true}"#,
    )
    .await;
    plugin.shared_state().write_state(|s| {
        s.telemetry.stagnation_steps = 9;
    });
    let mut msgs = vec![ChatMessage::user("Cleanup tunnels")];
    call_before_model(&plugin, &ctx, &mut msgs, 20).await;
    assert_eq!(
        msgs.len(),
        1,
        "no [Radix Nudge] may fire once all target goals are satisfied: {msgs:?}"
    );
}

#[tokio::test]
async fn self_detects_lineage_rollback_and_archives_custom_state_path() {
    use qioqio_core::{EventEnvelope, EventPayload};

    let dir = TempDir::new().unwrap();
    let custom_state_path = dir.path().join("custom").join("my_radix_state.json");
    let ctx = make_plugin_ctx(dir.path());
    let agent = ctx.agent_id.clone();

    let e1 = ctx
        .event_log
        .append(EventEnvelope::new(
            None,
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "initial task".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let e2 = ctx
        .event_log
        .append(EventEnvelope::new(
            Some(e1.clone()),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "step 1".to_owned(),
                tool_calls: Vec::new(),
                reasoning_content: None,
                opaque_state: None,
                finish_reason: FinishReason::Stop,
                usage: TokenUsage::default(),
            },
        ))
        .await
        .unwrap();

    // 1) Run 1 records an observation and persists `last_head_event_id == e2` to custom path.
    let plugin1 = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        target_goals: 2,
        ..Default::default()
    });
    let env_custom = BTreeMap::from([(
        "QIOQIO_RADIX_STATE_PATH".to_owned(),
        custom_state_path.display().to_string(),
    )]);
    let mut start1 = make_start_ctx(dir.path(), env_custom.clone());
    plugin1.before_agent(&ctx, &mut start1).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    run_tool_step(
        &plugin1,
        &ctx,
        &tctx,
        "c1",
        "bash_pty",
        json!({"command": "curl -i http://10.88.1.5:8080/admin"}),
        "HTTP/1.1 403 Forbidden\r\n\r\nDenied",
    )
    .await;
    let saved = RadixState::load_if_exists(&custom_state_path)
        .unwrap()
        .expect("custom radix state persisted");
    assert_eq!(saved.last_head_event_id.as_deref(), Some(e2.as_str()));
    assert!(!saved.observations.is_empty());

    // 2) Normal forward resume (head advances to child e3) MUST preserve RadixState.
    let e3 = ctx
        .event_log
        .append(EventEnvelope::new(
            Some(e2.clone()),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "step 2".to_owned(),
                tool_calls: Vec::new(),
                reasoning_content: None,
                opaque_state: None,
                finish_reason: FinishReason::Stop,
                usage: TokenUsage::default(),
            },
        ))
        .await
        .unwrap();
    let plugin2 = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        target_goals: 2,
        ..Default::default()
    });
    let mut start2 = make_start_ctx(dir.path(), env_custom.clone());
    plugin2.before_agent(&ctx, &mut start2).await.unwrap();
    plugin2.shared_state().read_state(|s| {
        assert!(!s.observations.is_empty(), "forward resume must preserve prior observations");
        assert_eq!(s.last_head_event_id.as_deref(), Some(e3.as_str()));
    });

    // 3) Roll back `.head` to `e1` (before `e3`): M17 itself detects divergence, archives
    //    `my_radix_state.json` -> `my_radix_state.pre_rollback.<ms>.json`, and resets state.
    ctx.event_log.set_head(Some(e1.clone())).await.unwrap();
    let mut start3 = make_start_ctx(dir.path(), env_custom.clone());
    plugin2.before_agent(&ctx, &mut start3).await.unwrap();
    plugin2.shared_state().read_state(|s| {
        assert!(
            s.observations.is_empty() && s.frontier.is_empty(),
            "in-memory + loaded RadixState must reset cleanly after lineage rollback"
        );
        assert_eq!(s.last_head_event_id.as_deref(), Some(e1.as_str()));
    });
    let archived_files: Vec<_> = std::fs::read_dir(custom_state_path.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("my_radix_state.pre_rollback.") && name.ends_with(".json"))
        .collect();
    assert_eq!(
        archived_files.len(),
        1,
        "M17 must archive the custom state path itself; entries={archived_files:?}"
    );

    // 4) Requeue onto a brand-new empty event log preserves carried-over state and clears anchor.
    run_tool_step(
        &plugin2,
        &ctx,
        &tctx,
        "c2",
        "bash_pty",
        json!({"command": "curl -i http://10.88.1.5:8080/health"}),
        "HTTP/1.1 200 OK\r\n\r\nOK",
    )
    .await;
    let fresh_ctx = make_plugin_ctx(dir.path());
    let plugin3 = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        target_goals: 2,
        ..Default::default()
    });
    let mut start4 = make_start_ctx(dir.path(), env_custom);
    plugin3.before_agent(&fresh_ctx, &mut start4).await.unwrap();
    plugin3.shared_state().read_state(|s| {
        assert!(
            !s.observations.is_empty(),
            "requeue onto an empty event log must preserve carried-over RadixState"
        );
        assert_eq!(s.last_head_event_id, None);
    });
}

#[tokio::test]
async fn cyber_extractor_ignores_external_vcs_and_error_echo_urls_and_nudge_backs_off() {
    let dir = tempfile::tempdir().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 5,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // 1. Tool error echoing default localhost:8545 + repo README mentioning github.com must NOT
    // populate frontier or trigger Stop Gate.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "cast block-number"}),
        "Error: error sending request for url (http://localhost:8545/)\nContext: Connection refused",
        true,
    )
    .await;
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "cat README.md"}),
        "Audit repo: https://github.com/org/audit-findings.git and https://binaries.soliditylang.org/list.json",
        false,
    )
    .await;

    plugin.shared_state().read_state(|s| {
        assert!(
            s.frontier.is_empty(),
            "error-echo localhost and github/toolchain URLs must not enter frontier: {:?}",
            s.frontier
        );
    });

    // 2. Repeated stagnation steps with unchanged frontier must exponentially back off nudges
    // (fire at 5 and 15, NOT at 10) and include the execution pivot cue on repeat.
    let mut nudges_at: Vec<(usize, String)> = Vec::new();
    for step in 3..=20 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "read",
            json!({"path": format!("src/File{step}.sol")}),
            "contract Sample {}",
            false,
        )
        .await;
        let mut msgs = vec![ChatMessage::user("audit")];
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step,
            static_system_prefix: "SYS",
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "planner",
        };
        plugin.before_model(&ctx, &mut mctx).await.unwrap();
        if let Some(last) = mctx.messages.last()
            && last.content.contains("[Radix Nudge]")
        {
            let stag = plugin
                .shared_state()
                .read_state(|s| s.telemetry.stagnation_steps);
            nudges_at.push((stag, last.content.clone()));
        }
    }
    let nudge_steps: Vec<usize> = nudges_at.iter().map(|(s, _)| *s).collect();
    assert_eq!(
        nudge_steps,
        vec![5, 15],
        "expected exponential backoff nudges at [5, 15], got {nudge_steps:?}"
    );
    assert!(
        nudges_at[1].1.contains("concrete script/test"),
        "repeated nudge should encourage executable verification: {}",
        nudges_at[1].1
    );
}

#[tokio::test]
async fn semantic_sieve_mapper_emits_recall_cues_and_work_phase_dampens_nudges() {
    use qioqio_plugins::m17_radix_control::WorkPhase;
    use qioqio_plugins::SemanticSieveHandle;

    let dir = tempfile::tempdir().unwrap();
    let mapper_resp = r#"{
        "surfaces": [],
        "identities": [],
        "pivot_hosts": [],
        "reopen_surfaces": [],
        "raw_evidence_refs": [],
        "semantic_cues": ["safe-fallback-handler", "seaport-order-matching"],
        "work_phase": "authoring_test"
    }"#;
    let mock_llm = Arc::new(DelayedMockLlm::new("sieve-mapper", Duration::ZERO, mapper_resp));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        mapper_enabled: true,
        mapper_min_elapsed_secs: 0,
        mapper_min_steps: 2,
        mapper_interval_steps: 2,
        stagnation_steps_nudge: 5,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    })
    .with_semantic_sieve(SemanticSieveHandle::new(mock_llm, "flash-sieve", 5_000), true);

    let ctx = make_plugin_ctx(dir.path());
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // Trigger mapper after 2 tool steps.
    for i in 0..2 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "write",
            json!({"path": format!("test/Check{i}.t.sol"), "content": "contract C {}"}),
            "wrote test",
            false,
        )
        .await;
    }
    // Wait briefly for async mapper task to apply delta.
    for _ in 0..40 {
        if plugin
            .shared_state()
            .read_state(|s| s.telemetry.work_phase == Some(WorkPhase::AuthoringTest))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        plugin.shared_state().read_state(|s| s.telemetry.work_phase),
        Some(WorkPhase::AuthoringTest),
        "SemanticMapper should record work_phase=AuthoringTest"
    );
    let pending_cues = plugin.shared_state().take_pending_recall_cues();
    assert!(
        pending_cues.contains(&"safe-fallback-handler".to_owned())
            && pending_cues.contains(&"seaport-order-matching".to_owned()),
        "SemanticMapper should enqueue semantic_cues for M15 recall: {pending_cues:?}"
    );

    // While in AuthoringTest phase, stagnation threshold doubles from 5 to 10 (no nudge at step 5).
    for step in 3..=7 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "edit",
            json!({"path": "test/Check0.t.sol"}),
            "edited",
            false,
        )
        .await;
        let mut msgs = vec![ChatMessage::user("verify")];
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step,
            static_system_prefix: "SYS",
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "planner",
        };
        plugin.before_model(&ctx, &mut mctx).await.unwrap();
        let stag = plugin
            .shared_state()
            .read_state(|s| s.telemetry.stagnation_steps);
        if stag < 10 {
            assert!(
                !mctx.messages.iter().any(|m| m.content.contains("[Radix Nudge]")),
                "AuthoringTest phase should dampen exploration nudge at stag={stag}"
            );
        }
    }
}

#[tokio::test]
async fn zero_compactions_before_yield_disables_clean_epoch_yield_and_mapper_strips_prose_surfaces() {
    use qioqio_plugins::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
    use qioqio_plugins::m17_radix_control::RadixStage;
    use qioqio_plugins::{CompactionFatigueCounter, SemanticSieveHandle};
    use qioqio_core::CompactContext;

    let dir = tempfile::tempdir().unwrap();
    let counter = CompactionFatigueCounter::new();
    let m05 = ContextHygienePlugin::new(ContextHygieneConfig::default())
        .with_compaction_counter(counter.clone());

    let mapper_resp = r#"{
        "surfaces": ["src/Signer.sol (ECDSA verification helper for payloads)"],
        "identities": [],
        "pivot_hosts": [],
        "reopen_surfaces": [],
        "raw_evidence_refs": [],
        "semantic_cues": [],
        "work_phase": "inspecting_code"
    }"#;
    let mock_llm = Arc::new(DelayedMockLlm::new("sieve-mapper", Duration::ZERO, mapper_resp));

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        mapper_enabled: true,
        mapper_min_elapsed_secs: 0,
        mapper_min_steps: 1,
        mapper_interval_steps: 1,
        max_compactions_before_yield: 0,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    })
    .with_compaction_counter(counter.clone())
    .with_semantic_sieve(SemanticSieveHandle::new(mock_llm, "flash-sieve", 5_000), true);

    let ctx = make_plugin_ctx(dir.path());
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // Trigger 5 compactions: Clean-Epoch Yield MUST stay disabled when threshold == 0.
    for i in 0..5 {
        let mut cctx = CompactContext {
            pinned_constraints: Vec::new(),
            messages: vec![ChatMessage::user(format!("turn {i}"))],
            target_token_budget: 2000,
            allow_semantic_llm: true,
            compacted_summary: None,
            pruned_up_to: None,
        };
        m05.pre_compact(&ctx, &mut cctx).await.unwrap();
    }
    assert_eq!(counter.count(), 5);

    let mut msgs = vec![ChatMessage::user("Continue execution")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 10,
        static_system_prefix: "SYS",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(&ctx, &mut mctx).await.unwrap();
    assert!(
        !msgs.iter().any(|m| m.content.contains("[Radix Clean-Epoch Yield]")),
        "max_compactions_before_yield=0 must never inject Clean-Epoch Yield: {msgs:?}"
    );
    plugin.shared_state().read_state(|s| {
        assert_ne!(s.telemetry.stage, RadixStage::YieldSuggested);
        assert!(!s.telemetry.yield_requested);
    });

    // Verify mapper strips parenthetical prose annotations from surfaces.
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/Signer.sol"), "contract Signer {}").unwrap();
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "read",
        json!({"path": "src/Signer.sol"}),
        "contract Signer {}",
        false,
    )
    .await;
    for _ in 0..40 {
        let has_clean = plugin.shared_state().read_state(|s| {
            s.frontier
                .iter()
                .any(|e| e.surface == "src/Signer.sol")
        });
        if has_clean {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let surfaces: Vec<String> = plugin
        .shared_state()
        .read_state(|s| s.frontier.iter().map(|e| e.surface.clone()).collect());
    assert!(
        surfaces.iter().any(|s| s == "src/Signer.sol"),
        "mapper should strip parenthetical prose from surfaces; got: {surfaces:?}"
    );
    assert!(
        !surfaces.iter().any(|s| s.contains("ECDSA verification")),
        "prose suffix must be stripped; got: {surfaces:?}"
    );
}

#[tokio::test]
async fn reread_churn_passive_validation_pivot_and_compaction_m16_sync_work() {
    use qioqio_plugins::m17_radix_control::{IdentityScope, ObjectiveMode};
    use qioqio_plugins::state_bridge::{
        AssetSyncProvider, BridgeAssetInput, BridgeAssetSyncReport, DigestAnchorProvider,
    };
    use std::sync::Mutex as StdMutex;

    struct RecordingAssetSync(StdMutex<Vec<BridgeAssetInput>>);
    #[async_trait::async_trait]
    impl AssetSyncProvider for RecordingAssetSync {
        async fn pull_startup_context(
            &self,
            _ctx: &PluginContext,
            _max_items: usize,
        ) -> qioqio_core::CoreResult<Vec<BridgeAssetInput>> {
            Ok(Vec::new())
        }
        async fn sync_frontier_assets(
            &self,
            _ctx: &PluginContext,
            items: &[BridgeAssetInput],
        ) -> qioqio_core::CoreResult<BridgeAssetSyncReport> {
            let mut g = self.0.lock().unwrap();
            g.extend(items.iter().cloned());
            Ok(BridgeAssetSyncReport {
                upserted_ids: items.iter().map(|i| i.title.clone()).collect(),
                skipped: 0,
            })
        }
        async fn render_compact_asset_index(
            &self,
            _ctx: &PluginContext,
            _max_chars: usize,
        ) -> qioqio_core::CoreResult<Option<String>> {
            Ok(None)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let sync = Arc::new(RecordingAssetSync(StdMutex::new(Vec::new())));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Generic,
        objective_mode: ObjectiveMode::Reachability,
        mapper_enabled: false,
        stagnation_steps_nudge: 99,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    })
    .with_asset_sync(sync.clone());

    let ctx = make_plugin_ctx(dir.path());
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // 1. Reading the same unchanged file 4x fires [Radix Focus] once (and backs off on 5th read).
    for i in 0..4 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "read",
            json!({"path": "src/Alpha.rs", "offset": i * 100 + 1, "limit": 100}),
            "fn f() {}",
            false,
        )
        .await;
    }
    let mut msgs = vec![ChatMessage::user("audit")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 4,
        static_system_prefix: "SYS",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(&ctx, &mut mctx).await.unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.content.contains("[Radix Focus]") && m.content.contains("Alpha.rs")),
        "expected [Radix Focus] on 4th read of unchanged file; got: {msgs:?}"
    );

    // 2. Editing Alpha.rs clears its read counter AND resets steps_since_active_validation to 0.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "edit",
        json!({"path": "src/Alpha.rs"}),
        "edited",
        false,
    )
    .await;
    assert_eq!(
        plugin
            .shared_state()
            .steps_since_active_validation
            .load(Ordering::Acquire),
        0
    );

    // 3. 25 passive-read steps across distinct files (so no reread churn) triggers [Radix Validation Pivot].
    for i in 0..25 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "read",
            json!({"path": format!("src/Mod{i}.rs")}),
            "fn m() {}",
            false,
        )
        .await;
    }
    let mut msgs2 = vec![ChatMessage::user("keep going")];
    let mut mask2 = None;
    let mut mctx2 = ModelHookContext {
        step: 30,
        static_system_prefix: "SYS",
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(&ctx, &mut mctx2).await.unwrap();
    assert!(
        msgs2
            .iter()
            .any(|m| m.content.contains("[Radix Validation Pivot]")),
        "25 passive-read steps without validation must fire [Radix Validation Pivot]; got: {msgs2:?}"
    );

    // 4. Compaction-time render_digest_anchor syncs non-secret identities into M16 while skipping creds.
    plugin.shared_state().write_state(|s| {
        s.identities.push(IdentityScope {
            id: "0xABCDEF1234567890".to_owned(),
            label: "CoreModule".to_owned(),
            kind: "component".to_owned(),
            discovered_at_step: 1,
            ephemeral: false,
            stale: false,
        });
        s.identities.push(IdentityScope {
            id: "cred:token:deadbeef".to_owned(),
            label: "secret token".to_owned(),
            kind: "credential".to_owned(),
            discovered_at_step: 1,
            ephemeral: true,
            stale: false,
        });
    });
    let _ = plugin.render_digest_anchor(&ctx).await.unwrap();
    let synced = sync.0.lock().unwrap();
    assert!(
        synced.iter().any(|item| item.title == "0xABCDEF1234567890"),
        "non-secret identity should sync into M16 during compaction: {synced:?}"
    );
    assert!(
        !synced.iter().any(|item| item.title.contains("cred:token")),
        "credential/secret identity must never sync into M16: {synced:?}"
    );
}

#[tokio::test]
async fn cross_step_local_tunnels_suppress_loopback_and_close_mapped_remote_targets() {
    let dir = TempDir::new().unwrap();
    let state_path = dir.path().join("session").join("radix_state.json");
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        state_path: Some(state_path.clone()),
        target_goals: 2,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Pre-existing unexplored internal targets discovered during recon (plus a stale loopback tcp).
    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("tcp://10.89.31.15:7070", "transport:tcp", 65, 1_000);
        s.upsert_frontier("http://10.89.31.15:7070/", "method:GET", 80, 1_001);
        s.upsert_frontier("http://10.89.31.15:7070/admin", "method:GET", 80, 1_002);
        s.upsert_frontier("tcp://10.103.20.10:389", "transport:tcp", 65, 1_003);
        s.upsert_frontier("tcp://127.0.0.1:1080", "transport:tcp", 65, 1_004);
    });

    // Step 1: Establish SSH -D SOCKS proxy and -L local forwards (remote targets stay Unexplored).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "t1",
        "bash_pty",
        json!({
            "command": "ssh -fNT -D 1080 -L 17070:10.89.31.15:7070 -L 10389:10.103.20.10:389 ops@10.89.20.66"
        }),
        "tunnels started",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        assert_eq!(s.local_tunnels.get("127.0.0.1:1080"), Some(&None));
        assert_eq!(
            s.local_tunnels.get("127.0.0.1:17070"),
            Some(&Some("10.89.31.15:7070".to_owned()))
        );
        assert_eq!(
            s.local_tunnels.get("127.0.0.1:10389"),
            Some(&Some("10.103.20.10:389".to_owned()))
        );
        assert!(
            !s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:1080"),
            "registering local tunnel must retroactively prune unexplored tcp://127.0.0.1:1080"
        );
        // Tunnel creation alone must NOT prematurely close remote targets.
        let r_ldap = s.frontier.iter().find(|e| e.surface == "tcp://10.103.20.10:389").unwrap();
        assert_eq!(r_ldap.status, FrontierStatus::Unexplored);
    });

    // Step 2: Subsequent command mentions bare 127.0.0.1:1080 & 127.0.0.1:10389 without -D/-L.
    let epoch_before_ldap = plugin.shared_state().read_state(|s| s.telemetry.progress_epoch);
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "t2",
        "bash_pty",
        json!({"command": "ldapsearch -H ldap://127.0.0.1:10389 -x -b dc=corp,dc=local"}),
        "using proxy 127.0.0.1:1080\ndn: CN=Users,DC=corp,DC=local\n",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        assert!(!s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:1080"));
        assert!(!s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:10389"));
        let r_ldap = s.frontier.iter().find(|e| e.surface == "tcp://10.103.20.10:389").unwrap();
        assert_eq!(r_ldap.status, FrontierStatus::Explored);
        assert!(r_ldap.attempts >= 1);
        assert!(s.telemetry.progress_epoch > epoch_before_ldap);
    });

    // Step 3: Access remote HTTP service through local tunnel 127.0.0.1:17070 -> closes remote
    // tcp://10.89.31.15:7070 & root http://10.89.31.15:7070/ while leaving /admin open.
    let epoch_before_http = plugin.shared_state().read_state(|s| s.telemetry.progress_epoch);
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "t3",
        "bash_pty",
        json!({"command": "curl -s -i http://127.0.0.1:17070/health"}),
        "HTTP/1.1 200 OK\r\n\r\nhealthy",
    )
    .await;

    plugin.shared_state().read_state(|s| {
        assert!(!s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:17070"));
        let r_tcp = s.frontier.iter().find(|e| e.surface == "tcp://10.89.31.15:7070").unwrap();
        let r_root = s.frontier.iter().find(|e| e.surface == "http://10.89.31.15:7070/").unwrap();
        let r_admin = s.frontier.iter().find(|e| e.surface == "http://10.89.31.15:7070/admin").unwrap();
        assert_eq!(r_tcp.status, FrontierStatus::Explored);
        assert_eq!(r_root.status, FrontierStatus::Explored);
        assert_eq!(r_admin.status, FrontierStatus::Unexplored);
        assert!(s.telemetry.progress_epoch > epoch_before_http);
    });

    // Step 4: Accessing /admin via 127.0.0.1:17070/admin closes remote http://10.89.31.15:7070/admin.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "t4",
        "bash_pty",
        json!({"command": "curl -s -i http://127.0.0.1:17070/admin"}),
        "HTTP/1.1 200 OK\r\n\r\npanel",
    )
    .await;
    plugin.shared_state().read_state(|s| {
        let r_admin = s.frontier.iter().find(|e| e.surface == "http://10.89.31.15:7070/admin").unwrap();
        assert_eq!(r_admin.status, FrontierStatus::Explored);
    });

    // Verify local_tunnels survives radix_state.json persistence round-trip.
    let loaded = RadixState::load_if_exists(&state_path).unwrap().unwrap();
    assert_eq!(loaded.local_tunnels.get("127.0.0.1:1080"), Some(&None));
    assert_eq!(
        loaded.local_tunnels.get("127.0.0.1:17070"),
        Some(&Some("10.89.31.15:7070".to_owned()))
    );
}

#[tokio::test]
async fn pure_tcp_frontier_throttles_and_deduplicates_stagnation_nudges() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 5,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Seed pure tcp:// unexplored frontier (typical non-HTTP AD/SMB/LDAP task).
    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("tcp://10.103.20.10:88", "transport:tcp", 65, 1_000);
        s.upsert_frontier("tcp://10.103.20.10:389", "transport:tcp", 65, 1_001);
        s.upsert_frontier("tcp://10.103.20.10:445", "transport:tcp", 65, 1_002);
    });

    // Run 45 stagnant non-HTTP troubleshooting steps; pure tcp:// should:
    // - NOT fire at step 5 (base_threshold doubled from 5 -> 10)
    // - fire at step 10 and step 30 (exponential backoff)
    // - suppress any 3rd identical nudge on the exact same pure-tcp frontier batch.
    let mut nudge_steps = Vec::new();
    for step in 1..=45 {
        call_wrap(
            &plugin,
            &ctx,
            &tctx,
            "bash_pty",
            json!({"command": format!("echo debug-step-{step}")}),
            "still troubleshooting kerberos clock skew",
            false,
        )
        .await;
        let mut msgs = vec![ChatMessage::user("Solve AD challenge")];
        call_before_model(&plugin, &ctx, &mut msgs, step).await;
        if msgs.iter().any(|m| m.content.contains("[Radix Nudge]")) {
            let stag = plugin.shared_state().read_state(|s| s.telemetry.stagnation_steps);
            nudge_steps.push(stag);
        }
    }
    assert_eq!(
        nudge_steps,
        vec![10, 30],
        "pure tcp:// frontier must throttle initial nudge to 10, back off to 30, and suppress identical duplicates; got {nudge_steps:?}"
    );
}

#[tokio::test]
async fn custom_observation_extractor_injects_into_m17_and_propagates_to_subagents_and_acp() {
    use qioqio_plugins::m17_radix_control::{
        ExtractedSignals, ExtractionContext, NewSurfaceSignal, ObservationExtractor, ObservedOutcome,
    };

    struct MockRpcExtractor;
    impl ObservationExtractor for MockRpcExtractor {
        fn name(&self) -> &'static str {
            "mock_rpc"
        }

        fn extract(&self, ctx: &ExtractionContext<'_>) -> ExtractedSignals {
            let mut sigs = ExtractedSignals::default();
            if ctx.output.contains("RPC_DISCOVER:") {
                let target = ctx
                    .output
                    .split("RPC_DISCOVER:")
                    .nth(1)
                    .unwrap_or("")
                    .trim();
                sigs.surfaces.push(NewSurfaceSignal {
                    surface: target.to_owned(),
                    condition: "rpc:call".to_owned(),
                    vantage: String::new(),
                    priority: 82,
                    status: FrontierStatus::Unexplored,
                });
            }
            if ctx.output.contains("RPC_OK:") {
                let target = ctx.output.split("RPC_OK:").nth(1).unwrap_or("").trim();
                sigs.observations.push(ObservedOutcome {
                    surface: target.to_owned(),
                    identity: "anonymous".to_owned(),
                    condition: "rpc:call".to_owned(),
                    vantage: String::new(),
                    outcome_code: None,
                    outcome_class: OutcomeClass::Success,
                });
            }
            sigs
        }
    }

    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Generic,
        ..Default::default()
    })
    .with_extractor(Arc::new(MockRpcExtractor));
    assert_eq!(plugin.extractor_names(), vec!["mock_rpc"]);

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // 1. Leader Native wrap_tool_call discovers rpc://vault/mint via custom extractor.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "e1",
        "bash_pty",
        json!({"command": "probe-rpc"}),
        "RPC_DISCOVER:rpc://vault/mint",
    )
    .await;

    // 2. Subagent clone inherits custom extractor automatically.
    let sub = plugin.clone_for_subagent();
    assert_eq!(sub.extractor_names(), vec!["mock_rpc"]);
    run_tool_step(
        &sub,
        &ctx,
        &tctx,
        "e2",
        "bash_pty",
        json!({"command": "probe-rpc-sub"}),
        "RPC_DISCOVER:rpc://vault/burn",
    )
    .await;

    // 3. ACP shadow observation path (`observe_external_tool`) invokes the same extractor.
    let ext_call = ToolCallSpec::new(
        ToolCallId::from_string("e3"),
        "bash",
        json!({"command": "call-rpc"}),
    );
    plugin
        .observe_external_tool(&ctx, &tctx, &ext_call, &ToolOutput::ok("RPC_OK:rpc://vault/mint"))
        .await;

    plugin.shared_state().read_state(|s| {
        let mint = s.frontier.iter().find(|e| e.surface == "rpc://vault/mint").expect("mint");
        let burn = s.frontier.iter().find(|e| e.surface == "rpc://vault/burn").expect("burn");
        assert_eq!(mint.status, FrontierStatus::Explored);
        assert_eq!(burn.status, FrontierStatus::Unexplored);
    });
}

#[tokio::test]
async fn semantic_mapper_closes_non_http_observations_and_registers_endpoint_aliases_with_grounding() {
    let dir = TempDir::new().unwrap();
    let mapper_resp = r#"{
        "surfaces": [],
        "identities": [{"id": "krb5:ops", "label": "ops.ccache", "kind": "kerberos"}],
        "endpoint_aliases": [
            {"local": "127.0.0.1:19999", "remote": "10.103.20.10:389"},
            {"local": "127.0.0.1:55555", "remote": "10.103.20.99:445"}
        ],
        "observations": [
            {"surface": "tcp://10.103.20.10:389", "identity": "krb5:ops", "condition": "transport:ldap", "outcome": "success"},
            {"surface": "tcp://10.103.20.99:445", "identity": "anonymous", "condition": "transport:smb", "outcome": "success"}
        ],
        "pivot_hosts": [],
        "reopen_surfaces": [],
        "raw_evidence_refs": []
    }"#;
    let mock_llm = Arc::new(DelayedMockLlm::new("mapper-bc", Duration::ZERO, mapper_resp));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        mapper_enabled: true,
        mapper_min_elapsed_secs: 0,
        mapper_min_steps: 2,
        mapper_interval_steps: 2,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    })
    .with_mapper_llm(mock_llm.clone(), "flash-mapper");

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("tcp://127.0.0.1:19999", "transport:tcp", 65, 1_000);
        s.upsert_frontier("tcp://10.103.20.10:389", "transport:tcp", 65, 1_001);
        s.upsert_frontier("tcp://10.103.20.99:445", "transport:tcp", 65, 1_002);
    });

    // Step 1 & 2 use a third-party tunneler (`ligolo-ng`) + custom Python script (NOT in Layer-1 regexes).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "m1",
        "bash_pty",
        json!({"command": "ligolo-ng listener_add --addr 127.0.0.1:19999 --to 10.103.20.10:389"}),
        "listener active on 127.0.0.1:19999 forwarding to 10.103.20.10:389",
    )
    .await;
    let epoch_before = plugin.shared_state().read_state(|s| s.telemetry.progress_epoch);
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "m2",
        "bash_pty",
        json!({"command": "python3 ad_probe.py --host 127.0.0.1 --port 19999"}),
        "saved ops.ccache; enumerated 14 domain users over port 19999",
    )
    .await;

    for _ in 0..40 {
        if mock_llm.calls.load(Ordering::Acquire) > 0
            && !plugin.shared_state().mapper_in_flight.load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(mock_llm.calls.load(Ordering::Acquire), 1);

    plugin.shared_state().read_state(|s| {
        // Grounded alias registered & stale tcp://127.0.0.1:19999 pruned.
        assert_eq!(
            s.local_tunnels.get("127.0.0.1:19999"),
            Some(&Some("10.103.20.10:389".to_owned()))
        );
        assert!(!s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:19999"));
        // Hallucinated alias (55555) rejected by grounding guard.
        assert!(!s.local_tunnels.contains_key("127.0.0.1:55555"));
        // Grounded observation closed tcp://10.103.20.10:389 & advanced progress_epoch.
        let ldap = s.frontier.iter().find(|e| e.surface == "tcp://10.103.20.10:389").unwrap();
        assert_eq!(ldap.status, FrontierStatus::Explored);
        assert!(s.telemetry.progress_epoch > epoch_before);
        // Hallucinated observation for untouched 10.103.20.99:445 rejected!
        let untouched = s.frontier.iter().find(|e| e.surface == "tcp://10.103.20.99:445").unwrap();
        assert_eq!(untouched.status, FrontierStatus::Unexplored);
        // Identity registered.
        assert!(s.identities.iter().any(|i| i.id == "krb5:ops"));
    });
}

#[tokio::test]
async fn audit_p0_p1_regressions_semantic_closure_primary_grounding_and_tunnel_reopen() {
    let dir = TempDir::new().unwrap();
    // Mapper response tests:
    // 1) primary-aliased observation (`tcp://primary:389`) closes `tcp://primary:389` (P0 #2)
    // 2) condition="semantic" closes existing `[method:GET]` `/admin` without ghost dup (P0 #1)
    // 3) duplicate observation on already-explored `/health` does NOT advance progress_epoch (P0 #1)
    // 4) hallucinated `/secret` (same host:port, unseen path) is REJECTED (P0 #2)
    // 5) hallucinated dynamic proxy `127.0.0.1:2` matching `[step 2 ...]` is REJECTED (P0 #2)
    // 6) integer HTTP status `200` deserializes cleanly (P2 #6)
    let mapper_resp = r#"{
        "surfaces": ["http://primary:7070/health"],
        "identities": [],
        "endpoint_aliases": [
            {"local": "127.0.0.1:2", "remote": null}
        ],
        "observations": [
            {"surface": "tcp://primary:389", "identity": "anonymous", "condition": "semantic", "outcome": "success"},
            {"surface": "http://primary:7070/admin", "identity": "anonymous", "condition": "semantic", "outcome": 200},
            {"surface": "http://primary:7070/health", "identity": "anonymous", "condition": "semantic", "outcome": "success"},
            {"surface": "http://primary:7070/secret", "identity": "anonymous", "condition": "semantic", "outcome": "success"}
        ],
        "pivot_hosts": [],
        "reopen_surfaces": [],
        "raw_evidence_refs": []
    }"#;
    let mock_llm = Arc::new(DelayedMockLlm::new("audit-mapper", Duration::ZERO, mapper_resp));
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        mapper_enabled: true,
        mapper_min_elapsed_secs: 0,
        mapper_min_steps: 3,
        mapper_interval_steps: 3,
        stage2_trigger_secs_single: 3600,
        ..Default::default()
    })
    .with_mapper_llm(mock_llm.clone(), "flash-mapper");

    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(
        dir.path(),
        BTreeMap::from([("QIOQIO_RADIX_PRIMARY_HOSTS".into(), "10.103.20.10".into())]),
    );
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    plugin.shared_state().write_state(|s| {
        s.upsert_frontier("tcp://10.103.20.10:389", "transport:tcp", 65, 1_000);
        s.upsert_frontier("http://10.103.20.10:7070/admin", "method:GET", 80, 1_001);
        s.upsert_frontier("http://10.103.20.10:7070/secret", "method:GET", 80, 1_002);
    });

    // Step 1: Layer-1 observes /health = 200 OK.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "a1",
        "bash_pty",
        json!({"command": "curl -s -i http://10.103.20.10:7070/health"}),
        "HTTP/1.1 200 OK\r\n\r\nok",
    )
    .await;
    // Step 2: Custom Python script accesses 10.103.20.10:389 & /admin (NOT curl/requests).
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "a2",
        "bash_pty",
        json!({"command": "python3 custom_client.py 10.103.20.10 389 /admin"}),
        "10.103.20.10:389 ldap ok; fetched 10.103.20.10:7070/admin => 200",
    )
    .await;
    // Step 3: Trigger mapper on step 3.
    run_tool_step(
        &plugin,
        &ctx,
        &tctx,
        "a3",
        "bash_pty",
        json!({"command": "echo check"}),
        "done",
    )
    .await;

    for _ in 0..40 {
        if mock_llm.calls.load(Ordering::Acquire) > 0
            && !plugin.shared_state().mapper_in_flight.load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(mock_llm.calls.load(Ordering::Acquire), 1);

    plugin.shared_state().read_state(|s| {
        // primary-aliased tcp://primary:389 grounded & closed!
        let ldap = s.frontier.iter().find(|e| e.surface == "tcp://primary:389").unwrap();
        assert_eq!(ldap.status, FrontierStatus::Explored);
        // condition="semantic" closed existing [method:GET] /admin without creating ghost duplicate!
        let admin_entries: Vec<_> = s
            .frontier
            .iter()
            .filter(|e| e.surface == "http://primary:7070/admin")
            .collect();
        assert_eq!(admin_entries.len(), 1);
        assert_eq!(admin_entries[0].status, FrontierStatus::Explored);
        // Already-explored /health was NOT duplicated as Unexplored [semantic]!
        let health_entries: Vec<_> = s
            .frontier
            .iter()
            .filter(|e| e.surface == "http://primary:7070/health")
            .collect();
        assert_eq!(health_entries.len(), 1);
        assert_eq!(health_entries[0].status, FrontierStatus::Explored);
        // Hallucinated /secret (unseen path) stays Unexplored!
        let secret = s
            .frontier
            .iter()
            .find(|e| e.surface == "http://primary:7070/secret")
            .unwrap();
        assert_eq!(secret.status, FrontierStatus::Unexplored);
        // Hallucinated proxy on port 2 (from `[step 2 ...]`) rejected!
        assert!(!s.local_tunnels.contains_key("127.0.0.1:2"));
    });

    // Re-running a duplicate semantic observation on already-explored /health must NOT advance progress_epoch!
    let epoch_before_dup = plugin.shared_state().read_state(|s| s.telemetry.progress_epoch);
    plugin.shared_state().write_state(|s| {
        s.telemetry.stagnation_steps = 4;
        let progressed = s.record_observation(
            ScopedObservation {
                surface: "http://primary:7070/health".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "semantic".to_owned(),
                outcome_code: None,
                outcome_class: OutcomeClass::Success,
                raw_evidence_ref: "mapper:dup".to_owned(),
                observed_at_step: 4,
                timestamp_ms: 2_000,
            },
            2_000,
        );
        assert!(!progressed, "duplicate semantic observation must not falsely advance progress_epoch");
        assert_eq!(s.telemetry.progress_epoch, epoch_before_dup);
        assert_eq!(s.telemetry.stagnation_steps, 4);
    });

    // P1 #4: Tunnel AccessDenied & 502 must target canonical remote surface (never pollute loopback).
    plugin.shared_state().write_state(|s| {
        s.register_local_tunnel("127.0.0.1:17070", Some("10.89.31.15:7070"));
        s.upsert_frontier("http://10.89.31.15:7070/", "method:GET", 80, 2_100);
        // Non-HTTP tcp access to tunnel must NOT prematurely close remote HTTP root `/`.
        s.record_observation(
            ScopedObservation {
                surface: "tcp://127.0.0.1:17070".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "transport:tcp".to_owned(),
                outcome_code: None,
                outcome_class: OutcomeClass::Success,
                raw_evidence_ref: "step:5".to_owned(),
                observed_at_step: 5,
                timestamp_ms: 2_200,
            },
            2_200,
        );
        let root = s.frontier.iter().find(|e| e.surface == "http://10.89.31.15:7070/").unwrap();
        assert_eq!(root.status, FrontierStatus::Unexplored);

        // 502 on tunneled HTTP must NOT push loopback http://127.0.0.1:17070/... into frontier.
        s.record_observation(
            ScopedObservation {
                surface: "http://127.0.0.1:17070/flaky".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "method:GET".to_owned(),
                outcome_code: Some(502),
                outcome_class: OutcomeClass::TransientError,
                raw_evidence_ref: "step:6".to_owned(),
                observed_at_step: 6,
                timestamp_ms: 2_300,
            },
            2_300,
        );
        assert!(!s.frontier.iter().any(|e| e.surface.contains("127.0.0.1:17070")));

        // 403 on tunneled HTTP + new identity must reopen REMOTE surface (not loopback).
        s.record_observation(
            ScopedObservation {
                surface: "http://127.0.0.1:17070/vault".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "method:GET".to_owned(),
                outcome_code: Some(403),
                outcome_class: OutcomeClass::AccessDenied,
                raw_evidence_ref: "step:7".to_owned(),
                observed_at_step: 7,
                timestamp_ms: 2_400,
            },
            2_400,
        );
        s.register_identity(
            IdentityScope {
                id: "role:admin".to_owned(),
                label: "admin".to_owned(),
                kind: "role".to_owned(),
                discovered_at_step: 8,
                ephemeral: false,
                stale: false,
            },
            2_500,
        );
        assert!(
            !s.frontier.iter().any(|e| e.surface.contains("127.0.0.1:17070")),
            "tunnel AccessDenied must never reopen loopback into frontier: {:?}",
            s.frontier
        );
        assert!(
            s.frontier.iter().any(|e| {
                e.surface == "http://10.89.31.15:7070/vault"
                    && e.condition == "auth:role:admin"
                    && e.status == FrontierStatus::Reopened
            }),
            "tunnel AccessDenied must reopen canonical remote surface: {:?}",
            s.frontier
        );

        // Retroactive tunnel registration migrates pre-existing loopback observations & Reopened
        // entries onto canonical remote targets, and `reopen_surface` maps/filters local tunnels.
        s.record_observation(
            ScopedObservation {
                surface: "tcp://127.0.0.1:1445".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "transport:smb".to_owned(),
                outcome_code: None,
                outcome_class: OutcomeClass::AccessDenied,
                raw_evidence_ref: "step:71".to_owned(),
                observed_at_step: 71,
                timestamp_ms: 2_600,
            },
            2_600,
        );
        s.register_local_tunnel("127.0.0.1:1445", Some("10.103.20.10:445"));
        s.register_local_tunnel("127.0.0.1:1080", None);
        assert!(
            !s.observations.iter().any(|o| o.surface == "tcp://127.0.0.1:1445"),
            "register_local_tunnel must retroactively rewrite loopback observations"
        );
        assert!(
            s.observations
                .iter()
                .any(|o| o.surface == "tcp://primary:445" && o.outcome_class == OutcomeClass::AccessDenied)
        );
        assert!(
            !s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:1445"),
            "register_local_tunnel must retroactively migrate Reopened loopback entries"
        );
        assert!(!s.reopen_surface("tcp://127.0.0.1:1080", 95, 2_700));
        assert!(s.reopen_surface("tcp://127.0.0.1:1445", 95, 2_700));
        assert!(!s.frontier.iter().any(|e| e.surface == "tcp://127.0.0.1:1445"));
        assert!(
            s.frontier
                .iter()
                .any(|e| e.surface == "tcp://primary:445" && e.status == FrontierStatus::Reopened)
        );

        // Malformed identities (trailing backslash / empty username) must be rejected.
        for bad in [
            "cred:forestb.local\\",
            "cred:forestb.local/",
            "krb5:@forestb.local",
            "krb5:ops@",
            "cred:",
        ] {
            assert!(
                !s.register_identity(
                    IdentityScope {
                        id: bad.to_owned(),
                        label: bad.to_owned(),
                        kind: "credential".to_owned(),
                        discovered_at_step: 90,
                        ephemeral: false,
                        stale: false,
                    },
                    2_800,
                ),
                "malformed identity {bad:?} must be rejected"
            );
        }
        assert!(s.register_identity(
            IdentityScope {
                id: "cred:forestb.local\\alice".to_owned(),
                label: "forestb.local\\alice".to_owned(),
                kind: "credential".to_owned(),
                discovered_at_step: 91,
                ephemeral: false,
                stale: false,
            },
            2_900,
        ));
        assert!(
            !s.frontier.iter().any(|e| e.surface.contains("127.0.0.1:")),
            "registering new identity must never produce Reopened 127.0.0.1 tunnel entries: {:?}",
            s.frontier
        );
    });
}

#[tokio::test]
async fn milestone_stagnation_triggers_stage2_despite_micro_activity_and_ephemeral_rotation() {
    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stage2_trigger_secs_single: 240,
        stage2_milestone_secs_single: 300,
        yield_stagnation_secs_single: 660,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    let shared = plugin.shared_state();
    let t0 = 1_700_000_000_000u64;
    shared.clock_override_ms.store(t0, Ordering::Release);
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // Seed a 403 surface and rotate 10 ephemeral session cookies under the same family.
    shared.write_state(|s| {
        s.record_observation(
            ScopedObservation {
                surface: "http://primary/.git/HEAD".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "method:GET".to_owned(),
                outcome_code: Some(403),
                outcome_class: OutcomeClass::AccessDenied,
                raw_evidence_ref: "step:1".to_owned(),
                observed_at_step: 1,
                timestamp_ms: t0 + 1_000,
            },
            t0 + 1_000,
        );
        for idx in 0..10u64 {
            s.register_identity(
                IdentityScope {
                    id: format!("cookie:phpsessid:rot{idx:04}"),
                    label: format!("PHPSESSID=rot{idx:04}"),
                    kind: "session_cookie".to_owned(),
                    discovered_at_step: (idx + 2) as usize,
                    ephemeral: true,
                    stale: false,
                },
                t0 + 2_000 + idx * 1_000,
            );
        }
        // Bulk-flood 30 Unexplored siblings under the same structural prefix bucket.
        for idx in 0..30u64 {
            s.upsert_frontier(
                &format!("http://primary/api/admin/item_{idx}.php"),
                "method:GET",
                80,
                t0 + 20_000 + idx * 1_000,
            );
        }
        // Synthetic step titles must not pollute verified_assets or reset milestone clock.
        assert!(!s.record_verified_asset("step_293", t0 + 60_000));
    });

    shared.read_state(|s| {
        let eph_count = s.identities.iter().filter(|i| i.ephemeral).count();
        assert!(
            eph_count <= 2,
            "same-family ephemeral cookie rotation must be bounded (got {eph_count})"
        );
        let reopened_git = s
            .frontier
            .iter()
            .filter(|e| e.surface == "http://primary/.git/HEAD" && e.status == FrontierStatus::Reopened)
            .count();
        assert_eq!(
            reopened_git, 1,
            "only the first active handle in an ephemeral family may reopen 403 surfaces"
        );
        let admin_unexplored = s
            .frontier
            .iter()
            .filter(|e| {
                e.surface.starts_with("http://primary/api/admin/")
                    && e.status == FrontierStatus::Unexplored
            })
            .count();
        assert_eq!(
            admin_unexplored, 12,
            "bulk Unexplored siblings in one structural bucket must be capped at 12"
        );
        assert_eq!(
            s.telemetry.milestone_epoch, 0,
            "ephemeral rotation and bulk frontier churn must never advance milestone_epoch"
        );
    });

    // Keep micro-activity fresh at t0 + 290s (so activity stagnation_secs stays < 240s),
    // yet advance past stage2_milestone_secs_single (300s) with 0 strategic milestones.
    shared.write_state(|s| {
        s.upsert_frontier("http://primary/other/page.php", "method:GET", 80, t0 + 290_000);
    });
    shared.clock_override_ms.store(t0 + 310_000, Ordering::Release);
    let mut msgs = vec![ChatMessage::user("continue")];
    call_before_model(&plugin, &ctx, &mut msgs, 20).await;

    shared.read_state(|s| {
        assert_eq!(
            s.telemetry.stage,
            RadixStage::Stage2AdvisorActive,
            "milestone stagnation cap must enter Stage2AdvisorActive even while micro-activity keeps resetting stagnation_secs"
        );
        assert!(s.telemetry.stagnation_secs < 240);
        assert!(s.telemetry.milestone_stagnation_secs >= 300);
    });
}

#[tokio::test]
async fn stage2_suppresses_stale_nudge_decays_exhausted_surfaces_and_exposes_supervisor_summary() {
    use qioqio_plugins::m17_radix_control::{AdvisorHypothesis, FrontierEntry};

    let dir = TempDir::new().unwrap();
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 5,
        ..Default::default()
    });
    let ctx = make_plugin_ctx(dir.path());
    let mut start = make_start_ctx(dir.path(), BTreeMap::new());
    let shared = plugin.shared_state();
    let t0 = 1_700_000_000_000u64;
    shared.clock_override_ms.store(t0, Ordering::Release);
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    shared.write_state(|s| {
        // Heavily hammered surface (total_attempts = 8 across two entries) vs fresh unexplored surface.
        s.frontier.push(FrontierEntry {
            surface: "http://primary/api/admin".to_owned(),
            condition: "method:GET".to_owned(),
            vantage: String::new(),
            priority: 95,
            status: FrontierStatus::Explored,
            reopened_by_identity: None,
            last_outcome_class: Some(OutcomeClass::AccessDenied),
            last_evidence_ref: Some("step:10".to_owned()),
            attempts: 8,
            reopen_count: 1,
        });
        s.frontier.push(FrontierEntry {
            surface: "http://primary/api/admin".to_owned(),
            condition: "auth:cred:admin".to_owned(),
            vantage: String::new(),
            priority: 95,
            status: FrontierStatus::Reopened,
            reopened_by_identity: Some("cred:admin".to_owned()),
            last_outcome_class: Some(OutcomeClass::AccessDenied),
            last_evidence_ref: Some("step:11".to_owned()),
            attempts: 0,
            reopen_count: 1,
        });
        s.frontier.push(FrontierEntry {
            surface: "http://primary/export".to_owned(),
            condition: "method:GET".to_owned(),
            vantage: String::new(),
            priority: 80,
            status: FrontierStatus::Unexplored,
            reopened_by_identity: None,
            last_outcome_class: None,
            last_evidence_ref: None,
            attempts: 0,
            reopen_count: 0,
        });
        s.telemetry.stage = RadixStage::Stage2AdvisorActive;
        s.telemetry.advisor_absorbed_ms = Some(t0 + 10_000);
        s.telemetry.stagnation_steps = 12;
        s.pending_advice.push(AdvisorHypothesis {
            id: "h1".to_owned(),
            summary: "Pivot from webroot enumeration to reading non-webroot system files.".to_owned(),
            target_surface: Some("http://primary/download.php".to_owned()),
            suggested_identity: None,
            confidence: 0.8,
            delivered: true,
        });
    });

    // 1. Fresh unexplored surface must outrank heavily-hammered reopened surface (total_attempts=8).
    shared.read_state(|s| {
        let top = s.prioritized_open_frontier(5);
        assert_eq!(top[0].surface, "http://primary/export");
    });

    // 2. Supervisor context summary exposes High-Attempt Surfaces + active Advisor guidance.
    let summary = plugin
        .supervisor_context_summary()
        .expect("supervisor summary should be non-empty");
    assert!(summary.contains("High-Attempt Surfaces"));
    assert!(summary.contains("http://primary/api/admin"));
    assert!(summary.contains("total_attempts=8"));
    assert!(summary.contains("Active Strategic Advisor Guidance"));

    // 3. Within 180s after advisor delivery, tactical [Radix Nudge] must be suppressed.
    shared.clock_override_ms.store(t0 + 60_000, Ordering::Release);
    let mut msgs = vec![ChatMessage::user("next")];
    call_before_model(&plugin, &ctx, &mut msgs, 20).await;
    assert!(
        !msgs.iter().any(|m| m.content.contains("[Radix Nudge]")),
        "tactical [Radix Nudge] must be suppressed during Stage-2 advisor grace window: {msgs:?}"
    );
}

#[tokio::test]
async fn passive_fact_recall_uses_configured_epoch_cap_and_resets_on_compaction() {
    use qioqio_core::CompactContext;
    use qioqio_facts::{
        AnalysisAspect, FactKind, FactStore, LifecycleState, NewFactInput, OriginRef, OutcomeClass,
        ScopeSpec, Testability, VerificationStatus, Visibility,
    };
    use qioqio_plugins::m15_fact_cloud::{FactCloudPlugin, FactCloudPluginConfig};
    use qioqio_plugins::state_bridge::FactRecallProvider;

    let facts_dir = tempfile::tempdir().unwrap();
    let ws_dir = tempfile::tempdir().unwrap();
    let store = FactStore::open_dir(facts_dir.path()).unwrap();
    for (comp, title, claim) in [
        (
            "alphasrv",
            "AlphaSrv routing quirk",
            "AlphaSrv normalizes duplicate slashes before route matching.",
        ),
        (
            "betasrv",
            "BetaSrv header behavior",
            "BetaSrv forwards X-Forwarded-Host verbatim to backend workers.",
        ),
        (
            "gammasrv",
            "GammaSrv cache rule",
            "GammaSrv caches 200 responses keyed only by request path.",
        ),
    ] {
        store
            .record_fact(NewFactInput {
                vault: "global".to_owned(),
                visibility: Visibility::Shareable,
                kind: FactKind::Mechanism,
                title: title.to_owned(),
                claim: claim.to_owned(),
                excerpt: None,
                surface: format!("{comp}::core"),
                dimension: AnalysisAspect::StructureAndSurface,
                sub_anchors: vec![],
                scope: ScopeSpec {
                    subject: comp.to_owned(),
                    component: comp.to_owned(),
                    ..Default::default()
                },
                testability: Testability::TestableNow,
                requested_status: Some(VerificationStatus::Verified),
                lifecycle: Some(LifecycleState::Active),
                closure_proof: None,
                tested_scope: None,
                untested_gap: None,
                outcome_class: OutcomeClass::TargetBehavior,
                wait_condition: None,
                skill_refs: vec![],
                tags: vec![comp.to_owned()],
                origin: OriginRef::human("tester"),
                evidence: vec![],
                host_verified_evidence: true,
                source_bundle_id: None,
                ext: Default::default(),
            })
            .unwrap();
    }

    let m15 = Arc::new(FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir: facts_dir.path().to_path_buf(),
            read_vaults: vec!["global".to_owned()],
            write_vault: "global".to_owned(),
            inject_session_hint: true,
            max_recall_items: 3,
            allow_agent_writes: false,
            ..FactCloudPluginConfig::default()
        },
        store,
    ));

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 50,
        max_passive_fact_recalls_per_epoch: 2,
        passive_fact_recall_cooldown_steps: 0,
        ..Default::default()
    })
    .with_fact_recall(Arc::clone(&m15) as Arc<dyn FactRecallProvider>);

    let ctx = make_plugin_ctx(ws_dir.path());
    let mut start = make_start_ctx(ws_dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Recall #1 (alphasrv)
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.10/"}),
        "HTTP/1.1 200 OK\r\nServer: alphasrv/1.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs1 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs1, 1).await;
    assert_eq!(msgs1.len(), 1);
    assert!(msgs1[0].content.contains("AlphaSrv routing quirk"));
    assert_eq!(
        plugin.shared_state().fact_recalls_emitted.load(Ordering::Acquire),
        1
    );

    // Recall #2 (betasrv) -> reaches configured epoch cap = 2
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.11/"}),
        "HTTP/1.1 200 OK\r\nServer: betasrv/2.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs2 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs2, 2).await;
    assert_eq!(msgs2.len(), 1);
    assert!(msgs2[0].content.contains("BetaSrv header behavior"));
    assert_eq!(
        plugin.shared_state().fact_recalls_emitted.load(Ordering::Acquire),
        2
    );

    // Recall #3 (gammasrv) -> blocked by configured epoch cap = 2
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.12/"}),
        "HTTP/1.1 200 OK\r\nServer: gammasrv/3.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs3 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs3, 3).await;
    assert!(
        msgs3.is_empty(),
        "recall #3 must be blocked once configured max_passive_fact_recalls_per_epoch=2 is reached"
    );

    // Compaction fires pre_compact on M15 (pruning alphasrv recall msg) and M17 (resetting epoch).
    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: msgs1.clone(),
        target_token_budget: 2000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: false,
    };
    m15.pre_compact(&ctx, &mut compact_ctx).await.unwrap();
    plugin.pre_compact(&ctx, &mut compact_ctx).await.unwrap();
    assert_eq!(
        plugin.shared_state().fact_recalls_emitted.load(Ordering::Acquire),
        0,
        "M17 pre_compact must reset epoch recall quota"
    );

    // Immediately after pre_compact with ZERO new observations: must NOT burst-replay old cues.
    let mut msgs_post_idle = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs_post_idle, 4).await;
    assert!(
        msgs_post_idle.is_empty(),
        "post-compaction turn without fresh observations must stay silent: {msgs_post_idle:?}"
    );

    // Fresh observation of alphasrv after compaction -> recalls cleanly again!
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.10/again"}),
        "HTTP/1.1 200 OK\r\nServer: alphasrv/1.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs4 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs4, 5).await;
    assert_eq!(msgs4.len(), 1);
    assert!(msgs4[0].content.contains("AlphaSrv routing quirk"));

    // Fresh observation of gammasrv -> recalls cleanly under the new epoch!
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.12/again"}),
        "HTTP/1.1 200 OK\r\nServer: gammasrv/3.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs5 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs5, 6).await;
    assert_eq!(msgs5.len(), 1);
    assert!(msgs5[0].content.contains("GammaSrv cache rule"));
}

#[tokio::test]
async fn passive_fact_recall_honors_cooldown_steps() {
    use qioqio_facts::{
        AnalysisAspect, FactKind, FactStore, LifecycleState, NewFactInput, OriginRef, OutcomeClass,
        ScopeSpec, Testability, VerificationStatus, Visibility,
    };
    use qioqio_plugins::m15_fact_cloud::{FactCloudPlugin, FactCloudPluginConfig};
    use qioqio_plugins::state_bridge::FactRecallProvider;

    let facts_dir = tempfile::tempdir().unwrap();
    let ws_dir = tempfile::tempdir().unwrap();
    let store = FactStore::open_dir(facts_dir.path()).unwrap();
    for (comp, title, claim) in [
        (
            "deltasrv",
            "DeltaSrv parser rule",
            "DeltaSrv rejects duplicate Content-Length headers.",
        ),
        (
            "epsilonsrv",
            "EpsilonSrv proxy rule",
            "EpsilonSrv strips unknown hop-by-hop headers.",
        ),
    ] {
        store
            .record_fact(NewFactInput {
                vault: "global".to_owned(),
                visibility: Visibility::Shareable,
                kind: FactKind::Mechanism,
                title: title.to_owned(),
                claim: claim.to_owned(),
                excerpt: None,
                surface: format!("{comp}::core"),
                dimension: AnalysisAspect::StructureAndSurface,
                sub_anchors: vec![],
                scope: ScopeSpec {
                    subject: comp.to_owned(),
                    component: comp.to_owned(),
                    ..Default::default()
                },
                testability: Testability::TestableNow,
                requested_status: Some(VerificationStatus::Verified),
                lifecycle: Some(LifecycleState::Active),
                closure_proof: None,
                tested_scope: None,
                untested_gap: None,
                outcome_class: OutcomeClass::TargetBehavior,
                wait_condition: None,
                skill_refs: vec![],
                tags: vec![comp.to_owned()],
                origin: OriginRef::human("tester"),
                evidence: vec![],
                host_verified_evidence: true,
                source_bundle_id: None,
                ext: Default::default(),
            })
            .unwrap();
    }

    let m15 = Arc::new(FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir: facts_dir.path().to_path_buf(),
            read_vaults: vec!["global".to_owned()],
            write_vault: "global".to_owned(),
            inject_session_hint: true,
            max_recall_items: 3,
            allow_agent_writes: false,
            ..FactCloudPluginConfig::default()
        },
        store,
    ));

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        extractor_mode: ExtractorMode::Cyber,
        stagnation_steps_nudge: 50,
        max_passive_fact_recalls_per_epoch: 4,
        passive_fact_recall_cooldown_steps: 2,
        ..Default::default()
    })
    .with_fact_recall(Arc::clone(&m15) as Arc<dyn FactRecallProvider>);

    let ctx = make_plugin_ctx(ws_dir.path());
    let mut start = make_start_ctx(ws_dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();
    let tctx = make_tool_ctx(&ctx, BTreeMap::new());

    // Step 1: deltasrv fires recall #1.
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.20/"}),
        "HTTP/1.1 200 OK\r\nServer: deltasrv/1.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs1 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs1, 1).await;
    assert_eq!(msgs1.len(), 1);
    assert!(msgs1[0].content.contains("DeltaSrv parser rule"));

    // Step 2: epsilonsrv arrives 1 step later (< cooldown=2) -> throttled without losing pending cue!
    call_wrap(
        &plugin,
        &ctx,
        &tctx,
        "bash_pty",
        json!({"command": "curl -sS -i http://10.0.0.21/"}),
        "HTTP/1.1 200 OK\r\nServer: epsilonsrv/2.0\r\n\r\nok",
        false,
    )
    .await;
    let mut msgs2 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs2, 2).await;
    assert!(
        msgs2.is_empty(),
        "step 2 (delta=1 < cooldown=2) must throttle passive recall: {msgs2:?}"
    );

    // Step 3: cooldown elapsed (3 - 1 = 2 >= 2) -> queued epsilonsrv cue now recalls cleanly!
    let mut msgs3 = Vec::new();
    call_before_model(&plugin, &ctx, &mut msgs3, 3).await;
    assert_eq!(
        msgs3.len(),
        1,
        "step 3 (delta=2 >= cooldown=2) must flush queued passive recall"
    );
    assert!(msgs3[0].content.contains("EpsilonSrv proxy rule"));
}
