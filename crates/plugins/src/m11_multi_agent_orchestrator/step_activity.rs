//! Domain-agnostic step activity monitoring and queue-competition lifecycle policy
//! for `M11::FrontierPump`.
//!
//! Replaces ledger-delta-only stagnation tracking with pure observable tool-invocation
//! diversity (`(tool_name, canonical_args_digest)` and `(exit_code, output_digest)`):
//! - `LedgerDelta`: objective `M14` / sink write -> resets all counters.
//! - `DistinctAction`: novel `(tool_name, canonical_args_digest)` in the sliding window
//!   (including different-argument non-zero exits such as hypothesis falsification probes)
//!   -> resets `loop_stall_steps`, advances `distinct_since_delta`.
//! - `RepeatedOrFailing`: duplicate `(tool_name, canonical_args_digest)` within the sliding
//!   window, protocol-level tool error (`is_error && exit_code.is_none()`), or consecutive
//!   identical error output digest -> increments `loop_stall_steps`.

use std::collections::{BTreeMap, VecDeque};

use qioqio_core::{canonicalize_json_value, fnv1a_hex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Minimum guaranteed steps for a `SlotGear::Focus` slot (`>= DEFAULT_PROBE_MAX_STEPS = 12`)
/// preventing `Focus < Probe` lifetime inversion; only hard loop stalls can exit earlier.
pub const DEFAULT_FOCUS_MIN_GRACE_STEPS: usize = 16;
/// Consecutive `RepeatedOrFailing` steps before immediate clean wrap-up termination.
pub const DEFAULT_HARD_LOOP_STALL_LIMIT: usize = 4;
/// Sliding window size for duplicate `(tool_name, canonical_args_digest)` detection.
pub const DEFAULT_ACTIVITY_WINDOW_SIZE: usize = 8;
/// Consecutive `DistinctAction` steps without `LedgerDelta` before yielding a `Focus` slot
/// when independent competing carriers are waiting in the frontier queue.
pub const DEFAULT_COMPETITIVE_YIELD_STEPS: usize = 16;
/// Relaxed step ceiling for an uncontested single-carrier `Focus` slot (`active_carriers <= 1`).
pub const DEFAULT_UNCONTESTED_FOCUS_MAX_STEPS: usize = 96;
/// Relaxed wall-clock budget (seconds) for an uncontested single-carrier `Focus` slot.
pub const DEFAULT_UNCONTESTED_FOCUS_WALL_SECS: u64 = 1_800;

/// Pure observable classification of a single worker step's tool execution activity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepActivityKind {
    /// Step wrote objective records to `M14` / `$QIOQIO_FRONTIER_SINK`.
    LedgerDelta,
    /// Step executed a novel `(tool_name, canonical_args_digest)` without protocol/loop error.
    #[default]
    DistinctAction,
    /// Step repeated an identical recent invocation or hit protocol/repeated failing errors.
    RepeatedOrFailing,
}

impl StepActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LedgerDelta => "ledger_delta",
            Self::DistinctAction => "distinct_action",
            Self::RepeatedOrFailing => "repeated_or_failing",
        }
    }
}

/// Queue contention state determining opportunity cost of holding a long-horizon `Focus` slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueCompetitionMode {
    /// Active independent carrier cardinality `<= 1` (zero slot opportunity cost).
    #[default]
    Uncontested,
    /// Two or more independent carriers are active/competing for worker slots.
    Competitive,
}

impl QueueCompetitionMode {
    pub fn from_active_carriers(active_carriers: usize) -> Self {
        if active_carriers <= 1 {
            Self::Uncontested
        } else {
            Self::Competitive
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uncontested => "uncontested",
            Self::Competitive => "competitive",
        }
    }
}

/// Coarse domain-agnostic structural bucket `(exit_code, is_error, len_log2_bucket, line_log2_bucket)`
/// used to detect homogeneous zero-variance probing across distinct tool arguments.
pub type OutputStructureSig = (Option<i32>, bool, u8, u8);

fn log2_bucket(n: usize) -> u8 {
    if n == 0 {
        0
    } else {
        (usize::BITS - n.leading_zeros()) as u8
    }
}

pub fn compute_output_structure_sig(
    exit_code: Option<i32>,
    is_error: bool,
    output_content: &str,
) -> OutputStructureSig {
    let trimmed = output_content.trim();
    (
        exit_code,
        is_error,
        log2_bucket(trimmed.len()),
        log2_bucket(trimmed.lines().count()),
    )
}

