//! Guard tier scoping, O(1) incremental reasoning telemetry counters, structured
//! `reasoning_observation` emission, and [`ReasoningCallHook`] (backward-compatible superset of
//! [`ReasoningSalvageHook`]).

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use qioqio_core::ReasoningEffort;
use serde::{Deserialize, Serialize};

use crate::reasoning_guard::ReasoningPhaseLimits;

const MAX_BUFFERED_OBSERVATIONS: usize = 64;

tokio::task_local! {
    static ACTIVE_CALL_HOOK: Arc<ReasoningCallHook>;
    static ACTIVE_GUARD_TIER: ReasoningGuardTier;
    static ACTIVE_PHASE_LIMITS: ReasoningPhaseLimits;
    static ACTIVE_WIRE_EFFORT_SLOT: Arc<Mutex<Option<String>>>;
}

/// Runs `fut` with an explicit [`ReasoningGuardTier`] bound in task-local scope so
/// [`crate::ReasoningPhaseGuardProvider::stream`] and wire-level per-role budgets do not need to
/// infer tier from `LlmRequest::reasoning_effort`.
pub async fn scope_reasoning_guard_tier<F>(tier: ReasoningGuardTier, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_GUARD_TIER.scope(tier, fut).await
}

/// Returns the explicitly scoped [`ReasoningGuardTier`] for the active task, if any.
pub fn current_reasoning_guard_tier() -> Option<ReasoningGuardTier> {
    ACTIVE_GUARD_TIER.try_with(|t| *t).ok()
}

/// Runs `fut` with explicit per-call [`ReasoningPhaseLimits`] overriding the tier's default
/// pure-reasoning bounds (for example, distinguishing fast incremental vs deep replan synthesis).
pub async fn scope_reasoning_phase_limits<F>(limits: ReasoningPhaseLimits, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_PHASE_LIMITS.scope(limits, fut).await
}

/// Returns any explicitly scoped per-call [`ReasoningPhaseLimits`].
pub fn current_reasoning_phase_limits() -> Option<ReasoningPhaseLimits> {
    ACTIVE_PHASE_LIMITS.try_with(|l| *l).ok()
}

/// Runs `fut` with a per-worker [`ReasoningCallHook`] bound in task-local scope so
/// [`crate::ReasoningPhaseGuardProvider::stream`] attributes salvage triggers and
/// [`ReasoningObservation`] records accurately across concurrent workers sharing one provider.
pub async fn scope_reasoning_call_hook<F>(hook: Arc<ReasoningCallHook>, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_CALL_HOOK.scope(hook, fut).await
}

/// Backward-compatible alias for [`scope_reasoning_call_hook`].
pub async fn scope_reasoning_salvage_hook<F>(
    hook: Arc<ReasoningSalvageHook>,
    fut: F,
) -> F::Output
where
    F: Future,
{
    scope_reasoning_call_hook(hook, fut).await
}

pub(crate) fn current_call_hook() -> Option<Arc<ReasoningCallHook>> {
    ACTIVE_CALL_HOOK.try_with(Arc::clone).ok()
}

pub(crate) async fn scope_wire_effort_slot<F>(
    slot: Arc<Mutex<Option<String>>>,
    fut: F,
) -> F::Output
where
    F: Future,
{
    ACTIVE_WIRE_EFFORT_SLOT.scope(slot, fut).await
}

/// Records the final post-clamp wire effort label emitted by the transport adapter into the
/// active call's observation slot (no-op when unguarded).
pub(crate) fn record_active_wire_effort(label: &str) {
    let _ = ACTIVE_WIRE_EFFORT_SLOT.try_with(|slot| {
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(label.to_owned());
    });
}

pub(crate) fn resolve_wire_effort(
    slot: &Mutex<Option<String>>,
    fallback: Option<ReasoningEffort>,
) -> Option<String> {
    let recorded = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    recorded.or_else(|| fallback.map(|e| effort_label(e).to_owned()))
}

pub(crate) fn effort_label(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Zero => "zero",
        ReasoningEffort::Minimal => "minimal",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Max => "max",
    }
}

/// Request tier selecting which pure-reasoning limits and per-role budgets apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningGuardTier {
    Probe,
    Focus,
    WrapUp,
    Synthesizer,
}

impl ReasoningGuardTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Focus => "focus",
            Self::WrapUp => "wrapup",
            Self::Synthesizer => "synthesizer",
        }
    }
}

/// Reason why a pure-reasoning phase was cut short for salvage retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SalvageTrigger {
    CharsExceeded,
    SecsExceeded,
    RepetitiveSimulation,
    SpinDetected,
    SupervisorAborted,
}

