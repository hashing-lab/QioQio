use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk, ReasoningEffort, Role, TokenUsage, ToolCallId, ToolCallSpec, ToolSpec,
};
use qioqio_llm::{
    PrefixStabilityGuard, ReasoningEndedBy, ReasoningGuardTier, ReasoningObservation,
    ReasoningPhaseGuardConfig, ReasoningPhaseGuardProvider, ReasoningPhaseLimits, SalvageTrigger,
    SpinObservation, scope_reasoning_call_hook, scope_reasoning_guard_tier,
};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::m02_progressive_skills::append_ephemeral_tail;
use crate::m11_multi_agent_orchestrator::frontier_pump_gear::{SliceBudgetSnapshot, SlotGear};
use crate::m11_multi_agent_orchestrator::pacing_copy::{
    ALL_PACING_COPY_CONSTANTS, COLD_ANCHOR_LABEL, L1_SOFT_LABEL, L2_SALVAGE_LABEL,
    L3_STRICT_LABEL, MAX_MERGED_TAIL_CHARS, MAX_SINGLE_BLOCK_CHARS, coalesce_cold_and_l1,
    format_cold_anchor, format_l1_soft_pacing, format_l2_salvage, format_l3_strict,
};
use crate::m11_multi_agent_orchestrator::reasoning_imprint::{
    ReasoningImprintTracker, format_slice_budget_clock_with_think,
};
use crate::m11_multi_agent_orchestrator::step_activity::QueueCompetitionMode;

struct ScriptedStreamProvider {
    calls: Mutex<Vec<LlmRequest>>,
    scripts: Mutex<VecDeque<Vec<LlmStreamChunk>>>,
}

