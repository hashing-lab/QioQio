use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, CoreError, CoreResult, Durability, ExecutorRegistry,
    FinishReason, HarnessPlugin, HookDecision, InMemoryBlackboardStore, JsonlTreeEventLog,
    LlmProvider, LlmRequest, LlmResponse, PluginContext, PluginMetadata, Role, SessionId,
    SessionOwnerInfo, TokenUsage, ToolContext, ToolRegistry,
};
use qioqio_llm::MockLlmProvider;
use qioqio_tools::subagent::ModelTier;
use qioqio_tools::{SubagentDelegate, SubagentRequest, SubagentStrategy};
use tempfile::TempDir;
use tokio::sync::Notify;

use super::comm::{SubagentLifecycleEventKind, SubagentStatus};
use super::types::{
    MultiAgentOrchestratorConfig, NativeSubagentRuntime, OrchestratorRuntimeOptions,
};
use super::{MultiAgentOrchestratorPlugin, OrchestratorSubagentDelegate};

struct TierSpyPlugin {
    seen_tiers: Arc<Mutex<Vec<Option<String>>>>,
    seen_work_dirs: Arc<Mutex<Vec<PathBuf>>>,
    meta: PluginMetadata,
}

impl TierSpyPlugin {
    fn new(
        seen_tiers: Arc<Mutex<Vec<Option<String>>>>,
        seen_work_dirs: Arc<Mutex<Vec<PathBuf>>>,
    ) -> Self {
        Self {
            seen_tiers,
            seen_work_dirs,
            meta: PluginMetadata {
                id: "test_tier_spy".to_owned(),
                name: "test_tier_spy".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Captures task metadata tier and work_dir in tests.".to_owned(),
            },
        }
    }
}

#[async_trait]
impl HarnessPlugin for TierSpyPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let tier = ctx
            .metadata
            .get("tier")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        self.seen_tiers.lock().unwrap().push(tier);
        self.seen_work_dirs
            .lock()
            .unwrap()
            .push(start.work_dir.clone());
        Ok(HookDecision::Continue)
    }
}

struct BarrierLlm {
    id: String,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    response_text: String,
}

