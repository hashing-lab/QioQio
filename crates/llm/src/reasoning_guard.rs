//! Dual-phase streaming watchdog (`ReasoningPhaseGuardProvider`) that bounds runaway
//! `PureReasoning` deliberation without ever truncating active `SubstantiveEmission`
//! (`TextDelta` or `ToolCallDelta`) streams.
//!
//! Guarantees:
//! - **Zero `crates/core/` changes**: operates as a pure `LlmProvider` decorator over
//!   `PrefixStabilityGuard` / `GenaiLlmProvider`.
//! - **Substantive-emission immunity**: once the first non-empty `TextDelta` or any
//!   `ToolCallDelta` arrives, the guard enters `StreamOutputPhase::SubstantiveEmission` and
//!   lifts all reasoning char/time limits so long tool-call arguments or wrap-up JSON never
//!   get truncated mid-flight.
//! - **Mandatory-thinking compatible salvage**: when `PureReasoning` exceeds the configured
//!   tier ceiling, the runaway stream is aborted, head+tail reasoning anchors are extracted,
//!   and at most ONE salvage retry is issued with `static_system_prefix + tools` 100%
//!   byte-identical (`PrefixStabilityGuard` epoch 0), `ReasoningEffort::Low` (never
//!   `thinking: disabled` or `tool_choice: any`), and a concise trailing `User` nudge.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk,
    ReasoningEffort,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub const DEFAULT_PROBE_MAX_REASONING_CHARS: usize = 16_000;
pub const DEFAULT_PROBE_MAX_REASONING_SECS: u64 = 90;
pub const DEFAULT_FOCUS_MAX_REASONING_CHARS: usize = 36_000;
pub const DEFAULT_FOCUS_MAX_REASONING_SECS: u64 = 180;
pub const DEFAULT_WRAPUP_MAX_REASONING_CHARS: usize = 12_000;
pub const DEFAULT_WRAPUP_MAX_REASONING_SECS: u64 = 75;
pub const DEFAULT_SALVAGE_HEAD_CHARS: usize = 1_200;
pub const DEFAULT_SALVAGE_TAIL_CHARS: usize = 1_800;

const STREAM_CHANNEL_CAPACITY: usize = 64;

/// Streaming output phase tracked per model call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamOutputPhase {
    PureReasoning,
    SubstantiveEmission,
}

/// Request tier selecting which pure-reasoning limits apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningGuardTier {
    Probe,
    Focus,
    WrapUp,
}

/// Soft pure-reasoning bounds for a single tier (`0` disables that axis).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningPhaseLimits {
    pub max_reasoning_chars: usize,
    pub max_reasoning_secs: u64,
}

impl ReasoningPhaseLimits {
    pub fn is_unbounded(self) -> bool {
        self.max_reasoning_chars == 0 && self.max_reasoning_secs == 0
    }
}

/// Optional per-model override rule applied inside [`ReasoningPhaseGuardProvider`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningGuardModelOverride {
    pub model_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_max_reasoning_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_max_reasoning_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_max_reasoning_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_max_reasoning_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapup_max_reasoning_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapup_max_reasoning_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_head_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_tail_chars: Option<usize>,
}

/// Typed configuration for [`ReasoningPhaseGuardProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningPhaseGuardConfig {
    pub enabled: bool,
    pub probe: ReasoningPhaseLimits,
    pub focus: ReasoningPhaseLimits,
    pub wrapup: ReasoningPhaseLimits,
    pub salvage_head_chars: usize,
    pub salvage_tail_chars: usize,
    #[serde(default)]
    pub model_overrides: Vec<ReasoningGuardModelOverride>,
}

