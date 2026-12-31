use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStream,
    LlmStreamChunk, ReasoningEffort, TokenUsage, ToolCallSpec, ToolSpec,
};
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::PrefixStabilityGuard;
use crate::reasoning_repetition::RepetitionDetectorConfig;

struct ScriptedStreamProvider {
    calls: Mutex<Vec<LlmRequest>>,
    scripts: Mutex<VecDeque<Vec<LlmStreamChunk>>>,
    delay_per_chunk: Duration,
}

impl ScriptedStreamProvider {
    fn new(scripts: Vec<Vec<LlmStreamChunk>>, delay_per_chunk: Duration) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            scripts: Mutex::new(scripts.into()),
            delay_per_chunk,
        }
    }

    fn recorded_calls(&self) -> Vec<LlmRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedStreamProvider {
    fn provider_id(&self) -> &str {
        "scripted-stream"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        unreachable!("tests exercise stream()")
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        self.calls.lock().unwrap().push(request);
        let chunks = self.scripts.lock().unwrap().pop_front().unwrap_or_default();
        let delay = self.delay_per_chunk;
        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            for chunk in chunks {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

fn text_response(content: &str, model: &str) -> LlmResponse {
    LlmResponse {
        content: content.to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        model: model.to_owned(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

fn sample_request(effort: ReasoningEffort) -> LlmRequest {
    LlmRequest {
        model: "test-model".to_owned(),
        static_system_prefix: "FROZEN_PREFIX_V1".to_owned(),
        messages: vec![ChatMessage::user("inspect artifact")],
        tools: vec![ToolSpec::new(
            "run_tool",
            "Run a command",
            Default::default(),
        )],
        visible_tool_mask: None,
        reasoning_effort: Some(effort),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

#[tokio::test]
async fn runaway_pure_reasoning_salvages_with_zero_prefix_drift_and_complete_tool_call() {
    let runaway_chunks = vec![
        LlmStreamChunk::ReasoningDelta("HEAD_ANCHOR: first step ".repeat(3)),
        LlmStreamChunk::ReasoningDelta("MIDDLE_LOOP_NOISE ".repeat(20)),
        LlmStreamChunk::ReasoningDelta("TAIL_ANCHOR: stuck at offset 0x40".to_owned()),
        LlmStreamChunk::Done(text_response("should never reach", "test-model")),
    ];
    let salvage_tc = ToolCallSpec {
        call_id: "call_salvage_1".to_owned().into(),
        name: "run_tool".to_owned(),
        arguments: json!({"cmd": "run_profile"}),
        opaque_state: None,
    };
    let salvage_chunks = vec![
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("call_salvage_1".to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: r#"{"cmd":"run_profile"}"#.to_owned(),
        },
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![salvage_tc.clone()],
            usage: TokenUsage::default(),
            model: "test-model".to_owned(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }),
    ];

    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![runaway_chunks, salvage_chunks],
        Duration::ZERO,
    ));
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 120,
                max_reasoning_secs: 30,
            },
            salvage_head_chars: 40,
            salvage_tail_chars: 60,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let mut stream = guard
        .stream(sample_request(ReasoningEffort::Low))
        .await
        .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    let resp = final_resp.expect("salvage stream produces final response");
    assert_eq!(resp.tool_calls, vec![salvage_tc]);
    assert_eq!(guard.salvaged_count(), 1);
    assert_eq!(
        prefix_guard.epoch(),
        0,
        "PrefixStabilityGuard must see zero drift"
    );

    let calls = inner.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].static_system_prefix, calls[1].static_system_prefix);
    assert_eq!(calls[0].tools, calls[1].tools);
    assert_eq!(calls[1].reasoning_effort, Some(ReasoningEffort::Minimal));
    let trailing = calls[1].messages.last().unwrap().content.as_str();
    assert!(trailing.contains("HEAD_ANCHOR"));
    assert!(trailing.contains("[REASONING BUDGET GUARD]"));
    assert!(trailing.contains(DEFAULT_REASONING_PROHIBITION));
}

#[tokio::test]
async fn repetitive_simulation_triggers_early_drops_tail_injects_skill_prohibition_and_notifies_hook()
{
    let mut runaway_chunks = vec![LlmStreamChunk::ReasoningDelta(
        "OPENING_PLAN: compare the observed sequence via a helper script.\n".to_owned(),
    )];
    for k in 0..14 {
        runaway_chunks.push(LlmStreamChunk::ReasoningDelta(format!(
            "trial {k}: 11 22 33 44 55 -> TAIL_NOISE_ROW_{k} = {}\n",
            k + 70
        )));
    }
    runaway_chunks.push(LlmStreamChunk::Done(text_response(
        "should never reach",
        "test-model",
    )));

    let salvage_tc = ToolCallSpec {
        call_id: "call_rep_salvage".to_owned().into(),
        name: "run_tool".to_owned(),
        arguments: json!({"cmd": "exec_helper"}),
        opaque_state: None,
    };
    let salvage_chunks = vec![
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("call_rep_salvage".to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: r#"{"cmd":"exec_helper"}"#.to_owned(),
        },
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![salvage_tc.clone()],
            usage: TokenUsage::default(),
            model: "test-model".to_owned(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }),
    ];

    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![runaway_chunks, salvage_chunks],
        Duration::ZERO,
    ));
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>
    ));
    let skill_rule = "CUSTOM_SKILL_PROHIBITION: Never hand-enumerate rows; execute a script.";
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            focus: ReasoningPhaseLimits {
                max_reasoning_chars: 100_000,
                max_reasoning_secs: 180,
            },
            salvage_head_chars: 70,
            salvage_tail_chars: 400,
            repetition: RepetitionDetectorConfig {
                warmup_chars: 120,
                window_segments: 24,
                min_single_skeleton_repeats: 8,
                min_numeric_segments_for_ratio: 12,
                max_unique_ratio_pct: 35,
            },
            prohibitions: vec![skill_rule.to_owned()],
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningSalvageHook::default());
    let mut stream = scope_reasoning_salvage_hook(
        Arc::clone(&hook),
        guard.stream(sample_request(ReasoningEffort::High)),
    )
    .await
    .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    assert_eq!(final_resp.unwrap().tool_calls, vec![salvage_tc]);
    assert_eq!(guard.metrics().repetitive_salvaged_count(), 1);
    assert_eq!(
        hook.snapshot(),
        (1, Some(SalvageTrigger::RepetitiveSimulation))
    );
    assert_eq!(prefix_guard.epoch(), 0);

    let calls = inner.recorded_calls();
    assert_eq!(calls.len(), 2);
    let trailing = calls[1].messages.last().unwrap().content.as_str();
    assert!(trailing.contains("OPENING_PLAN"));
    assert!(
        trailing.contains(skill_rule),
        "skill prohibition must replace default in salvage directive"
    );
    assert!(
        !trailing.contains("TAIL_NOISE_ROW_7"),
        "repetitive simulation tail must be discarded instead of re-priming the model"
    );
}

