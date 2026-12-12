//! Per-worker post-salvage decaying recency imprint (`ReasoningImprintTracker`).
//!
//! Because `ReasoningPhaseGuardProvider` appends its `[REASONING BUDGET GUARD]` nudge only to the
//! transient salvage retry request, `HarnessEngine`'s persistent conversation history has zero
//! memory that a salvage occurred. This tracker binds a per-worker [`ReasoningSalvageHook`] around
//! each model call via `scope_reasoning_salvage_hook` and, whenever a salvage fires, emits a
//! short decaying prohibition line into the dynamic `turn_messages` tail for the next
//! `DEFAULT_IMPRINT_DECAY_TURNS` turns (`PrefixStabilityGuard` epoch 0, zero history bloat).

use std::sync::{Arc, Mutex};

use qioqio_llm::{
    ReasoningSalvageHook, SalvageTrigger, effective_reasoning_prohibitions,
};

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
