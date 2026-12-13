//! Dual-phase streaming watchdog (`ReasoningPhaseGuardProvider`) that bounds runaway
//! `PureReasoning` deliberation and repetitive numeric simulation without ever truncating active
//! `SubstantiveEmission` (`TextDelta` or `ToolCallDelta`) streams.
//!
//! Guarantees:
//! - **Zero `crates/core/` changes**: operates as a pure `LlmProvider` decorator over
//!   `PrefixStabilityGuard` / `GenaiLlmProvider`.
//! - **Substantive-emission immunity**: once the first non-empty `TextDelta` or any
//!   `ToolCallDelta` arrives, the guard enters `StreamOutputPhase::SubstantiveEmission` and
//!   lifts all reasoning char/time/repetition limits so long tool-call arguments or wrap-up JSON
//!   never get truncated mid-flight.
//! - **Mandatory-thinking compatible salvage**: when `PureReasoning` exceeds the configured
//!   tier ceiling or enters repetitive simulation, the runaway stream is aborted, anchors are
//!   extracted (dropping repetitive simulation tails), and at most ONE salvage retry is issued
//!   with `static_system_prefix + tools` 100% byte-identical (`PrefixStabilityGuard` epoch 0),
//!   `ReasoningEffort::Minimal`, and dynamic tail prohibitions (skill-supplied or generic default).

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk,
    ReasoningEffort,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::reasoning_repetition::{ReasoningRepetitionDetector, RepetitionDetectorConfig};

pub const DEFAULT_PROBE_MAX_REASONING_CHARS: usize = 16_000;
pub const DEFAULT_PROBE_MAX_REASONING_SECS: u64 = 90;
pub const DEFAULT_FOCUS_MAX_REASONING_CHARS: usize = 36_000;
pub const DEFAULT_FOCUS_MAX_REASONING_SECS: u64 = 180;
pub const DEFAULT_WRAPUP_MAX_REASONING_CHARS: usize = 12_000;
pub const DEFAULT_WRAPUP_MAX_REASONING_SECS: u64 = 75;
pub const DEFAULT_SALVAGE_HEAD_CHARS: usize = 1_200;
pub const DEFAULT_SALVAGE_TAIL_CHARS: usize = 1_800;

/// Domain-agnostic fallback prohibition applied when no active skill declares custom
/// `prohibitions.on_reasoning_guard` entries.
pub const DEFAULT_REASONING_PROHIBITION: &str = "PROHIBITED: Do NOT perform repetitive arithmetic, table enumeration, or step-by-step simulation in internal reasoning. Offload all calculation and verification to an executable tool or script immediately.";

const STREAM_CHANNEL_CAPACITY: usize = 64;

tokio::task_local! {
    static ACTIVE_SALVAGE_HOOK: Arc<ReasoningSalvageHook>;
}

/// Runs `fut` with a per-worker [`ReasoningSalvageHook`] bound in task-local scope so
/// [`ReasoningPhaseGuardProvider::stream`] attributes salvage triggers accurately even when
/// multiple concurrent workers share a single `Arc<dyn LlmProvider>`.
pub async fn scope_reasoning_salvage_hook<F>(
    hook: Arc<ReasoningSalvageHook>,
    fut: F,
) -> F::Output
where
    F: Future,
{
    ACTIVE_SALVAGE_HOOK.scope(hook, fut).await
}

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

/// Reason why a pure-reasoning phase was cut short for salvage retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SalvageTrigger {
    CharsExceeded,
    SecsExceeded,
    RepetitiveSimulation,
}

impl SalvageTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CharsExceeded => "reasoning_chars_exceeded",
            Self::SecsExceeded => "reasoning_secs_exceeded",
            Self::RepetitiveSimulation => "reasoning_repetitive_simulation",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::CharsExceeded => 1,
            Self::SecsExceeded => 2,
            Self::RepetitiveSimulation => 3,
        }
    }

    fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::CharsExceeded),
            2 => Some(Self::SecsExceeded),
            3 => Some(Self::RepetitiveSimulation),
            _ => None,
        }
    }
}

