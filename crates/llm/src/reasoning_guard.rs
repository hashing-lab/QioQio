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
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, LlmProvider, LlmRequest, LlmResponse, LlmStream, LlmStreamChunk,
    ReasoningEffort,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub use crate::reasoning_guard_obs::{
    ReasoningCallHook, ReasoningEndedBy, ReasoningGuardTier, ReasoningObservation,
    ReasoningSalvageHook, SalvageTrigger, SpinObservation, current_reasoning_guard_tier,
    current_reasoning_phase_limits, is_reasoning_salvage_suppressed, scope_reasoning_call_hook,
    scope_reasoning_guard_tier, scope_reasoning_phase_limits, scope_reasoning_salvage_hook,
    scope_suppress_reasoning_salvage,
};
pub(crate) use crate::reasoning_guard_obs::{effort_label, record_active_wire_effort};
use crate::reasoning_guard_obs::{
    ReasoningDeltaCounter, current_call_hook, emit_reasoning_observation, resolve_wire_effort,
    scope_force_tool_use, scope_wire_effort_slot,
};
use crate::reasoning_repetition::{ReasoningRepetitionDetector, RepetitionDetectorConfig};
use crate::reasoning_spin::{
    ReasoningSpinDetector, SpinDetectorConfig, SpinDetectorOverride, SpinSignalKind,
};
use crate::reasoning_supervisor::{
    ReasoningSupervisorConfig, ReasoningSupervisorOverride, SupervisorContextHook,
    SupervisorOutcome, SupervisorPathology, SupervisorSnapshot, SupervisorVerdict,
    evaluate_reasoning_snapshot, extract_latest_context_snippet,
};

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

/// Streaming output phase tracked per model call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamOutputPhase {
    PureReasoning,
    SubstantiveEmission,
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

/// Adaptive wire-effort downshift policy: when a tool-bearing `Probe`/`Focus` turn exceeds
/// `watermark_chars` of pure reasoning (or triggers a salvage), subsequent tool-bearing turns are
/// temporarily downshifted to `ReasoningEffort::Low` so mandatory-thinking gateways naturally
/// emit shorter, tool-driven steps rather than continuing runaway deliberation.
///
/// Default is disabled (`watermark_turns == 0 && salvage_turns == 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffortDownshiftConfig {
    /// Pure-reasoning char threshold that arms `watermark_turns` of `Low` effort (`0` disables).
    pub watermark_chars: usize,
    /// Number of subsequent tool-bearing turns to downshift after a watermark breach (`0` disables).
    pub watermark_turns: u32,
    /// Number of subsequent tool-bearing turns to downshift after any salvage (`0` disables).
    pub salvage_turns: u32,
    /// Percentage of `watermark_chars` below which a clean turn clears remaining cooldown early
    /// (`0` disables early clear).
    pub clear_below_pct: u8,
}

impl EffortDownshiftConfig {
    pub fn is_active(self) -> bool {
        (self.watermark_chars > 0 && self.watermark_turns > 0) || self.salvage_turns > 0
    }
}

/// Optional per-model override fields merged onto [`EffortDownshiftConfig`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffortDownshiftOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_below_pct: Option<u8>,
}

impl EffortDownshiftOverride {
    pub fn apply_to(self, cfg: &mut EffortDownshiftConfig) {
        if let Some(v) = self.watermark_chars {
            cfg.watermark_chars = v;
        }
        if let Some(v) = self.watermark_turns {
            cfg.watermark_turns = v;
        }
        if let Some(v) = self.salvage_turns {
            cfg.salvage_turns = v;
        }
        if let Some(v) = self.clear_below_pct {
            cfg.clear_below_pct = v.min(100);
        }
    }
}

/// Optional per-model override rule applied inside [`ReasoningPhaseGuardProvider`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    pub synthesizer_max_reasoning_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesizer_max_reasoning_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_head_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_tail_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repetition_warmup_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spin: Option<SpinDetectorOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<ReasoningSupervisorOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_downshift: Option<EffortDownshiftOverride>,
}

/// Typed configuration for [`ReasoningPhaseGuardProvider`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReasoningPhaseGuardConfig {
    pub enabled: bool,
    pub probe: ReasoningPhaseLimits,
    pub focus: ReasoningPhaseLimits,
    pub wrapup: ReasoningPhaseLimits,
    /// Optional dedicated limits for [`ReasoningGuardTier::Synthesizer`]; when `None`, inherits
    /// [`Self::focus`] (including any matched model override on `focus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesizer: Option<ReasoningPhaseLimits>,
    /// Optional explicit pure-reasoning char cap for salvage retry streams; when `None`, inherits
    /// `wrapup.max_reasoning_chars`. Decouples salvage retry capping from primary `WrapUp` limits
    /// (e.g. [`Self::lightweight_repetition_guard`] leaves all primary tiers unbounded while still
    /// capping salvage retries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salvage_max_reasoning_chars: Option<usize>,
    /// When `true` (default), explicit [`ReasoningGuardTier::WrapUp`] salvage retries append the
    /// structured-JSON wrap-up directive used by FrontierPump workers. Interactive sessions disable
    /// this so salvaged turns never force an unwanted JSON-only reply.
    #[serde(default = "default_structured_wrapup_directive")]
    pub structured_wrapup_directive: bool,
    pub salvage_head_chars: usize,
    pub salvage_tail_chars: usize,
    /// Brief settle pause after dropping a runaway upstream stream before opening the salvage
    /// stream so rate-limited gateways cleanly release the aborted connection slot first.
    #[serde(default = "default_salvage_settle_delay_ms")]
    pub salvage_settle_delay_ms: u64,
    #[serde(default)]
    pub repetition: RepetitionDetectorConfig,
    #[serde(default)]
    pub spin: SpinDetectorConfig,
    #[serde(default)]
    pub supervisor: ReasoningSupervisorConfig,
    #[serde(default)]
    pub effort_downshift: EffortDownshiftConfig,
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
            synthesizer: None,
            salvage_max_reasoning_chars: None,
            structured_wrapup_directive: default_structured_wrapup_directive(),
            salvage_head_chars: DEFAULT_SALVAGE_HEAD_CHARS,
            salvage_tail_chars: DEFAULT_SALVAGE_TAIL_CHARS,
            salvage_settle_delay_ms: default_salvage_settle_delay_ms(),
            repetition: RepetitionDetectorConfig::default(),
            spin: SpinDetectorConfig::default(),
            supervisor: ReasoningSupervisorConfig::default(),
            effort_downshift: EffortDownshiftConfig::default(),
            prohibitions: Vec::new(),
            model_overrides: Vec::new(),
        }
    }
}

