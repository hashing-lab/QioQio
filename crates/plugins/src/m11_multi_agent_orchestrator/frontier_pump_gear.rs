//! Domain-agnostic slot gear controller, per-role inference profiles, and stream-safe
//! probe deadline orchestration for `M11::FrontierPump`.
//!
//! Guarantees:
//! - **Zero mid-stream LLM cancellation**: active streaming model calls are governed by
//!   provider-level TTFT (`handshake_timeout_ms`) and chunk liveness (`stream_idle_timeout_ms`),
//!   never aborted mid-token by the slice target wall-clock timer.
//! - **Step-boundary budget evaluation & wrap-up immunity**: slice step/time limits are evaluated
//!   strictly at step boundaries; once `[FINAL WRAP-UP STEP]` begins, the final structured JSON
//!   turn completes uninterrupted under the `wrapup` inference profile (keeping `req.tools`
//!   untouched so `PrefixStabilityGuard` stays at epoch 0).
//! - **Momentum-driven escalation (`SlotGear::Probe` -> `SlotGear::Focus`)**: workers producing
//!   objective `M14` ledger gains escalate in-place to long-horizon continuous execution,
//!   terminating on stagnation (`stagnation_step_limit`) instead of a short fixed timer.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use qioqio_core::ReasoningEffort;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::slice_projection::ProbeProgressTracker;
use super::step_activity::{
    DEFAULT_ACTIVITY_WINDOW_SIZE, DEFAULT_COMPETITIVE_YIELD_STEPS, DEFAULT_FOCUS_MIN_GRACE_STEPS,
    DEFAULT_HARD_LOOP_STALL_LIMIT, DEFAULT_UNCONTESTED_FOCUS_MAX_STEPS,
    DEFAULT_UNCONTESTED_FOCUS_WALL_SECS, QueueCompetitionMode, StepActivityKind,
    StepActivityMonitor, StepActivitySnapshot, ToolStepObservation,
};

pub const DEFAULT_FOCUS_MAX_STEPS: usize = 36;
pub const DEFAULT_FOCUS_WALL_SECS: u64 = 600;
pub const DEFAULT_STAGNATION_STEP_LIMIT: usize = 6;
pub const DEFAULT_DEADLOCK_SAFETY_CAP_SECS: u64 = 1_200;
pub const DEFAULT_BREAKTHROUGH_EXTENSION_STEPS: usize = 25;
pub const DEFAULT_BREAKTHROUGH_EXTENSION_SECS: u64 = 180;
pub const DEFAULT_OUTER_CAP_DEADLOCK_GRACE_SECS: u64 = 180;
pub const DEFAULT_TOOL_EXEC_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_DEADLINE_POLL_INTERVAL_MS: u64 = 150;
pub const DEFAULT_WRAPUP_TEMPERATURE_MILLIS: u32 = 100;
/// Sliding window size of recent LLM call durations used to derive model-agnostic wrap-up headroom.
pub const ADAPTIVE_STEP_WINDOW_SIZE: usize = 6;
/// Multiplier applied to observed upper-quartile LLM step latency to reserve wrap-up headroom.
pub const ADAPTIVE_WRAP_HEADROOM_MULTIPLIER: f64 = 2.5;
pub const MIN_ADAPTIVE_WRAP_HEADROOM_SECS: u64 = 45;
pub const MAX_ADAPTIVE_WRAP_HEADROOM_SECS: u64 = 240;

/// Active execution gear for a frontier worker slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotGear {
    #[default]
    Probe,
    Focus,
}

impl SlotGear {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Focus => "focus",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Probe => 0,
            Self::Focus => 1,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Focus,
            _ => Self::Probe,
        }
    }
}

/// Role-specific inference tier selected in `wrap_model_call`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceRole {
    #[default]
    Probe,
    Focus,
    WrapUp,
}

/// Per-role LLM request controls applied via `wrap_model_call` without mutating static prefix
/// or tool schemas.
///
/// `max_tokens` defaults to `None` so providers apply the model's full output ceiling and never
/// truncate long reasoning or tool-call generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InferenceProfile {
    pub reasoning_effort: ReasoningEffort,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

/// Decoupled inference profiles for short probe turns, escalated focus turns, and wrap-up JSON turns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrontierInferenceProfiles {
    pub probe: InferenceProfile,
    pub focus: InferenceProfile,
    pub wrapup: InferenceProfile,
}

impl Default for FrontierInferenceProfiles {
    fn default() -> Self {
        Self {
            probe: InferenceProfile {
                reasoning_effort: ReasoningEffort::Low,
                max_tokens: None,
                temperature: None,
            },
            focus: InferenceProfile {
                reasoning_effort: ReasoningEffort::Medium,
                max_tokens: None,
                temperature: None,
            },
            wrapup: InferenceProfile {
                reasoning_effort: ReasoningEffort::Low,
                max_tokens: None,
                temperature: Some(DEFAULT_WRAPUP_TEMPERATURE_MILLIS as f32 / 1_000.0),
            },
        }
    }
}

