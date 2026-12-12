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