#[async_trait]
impl LlmProvider for BarrierLlm {
    fn provider_id(&self) -> &str {
        &self.id
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        self.entered.notify_waiters();
        self.release.notified().await;
        Ok(LlmResponse {
            model: self.id.clone(),
            content: self.response_text.clone(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn base_req(task: &str) -> SubagentRequest {
    SubagentRequest {
        task: task.to_owned(),
        executor: "native".to_owned(),
        strategy: SubagentStrategy::StaticSearch,
        max_steps: Some(4),
        max_tokens: None,
        token_budget_pct: Some(20),
        compaction_max_tokens: None,
        target_files: Vec::new(),
        roster_role: Some("worker".to_owned()),
        context_notes: None,
        work_dir: None,
        max_wall_secs: Some(30),
        env: BTreeMap::new(),
        model_tier: None,
        resume_subagent_id: None,
        branch_group_id: None,
        cancel_siblings_on_success: false,
        isolation: Default::default(),
    }
}

fn make_tool_ctx(ws: &std::path::Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("leader"), ws.to_path_buf())
}

#[tokio::test]
async fn m11_model_tier_routing_fallback_and_override_clear() {
    let ws = TempDir::new().unwrap();
    let default_llm = Arc::new(MockLlmProvider::new("default-mock"));
    default_llm.push_text("from default 1");
    default_llm.push_text("from default fallback");
    let fast_llm = Arc::new(MockLlmProvider::new("fast-mock"));
    fast_llm.push_text("from fast");
    let frontier_llm = Arc::new(MockLlmProvider::new("frontier-mock"));
    frontier_llm.push_text("from frontier");

    let seen_tiers = Arc::new(Mutex::new(Vec::new()));
    let seen_wds = Arc::new(Mutex::new(Vec::new()));
    let spy = Arc::new(TierSpyPlugin::new(
        Arc::clone(&seen_tiers),
        Arc::clone(&seen_wds),
    ));

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let mut rt = NativeSubagentRuntime::new(default_llm.clone(), Arc::clone(&reg))
        .with_tier_llm(ModelTier::Fast, fast_llm.clone())
        .with_tier_llm(ModelTier::Frontier, frontier_llm.clone())
        .with_base_plugins(vec![spy]);
    rt.route_read_only_to_fast_model = true;

    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default().with_native_runtime(rt),
    );
    let ctx = make_tool_ctx(ws.path());

    // 1. Explicit Fast tier routes to fast_llm.
    let mut r_fast = base_req("fast task");
    r_fast.model_tier = Some(ModelTier::Fast);
    let out_fast = delegate.spawn(&ctx, r_fast).await.unwrap();
    assert_eq!(out_fast.summary, "from fast");
    assert_eq!(out_fast.effective_model_tier, Some(ModelTier::Fast));
    assert_eq!(fast_llm.request_count(), 1);

    // 2. Explicit Frontier tier routes to frontier_llm and clears route_read_only_to_fast_model.
    let mut r_frontier = base_req("frontier task");
    r_frontier.model_tier = Some(ModelTier::Frontier);
    let out_frontier = delegate.spawn(&ctx, r_frontier).await.unwrap();
    assert_eq!(out_frontier.summary, "from frontier");
    assert_eq!(out_frontier.effective_model_tier, Some(ModelTier::Frontier));
    assert_eq!(frontier_llm.request_count(), 1);

    // 3. Explicit Default tier routes to default_llm and clears route_read_only_to_fast_model.
    let mut r_default = base_req("explicit default task");
    r_default.model_tier = Some(ModelTier::Default);
    let out_default = delegate.spawn(&ctx, r_default).await.unwrap();
    assert_eq!(out_default.summary, "from default 1");
    assert_eq!(out_default.effective_model_tier, Some(ModelTier::Default));

    assert_eq!(
        *seen_tiers.lock().unwrap(),
        vec![
            Some("fast".to_owned()),
            Some("frontier".to_owned()),
            Some("default".to_owned()),
        ]
    );

    // 4. Unconfigured tier silently falls back to default_llm without error.
    let rt_no_frontier = NativeSubagentRuntime::new(default_llm.clone(), reg);
    let del_fallback = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default().with_native_runtime(rt_no_frontier),
    );
    let mut r_fb = base_req("fallback frontier task");
    r_fb.model_tier = Some(ModelTier::Frontier);
    let out_fb = del_fallback.spawn(&ctx, r_fb).await.unwrap();
    assert_eq!(out_fb.summary, "from default fallback");
    assert_eq!(out_fb.effective_model_tier, Some(ModelTier::Default));
    assert!(!out_fb.frontier_slot_busy);
}

#[tokio::test]
async fn m11_max_frontier_slots_saturation_degrades_gracefully_to_default() {
    let ws = TempDir::new().unwrap();
    let default_llm = Arc::new(MockLlmProvider::new("default-mock"));
    default_llm.push_text("degraded default done");

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let frontier_llm = Arc::new(BarrierLlm {
        id: "frontier-barrier".to_owned(),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        response_text: "frontier winner done".to_owned(),
    });

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(default_llm.clone(), reg)
        .with_tier_llm(ModelTier::Frontier, frontier_llm);

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_max_frontier_slots(1),
    );
    let hub = plugin.comm_hub();
    let delegate = plugin.subagent_delegate();
    let ctx = make_tool_ctx(ws.path());

    // Launch first frontier subagent in background; wait until it enters the barrier (holding slot 1).
    let mut req1 = base_req("frontier slot holder");
    req1.model_tier = Some(ModelTier::Frontier);
    let entered_fut = entered.notified();
    let id1 = delegate.spawn_background(&ctx, req1).await.unwrap();
    entered_fut.await;

    // Second frontier request sees slot saturation and degrades immediately to default.
    let mut req2 = base_req("frontier overflow");
    req2.model_tier = Some(ModelTier::Frontier);
    let out2 = delegate.spawn(&ctx, req2).await.unwrap();
    assert_eq!(out2.summary, "degraded default done");
    assert_eq!(out2.effective_model_tier, Some(ModelTier::Default));
    assert!(out2.frontier_slot_busy);

    let id2 = out2.subagent_id.clone().unwrap();
    let snap2 = hub.snapshot(Some(&id2)).pop().unwrap();
    assert!(snap2.frontier_slot_busy);
    assert_eq!(snap2.effective_model_tier, Some(ModelTier::Default));

    let slice = hub.events_since(0);
    assert!(
        slice.events.iter().any(|ev| {
            ev.subagent_id == id2
                && ev.kind == SubagentLifecycleEventKind::StatusChanged
                && ev.detail.as_deref() == Some("tier_busy:frontier->default")
        }),
        "expected tier_busy:frontier->default lifecycle event, got {:?}",
        slice.events
    );

    release.notify_waiters();
    let wait_res = hub
        .wait_for(Some(&id1), Duration::from_secs(5), false)
        .await
        .unwrap();
    assert!(wait_res.completed);
    let out1 = wait_res.subagents[0].outcome.as_ref().unwrap();
    assert_eq!(out1.effective_model_tier, Some(ModelTier::Frontier));
    assert!(!out1.frontier_slot_busy);
}

#[tokio::test]
async fn m11_sticky_resume_default_off_lock_conflict_head_integrity_and_lineage_replay() {
    let ws = TempDir::new().unwrap();
    let logs_dir = ws.path().join("subagent_logs");
    let dir_a = ws.path().join("work_a");
    let dir_b = ws.path().join("work_b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let ctx = make_tool_ctx(ws.path());

    // 1. Default OFF rejects resume_subagent_id with SafetyViolation.
    let off_llm = Arc::new(MockLlmProvider::new("off-mock"));
    let del_off = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(NativeSubagentRuntime::new(off_llm, Arc::clone(&reg))),
    );
    let mut r_off = base_req("resume disabled");
    r_off.resume_subagent_id = Some("sub-worker-1".to_owned());
    let err_off = del_off.spawn(&ctx, r_off).await.unwrap_err();
    assert!(matches!(err_off, CoreError::SafetyViolation(_)));

    // 2. Enabled sticky resume persists events.jsonl + meta.json and replays lineage + work_dir.
    let llm = Arc::new(MockLlmProvider::new("resume-mock"));
    llm.push_text("turn 1 findings");
    llm.push_text("turn 2 resumed findings");
    llm.push_text("turn 3 override findings");

    let seen_tiers = Arc::new(Mutex::new(Vec::new()));
    let seen_wds = Arc::new(Mutex::new(Vec::new()));
    let spy = Arc::new(TierSpyPlugin::new(
        Arc::clone(&seen_tiers),
        Arc::clone(&seen_wds),
    ));

    let rt = NativeSubagentRuntime::new(llm.clone(), reg)
        .with_subagent_logs_dir(&logs_dir)
        .with_base_plugins(vec![spy]);
    let del = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_sticky_resume_enabled(true),
    );