/// Pure observable tool invocation record fed into [`StepActivityMonitor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolStepObservation {
    pub step: usize,
    pub tool_name: String,
    pub canonical_args_digest: String,
    pub exit_code: Option<i32>,
    pub is_error: bool,
    pub output_digest: String,
    pub output_structure_sig: OutputStructureSig,
    pub ledger_delta: bool,
}

impl ToolStepObservation {
    pub fn from_call_and_output(
        step: usize,
        tool_name: &str,
        arguments: &Value,
        exit_code: Option<i32>,
        is_error: bool,
        output_content: &str,
        ledger_delta: bool,
    ) -> Self {
        Self {
            step,
            tool_name: tool_name.to_owned(),
            canonical_args_digest: canonical_args_digest(arguments),
            exit_code,
            is_error,
            output_digest: fnv1a_hex(output_content.as_bytes()),
            output_structure_sig: compute_output_structure_sig(exit_code, is_error, output_content),
            ledger_delta,
        }
    }
}

/// Computes a deterministic canonical digest of tool JSON arguments (key-order invariant).
pub fn canonical_args_digest(args: &Value) -> String {
    let canonical = canonicalize_json_value(args);
    let serialized = serde_json::to_string(&canonical).unwrap_or_default();
    fnv1a_hex(serialized.as_bytes())
}

/// Snapshot of [`StepActivityMonitor`] counters for telemetry and budget decisions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepActivitySnapshot {
    pub last_kind: StepActivityKind,
    pub distinct_since_delta: usize,
    pub loop_stall_steps: usize,
    pub homogeneous_non_delta_streak: usize,
    pub observed_steps: usize,
}

/// Sliding-window tool-invocation diversity tracker (zero domain/text heuristics).
#[derive(Debug)]
pub struct StepActivityMonitor {
    window_size: usize,
    recent_calls: VecDeque<(String, String)>,
    last_error_sig: Option<(String, String)>,
    last_output_structure_sig: Option<OutputStructureSig>,
    last_non_delta_tool_streak: Option<(String, usize)>,
    tool_error_streaks: BTreeMap<String, usize>,
    last_step_recorded: Option<usize>,
    last_step_kind: StepActivityKind,
    distinct_since_delta: usize,
    loop_stall_steps: usize,
    homogeneous_non_delta_streak: usize,
    observed_steps: usize,
}

impl StepActivityMonitor {
    pub fn new(window_size: usize) -> Self {
        let cap = window_size.max(1);
        Self {
            window_size: cap,
            recent_calls: VecDeque::with_capacity(cap),
            last_error_sig: None,
            last_output_structure_sig: None,
            last_non_delta_tool_streak: None,
            tool_error_streaks: BTreeMap::new(),
            last_step_recorded: None,
            last_step_kind: StepActivityKind::DistinctAction,
            distinct_since_delta: 0,
            loop_stall_steps: 0,
            homogeneous_non_delta_streak: 0,
            observed_steps: 0,
        }
    }

    /// Resets delta/stall streaks when an external `M14` ledger gain arrives.
    pub fn record_external_ledger_delta(&mut self) {
        self.last_step_kind = StepActivityKind::LedgerDelta;
        self.distinct_since_delta = 0;
        self.loop_stall_steps = 0;
        self.homogeneous_non_delta_streak = 0;
        self.last_error_sig = None;
        self.last_output_structure_sig = None;
        self.last_non_delta_tool_streak = None;
    }

    /// Consecutive calls to `tool_name` without an objective ledger delta (resets on tool
    /// switch or ledger delta).
    pub fn consecutive_non_delta_for_tool(&self, tool_name: &str) -> usize {
        match &self.last_non_delta_tool_streak {
            Some((name, count)) if name == tool_name => *count,
            _ => 0,
        }
    }

    /// Consecutive error outcomes recorded for `tool_name` (resets on any non-error outcome
    /// for `tool_name`).
    pub fn consecutive_errors_for_tool(&self, tool_name: &str) -> usize {
        self.tool_error_streaks.get(tool_name).copied().unwrap_or(0)
    }