impl ScriptedStreamProvider {
    fn new(scripts: Vec<Vec<LlmStreamChunk>>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            scripts: Mutex::new(scripts.into()),
        }
    }

    fn recorded_calls(&self) -> Vec<LlmRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedStreamProvider {
    fn provider_id(&self) -> &str {
        "scripted-pacing-test"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        unreachable!("pacing tests use stream()")
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        self.calls.lock().unwrap().push(request);
        let chunks = self.scripts.lock().unwrap().pop_front().unwrap_or_default();
        let (tx, rx) = mpsc::channel(32);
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

fn obs(
    tier: ReasoningGuardTier,
    chars: usize,
    secs: f32,
    tps: f32,
    ended_by: ReasoningEndedBy,
) -> ReasoningObservation {
    ReasoningObservation {
        tier,
        chars,
        est_tokens: chars / 4,
        cjk_ratio: 0.0,
        secs,
        tps,
        ended_by,
        spin: SpinObservation::default(),
        effort_wire: Some("medium".to_owned()),
        cache_read_tokens: Some(1024),
    }
}

fn focus_ok(chars: usize, secs: f32, tps: f32) -> ReasoningObservation {
    obs(
        ReasoningGuardTier::Focus,
        chars,
        secs,
        tps,
        ReasoningEndedBy::Substantive,
    )
}

fn sample_budget_snap(gear: SlotGear, step: usize) -> SliceBudgetSnapshot {
    SliceBudgetSnapshot {
        gear,
        step,
        step_budget: 12,
        elapsed_secs: 10,
        target_wall_secs: 120,
        competition_mode: QueueCompetitionMode::Competitive,
        loop_stall_steps: 0,
        hard_loop_stall_limit: Some(4),
        distinct_since_delta: 0,
        competitive_yield_limit: Some(4),
        stagnant_steps: 0,
        stagnation_limit: Some(6),
        in_wrapup: false,
    }
}

fn tool_call_stream(reasoning_chars: usize, tool_name: &str) -> Vec<LlmStreamChunk> {
    let mut chunks = Vec::new();
    let mut remaining = reasoning_chars;
    while remaining > 0 {
        let take = remaining.min(500);
        chunks.push(LlmStreamChunk::ReasoningDelta("a".repeat(take)));
        remaining -= take;
    }
    chunks.push(LlmStreamChunk::ToolCallDelta {
        index: 0,
        call_id: Some("call_1".to_owned()),
        name: Some(tool_name.to_owned()),
        arguments_delta: "{}".to_owned(),
    });
    chunks.push(LlmStreamChunk::Done(LlmResponse {
        content: String::new(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec {
            call_id: ToolCallId::from_string("call_1"),
            name: tool_name.to_owned(),
            arguments: json!({}),
            opaque_state: None,
        }],
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 80,
            ..TokenUsage::default()
        },
        model: "glm-5".to_owned(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }));
    chunks
}

fn sample_request(messages: Vec<ChatMessage>) -> LlmRequest {
    LlmRequest {
        model: "glm-5".to_owned(),
        static_system_prefix: "FROZEN_STATIC_PREFIX_V1".to_owned(),
        messages,
        tools: vec![ToolSpec::new("run_probe", "Execute a probe step", Default::default())],
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Medium),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

async fn drain_stream(mut stream: LlmStream) {
    while let Some(item) = stream.recv().await {
        item.expect("stream chunk ok");
    }
}

#[tokio::test]
async fn soft_watermark_breach_triggers_l1_without_salvage_and_clears_after_ttl() {
    let scripted = Arc::new(ScriptedStreamProvider::new(vec![tool_call_stream(
        5_000,
        "run_probe",
    )]));
    let guard_cfg = ReasoningPhaseGuardConfig {
        salvage_settle_delay_ms: 0,
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 36_000,
            max_reasoning_secs: 180,
        },
        ..ReasoningPhaseGuardConfig::default()
    };
    let guard = ReasoningPhaseGuardProvider::new(scripted, guard_cfg);
    let cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: false,
        soft_imprint_ttl_turns: 2,
        ..ReasoningPacingConfig::default()
    };
    let tracker =
        ReasoningPacingTracker::new(cfg, "glm-5", ReasoningGuardTier::Focus, Vec::new(), None);

    // Turn 0 emits 5,000 pure-reasoning chars and then a normal tool call: NO salvage.
    let stream = scope_reasoning_guard_tier(
        ReasoningGuardTier::Focus,
        scope_reasoning_call_hook(
            tracker.hook(),
            guard.stream(sample_request(vec![ChatMessage::user("step 0")])),
        ),
    )
    .await
    .expect("stream ok");
    drain_stream(stream).await;
    assert_eq!(guard.salvaged_count(), 0, "soft breach must NOT salvage");

    // Turn 1: L1 activates with exact "5000" count, never mentioning seconds.
    assert!(tracker.last_think_telemetry().is_none());
    let t1 = tracker.next_turn_directive(1, false, false).expect("turn 1 L1");
    assert!(t1.contains(L1_SOFT_LABEL));
    assert!(t1.contains("5000"));
    assert!(t1.contains("5000/5000 chars"));
    assert!(t1.contains("2 turns left"));
    assert!(!t1.to_ascii_lowercase().contains("sec"));
    assert!(t1.chars().count() <= MAX_SINGLE_BLOCK_CHARS);

    // Turn 2: medium turn (3,500 >= 60% of 5,000) ticks to final TTL turn.
    tracker.hook().record_observation(focus_ok(3_500, 8.0, 110.0));
    let t2 = tracker.next_turn_directive(2, false, false).expect("turn 2 L1");
    assert!(t2.contains("3500/5000 chars"));
    assert!(t2.contains("1 turns left"));

    // Turn 3: clean low turn after TTL expiry returns to L0 with Slice Budget clock telemetry.
    tracker.hook().record_observation(focus_ok(1_800, 4.0, 112.0));
    assert!(tracker.next_turn_directive(3, false, false).is_none());
    let telemetry = tracker.last_think_telemetry().expect("L0 think_last telemetry");
    assert_eq!(telemetry, (1_800, 5_000));
    let clock =
        format_slice_budget_clock_with_think(sample_budget_snap(SlotGear::Focus, 3), Some(telemetry));
    assert!(clock.contains("· think_last=1800/budget=5000]"));
}

#[test]
fn l1_hysteresis_clears_early_only_after_two_consecutive_turns_below_60_pct() {
    let cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: false,
        soft_imprint_ttl_turns: 5,
        hysteresis_clear_pct: 60,
        hysteresis_clear_turns: 2,
        ..ReasoningPacingConfig::default()
    };
    let tracker =
        ReasoningPacingTracker::new(cfg, "glm-5", ReasoningGuardTier::Focus, Vec::new(), None);

    // Breach soft watermark (5,000) -> L1 with ttl=5.
    tracker.hook().record_observation(focus_ok(5_200, 12.0, 108.0));
    let d1 = tracker.next_turn_directive(1, false, false).expect("L1 active");
    assert!(d1.contains("5200/5000 chars") && d1.contains("5 turns left"));

    // 1st low turn (< 60% of 5,000 = 3,000) is NOT enough to clear.
    tracker.hook().record_observation(focus_ok(2_000, 5.0, 100.0));
    assert!(tracker.next_turn_directive(2, false, false).is_some());

    // Turn right at 60% (3,000 chars, not strictly below) resets the low streak.
    tracker.hook().record_observation(focus_ok(3_000, 7.0, 107.0));
    assert!(tracker.next_turn_directive(3, false, false).is_some());

    // Low turn 1 of new streak (2,999 < 3,000) -> still active.
    tracker.hook().record_observation(focus_ok(2_999, 6.0, 120.0));
    assert!(tracker.next_turn_directive(4, false, false).is_some());

    // Low turn 2 of streak (2,400 < 3,000) -> clears early before TTL=5 completes.
    tracker.hook().record_observation(focus_ok(2_400, 5.0, 120.0));
    assert!(
        tracker.next_turn_directive(5, false, false).is_none(),
        "two consecutive turns < 60% must clear L1 early"
    );
    assert_eq!(tracker.last_think_telemetry(), Some((2_400, 5_000)));
}