#[tokio::test]
async fn substantive_tool_call_emission_is_immune_past_reasoning_char_cap() {
    let huge_args = "x".repeat(400);
    let tc = ToolCallSpec {
        call_id: "call_long_json".to_owned().into(),
        name: "run_tool".to_owned(),
        arguments: json!({"payload": huge_args}),
        opaque_state: None,
    };
    let chunks = vec![
        LlmStreamChunk::ReasoningDelta("short thought".to_owned()),
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("call_long_json".to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: format!(r#"{{"payload":"{}"}}"#, huge_args),
        },
        LlmStreamChunk::ReasoningDelta("R".repeat(500)),
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![tc.clone()],
            usage: TokenUsage::default(),
            model: "test-model".to_owned(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }),
    ];

    let inner = Arc::new(ScriptedStreamProvider::new(vec![chunks], Duration::ZERO));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 50,
                max_reasoning_secs: 10,
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let mut stream = guard
        .stream(sample_request(ReasoningEffort::Low))
        .await
        .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }

    let resp = final_resp.expect("stream completes without interruption");
    assert_eq!(resp.tool_calls, vec![tc]);
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(inner.recorded_calls().len(), 1);
}

#[tokio::test]
async fn pure_reasoning_time_cap_measures_from_first_reasoning_delta_not_ttft() {
    let slow_substantive = vec![
        LlmStreamChunk::TextDelta("ready".to_owned()),
        LlmStreamChunk::Done(text_response("ready", "test-model")),
    ];
    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![slow_substantive],
        Duration::from_millis(60),
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 10_000,
                max_reasoning_secs: 1,
            },
            ..ReasoningPhaseGuardConfig::default()
        },
    );
    let mut stream = guard
        .stream(sample_request(ReasoningEffort::Low))
        .await
        .unwrap();
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_resp = Some(resp);
        }
    }
    assert_eq!(final_resp.unwrap().content, "ready");
    assert_eq!(guard.salvaged_count(), 0);
}