impl FrontierInferenceProfiles {
    pub fn for_role(&self, role: InferenceRole) -> &InferenceProfile {
        match role {
            InferenceRole::Probe => &self.probe,
            InferenceRole::Focus => &self.focus,
            InferenceRole::WrapUp => &self.wrapup,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_focus_max_steps() -> usize {
    DEFAULT_FOCUS_MAX_STEPS
}

fn default_focus_wall_secs() -> u64 {
    DEFAULT_FOCUS_WALL_SECS
}

fn default_focus_min_grace_steps() -> usize {
    DEFAULT_FOCUS_MIN_GRACE_STEPS
}

fn default_hard_loop_stall_limit() -> Option<usize> {
    Some(DEFAULT_HARD_LOOP_STALL_LIMIT)
}

fn default_activity_window_size() -> usize {
    DEFAULT_ACTIVITY_WINDOW_SIZE
}

fn default_competitive_yield_steps() -> Option<usize> {
    Some(DEFAULT_COMPETITIVE_YIELD_STEPS)
}

fn default_uncontested_focus_max_steps() -> usize {
    DEFAULT_UNCONTESTED_FOCUS_MAX_STEPS
}

fn default_uncontested_focus_wall_secs() -> u64 {
    DEFAULT_UNCONTESTED_FOCUS_WALL_SECS
}

fn default_deadlock_safety_cap_secs() -> u64 {
    DEFAULT_DEADLOCK_SAFETY_CAP_SECS
}

fn default_breakthrough_extension_steps() -> usize {
    DEFAULT_BREAKTHROUGH_EXTENSION_STEPS
}

fn default_breakthrough_extension_secs() -> u64 {
    DEFAULT_BREAKTHROUGH_EXTENSION_SECS
}

fn default_tool_exec_timeout_secs() -> u64 {
    DEFAULT_TOOL_EXEC_TIMEOUT_SECS
}

/// Configuration for momentum-driven in-place escalation (`Probe` -> `Focus`), invocation
/// diversity loop detection, queue-competition-aware Focus lifetime, per-tool execution timeouts,
/// and outer deadlock safety bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusEscalationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_focus_max_steps")]
    pub focus_max_steps: usize,
    #[serde(default = "default_focus_wall_secs")]
    pub focus_wall_secs: u64,
    /// Optional legacy zero-ledger-delta stagnation cap (`None` disables forced exit on active
    /// `DistinctAction` steps, delegating lifecycle control to `hard_loop_stall_limit` and
    /// `competitive_yield_steps`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stagnation_step_limit: Option<usize>,
    /// Minimum guaranteed `Focus` steps (`>= DEFAULT_PROBE_MAX_STEPS`) before non-loop yield
    /// rules can fire.
    #[serde(default = "default_focus_min_grace_steps")]
    pub focus_min_grace_steps: usize,
    /// Consecutive `RepeatedOrFailing` steps before immediate forced wrap-up (`None` disables).
    #[serde(default = "default_hard_loop_stall_limit")]
    pub hard_loop_stall_limit: Option<usize>,
    /// Sliding window size for duplicate `(tool_name, canonical_args_digest)` detection.
    #[serde(default = "default_activity_window_size")]
    pub activity_window_size: usize,
    /// Consecutive `DistinctAction` steps without `LedgerDelta` before yielding a `Focus` slot
    /// when independent competing carriers are waiting (`None` disables).
    #[serde(default = "default_competitive_yield_steps")]
    pub competitive_yield_steps: Option<usize>,
    /// Optional consecutive zero-variance non-delta steps (identical coarse output structure
    /// bucket) before yielding a `Focus` slot in both `Competitive` and `Uncontested` modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zero_variance_yield_steps: Option<usize>,
    /// Relaxed step ceiling for an uncontested single-carrier `Focus` slot (`active_carriers <= 1`).
    #[serde(default = "default_uncontested_focus_max_steps")]
    pub uncontested_focus_max_steps: usize,
    /// Relaxed wall-clock ceiling (seconds) for an uncontested single-carrier `Focus` slot.
    #[serde(default = "default_uncontested_focus_wall_secs")]
    pub uncontested_focus_wall_secs: u64,
    #[serde(default = "default_deadlock_safety_cap_secs")]
    pub deadlock_safety_cap_secs: u64,
    /// Additional steps granted to an active Focus slot upon observing a verified breakthrough
    /// signal (verified script, deliverable, cross-surface primitive, or active lease).
    #[serde(default = "default_breakthrough_extension_steps")]
    pub breakthrough_extension_steps: usize,
    /// Additional wall-clock seconds granted upon observing a verified breakthrough signal,
    /// strictly bounded by `deadlock_safety_cap_secs` (and any outer wall cap).
    #[serde(default = "default_breakthrough_extension_secs")]
    pub breakthrough_extension_secs: u64,
    #[serde(default = "default_tool_exec_timeout_secs")]
    pub tool_exec_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub single_carrier_auto_focus: bool,
}

impl Default for FocusEscalationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            focus_max_steps: DEFAULT_FOCUS_MAX_STEPS,
            focus_wall_secs: DEFAULT_FOCUS_WALL_SECS,
            stagnation_step_limit: None,
            focus_min_grace_steps: DEFAULT_FOCUS_MIN_GRACE_STEPS,
            hard_loop_stall_limit: Some(DEFAULT_HARD_LOOP_STALL_LIMIT),
            activity_window_size: DEFAULT_ACTIVITY_WINDOW_SIZE,
            competitive_yield_steps: Some(DEFAULT_COMPETITIVE_YIELD_STEPS),
            zero_variance_yield_steps: None,
            uncontested_focus_max_steps: DEFAULT_UNCONTESTED_FOCUS_MAX_STEPS,
            uncontested_focus_wall_secs: DEFAULT_UNCONTESTED_FOCUS_WALL_SECS,
            deadlock_safety_cap_secs: DEFAULT_DEADLOCK_SAFETY_CAP_SECS,
            breakthrough_extension_steps: DEFAULT_BREAKTHROUGH_EXTENSION_STEPS,
            breakthrough_extension_secs: DEFAULT_BREAKTHROUGH_EXTENSION_SECS,
            tool_exec_timeout_secs: DEFAULT_TOOL_EXEC_TIMEOUT_SECS,
            single_carrier_auto_focus: true,
        }
    }
}