#[test]
fn soft_secs_shadow_spin_and_est_tokens_unit_all_trigger_l1_without_reporting_secs() {
    let cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: false,
        ..ReasoningPacingConfig::default()
    };
    // 1. Secs breach with chars < soft_chars still reports ONLY chars (never secs, §2.2).
    let probe = ReasoningPacingTracker::new(
        cfg.clone(),
        "glm-5",
        ReasoningGuardTier::Probe,
        Vec::new(),
        None,
    );
    probe.hook().record_observation(obs(
        ReasoningGuardTier::Probe,
        2_400,
        24.0,
        25.0,
        ReasoningEndedBy::Substantive,
    ));
    let l1_secs = probe.next_turn_directive(1, false, false).expect("secs breach L1");
    assert!(l1_secs.contains("2400/3500 chars"));
    assert!(!l1_secs.contains("24s") && !l1_secs.to_ascii_lowercase().contains("sec"));

    // 2. Shadow-mode spin_score > 0.0 triggers L1 without salvage.
    let focus =
        ReasoningPacingTracker::new(cfg, "glm-5", ReasoningGuardTier::Focus, Vec::new(), None);
    let mut spin_obs = focus_ok(2_100, 4.0, 130.0);
    spin_obs.spin = SpinObservation {
        s1_echo: 0.55,
        s2_density: 0.1,
        s4_novelty: 0.2,
        s5_backtrack: 0.0,
        spin_score: 0.6,
    };
    focus.hook().record_observation(spin_obs);
    let l1_spin = focus.next_turn_directive(1, false, false).expect("shadow spin L1");
    assert!(l1_spin.contains("2100/5000 chars"));

    // 3. WatermarkUnit::EstTokens measures est_tokens for mixed/CJK reasoning (§2.1 / D10).
    let tok_cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: false,
        probe_soft_chars: 1_800,
        watermark_unit: WatermarkUnit::EstTokens,
        ..ReasoningPacingConfig::default()
    };
    let tok_tracker =
        ReasoningPacingTracker::new(tok_cfg, "glm-5", ReasoningGuardTier::Probe, Vec::new(), None);
    tok_tracker.hook().record_observation(ReasoningObservation {
        tier: ReasoningGuardTier::Probe,
        chars: 2_000,
        est_tokens: 1_950,
        cjk_ratio: 0.95,
        secs: 10.0,
        tps: 195.0,
        ended_by: ReasoningEndedBy::Substantive,
        spin: SpinObservation::default(),
        effort_wire: Some("medium".to_owned()),
        cache_read_tokens: None,
    });
    let l1_tok = tok_tracker
        .next_turn_directive(1, false, false)
        .expect("est_tokens breach L1");
    assert!(l1_tok.contains("1950/1800 est_tokens"));
}