#[tokio::test]
async fn explicit_guard_tier_overrides_effort_classification_and_falls_back_when_unset() {
    let make_salvage_resp = || {
        vec![
            LlmStreamChunk::TextDelta("salvaged".to_owned()),
            LlmStreamChunk::Done(text_response("salvaged", "test-model")),
        ]
    };
    // 100 chars exceeds probe(80) and synthesizer(90), but stays under focus(500).
    let medium_thought = "R".repeat(100);
    let make_primary = |thought: String| {
        vec![
            LlmStreamChunk::ReasoningDelta(thought),
            LlmStreamChunk::TextDelta("ok".to_owned()),
            LlmStreamChunk::Done(text_response("ok", "test-model")),
        ]
    };

    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![
            // Call 1: Probe + Medium -> hits probe cap (80) -> salvaged
            make_primary(medium_thought.clone()),
            make_salvage_resp(),
            // Call 2: Synthesizer + High -> hits dedicated synth cap (90) -> salvaged
            make_primary(medium_thought.clone()),
            make_salvage_resp(),
            // Call 3: Unset tier + Medium -> falls back to classify_request_tier -> Focus (500) -> passes
            make_primary(medium_thought.clone()),
        ],
        Duration::ZERO,
    ));

    let guard_cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 80,
            max_reasoning_secs: 0,
        },
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 500,
            max_reasoning_secs: 0,
        },
        wrapup: ReasoningPhaseLimits {
            max_reasoning_chars: 60,
            max_reasoning_secs: 0,
        },
        synthesizer: Some(ReasoningPhaseLimits {
            max_reasoning_chars: 90,
            max_reasoning_secs: 0,
        }),
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        ..ReasoningPhaseGuardConfig::default()
    };
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        guard_cfg,
    );

    // 1. Scoped Probe with Medium effort MUST enforce Probe cap (80), not Focus (500).
    let mut s1 = scope_reasoning_guard_tier(
        ReasoningGuardTier::Probe,
        guard.stream(sample_request(ReasoningEffort::Medium)),
    )
    .await
    .unwrap();
    while s1.recv().await.is_some() {}
    assert_eq!(guard.salvaged_count(), 1);

    // 2. Scoped Synthesizer with High effort MUST enforce Synthesizer cap (90), not Focus (500).
    let mut s2 = scope_reasoning_guard_tier(
        ReasoningGuardTier::Synthesizer,
        guard.stream(sample_request(ReasoningEffort::High)),
    )
    .await
    .unwrap();
    while s2.recv().await.is_some() {}
    assert_eq!(guard.salvaged_count(), 2);

    // 3. Unset task-local falls back to classify_request_tier (Medium -> Focus cap 500 -> no salvage).
    let mut s3 = guard
        .stream(sample_request(ReasoningEffort::Medium))
        .await
        .unwrap();
    let mut resp3 = None;
    while let Some(item) = s3.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            resp3 = Some(resp);
        }
    }
    assert_eq!(resp3.unwrap().content, "ok");
    assert_eq!(guard.salvaged_count(), 2);

    // 4. When synthesizer limits are unspecified, limits_for(Synthesizer) inherits Focus budget.
    let inherited = ReasoningPhaseGuardConfig {
        focus: ReasoningPhaseLimits {
            max_reasoning_chars: 22_000,
            max_reasoning_secs: 140,
        },
        synthesizer: None,
        ..ReasoningPhaseGuardConfig::default()
    };
    assert_eq!(
        inherited.limits_for(ReasoningGuardTier::Synthesizer),
        inherited.limits_for(ReasoningGuardTier::Focus)
    );
}