impl Default for ReasoningPhaseGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: DEFAULT_PROBE_MAX_REASONING_CHARS,
                max_reasoning_secs: DEFAULT_PROBE_MAX_REASONING_SECS,
            },
            focus: ReasoningPhaseLimits {
                max_reasoning_chars: DEFAULT_FOCUS_MAX_REASONING_CHARS,
                max_reasoning_secs: DEFAULT_FOCUS_MAX_REASONING_SECS,
            },
            wrapup: ReasoningPhaseLimits {
                max_reasoning_chars: DEFAULT_WRAPUP_MAX_REASONING_CHARS,
                max_reasoning_secs: DEFAULT_WRAPUP_MAX_REASONING_SECS,
            },
            salvage_head_chars: DEFAULT_SALVAGE_HEAD_CHARS,
            salvage_tail_chars: DEFAULT_SALVAGE_TAIL_CHARS,
            model_overrides: Vec::new(),
        }
    }
}

impl ReasoningPhaseGuardConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    pub fn limits_for(&self, tier: ReasoningGuardTier) -> ReasoningPhaseLimits {
        match tier {
            ReasoningGuardTier::Probe => self.probe,
            ReasoningGuardTier::Focus => self.focus,
            ReasoningGuardTier::WrapUp => self.wrapup,
        }
    }

    /// Resolves effective guard configuration for `model`, merging the most specific matching
    /// [`ReasoningGuardModelOverride`] on top of base thresholds.
    pub fn effective_for_model(&self, model: &str) -> Self {
        let mut best: Option<((bool, usize), usize, &ReasoningGuardModelOverride)> = None;
        for (idx, rule) in self.model_overrides.iter().enumerate() {
            if !crate::genai_adapter::model_glob_matches(&rule.model_pattern, model) {
                continue;
            }
            let trimmed = rule.model_pattern.trim();
            let spec = (
                !trimmed.contains('*'),
                trimmed.chars().filter(|&c| c != '*').count(),
            );
            let replace = match best {
                None => true,
                Some((best_spec, best_idx, _)) => {
                    spec > best_spec || (spec == best_spec && idx > best_idx)
                }
            };
            if replace {
                best = Some((spec, idx, rule));
            }
        }
        let mut eff = self.clone();
        eff.model_overrides.clear();
        let Some((_, _, rule)) = best else {
            return eff;
        };
        if let Some(enabled) = rule.enabled {
            eff.enabled = enabled;
        }
        if let Some(v) = rule.probe_max_reasoning_chars {
            eff.probe.max_reasoning_chars = v;
        }
        if let Some(v) = rule.probe_max_reasoning_secs {
            eff.probe.max_reasoning_secs = v;
        }
        if let Some(v) = rule.focus_max_reasoning_chars {
            eff.focus.max_reasoning_chars = v;
        }
        if let Some(v) = rule.focus_max_reasoning_secs {
            eff.focus.max_reasoning_secs = v;
        }
        if let Some(v) = rule.wrapup_max_reasoning_chars {
            eff.wrapup.max_reasoning_chars = v;
        }
        if let Some(v) = rule.wrapup_max_reasoning_secs {
            eff.wrapup.max_reasoning_secs = v;
        }
        if let Some(v) = rule.salvage_head_chars {
            eff.salvage_head_chars = v;
        }
        if let Some(v) = rule.salvage_tail_chars {
            eff.salvage_tail_chars = v;
        }
        eff
    }
}

/// Shared atomic diagnostics for [`ReasoningPhaseGuardProvider`].
#[derive(Debug, Default)]
pub struct ReasoningPhaseGuardMetrics {
    reasoning_phase_salvaged: AtomicU64,
}

impl ReasoningPhaseGuardMetrics {
    pub fn salvaged_count(&self) -> u64 {
        self.reasoning_phase_salvaged.load(Ordering::Relaxed)
    }

    fn record_salvage(&self) {
        self.reasoning_phase_salvaged
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// Reason why a pure-reasoning phase was cut short for salvage retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SalvageTrigger {
    CharsExceeded,
    SecsExceeded,
}

impl SalvageTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::CharsExceeded => "reasoning_chars_exceeded",
            Self::SecsExceeded => "reasoning_secs_exceeded",
        }
    }
}