#[test]
fn campaign_ema_inheritance_merges_cold_anchor_first_with_l1_into_one_tail_block() {
    let board = Arc::new(CampaignPacingBoard::new());
    let cfg = ReasoningPacingConfig::enabled_defaults();

    // Worker 1 drives Focus EMA on "glm-5" above 5,000.
    let w1 = ReasoningPacingTracker::new(
        cfg.clone(),
        "glm-5",
        ReasoningGuardTier::Focus,
        Vec::new(),
        Some(Arc::clone(&board)),
    );
    w1.hook().record_observation(focus_ok(6_200, 14.0, 110.0));
    let _ = w1.next_turn_directive(1, false, false);

    // Worker 2 starts on the same ("glm-5", Focus) campaign board at step == 0.
    let w2 = ReasoningPacingTracker::new(
        cfg.clone(),
        "glm-5",
        ReasoningGuardTier::Focus,
        Vec::new(),
        Some(Arc::clone(&board)),
    );
    let step0 = w2
        .next_turn_directive(0, false, false)
        .expect("step 0 coalesced Cold + inherited L1 block");
    let cold_pos = step0.find(COLD_ANCHOR_LABEL).expect("Cold anchor present");
    let l1_pos = step0.find(L1_SOFT_LABEL).expect("inherited L1 present");
    assert!(cold_pos < l1_pos, "§2.4: Cold anchor MUST precede inherited L1");
    assert!(step0.contains("6200/5000 chars"));
    assert!(step0.chars().count() <= MAX_MERGED_TAIL_CHARS);

    // Appending through the shared coalescing channel produces ONE trailing user message.
    let mut msgs = vec![ChatMessage::user("<frontier_probe_slice>focus</frontier_probe_slice>")];
    append_ephemeral_tail(&mut msgs, &[step0]);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].role, Role::User);
    assert_eq!(msgs[0].content.matches(COLD_ANCHOR_LABEL).count(), 1);
    assert_eq!(msgs[0].content.matches(L1_SOFT_LABEL).count(), 1);

    // Model and tier isolation: Probe on "glm-5" and Focus on "other-model" do NOT inherit L1.
    assert_eq!(
        board.inherit_for_new_worker("glm-5", ReasoningGuardTier::Probe, &cfg),
        (PacingLevel::L0, None)
    );
    assert_eq!(
        board.inherit_for_new_worker("other-model", ReasoningGuardTier::Focus, &cfg),
        (PacingLevel::L0, None)
    );
}

