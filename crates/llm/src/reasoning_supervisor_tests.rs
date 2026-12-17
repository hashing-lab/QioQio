use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse,
    LlmStream, LlmStreamChunk, ReasoningEffort, TokenUsage, ToolSpec,
};
use tokio::sync::mpsc;

use crate::PrefixStabilityGuard;
use crate::reasoning_guard::{
    ReasoningPhaseGuardConfig, ReasoningPhaseGuardProvider, ReasoningPhaseLimits,
};
use crate::reasoning_guard_obs::{
    ReasoningCallHook, ReasoningEndedBy, SalvageTrigger, scope_reasoning_call_hook,
};
use crate::reasoning_repetition::RepetitionDetectorConfig;
use crate::reasoning_spin::{SpinDetectorConfig, SpinDetectorMode};
use crate::reasoning_supervisor::ReasoningSupervisorConfig;

struct ScriptedWorkerProvider {
    calls: Mutex<Vec<LlmRequest>>,
    scripts: Mutex<VecDeque<Vec<LlmStreamChunk>>>,
    delay_per_chunk: Duration,
}

impl ScriptedWorkerProvider {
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
impl LlmProvider for ScriptedWorkerProvider {
    fn provider_id(&self) -> &str {
        "scripted-worker"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        unreachable!("worker provider only serves stream() when supervisor provider is separate")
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

enum ScriptedSupervisorReply {
    Text(String),
    Error(String),
}

struct ScriptedSupervisorProvider {
    calls: Mutex<Vec<LlmRequest>>,
    replies: Mutex<VecDeque<ScriptedSupervisorReply>>,
    delay: Duration,
}

impl ScriptedSupervisorProvider {
    fn new(replies: Vec<ScriptedSupervisorReply>, delay: Duration) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
            delay,
        }
    }