/// Structured telemetry payload emitted when a typed breakthrough signal extends an active slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakthroughContinuationEvent {
    pub step: usize,
    pub previous_gear: SlotGear,
    pub new_gear: SlotGear,
    pub added_steps: usize,
    pub added_wall_secs: u64,
    pub new_step_budget: usize,
    pub new_wall_budget_secs: u64,
    pub total_breakthrough_extensions: u8,
}

/// Outcome of a step-boundary budget evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepBudgetDecision {
    Continue,
    EscalatedToFocus,
    EnterWrapUp,
}

/// Snapshot of the current slice's live gear and remaining step/time budgets for dynamic prompt
/// clock rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliceBudgetSnapshot {
    pub gear: SlotGear,
    pub competition_mode: QueueCompetitionMode,
    pub step: usize,
    pub step_budget: usize,
    pub elapsed_secs: u64,
    pub target_wall_secs: u64,
    pub stagnant_steps: usize,
    pub stagnation_limit: Option<usize>,
    pub distinct_since_delta: usize,
    pub competitive_yield_limit: Option<usize>,
    pub loop_stall_steps: usize,
    pub hard_loop_stall_limit: Option<usize>,
    pub in_wrapup: bool,
}

/// RAII guard marking an in-flight LLM stream active so the outer safety watcher never cancels
/// an actively streaming response.
pub struct ActiveLlmCallGuard {
    flag: Arc<AtomicBool>,
}

impl ActiveLlmCallGuard {
    pub fn enter(flag: Arc<AtomicBool>) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self { flag }
    }
}

impl Drop for ActiveLlmCallGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// Shared step-boundary gear, budget, and stream-liveness controller for a single frontier slot.
pub struct SlotGearController {
    gear: AtomicU8,
    in_wrapup: AtomicBool,
    llm_call_active: Arc<AtomicBool>,
    tool_call_active: Arc<AtomicBool>,
    started_at: Instant,
    step_budget: AtomicUsize,
    base_focus_step_budget: AtomicUsize,
    wall_budget_secs: Arc<AtomicU64>,
    base_focus_wall_secs: AtomicU64,
    outer_wall_cap_secs: Option<u64>,
    active_carriers: Arc<AtomicUsize>,
    focus_entered_step: AtomicUsize,
    extension_steps: usize,
    extension_timeout_secs: u64,
    max_extensions: u8,
    extensions_granted: AtomicU8,
    breakthrough_extensions_granted: AtomicU8,
    breakthrough_step_bonus: AtomicUsize,
    breakthrough_wall_bonus_secs: AtomicU64,
    last_observed_gains: AtomicUsize,
    last_observed_breakthroughs: AtomicUsize,
    stagnant_steps: AtomicUsize,
    last_evaluated_step: AtomicUsize,
    activity: std::sync::Mutex<StepActivityMonitor>,
    llm_step_durations_secs: std::sync::Mutex<VecDeque<f64>>,
    external_wrapup_epoch: Option<Arc<AtomicU64>>,
    initial_wrapup_epoch: u64,
    escalation: FocusEscalationConfig,
    progress: Arc<ProbeProgressTracker>,
    focus_limiter: Option<Arc<Semaphore>>,
    focus_permit: std::sync::Mutex<Option<OwnedSemaphorePermit>>,
}