#[test]
fn pacing_level_decay_and_board_inheritance_ladder() {
    assert_eq!(PacingLevel::L3.decay_one(), PacingLevel::L2);
    assert_eq!(PacingLevel::L2.decay_one(), PacingLevel::L1);
    assert_eq!(PacingLevel::L1.decay_one(), PacingLevel::L0);
    assert_eq!(PacingLevel::L0.decay_one(), PacingLevel::L0);
    assert_eq!(PacingLevel::L1.decay_for_inheritance(true), PacingLevel::L1);
    assert_eq!(PacingLevel::L1.decay_for_inheritance(false), PacingLevel::L0);

    let board = CampaignPacingBoard::new();
    let cfg = ReasoningPacingConfig::enabled_defaults();
    let salvage1 = obs(
        ReasoningGuardTier::Focus,
        18_000,
        25.0,
        120.0,
        ReasoningEndedBy::Salvaged(SalvageTrigger::CharsExceeded),
    );
    board.observe("glm-5", &salvage1, &cfg);

    // Disabled config never inherits.
    assert_eq!(
        board.inherit_for_new_worker(
            "glm-5",
            ReasoningGuardTier::Focus,
            &ReasoningPacingConfig::default()
        ),
        (PacingLevel::L0, None)
    );
    // 1st salvage -> board L2 -> new worker inherits L1.
    assert_eq!(
        board.inherit_for_new_worker("glm-5", ReasoningGuardTier::Focus, &cfg),
        (PacingLevel::L1, Some(18_000))
    );

    // 2nd salvage -> board L3 -> new worker inherits L2.
    let salvage2 = obs(
        ReasoningGuardTier::Focus,
        20_000,
        28.0,
        120.0,
        ReasoningEndedBy::Salvaged(SalvageTrigger::CharsExceeded),
    );
    board.observe("glm-5", &salvage2, &cfg);
    let (lvl, ema) = board.inherit_for_new_worker("glm-5", ReasoningGuardTier::Focus, &cfg);
    assert_eq!(lvl, PacingLevel::L2);
    assert!(ema.unwrap() >= 18_000);

    // Separate model: secs-only L1 breach with low chars (EMA < soft) decays to L0.
    board.observe("glm-secs", &focus_ok(2_000, 35.0, 80.0), &cfg);
    assert_eq!(
        board.inherit_for_new_worker("glm-secs", ReasoningGuardTier::Focus, &cfg),
        (PacingLevel::L0, Some(2_000))
    );
}

#[test]
fn interaction_matrix_wrapup_synthesizer_gateway_degradation_and_escalation() {
    let board = Arc::new(CampaignPacingBoard::new());
    let cfg = ReasoningPacingConfig::enabled_defaults();

    // 1. §2.4 Synthesizer never updates EMA and never receives pacing directives.
    let synth_obs = obs(
        ReasoningGuardTier::Synthesizer,
        25_000,
        60.0,
        100.0,
        ReasoningEndedBy::Substantive,
    );
    board.observe("glm-5", &synth_obs, &cfg);
    assert!(board.snapshot("glm-5", ReasoningGuardTier::Synthesizer).is_none());
    let synth = ReasoningPacingTracker::new(
        cfg.clone(),
        "glm-5",
        ReasoningGuardTier::Synthesizer,
        Vec::new(),
        Some(Arc::clone(&board)),
    );
    synth.hook().record_observation(synth_obs);
    assert!(synth.next_turn_directive(0, false, false).is_none());
    assert!(synth.last_think_telemetry().is_none());

    // 2. §2.2 Gateway-degraded tps (< 50% of baseline) skips EMA update completely.
    board.observe("glm-5", &focus_ok(2_000, 5.0, 100.0), &cfg);
    board.observe("glm-5", &focus_ok(12_000, 100.0, 30.0), &cfg);
    let snap = board.snapshot("glm-5", ReasoningGuardTier::Focus).expect("baseline entry");
    assert!((snap.ema_volume - 2_000.0).abs() < 1e-6);
    assert_eq!(snap.samples, 1);
    assert_eq!(snap.degraded_skipped, 1);
    assert_eq!(snap.last_level, PacingLevel::L0);

    // 3. §2.4 WrapUp suppresses Cold / L1 / L2 / L3 without losing TTL turns.
    let worker = ReasoningPacingTracker::new(
        cfg,
        "glm-5",
        ReasoningGuardTier::Focus,
        Vec::new(),
        Some(Arc::clone(&board)),
    );
    assert!(worker.next_turn_directive(0, true, false).is_none());
    assert!(
        worker
            .next_turn_directive(0, false, false)
            .expect("Cold still available after suppressed wrap-up")
            .contains(COLD_ANCHOR_LABEL)
    );

    // Trigger L1, verify WrapUp suppression AND High escalation coexistence (§2.4).
    worker.hook().record_observation(focus_ok(5_500, 12.0, 110.0));
    assert!(worker.next_turn_directive(1, true, false).is_none());
    let esc_l1 = worker
        .next_turn_directive(1, false, true)
        .expect("§2.4: escalation to High MUST keep L1 active");
    assert!(esc_l1.contains(L1_SOFT_LABEL));
    assert!(esc_l1.contains("5500/5000 chars") && esc_l1.contains("2 turns left"));
}