    /// Classifies a completed tool invocation and updates per-step diversity/loop counters.
    ///
    /// Multiple tool calls emitted within the same model `step` coalesce so `LedgerDelta`
    /// dominates `DistinctAction`, which in turn dominates `RepeatedOrFailing`, and counters
    /// advance at most once per model step.
    pub fn record_tool_observation(&mut self, obs: ToolStepObservation) -> StepActivityKind {
        let call_sig = (obs.tool_name.clone(), obs.canonical_args_digest.clone());
        let repeated_call = self.recent_calls.contains(&call_sig);
        let err_sig = obs
            .is_error
            .then(|| (obs.tool_name.clone(), obs.output_digest.clone()));

        let call_kind = if obs.ledger_delta {
            StepActivityKind::LedgerDelta
        } else {
            // Protocol errors (missing exit_code with is_error) or consecutive identical
            // error outputs indicate a stall; distinct-arg non-zero exit codes remain valid
            // exploratory progress (`DistinctAction`).
            let protocol_error = obs.is_error && obs.exit_code.is_none();
            let repeated_error_output = err_sig.is_some() && self.last_error_sig == err_sig;
            if repeated_call || protocol_error || repeated_error_output {
                StepActivityKind::RepeatedOrFailing
            } else {
                StepActivityKind::DistinctAction
            }
        };

        if obs.ledger_delta {
            self.last_non_delta_tool_streak = None;
        } else {
            match &mut self.last_non_delta_tool_streak {
                Some((prev_tool, count)) if prev_tool == &obs.tool_name => {
                    *count = count.saturating_add(1);
                }
                _ => {
                    self.last_non_delta_tool_streak = Some((obs.tool_name.clone(), 1));
                }
            }
        }
        if obs.is_error {
            let entry = self
                .tool_error_streaks
                .entry(obs.tool_name.clone())
                .or_insert(0);
            *entry = entry.saturating_add(1);
        } else {
            self.tool_error_streaks.remove(&obs.tool_name);
        }

        self.push_call(call_sig);
        self.last_error_sig = if call_kind == StepActivityKind::LedgerDelta {
            None
        } else {
            err_sig
        };

        let same_step = self.last_step_recorded == Some(obs.step);
        if !same_step {
            self.last_step_recorded = Some(obs.step);
            self.observed_steps = self.observed_steps.saturating_add(1);
            self.last_step_kind = call_kind;
            match call_kind {
                StepActivityKind::LedgerDelta => {
                    self.distinct_since_delta = 0;
                    self.loop_stall_steps = 0;
                    self.homogeneous_non_delta_streak = 0;
                    self.last_output_structure_sig = None;
                }
                StepActivityKind::DistinctAction => {
                    self.distinct_since_delta = self.distinct_since_delta.saturating_add(1);
                    self.loop_stall_steps = 0;
                    if self.last_output_structure_sig == Some(obs.output_structure_sig) {
                        self.homogeneous_non_delta_streak =
                            self.homogeneous_non_delta_streak.saturating_add(1);
                    } else {
                        self.last_output_structure_sig = Some(obs.output_structure_sig);
                        self.homogeneous_non_delta_streak = 1;
                    }
                }
                StepActivityKind::RepeatedOrFailing => {
                    self.loop_stall_steps = self.loop_stall_steps.saturating_add(1);
                    if self.last_output_structure_sig == Some(obs.output_structure_sig) {
                        self.homogeneous_non_delta_streak =
                            self.homogeneous_non_delta_streak.saturating_add(1);
                    } else {
                        self.last_output_structure_sig = Some(obs.output_structure_sig);
                        self.homogeneous_non_delta_streak = 1;
                    }
                }
            }
        } else {
            // Upgrade the same step's classification if a later parallel call succeeded or
            // produced a ledger delta.
            match (self.last_step_kind, call_kind) {
                (_, StepActivityKind::LedgerDelta) => {
                    self.last_step_kind = StepActivityKind::LedgerDelta;
                    self.distinct_since_delta = 0;
                    self.loop_stall_steps = 0;
                    self.homogeneous_non_delta_streak = 0;
                    self.last_output_structure_sig = None;
                }
                (StepActivityKind::RepeatedOrFailing, StepActivityKind::DistinctAction) => {
                    self.last_step_kind = StepActivityKind::DistinctAction;
                    self.loop_stall_steps = self.loop_stall_steps.saturating_sub(1);
                    self.distinct_since_delta = self.distinct_since_delta.saturating_add(1);
                }
                _ => {}
            }
        }

        self.last_step_kind
    }

    pub fn snapshot(&self) -> StepActivitySnapshot {
        StepActivitySnapshot {
            last_kind: self.last_step_kind,
            distinct_since_delta: self.distinct_since_delta,
            loop_stall_steps: self.loop_stall_steps,
            homogeneous_non_delta_streak: self.homogeneous_non_delta_streak,
            observed_steps: self.observed_steps,
        }
    }