    let mut r1 = base_req("first turn task");
    r1.work_dir = Some(dir_a.to_string_lossy().into_owned());
    let out1 = del.spawn(&ctx, r1).await.unwrap();
    let sub_id = out1.subagent_id.clone().unwrap();
    let sub_log_path = logs_dir.join(&sub_id).join("events.jsonl");
    assert!(sub_log_path.is_file());
    assert!(logs_dir.join(&sub_id).join("meta.json").is_file());

    // 3. Lock conflict fail-closed while another writer holds SessionWriteLock.
    {
        let held_lock_log = JsonlTreeEventLog::open_exclusive(
            &sub_log_path,
            SessionOwnerInfo::current("other-holder", Some(&sub_id)),
        )
        .unwrap();
        let mut r_conflict = base_req("should conflict");
        r_conflict.resume_subagent_id = Some(sub_id.clone());
        let conflict_err = del.spawn(&ctx, r_conflict).await.unwrap_err();
        assert!(
            matches!(conflict_err, CoreError::Conflict(_)),
            "expected Conflict, got {conflict_err:?}"
        );
        drop(held_lock_log);
    }

    // 4. Turn 2 resumes sub_id without explicit work_dir -> reuses dir_a and replays Turn 1.
    let mut r2 = base_req("second turn task");
    r2.resume_subagent_id = Some(sub_id.clone());
    let out2 = del.spawn(&ctx, r2).await.unwrap();
    assert_eq!(out2.subagent_id.as_deref(), Some(sub_id.as_str()));
    assert_eq!(out2.summary, "turn 2 resumed findings");