#[tokio::test]
async fn reasoning_observation_computes_est_tokens_cjk_ratio_tps_and_substantive_completion() {
    // 40 ASCII chars (est 10 tokens) + 20 CJK chars (est 20 tokens) = 60 chars, 30 est_tokens,
    // cjk_ratio = 20 / 60 = 1/3.
    let ascii_part = "a".repeat(40);
    let cjk_part = "思".repeat(20);
    let chunks = vec![
        LlmStreamChunk::ReasoningDelta(ascii_part),
        LlmStreamChunk::ReasoningDelta(cjk_part),
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("call_obs_1".to_owned()),
            name: Some("run_tool".to_owned()),
            arguments_delta: r#"{"cmd":"check"}"#.to_owned(),
        },
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: None,
            tool_calls: vec![ToolCallSpec {
                call_id: "call_obs_1".to_owned().into(),
                name: "run_tool".to_owned(),
                arguments: json!({"cmd": "check"}),
                opaque_state: None,
            }],
            usage: TokenUsage {
                input_tokens: 1_000,
                output_tokens: 120,
                cached_tokens: 512,
                cache_creation_tokens: 0,
                reasoning_tokens: 30,
            },
            model: "test-model".to_owned(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }),
    ];

    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![chunks],
        Duration::from_millis(10),
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningCallHook::default());
    let mut stream = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::Probe,
            guard.stream(sample_request(ReasoningEffort::Medium)),
        ),
    )
    .await
    .unwrap();
    while let Some(item) = stream.recv().await {
        if matches!(item.unwrap(), LlmStreamChunk::Done(_)) {
            break;
        }
    }

    let obs = hook
        .latest_observation()
        .expect("observation must be recorded before Done is delivered");
    assert_eq!(obs.tier, ReasoningGuardTier::Probe);
    assert_eq!(obs.chars, 60);
    assert_eq!(obs.est_tokens, 30);
    assert!((obs.cjk_ratio - (20.0_f32 / 60.0_f32)).abs() < 1e-4);
    assert!(obs.secs > 0.0, "expected positive elapsed secs, got {}", obs.secs);
    assert!(obs.tps > 0.0 && obs.tps.is_finite());
    assert!((obs.tps - (30.0_f32 / obs.secs)).abs() < 1.0);
    assert_eq!(obs.ended_by, ReasoningEndedBy::Substantive);
    assert_eq!(obs.spin, SpinObservation::default());
    assert_eq!(obs.effort_wire.as_deref(), Some("medium"));
    assert_eq!(obs.cache_read_tokens, Some(512));

    let drained = hook.take_observations();
    assert_eq!(drained, vec![obs.clone()]);
    assert!(hook.take_observations().is_empty());
    assert_eq!(hook.latest_observation(), Some(obs));
}

#[tokio::test]
async fn reasoning_observation_reports_salvaged_and_stream_end_completions() {
    let salvaged_primary = vec![
        LlmStreamChunk::ReasoningDelta("x".repeat(80)),
        LlmStreamChunk::ReasoningDelta("考".repeat(40)),
        LlmStreamChunk::Done(text_response("never", "test-model")),
    ];
    let salvage_retry = vec![
        LlmStreamChunk::TextDelta("salvaged-ok".to_owned()),
        LlmStreamChunk::Done(text_response("salvaged-ok", "test-model")),
    ];
    let reasoning_only_done = vec![
        LlmStreamChunk::ReasoningDelta("abcd".to_owned()),
        LlmStreamChunk::Done(LlmResponse {
            content: String::new(),
            reasoning_content: Some("abcd".to_owned()),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                cached_tokens: 64,
                ..TokenUsage::default()
            },
            model: "test-model".to_owned(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        }),
    ];

    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![salvaged_primary, salvage_retry, reasoning_only_done],
        Duration::from_millis(5),
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            wrapup: ReasoningPhaseLimits {
                max_reasoning_chars: 100,
                max_reasoning_secs: 0,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let hook = Arc::new(ReasoningSalvageHook::default());
    // 1. Salvaged call reports Salvaged(CharsExceeded) once (no duplicate for retry).
    let mut s1 = scope_reasoning_salvage_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::WrapUp,
            guard.stream(sample_request(ReasoningEffort::Low)),
        ),
    )
    .await
    .unwrap();
    while s1.recv().await.is_some() {}

    assert_eq!(hook.snapshot(), (1, Some(SalvageTrigger::CharsExceeded)));
    let obs1 = hook.take_observations();
    assert_eq!(obs1.len(), 1);
    assert_eq!(obs1[0].tier, ReasoningGuardTier::WrapUp);
    assert_eq!(obs1[0].chars, 120);
    assert_eq!(obs1[0].est_tokens, 60); // 80/4 + 40
    assert!((obs1[0].cjk_ratio - (40.0_f32 / 120.0_f32)).abs() < 1e-4);
    assert_eq!(
        obs1[0].ended_by,
        ReasoningEndedBy::Salvaged(SalvageTrigger::CharsExceeded)
    );
    assert_eq!(obs1[0].effort_wire.as_deref(), Some("low"));
    assert_eq!(obs1[0].cache_read_tokens, None);

    // 2. Done without substantive delta reports StreamEnd with cache_read_tokens.
    let mut s2 = scope_reasoning_call_hook(
        Arc::clone(&hook),
        scope_reasoning_guard_tier(
            ReasoningGuardTier::WrapUp,
            guard.stream(sample_request(ReasoningEffort::Low)),
        ),
    )
    .await
    .unwrap();
    while s2.recv().await.is_some() {}

    let obs2 = hook.take_observations();
    assert_eq!(obs2.len(), 1);
    assert_eq!(obs2[0].chars, 4);
    assert_eq!(obs2[0].est_tokens, 1);
    assert_eq!(obs2[0].cjk_ratio, 0.0);
    assert_eq!(obs2[0].ended_by, ReasoningEndedBy::StreamEnd);
    assert_eq!(obs2[0].cache_read_tokens, Some(64));
}

