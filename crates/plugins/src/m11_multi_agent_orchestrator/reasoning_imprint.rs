//! Per-worker post-salvage decaying recency imprint (`ReasoningImprintTracker`).
//!
//! Because `ReasoningPhaseGuardProvider` appends its `[REASONING BUDGET GUARD]` nudge only to the
//! transient salvage retry request, `HarnessEngine`'s persistent conversation history has zero
//! memory that a salvage occurred. This tracker binds a per-worker [`ReasoningSalvageHook`] around
//! each model call via `scope_reasoning_salvage_hook` and, whenever a salvage fires, emits a
//! short decaying prohibition line into the dynamic `turn_messages` tail for the next
//! `DEFAULT_IMPRINT_DECAY_TURNS` turns (`PrefixStabilityGuard` epoch 0, zero history bloat).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use qioqio_core::{ChatMessage, SessionId, ToolOutput};
use qioqio_llm::{
    ReasoningSalvageHook, SalvageTrigger, effective_reasoning_prohibitions,
};
use serde_json::Value;

use crate::m02_progressive_skills::{
    CompactionObserver, CompiledImprintRule, ImprintCoordinatorConfig, ImprintToolOutcome,
    RecencyImprintCoordinator, StaticSkillCommandGuardPlugin,
};

use super::frontier_pump_gear::{SliceBudgetSnapshot, SlotGear};
use super::step_activity::QueueCompetitionMode;

/// Number of subsequent turns after a `ReasoningPhaseGuard` salvage that carry the dynamic
/// recency prohibition before automatically decaying away.
pub const DEFAULT_IMPRINT_DECAY_TURNS: usize = 3;

#[derive(Debug, Default)]
struct ImprintState {
    observed_salvages: u64,
    remaining_turns: usize,
    last_trigger: Option<SalvageTrigger>,
}

/// Thread-safe per-worker tracker translating [`ReasoningSalvageHook`] notifications into concise
/// dynamic tail directives for `ProbeRuntimeGuardPlugin::before_model`.
#[derive(Debug)]
pub struct ReasoningImprintTracker {
    hook: Arc<ReasoningSalvageHook>,
    prohibitions: Vec<String>,
    decay_turns: usize,
    state: Mutex<ImprintState>,
}

impl Default for ReasoningImprintTracker {
    fn default() -> Self {
        Self::new(Vec::new(), DEFAULT_IMPRINT_DECAY_TURNS)
    }
}

impl ReasoningImprintTracker {
    pub fn new(prohibitions: Vec<String>, decay_turns: usize) -> Self {
        Self {
            hook: Arc::new(ReasoningSalvageHook::default()),
            prohibitions,
            decay_turns,
            state: Mutex::new(ImprintState::default()),
        }
    }

    pub fn hook(&self) -> Arc<ReasoningSalvageHook> {
        Arc::clone(&self.hook)
    }

    pub fn with_prohibitions(mut self, prohibitions: Vec<String>) -> Self {
        self.prohibitions = prohibitions;
        self
    }

    /// Consumes any new salvage trigger recorded on [`Self::hook`] and returns the dynamic tail
    /// prohibition line for the upcoming turn, decrementing the decay counter.
    ///
    /// Returns `None` during `[FINAL WRAP-UP STEP]` (which forbids tool calls) or when no active
    /// post-salvage window remains.
    pub fn next_turn_directive(&self, is_wrapup: bool) -> Option<String> {
        let (current_count, latest_trigger) = self.hook.snapshot();
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current_count > st.observed_salvages {
            st.observed_salvages = current_count;
            st.last_trigger = latest_trigger;
            st.remaining_turns = self.decay_turns;
        }
        if is_wrapup || st.remaining_turns == 0 {
            return None;
        }
        let turns_left = st.remaining_turns;
        st.remaining_turns = st.remaining_turns.saturating_sub(1);
        let trigger_label = st
            .last_trigger
            .map_or("reasoning_guard", SalvageTrigger::as_str);
        let body = effective_reasoning_prohibitions(&self.prohibitions).join(" ");
        if st.observed_salvages >= 2 {
            Some(format!(
                "[STRICT EXECUTION DISCIPLINE (#{} · {} turns left): repeated runaway internal reasoning ({trigger_label}). Keep thought <= 3 concise lines and emit a concrete tool/script call immediately. {body}]",
                st.observed_salvages, turns_left
            ))
        } else {
            Some(format!(
                "[Execution Discipline ({turns_left} turns left): prior step was cut short ({trigger_label}). {body}]"
            ))
        }
    }
}