    fn recorded_calls(&self) -> Vec<LlmRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedSupervisorProvider {
    fn provider_id(&self) -> &str {
        "scripted-supervisor"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.calls.lock().unwrap().push(request);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        let next = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ScriptedSupervisorReply::Text(r#"{"verdict":"continue"}"#.to_owned()));
        match next {
            ScriptedSupervisorReply::Text(content) => Ok(LlmResponse {
                content,
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                model: "supervisor-model".to_owned(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
            ScriptedSupervisorReply::Error(msg) => Err(CoreError::Model(msg)),
        }
    }

    async fn stream(&self, _request: LlmRequest) -> CoreResult<LlmStream> {
        unreachable!("supervisor uses complete()")
    }
}

fn done_chunk(content: &str) -> LlmStreamChunk {
    LlmStreamChunk::Done(LlmResponse {
        content: content.to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        model: "worker-model".to_owned(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    })
}

fn sample_worker_request() -> LlmRequest {
    LlmRequest {
        model: "worker-model".to_owned(),
        static_system_prefix: "FROZEN_WORKER_PREFIX".to_owned(),
        messages: vec![ChatMessage::user("Analyze this protocol implementation")],
        tools: vec![ToolSpec::new(
            "run_script",
            "Execute a short verification script",
            Default::default(),
        )],
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Low),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

async fn drain_stream(mut stream: LlmStream) -> Vec<LlmStreamChunk> {
    let mut out = Vec::new();
    while let Some(item) = stream.recv().await {
        out.push(item.expect("stream chunk ok"));
    }
    out
}

#[tokio::test]
async fn healthy_long_reasoning_continues_uninterrupted_with_prefix_guard() {
    // 10 chunks * 400 chars = 4000 chars of healthy reasoning, followed by substantive text.
    let mut chunks: Vec<LlmStreamChunk> = (0..10)
        .map(|i| {
            LlmStreamChunk::ReasoningDelta(format!(
                "Step {i}: analyzing independent protocol stage {i} and mapping state transitions. {}",
                "reasoning-detail ".repeat(20)
            ))
        })
        .collect();
    chunks.push(LlmStreamChunk::TextDelta("Final verified conclusion".to_owned()));
    chunks.push(done_chunk("Final verified conclusion"));

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![chunks],
        Duration::from_millis(8),
    ));
    let prefix_guarded = Arc::new(PrefixStabilityGuard::new(raw_worker.clone()));
    let supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![ScriptedSupervisorReply::Text(
            r#"{"verdict":"continue","pathology":"none","guidance":"productive synthesis"}"#
                .to_owned(),
        )],
        Duration::from_millis(5),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 1_200,
            recheck_interval_chars: 10_000,
            max_checks: 3,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(prefix_guarded.clone(), cfg)
        .with_supervisor_provider(supervisor.clone());
    let hook = Arc::new(ReasoningCallHook::default());

    let stream = scope_reasoning_call_hook(hook.clone(), guard.stream(sample_worker_request()))
        .await
        .expect("stream opens");
    let emitted = drain_stream(stream).await;

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "Final verified conclusion")));
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(guard.metrics().supervisor_checks_count(), 1);
    assert_eq!(guard.metrics().supervisor_continues_count(), 1);
    assert_eq!(guard.metrics().supervisor_aborts_count(), 0);
    assert_eq!(guard.metrics().supervisor_errors_count(), 0);
    assert_eq!(prefix_guarded.epoch(), 0);
    assert_eq!(raw_worker.recorded_calls().len(), 1);
    assert_eq!(supervisor.recorded_calls().len(), 1);
    assert_eq!(
        hook.latest_observation().unwrap().ended_by,
        ReasoningEndedBy::Substantive
    );
}

#[tokio::test]
async fn pathological_simulation_aborts_with_supervisor_guidance_and_head_only_anchor() {
    let mut primary_chunks = vec![LlmStreamChunk::ReasoningDelta(format!(
        "OPENING_ANCHOR_KEEP: we should test the cipher key schedule cleanly. {}",
        "a".repeat(300)
    ))];
    for i in 0..25 {
        primary_chunks.push(LlmStreamChunk::ReasoningDelta(format!(
            "TAIL_DISCARD_ITER_{i}: manually computing 0x{i:02x} ^ 0x5a = 0x{:02x} and shifting... {}",
            i ^ 0x5a,
            "b".repeat(120)
        )));
    }
    primary_chunks.push(done_chunk("never reached"));

    let salvage_chunks = vec![
        LlmStreamChunk::TextDelta("Switched to python script".to_owned()),
        done_chunk("Switched to python script"),
    ];

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![primary_chunks, salvage_chunks],
        Duration::from_millis(10),
    ));
    let prefix_guarded = Arc::new(PrefixStabilityGuard::new(raw_worker.clone()));
    let supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![ScriptedSupervisorReply::Text(
            r#"{"verdict":"abort","pathology":"manual_simulation","guidance":"Stop doing manual XOR iterations; immediately call run_script to compute it."}"#.to_owned(),
        )],
        Duration::from_millis(5),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_head_chars: 250,
        salvage_tail_chars: 250,
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 600,
            recheck_interval_chars: 5_000,
            max_checks: 3,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(prefix_guarded.clone(), cfg)
        .with_supervisor_provider(supervisor.clone());
    let hook = Arc::new(ReasoningCallHook::default());

    let stream = scope_reasoning_call_hook(hook.clone(), guard.stream(sample_worker_request()))
        .await
        .expect("stream opens");
    let emitted = drain_stream(stream).await;

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "Switched to python script")));
    assert_eq!(guard.salvaged_count(), 1);
    assert_eq!(guard.metrics().supervisor_aborts_count(), 1);
    assert_eq!(hook.snapshot(), (1, Some(SalvageTrigger::SupervisorAborted)));
    assert_eq!(
        hook.latest_observation().unwrap().ended_by,
        ReasoningEndedBy::Salvaged(SalvageTrigger::SupervisorAborted)
    );
    assert_eq!(prefix_guarded.epoch(), 0);

    let worker_calls = raw_worker.recorded_calls();
    assert_eq!(worker_calls.len(), 2);
    let salvage_req = &worker_calls[1];
    assert_eq!(salvage_req.static_system_prefix, "FROZEN_WORKER_PREFIX");
    assert_eq!(salvage_req.reasoning_effort, Some(ReasoningEffort::Minimal));
    let nudge = &salvage_req.messages.last().unwrap().content;
    assert!(
        nudge.contains("Supervisor guidance: Stop doing manual XOR iterations; immediately call run_script to compute it."),
        "missing supervisor guidance in nudge: {nudge}"
    );
    assert!(
        nudge.contains("OPENING_ANCHOR_KEEP"),
        "expected opening anchor preserved: {nudge}"
    );
    assert!(
        !nudge.contains("TAIL_DISCARD_ITER_"),
        "expected manual_simulation tail discarded: {nudge}"
    );
}