    let recorded = llm.recorded_requests();
    assert_eq!(recorded.len(), 2);
    let turn2_msgs = &recorded[1].messages;
    assert_eq!(turn2_msgs.len(), 3);
    assert_eq!(turn2_msgs[0].role, Role::User);
    assert!(turn2_msgs[0].content.contains("first turn task"));
    assert_eq!(turn2_msgs[1].role, Role::Assistant);
    assert_eq!(turn2_msgs[1].content, "turn 1 findings");
    assert_eq!(turn2_msgs[2].role, Role::User);
    assert!(turn2_msgs[2].content.contains("second turn task"));

    // 5. Turn 3 resumes sub_id WITH explicit work_dir_b -> overrides persisted dir_a.
    let mut r3 = base_req("third turn task");
    r3.resume_subagent_id = Some(sub_id.clone());
    r3.work_dir = Some(dir_b.to_string_lossy().into_owned());
    let out3 = del.spawn(&ctx, r3).await.unwrap();
    assert_eq!(out3.summary, "turn 3 override findings");

    let canon_a = std::fs::canonicalize(&dir_a).unwrap();
    let canon_b = std::fs::canonicalize(&dir_b).unwrap();
    assert_eq!(*seen_wds.lock().unwrap(), vec![canon_a.clone(), canon_a, canon_b]);

    // 6. Corrupt .head sidecar fails closed.
    let corrupt_dir = logs_dir.join("corrupt-worker");
    std::fs::create_dir_all(&corrupt_dir).unwrap();
    std::fs::write(corrupt_dir.join("events.jsonl"), "").unwrap();
    std::fs::write(corrupt_dir.join("events.jsonl.head"), "{not valid json").unwrap();
    let mut r_corrupt = base_req("corrupt head");
    r_corrupt.resume_subagent_id = Some("corrupt-worker".to_owned());
    let corrupt_err = del.spawn(&ctx, r_corrupt).await.unwrap_err();
    assert!(
        matches!(corrupt_err, CoreError::EventLog(_)),
        "expected EventLog error on corrupt .head, got {corrupt_err:?}"
    );
}

#[tokio::test]
async fn m11_hypothesis_branching_default_off_cap_3_and_cancel_siblings_on_success() {
    let ws = TempDir::new().unwrap();
    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let ctx = make_tool_ctx(ws.path());

    // 1. Default OFF rejects branch_group_id with SafetyViolation.
    let off_llm = Arc::new(MockLlmProvider::new("branch-off"));
    let del_off = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(NativeSubagentRuntime::new(off_llm, Arc::clone(&reg))),
    );
    let mut r_off = base_req("branch disabled");
    r_off.branch_group_id = Some("grp-off".to_owned());
    let err_off = del_off.spawn(&ctx, r_off).await.unwrap_err();
    assert!(matches!(err_off, CoreError::SafetyViolation(_)));

    // 2. Hard cap <= 3 active branches per group + automatic sibling cancellation on success.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let slow_llm = Arc::new(BarrierLlm {
        id: "slow-branch".to_owned(),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        response_text: "slow done".to_owned(),
    });
    let fast_llm = Arc::new(MockLlmProvider::new("fast-winner"));
    fast_llm.push_text("winner done");

    let rt = NativeSubagentRuntime::new(slow_llm, reg).with_tier_llm(ModelTier::Fast, fast_llm);
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_hypothesis_branching_enabled(true)
            .with_max_active_branches_per_group(99), // must hard-clamp to 3
    );
    let hub = plugin.comm_hub();
    let del = plugin.subagent_delegate();

    // Launch 2 slow branches in "grp-win".
    let mut b1 = base_req("branch 1 slow");
    b1.branch_group_id = Some("grp-win".to_owned());
    let id1 = del.spawn_background(&ctx, b1).await.unwrap();

    let mut b2 = base_req("branch 2 slow");
    b2.branch_group_id = Some("grp-win".to_owned());
    let id2 = del.spawn_background(&ctx, b2).await.unwrap();

    // Wait briefly so b1 & b2 attach their Native transports, then test cap=3 with another group.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Also launch 3rd slow branch in "grp-win" to hit cap=3, verify 4th is rejected!
    let mut b3_cap = base_req("branch 3 slow");
    b3_cap.branch_group_id = Some("grp-win".to_owned());
    let id3 = del.spawn_background(&ctx, b3_cap).await.unwrap();

    let mut b4_over = base_req("branch 4 rejected");
    b4_over.branch_group_id = Some("grp-win".to_owned());
    let cap_err = del.spawn_background(&ctx, b4_over).await.unwrap_err();
    assert!(
        matches!(cap_err, CoreError::SafetyViolation(_)),
        "expected SafetyViolation on 4th active branch, got {cap_err:?}"
    );

    // Cancel id3 manually so we can launch a fast winner branch in "grp-win" with cancel_siblings_on_success=true.
    assert_eq!(hub.cancel_subagent(&id3), Some(id3.clone()));
    let w3 = hub
        .wait_for(Some(&id3), Duration::from_secs(5), false)
        .await
        .unwrap();
    assert_eq!(w3.subagents[0].status, SubagentStatus::Aborted);

    // Now launch fast winner branch with cancel_siblings_on_success = true.
    let mut b_win = base_req("branch winner");
    b_win.model_tier = Some(ModelTier::Fast);
    b_win.branch_group_id = Some("grp-win".to_owned());
    b_win.cancel_siblings_on_success = true;
    let winner_out = del.spawn(&ctx, b_win).await.unwrap();
    let winner_id = winner_out.subagent_id.clone().unwrap();
    assert!(!winner_out.aborted);
    assert_eq!(winner_out.branch_group_id.as_deref(), Some("grp-win"));

    // Wait for slow siblings id1 and id2 to settle as Aborted automatically.
    let wait_all = hub
        .wait_for(None, Duration::from_secs(5), false)
        .await
        .unwrap();
    assert!(wait_all.completed);
    let snap1 = hub.snapshot(Some(&id1)).pop().unwrap();
    let snap2 = hub.snapshot(Some(&id2)).pop().unwrap();
    assert_eq!(snap1.status, SubagentStatus::Aborted);
    assert_eq!(snap2.status, SubagentStatus::Aborted);
    assert!(snap1.outcome.as_ref().is_some_and(|o| o.aborted));
    assert!(snap2.outcome.as_ref().is_some_and(|o| o.aborted));

    let expected_detail = format!("branch_group_converged:grp-win:winner={winner_id}");
    let events = hub.events_since(0).events;
    for sib in [&id1, &id2] {
        assert!(
            events.iter().any(|ev| {
                ev.subagent_id == *sib
                    && ev.kind == SubagentLifecycleEventKind::Aborted
                    && ev.detail.as_deref() == Some(expected_detail.as_str())
            }),
            "expected convergence Aborted event for {sib} with detail '{expected_detail}'"
        );
    }
}