#[derive(Debug)]
struct LocalProbeImprints {
    coordinator: RecencyImprintCoordinator,
    compaction: CompactionObserver,
    cold_start_fired: bool,
}

#[derive(Default)]
enum ProbeImprintBackend {
    #[default]
    None,
    Shared(Arc<StaticSkillCommandGuardPlugin>),
    Local(Mutex<LocalProbeImprints>),
}

/// Bridges cold-worker runtime signals (`WorkerColdStart`, `GearFocusEnter`, `StallWarning`,
/// `PostCompaction`, `ledger_delta`, and tool outcomes) into either a shared
/// [`StaticSkillCommandGuardPlugin`] or a standalone local [`RecencyImprintCoordinator`] so
/// `ProbeRuntimeGuardPlugin` renders ONE coalesced ephemeral tail.
#[derive(Default)]
pub(crate) struct ProbeImprintBridge {
    backend: ProbeImprintBackend,
    focus_announced: AtomicBool,
}

impl ProbeImprintBridge {
    pub(crate) fn from_shared(guard: Arc<StaticSkillCommandGuardPlugin>) -> Self {
        Self {
            backend: ProbeImprintBackend::Shared(guard),
            focus_announced: AtomicBool::new(false),
        }
    }

    pub(crate) fn from_local(rules: Vec<CompiledImprintRule>) -> Self {
        if rules.is_empty() {
            return Self::default();
        }
        Self {
            backend: ProbeImprintBackend::Local(Mutex::new(LocalProbeImprints {
                coordinator: RecencyImprintCoordinator::new(
                    rules,
                    ImprintCoordinatorConfig::default(),
                ),
                compaction: CompactionObserver::default(),
                cold_start_fired: false,
            })),
            focus_announced: AtomicBool::new(false),
        }
    }