#[tokio::test]
async fn salvage_escalates_l2_to_l3_without_double_counting_and_applies_custom_prohibitions() {
    let custom_rule = "Run a short script instead of mental simulation.";
    let scripted = Arc::new(ScriptedStreamProvider::new(vec![
        vec![LlmStreamChunk::ReasoningDelta("x".repeat(4_000))],
        tool_call_stream(100, "run_probe"),
        vec![LlmStreamChunk::ReasoningDelta("y".repeat(4_000))],
        tool_call_stream(100, "run_probe"),
    ]));
    let guard_cfg = ReasoningPhaseGuardConfig {
        salvage_settle_delay_ms: 0,
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 2_000,
            max_reasoning_secs: 60,
        },
        ..ReasoningPhaseGuardConfig::default()
    };
    let guard = ReasoningPhaseGuardProvider::new(scripted, guard_cfg);
    let cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: false,
        ..ReasoningPacingConfig::default()
    };
    let tracker = ReasoningPacingTracker::new(
        cfg,
        "glm-5",
        ReasoningGuardTier::Focus,
        vec![custom_rule.to_owned()],
        None,
    );

    // Salvage #1 emits both hook.record() and hook.record_observation(); must count ONCE (-> L2).
    let s1 = scope_reasoning_guard_tier(
        ReasoningGuardTier::Focus,
        scope_reasoning_call_hook(
            tracker.hook(),
            guard.stream(sample_request(vec![ChatMessage::user("step 0")])),
        ),
    )
    .await
    .expect("salvage 1 ok");
    drain_stream(s1).await;
    assert_eq!(guard.salvaged_count(), 1);

    let l2 = tracker.next_turn_directive(1, false, false).expect("1st salvage -> L2");
    assert!(l2.contains(L2_SALVAGE_LABEL) && !l2.contains(L3_STRICT_LABEL));
    assert!(l2.contains("3 turns left") && l2.contains(custom_rule));
    assert!(l2.chars().count() <= MAX_SINGLE_BLOCK_CHARS);

    // Salvage #2 escalates cleanly to L3 (#2) with refreshed 3-turn TTL.
    let s2 = scope_reasoning_guard_tier(
        ReasoningGuardTier::Focus,
        scope_reasoning_call_hook(
            tracker.hook(),
            guard.stream(sample_request(vec![ChatMessage::user("step 1")])),
        ),
    )
    .await
    .expect("salvage 2 ok");
    drain_stream(s2).await;
    assert_eq!(guard.salvaged_count(), 2);

    let l3 = tracker.next_turn_directive(2, false, false).expect("2nd salvage -> L3");
    assert!(l3.contains(L3_STRICT_LABEL) && l3.contains("#2"));
    assert!(l3.contains("3 turns left") && l3.contains(custom_rule));
    assert!(l3.chars().count() <= MAX_SINGLE_BLOCK_CHARS);
}