#[tokio::test]
async fn m11_default_tier_llm_override_is_consumed_for_none_default_and_fallback() {
    let ws = TempDir::new().unwrap();
    let base_llm = Arc::new(MockLlmProvider::new("base-mock"));
    base_llm.push_text("should not be used");

    let tier_default_llm = Arc::new(MockLlmProvider::new("tier-default-mock"));
    tier_default_llm.push_text("from tier default (none)");
    tier_default_llm.push_text("from tier default (explicit)");
    tier_default_llm.push_text("from tier default (fast fallback)");

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(base_llm.clone(), reg)
        .with_tier_llm(ModelTier::Default, tier_default_llm.clone());
    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default().with_native_runtime(rt),
    );
    let ctx = make_tool_ctx(ws.path());

    // 1. Omitted model_tier (`None`) consumes `tier_llms[Default]`.
    let out_none = delegate.spawn(&ctx, base_req("none tier")).await.unwrap();
    assert_eq!(out_none.summary, "from tier default (none)");
    assert_eq!(out_none.effective_model_tier, Some(ModelTier::Default));

    // 2. Explicit `ModelTier::Default` consumes `tier_llms[Default]`.
    let mut r_def = base_req("explicit default tier");
    r_def.model_tier = Some(ModelTier::Default);
    let out_def = delegate.spawn(&ctx, r_def).await.unwrap();
    assert_eq!(out_def.summary, "from tier default (explicit)");
    assert_eq!(out_def.effective_model_tier, Some(ModelTier::Default));

    // 3. Unconfigured `ModelTier::Fast` falls back to `tier_llms[Default]`.
    let mut r_fast = base_req("unconfigured fast tier");
    r_fast.model_tier = Some(ModelTier::Fast);
    let out_fast = delegate.spawn(&ctx, r_fast).await.unwrap();
    assert_eq!(out_fast.summary, "from tier default (fast fallback)");
    assert_eq!(out_fast.effective_model_tier, Some(ModelTier::Default));

    assert_eq!(tier_default_llm.request_count(), 3);
    assert_eq!(base_llm.request_count(), 0);
}