#[tokio::test]
async fn salvage_event_sink_captures_full_aborted_reasoning_stream() {
    let payload_a = "Step-by-step protocol byte check: 0x01 0x00 0x43 ".repeat(4);
    let inner = Arc::new(ScriptedStreamProvider::new(vec![
        vec![
            LlmStreamChunk::ReasoningDelta(payload_a.clone()),
            LlmStreamChunk::Done(text_response("never reached", "test-model")),
        ],
        vec![
            LlmStreamChunk::TextDelta("salvaged ok".to_owned()),
            LlmStreamChunk::Done(text_response("salvaged ok", "test-model")),
        ],
    ], Duration::ZERO));

    let captured = Arc::new(std::sync::Mutex::new(Vec::<ReasoningSalvageEvent>::new()));
    let captured_cb = Arc::clone(&captured);
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            wrapup: ReasoningPhaseLimits {
                max_reasoning_chars: 80,
                max_reasoning_secs: 0,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    )
    .with_salvage_sink(Arc::new(move |ev| {
        captured_cb.lock().unwrap().push(ev);
    }));

    let mut stream = scope_reasoning_guard_tier(
        ReasoningGuardTier::WrapUp,
        guard.stream(sample_request(ReasoningEffort::Low)),
    )
    .await
    .unwrap();
    while stream.recv().await.is_some() {}

    let events = captured.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].trigger, "reasoning_chars_exceeded");
    assert_eq!(events[0].tier, "wrapup");
    assert_eq!(events[0].aborted_reasoning, payload_a);
    assert!(!events[0].captured_truncated);
    assert_eq!(events[0].reasoning_chars, payload_a.chars().count());
}

#[tokio::test]
async fn runaway_salvage_stream_is_capped_into_recoverable_length_turn() {
    let primary_runaway = vec![
        LlmStreamChunk::ReasoningDelta("A".repeat(120)),
        LlmStreamChunk::ReasoningDelta("B".repeat(120)),
        LlmStreamChunk::Done(text_response("never", "test-model")),
    ];
    let salvage_runaway = vec![
        LlmStreamChunk::ReasoningDelta("C".repeat(60)),
        LlmStreamChunk::ReasoningDelta("D".repeat(60)),
        LlmStreamChunk::ReasoningDelta("E".repeat(60)),
        LlmStreamChunk::Done(text_response("never-reached", "test-model")),
    ];
    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![primary_runaway, salvage_runaway],
        Duration::ZERO,
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 100,
                max_reasoning_secs: 0,
            },
            wrapup: ReasoningPhaseLimits {
                max_reasoning_chars: 100,
                max_reasoning_secs: 0,
            },
            salvage_settle_delay_ms: 0,
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    let mut stream = scope_reasoning_guard_tier(
        ReasoningGuardTier::Probe,
        guard.stream(sample_request(ReasoningEffort::High)),
    )
    .await
    .unwrap();

    let mut saw_reset = false;
    let mut final_resp = None;
    while let Some(item) = stream.recv().await {
        match item.unwrap() {
            LlmStreamChunk::Reset { .. } => saw_reset = true,
            LlmStreamChunk::Done(resp) => final_resp = Some(resp),
            _ => {}
        }
    }
    let resp = final_resp.expect("capped salvage must still yield recoverable Done response");
    assert!(saw_reset, "must emit Reset before returning capped salvage turn");
    assert_eq!(resp.finish_reason, FinishReason::Length);
    assert!(resp.content.contains("[reasoning_guard_salvage_capped]"));
    assert_eq!(
        resp.tool_calls.len(),
        1,
        "tool-bearing capped salvage must emit a truncated placeholder call so HarnessEngine continues instead of terminating"
    );
    assert_eq!(inner.recorded_calls().len(), 2);
}