impl SlotGearController {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        initial_gear: SlotGear,
        initial_step_budget: usize,
        initial_wall_secs: u64,
        extension_steps: usize,
        extension_timeout_secs: u64,
        max_extensions: u8,
        escalation: FocusEscalationConfig,
        progress: Arc<ProbeProgressTracker>,
        focus_limiter: Option<Arc<Semaphore>>,
    ) -> Self {
        let mut effective_gear = initial_gear;
        let mut held_permit = None;
        if effective_gear == SlotGear::Focus
            && let Some(sem) = &focus_limiter
        {
            match Arc::clone(sem).try_acquire_owned() {
                Ok(p) => held_permit = Some(p),
                Err(_) => effective_gear = SlotGear::Probe,
            }
        }
        let base_focus_steps = if escalation.focus_max_steps == 0 || initial_step_budget == 0 {
            0
        } else {
            initial_step_budget.max(escalation.focus_max_steps)
        };
        let base_focus_wall = initial_wall_secs.max(escalation.focus_wall_secs).max(1);
        let step_budget = if effective_gear == SlotGear::Focus {
            if base_focus_steps == 0 || escalation.uncontested_focus_max_steps == 0 {
                0
            } else {
                base_focus_steps.max(escalation.uncontested_focus_max_steps)
            }
        } else {
            initial_step_budget
        };
        let wall_secs = if effective_gear == SlotGear::Focus {
            base_focus_wall.max(escalation.uncontested_focus_wall_secs)
        } else {
            initial_wall_secs
        };
        let window_size = escalation.activity_window_size;
        Self {
            gear: AtomicU8::new(effective_gear.to_u8()),
            in_wrapup: AtomicBool::new(false),
            llm_call_active: Arc::new(AtomicBool::new(false)),
            tool_call_active: Arc::new(AtomicBool::new(false)),
            started_at: Instant::now(),
            step_budget: AtomicUsize::new(step_budget),
            base_focus_step_budget: AtomicUsize::new(base_focus_steps),
            wall_budget_secs: Arc::new(AtomicU64::new(wall_secs.max(1))),
            base_focus_wall_secs: AtomicU64::new(base_focus_wall),
            outer_wall_cap_secs: None,
            active_carriers: Arc::new(AtomicUsize::new(1)),
            focus_entered_step: AtomicUsize::new(0),
            extension_steps,
            extension_timeout_secs,
            max_extensions,
            extensions_granted: AtomicU8::new(0),
            breakthrough_extensions_granted: AtomicU8::new(0),
            breakthrough_step_bonus: AtomicUsize::new(0),
            breakthrough_wall_bonus_secs: AtomicU64::new(0),
            last_observed_gains: AtomicUsize::new(0),
            last_observed_breakthroughs: AtomicUsize::new(0),
            stagnant_steps: AtomicUsize::new(0),
            last_evaluated_step: AtomicUsize::new(usize::MAX),
            activity: std::sync::Mutex::new(StepActivityMonitor::new(window_size)),
            llm_step_durations_secs: std::sync::Mutex::new(VecDeque::with_capacity(
                ADAPTIVE_STEP_WINDOW_SIZE,
            )),
            external_wrapup_epoch: None,
            initial_wrapup_epoch: 0,
            escalation,
            progress,
            focus_limiter,
            focus_permit: std::sync::Mutex::new(held_permit),
        }
    }

    /// Attaches a shared epoch counter incremented by an external graceful wrap-up signal
    /// (e.g. `SIGUSR1` before an outer round deadline). Only slots alive before the signal
    /// (`current_epoch > initial_wrapup_epoch`) enter `WrapUp`; any subsequent slot dispatched
    /// after a breakthrough extension snapshots the newer epoch and runs unimpeded.
    pub fn with_external_wrapup_epoch(mut self, epoch: Option<Arc<AtomicU64>>) -> Self {
        self.initial_wrapup_epoch = epoch
            .as_ref()
            .map_or(0, |counter| counter.load(Ordering::SeqCst));
        self.external_wrapup_epoch = epoch;
        self
    }

    pub fn external_wrapup_requested(&self) -> bool {
        self.external_wrapup_epoch
            .as_ref()
            .is_some_and(|counter| counter.load(Ordering::SeqCst) > self.initial_wrapup_epoch)
    }

    /// Records the observed wall-clock duration of one LLM call for model-agnostic wrap-up
    /// headroom adaptation (fast models keep tight headroom; slow reasoning models reserve
    /// proportionally larger headroom before `wall_budget_secs`).
    pub fn record_llm_call_duration(&self, elapsed: Duration) {
        let secs = elapsed.as_secs_f64().clamp(0.5, 600.0);
        let mut guard = self
            .llm_step_durations_secs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= ADAPTIVE_STEP_WINDOW_SIZE {
            guard.pop_front();
        }
        guard.push_back(secs);
    }

    /// Returns the upper-quartile (P80-style) observed LLM step duration in seconds across the
    /// sliding window, or `None` when no LLM calls have been observed yet.
    pub fn observed_step_secs(&self) -> Option<f64> {
        let guard = self
            .llm_step_durations_secs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = guard.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let idx = ((sorted.len() * 4).saturating_sub(1) / 5).min(sorted.len() - 1);
        Some(sorted[idx])
    }

    /// Computes model-agnostic wrap-up headroom (seconds) reserved before `wall_budget_secs`.
    /// Returns `0` until at least one LLM duration is observed so synthetic non-LLM unit tests
    /// retain exact `elapsed >= wall` semantics; once calls are observed, scales smoothly from
    /// `45s` (fast models) up to `240s` (slow reasoning models), capped at `wall / 3`.
    pub fn adaptive_wrap_headroom_secs(&self) -> u64 {
        let Some(obs) = self.observed_step_secs() else {
            return 0;
        };
        let wall = self.current_wall_budget_secs();
        if wall < 3 {
            return 0;
        }
        let raw = (obs * ADAPTIVE_WRAP_HEADROOM_MULTIPLIER).ceil() as u64;
        let clamped = raw.clamp(
            MIN_ADAPTIVE_WRAP_HEADROOM_SECS,
            MAX_ADAPTIVE_WRAP_HEADROOM_SECS,
        );
        clamped.min(wall / 3)
    }

    /// Clamps this slot's effective wall-clock target (across Probe, Focus, extensions, and
    /// uncontested mode) to `cap` seconds so a single Focus worker cannot starve outer
    /// `FrontierDriver` Synthesizer/curation headroom.
    pub fn with_outer_wall_cap_secs(mut self, cap: Option<u64>) -> Self {
        self.outer_wall_cap_secs = cap.filter(|&v| v > 0);
        if let Some(c) = self.outer_wall_cap_secs {
            let cur_base = self.base_focus_wall_secs.load(Ordering::SeqCst);
            self.base_focus_wall_secs
                .store(cur_base.min(c).max(1), Ordering::SeqCst);
            let cur_wall = self.wall_budget_secs.load(Ordering::SeqCst);
            self.wall_budget_secs
                .store(cur_wall.min(c).max(1), Ordering::SeqCst);
        }
        self.refresh_effective_focus_budgets();
        self
    }

    fn apply_outer_wall_cap(&self, raw: u64) -> u64 {
        match self.outer_wall_cap_secs {
            Some(cap) if cap > 0 => raw.min(cap).max(1),
            _ => raw.max(1),
        }
    }

    /// Attaches a shared live active-carrier counter (updated by the pool or step guard) and
    /// immediately synchronizes Focus budgets with the active competition mode.
    pub fn with_active_carriers(mut self, active_carriers: Arc<AtomicUsize>) -> Self {
        self.active_carriers = active_carriers;
        self.refresh_effective_focus_budgets();
        self
    }

    pub fn set_active_carriers(&self, active_carriers: usize) {
        self.active_carriers.store(active_carriers, Ordering::SeqCst);
        self.refresh_effective_focus_budgets();
    }

    pub fn active_carriers(&self) -> usize {
        self.active_carriers.load(Ordering::SeqCst)
    }

    pub fn competition_mode(&self) -> QueueCompetitionMode {
        QueueCompetitionMode::from_active_carriers(self.active_carriers())
    }

    fn refresh_effective_focus_budgets(&self) {
        if self.gear() != SlotGear::Focus {
            return;
        }
        let mode = self.competition_mode();
        let base_steps = self.base_focus_step_budget.load(Ordering::SeqCst);
        let eff_steps_base = match mode {
            QueueCompetitionMode::Uncontested => {
                if base_steps == 0 || self.escalation.uncontested_focus_max_steps == 0 {
                    0
                } else {
                    base_steps.max(self.escalation.uncontested_focus_max_steps)
                }
            }
            QueueCompetitionMode::Competitive => base_steps,
        };
        let bonus_steps = self.breakthrough_step_bonus.load(Ordering::SeqCst);
        let eff_steps = if eff_steps_base == 0 {
            0
        } else {
            eff_steps_base.saturating_add(bonus_steps)
        };
        self.step_budget.store(eff_steps, Ordering::SeqCst);

        let base_wall = self.base_focus_wall_secs.load(Ordering::SeqCst);
        let eff_wall_base = match mode {
            QueueCompetitionMode::Uncontested => {
                base_wall.max(self.escalation.uncontested_focus_wall_secs)
            }
            QueueCompetitionMode::Competitive => base_wall,
        };
        let bonus_wall = self.breakthrough_wall_bonus_secs.load(Ordering::SeqCst);
        let eff_wall = if bonus_wall > 0 {
            let cap = self.escalation.deadlock_safety_cap_secs;
            let extended = eff_wall_base.saturating_add(bonus_wall);
            if cap > 0 {
                extended.min(cap.max(eff_wall_base))
            } else {
                extended
            }
        } else {
            eff_wall_base
        };
        self.wall_budget_secs
            .store(self.apply_outer_wall_cap(eff_wall), Ordering::SeqCst);
    }

    /// Records a completed tool invocation in the sliding-window activity monitor.
    pub fn record_tool_activity(&self, obs: ToolStepObservation) -> StepActivityKind {
        let step = obs.step;
        let kind = self
            .activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_tool_observation(obs);
        if kind == StepActivityKind::LedgerDelta {
            self.stagnant_steps.store(0, Ordering::SeqCst);
            let _ = self.record_step_progress_and_maybe_escalate(step);
        }
        kind
    }

    pub fn activity_snapshot(&self) -> StepActivitySnapshot {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    pub fn consecutive_non_delta_for_tool(&self, tool_name: &str) -> usize {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .consecutive_non_delta_for_tool(tool_name)
    }

    pub fn consecutive_errors_for_tool(&self, tool_name: &str) -> usize {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .consecutive_errors_for_tool(tool_name)
    }

    pub fn gear(&self) -> SlotGear {
        SlotGear::from_u8(self.gear.load(Ordering::SeqCst))
    }

    pub fn in_wrapup(&self) -> bool {
        self.in_wrapup.load(Ordering::SeqCst)
    }

    pub fn active_role(&self) -> InferenceRole {
        if self.in_wrapup() {
            InferenceRole::WrapUp
        } else if self.gear() == SlotGear::Focus {
            InferenceRole::Focus
        } else {
            InferenceRole::Probe
        }
    }

    pub fn extensions_granted(&self) -> u8 {
        self.extensions_granted.load(Ordering::SeqCst)
    }

    pub fn breakthrough_extensions_granted(&self) -> u8 {
        self.breakthrough_extensions_granted.load(Ordering::SeqCst)
    }

    /// Detects newly recorded typed breakthrough signals on `self.progress` (verified script,
    /// deliverable, cross-surface primitive, or active lease) and, unless wrap-up has already
    /// started:
    /// 1. Escalates/locks the slot into [`SlotGear::Focus`];
    /// 2. Resets `competitive_yield_steps` (`distinct_since_delta`) and stagnation counters;
    /// 3. Grants `breakthrough_extension_steps` and `breakthrough_extension_secs` bounded strictly
    ///    by `deadlock_safety_cap_secs` (and any outer wall cap).
    ///
    /// Subsequent `zero_variance_yield_steps`, `stagnation_step_limit`, or `hard_loop_stall_limit`
    /// checks continue to yield cleanly so the slot cannot wedge.
    pub fn apply_breakthrough_if_observed(
        &self,
        step: usize,
    ) -> Option<BreakthroughContinuationEvent> {
        if self.in_wrapup() {
            return None;
        }
        let total_bt = self.progress.total_breakthroughs();
        let prev_bt = self.last_observed_breakthroughs.load(Ordering::SeqCst);
        if total_bt <= prev_bt {
            return None;
        }
        if self
            .last_observed_breakthroughs
            .compare_exchange(prev_bt, total_bt, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        let current_gains = self.progress.total_gains();
        let _ = self
            .last_observed_gains
            .fetch_max(current_gains, Ordering::SeqCst);

        let previous_gear = self.gear();
        let prev_step_budget = self.current_step_budget();
        let prev_wall_budget = self.current_wall_budget_secs();

        if previous_gear == SlotGear::Probe {
            if let Some(sem) = &self.focus_limiter
                && let Ok(permit) = Arc::clone(sem).try_acquire_owned()
                && let Ok(mut guard) = self.focus_permit.lock()
            {
                *guard = Some(permit);
            }
            self.gear.store(SlotGear::Focus.to_u8(), Ordering::SeqCst);
            self.focus_entered_step.store(step, Ordering::SeqCst);
            let base_steps = if self.escalation.focus_max_steps == 0 || prev_step_budget == 0 {
                0
            } else {
                prev_step_budget.max(self.escalation.focus_max_steps)
            };
            self.base_focus_step_budget
                .store(base_steps, Ordering::SeqCst);
            let next_base_wall =
                self.apply_outer_wall_cap(prev_wall_budget.max(self.escalation.focus_wall_secs));
            self.base_focus_wall_secs
                .store(next_base_wall, Ordering::SeqCst);
        }

        // Reset competitive yield & stagnation counters on breakthrough while preserving normal
        // post-breakthrough yield enforcement (`zero_variance_yield_steps` / `stagnation_step_limit`).
        self.stagnant_steps.store(0, Ordering::SeqCst);
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_external_ledger_delta();

        self.breakthrough_step_bonus
            .fetch_add(self.escalation.breakthrough_extension_steps, Ordering::SeqCst);
        self.breakthrough_wall_bonus_secs
            .fetch_add(self.escalation.breakthrough_extension_secs, Ordering::SeqCst);
        self.extensions_granted.fetch_add(1, Ordering::SeqCst);
        let total_bt_ext = self
            .breakthrough_extensions_granted
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);

        self.refresh_effective_focus_budgets();
        let new_step_budget = self.current_step_budget();
        let new_wall_budget_secs = self.current_wall_budget_secs();

        tracing::info!(
            step,
            previous_gear = previous_gear.as_str(),
            new_gear = SlotGear::Focus.as_str(),
            added_steps = new_step_budget.saturating_sub(prev_step_budget),
            added_wall_secs = new_wall_budget_secs.saturating_sub(prev_wall_budget),
            new_step_budget,
            new_wall_budget_secs,
            total_breakthrough_extensions = total_bt_ext,
            "SlotGearController breakthrough focus continuation granted"
        );

        Some(BreakthroughContinuationEvent {
            step,
            previous_gear,
            new_gear: SlotGear::Focus,
            added_steps: new_step_budget.saturating_sub(prev_step_budget),
            added_wall_secs: new_wall_budget_secs.saturating_sub(prev_wall_budget),
            new_step_budget,
            new_wall_budget_secs,
            total_breakthrough_extensions: total_bt_ext,
        })
    }

    pub fn llm_call_active_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.llm_call_active)
    }

    pub fn tool_call_active_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.tool_call_active)
    }

    pub fn wall_budget_secs_arc(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.wall_budget_secs)
    }

    pub fn current_wall_budget_secs(&self) -> u64 {
        self.wall_budget_secs.load(Ordering::SeqCst)
    }

    pub fn current_step_budget(&self) -> usize {
        self.step_budget.load(Ordering::SeqCst)
    }

    pub fn elapsed_secs(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }

    pub fn tool_exec_timeout_secs(&self) -> u64 {
        self.escalation.tool_exec_timeout_secs
    }

    pub fn deadlock_safety_cap_secs(&self) -> u64 {
        if let Some(cap) = self.outer_wall_cap_secs {
            return cap.saturating_add(DEFAULT_OUTER_CAP_DEADLOCK_GRACE_SECS);
        }
        let base_cap = self.escalation.deadlock_safety_cap_secs;
        let current_wall = self.current_wall_budget_secs();
        let max_wall = if self.escalation.enabled || self.gear() == SlotGear::Focus {
            current_wall.max(self.escalation.uncontested_focus_wall_secs)
        } else {
            current_wall
        };
        base_cap.max(max_wall.saturating_mul(2))
    }

    pub fn snapshot(&self, step: usize) -> SliceBudgetSnapshot {
        self.refresh_effective_focus_budgets();
        let act = self.activity_snapshot();
        SliceBudgetSnapshot {
            gear: self.gear(),
            competition_mode: self.competition_mode(),
            step,
            step_budget: self.current_step_budget(),
            elapsed_secs: self.elapsed_secs(),
            target_wall_secs: self.current_wall_budget_secs(),
            stagnant_steps: self.stagnant_steps.load(Ordering::SeqCst),
            stagnation_limit: self.escalation.stagnation_step_limit,
            distinct_since_delta: act.distinct_since_delta,
            competitive_yield_limit: self.escalation.competitive_yield_steps,
            loop_stall_steps: act.loop_stall_steps,
            hard_loop_stall_limit: self.escalation.hard_loop_stall_limit,
            in_wrapup: self.in_wrapup(),
        }
    }

    /// Evaluates whether the worker made new objective `M14` gains since the previous step and,
    /// if eligible, escalates `Probe -> Focus` (or grants a step/time extension).
    pub fn record_step_progress_and_maybe_escalate(&self, step: usize) -> bool {
        if self.in_wrapup() {
            return false;
        }
        let gains = self.progress.total_gains();
        let prev = self.last_observed_gains.load(Ordering::SeqCst);
        if gains > prev {
            self.last_observed_gains.store(gains, Ordering::SeqCst);
            self.stagnant_steps.store(0, Ordering::SeqCst);
            self.activity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_external_ledger_delta();
            if self.gear() == SlotGear::Probe && self.escalation.enabled {
                return self.try_escalate_to_focus(step);
            }
            return false;
        }
        // Only increment legacy stagnation counter once per distinct model step > 0.
        if step > 0 {
            let prev_step = self.last_evaluated_step.swap(step, Ordering::SeqCst);
            if prev_step != step {
                self.stagnant_steps.fetch_add(1, Ordering::SeqCst);
            }
        }
        false
    }

    fn try_escalate_to_focus(&self, step: usize) -> bool {
        if let Some(sem) = &self.focus_limiter {
            let Ok(permit) = Arc::clone(sem).try_acquire_owned() else {
                return self.try_grant_probe_extension();
            };
            if let Ok(mut guard) = self.focus_permit.lock() {
                *guard = Some(permit);
            }
        }
        if self
            .gear
            .compare_exchange(
                SlotGear::Probe.to_u8(),
                SlotGear::Focus.to_u8(),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return false;
        }
        self.focus_entered_step.store(step, Ordering::SeqCst);
        self.extensions_granted.fetch_add(1, Ordering::SeqCst);
        let cur_steps = self.step_budget.load(Ordering::SeqCst);
        let base_steps = if self.escalation.focus_max_steps == 0 || cur_steps == 0 {
            0
        } else {
            cur_steps.max(self.escalation.focus_max_steps)
        };
        self.base_focus_step_budget
            .store(base_steps, Ordering::SeqCst);
        let cur_wall = self.wall_budget_secs.load(Ordering::SeqCst);
        let next_base = self.apply_outer_wall_cap(cur_wall.max(self.escalation.focus_wall_secs));
        self.base_focus_wall_secs.store(next_base, Ordering::SeqCst);
        self.refresh_effective_focus_budgets();
        true
    }

    fn try_grant_probe_extension(&self) -> bool {
        let granted = self.extensions_granted.load(Ordering::SeqCst);
        if granted >= self.max_extensions {
            return false;
        }
        if self
            .extensions_granted
            .compare_exchange(granted, granted + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let cur_steps = self.step_budget.load(Ordering::SeqCst);
        if cur_steps > 0 {
            self.step_budget
                .fetch_add(self.extension_steps, Ordering::SeqCst);
        }
        let next_wall = self.apply_outer_wall_cap(
            self.wall_budget_secs
                .load(Ordering::SeqCst)
                .saturating_add(self.extension_timeout_secs),
        );
        self.wall_budget_secs.store(next_wall, Ordering::SeqCst);
        true
    }

    /// Evaluates slice limits strictly at a step boundary (never mid-stream).
    /// Returns `EnterWrapUp` once hard loop stall, budget, or competitive Focus yield is reached,
    /// granting wrap-up immunity for the final structured JSON response.
    pub fn evaluate_step_boundary(&self, step: usize) -> StepBudgetDecision {
        if self.in_wrapup() {
            return StepBudgetDecision::EnterWrapUp;
        }
        if self.external_wrapup_requested() {
            self.in_wrapup.store(true, Ordering::SeqCst);
            return StepBudgetDecision::EnterWrapUp;
        }
        self.refresh_effective_focus_budgets();
        if let Some(bt) = self.apply_breakthrough_if_observed(step) {
            return if bt.previous_gear == SlotGear::Probe {
                StepBudgetDecision::EscalatedToFocus
            } else {
                StepBudgetDecision::Continue
            };
        }
        let escalated = self.record_step_progress_and_maybe_escalate(step);
        if escalated {
            return StepBudgetDecision::EscalatedToFocus;
        }

        let act = self.activity_snapshot();
        // Hard loop stall overrides grace in every gear/mode so genuine infinite loops stop fast.
        if let Some(loop_limit) = self.escalation.hard_loop_stall_limit
            && loop_limit > 0
            && act.loop_stall_steps >= loop_limit
        {
            self.in_wrapup.store(true, Ordering::SeqCst);
            return StepBudgetDecision::EnterWrapUp;
        }

        let cap = self.step_budget.load(Ordering::SeqCst);
        let wall = self.wall_budget_secs.load(Ordering::SeqCst);
        let elapsed = self.elapsed_secs();
        let step_hit = cap > 0 && step >= cap;
        let soft_wall = wall
            .saturating_sub(self.adaptive_wrap_headroom_secs())
            .max(1);
        let time_hit = wall > 0 && elapsed >= soft_wall;

        let focus_steps_elapsed =
            step.saturating_sub(self.focus_entered_step.load(Ordering::SeqCst));
        let past_grace = focus_steps_elapsed >= self.escalation.focus_min_grace_steps;
        let competitive_yield_hit = self.gear() == SlotGear::Focus
            && past_grace
            && self.competition_mode() == QueueCompetitionMode::Competitive
            && self
                .escalation
                .competitive_yield_steps
                .is_some_and(|limit| limit > 0 && act.distinct_since_delta >= limit);
        let zero_variance_yield_hit = self.gear() == SlotGear::Focus
            && self
                .escalation
                .zero_variance_yield_steps
                .is_some_and(|limit| limit > 0 && act.homogeneous_non_delta_streak >= limit);
        let legacy_stagnant_hit = self.gear() == SlotGear::Focus
            && past_grace
            && self
                .escalation
                .stagnation_step_limit
                .is_some_and(|limit| limit > 0 && self.stagnant_steps.load(Ordering::SeqCst) >= limit);

        if !(step_hit
            || time_hit
            || competitive_yield_hit
            || zero_variance_yield_hit
            || legacy_stagnant_hit)
        {
            return StepBudgetDecision::Continue;
        }

        // Before entering wrap-up in Probe gear, check if gains arrived since the last check
        // that allow one last extension when Focus escalation was disabled or permit-capped.
        if self.gear() == SlotGear::Probe
            && self.progress.total_gains() > self.last_observed_gains.load(Ordering::SeqCst)
        {
            self.last_observed_gains
                .store(self.progress.total_gains(), Ordering::SeqCst);
            let extended = if self.escalation.enabled {
                self.try_escalate_to_focus(step)
            } else {
                self.try_grant_probe_extension()
            };
            if extended {
                return if self.gear() == SlotGear::Focus {
                    StepBudgetDecision::EscalatedToFocus
                } else {
                    StepBudgetDecision::Continue
                };
            }
        }

        self.in_wrapup.store(true, Ordering::SeqCst);
        StepBudgetDecision::EnterWrapUp
    }
}