#[tokio::test]
async fn m11_unconfigured_frontier_does_not_consume_frontier_slots_under_concurrency() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ConcurrentCountBarrierLlm {
        in_flight: Arc<AtomicUsize>,
        target: usize,
        all_entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait]
    impl LlmProvider for ConcurrentCountBarrierLlm {
        fn provider_id(&self) -> &str {
            "concurrent-default"
        }

        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            if now >= self.target {
                self.all_entered.notify_waiters();
            }
            self.release.notified().await;
            Ok(LlmResponse {
                model: "concurrent-default".to_owned(),
                content: "concurrent default ok".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 5,
                    output_tokens: 5,
                    ..Default::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let ws = TempDir::new().unwrap();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let all_entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let default_llm = Arc::new(ConcurrentCountBarrierLlm {
        in_flight: Arc::clone(&in_flight),
        target: 3,
        all_entered: Arc::clone(&all_entered),
        release: Arc::clone(&release),
    });

    // No ModelTier::Frontier configured in tier_llms, and max_frontier_slots = 1.
    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(default_llm, reg);
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_max_frontier_slots(1)
            .with_max_concurrent_workers(4),
    );
    let hub = plugin.comm_hub();
    let delegate = plugin.subagent_delegate();
    let ctx = make_tool_ctx(ws.path());

    let entered_fut = all_entered.notified();
    let mut ids = Vec::with_capacity(3);
    for i in 0..3 {
        let mut req = base_req(&format!("unconfigured frontier {i}"));
        req.model_tier = Some(ModelTier::Frontier);
        ids.push(delegate.spawn_background(&ctx, req).await.unwrap());
    }
    tokio::time::timeout(Duration::from_secs(5), entered_fut)
        .await
        .expect("all 3 concurrent spawns should run simultaneously on default");
    release.notify_waiters();

    let wait_res = hub
        .wait_for(None, Duration::from_secs(5), false)
        .await
        .unwrap();
    assert!(wait_res.completed);
    assert_eq!(in_flight.load(Ordering::SeqCst), 3);

    for id in &ids {
        let snap = hub.snapshot(Some(id)).pop().unwrap();
        assert_eq!(snap.status, SubagentStatus::Completed);
        assert_eq!(snap.effective_model_tier, Some(ModelTier::Default));
        assert!(
            !snap.frontier_slot_busy,
            "unconfigured Frontier must not mark frontier_slot_busy for {id}"
        );
        let outcome = snap.outcome.unwrap();
        assert_eq!(outcome.effective_model_tier, Some(ModelTier::Default));
        assert!(!outcome.frontier_slot_busy);
    }

    let slice = hub.events_since(0);
    assert!(
        !slice
            .events
            .iter()
            .any(|ev| ev.detail.as_deref() == Some("tier_busy:frontier->default")),
        "unconfigured Frontier must not emit tier_busy:frontier->default"
    );
}

#[tokio::test]
async fn m11_sticky_resume_disabled_rejects_even_with_subagent_logs_dir() {
    let ws = TempDir::new().unwrap();
    let logs_dir = ws.path().join("subagents");
    let llm = Arc::new(MockLlmProvider::new("mock"));
    llm.push_text("should not run");

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let rt = NativeSubagentRuntime::new(llm, reg).with_subagent_logs_dir(&logs_dir);
    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_sticky_resume_enabled(false),
    );
    let ctx = make_tool_ctx(ws.path());

    let mut req = base_req("resume attempt while disabled");
    req.resume_subagent_id = Some("worker-01".to_owned());
    let err = delegate.spawn(&ctx, req).await.unwrap_err();
    assert!(
        matches!(err, CoreError::SafetyViolation(ref msg) if msg.contains("sticky resume is disabled")),
        "expected SafetyViolation even when subagent_logs_dir is set, got {err:?}"
    );
}