#[tokio::test]
async fn effort_downshift_arms_on_long_turn_downshifts_next_and_clears_on_concise_turn() {
    let long_reasoning = "r".repeat(600);
    let short_reasoning = "ok".to_owned();
    let mk_done = |txt: &str| LlmResponse {
        model: "test-model".to_owned(),
        content: txt.to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: TokenUsage::default(),
        opaque_state: None,
    };
    let inner = Arc::new(ScriptedStreamProvider::new(
        vec![
            // Turn 1: exceeds watermark (500 chars) -> arms 2 downshift turns.
            vec![
                LlmStreamChunk::ReasoningDelta(long_reasoning),
                LlmStreamChunk::TextDelta("step 1".to_owned()),
                LlmStreamChunk::Done(mk_done("step 1")),
            ],
            // Turn 2: should be downshifted to Low; concise output (< 50% watermark) clears cooldown early.
            vec![
                LlmStreamChunk::ReasoningDelta(short_reasoning),
                LlmStreamChunk::TextDelta("step 2".to_owned()),
                LlmStreamChunk::Done(mk_done("step 2")),
            ],
            // Turn 3: cooldown cleared early -> stays at requested High.
            vec![
                LlmStreamChunk::TextDelta("step 3".to_owned()),
                LlmStreamChunk::Done(mk_done("step 3")),
            ],
        ],
        Duration::ZERO,
    ));
    let guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&inner) as Arc<dyn LlmProvider>,
        ReasoningPhaseGuardConfig {
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 10_000,
                max_reasoning_secs: 0,
            },
            focus: ReasoningPhaseLimits {
                max_reasoning_chars: 10_000,
                max_reasoning_secs: 0,
            },
            effort_downshift: EffortDownshiftConfig {
                watermark_chars: 500,
                watermark_turns: 2,
                salvage_turns: 3,
                clear_below_pct: 50,
            },
            repetition: RepetitionDetectorConfig::disabled(),
            ..ReasoningPhaseGuardConfig::default()
        },
    );

    for _ in 0..3 {
        let mut s = scope_reasoning_guard_tier(
            ReasoningGuardTier::Focus,
            guard.stream(sample_request(ReasoningEffort::High)),
        )
        .await
        .unwrap();
        while s.recv().await.is_some() {}
    }

    let calls = inner.recorded_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(
        calls[1].reasoning_effort,
        Some(ReasoningEffort::Low),
        "turn after watermark breach must hard-downshift effort to Low"
    );
    assert_eq!(
        calls[2].reasoning_effort,
        Some(ReasoningEffort::High),
        "concise turn below clear_below_pct must restore requested effort"
    );
    assert_eq!(guard.metrics().effort_downshifted_count(), 1);
}