#[tokio::test]
async fn prefix_stability_guard_epoch_stays_zero_across_cold_l1_l0_and_salvage() {
    let scripted = Arc::new(ScriptedStreamProvider::new(vec![
        tool_call_stream(5_000, "run_probe"),
        tool_call_stream(1_200, "run_probe"),
        tool_call_stream(1_000, "run_probe"),
        tool_call_stream(800, "run_probe"),
    ]));
    let prefix_guard =
        Arc::new(PrefixStabilityGuard::new(Arc::clone(&scripted) as Arc<dyn LlmProvider>));
    let guard_cfg = ReasoningPhaseGuardConfig {
        salvage_settle_delay_ms: 0,
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 36_000,
            max_reasoning_secs: 180,
        },
        ..ReasoningPhaseGuardConfig::default()
    };
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        guard_cfg,
    );

    let board = Arc::new(CampaignPacingBoard::new());
    let cfg = ReasoningPacingConfig::enabled_defaults();
    board.observe("glm-5", &focus_ok(6_000, 12.0, 125.0), &cfg);

    let tracker = ReasoningImprintTracker::default().with_pacing(
        cfg,
        "glm-5",
        ReasoningGuardTier::Focus,
        Some(Arc::clone(&board)),
    );

    for step in 0..4usize {
        let mut msgs = vec![ChatMessage::user(format!("turn {step}"))];
        let mut tail_blocks = vec![format_slice_budget_clock_with_think(
            sample_budget_snap(SlotGear::Focus, step),
            tracker.last_think_telemetry(),
        )];
        if let Some(dir) = tracker.next_turn_directive_for_step(step, false, false) {
            tail_blocks.push(dir);
        }
        append_ephemeral_tail(&mut msgs, &tail_blocks);

        let stream = scope_reasoning_guard_tier(
            ReasoningGuardTier::Focus,
            scope_reasoning_call_hook(tracker.hook(), guard.stream(sample_request(msgs))),
        )
        .await
        .expect("prefix-stable stream ok");
        drain_stream(stream).await;
        assert_eq!(prefix_guard.epoch(), 0, "epoch must stay 0 on step {step}");
    }

    let calls = scripted.recorded_calls();
    assert_eq!(calls.len(), 4);
    for call in &calls {
        assert_eq!(call.static_system_prefix, calls[0].static_system_prefix);
        assert_eq!(call.tools, calls[0].tools);
    }
    assert!(
        calls[3]
            .messages
            .last()
            .unwrap()
            .content
            .contains("think_last=1000/budget=5000")
    );
}

#[test]
fn d9_default_config_preserves_legacy_reasoning_imprint_behavior() {
    let default_cfg = ReasoningPacingConfig::default();
    assert!(!default_cfg.enabled && !default_cfg.cold_start_anchor);

    let board = Arc::new(CampaignPacingBoard::new());
    board.observe(
        "glm-5",
        &focus_ok(8_000, 20.0, 100.0),
        &ReasoningPacingConfig::enabled_defaults(),
    );

    let tracker = ReasoningImprintTracker::new(vec!["PROHIBITED: Use tools.".to_owned()], 3)
        .with_pacing(default_cfg, "glm-5", ReasoningGuardTier::Focus, Some(board));
    assert!(!tracker.pacing_enabled());
    assert!(tracker.next_turn_directive_for_step(0, false, false).is_none());

    tracker.hook().record_observation(focus_ok(6_000, 15.0, 100.0));
    assert!(tracker.next_turn_directive_for_step(1, false, false).is_none());
    assert!(tracker.last_think_telemetry().is_none());

    tracker.hook().record(SalvageTrigger::CharsExceeded);
    let legacy = tracker.next_turn_directive(false).expect("legacy salvage imprint");
    assert!(legacy.contains("[Execution Discipline (3 turns left)"));
    assert!(legacy.contains("PROHIBITED: Use tools."));
}