impl SalvageTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CharsExceeded => "reasoning_chars_exceeded",
            Self::SecsExceeded => "reasoning_secs_exceeded",
            Self::RepetitiveSimulation => "reasoning_repetitive_simulation",
            Self::SpinDetected => "reasoning_spin_detected",
            Self::SupervisorAborted => "reasoning_supervisor_aborted",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::CharsExceeded => 1,
            Self::SecsExceeded => 2,
            Self::RepetitiveSimulation => 3,
            Self::SpinDetected => 4,
            Self::SupervisorAborted => 5,
        }
    }

    fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::CharsExceeded),
            2 => Some(Self::SecsExceeded),
            3 => Some(Self::RepetitiveSimulation),
            4 => Some(Self::SpinDetected),
            5 => Some(Self::SupervisorAborted),
            _ => None,
        }
    }
}

/// How the `PureReasoning` phase of a guarded model call concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEndedBy {
    /// Model transitioned cleanly into `TextDelta` or `ToolCallDelta`.
    Substantive,
    /// Guard aborted `PureReasoning` and initiated salvage recovery.
    Salvaged(SalvageTrigger),
    /// Stream reached `Done` or EOF before any substantive delta arrived.
    StreamEnd,
    /// Upstream stream or handshake failed with an error.
    Error,
}

impl ReasoningEndedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Substantive => "substantive",
            Self::Salvaged(trigger) => trigger.as_str(),
            Self::StreamEnd => "stream_end",
            Self::Error => "error",
        }
    }
}

/// Content-level spin telemetry attached to each [`ReasoningObservation`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpinObservation {
    pub s1_echo: f32,
    pub s2_density: f32,
    pub s4_novelty: f32,
    #[serde(default)]
    pub s5_backtrack: f32,
    pub spin_score: f32,
}

/// Per-call pure-reasoning telemetry captured by [`crate::ReasoningPhaseGuardProvider`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReasoningObservation {
    pub tier: ReasoningGuardTier,
    pub chars: usize,
    pub est_tokens: usize,
    pub cjk_ratio: f32,
    pub secs: f32,
    pub tps: f32,
    pub ended_by: ReasoningEndedBy,
    pub spin: SpinObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_wire: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
}

#[derive(Debug, Default)]
struct ObservationBuffer {
    latest: Option<ReasoningObservation>,
    pending: VecDeque<ReasoningObservation>,
}

/// Per-worker hook notified on salvage recovery and on every guarded call completion with a
/// structured [`ReasoningObservation`].
#[derive(Debug, Default)]
pub struct ReasoningCallHook {
    count: AtomicU64,
    last_trigger: AtomicU8,
    observations: Mutex<ObservationBuffer>,
}

/// Backward-compatible alias for [`ReasoningCallHook`].
pub type ReasoningSalvageHook = ReasoningCallHook;

impl ReasoningCallHook {
    /// Records a salvage trigger event (atomic, lock-free).
    pub fn record(&self, trigger: SalvageTrigger) {
        self.last_trigger.store(trigger.to_u8(), Ordering::SeqCst);
        self.count.fetch_add(1, Ordering::SeqCst);
    }

    /// Returns `(salvage_count, last_salvage_trigger)` (atomic, lock-free).
    pub fn snapshot(&self) -> (u64, Option<SalvageTrigger>) {
        let count = self.count.load(Ordering::SeqCst);
        let trigger = SalvageTrigger::from_u8(self.last_trigger.load(Ordering::SeqCst));
        (count, trigger)
    }

    /// Appends a completed call [`ReasoningObservation`], updating `latest` and the bounded FIFO
    /// queue consumed by downstream pacing controllers.
    pub fn record_observation(&self, obs: ReasoningObservation) {
        let mut buf = self
            .observations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buf.latest = Some(obs.clone());
        if buf.pending.len() >= MAX_BUFFERED_OBSERVATIONS {
            buf.pending.pop_front();
        }
        buf.pending.push_back(obs);
    }

    /// Returns the most recently recorded [`ReasoningObservation`], if any.
    pub fn latest_observation(&self) -> Option<ReasoningObservation> {
        self.observations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest
            .clone()
    }

    /// Drains all buffered [`ReasoningObservation`] records accumulated since the last call.
    pub fn take_observations(&self) -> Vec<ReasoningObservation> {
        let mut buf = self
            .observations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buf.pending.drain(..).collect()
    }
}