    fn push_call(&mut self, sig: (String, String)) {
        if self.recent_calls.len() >= self.window_size {
            self.recent_calls.pop_front();
        }
        self.recent_calls.push_back(sig);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn distinct_actions_and_nonzero_exits_never_trigger_loop_stall() {
        let mut mon = StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE);
        for step in 0..15 {
            let kind = mon.record_tool_observation(ToolStepObservation::from_call_and_output(
                step,
                "exec_cmd",
                &json!({"cmd": format!("probe_variant_{step}")}),
                Some(1),
                true,
                &format!("miss for variant {step}"),
                false,
            ));
            assert_eq!(kind, StepActivityKind::DistinctAction);
        }
        let snap = mon.snapshot();
        assert_eq!(snap.distinct_since_delta, 15);
        assert_eq!(snap.loop_stall_steps, 0);
    }

    #[test]
    fn repeated_identical_invocations_accumulate_hard_loop_stall() {
        let mut mon = StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE);
        let first = mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            0,
            "exec_cmd",
            &json!({"a": 1, "b": 2}),
            Some(0),
            false,
            "ok",
            false,
        ));
        assert_eq!(first, StepActivityKind::DistinctAction);

        // Equivalent JSON with reordered keys hashes identically -> RepeatedOrFailing.
        for step in 1..=4 {
            let kind = mon.record_tool_observation(ToolStepObservation::from_call_and_output(
                step,
                "exec_cmd",
                &json!({"b": 2, "a": 1}),
                Some(0),
                false,
                "ok",
                false,
            ));
            assert_eq!(kind, StepActivityKind::RepeatedOrFailing);
        }
        assert_eq!(mon.snapshot().loop_stall_steps, 4);
    }

    #[test]
    fn ledger_delta_resets_both_distinct_and_stall_counters() {
        let mut mon = StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE);
        mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            0,
            "exec_cmd",
            &json!({"x": 1}),
            Some(0),
            false,
            "a",
            false,
        ));
        mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            1,
            "exec_cmd",
            &json!({"x": 1}),
            Some(0),
            false,
            "a",
            false,
        ));
        assert_eq!(mon.snapshot().loop_stall_steps, 1);

        let kind = mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            2,
            "exec_cmd",
            &json!({"x": 1}),
            Some(0),
            false,
            "saved",
            true,
        ));
        assert_eq!(kind, StepActivityKind::LedgerDelta);
        assert_eq!(mon.snapshot().loop_stall_steps, 0);
        assert_eq!(mon.snapshot().distinct_since_delta, 0);
    }

    #[test]
    fn per_tool_non_delta_and_error_streaks_track_and_reset_cleanly() {
        let mut mon = StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE);
        for step in 0..3 {
            mon.record_tool_observation(ToolStepObservation::from_call_and_output(
                step,
                "alpha_tool",
                &json!({"n": step}),
                Some(1),
                true,
                &format!("err-{step}"),
                false,
            ));
        }
        assert_eq!(mon.consecutive_non_delta_for_tool("alpha_tool"), 3);
        assert_eq!(mon.consecutive_errors_for_tool("alpha_tool"), 3);
        assert_eq!(mon.consecutive_non_delta_for_tool("beta_tool"), 0);

        // Switching tools resets non-delta streak for alpha_tool while keeping its error streak
        // until alpha_tool itself succeeds.
        mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            3,
            "beta_tool",
            &json!({"n": 0}),
            Some(0),
            false,
            "ok",
            false,
        ));
        assert_eq!(mon.consecutive_non_delta_for_tool("alpha_tool"), 0);
        assert_eq!(mon.consecutive_non_delta_for_tool("beta_tool"), 1);
        assert_eq!(mon.consecutive_errors_for_tool("alpha_tool"), 3);

        // Successful call on alpha_tool with ledger_delta resets both counters.
        mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            4,
            "alpha_tool",
            &json!({"n": 99}),
            Some(0),
            false,
            "ok",
            true,
        ));
        assert_eq!(mon.consecutive_errors_for_tool("alpha_tool"), 0);
        assert_eq!(mon.consecutive_non_delta_for_tool("alpha_tool"), 0);
        assert_eq!(mon.consecutive_non_delta_for_tool("beta_tool"), 0);
    }
}