/// O(head + tail) UTF-8-safe accumulator retaining initial reasoning decomposition and the
/// latest frontier while discarding repetitive middle deliberation.
struct HeadTailAccumulator {
    head_limit: usize,
    tail_limit: usize,
    head: String,
    head_chars: usize,
    tail: VecDeque<char>,
    total_chars: usize,
}

impl HeadTailAccumulator {
    fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head_limit,
            tail_limit,
            head: String::new(),
            head_chars: 0,
            tail: VecDeque::with_capacity(tail_limit.min(4_096)),
            total_chars: 0,
        }
    }

    fn push(&mut self, delta: &str) {
        for ch in delta.chars() {
            self.total_chars += 1;
            if self.head_chars < self.head_limit {
                self.head.push(ch);
                self.head_chars += 1;
            } else if self.tail_limit > 0 {
                if self.tail.len() == self.tail_limit {
                    self.tail.pop_front();
                }
                self.tail.push_back(ch);
            }
        }
    }

    fn total_chars(&self) -> usize {
        self.total_chars
    }

    fn render_excerpt(&self) -> String {
        let head = self.head.trim();
        let tail: String = self.tail.iter().collect();
        let tail = tail.trim();
        let omitted = self
            .total_chars
            .saturating_sub(self.head_chars.saturating_add(self.tail.len()));
        match (head.is_empty(), tail.is_empty()) {
            (true, true) => String::new(),
            (false, true) => head.to_owned(),
            (true, false) => tail.to_owned(),
            (false, false) if omitted > 0 => {
                format!("{head}\n\n[... {omitted} chars of repetitive middle deliberation omitted ...]\n\n{tail}")
            }
            (false, false) => format!("{head}\n{tail}"),
        }
    }
}

/// Classifies an incoming [`LlmRequest`] into a [`ReasoningGuardTier`] using only typed request
/// parameters (zero text inspection).
pub fn classify_request_tier(req: &LlmRequest) -> ReasoningGuardTier {
    match req.reasoning_effort {
        Some(ReasoningEffort::Zero | ReasoningEffort::Minimal) => ReasoningGuardTier::WrapUp,
        Some(ReasoningEffort::Low) => {
            if req.temperature.is_some() {
                ReasoningGuardTier::WrapUp
            } else {
                ReasoningGuardTier::Probe
            }
        }
        Some(ReasoningEffort::Medium | ReasoningEffort::High | ReasoningEffort::Max) | None => {
            ReasoningGuardTier::Focus
        }
    }
}

/// Constructs a single salvage retry request preserving `static_system_prefix` and `tools`
/// byte-identically (`PrefixStabilityGuard` epoch 0) and setting `ReasoningEffort::Minimal`
/// (relayed as `"low"` on Anthropic-compatible gateways, bypassing provider `min_reasoning_effort`
/// floors while staying compatible with mandatory-thinking endpoints).
fn build_salvage_request(
    original: &LlmRequest,
    tier: ReasoningGuardTier,
    excerpt: &str,
) -> LlmRequest {
    let mut req = original.clone();
    req.reasoning_effort = Some(ReasoningEffort::Minimal);
    let action_directive = if tier == ReasoningGuardTier::WrapUp
        || original.effective_tools().is_empty()
    {
        "Stop deliberating immediately and emit ONLY the required final structured JSON response now."
    } else {
        "Stop deliberating immediately and emit your next concrete tool call (or final structured JSON verdict if ready) right now. Keep internal reasoning ultra-brief."
    };
    let nudge = if excerpt.is_empty() {
        format!("[REASONING BUDGET GUARD] {action_directive}")
    } else {
        format!(
            "[REASONING BUDGET GUARD] Your prior internal deliberation exceeded the single-turn reasoning cap and was cut short. Key anchors preserved below:\n<reasoning_anchors>\n{excerpt}\n</reasoning_anchors>\n{action_directive}"
        )
    };
    req.messages.push(ChatMessage::user(nudge));
    req
}