/// O(1)-per-char incremental counter for pure-reasoning characters, estimated tokens
/// (`ascii_chars / 4 + non_ascii_chars`), and CJK character ratio.
#[derive(Debug, Default)]
pub(crate) struct ReasoningDeltaCounter {
    total_chars: usize,
    ascii_chars: usize,
    non_ascii_chars: usize,
    cjk_chars: usize,
}

impl ReasoningDeltaCounter {
    pub(crate) fn push(&mut self, delta: &str) {
        for ch in delta.chars() {
            self.total_chars += 1;
            if ch.is_ascii() {
                self.ascii_chars += 1;
            } else {
                self.non_ascii_chars += 1;
                if is_cjk_char(ch) {
                    self.cjk_chars += 1;
                }
            }
        }
    }

    pub(crate) fn est_tokens(&self) -> usize {
        self.ascii_chars / 4 + self.non_ascii_chars
    }

    pub(crate) fn cjk_ratio(&self) -> f32 {
        if self.total_chars == 0 {
            0.0
        } else {
            self.cjk_chars as f32 / self.total_chars as f32
        }
    }

    pub(crate) fn finish(
        &self,
        tier: ReasoningGuardTier,
        started_at: Option<Instant>,
        ended_by: ReasoningEndedBy,
        spin: SpinObservation,
        effort_wire: Option<String>,
        cache_read_tokens: Option<u64>,
    ) -> ReasoningObservation {
        let secs = started_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
        let est_tokens = self.est_tokens();
        let tps = if est_tokens > 0 && secs.is_finite() && secs > 0.0 {
            let raw = est_tokens as f32 / secs;
            if raw.is_finite() { raw } else { 0.0 }
        } else {
            0.0
        };
        ReasoningObservation {
            tier,
            chars: self.total_chars,
            est_tokens,
            cjk_ratio: self.cjk_ratio(),
            secs,
            tps,
            ended_by,
            spin,
            effort_wire,
            cache_read_tokens,
        }
    }
}

#[inline]
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2EBEF
    )
}

/// Emits one structured `reasoning_observation` tracing event (never written to `events.jsonl`)
/// and records the observation on the active [`ReasoningCallHook`], if any.
pub(crate) fn emit_reasoning_observation(
    hook: Option<&ReasoningCallHook>,
    obs: ReasoningObservation,
) {
    tracing::info!(
        target: "reasoning_observation",
        tier = obs.tier.as_str(),
        chars = obs.chars,
        est_tokens = obs.est_tokens,
        cjk_ratio = obs.cjk_ratio,
        secs = obs.secs,
        tps = obs.tps,
        ended_by = obs.ended_by.as_str(),
        spin_s1 = obs.spin.s1_echo,
        spin_s2 = obs.spin.s2_density,
        spin_s4 = obs.spin.s4_novelty,
        spin_s5 = obs.spin.s5_backtrack,
        spin_score = obs.spin.spin_score,
        effort_wire = obs.effort_wire.as_deref().unwrap_or("none"),
        cache_read_tokens = obs.cache_read_tokens,
        "reasoning_observation"
    );
    if let Some(h) = hook {
        h.record_observation(obs);
    }
}

tokio::task_local! {
    static ACTIVE_SUPPRESS_SALVAGE: bool;
    static ACTIVE_FORCE_TOOL_USE: bool;
}

/// Scopes `ACTIVE_SUPPRESS_SALVAGE` around an async LLM invocation so post-salvage malformed-tool
/// retries never stack a second `ReasoningPhaseGuard` salvage (§2.4).
pub async fn scope_suppress_reasoning_salvage<F, T>(suppress: bool, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    ACTIVE_SUPPRESS_SALVAGE.scope(suppress, fut).await
}

/// Returns `true` when the active task has suppressed `ReasoningPhaseGuard` salvage (§2.4).
pub fn is_reasoning_salvage_suppressed() -> bool {
    ACTIVE_SUPPRESS_SALVAGE.try_with(|v| *v).unwrap_or(false)
}

/// Scopes `ACTIVE_FORCE_TOOL_USE` around a salvage retry so compatible wire adapters emit
/// mandatory tool selection (`tool_choice: "required"` / `{"type": "any"}`) without altering
/// `LlmRequest` in `crates/core/`.
pub(crate) async fn scope_force_tool_use<F, T>(force: bool, fut: F) -> T
where
    F: std::future::Future<Output = T>,
{
    ACTIVE_FORCE_TOOL_USE.scope(force, fut).await
}

/// Returns `true` when the active salvage call requested mandatory tool selection.
pub(crate) fn is_force_tool_use_active() -> bool {
    ACTIVE_FORCE_TOOL_USE.try_with(|v| *v).unwrap_or(false)
}