#[tokio::test]
async fn m11_sticky_resume_prior_history_participates_in_compaction() {
    struct SummaryPlugin(PluginMetadata);

    #[async_trait]
    impl HarnessPlugin for SummaryPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.0
        }

        async fn pre_compact(
            &self,
            _ctx: &PluginContext,
            compact_ctx: &mut qioqio_core::CompactContext,
        ) -> CoreResult<HookDecision> {
            let has_prior = compact_ctx
                .messages
                .iter()
                .any(|m| m.content.contains("STAGE1_FOOTHOLD_TOKEN"));
            compact_ctx.compacted_summary = Some(if has_prior {
                "Compacted STAGE1_FOOTHOLD_TOKEN preserved".to_owned()
            } else {
                "MISSING_PRIOR".to_owned()
            });
            Ok(HookDecision::Continue)
        }
    }

    let ws = TempDir::new().unwrap();
    let logs_dir = ws.path().join("subagents");
    let llm = Arc::new(MockLlmProvider::new("resume-compact-mock"));
    llm.push_text("STAGE1_FOOTHOLD_TOKEN verified on target host ".repeat(12));
    llm.push_text("stage 2 completed");

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let summary_plugin: Arc<dyn HarnessPlugin> = Arc::new(SummaryPlugin(PluginMetadata {
        id: "test-resume-compactor".to_owned(),
        name: "test-resume-compactor".to_owned(),
        version: "0.1.0".to_owned(),
        durability: Durability::Capability,
        description: "verifies prior history reaches pre_compact".to_owned(),
    }));
    let rt = NativeSubagentRuntime::new(llm.clone(), reg)
        .with_subagent_logs_dir(&logs_dir)
        .with_base_plugins(vec![summary_plugin])
        .with_engine_config(qioqio_core::EngineConfig {
            compaction_token_threshold: Some(40),
            compaction_keep_recent: 1,
            compaction_target_tokens: 64,
            ..Default::default()
        });
    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(rt)
            .with_sticky_resume_enabled(true),
    );
    let ctx = make_tool_ctx(ws.path());

    // Turn 1 establishes foothold and persists into subagents/<id>/events.jsonl.
    let first = delegate
        .spawn(&ctx, base_req("Stage 1 recon"))
        .await
        .unwrap();

    // Turn 2 resumes with tight compaction threshold: prior history must trigger compaction
    // and be summarized into the LLM request rather than silently dropped.
    assert!(first.subagent_id.is_some());
    let mut resume_req = base_req("Stage 2 follow-up");
    resume_req.resume_subagent_id = first.subagent_id.clone();
    let second = delegate.spawn(&ctx, resume_req).await.unwrap();
    assert_eq!(second.summary, "stage 2 completed");

    let recorded = llm.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert!(
        recorded[1].messages.iter().any(|m| {
            m.role == qioqio_core::Role::System
                && m.content
                    .contains("Compacted STAGE1_FOOTHOLD_TOKEN preserved")
        }),
        "resumed turn must compact prior history instead of dropping it; got {:?}",
        recorded[1].messages
    );
}

#[test]
fn m11_subagent_scope_allows_asset_search_and_asset_write() {
    let static_tools = super::delegate::scope::static_search_allowed_tools();
    let exec_tools = super::delegate::scope::compile_exec_allowed_tools();
    assert!(static_tools.contains("asset_search"));
    assert!(!static_tools.contains("asset_write"));
    assert!(exec_tools.contains("asset_search"));
    assert!(exec_tools.contains("asset_write"));
}

#[tokio::test]
async fn m11_branch_dead_end_opt_out_preserves_siblings_and_converged_cancels() {
    use super::comm::{SubagentCommHub, SubagentMessageKind, SubagentStatus};
    use qioqio_tools::SubagentOutcome;
    let hub = Arc::new(SubagentCommHub::new(true, true, None));
    hub.pre_register_branch_pending(
        "br-a".into(),
        "worker".into(),
        "native".into(),
        "hyp A".into(),
        Some("grp-1".into()),
        true,
        3,
    )
    .unwrap();
    hub.pre_register_branch_pending(
        "br-b".into(),
        "worker".into(),
        "native".into(),
        "hyp B".into(),
        Some("grp-1".into()),
        true,
        3,
    )
    .unwrap();
    // Branch A reports dead_end before clean exit -> Branch B must stay Running.
    hub.send_to_leader("br-a", "worker", SubagentMessageKind::DeadEnd, "hypothesis falsified")
        .await
        .unwrap();
    hub.finish(
        "br-a",
        SubagentStatus::Completed,
        Some(SubagentOutcome {
            summary: "no finding".into(),
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: 1,
            used_tokens: 10,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: Some("br-a".into()),
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: Some("grp-1".into()),
        }),
    );
    let snap_b = hub.snapshot(Some("br-b")).pop().unwrap();
    assert_eq!(snap_b.status, SubagentStatus::Running);

    // Register Branch C; when Branch B signals Converged, Branch C is cancelled immediately.
    hub.pre_register_branch_pending(
        "br-c".into(),
        "worker".into(),
        "native".into(),
        "hyp C".into(),
        Some("grp-1".into()),
        true,
        3,
    )
    .unwrap();
    hub.send_to_leader("br-b", "worker", SubagentMessageKind::Converged, "breakthrough")
        .await
        .unwrap();
    let events = hub.events_since(0).events;
    assert!(events.iter().any(|ev| {
        ev.subagent_id == "br-c"
            && ev.detail
                .as_deref()
                .is_some_and(|d| d.contains("branch_group_converged:grp-1:winner=br-b"))
    }));
}