#[tokio::test]
async fn supervisor_error_and_malformed_json_fail_open_without_aborting() {
    let mut chunks: Vec<LlmStreamChunk> = (0..10)
        .map(|i| LlmStreamChunk::ReasoningDelta(format!("thought-{i}: {}", "x".repeat(200))))
        .collect();
    chunks.push(LlmStreamChunk::TextDelta("completed safely".to_owned()));
    chunks.push(done_chunk("completed safely"));

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![chunks],
        Duration::from_millis(8),
    ));
    let supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![
            ScriptedSupervisorReply::Error("upstream 503".to_owned()),
            ScriptedSupervisorReply::Text("not valid json".to_owned()),
        ],
        Duration::from_millis(2),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 400,
            recheck_interval_chars: 500,
            max_checks: 2,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(raw_worker, cfg)
        .with_supervisor_provider(supervisor);

    let stream = guard.stream(sample_worker_request()).await.unwrap();
    let emitted = drain_stream(stream).await;

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "completed safely")));
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(guard.metrics().supervisor_checks_count(), 2);
    assert_eq!(guard.metrics().supervisor_errors_count(), 2);
}

#[tokio::test]
async fn slow_supervisor_never_blocks_worker_substantive_completion() {
    let chunks = vec![
        LlmStreamChunk::ReasoningDelta("r".repeat(600)),
        LlmStreamChunk::TextDelta("fast substantive output".to_owned()),
        done_chunk("fast substantive output"),
    ];

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![chunks],
        Duration::from_millis(5),
    ));
    let slow_supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![ScriptedSupervisorReply::Text(
            r#"{"verdict":"abort","pathology":"other","guidance":"too late"}"#.to_owned(),
        )],
        Duration::from_secs(5),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 400,
            recheck_interval_chars: 5_000,
            max_checks: 2,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(raw_worker, cfg)
        .with_supervisor_provider(slow_supervisor);

    let started = Instant::now();
    let stream = guard.stream(sample_worker_request()).await.unwrap();
    let emitted = drain_stream(stream).await;
    let elapsed = started.elapsed();

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "fast substantive output")));
    assert!(
        elapsed < Duration::from_secs(1),
        "slow supervisor blocked worker completion: {elapsed:?}"
    );
    assert_eq!(guard.salvaged_count(), 0);
}