/// Per-worker atomic hook notified whenever a scoped [`ReasoningPhaseGuardProvider::stream`]
/// call triggers salvage recovery.
#[derive(Debug, Default)]
pub struct ReasoningSalvageHook {
    count: AtomicU64,
    last_trigger: AtomicU8,
}

impl ReasoningSalvageHook {
    pub fn record(&self, trigger: SalvageTrigger) {
        self.last_trigger.store(trigger.to_u8(), Ordering::SeqCst);
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> (u64, Option<SalvageTrigger>) {
        let count = self.count.load(Ordering::SeqCst);
        let trigger = SalvageTrigger::from_u8(self.last_trigger.load(Ordering::SeqCst));
        (count, trigger)
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repetition_warmup_chars: Option<usize>,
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
    /// Brief settle pause after dropping a runaway upstream stream before opening the salvage
    /// stream so rate-limited gateways cleanly release the aborted connection slot first.
    #[serde(default = "default_salvage_settle_delay_ms")]
    pub salvage_settle_delay_ms: u64,
    #[serde(default)]
    pub repetition: RepetitionDetectorConfig,
    /// Optional domain prohibitions sourced from active `SKILL.md` frontmatter
    /// (`prohibitions.on_reasoning_guard`); falls back to [`DEFAULT_REASONING_PROHIBITION`].
    #[serde(default)]
    pub prohibitions: Vec<String>,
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
            salvage_settle_delay_ms: default_salvage_settle_delay_ms(),
            repetition: RepetitionDetectorConfig::default(),
            prohibitions: Vec::new(),
            model_overrides: Vec::new(),
        }
    }
}

fn default_salvage_settle_delay_ms() -> u64 {
    350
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
        if let Some(v) = rule.repetition_warmup_chars {
            eff.repetition.warmup_chars = v;
        }
        eff
    }
}

/// Returns non-empty trimmed prohibition lines, falling back to [`DEFAULT_REASONING_PROHIBITION`].
pub fn effective_reasoning_prohibitions(custom: &[String]) -> Vec<String> {
    let cleaned: Vec<String> = custom
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if cleaned.is_empty() {
        vec![DEFAULT_REASONING_PROHIBITION.to_owned()]
    } else {
        cleaned
    }
}

/// Shared atomic diagnostics for [`ReasoningPhaseGuardProvider`].
#[derive(Debug, Default)]
pub struct ReasoningPhaseGuardMetrics {
    reasoning_phase_salvaged: AtomicU64,
    repetitive_simulation_salvaged: AtomicU64,
}

impl ReasoningPhaseGuardMetrics {
    pub fn salvaged_count(&self) -> u64 {
        self.reasoning_phase_salvaged.load(Ordering::Relaxed)
    }

    pub fn repetitive_salvaged_count(&self) -> u64 {
        self.repetitive_simulation_salvaged.load(Ordering::Relaxed)
    }