fn default_salvage_settle_delay_ms() -> u64 {
    350
}

fn default_structured_wrapup_directive() -> bool {
    true
}

impl ReasoningPhaseGuardConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }

    /// Lightweight guard for interactive sessions: leaves healthy primary reasoning completely
    /// unbounded across all tiers (`probe`, `focus`, and `wrapup` char/sec limits are `0`), while
    /// still aborting & salvaging sustained repetitive reasoning loops (structural skeleton
    /// repetition or 4-gram novelty collapse), capping any salvage retry at
    /// `DEFAULT_WRAPUP_MAX_REASONING_CHARS`, and never injecting FrontierPump's structured-JSON
    /// wrap-up directive into interactive conversations.
    pub fn lightweight_repetition_guard() -> Self {
        Self {
            enabled: true,
            probe: ReasoningPhaseLimits {
                max_reasoning_chars: 0,
                max_reasoning_secs: 0,
            },
            focus: ReasoningPhaseLimits {
                max_reasoning_chars: 0,
                max_reasoning_secs: 0,
            },
            wrapup: ReasoningPhaseLimits {
                max_reasoning_chars: 0,
                max_reasoning_secs: 0,
            },
            synthesizer: None,
            salvage_max_reasoning_chars: Some(DEFAULT_WRAPUP_MAX_REASONING_CHARS),
            structured_wrapup_directive: false,
            salvage_head_chars: DEFAULT_SALVAGE_HEAD_CHARS,
            salvage_tail_chars: DEFAULT_SALVAGE_TAIL_CHARS,
            salvage_settle_delay_ms: default_salvage_settle_delay_ms(),
            repetition: RepetitionDetectorConfig::default(),
            spin: SpinDetectorConfig {
                mode: crate::reasoning_spin::SpinDetectorMode::Off,
                warmup_chars: 4_000,
                consecutive_windows: 3,
                novelty_ratio_min: 0.25,
                min_cap_chars: 4_000,
                novelty_saturation_mode: Some(crate::reasoning_spin::SpinDetectorMode::Enforce),
                ..SpinDetectorConfig::default()
            },
            supervisor: ReasoningSupervisorConfig::default(),
            effort_downshift: EffortDownshiftConfig::default(),
            prohibitions: Vec::new(),
            model_overrides: Vec::new(),
        }
    }

    pub fn limits_for(&self, tier: ReasoningGuardTier) -> ReasoningPhaseLimits {
        match tier {
            ReasoningGuardTier::Probe => self.probe,
            ReasoningGuardTier::Focus => self.focus,
            ReasoningGuardTier::WrapUp => self.wrapup,
            ReasoningGuardTier::Synthesizer => self.synthesizer.unwrap_or(self.focus),
        }
    }

    /// Resolves effective guard configuration for `model`, layering all matching
    /// [`ReasoningGuardModelOverride`] rules from least specific (`*`) to most specific
    /// (breaking equal-specificity ties in declaration order so later overlays win).
    pub fn effective_for_model(&self, model: &str) -> Self {
        let mut matched: Vec<((bool, usize), usize, &ReasoningGuardModelOverride)> = self
            .model_overrides
            .iter()
            .enumerate()
            .filter(|(_, rule)| crate::genai_adapter::model_glob_matches(&rule.model_pattern, model))
            .map(|(idx, rule)| {
                let trimmed = rule.model_pattern.trim();
                let spec = (
                    !trimmed.contains('*'),
                    trimmed.chars().filter(|&c| c != '*').count(),
                );
                (spec, idx, rule)
            })
            .collect();
        matched.sort_by_key(|&(spec, idx, _)| (spec, idx));

        let mut eff = self.clone();
        eff.model_overrides.clear();
        for (_, _, rule) in matched {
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
            if rule.synthesizer_max_reasoning_chars.is_some()
                || rule.synthesizer_max_reasoning_secs.is_some()
            {
                let mut synth = eff.synthesizer.unwrap_or(eff.focus);
                if let Some(v) = rule.synthesizer_max_reasoning_chars {
                    synth.max_reasoning_chars = v;
                }
                if let Some(v) = rule.synthesizer_max_reasoning_secs {
                    synth.max_reasoning_secs = v;
                }
                eff.synthesizer = Some(synth);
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
            if let Some(spin_override) = rule.spin {
                spin_override.apply_to(&mut eff.spin);
            }
            if let Some(ref supervisor_override) = rule.supervisor {
                supervisor_override.apply_to(&mut eff.supervisor);
            }
            if let Some(downshift_override) = rule.effort_downshift {
                downshift_override.apply_to(&mut eff.effort_downshift);
            }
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
    spin_salvaged: AtomicU64,
    supervisor_checks: AtomicU64,
    supervisor_continues: AtomicU64,
    supervisor_aborts: AtomicU64,
    supervisor_errors: AtomicU64,
    effort_downshifted: AtomicU64,
}

impl ReasoningPhaseGuardMetrics {
    pub fn salvaged_count(&self) -> u64 {
        self.reasoning_phase_salvaged.load(Ordering::Relaxed)
    }

    pub fn repetitive_salvaged_count(&self) -> u64 {
        self.repetitive_simulation_salvaged.load(Ordering::Relaxed)
    }

    pub fn spin_salvaged_count(&self) -> u64 {
        self.spin_salvaged.load(Ordering::Relaxed)
    }

    pub fn supervisor_checks_count(&self) -> u64 {
        self.supervisor_checks.load(Ordering::Relaxed)
    }

    pub fn supervisor_continues_count(&self) -> u64 {
        self.supervisor_continues.load(Ordering::Relaxed)
    }

    pub fn supervisor_aborts_count(&self) -> u64 {
        self.supervisor_aborts.load(Ordering::Relaxed)
    }

    pub fn supervisor_errors_count(&self) -> u64 {
        self.supervisor_errors.load(Ordering::Relaxed)
    }

    pub fn effort_downshifted_count(&self) -> u64 {
        self.effort_downshifted.load(Ordering::Relaxed)
    }

    fn record_effort_downshift(&self) {
        self.effort_downshifted.fetch_add(1, Ordering::Relaxed);
    }

    fn record_supervisor_check(&self) {
        self.supervisor_checks.fetch_add(1, Ordering::Relaxed);
    }

    fn record_supervisor_continue(&self) {
        self.supervisor_continues.fetch_add(1, Ordering::Relaxed);
    }

    fn record_supervisor_abort(&self) {
        self.supervisor_aborts.fetch_add(1, Ordering::Relaxed);
    }

    fn record_supervisor_error(&self) {
        self.supervisor_errors.fetch_add(1, Ordering::Relaxed);
    }

    fn record_salvage(&self, trigger: SalvageTrigger) {
        self.reasoning_phase_salvaged
            .fetch_add(1, Ordering::Relaxed);
        match trigger {
            SalvageTrigger::RepetitiveSimulation => {
                self.repetitive_simulation_salvaged
                    .fetch_add(1, Ordering::Relaxed);
            }
            SalvageTrigger::SpinDetected => {
                self.spin_salvaged.fetch_add(1, Ordering::Relaxed);
            }
            SalvageTrigger::CharsExceeded
            | SalvageTrigger::SecsExceeded
            | SalvageTrigger::SupervisorAborted => {}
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

    fn last_n_chars(&self, count: usize) -> String {
        if count == 0 {
            return String::new();
        }
        if self.tail.len() >= count {
            let skip = self.tail.len() - count;
            self.tail.iter().skip(skip).collect()
        } else {
            let need_from_head = count - self.tail.len();
            let skip_head = self.head_chars.saturating_sub(need_from_head);
            self.head
                .chars()
                .skip(skip_head)
                .chain(self.tail.iter().copied())
                .collect()
        }
    }

    fn snapshot_head_tail(&self, head_limit: usize, tail_limit: usize) -> (String, String) {
        let head_take = head_limit.min(self.head_chars);
        let head_raw: String = self.head.chars().take(head_take).collect();
        let remaining = self.total_chars.saturating_sub(head_take);
        let tail_take = tail_limit.min(remaining);
        let tail_raw = self.last_n_chars(tail_take);
        (head_raw.trim().to_owned(), tail_raw.trim().to_owned())
    }

    fn render_excerpt_limited(&self, head_limit: usize, tail_limit: usize) -> String {
        let head_take = head_limit.min(self.head_chars);
        let head_raw: String = self.head.chars().take(head_take).collect();
        let remaining = self.total_chars.saturating_sub(head_take);
        let tail_take = tail_limit.min(remaining);
        let tail_raw = self.last_n_chars(tail_take);
        let head = head_raw.trim();
        let tail = tail_raw.trim();
        let omitted = self
            .total_chars
            .saturating_sub(head_take.saturating_add(tail_take));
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
    fn render_head_only_limited(&self, head_limit: usize) -> String {
        let head_take = head_limit.min(self.head_chars);
        let head_raw: String = self.head.chars().take(head_take).collect();
        let head = head_raw.trim();
        if head.is_empty() {
            return String::new();
        }
        let omitted = self.total_chars.saturating_sub(head_take);
        if omitted > 0 {
            format!(
                "{head}\n\n[... {omitted} chars of repetitive numeric/simulation tail discarded ...]"
            )
        } else {
            head.to_owned()
        }
    }

    /// Renders only the trailing reasoning excerpt (used when symbolic-density spin trips,
    /// preserving any script or tool draft formed near the end of deliberation).
    fn render_tail_only_limited(&self, tail_limit: usize) -> String {
        if tail_limit == 0 {
            return String::new();
        }
        let tail_str = self.last_n_chars(tail_limit.min(self.total_chars));
        let tail = tail_str.trim();
        if tail.is_empty() {
            return String::new();
        }
        let omitted = self.total_chars.saturating_sub(tail.chars().count());
        if omitted > 0 {
            format!("[... {omitted} chars of earlier deliberation omitted ...]\n\n{tail}")
        } else {
            tail.to_owned()
        }
    }
}

/// Classifies an incoming [`LlmRequest`] into a [`ReasoningGuardTier`] using only typed request
/// parameters (zero text inspection).
///
/// Tool-bearing turns (`!req.effective_tools().is_empty()`) are never inferred as
/// [`ReasoningGuardTier::WrapUp`] — interactive sessions commonly pair `ReasoningEffort::Low` (or
/// `Minimal`/`Zero`) with a default `temperature` while keeping tools enabled. Unscoped `WrapUp`
/// inference is restricted to tool-less/masked requests; callers needing `WrapUp` semantics on
/// structured worker wrap-ups scope [`ReasoningGuardTier::WrapUp`] explicitly.
pub fn classify_request_tier(req: &LlmRequest) -> ReasoningGuardTier {
    let has_tools = !req.effective_tools().is_empty();
    match req.reasoning_effort {
        Some(ReasoningEffort::Zero | ReasoningEffort::Minimal) => {
            if has_tools {
                ReasoningGuardTier::Probe
            } else {
                ReasoningGuardTier::WrapUp
            }
        }
        Some(ReasoningEffort::Low) => {
            if !has_tools && req.temperature.is_some() {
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
#[allow(clippy::too_many_arguments)]
fn build_salvage_request(
    original: &LlmRequest,
    tier: ReasoningGuardTier,
    use_structured_wrapup_directive: bool,
    reason: SalvageTrigger,
    spin_signal: Option<SpinSignalKind>,
    excerpt: &str,
    prohibitions: &[String],
    supervisor_guidance: Option<&str>,
) -> LlmRequest {
    let mut req = original.clone();
    req.reasoning_effort = Some(ReasoningEffort::Minimal);
    let is_wrapup = tier == ReasoningGuardTier::WrapUp || original.effective_tools().is_empty();
    let action_directive = if use_structured_wrapup_directive {
        "Stop deliberating immediately and emit ONLY the required final structured JSON response now."
    } else if is_wrapup {
        "Stop deliberating immediately and emit your concise final answer now."
    } else {
        "Stop deliberating immediately and emit your next concrete tool/script call (or final answer if ready) right now. Keep internal reasoning ultra-brief (<= 3 lines)."
    };
    let reason_summary = match (reason, spin_signal) {
        (SalvageTrigger::RepetitiveSimulation, _) => {
            "Your prior internal reasoning entered a repetitive manual calculation/simulation loop and was aborted early."
        }
        (SalvageTrigger::SpinDetected, Some(SpinSignalKind::BacktrackChurn)) => {
            "Your prior internal reasoning entered a high-backtracking mental-simulation loop and was aborted early. Stop tracing in prose and execute a small script or tool probe to observe real behavior directly."
        }
        (SalvageTrigger::SpinDetected, _) => {
            "Your prior internal reasoning stalled without forward progress and was aborted early."
        }
        (SalvageTrigger::SupervisorAborted, _) => {
            "A reasoning supervisor detected that your prior internal deliberation became unproductive and aborted it early."
        }
        (SalvageTrigger::CharsExceeded | SalvageTrigger::SecsExceeded, _) => {
            "Your prior internal deliberation exceeded the single-turn reasoning cap and was cut short."
        }
    };
    let guidance_block = supervisor_guidance
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|g| format!("\nSupervisor guidance: {g}"))
        .unwrap_or_default();
    let prohibition_block = if is_wrapup {
        String::new()
    } else {
        let lines = effective_reasoning_prohibitions(prohibitions);
        format!("\n{}", lines.join("\n"))
    };
    let nudge = if excerpt.is_empty() {
        format!(
            "[REASONING BUDGET GUARD] {reason_summary}{guidance_block}{prohibition_block}\n{action_directive}"
        )
    } else {
        format!(
            "[REASONING BUDGET GUARD] {reason_summary}{guidance_block}{prohibition_block}\nKey opening context preserved below:\n<reasoning_anchors>\n{excerpt}\n</reasoning_anchors>\n{action_directive}"
        )
    };
    req.messages.push(ChatMessage::user(nudge));
    req
}

/// Maximum UTF-8 byte budget captured verbatim for an aborted `PureReasoning` stream when a
/// [`SalvageEventSink`] is attached.
pub const MAX_SALVAGE_CAPTURE_BYTES: usize = 64 * 1024;

/// Structured diagnostic snapshot emitted whenever [`ReasoningPhaseGuardProvider`] aborts a
/// runaway `PureReasoning` stream and issues a low-effort salvage retry.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReasoningSalvageEvent {
    pub model: String,
    pub tier: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spin_signal: Option<String>,
    pub spin_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_pathology: Option<String>,
    pub reasoning_chars: usize,
    pub reasoning_secs: f64,
    pub captured_truncated: bool,
    pub aborted_reasoning: String,
    pub salvage_excerpt: String,
}

/// Callback invoked right before initiating a salvage retry so callers (e.g. CLI trace sinks)
/// can persist the redacted aborted reasoning stream out of band.
pub type SalvageEventSink = Arc<dyn Fn(ReasoningSalvageEvent) + Send + Sync>;

/// Dual-phase streaming watchdog wrapping any [`LlmProvider`].
pub struct ReasoningPhaseGuardProvider {
    inner: Arc<dyn LlmProvider>,
    supervisor_provider: Option<Arc<dyn LlmProvider>>,
    supervisor_context_hook: Option<SupervisorContextHook>,
    salvage_sink: Option<SalvageEventSink>,
    config: ReasoningPhaseGuardConfig,
    metrics: Arc<ReasoningPhaseGuardMetrics>,
    effort_downshift_remaining: Arc<AtomicU32>,
}

impl std::fmt::Debug for ReasoningPhaseGuardProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReasoningPhaseGuardProvider")
            .field("inner", &self.inner.provider_id())
            .field(
                "supervisor_provider",
                &self
                    .supervisor_provider
                    .as_ref()
                    .map(|p| p.provider_id()),
            )
            .field("enabled", &self.config.enabled)
            .field("salvaged", &self.metrics.salvaged_count())
            .finish()
    }
}

impl ReasoningPhaseGuardProvider {
    pub fn new(inner: Arc<dyn LlmProvider>, config: ReasoningPhaseGuardConfig) -> Self {
        Self {
            inner,
            supervisor_provider: None,
            supervisor_context_hook: None,
            salvage_sink: None,
            config,
            metrics: Arc::new(ReasoningPhaseGuardMetrics::default()),
            effort_downshift_remaining: Arc::new(AtomicU32::new(0)),
        }
    }

    /// Attaches an out-of-band sink notified with the aborted `PureReasoning` text whenever a
    /// salvage retry is triggered.
    pub fn with_salvage_sink(mut self, sink: SalvageEventSink) -> Self {
        self.salvage_sink = Some(sink);
        self
    }

    /// Attaches a dedicated (or unwrapped) [`LlmProvider`] for asynchronous reasoning
    /// supervision so supervisor calls never collide with a worker's `PrefixStabilityGuard`.
    pub fn with_supervisor_provider(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.supervisor_provider = Some(provider);
        self
    }

    /// Attaches an optional callback providing compact session-level constraints (e.g.
    /// exhausted high-attempt surfaces and active strategic advice from M17) to each
    /// supervisor evaluation snapshot.
    pub fn with_supervisor_context_hook(mut self, hook: SupervisorContextHook) -> Self {
        self.supervisor_context_hook = Some(hook);
        self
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

    pub fn effort_downshift_remaining_turns(&self) -> u32 {
        self.effort_downshift_remaining.load(Ordering::Relaxed)
    }
}

fn update_effort_downshift_state(
    remaining: &AtomicU32,
    cfg: EffortDownshiftConfig,
    tier: ReasoningGuardTier,
    has_tools: bool,
    obs_chars: usize,
    ended_by: ReasoningEndedBy,
) {
    if !cfg.is_active()
        || !has_tools
        || !matches!(tier, ReasoningGuardTier::Probe | ReasoningGuardTier::Focus)
    {
        return;
    }
    match ended_by {
        ReasoningEndedBy::Salvaged(_) => {
            if cfg.salvage_turns > 0 {
                remaining.fetch_max(cfg.salvage_turns, Ordering::Relaxed);
            }
        }
        ReasoningEndedBy::Substantive | ReasoningEndedBy::StreamEnd => {
            if cfg.watermark_chars > 0 && obs_chars >= cfg.watermark_chars && cfg.watermark_turns > 0
            {
                remaining.fetch_max(cfg.watermark_turns, Ordering::Relaxed);
            } else if cfg.watermark_chars > 0
                && cfg.clear_below_pct > 0
                && obs_chars.saturating_mul(100)
                    <= cfg
                        .watermark_chars
                        .saturating_mul(usize::from(cfg.clear_below_pct))
            {
                remaining.store(0, Ordering::Relaxed);
            }
        }
        ReasoningEndedBy::Error => {}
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

    async fn stream(&self, mut request: LlmRequest) -> CoreResult<LlmStream> {
        let eff_cfg = self.config.effective_for_model(&request.model);
        if !eff_cfg.enabled || is_reasoning_salvage_suppressed() {
            return self.inner.stream(request).await;
        }
        let explicit_tier = current_reasoning_guard_tier();
        let tier = explicit_tier.unwrap_or_else(|| classify_request_tier(&request));
        let use_structured_wrapup_directive = eff_cfg.structured_wrapup_directive
            && explicit_tier == Some(ReasoningGuardTier::WrapUp);
        let limits =
            current_reasoning_phase_limits().unwrap_or_else(|| eff_cfg.limits_for(tier));
        let call_hook = current_call_hook();
        let supervisor_active = eff_cfg.supervisor.is_active(tier);
        let downshift_cfg = eff_cfg.effort_downshift;
        if limits.is_unbounded()
            && !eff_cfg.repetition.is_enabled()
            && !eff_cfg.spin.is_active()
            && !supervisor_active
            && !downshift_cfg.is_active()
            && call_hook.is_none()
        {
            return self.inner.stream(request).await;
        }

        let has_tools = !request.effective_tools().is_empty();
        if downshift_cfg.is_active()
            && has_tools
            && matches!(tier, ReasoningGuardTier::Probe | ReasoningGuardTier::Focus)
            && matches!(
                request.reasoning_effort,
                None | Some(
                    ReasoningEffort::Medium | ReasoningEffort::High | ReasoningEffort::Max
                )
            )
            && let Ok(prev) = self.effort_downshift_remaining.try_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |cur| cur.checked_sub(1),
            )
        {
            request.reasoning_effort = Some(ReasoningEffort::Low);
            self.metrics.record_effort_downshift();
            tracing::info!(
                target: "reasoning_guard",
                model = %request.model,
                tier = tier.as_str(),
                remaining_after = prev - 1,
                "reasoning_effort_downshifted_to_low"
            );
        }

        let wire_effort_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let mut primary_stream = match scope_wire_effort_slot(
            Arc::clone(&wire_effort_slot),
            self.inner.stream(request.clone()),
        )
        .await
        {
            Ok(stream) => stream,
            Err(err) => {
                let wire_effort = resolve_wire_effort(&wire_effort_slot, request.reasoning_effort);
                let obs = ReasoningDeltaCounter::default().finish(
                    tier,
                    None,
                    ReasoningEndedBy::Error,
                    SpinObservation::default(),
                    wire_effort,
                    None,
                );
                emit_reasoning_observation(call_hook.as_deref(), obs);
                return Err(err);
            }
        };
        let wire_effort = resolve_wire_effort(&wire_effort_slot, request.reasoning_effort);
        let inner = Arc::clone(&self.inner);
        let supervisor_provider = self
            .supervisor_provider
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::clone(&self.inner));
        let supervisor_context_hook = self.supervisor_context_hook.clone();
        let metrics = Arc::clone(&self.metrics);
        let downshift_remaining = Arc::clone(&self.effort_downshift_remaining);
        let salvage_sink = self.salvage_sink.clone();
        let head_limit = eff_cfg.salvage_head_chars;
        let tail_limit = eff_cfg.salvage_tail_chars;
        let salvage_max_chars = eff_cfg
            .salvage_max_reasoning_chars
            .unwrap_or(eff_cfg.wrapup.max_reasoning_chars);
        let settle_delay_ms = eff_cfg.salvage_settle_delay_ms;
        let repetition_cfg = eff_cfg.repetition;
        let supervisor_cfg = eff_cfg.supervisor;
        let mut spin_detector = ReasoningSpinDetector::new(eff_cfg.spin, &request.messages);
        let prohibitions = eff_cfg.prohibitions;
        let context_snippet = if supervisor_active {
            extract_latest_context_snippet(&request.messages)
        } else {
            String::new()
        };
        let supervisor_model = supervisor_cfg
            .model
            .clone()
            .unwrap_or_else(|| request.model.clone());
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);

        tokio::spawn(async move {
            enum LoopEvent {
                Chunk(Option<CoreResult<LlmStreamChunk>>),
                SecsTimeout,
                SupervisorDone(
                    Result<SupervisorOutcome, tokio::sync::oneshot::error::RecvError>,
                ),
            }

            let acc_head_limit = if supervisor_active {
                head_limit.max(supervisor_cfg.snapshot_head_chars)
            } else {
                head_limit
            };
            let acc_tail_limit = if supervisor_active {
                tail_limit.max(supervisor_cfg.snapshot_tail_chars)
            } else {
                tail_limit
            };
            let mut phase = StreamOutputPhase::PureReasoning;
            let mut acc = HeadTailAccumulator::new(acc_head_limit, acc_tail_limit);
            let mut captured_reasoning = String::new();
            let mut captured_truncated = false;
            let mut counter = ReasoningDeltaCounter::default();
            let mut rep_detector = ReasoningRepetitionDetector::new(repetition_cfg);
            let mut reasoning_started_at: Option<Instant> = None;
            let mut trigger: Option<SalvageTrigger> = None;
            let mut frozen_obs: Option<ReasoningObservation> = None;
            let mut next_supervisor_check_chars = supervisor_cfg.first_check_chars(tier);
            let mut supervisor_checks_done: usize = 0;
            let mut early_spin_checked = false;
            let mut pending_supervisor: Option<
                tokio::sync::oneshot::Receiver<SupervisorOutcome>,
            > = None;
            let mut pending_supervisor_handle: Option<tokio::task::JoinHandle<()>> = None;
            let mut supervisor_pathology: Option<SupervisorPathology> = None;
            let mut supervisor_guidance: Option<String> = None;

            loop {
                let event = if phase == StreamOutputPhase::PureReasoning {
                    let deadline_sleep = async {
                        if limits.max_reasoning_secs > 0
                            && let Some(started) = reasoning_started_at
                        {
                            let deadline = tokio::time::Instant::from_std(
                                started + Duration::from_secs(limits.max_reasoning_secs),
                            );
                            tokio::time::sleep_until(deadline).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    };
                    let sup_fut = async {
                        if let Some(sup_rx) = pending_supervisor.as_mut() {
                            sup_rx.await
                        } else {
                            std::future::pending().await
                        }
                    };
                    tokio::select! {
                        biased;
                        res = sup_fut => LoopEvent::SupervisorDone(res),
                        chunk = primary_stream.recv() => LoopEvent::Chunk(chunk),
                        () = deadline_sleep => LoopEvent::SecsTimeout,
                    }
                } else {
                    LoopEvent::Chunk(primary_stream.recv().await)
                };

                let next_chunk = match event {
                    LoopEvent::SecsTimeout => {
                        trigger = Some(SalvageTrigger::SecsExceeded);
                        break;
                    }
                    LoopEvent::SupervisorDone(res) => {
                        pending_supervisor = None;
                        pending_supervisor_handle = None;
                        match res {
                            Ok(SupervisorOutcome::Verdict(SupervisorVerdict::Abort {
                                pathology,
                                guidance,
                            })) => {
                                metrics.record_supervisor_abort();
                                tracing::warn!(
                                    target: "reasoning_supervisor",
                                    tier = tier.as_str(),
                                    verdict = "abort",
                                    pathology = pathology.as_str(),
                                    check_index = supervisor_checks_done,
                                    reasoning_chars = acc.total_chars(),
                                    guidance = %guidance,
                                    "reasoning_supervisor_verdict"
                                );
                                supervisor_pathology = Some(pathology);
                                supervisor_guidance = (!guidance.is_empty()).then_some(guidance);
                                trigger = Some(SalvageTrigger::SupervisorAborted);
                                break;
                            }
                            Ok(SupervisorOutcome::Verdict(SupervisorVerdict::Continue {
                                reason,
                            })) => {
                                metrics.record_supervisor_continue();
                                tracing::info!(
                                    target: "reasoning_supervisor",
                                    tier = tier.as_str(),
                                    verdict = "continue",
                                    check_index = supervisor_checks_done,
                                    reasoning_chars = acc.total_chars(),
                                    reason = %reason,
                                    "reasoning_supervisor_verdict"
                                );
                                next_supervisor_check_chars =
                                    if supervisor_cfg.recheck_interval_chars > 0 {
                                        acc.total_chars()
                                            .saturating_add(supervisor_cfg.recheck_interval_chars)
                                    } else {
                                        0
                                    };
                                continue;
                            }
                            Ok(SupervisorOutcome::Failed(err)) => {
                                metrics.record_supervisor_error();
                                tracing::warn!(
                                    target: "reasoning_supervisor",
                                    tier = tier.as_str(),
                                    verdict = "error_fail_open",
                                    check_index = supervisor_checks_done,
                                    reasoning_chars = acc.total_chars(),
                                    error = %err,
                                    "reasoning_supervisor_verdict"
                                );
                                next_supervisor_check_chars =
                                    if supervisor_cfg.recheck_interval_chars > 0 {
                                        acc.total_chars()
                                            .saturating_add(supervisor_cfg.recheck_interval_chars)
                                    } else {
                                        0
                                    };
                                continue;
                            }
                            Err(_) => {
                                metrics.record_supervisor_error();
                                next_supervisor_check_chars =
                                    if supervisor_cfg.recheck_interval_chars > 0 {
                                        acc.total_chars()
                                            .saturating_add(supervisor_cfg.recheck_interval_chars)
                                    } else {
                                        0
                                    };
                                continue;
                            }
                        }
                    }
                    LoopEvent::Chunk(chunk) => chunk,
                };

                let Some(item) = next_chunk else {
                    break;
                };

                match item {
                    Ok(LlmStreamChunk::ReasoningDelta(delta)) => {
                        if phase == StreamOutputPhase::PureReasoning && !delta.is_empty() {
                            let started = *reasoning_started_at.get_or_insert_with(Instant::now);
                            acc.push(&delta);
                            if salvage_sink.is_some() && !captured_truncated {
                                let remaining =
                                    MAX_SALVAGE_CAPTURE_BYTES.saturating_sub(captured_reasoning.len());
                                if delta.len() <= remaining {
                                    captured_reasoning.push_str(&delta);
                                } else {
                                    let mut cut = remaining;
                                    while cut > 0 && !delta.is_char_boundary(cut) {
                                        cut -= 1;
                                    }
                                    captured_reasoning.push_str(&delta[..cut]);
                                    captured_truncated = true;
                                }
                            }
                            counter.push(&delta);
                            let repetitive = rep_detector.push(&delta, acc.total_chars());
                            let _ = spin_detector.push(&delta);
                            if tx.send(Ok(LlmStreamChunk::ReasoningDelta(delta))).await.is_err() {
                                if let Some(handle) = pending_supervisor_handle.take() {
                                    handle.abort();
                                }
                                let obs = counter.finish(
                                    tier,
                                    reasoning_started_at,
                                    ReasoningEndedBy::StreamEnd,
                                    spin_detector.observation(),
                                    wire_effort.clone(),
                                    None,
                                );
                                emit_reasoning_observation(call_hook.as_deref(), obs);
                                return;
                            }
                            if repetitive {
                                trigger = Some(SalvageTrigger::RepetitiveSimulation);
                                break;
                            }
                            if !supervisor_active
                                && matches!(
                                    tier,
                                    ReasoningGuardTier::Probe | ReasoningGuardTier::Focus
                                )
                                && spin_detector
                                    .enforce_exceeded(limits.max_reasoning_chars, acc.total_chars())
                            {
                                trigger = Some(SalvageTrigger::SpinDetected);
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
                            let high_spin_bonus = supervisor_checks_done
                                == supervisor_cfg.max_checks
                                && spin_detector.observation().spin_score >= 0.60
                                && next_supervisor_check_chars > 0
                                && acc.total_chars() >= next_supervisor_check_chars;
                            if supervisor_active
                                && pending_supervisor.is_none()
                                && (supervisor_checks_done < supervisor_cfg.max_checks
                                    || high_spin_bonus)
                            {
                                let spin_escalate = !early_spin_checked
                                    && supervisor_cfg.early_spin_check_chars > 0
                                    && acc.total_chars() >= supervisor_cfg.early_spin_check_chars
                                    && spin_detector.tripped().is_some();
                                let periodic_due = next_supervisor_check_chars > 0
                                    && acc.total_chars() >= next_supervisor_check_chars;
                                if spin_escalate || periodic_due {
                                    if spin_escalate {
                                        early_spin_checked = true;
                                    }
                                    supervisor_checks_done += 1;
                                    metrics.record_supervisor_check();
                                    let (reasoning_head, reasoning_tail) = acc.snapshot_head_tail(
                                        supervisor_cfg.snapshot_head_chars,
                                        supervisor_cfg.snapshot_tail_chars,
                                    );
                                    let external_state_summary = supervisor_context_hook
                                        .as_ref()
                                        .and_then(|hook| hook())
                                        .filter(|s| !s.trim().is_empty());
                                    let snapshot = SupervisorSnapshot {
                                        tier,
                                        total_chars: acc.total_chars(),
                                        elapsed_secs: started.elapsed().as_secs_f32(),
                                        check_index: supervisor_checks_done,
                                        has_tools,
                                        spin_signal: spin_detector.tripped(),
                                        spin_score: spin_detector.observation().spin_score,
                                        context_snippet: context_snippet.clone(),
                                        reasoning_head,
                                        reasoning_tail,
                                        prohibitions: prohibitions.clone(),
                                        external_state_summary,
                                    };
                                    let (sup_tx, sup_rx) = tokio::sync::oneshot::channel();
                                    let sup_provider = Arc::clone(&supervisor_provider);
                                    let sup_cfg = supervisor_cfg.clone();
                                    let sup_model = supervisor_model.clone();
                                    let handle = tokio::spawn(async move {
                                        let outcome = evaluate_reasoning_snapshot(
                                            sup_provider,
                                            &sup_model,
                                            &sup_cfg,
                                            &snapshot,
                                        )
                                        .await;
                                        let _ = sup_tx.send(outcome);
                                    });
                                    pending_supervisor = Some(sup_rx);
                                    pending_supervisor_handle = Some(handle);
                                }
                            }
                        } else if tx.send(Ok(LlmStreamChunk::ReasoningDelta(delta))).await.is_err() {
                            if let Some(handle) = pending_supervisor_handle.take() {
                                handle.abort();
                            }
                            let obs = frozen_obs.take().unwrap_or_else(|| {
                                counter.finish(
                                    tier,
                                    reasoning_started_at,
                                    ReasoningEndedBy::StreamEnd,
                                    spin_detector.observation(),
                                    wire_effort.clone(),
                                    None,
                                )
                            });
                            emit_reasoning_observation(call_hook.as_deref(), obs);
                            return;
                        }
                    }
                    Ok(LlmStreamChunk::TextDelta(text)) => {
                        if !text.is_empty() && phase == StreamOutputPhase::PureReasoning {
                            phase = StreamOutputPhase::SubstantiveEmission;
                            if let Some(handle) = pending_supervisor_handle.take() {
                                handle.abort();
                            }
                            pending_supervisor = None;
                            frozen_obs = Some(counter.finish(
                                tier,
                                reasoning_started_at,
                                ReasoningEndedBy::Substantive,
                                spin_detector.observation(),
                                wire_effort.clone(),
                                None,
                            ));
                        }
                        if tx.send(Ok(LlmStreamChunk::TextDelta(text))).await.is_err() {
                            if let Some(handle) = pending_supervisor_handle.take() {
                                handle.abort();
                            }
                            let obs = frozen_obs.take().unwrap_or_else(|| {
                                counter.finish(
                                    tier,
                                    reasoning_started_at,
                                    ReasoningEndedBy::StreamEnd,
                                    spin_detector.observation(),
                                    wire_effort.clone(),
                                    None,
                                )
                            });
                            emit_reasoning_observation(call_hook.as_deref(), obs);
                            return;
                        }
                    }
                    Ok(chunk @ LlmStreamChunk::ToolCallDelta { .. }) => {
                        if phase == StreamOutputPhase::PureReasoning {
                            phase = StreamOutputPhase::SubstantiveEmission;
                            if let Some(handle) = pending_supervisor_handle.take() {
                                handle.abort();
                            }
                            pending_supervisor = None;
                            frozen_obs = Some(counter.finish(
                                tier,
                                reasoning_started_at,
                                ReasoningEndedBy::Substantive,
                                spin_detector.observation(),
                                wire_effort.clone(),
                                None,
                            ));
                        }
                        if tx.send(Ok(chunk)).await.is_err() {
                            if let Some(handle) = pending_supervisor_handle.take() {
                                handle.abort();
                            }
                            let obs = frozen_obs.take().unwrap_or_else(|| {
                                counter.finish(
                                    tier,
                                    reasoning_started_at,
                                    ReasoningEndedBy::StreamEnd,
                                    spin_detector.observation(),
                                    wire_effort.clone(),
                                    None,
                                )
                            });
                            emit_reasoning_observation(call_hook.as_deref(), obs);
                            return;
                        }
                    }
                    Ok(LlmStreamChunk::Reset { reason }) => {
                        if let Some(handle) = pending_supervisor_handle.take() {
                            handle.abort();
                        }
                        pending_supervisor = None;
                        phase = StreamOutputPhase::PureReasoning;
                        acc = HeadTailAccumulator::new(acc_head_limit, acc_tail_limit);
                        counter = ReasoningDeltaCounter::default();
                        rep_detector = ReasoningRepetitionDetector::new(repetition_cfg);
                        spin_detector = ReasoningSpinDetector::new(eff_cfg.spin, &request.messages);
                        reasoning_started_at = None;
                        frozen_obs = None;
                        next_supervisor_check_chars = supervisor_cfg.first_check_chars(tier);
                        supervisor_checks_done = 0;
                        early_spin_checked = false;
                        if tx.send(Ok(LlmStreamChunk::Reset { reason })).await.is_err() {
                            return;
                        }
                    }
                    Ok(LlmStreamChunk::Done(resp)) => {
                        if let Some(handle) = pending_supervisor_handle.take() {
                            handle.abort();
                        }
                        let cache_read = Some(resp.usage.cached_tokens);
                        let obs = match frozen_obs.take() {
                            Some(mut obs) => {
                                obs.cache_read_tokens = cache_read;
                                obs
                            }
                            None => counter.finish(
                                tier,
                                reasoning_started_at,
                                ReasoningEndedBy::StreamEnd,
                                spin_detector.observation(),
                                wire_effort.clone(),
                                cache_read,
                            ),
                        };
                        update_effort_downshift_state(
                            &downshift_remaining,
                            downshift_cfg,
                            tier,
                            has_tools,
                            obs.chars,
                            obs.ended_by,
                        );
                        emit_reasoning_observation(call_hook.as_deref(), obs);
                        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
                        return;
                    }
                    Err(err) => {
                        if let Some(handle) = pending_supervisor_handle.take() {
                            handle.abort();
                        }
                        let obs = frozen_obs.take().unwrap_or_else(|| {
                            counter.finish(
                                tier,
                                reasoning_started_at,
                                ReasoningEndedBy::Error,
                                spin_detector.observation(),
                                wire_effort.clone(),
                                None,
                            )
                        });
                        emit_reasoning_observation(call_hook.as_deref(), obs);
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                }
            }

            if let Some(handle) = pending_supervisor_handle.take() {
                handle.abort();
            }

            let Some(reason) = trigger else {
                let obs = frozen_obs.take().unwrap_or_else(|| {
                    counter.finish(
                        tier,
                        reasoning_started_at,
                        ReasoningEndedBy::StreamEnd,
                        spin_detector.observation(),
                        wire_effort.clone(),
                        None,
                    )
                });
                update_effort_downshift_state(
                    &downshift_remaining,
                    downshift_cfg,
                    tier,
                    has_tools,
                    obs.chars,
                    obs.ended_by,
                );
                emit_reasoning_observation(call_hook.as_deref(), obs);
                return;
            };

            // Capture pure-reasoning telemetry BEFORE sleeping the gateway settle pause so
            // `secs` and `tps` reflect upstream reasoning only.
            let spin_obs = spin_detector.observation();
            let spin_signal = if reason == SalvageTrigger::SpinDetected {
                spin_detector
                    .enforced_tripped()
                    .or_else(|| spin_detector.tripped())
            } else {
                spin_detector.tripped()
            };
            let salvage_obs = counter.finish(
                tier,
                reasoning_started_at,
                ReasoningEndedBy::Salvaged(reason),
                spin_obs,
                wire_effort.clone(),
                None,
            );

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
            update_effort_downshift_state(
                &downshift_remaining,
                downshift_cfg,
                tier,
                has_tools,
                salvage_obs.chars,
                salvage_obs.ended_by,
            );
            emit_reasoning_observation(call_hook.as_deref(), salvage_obs);
            tracing::warn!(
                tier = ?tier,
                trigger = reason.as_str(),
                spin_signal = spin_signal.map(SpinSignalKind::as_str).unwrap_or("none"),
                spin_score = spin_obs.spin_score,
                supervisor_pathology = supervisor_pathology.map(SupervisorPathology::as_str).unwrap_or("none"),
                reasoning_chars = acc.total_chars(),
                "reasoning_phase_salvaged: aborting runaway PureReasoning stream and issuing low-effort salvage retry"
            );

            let excerpt = match (reason, supervisor_pathology, spin_signal) {
                (SalvageTrigger::SupervisorAborted, Some(SupervisorPathology::ManualSimulation), _)
                | (SalvageTrigger::RepetitiveSimulation, _, _)
                | (SalvageTrigger::SpinDetected, _, Some(SpinSignalKind::BacktrackChurn)) => {
                    acc.render_head_only_limited(head_limit)
                }
                (SalvageTrigger::SupervisorAborted, Some(SupervisorPathology::ContextEcho), _)
                | (SalvageTrigger::SpinDetected, _, Some(SpinSignalKind::ContextEcho)) => {
                    String::new()
                }
                (SalvageTrigger::SpinDetected, _, Some(SpinSignalKind::SymbolicDensity)) => {
                    acc.render_tail_only_limited(tail_limit)
                }
                (SalvageTrigger::SupervisorAborted, _, _)
                | (SalvageTrigger::SpinDetected, _, Some(SpinSignalKind::NoveltySaturation) | None)
                | (SalvageTrigger::CharsExceeded | SalvageTrigger::SecsExceeded, _, _) => {
                    acc.render_excerpt_limited(head_limit, tail_limit)
                }
            };
            if let Some(sink) = &salvage_sink {
                sink(ReasoningSalvageEvent {
                    model: request.model.clone(),
                    tier: tier.as_str().to_owned(),
                    trigger: reason.as_str().to_owned(),
                    spin_signal: spin_signal.map(|s| s.as_str().to_owned()),
                    spin_score: f64::from(spin_obs.spin_score),
                    supervisor_pathology: supervisor_pathology.map(|p| p.as_str().to_owned()),
                    reasoning_chars: acc.total_chars(),
                    reasoning_secs: reasoning_started_at
                        .map(|t| t.elapsed().as_secs_f64())
                        .unwrap_or(0.0),
                    captured_truncated,
                    aborted_reasoning: captured_reasoning,
                    salvage_excerpt: excerpt.clone(),
                });
            }
            if acc.total_chars() > 0
                && tx
                    .send(Ok(LlmStreamChunk::Reset {
                        reason: format!(
                            "Aborting runaway reasoning ({}); issuing concise retry",
                            reason.as_str()
                        ),
                    }))
                    .await
                    .is_err()
            {
                return;
            }
            let salvage_req = build_salvage_request(
                &request,
                tier,
                use_structured_wrapup_directive,
                reason,
                spin_signal,
                &excerpt,
                &prohibitions,
                supervisor_guidance.as_deref(),
            );
            let force_tool_use = has_tools && tier != ReasoningGuardTier::WrapUp;
            match scope_force_tool_use(force_tool_use, inner.stream(salvage_req)).await {
                Ok(mut salvage_stream) => {
                    let mut salvage_reasoning_chars: usize = 0;
                    let mut salvage_saw_substantive = false;
                    let mut salvage_emitted_preview = false;
                    while let Some(chunk) = salvage_stream.recv().await {
                        match &chunk {
                            Ok(LlmStreamChunk::ReasoningDelta(delta))
                                if !salvage_saw_substantive =>
                            {
                                salvage_reasoning_chars =
                                    salvage_reasoning_chars.saturating_add(delta.chars().count());
                                if salvage_max_chars > 0
                                    && salvage_reasoning_chars > salvage_max_chars
                                {
                                    tracing::warn!(
                                        tier = ?tier,
                                        salvage_reasoning_chars,
                                        salvage_max_chars,
                                        "reasoning_phase_salvage_capped: aborting runaway salvage stream and returning recoverable Length turn"
                                    );
                                    drop(salvage_stream);
                                    if salvage_emitted_preview
                                        && tx
                                            .send(Ok(LlmStreamChunk::Reset {
                                                reason: "Salvage stream exceeded pure-reasoning cap; yielding recoverable turn".to_owned(),
                                            }))
                                            .await
                                            .is_err()
                                    {
                                        break;
                                    }
                                    let placeholder_tools = request
                                        .effective_tools()
                                        .first()
                                        .map(|spec| {
                                            vec![qioqio_core::ToolCallSpec {
                                                call_id: {
                                                    static SALVAGE_SEQ: std::sync::atomic::AtomicU64 =
                                                        std::sync::atomic::AtomicU64::new(1);
                                                    let seq = SALVAGE_SEQ.fetch_add(
                                                        1,
                                                        std::sync::atomic::Ordering::Relaxed,
                                                    );
                                                    qioqio_core::ToolCallId::from(
                                                        format!("salvage-capped-{seq}").as_str(),
                                                    )
                                                },
                                                name: spec.name.clone(),
                                                arguments: serde_json::json!({
                                                    "__qioqio_salvage_capped": true
                                                }),
                                                opaque_state: None,
                                            }]
                                        })
                                        .unwrap_or_default();
                                    let _ = tx
                                        .send(Ok(LlmStreamChunk::Done(LlmResponse {
                                            model: request.model.clone(),
                                            content: "[reasoning_guard_salvage_capped] Salvage retry exceeded the pure-reasoning budget without emitting a tool call or answer. Emit ONE concrete tool call or final answer immediately.".to_owned(),
                                            reasoning_content: (!excerpt.is_empty())
                                                .then_some(excerpt.clone()),
                                            tool_calls: placeholder_tools,
                                            finish_reason: qioqio_core::FinishReason::Length,
                                            usage: qioqio_core::TokenUsage::default(),
                                            opaque_state: None,
                                        })))
                                        .await;
                                    break;
                                }
                                salvage_emitted_preview = true;
                            }
                            Ok(LlmStreamChunk::TextDelta(t)) if !t.trim().is_empty() => {
                                salvage_saw_substantive = true;
                                salvage_emitted_preview = true;
                            }
                            Ok(LlmStreamChunk::ToolCallDelta { .. }) => {
                                salvage_saw_substantive = true;
                                salvage_emitted_preview = true;
                            }
                            Ok(LlmStreamChunk::Reset { .. }) => {
                                salvage_reasoning_chars = 0;
                                salvage_saw_substantive = false;
                                salvage_emitted_preview = false;
                            }
                            _ => {}
                        }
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