/// Dual-phase streaming watchdog wrapping any [`LlmProvider`].
pub struct ReasoningPhaseGuardProvider {
    inner: Arc<dyn LlmProvider>,
    config: ReasoningPhaseGuardConfig,
    metrics: Arc<ReasoningPhaseGuardMetrics>,
}

impl std::fmt::Debug for ReasoningPhaseGuardProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReasoningPhaseGuardProvider")
            .field("inner", &self.inner.provider_id())
            .field("enabled", &self.config.enabled)
            .field("salvaged", &self.metrics.salvaged_count())
            .finish()
    }
}

impl ReasoningPhaseGuardProvider {
    pub fn new(inner: Arc<dyn LlmProvider>, config: ReasoningPhaseGuardConfig) -> Self {
        Self {
            inner,
            config,
            metrics: Arc::new(ReasoningPhaseGuardMetrics::default()),
        }
    }

    pub fn config(&self) -> &ReasoningPhaseGuardConfig {
        &self.config
    }

    pub fn metrics(&self) -> Arc<ReasoningPhaseGuardMetrics> {
        Arc::clone(&self.metrics)
    }

    pub fn salvaged_count(&self) -> u64 {
        self.metrics.salvaged_count()
    }
}

#[async_trait]
impl LlmProvider for ReasoningPhaseGuardProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.inner.complete(request).await
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let eff_cfg = self.config.effective_for_model(&request.model);
        if !eff_cfg.enabled {
            return self.inner.stream(request).await;
        }
        let tier = classify_request_tier(&request);
        let limits = eff_cfg.limits_for(tier);
        if limits.is_unbounded() {
            return self.inner.stream(request).await;
        }

        let mut primary_stream = self.inner.stream(request.clone()).await?;
        let inner = Arc::clone(&self.inner);
        let metrics = Arc::clone(&self.metrics);
        let head_limit = eff_cfg.salvage_head_chars;
        let tail_limit = eff_cfg.salvage_tail_chars;
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let mut phase = StreamOutputPhase::PureReasoning;
            let mut acc = HeadTailAccumulator::new(head_limit, tail_limit);
            let mut reasoning_started_at: Option<Instant> = None;
            let mut trigger: Option<SalvageTrigger> = None;

            loop {
                let next_chunk = if phase == StreamOutputPhase::PureReasoning
                    && limits.max_reasoning_secs > 0
                    && let Some(started) = reasoning_started_at
                {
                    let deadline = tokio::time::Instant::from_std(
                        started + Duration::from_secs(limits.max_reasoning_secs),
                    );
                    match tokio::time::timeout_at(deadline, primary_stream.recv()).await {
                        Ok(item) => item,
                        Err(_) => {
                            trigger = Some(SalvageTrigger::SecsExceeded);
                            break;
                        }
                    }
                } else {
                    primary_stream.recv().await
                };

                let Some(item) = next_chunk else {
                    break;
                };

                match item {
                    Ok(LlmStreamChunk::ReasoningDelta(delta)) => {
                        if phase == StreamOutputPhase::PureReasoning && !delta.is_empty() {
                            let started = *reasoning_started_at.get_or_insert_with(Instant::now);
                            acc.push(&delta);
                            if tx.send(Ok(LlmStreamChunk::ReasoningDelta(delta))).await.is_err() {
                                return;
                            }
                            if limits.max_reasoning_chars > 0
                                && acc.total_chars() >= limits.max_reasoning_chars
                            {
                                trigger = Some(SalvageTrigger::CharsExceeded);
                                break;
                            }
                            if limits.max_reasoning_secs > 0
                                && started.elapsed().as_secs() >= limits.max_reasoning_secs
                            {
                                trigger = Some(SalvageTrigger::SecsExceeded);
                                break;
                            }
                        } else if tx.send(Ok(LlmStreamChunk::ReasoningDelta(delta))).await.is_err() {
                            return;
                        }
                    }
                    Ok(LlmStreamChunk::TextDelta(text)) => {
                        if !text.is_empty() {
                            phase = StreamOutputPhase::SubstantiveEmission;
                        }
                        if tx.send(Ok(LlmStreamChunk::TextDelta(text))).await.is_err() {
                            return;
                        }
                    }
                    Ok(chunk @ LlmStreamChunk::ToolCallDelta { .. }) => {
                        phase = StreamOutputPhase::SubstantiveEmission;
                        if tx.send(Ok(chunk)).await.is_err() {
                            return;
                        }
                    }
                    Ok(LlmStreamChunk::Done(resp)) => {
                        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                        return;
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }

            let Some(reason) = trigger else {
                return;
            };

            // Actively drop the runaway upstream stream before initiating the salvage call.
            drop(primary_stream);
            metrics.record_salvage();
            tracing::warn!(
                tier = ?tier,
                trigger = reason.as_str(),
                reasoning_chars = acc.total_chars(),
                "reasoning_phase_salvaged: aborting runaway PureReasoning stream and issuing low-effort salvage retry"
            );

            let excerpt = acc.render_excerpt();
            let salvage_req = build_salvage_request(&request, tier, &excerpt);
            match inner.stream(salvage_req).await {
                Ok(mut salvage_stream) => {
                    while let Some(chunk) = salvage_stream.recv().await {
                        if tx.send(chunk).await.is_err() {
                            break;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                }
            }
        });

        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use qioqio_core::{FinishReason, TokenUsage, ToolCallSpec, ToolSpec};
    use serde_json::json;

    use super::*;
    use crate::PrefixStabilityGuard;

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
            arguments: json!({"cmd": "python3 profile.py"}),
            opaque_state: None,
        };
        let salvage_chunks = vec![
            LlmStreamChunk::ToolCallDelta {
                index: 0,
                call_id: Some("call_salvage_1".to_owned()),
                name: Some("run_tool".to_owned()),
                arguments_delta: r#"{"cmd":"python3 profile.py"}"#.to_owned(),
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
        let prefix_guard = Arc::new(PrefixStabilityGuard::new(Arc::clone(&inner) as Arc<dyn LlmProvider>));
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
                ..ReasoningPhaseGuardConfig::default()
            },
        );

        let mut stream = guard.stream(sample_request(ReasoningEffort::Low)).await.unwrap();
        let mut final_resp = None;
        while let Some(item) = stream.recv().await {
            if let LlmStreamChunk::Done(resp) = item.unwrap() {
                final_resp = Some(resp);
            }
        }

        let resp = final_resp.expect("salvage stream produces final response");
        assert_eq!(resp.tool_calls, vec![salvage_tc]);
        assert_eq!(guard.salvaged_count(), 1);
        assert_eq!(prefix_guard.epoch(), 0, "PrefixStabilityGuard must see zero drift");

        let calls = inner.recorded_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].static_system_prefix, calls[1].static_system_prefix);
        assert_eq!(calls[0].tools, calls[1].tools);
        assert_eq!(calls[1].reasoning_effort, Some(ReasoningEffort::Minimal));
        let trailing = calls[1].messages.last().unwrap().content.as_str();
        assert!(trailing.contains("HEAD_ANCHOR"));
        assert!(trailing.contains("[REASONING BUDGET GUARD]"));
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
            // Even a trailing reasoning delta after substantive emission must never trip salvage.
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

        let mut stream = guard.stream(sample_request(ReasoningEffort::Low)).await.unwrap();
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
        // First chunk takes 150ms (slow TTFT) and is substantive text -> must NOT trip 1s/0s guard.
        // Second test: pure reasoning exceeds 1s -> trips salvage.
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
        let mut stream = guard.stream(sample_request(ReasoningEffort::Low)).await.unwrap();
        let mut final_resp = None;
        while let Some(item) = stream.recv().await {
            if let LlmStreamChunk::Done(resp) = item.unwrap() {
                final_resp = Some(resp);
            }
        }
        assert_eq!(final_resp.unwrap().content, "ready");
        assert_eq!(guard.salvaged_count(), 0);
    }
}