    fn record_salvage(&self, trigger: SalvageTrigger) {
        self.reasoning_phase_salvaged
            .fetch_add(1, Ordering::Relaxed);
        if trigger == SalvageTrigger::RepetitiveSimulation {
            self.repetitive_simulation_salvaged
                .fetch_add(1, Ordering::Relaxed);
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
                format!(
                    "{head}\n\n[... {omitted} chars of repetitive middle deliberation omitted ...]\n\n{tail}"
                )
            }
            (false, false) => format!("{head}\n{tail}"),
        }
    }

    /// Renders only the opening decomposition anchor, explicitly discarding the trailing
    /// repetitive numeric simulation tail so salvage retries never re-prime mental arithmetic.
    fn render_head_only(&self) -> String {
        let head = self.head.trim();
        if head.is_empty() {
            return String::new();
        }
        let omitted = self.total_chars.saturating_sub(self.head_chars);
        if omitted > 0 {
            format!(
                "{head}\n\n[... {omitted} chars of repetitive numeric/simulation tail discarded ...]"
            )
        } else {
            head.to_owned()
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
    reason: SalvageTrigger,
    excerpt: &str,
    prohibitions: &[String],
) -> LlmRequest {
    let mut req = original.clone();
    req.reasoning_effort = Some(ReasoningEffort::Minimal);
    let is_wrapup = tier == ReasoningGuardTier::WrapUp || original.effective_tools().is_empty();
    let action_directive = if is_wrapup {
        "Stop deliberating immediately and emit ONLY the required final structured JSON response now."
    } else {
        "Stop deliberating immediately and emit your next concrete tool/script call (or final structured JSON verdict if ready) right now. Keep internal reasoning ultra-brief (<= 3 lines)."
    };
    let reason_summary = match reason {
        SalvageTrigger::RepetitiveSimulation => {
            "Your prior internal reasoning entered a repetitive manual calculation/simulation loop and was aborted early."
        }
        SalvageTrigger::CharsExceeded | SalvageTrigger::SecsExceeded => {
            "Your prior internal deliberation exceeded the single-turn reasoning cap and was cut short."
        }
    };
    let prohibition_block = if is_wrapup {
        String::new()
    } else {
        let lines = effective_reasoning_prohibitions(prohibitions);
        format!("\n{}", lines.join("\n"))
    };
    let nudge = if excerpt.is_empty() {
        format!("[REASONING BUDGET GUARD] {reason_summary}{prohibition_block}\n{action_directive}")
    } else {
        format!(
            "[REASONING BUDGET GUARD] {reason_summary}{prohibition_block}\nKey opening context preserved below:\n<reasoning_anchors>\n{excerpt}\n</reasoning_anchors>\n{action_directive}"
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
        if limits.is_unbounded() && !eff_cfg.repetition.is_enabled() {
            return self.inner.stream(request).await;
        }

        let call_hook = ACTIVE_SALVAGE_HOOK.try_with(Arc::clone).ok();
        let mut primary_stream = self.inner.stream(request.clone()).await?;
        let inner = Arc::clone(&self.inner);
        let metrics = Arc::clone(&self.metrics);
        let head_limit = eff_cfg.salvage_head_chars;
        let tail_limit = eff_cfg.salvage_tail_chars;
        let settle_delay_ms = eff_cfg.salvage_settle_delay_ms;
        let repetition_cfg = eff_cfg.repetition;
        let prohibitions = eff_cfg.prohibitions;
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            let mut phase = StreamOutputPhase::PureReasoning;
            let mut acc = HeadTailAccumulator::new(head_limit, tail_limit);
            let mut rep_detector = ReasoningRepetitionDetector::new(repetition_cfg);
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
                            let repetitive = rep_detector.push(&delta, acc.total_chars());
                            if tx.send(Ok(LlmStreamChunk::ReasoningDelta(delta))).await.is_err() {
                                return;
                            }
                            if repetitive {
                                trigger = Some(SalvageTrigger::RepetitiveSimulation);
                                break;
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

            // Actively drop the runaway upstream stream before initiating the salvage call,
            // allowing upstream gateways a brief settle pause to release the aborted slot.
            drop(primary_stream);
            if settle_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(settle_delay_ms)).await;
            }
            metrics.record_salvage(reason);
            if let Some(hook) = &call_hook {
                hook.record(reason);
            }
            tracing::warn!(
                tier = ?tier,
                trigger = reason.as_str(),
                reasoning_chars = acc.total_chars(),
                "reasoning_phase_salvaged: aborting runaway PureReasoning stream and issuing low-effort salvage retry"
            );

            let excerpt = if reason == SalvageTrigger::RepetitiveSimulation {
                acc.render_head_only()
            } else {
                acc.render_excerpt()
            };
            let salvage_req =
                build_salvage_request(&request, tier, reason, &excerpt, &prohibitions);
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
#[path = "reasoning_guard_tests.rs"]
mod tests;