fn count_negation_sentences(text: &str) -> usize {
    const CUES: &[&str] = &[
        "do not", "don't", "never", "no ", "cannot", "can't", "avoid", "stop ", "forbid",
        "prohibit",
    ];
    text.split(['.', '!', '?'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|sentence| {
            let lower = format!(" {} ", sentence.to_ascii_lowercase());
            CUES.iter().any(|cue| lower.contains(cue))
        })
        .count()
}

#[test]
fn pacing_copy_audit_enforces_length_negation_and_zero_domain_vocabulary() {
    const FORBIDDEN_DOMAIN_TERMS: &[&str] = &[
        "ctf", "flag", "exploit", "payload", "pentest", "vuln", "vulnerability", "solidity",
        "contract", "foundry", "slither", "ffuf", "gobuster", "nmap", "sqlmap", "xss", "sqli",
        "ssrf", "rce", "pwn", "shellcode", "reentrancy", "erc20", "robots", "admin", "burp",
        "metasploit", "cipher", "decrypt", "hashcat", "hydra", "kali", "seccomp", "ptrace", "gdb",
        "ghidra", "radare", "blockchain", "abi",
    ];

    assert!(!ALL_PACING_COPY_CONSTANTS.is_empty());
    for &(name, text) in ALL_PACING_COPY_CONSTANTS {
        assert!(!text.is_empty() && text == text.trim(), "{name} must be non-empty & trimmed");
        assert!(
            text.chars().count() <= MAX_SINGLE_BLOCK_CHARS,
            "{name} exceeds {MAX_SINGLE_BLOCK_CHARS} chars: {}",
            text.chars().count()
        );
        assert!(count_negation_sentences(text) <= 1, "{name} has > 1 negation sentence");
        let tokens: Vec<String> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        for forbidden in FORBIDDEN_DOMAIN_TERMS {
            assert!(
                !tokens.iter().any(|tok| tok == forbidden),
                "{name} leaked forbidden domain word '{forbidden}': {text}"
            );
        }
    }

    let huge_override = "Run a focused helper command immediately. ".repeat(10);
    let rendered = [
        format_cold_anchor(),
        format_l1_soft_pacing(5_000, 5_000, 2, None),
        format_l1_soft_pacing(12_345, 5_000, 2, Some(&huge_override)),
        format_l2_salvage("reasoning_repetitive_simulation", Some(36_000), 36_000, 3, None),
        format_l2_salvage("reasoning_chars_exceeded", None, 5_000, 3, Some(&huge_override)),
        format_l3_strict(2, "reasoning_repetitive_simulation", Some(36_000), 36_000, 3, None),
        format_l3_strict(3, "reasoning_chars_exceeded", None, 5_000, 3, Some(&huge_override)),
    ];
    for block in &rendered {
        assert!(block.chars().count() <= MAX_SINGLE_BLOCK_CHARS, "block > 240 chars: {block}");
    }
    for default_block in [&rendered[0], &rendered[1], &rendered[3], &rendered[5]] {
        assert!(count_negation_sentences(default_block) <= 1);
    }
    let l1_lower = rendered[1].to_ascii_lowercase();
    for forbidden_time in ["sec", "secs", "second", "seconds", "ms"] {
        assert!(
            !l1_lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| w == forbidden_time),
            "L1 copy must never mention time unit '{forbidden_time}': {}",
            rendered[1]
        );
    }

    let merged =
        coalesce_cold_and_l1(Some(&rendered[0]), Some(&rendered[1])).expect("merged block");
    assert!(merged.chars().count() <= MAX_MERGED_TAIL_CHARS);
    assert!(merged.find(COLD_ANCHOR_LABEL).unwrap() < merged.find(L1_SOFT_LABEL).unwrap());

    let oversized =
        coalesce_cold_and_l1(Some(&"C".repeat(400)), Some(&"L".repeat(500))).expect("clamped");
    assert!(oversized.chars().count() <= MAX_MERGED_TAIL_CHARS && oversized.starts_with('C'));
}