#[tokio::test]
async fn early_spin_signal_escalates_to_supervisor_instead_of_blind_abort() {
    // Emit high symbolic density past warmup + early_spin_check_chars; supervisor says continue.
    let mut chunks: Vec<LlmStreamChunk> = (0..12)
        .map(|i| {
            LlmStreamChunk::ReasoningDelta(format!(
                "0x{:04x} ^ 0x{:04x} + 0x{:04x} = 0x{:04x} | 0x{:04x} & 0xff ",
                i * 17 + 1,
                i * 31 + 3,
                i * 13 + 7,
                i * 19 + 11,
                i * 23 + 5,
            )
            .repeat(8))
        })
        .collect();
    chunks.push(LlmStreamChunk::TextDelta("legitimate binary disassembly finished".to_owned()));
    chunks.push(done_chunk("legitimate binary disassembly finished"));

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![chunks],
        Duration::from_millis(6),
    ));
    let supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![ScriptedSupervisorReply::Text(
            r#"{"verdict":"continue","pathology":"none","guidance":"reading disassembly, not looping"}"#.to_owned(),
        )],
        Duration::from_millis(2),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        spin: SpinDetectorConfig {
            mode: SpinDetectorMode::Enforce,
            warmup_chars: 500,
            window_chars: 256,
            consecutive_windows: 2,
            symbolic_density_mode: Some(SpinDetectorMode::Enforce),
            symbolic_density_max_cap_chars: Some(1_000),
            ..Default::default()
        },
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 50_000,
            early_spin_check_chars: 1_200,
            recheck_interval_chars: 20_000,
            max_checks: 3,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(raw_worker, cfg)
        .with_supervisor_provider(supervisor.clone());

    let stream = guard.stream(sample_worker_request()).await.unwrap();
    let emitted = drain_stream(stream).await;

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "legitimate binary disassembly finished")));
    assert_eq!(guard.salvaged_count(), 0);
    assert_eq!(guard.metrics().supervisor_checks_count(), 1);
    assert_eq!(guard.metrics().supervisor_continues_count(), 1);
    let sup_calls = supervisor.recorded_calls();
    let sup_prompt = &sup_calls[0].messages[0].content;
    assert!(
        sup_prompt.contains("deterministic_spin_signal: symbolic_density"),
        "expected spin signal forwarded to supervisor: {sup_prompt}"
    );
}

#[tokio::test]
async fn multi_checkpoint_continue_then_abort_on_second_check() {
    let mut primary_chunks: Vec<LlmStreamChunk> = (0..30)
        .map(|i| {
            LlmStreamChunk::ReasoningDelta(format!(
                "CHK_{i:02}: oscillating between option A and option B without testing. {}",
                "z".repeat(120)
            ))
        })
        .collect();
    primary_chunks.push(done_chunk("never reached"));

    let salvage_chunks = vec![
        LlmStreamChunk::TextDelta("Recovered on second checkpoint".to_owned()),
        done_chunk("Recovered on second checkpoint"),
    ];

    let raw_worker = Arc::new(ScriptedWorkerProvider::new(
        vec![primary_chunks, salvage_chunks],
        Duration::from_millis(8),
    ));
    let supervisor = Arc::new(ScriptedSupervisorProvider::new(
        vec![
            ScriptedSupervisorReply::Text(
                r#"{"verdict":"continue","pathology":"none","guidance":"give it a bit more room"}"#
                    .to_owned(),
            ),
            ScriptedSupervisorReply::Text(
                r#"{"verdict":"abort","pathology":"circular_loop","guidance":"Stop oscillating; test option A via tool call now."}"#.to_owned(),
            ),
        ],
        Duration::from_millis(2),
    ));

    let cfg = ReasoningPhaseGuardConfig {
        enabled: true,
        probe: ReasoningPhaseLimits {
            max_reasoning_chars: 100_000,
            max_reasoning_secs: 0,
        },
        salvage_settle_delay_ms: 0,
        repetition: RepetitionDetectorConfig::disabled(),
        supervisor: ReasoningSupervisorConfig {
            enabled: true,
            probe_check_chars: 400,
            recheck_interval_chars: 500,
            max_checks: 4,
            ..Default::default()
        },
        ..Default::default()
    };

    let guard = ReasoningPhaseGuardProvider::new(raw_worker.clone(), cfg)
        .with_supervisor_provider(supervisor);

    let stream = guard.stream(sample_worker_request()).await.unwrap();
    let emitted = drain_stream(stream).await;

    assert!(emitted.iter().any(|c| matches!(c, LlmStreamChunk::TextDelta(t) if t == "Recovered on second checkpoint")));
    assert_eq!(guard.metrics().supervisor_checks_count(), 2);
    assert_eq!(guard.metrics().supervisor_continues_count(), 1);
    assert_eq!(guard.metrics().supervisor_aborts_count(), 1);
    assert_eq!(guard.salvaged_count(), 1);
    let worker_calls = raw_worker.recorded_calls();
    let salvage_nudge = &worker_calls[1].messages.last().unwrap().content;
    assert!(salvage_nudge.contains("Stop oscillating; test option A via tool call now."));
}
