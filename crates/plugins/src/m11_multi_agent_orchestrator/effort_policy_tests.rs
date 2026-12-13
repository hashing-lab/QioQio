use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk, ModelCallNext, ReasoningEffort, TokenUsage, ToolCallId, ToolCallSpec, ToolSpec,
};
use qioqio_llm::{
    PrefixStabilityGuard, ReasoningCallHook, ReasoningGuardTier, ReasoningPhaseGuardConfig,
    ReasoningPhaseGuardProvider, ReasoningPhaseLimits, RoleBudgetTokens, SalvageTrigger,
    current_reasoning_guard_tier,
};
use serde_json::json;

use super::*;

fn sample_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new("read", "read a file", BTreeMap::new()),
        ToolSpec::new("write", "write a file", BTreeMap::new()),
        ToolSpec::new("exec", "run a command", BTreeMap::new()),
        ToolSpec::new("deferred_tool", "deferred only", BTreeMap::new()).with_deferred(true),
    ]
}

fn sample_request() -> LlmRequest {
    LlmRequest {
        model: "model-x".to_owned(),
        static_system_prefix: "FROZEN_STATIC_PREFIX_EPOCH_0".to_owned(),
        messages: vec![ChatMessage::user("inspect target workspace")],
        tools: sample_tools(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

fn tool_call_response(names: &[&str]) -> LlmResponse {
    LlmResponse {
        model: "model-x".to_owned(),
        content: String::new(),
        reasoning_content: None,
        tool_calls: names
            .iter()
            .enumerate()
            .map(|(i, name)| ToolCallSpec::new(ToolCallId::from(format!("c{i}")), *name, json!({})))
            .collect(),
        usage: TokenUsage {
            input_tokens: 120,
            output_tokens: 24,
            cached_tokens: 96,
            cache_creation_tokens: 0,
            reasoning_tokens: 10,
        },
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }
}

fn glm_style_config() -> EffortPolicyConfig {
    EffortPolicyConfig {
        role_efforts: RoleEffortPolicy {
            probe: Some(ReasoningEffort::Medium),
            focus: Some(ReasoningEffort::Medium),
            wrapup: Some(ReasoningEffort::Low),
            synthesizer: Some(ReasoningEffort::High),
        },
        focus_escalate_after_distinct_steps: 4,
        focus_escalate_to: ReasoningEffort::High,
        escalation_min_hold_turns: 3,
        malformed_tool_retry: 1,
        malformed_tool_sticky_turns: 2,
        thinking_budget_tokens: RoleBudgetTokens {
            probe: None,
            focus: None,
            wrapup: Some(1_024),
            synthesizer: None,
        },
    }
}

#[derive(Debug)]
struct RecordedCall {
    effort: Option<ReasoningEffort>,
    guard_tier: Option<ReasoningGuardTier>,
    double_salvage_suppressed: bool,
    last_message: String,
}

/// Scripted mock provider recording each request and active task-local metadata.
struct ScriptedProvider {
    responses: Mutex<VecDeque<LlmResponse>>,
    recorded: Mutex<Vec<RecordedCall>>,
}

impl ScriptedProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<RecordedCall> {
        self.recorded.lock().unwrap().iter().map(|c| RecordedCall {
            effort: c.effort,
            guard_tier: c.guard_tier,
            double_salvage_suppressed: c.double_salvage_suppressed,
            last_message: c.last_message.clone(),
        }).collect()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn provider_id(&self) -> &str {
        "scripted-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.recorded.lock().unwrap().push(RecordedCall {
            effort: request.reasoning_effort,
            guard_tier: current_reasoning_guard_tier(),
            double_salvage_suppressed: is_double_salvage_suppressed(),
            last_message: request
                .messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default(),
        });
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted response available"))
    }
}

/// Streaming mock provider emitting scripted chunk sequences to exercise `ReasoningPhaseGuardProvider`.
struct ScriptedStreamProvider {
    streams: Mutex<VecDeque<Vec<LlmStreamChunk>>>,
    efforts: Mutex<Vec<Option<ReasoningEffort>>>,
    suppressed_flags: Mutex<Vec<bool>>,
}

impl ScriptedStreamProvider {
    fn new(streams: Vec<Vec<LlmStreamChunk>>) -> Self {
        Self {
            streams: Mutex::new(streams.into()),
            efforts: Mutex::new(Vec::new()),
            suppressed_flags: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl LlmProvider for ScriptedStreamProvider {
    fn provider_id(&self) -> &str {
        "scripted-stream-mock"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        unreachable!("test uses stream()")
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        self.efforts.lock().unwrap().push(request.reasoning_effort);
        self.suppressed_flags
            .lock()
            .unwrap()
            .push(is_double_salvage_suppressed());
        let chunks = self
            .streams
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted stream available");
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            for chunk in chunks {
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

async fn drain_stream_to_response(mut stream: LlmStream) -> CoreResult<LlmResponse> {
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item? {
            final_resp = Some(resp);
        }
    }
    Ok(final_resp.expect("stream terminated with Done"))
}

#[test]
fn d9_defaults_disable_escalation_malformed_retry_role_efforts_and_budgets() {
    let cfg = EffortPolicyConfig::default();
    assert!(cfg.role_efforts.is_empty());
    assert_eq!(cfg.focus_escalate_after_distinct_steps, 0);
    assert_eq!(cfg.focus_escalate_to, ReasoningEffort::High);
    assert_eq!(cfg.malformed_tool_retry, 0);
    assert!(cfg.thinking_budget_tokens.is_empty());
    assert!(!cfg.is_escalation_enabled());
    assert!(!cfg.is_malformed_retry_enabled());

    let ctrl = WorkerEffortController::new(cfg, FrontierInferenceProfiles::default(), None);
    let probe = ctrl.resolve_turn(InferenceRole::Probe, 0);
    assert_eq!(probe.guard_tier, ReasoningGuardTier::Probe);
    assert_eq!(probe.effort, ReasoningEffort::Low);
    assert_eq!(probe.budget_tokens, None);
    assert!(!probe.escalated_active);

    // Even after 20 distinct steps without delta, default config never escalates.
    let focus = ctrl.resolve_turn(InferenceRole::Focus, 20);
    assert_eq!(focus.guard_tier, ReasoningGuardTier::Focus);
    assert_eq!(focus.effort, ReasoningEffort::Medium);
    assert!(!focus.escalated_active);

    // Default config never authorizes malformed-tool retries.
    assert_eq!(ctrl.can_retry_malformed(false), None);
    assert_eq!(ctrl.can_retry_malformed(true), None);
}

#[test]
fn serde_round_trip_and_deny_unknown_fields() {
    let cfg = glm_style_config();
    let encoded = serde_json::to_string(&cfg).expect("serialize EffortPolicyConfig");
    let decoded: EffortPolicyConfig =
        serde_json::from_str(&encoded).expect("deserialize EffortPolicyConfig");
    assert_eq!(decoded, cfg);

    let bad_cfg: Result<EffortPolicyConfig, _> =
        serde_json::from_str(r#"{"unknown_policy_key": 1}"#);
    assert!(bad_cfg.is_err());

    let bad_roles: Result<RoleEffortPolicy, _> =
        serde_json::from_str(r#"{"bogus_role": "high"}"#);
    assert!(bad_roles.is_err());
}

#[test]
fn stagnation_escalation_with_hysteresis_holds_across_delta_and_never_oscillates() {
    // §4.4: stays Medium on steps 1..3, escalates to High at step 4 (no delta), stays High on
    // steps 5 & 6 EVEN IF a ledger delta occurs on step 5 (3-turn minimum hold!), drops back to
    // Medium once hold finishes (step 7), and never re-escalates within the same worker.
    let ctrl = WorkerEffortController::new(
        glm_style_config(),
        FrontierInferenceProfiles::default(),
        None,
    );

    // Probe stays Medium and never triggers Focus stagnation escalation.
    let p = ctrl.resolve_turn(InferenceRole::Probe, 10);
    assert_eq!(p.guard_tier, ReasoningGuardTier::Probe);
    assert_eq!(p.effort, ReasoningEffort::Medium);
    assert!(!p.escalated_active);

    // Focus steps 1..3: below threshold (4) -> Medium.
    for distinct in [1usize, 2, 3] {
        let d = ctrl.resolve_turn(InferenceRole::Focus, distinct);
        assert_eq!(d.guard_tier, ReasoningGuardTier::Focus);
        assert_eq!(d.effort, ReasoningEffort::Medium);
        assert!(!d.escalated_active);
    }

    // Focus step 4: distinct_steps_since_delta == 4 -> escalate to High (hold turn 1 of 3).
    let step4 = ctrl.resolve_turn(InferenceRole::Focus, 4);
    assert_eq!(step4.effort, ReasoningEffort::High);
    assert!(step4.escalated_active);
    assert!(ctrl.snapshot().already_escalated_this_worker);
    assert_eq!(ctrl.snapshot().escalation_hold_left, 2);

    // Step 5: positive ledger delta arrives! Hysteresis MUST keep High (hold turn 2 of 3).
    ctrl.record_ledger_delta();
    assert_eq!(ctrl.snapshot().ledger_deltas_recorded, 1);
    let step5 = ctrl.resolve_turn(InferenceRole::Focus, 0);
    assert_eq!(step5.effort, ReasoningEffort::High);
    assert!(step5.escalated_active);
    assert_eq!(ctrl.snapshot().escalation_hold_left, 1);

    // Step 6: still inside 3-turn hold -> High (hold turn 3 of 3).
    let step6 = ctrl.resolve_turn(InferenceRole::Focus, 1);
    assert_eq!(step6.effort, ReasoningEffort::High);
    assert!(step6.escalated_active);
    assert_eq!(ctrl.snapshot().escalation_hold_left, 0);

    // Step 7: hold expired -> drops back cleanly to Medium.
    let step7 = ctrl.resolve_turn(InferenceRole::Focus, 2);
    assert_eq!(step7.effort, ReasoningEffort::Medium);
    assert!(!step7.escalated_active);

    // Later stagnation in the same worker MUST NOT oscillate back to High.
    for distinct in [4usize, 5, 8] {
        let later = ctrl.resolve_turn(InferenceRole::Focus, distinct);
        assert_eq!(later.effort, ReasoningEffort::Medium);
        assert!(!later.escalated_active);
    }
}

#[test]
fn annealing_override_takes_precedence_over_d4_escalation_and_wrapup_stays_isolated() {
    // §2.4: annealing override takes highest precedence for Probe/Focus (overrides D4),
    // while WrapUp always uses wrapup effort + wrapup budget and is never escalated.
    let mut cfg = glm_style_config();
    cfg.role_efforts.probe = Some(ReasoningEffort::Low);
    cfg.focus_escalate_after_distinct_steps = 2;
    cfg.focus_escalate_to = ReasoningEffort::Max;

    let ctrl = WorkerEffortController::new(
        cfg.clone(),
        FrontierInferenceProfiles::default(),
        Some(ReasoningEffort::High),
    );

    let probe = ctrl.resolve_turn(InferenceRole::Probe, 0);
    assert_eq!(probe.guard_tier, ReasoningGuardTier::Probe);
    assert_eq!(probe.effort, ReasoningEffort::High);
    assert!(!probe.escalated_active);

    // Even past stagnation threshold with focus_escalate_to = Max, annealing High wins.
    let focus = ctrl.resolve_turn(InferenceRole::Focus, 10);
    assert_eq!(focus.guard_tier, ReasoningGuardTier::Focus);
    assert_eq!(focus.effort, ReasoningEffort::High);
    assert!(!focus.escalated_active);
    assert!(!ctrl.snapshot().already_escalated_this_worker);

    // WrapUp always resolves WrapUp tier + Low + wrapup budget_tokens (never High).
    let wrapup = ctrl.resolve_turn(InferenceRole::WrapUp, 10);
    assert_eq!(wrapup.guard_tier, ReasoningGuardTier::WrapUp);
    assert_eq!(wrapup.effort, ReasoningEffort::Low);
    assert_eq!(wrapup.budget_tokens, Some(1_024));
    assert!(!wrapup.escalated_active);

    // Synthesizer helper resolves explicit Synthesizer tier + High without worker escalation.
    let synth = resolve_synthesizer_decision(&cfg, ReasoningEffort::Medium);
    assert_eq!(synth.guard_tier, ReasoningGuardTier::Synthesizer);
    assert_eq!(synth.effort, ReasoningEffort::High);
    assert_eq!(synth.budget_tokens, None);
    assert!(!synth.escalated_active);
}

#[test]
fn wrapup_never_escalates_and_never_drains_active_hold_or_sticky_windows() {
    let ctrl = WorkerEffortController::new(
        glm_style_config(),
        FrontierInferenceProfiles::default(),
        None,
    );

    // Trigger Focus escalation (hold_left = 2) and malformed sticky boost (sticky_left = 2).
    let esc = ctrl.resolve_turn(InferenceRole::Focus, 4);
    assert_eq!(esc.effort, ReasoningEffort::High);
    assert_eq!(ctrl.can_retry_malformed(false), Some(ReasoningEffort::Max));
    assert_eq!(ctrl.snapshot().escalation_hold_left, 2);
    assert_eq!(ctrl.snapshot().malformed_sticky_left, 2);

    // WrapUp resolves Low + wrapup budget and leaves hold/sticky untouched; refuses retries.
    let wrapup = ctrl.resolve_turn(InferenceRole::WrapUp, 10);
    assert_eq!(wrapup.guard_tier, ReasoningGuardTier::WrapUp);
    assert_eq!(wrapup.effort, ReasoningEffort::Low);
    assert_eq!(wrapup.budget_tokens, Some(1_024));
    assert!(!wrapup.escalated_active);
    assert_eq!(ctrl.snapshot().escalation_hold_left, 2);
    assert_eq!(ctrl.snapshot().malformed_sticky_left, 2);
    assert_eq!(ctrl.can_retry_malformed(false), None);
}

#[test]
fn step_up_effort_and_unregistered_tool_helpers() {
    assert_eq!(step_up_effort(ReasoningEffort::Zero), ReasoningEffort::Low);
    assert_eq!(step_up_effort(ReasoningEffort::Minimal), ReasoningEffort::Low);
    assert_eq!(step_up_effort(ReasoningEffort::Low), ReasoningEffort::Medium);
    assert_eq!(step_up_effort(ReasoningEffort::Medium), ReasoningEffort::High);
    assert_eq!(step_up_effort(ReasoningEffort::High), ReasoningEffort::Max);
    assert_eq!(step_up_effort(ReasoningEffort::Max), ReasoningEffort::Max);

    let visible = vec!["read".to_owned(), "write".to_owned(), "exec".to_owned()];
    let mixed = tool_call_response(&["read", "bad_a", "exec", "bad_a", "bad_b", ""]);
    assert_eq!(
        find_unregistered_tool_names(&mixed, &visible),
        vec!["bad_a".to_owned(), "bad_b".to_owned(), String::new()]
    );
    assert!(find_unregistered_tool_names(&tool_call_response(&["read", "exec"]), &visible).is_empty());
    assert!(find_unregistered_tool_names(&mixed, &[]).is_empty());

    let tail = format_malformed_tool_retry_tail(&["bad_a".to_owned(), String::new()], &visible);
    assert!(tail.starts_with(TOOL_NAME_RECOVERY_TAG));
    assert!(tail.contains("bad_a"));
    assert!(tail.contains("<empty>"));
    assert!(tail.contains("[read, write, exec]"));
}

#[tokio::test]
async fn malformed_tool_self_healing_retries_once_elevated_holds_sticky_and_preserves_prefix_epoch_0()
{
    // §4.5 + §4.8: unregistered tool name triggers 1 retry at effort + 1 with exact visible_tools
    // in ephemeral tail, succeeds, holds sticky boost for next 2 turns, then returns to Medium;
    // static_system_prefix & tools stay byte-identical (PrefixStabilityGuard epoch 0).
    let mock = Arc::new(ScriptedProvider::new(vec![
        tool_call_response(&["unregistered_shell"]), // Turn 1 attempt 0 (malformed)
        tool_call_response(&["exec"]),               // Turn 1 retry (healed)
        tool_call_response(&["read"]),               // Turn 2 (sticky 1/2)
        tool_call_response(&["write"]),              // Turn 3 (sticky 2/2)
        tool_call_response(&["exec"]),               // Turn 4 (back to Medium)
    ]));
    let guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&mock) as Arc<dyn LlmProvider>));
    let ctrl = WorkerEffortController::new(
        glm_style_config(),
        FrontierInferenceProfiles::default(),
        None,
    );
    let hook = Arc::new(ReasoningCallHook::default());

    let call_provider = |r: LlmRequest| {
        let g = Arc::clone(&guard);
        async move { g.complete(r).await }
    };

    // Turn 1 (Focus, Medium -> malformed -> retry at High with ephemeral visible_tools tail).
    let mut turn1_req = sample_request();
    turn1_req.visible_tool_mask = Some(BTreeSet::from(["read".to_owned(), "exec".to_owned()]));
    let resp1 = ctrl
        .wrap_model_call_with_policy(
            turn1_req,
            InferenceRole::Focus,
            0,
            Some(&hook),
            call_provider,
        )
        .await
        .expect("turn 1 healed");
    assert_eq!(resp1.tool_calls[0].name, "exec");
    assert_eq!(ctrl.snapshot().malformed_sticky_left, 2);
    assert_eq!(ctrl.snapshot().total_malformed_retries, 1);

    // Turn 2 (sticky 1/2 -> High) and Turn 3 (sticky 2/2 -> High), then Turn 4 (-> Medium).
    for (role, distinct) in [
        (InferenceRole::Focus, 1),
        (InferenceRole::Probe, 0),
        (InferenceRole::Focus, 2),
    ] {
        let resp = ctrl
            .wrap_model_call_with_policy(
                sample_request(),
                role,
                distinct,
                Some(&hook),
                call_provider,
            )
            .await
            .expect("subsequent turn succeeds");
        assert!(!resp.tool_calls.is_empty());
    }

    let calls = mock.recorded();
    assert_eq!(calls.len(), 5);
    // Turn 1 primary: Medium, Focus tier, no recovery tag.
    assert_eq!(calls[0].effort, Some(ReasoningEffort::Medium));
    assert_eq!(calls[0].guard_tier, Some(ReasoningGuardTier::Focus));
    assert!(!calls[0].double_salvage_suppressed);
    assert!(!calls[0].last_message.contains(TOOL_NAME_RECOVERY_TAG));

    // Turn 1 retry: High (Medium + 1), Focus tier, ephemeral tail lists ONLY masked visible_tools.
    assert_eq!(calls[1].effort, Some(ReasoningEffort::High));
    assert_eq!(calls[1].guard_tier, Some(ReasoningGuardTier::Focus));
    assert!(!calls[1].double_salvage_suppressed);
    assert!(calls[1].last_message.contains(TOOL_NAME_RECOVERY_TAG));
    assert!(calls[1].last_message.contains("unregistered_shell"));
    assert!(calls[1].last_message.contains("[read, exec]"));
    assert!(!calls[1].last_message.contains("deferred_tool"));
    assert!(!calls[1].last_message.contains("write"));

    // Turn 2 (sticky 1/2): High, Focus tier, clean message without ephemeral recovery tag.
    assert_eq!(calls[2].effort, Some(ReasoningEffort::High));
    assert_eq!(calls[2].guard_tier, Some(ReasoningGuardTier::Focus));
    assert!(!calls[2].last_message.contains(TOOL_NAME_RECOVERY_TAG));

    // Turn 3 (sticky 2/2): High, Probe tier explicitly decoupled from effort!
    assert_eq!(calls[3].effort, Some(ReasoningEffort::High));
    assert_eq!(calls[3].guard_tier, Some(ReasoningGuardTier::Probe));

    // Turn 4 (sticky expired): back to Medium.
    assert_eq!(calls[4].effort, Some(ReasoningEffort::Medium));
    assert_eq!(calls[4].guard_tier, Some(ReasoningGuardTier::Focus));

    // KV-cache prefix stability invariant: epoch == 0 across all 5 requests.
    assert_eq!(guard.epoch(), 0);
    assert!(guard.baseline_hash().is_some());
}

#[tokio::test]
async fn malformed_tool_retry_cap_stops_after_configured_attempts() {
    let mock = Arc::new(ScriptedProvider::new(vec![
        tool_call_response(&["ghost_1"]),
        tool_call_response(&["ghost_2"]),
        tool_call_response(&["exec"]), // must never be consumed
    ]));
    let ctrl = WorkerEffortController::new(
        glm_style_config(),
        FrontierInferenceProfiles::default(),
        None,
    );

    let resp = ctrl
        .wrap_model_call_with_policy(
            sample_request(),
            InferenceRole::Probe,
            0,
            None,
            |r| {
                let m = Arc::clone(&mock);
                async move { m.complete(r).await }
            },
        )
        .await
        .expect("returns retry response once cap hit");

    assert_eq!(resp.tool_calls[0].name, "ghost_2");
    assert_eq!(mock.recorded().len(), 2);
    assert_eq!(ctrl.can_retry_malformed(false), None);
}

#[tokio::test]
async fn salvage_plus_malformed_enforces_single_recovery_cap_and_no_stacked_double_salvage() {
    // §2.4: salvage runs first inside ReasoningPhaseGuardProvider; when the salvaged response
    // still contains an unregistered tool name, at most ONE malformed-tool retry is authorized
    // with effort + 1 and `suppress_salvage = true`, shadowing the worker's hook so worker
    // salvage count stays strictly 1 (no stacked double-salvage).
    let mut cfg = glm_style_config();
    // Even if malformed_tool_retry > 1, a post-salvage call caps malformed retries to 1.
    cfg.malformed_tool_retry = 3;

    let inner = Arc::new(ScriptedStreamProvider::new(vec![
        // Stream 0 (primary Focus Medium): runaway reasoning triggers ReasoningPhaseGuard salvage.
        vec![
            LlmStreamChunk::ReasoningDelta("x".repeat(80)),
            LlmStreamChunk::Done(tool_call_response(&["never_reached"])),
        ],
        // Stream 1 (salvage Minimal): still emits an unregistered tool name!
        vec![LlmStreamChunk::Done(tool_call_response(&["broken_tool"]))],
        // Stream 2 (post-salvage malformed retry at High): even if this stream exceeds the
        // primary reasoning char cap, `scope_suppress_reasoning_salvage` prevents a second
        // `ReasoningPhaseGuard` salvage from stacking, and NO further malformed retry runs (§2.4).
        vec![
            LlmStreamChunk::ReasoningDelta("y".repeat(80)),
            LlmStreamChunk::Done(tool_call_response(&["still_bad_stop"])),
        ],
    ]));

    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
    ));
    let guard_cfg = ReasoningPhaseGuardConfig {
        salvage_settle_delay_ms: 0,
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 50,
            max_reasoning_secs: 0,
        },
        ..Default::default()
    };
    let phase_guard = Arc::new(ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        guard_cfg,
    ));

    let ctrl = WorkerEffortController::new(cfg, FrontierInferenceProfiles::default(), None);
    let worker_hook = Arc::new(ReasoningCallHook::default());

    let resp = ctrl
        .wrap_model_call_with_policy(
            sample_request(),
            InferenceRole::Focus,
            0,
            Some(&worker_hook),
            |r| {
                let pg = Arc::clone(&phase_guard);
                async move {
                    let s = pg.stream(r).await?;
                    drain_stream_to_response(s).await
                }
            },
        )
        .await
        .expect("single post-salvage malformed retry completes without loop");

    assert_eq!(resp.tool_calls[0].name, "still_bad_stop");
    // Both worker hook AND provider metrics observed ONLY the single primary salvage (never stacked).
    assert_eq!(worker_hook.snapshot(), (1, Some(SalvageTrigger::CharsExceeded)));
    assert_eq!(phase_guard.salvaged_count(), 1);
    assert!(ctrl.should_suppress_double_salvage());
    assert_eq!(ctrl.snapshot().malformed_retries_this_call, 1);
    // Sticky boost still activated for the next 2 turns.
    assert_eq!(ctrl.snapshot().malformed_sticky_left, 2);

    // Verify wire efforts & double-salvage suppression flags seen by inner provider:
    // 0: primary Focus (Medium, suppressed=false)
    // 1: primary salvage (Minimal, spawned inside ReasoningPhaseGuardProvider)
    // 2: post-salvage malformed retry (High, suppressed=true -> NO stacked Minimal salvage!)
    let efforts = inner.efforts.lock().unwrap().clone();
    let suppressed = inner.suppressed_flags.lock().unwrap().clone();
    assert_eq!(
        efforts,
        vec![
            Some(ReasoningEffort::Medium),
            Some(ReasoningEffort::Minimal),
            Some(ReasoningEffort::High),
        ]
    );
    assert!(!suppressed[0]);
    assert!(suppressed[2]);
    assert_eq!(prefix_guard.epoch(), 0);

    // Direct unit check on try_plan_malformed_retry(true): caps to 1 even if config allows 3,
    // sets suppress_salvage = true, and blocks any second retry in the same turn.
    let _ = ctrl.resolve_turn(InferenceRole::Focus, 0);
    let plan = ctrl
        .try_plan_malformed_retry(true)
        .expect("single post-salvage retry allowed");
    assert!(plan.suppress_salvage);
    assert!(ctrl.should_suppress_double_salvage());
    assert_eq!(ctrl.try_plan_malformed_retry(true), None);
}

#[tokio::test]
async fn wrap_model_call_next_future_is_send_and_compatible_with_model_call_next() {
    let ctrl = Arc::new(WorkerEffortController::new(
        glm_style_config(),
        FrontierInferenceProfiles::default(),
        None,
    ));
    let next = ModelCallNext::new(|req: LlmRequest| {
        Box::pin(async move {
            assert_eq!(req.reasoning_effort, Some(ReasoningEffort::Low));
            assert_eq!(current_reasoning_guard_tier(), Some(ReasoningGuardTier::WrapUp));
            Ok(tool_call_response(&[]))
        })
    });

    let handle = tokio::spawn(async move {
        ctrl.wrap_model_call_next(sample_request(), InferenceRole::WrapUp, 0, None, next)
            .await
    });
    let resp = handle.await.unwrap().expect("wrap_model_call_next ok");
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn effort_policy_recovery_copy_is_strictly_domain_agnostic() {
    let tail = format_malformed_tool_retry_tail(
        &["bad_call".to_owned()],
        &["tool_a".to_owned(), "tool_b".to_owned()],
    );
    let lower = tail.to_ascii_lowercase();
    for forbidden in [
        "flag{", "ctf{", "exploit", "payload", "ffuf", "sqlmap", "nmap", "solidity", "reentrancy",
    ] {
        assert!(
            !lower.contains(forbidden),
            "recovery copy must stay 100% domain-agnostic (found '{forbidden}')"
        );
    }
}