    pub(crate) fn on_before_agent(&self, session_id: &SessionId) {
        if let ProbeImprintBackend::Shared(guard) = &self.backend {
            guard.register_delegated_session(session_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_tool_completed(
        &self,
        session_id: &SessionId,
        call_id: &str,
        tool_name: &str,
        args: &Value,
        out: &ToolOutput,
        ledger_delta: bool,
        loop_stall_steps: usize,
    ) {
        match &self.backend {
            ProbeImprintBackend::None => {}
            ProbeImprintBackend::Shared(guard) => {
                if ledger_delta {
                    guard.mark_ledger_delta(session_id, call_id);
                }
                if loop_stall_steps > 0 {
                    guard.on_stall_warning(session_id, loop_stall_steps);
                }
            }
            ProbeImprintBackend::Local(mtx) => {
                let mut local = mtx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                local.coordinator.on_tool_executed(ImprintToolOutcome {
                    tool_name,
                    arguments: args,
                    output_content: &out.content,
                    output_metadata: &out.metadata,
                    offloaded_path: out.offloaded_path.as_deref(),
                    is_error: out.is_error,
                    ledger_delta,
                });
                if loop_stall_steps > 0 {
                    local.coordinator.on_stall_warning(loop_stall_steps);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_before_model(
        &self,
        session_id: &SessionId,
        step: usize,
        gear: Option<SlotGear>,
        loop_stall_steps: usize,
        messages: &[ChatMessage],
        is_wrapup: bool,
        visible_tools: Option<&BTreeSet<String>>,
    ) -> Vec<String> {
        let entered_focus =
            gear == Some(SlotGear::Focus) && !self.focus_announced.swap(true, Ordering::SeqCst);
        match &self.backend {
            ProbeImprintBackend::None => Vec::new(),
            ProbeImprintBackend::Shared(guard) => {
                guard.register_delegated_session(session_id);
                if entered_focus {
                    guard.on_gear_focus_enter(session_id);
                }
                if loop_stall_steps > 0 {
                    guard.on_stall_warning(session_id, loop_stall_steps);
                }
                guard.render_delegated_turn(session_id, step, messages, is_wrapup, visible_tools)
            }
            ProbeImprintBackend::Local(mtx) => {
                let mut local = mtx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if local.compaction.observe(messages) {
                    local.coordinator.on_post_compaction();
                }
                if !local.cold_start_fired {
                    local.cold_start_fired = true;
                    local.coordinator.on_worker_cold_start();
                }
                if entered_focus {
                    local.coordinator.on_gear_focus_enter();
                }
                if loop_stall_steps > 0 {
                    local.coordinator.on_stall_warning(loop_stall_steps);
                }
                local.coordinator.render_for_turn(is_wrapup, visible_tools)
            }
        }
    }
}

/// Renders the compact `[Slice Budget: ...]` telemetry line appended to cold-worker turns.
pub(crate) fn format_slice_budget_clock(snap: SliceBudgetSnapshot) -> String {
    let step_budget_label = if snap.step_budget == 0 {
        "unlimited".to_owned()
    } else {
        snap.step_budget.to_string()
    };
    let rem_secs = snap.target_wall_secs.saturating_sub(snap.elapsed_secs);
    let mut clock_line = format!(
        "[Slice Budget: gear={} · step {}/{} · elapsed {}s/{}s · remaining {}s · mode={}",
        snap.gear.as_str(),
        snap.step,
        step_budget_label,
        snap.elapsed_secs,
        snap.target_wall_secs,
        rem_secs,
        snap.competition_mode.as_str()
    );
    if let Some(loop_lim) = snap.hard_loop_stall_limit
        && snap.loop_stall_steps > 0
    {
        clock_line.push_str(&format!(
            " · loop_stall {}/{}",
            snap.loop_stall_steps, loop_lim
        ));
    }
    if snap.gear == SlotGear::Focus
        && snap.competition_mode == QueueCompetitionMode::Competitive
        && let Some(yield_lim) = snap.competitive_yield_limit
        && snap.distinct_since_delta > 0
    {
        clock_line.push_str(&format!(
            " · no_delta {}/{}",
            snap.distinct_since_delta, yield_lim
        ));
    }
    if snap.gear == SlotGear::Focus
        && let Some(stag_lim) = snap.stagnation_limit
        && stag_lim > 0
    {
        clock_line.push_str(&format!(" · stagnant {}/{}", snap.stagnant_steps, stag_lim));
    }
    clock_line.push(']');
    clock_line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imprint_activates_on_salvage_escalates_on_repeat_and_decays_to_none() {
        let tracker = ReasoningImprintTracker::new(
            vec!["PROHIBITED: Offload calculations to scripts.".to_owned()],
            3,
        );
        assert!(tracker.next_turn_directive(false).is_none());

        tracker.hook().record(SalvageTrigger::RepetitiveSimulation);
        let t1 = tracker.next_turn_directive(false).expect("turn 1 imprint");
        assert!(t1.contains("[Execution Discipline (3 turns left)"));
        assert!(t1.contains("reasoning_repetitive_simulation"));
        assert!(t1.contains("PROHIBITED: Offload calculations to scripts."));

        // Wrap-up turn suppresses tool-call discipline without losing remaining turns.
        assert!(tracker.next_turn_directive(true).is_none());

        let t2 = tracker.next_turn_directive(false).expect("turn 2 imprint");
        assert!(t2.contains("(2 turns left)"));
        let t3 = tracker.next_turn_directive(false).expect("turn 3 imprint");
        assert!(t3.contains("(1 turns left)"));
        assert!(
            tracker.next_turn_directive(false).is_none(),
            "imprint must decay cleanly after K turns"
        );

        // Repeat salvage escalates phrasing and refreshes the 3-turn window.
        tracker.hook().record(SalvageTrigger::CharsExceeded);
        let esc = tracker.next_turn_directive(false).expect("escalated imprint");
        assert!(esc.contains("[STRICT EXECUTION DISCIPLINE (#2"));
        assert!(esc.contains("reasoning_chars_exceeded"));
    }
}