#[tokio::test]
async fn lightweight_repetition_guard_allows_long_healthy_reasoning_and_aborts_novelty_collapse() {
    // 1. Healthy diverse reasoning > 18,000 chars must NOT be interrupted by lightweight guard.
    let subjects = [
        "scheduler", "allocator", "parser", "serializer", "dispatcher", "verifier", "compactor",
        "transport", "cache", "registry", "planner", "executor", "watcher", "indexer", "scanner",
        "router", "session", "ledger", "snapshot", "manifest",
    ];
    let verbs = [
        "validates", "propagates", "reconciles", "normalizes", "isolates", "aggregates",
        "preserves", "decouples", "coordinates", "evaluates", "persists", "resolves",
        "guarantees", "balances", "partitions", "synchronizes",
    ];
    let objects = [
        "immutable prefixes across restart boundaries",
        "atomic transaction logs during concurrent replay",
        "ephemeral buffers before downstream flush",
        "ordered event lineages after tree rollbacks",
        "bounded streaming previews without dropping chunks",
        "typed configuration overlays from user profiles",
        "strict schema invariants under partial failures",
        "canonical tool descriptors across adapter hops",
        "clean cancellation signals through nested tasks",
        "deterministic backoff windows during transient outages",
        "workspace ownership locks across daemon handoffs",
        "structured audit records for replay verification",
        "compact context summaries preserving pinned rules",
    ];
    let mut healthy_chunks = Vec::new();
    let mut total_healthy_chars = 0usize;
    let mut idx = 0usize;
    while total_healthy_chars < 19_000 {
        let s = subjects[idx % subjects.len()];
        let v = verbs[(idx / subjects.len() + idx * 3) % verbs.len()];
        let o = objects[(idx * 5 + idx / 7) % objects.len()];
        let extra = subjects[(idx * 7 + 3) % subjects.len()];
        let line = format!(
            "Examining how the {s} component {v} {o} while interacting with {extra} state.\n"
        );
        total_healthy_chars += line.len();
        healthy_chunks.push(LlmStreamChunk::ReasoningDelta(line));
        idx += 1;
    }
    healthy_chunks.push(LlmStreamChunk::TextDelta("healthy answer".to_owned()));
    healthy_chunks.push(LlmStreamChunk::Done(text_response("healthy answer", "test-model")));

    let healthy_inner = Arc::new(ScriptedStreamProvider::new(
        vec![healthy_chunks],
        Duration::ZERO,
    ));
    let mut cfg = ReasoningPhaseGuardConfig::lightweight_repetition_guard();
    cfg.salvage_settle_delay_ms = 0;
    let healthy_guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&healthy_inner) as Arc<dyn LlmProvider>,
        cfg.clone(),
    );
    let mut s = healthy_guard
        .stream(sample_request(ReasoningEffort::High))
        .await
        .unwrap();
    let mut final_text = String::new();
    while let Some(item) = s.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_text = resp.content;
        }
    }
    assert_eq!(final_text, "healthy answer");
    assert_eq!(
        healthy_guard.salvaged_count(),
        0,
        "lightweight guard must never cut off long diverse healthy reasoning"
    );

    // 2. Sustained prose repetition collapse must abort early, emit Reset, and salvage cleanly.
    let mut looping_chunks = vec![LlmStreamChunk::ReasoningDelta(
        "OPENING_ANCHOR: inspect target module layout carefully.\n".to_owned(),
    )];
    // Feed varied opening lines so warmup completes, then repeat a paragraph loop so S4 trips.
    let loop_para = "Actually, let me reconsider whether to run the full sweep or wait longer. \
        Maybe I should wait another minute and check again before calling any tool.\n";
    for _ in 0..60 {
        looping_chunks.push(LlmStreamChunk::ReasoningDelta(loop_para.to_owned()));
    }
    looping_chunks.push(LlmStreamChunk::Done(text_response("never reached", "test-model")));

    let salvage_chunks = vec![
        LlmStreamChunk::TextDelta("salvaged concise answer".to_owned()),
        LlmStreamChunk::Done(text_response("salvaged concise answer", "test-model")),
    ];
    let loop_inner = Arc::new(ScriptedStreamProvider::new(
        vec![looping_chunks, salvage_chunks],
        Duration::ZERO,
    ));
    let loop_guard = ReasoningPhaseGuardProvider::new(
        Arc::clone(&loop_inner) as Arc<dyn LlmProvider>,
        cfg,
    );
    let mut s2 = loop_guard
        .stream(sample_request(ReasoningEffort::High))
        .await
        .unwrap();
    let mut saw_reset = false;
    let mut salvaged_text = String::new();
    while let Some(item) = s2.recv().await {
        match item.unwrap() {
            LlmStreamChunk::Reset { .. } => saw_reset = true,
            LlmStreamChunk::Done(resp) => salvaged_text = resp.content,
            _ => {}
        }
    }
    assert!(saw_reset, "must emit Reset before forwarding salvage retry chunks");
    assert_eq!(salvaged_text, "salvaged concise answer");
    assert_eq!(loop_guard.salvaged_count(), 1);
    let calls = loop_inner.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].reasoning_effort, Some(ReasoningEffort::Minimal));
    let nudge = &calls[1].messages.last().unwrap().content;
    assert!(
        nudge.contains("OPENING_ANCHOR"),
        "salvage excerpt must preserve opening anchor: {nudge}"
    );
}