#[tokio::test]
async fn m11_unlimited_parent_allows_unlimited_default_and_explicit_child_budget_with_resumable_handoff()
{
    let ws = TempDir::new().unwrap();
    let logs_dir = ws.path().join("subagents");
    let llm = Arc::new(MockLlmProvider::new("subagent-budget-handoff-mock"));
    // Step 1 makes a read tool call so step 2 hits max_steps = 1 before producing a final text.
    llm.push_response(qioqio_core::LlmResponse {
        model: "subagent-budget-handoff-mock".to_owned(),
        content: "Checked initial module layout.".to_owned(),
        reasoning_content: None,
        tool_calls: vec![qioqio_core::ToolCallSpec::new(
            qioqio_core::ToolCallId::from_string("c1"),
            "echo_probe",
            serde_json::json!({}),
        )],
        usage: qioqio_core::TokenUsage {
            input_tokens: 100,
            output_tokens: 40,
            ..Default::default()
        },
        finish_reason: qioqio_core::FinishReason::ToolCalls,
        opaque_state: None,
    });
    llm.push_text("unused second step");

    let reg = Arc::new(std::sync::RwLock::new(ToolRegistry::new()));
    let parent_log = Arc::new(qioqio_core::InMemoryEventLog::new());
    let unlimited = qioqio_core::BudgetLimits {
        max_steps: 0,
        max_tokens: 0,
        max_wall_secs: 0,
    };
    let parent_session: Arc<dyn qioqio_core::SessionState> =
        Arc::new(qioqio_core::DefaultSessionState::new(
            SessionId::new(),
            parent_log,
            unlimited,
            Vec::new(),
        ));
    let cfg = MultiAgentOrchestratorConfig {
        default_budget: unlimited,
        ..Default::default()
    };

    let rt = NativeSubagentRuntime::new(llm, reg).with_subagent_logs_dir(&logs_dir);
    let delegate = OrchestratorSubagentDelegate::new(
        cfg,
        Arc::new(ExecutorRegistry::new()),
        Arc::new(InMemoryBlackboardStore::new()),
        OrchestratorRuntimeOptions::default()
            .with_parent_session(parent_session)
            .with_subagent_max_steps(0)
            .with_default_hypothesis_timeout_secs(0)
            .with_sticky_resume_enabled(true)
            .with_native_runtime(rt),
    );
    let ctx = make_tool_ctx(ws.path());

    // Explicitly budgeted child stops cleanly on its own 1-step cap and emits a resumable handoff
    // directive with `resume_subagent_id` for the parent to ask the user before resuming.
    let mut req = base_req("Audit authentication module with explicit 1-step budget");
    req.max_steps = Some(1);
    req.max_tokens = Some(500_000);
    req.max_wall_secs = None;
    req.compaction_max_tokens = Some(64_000);

    let outcome = delegate.spawn(&ctx, req).await.unwrap();
    assert!(outcome.aborted);
    let sid = outcome.subagent_id.as_deref().expect("subagent_id persisted");
    assert!(
        outcome.summary.contains("[Subagent Budget Handoff — Resumable]"),
        "expected resumable budget handoff directive: {}",
        outcome.summary
    );
    assert!(
        outcome
            .summary
            .contains(&format!("resume_subagent_id=\"{sid}\"")),
        "expected resume_subagent_id pointer in handoff: {}",
        outcome.summary
    );
}