/// Stream-safe outer deadline future for a frontier worker slot.
///
/// - Never aborts an actively streaming LLM call (`llm_call_active == true`), an in-flight
///   step-boundary handoff, or a wrap-up turn (`in_wrapup == true`) at the slice target wall clock;
/// - Still catches genuinely hung tool executions (`tool_call_active == true && !in_wrapup`)
///   once `wall_budget_secs` elapses (or falls back to `wall_budget_secs` for external executors
///   where no runtime guard is mounted);
/// - Enforces `hard_deadlock_secs` as an absolute last-resort ceiling against deadlocks.
pub async fn wait_for_safe_probe_deadline(
    controller: Arc<SlotGearController>,
    hard_deadlock_secs: u64,
    guard_attached: bool,
) {
    let started = Instant::now();
    let poll = Duration::from_millis(DEFAULT_DEADLINE_POLL_INTERVAL_MS);
    loop {
        let elapsed = started.elapsed().as_secs();
        let cap = hard_deadlock_secs.max(controller.current_wall_budget_secs().saturating_mul(2));
        if elapsed >= cap {
            break;
        }
        let target = controller.current_wall_budget_secs();
        if elapsed >= target {
            if !guard_attached {
                break;
            }
            let llm_busy = controller.llm_call_active.load(Ordering::SeqCst);
            let tool_busy = controller.tool_call_active.load(Ordering::SeqCst);
            let wrapping = controller.in_wrapup();
            // Only abort at `target` when a non-wrapup tool subprocess is genuinely hung;
            // never interrupt a live LLM stream or the step-boundary handoff into wrap-up.
            if tool_busy && !llm_busy && !wrapping {
                break;
            }
        }
        tokio::time::sleep(poll).await;
    }
}
