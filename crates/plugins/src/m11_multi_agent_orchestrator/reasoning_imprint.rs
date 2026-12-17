//! Per-worker post-salvage decaying recency imprint (`ReasoningImprintTracker`).
//!
//! Because `ReasoningPhaseGuardProvider` appends its `[REASONING BUDGET GUARD]` nudge only to the
//! transient salvage retry request, `HarnessEngine`'s persistent conversation history has zero
//! memory that a salvage occurred. This tracker binds a per-worker [`ReasoningSalvageHook`] around
//! each model call via `scope_reasoning_salvage_hook` and, whenever a salvage fires, emits a
//! short decaying prohibition line into the dynamic `turn_messages` tail for the next
//! `DEFAULT_IMPRINT_DECAY_TURNS` turns (`PrefixStabilityGuard` epoch 0, zero history bloat).

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use qioqio_core::{ChatMessage, SessionId, ToolOutput};
use qioqio_llm::{
    ReasoningGuardTier, ReasoningSalvageHook, SalvageTrigger, effective_reasoning_prohibitions,
};
use serde_json::Value;

use crate::m02_progressive_skills::{
    CompactionObserver, CompiledImprintRule, ImprintCoordinatorConfig, ImprintToolOutcome,
    RecencyImprintCoordinator, StaticSkillCommandGuardPlugin, extract_user_context_text,
    strip_harness_injected_blocks,
};
use crate::m14_frontier_ledger::artifacts::ArtifactRecord;
use crate::m14_frontier_ledger::curation::{LedgerCurationRecord, format_curation_summary};
use crate::m14_frontier_ledger::governance::AssetLeaseRecord;
use crate::m14_frontier_ledger::ledger::{EvidenceRecord, ProtocolInvariant};
use crate::m14_frontier_ledger::matrix::{FrontierCell, FrontierCellState};
use crate::m14_frontier_ledger::provenance::PriorInvocationRecord;

use super::frontier_pump_gear::{SliceBudgetSnapshot, SlotGear};
use super::reasoning_pacing::{
    CampaignPacingBoard, ReasoningPacingConfig, ReasoningPacingTracker,
};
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

/// Thread-safe per-worker tracker translating [`ReasoningSalvageHook`] notifications (and, when
/// opted in via [`Self::with_pacing`], full [`qioqio_llm::ReasoningObservation`] telemetry) into
/// concise dynamic tail directives for `ProbeRuntimeGuardPlugin::before_model`.
#[derive(Debug)]
pub struct ReasoningImprintTracker {
    hook: Arc<ReasoningSalvageHook>,
    prohibitions: Vec<String>,
    decay_turns: usize,
    state: Mutex<ImprintState>,
    pacing: Option<ReasoningPacingTracker>,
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
            pacing: None,
        }
    }

    pub fn hook(&self) -> Arc<ReasoningSalvageHook> {
        Arc::clone(&self.hook)
    }

    pub fn with_prohibitions(mut self, prohibitions: Vec<String>) -> Self {
        if let Some(ref pacing) = self.pacing {
            pacing.set_prohibitions(prohibitions.clone());
        }
        self.prohibitions = prohibitions;
        self
    }

    /// Opts this worker into dual-watermark reasoning pacing (L0–L3, Cold anchor, campaign EMA).
    ///
    /// Per D9, when `config.enabled == false` (the default), pacing remains detached so legacy
    /// salvage-only behavior is preserved identically.
    pub fn with_pacing(
        mut self,
        config: ReasoningPacingConfig,
        model: impl Into<String>,
        tier: ReasoningGuardTier,
        board: Option<Arc<CampaignPacingBoard>>,
    ) -> Self {
        if config.enabled {
            self.pacing = Some(ReasoningPacingTracker::with_hook(
                Arc::clone(&self.hook),
                config,
                model,
                tier,
                self.prohibitions.clone(),
                board,
            ));
        } else {
            self.pacing = None;
        }
        self
    }

    /// Updates the worker's active [`ReasoningGuardTier`] (e.g. `Probe` -> `Focus` gear shift).
    pub fn set_tier(&self, tier: ReasoningGuardTier) {
        if let Some(ref pacing) = self.pacing {
            pacing.set_tier(tier);
        }
    }

    /// Returns `true` when dual-watermark reasoning pacing is active on this tracker.
    pub fn pacing_enabled(&self) -> bool {
        self.pacing
            .as_ref()
            .is_some_and(ReasoningPacingTracker::is_enabled)
    }

    /// Returns `Some((last_volume, soft_budget))` for `L0` turns when pacing is enabled so
    /// [`format_slice_budget_clock_with_think`] can append `· think_last=X/budget=Y`.
    pub fn last_think_telemetry(&self) -> Option<(usize, usize)> {
        self.pacing
            .as_ref()
            .and_then(ReasoningPacingTracker::last_think_telemetry)
    }

    /// Consumes any new salvage trigger (or [`qioqio_llm::ReasoningObservation`] when pacing is
    /// enabled) recorded on [`Self::hook`] and returns the dynamic tail directive for the upcoming
    /// turn.
    ///
    /// Returns `None` during `[FINAL WRAP-UP STEP]` (which forbids tool calls) or when no active
    /// pacing/imprint window remains.
    pub fn next_turn_directive(&self, is_wrapup: bool) -> Option<String> {
        if let Some(ref pacing) = self.pacing {
            return pacing.next_turn_directive_auto_step(is_wrapup, false);
        }
        self.next_legacy_salvage_directive(is_wrapup)
    }

    /// Full step- and escalation-aware directive query used by dual-watermark pacing callers.
    /// Falls back to legacy post-salvage imprint behavior when pacing is disabled (D9).
    pub fn next_turn_directive_for_step(
        &self,
        step: usize,
        is_wrapup: bool,
        escalated_active: bool,
    ) -> Option<String> {
        if let Some(ref pacing) = self.pacing {
            return pacing.next_turn_directive(step, is_wrapup, escalated_active);
        }
        self.next_legacy_salvage_directive(is_wrapup)
    }

    fn next_legacy_salvage_directive(&self, is_wrapup: bool) -> Option<String> {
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
    context_seeded: bool,
}

#[derive(Default)]
enum ProbeImprintBackend {
    #[default]
    None,
    Shared(Arc<StaticSkillCommandGuardPlugin>),
    Local(Box<Mutex<LocalProbeImprints>>),
}

/// Bridges cold-worker runtime signals (`WorkerColdStart`, `GearFocusEnter`, `StallWarning`,
/// `PostCompaction`, `ledger_delta`, context/history seeds, and tool outcomes) into either a
/// shared [`StaticSkillCommandGuardPlugin`] or a standalone local [`RecencyImprintCoordinator`]
/// so `ProbeRuntimeGuardPlugin` renders ONE coalesced ephemeral tail.
#[derive(Default)]
pub(crate) struct ProbeImprintBridge {
    backend: ProbeImprintBackend,
    focus_announced: AtomicBool,
    initial_context: Mutex<Option<String>>,
    initial_history: Mutex<Option<String>>,
}

impl ProbeImprintBridge {
    pub(crate) fn set_shared(&mut self, guard: Arc<StaticSkillCommandGuardPlugin>) {
        self.backend = ProbeImprintBackend::Shared(guard);
    }

    pub(crate) fn set_local(&mut self, rules: Vec<CompiledImprintRule>) {
        self.backend = if rules.is_empty() {
            ProbeImprintBackend::None
        } else {
            ProbeImprintBackend::Local(Box::new(Mutex::new(LocalProbeImprints {
                coordinator: RecencyImprintCoordinator::new(
                    rules,
                    ImprintCoordinatorConfig::default(),
                ),
                compaction: CompactionObserver::default(),
                cold_start_fired: false,
                context_seeded: false,
            })))
        };
    }

    pub(crate) fn set_initial_context(&self, context: String) {
        *self
            .initial_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(context);
    }

    pub(crate) fn set_initial_history(&self, history: String) {
        *self
            .initial_history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(history);
    }

    fn apply_initial_seeds(&self, session_id: &SessionId) {
        if matches!(self.backend, ProbeImprintBackend::None) {
            return;
        }
        let hist = self
            .initial_history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let ctx = self
            .initial_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if hist.is_none() && ctx.is_none() {
            return;
        }
        match &self.backend {
            ProbeImprintBackend::None => {}
            ProbeImprintBackend::Shared(guard) => {
                if let Some(h) = hist.as_deref() {
                    guard.observe_history(session_id, h);
                }
                if let Some(c) = ctx.as_deref() {
                    guard.observe_context(session_id, c);
                }
            }
            ProbeImprintBackend::Local(mtx) => {
                let mut local = mtx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(h) = hist.as_deref() {
                    local.coordinator.observe_history(h);
                }
                if let Some(c) = ctx.as_deref() {
                    local.context_seeded = true;
                    local.coordinator.observe_context(c);
                }
            }
        }
    }

    pub(crate) fn on_before_agent(&self, session_id: &SessionId) {
        if let ProbeImprintBackend::Shared(guard) = &self.backend {
            guard.register_delegated_session(session_id);
        }
        self.apply_initial_seeds(session_id);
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
        zero_variance_streak: usize,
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
                if zero_variance_streak > 0 {
                    guard.on_zero_variance_streak(session_id, zero_variance_streak);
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
                if zero_variance_streak > 0 {
                    local.coordinator.on_zero_variance_streak(zero_variance_streak);
                }
            }
        }
    }

    pub(crate) fn on_session_resume(&self, session_id: &SessionId) {
        match &self.backend {
            ProbeImprintBackend::None => {}
            ProbeImprintBackend::Shared(guard) => {
                guard.register_delegated_session(session_id);
                guard.on_session_resume(session_id);
            }
            ProbeImprintBackend::Local(mtx) => {
                let mut local = mtx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                local.coordinator.on_session_resume();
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
        zero_variance_streak: usize,
        messages: &[ChatMessage],
        is_wrapup: bool,
        visible_tools: Option<&BTreeSet<String>>,
    ) -> Vec<String> {
        self.apply_initial_seeds(session_id);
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
                if zero_variance_streak > 0 {
                    guard.on_zero_variance_streak(session_id, zero_variance_streak);
                }
                guard.render_delegated_turn(session_id, step, messages, is_wrapup, visible_tools)
            }
            ProbeImprintBackend::Local(mtx) => {
                let mut local = mtx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if local.compaction.observe(messages) {
                    local.coordinator.on_post_compaction();
                }
                if !local.cold_start_fired {
                    if !local.context_seeded {
                        let user_ctx = extract_user_context_text(messages);
                        local.coordinator.observe_context(&user_ctx);
                        local.context_seeded = true;
                    }
                    local.cold_start_fired = true;
                    local.coordinator.on_worker_cold_start();
                }
                if entered_focus {
                    local.coordinator.on_gear_focus_enter();
                }
                if loop_stall_steps > 0 {
                    local.coordinator.on_stall_warning(loop_stall_steps);
                }
                if zero_variance_streak > 0 {
                    local.coordinator.on_zero_variance_streak(zero_variance_streak);
                }
                local.coordinator.render_for_turn(is_wrapup, visible_tools)
            }
        }
    }
}

const MAX_INVOCATION_PAYLOAD_READ_BYTES: u64 = 8_192;

/// Structured M14 slice inputs projected into `(context, history)` seeds for cold-worker imprints.
/// Strictly excludes `SKILL.md` prose, `static_system_prefix`, and slice instructions boilerplate.
pub(crate) struct SliceImprintSeedInput<'a> {
    pub mission_context: Option<&'a str>,
    pub cell: &'a FrontierCell,
    pub bundled_cells: &'a [FrontierCell],
    pub invariants: &'a [ProtocolInvariant],
    pub active_assets: &'a [AssetLeaseRecord],
    pub artifacts: &'a [ArtifactRecord],
    pub evidence: &'a [EvidenceRecord],
    pub fallback_core_facts: &'a [String],
    pub curations: &'a [LedgerCurationRecord],
    pub prior_invocations: &'a [PriorInvocationRecord],
    pub artifacts_dir: Option<&'a Path>,
}

/// Builds `(context_text, history_text)` for a cold Frontier worker before `on_worker_cold_start`:
/// - `context_text`: mission prompt + surface/tags + invariants + assets + artifacts + evidence + curations.
/// - `history_text`: ONLY executed `prior_invocations` (tool name, output excerpt, and bounded archived payload).
pub(crate) fn build_slice_imprint_seeds(input: SliceImprintSeedInput<'_>) -> (String, String) {
    let mut ctx_parts = Vec::new();
    if let Some(mc) = input
        .mission_context
        .map(strip_harness_injected_blocks)
        .filter(|s| !s.is_empty())
    {
        ctx_parts.push(mc);
    }
    for c in std::iter::once(input.cell).chain(input.bundled_cells.iter()) {
        ctx_parts.push(format!("{} {}", c.surface_key, c.dimension));
        for tag in &c.intent_tags {
            ctx_parts.push(tag.as_str().to_owned());
        }
        for anchor in &c.sub_anchors {
            ctx_parts.push(anchor.as_str().to_owned());
        }
        let reason = match &c.state {
            FrontierCellState::ReopenCandidate { reason, .. } => Some(reason.as_str()),
            _ => c.reopen_reason.as_deref(),
        };
        if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
            ctx_parts.push(r.to_owned());
        }
    }
    for inv in input.invariants {
        ctx_parts.push(format!("{}: {}", inv.key, inv.rule));
    }
    for asset in input.active_assets {
        ctx_parts.push(format!(
            "{} {} {} {} {}",
            asset.kind,
            asset.id,
            asset.handle,
            asset.target.as_deref().unwrap_or_default(),
            asset.local_listen_addr.as_deref().unwrap_or_default()
        ));
    }
    for art in input.artifacts {
        ctx_parts.push(format!(
            "{} {} {} {} {} {}",
            art.kind.as_str(),
            art.artifact_id,
            art.rel_path,
            art.target_host.as_deref().unwrap_or_default(),
            art.source_name.as_deref().unwrap_or_default(),
            art.origin_path.as_deref().unwrap_or_default()
        ));
    }
    for ev in input.evidence {
        let val = serde_json::to_string(&ev.value).unwrap_or_default();
        let clipped: String = val.chars().take(1_024).collect();
        ctx_parts.push(format!(
            "{} {} {} {}",
            ev.key,
            ev.target_surface.as_deref().unwrap_or_default(),
            ev.spill_path.as_deref().unwrap_or_default(),
            clipped
        ));
    }
    for fact in input.fallback_core_facts {
        ctx_parts.push(fact.clone());
    }
    for cur in input.curations {
        ctx_parts.push(format_curation_summary(cur));
    }

    let mut hist_parts = Vec::new();
    for inv in input.prior_invocations {
        hist_parts.push(format!(
            "{} {}",
            inv.tool_name, inv.output_head_slice.head_excerpt
        ));
        if let Some(dir) = input.artifacts_dir {
            let payload_path = dir.join(&inv.payload_artifact_path);
            if let Ok(file) = std::fs::File::open(payload_path) {
                let mut buf = Vec::new();
                if file
                    .take(MAX_INVOCATION_PAYLOAD_READ_BYTES)
                    .read_to_end(&mut buf)
                    .is_ok()
                    && !buf.is_empty()
                {
                    hist_parts.push(String::from_utf8_lossy(&buf).into_owned());
                }
            }
        }
    }

    (ctx_parts.join("\n"), hist_parts.join("\n"))
}

/// Renders the compact `[Slice Budget: ...]` telemetry line appended to cold-worker turns.
pub fn format_slice_budget_clock(snap: SliceBudgetSnapshot) -> String {
    format_slice_budget_clock_with_think(snap, None)
}

/// Renders the compact `[Slice Budget: ...]` telemetry line, optionally appending
/// `· think_last=X/budget=Y` on `L0` turns when dual-watermark reasoning pacing is enabled (§3.2).
pub fn format_slice_budget_clock_with_think(
    snap: SliceBudgetSnapshot,
    think_telemetry: Option<(usize, usize)>,
) -> String {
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
    if let Some((last_think, budget)) = think_telemetry
        && budget > 0
    {
        clock_line.push_str(&format!(" · think_last={last_think}/budget={budget}"));
    }
    clock_line.push(']');
    clock_line
}

/// Applies shared `OrchestratorRuntimeOptions` (effort policy, reasoning prohibitions,
/// dual-watermark pacing + campaign EMA board, static skill guard, and liveness tracker) onto
/// a cold worker's [`super::frontier_pump_slice::ProbeRuntimeGuardPlugin`].
pub fn apply_probe_runtime_options(
    mut guard: super::frontier_pump_slice::ProbeRuntimeGuardPlugin,
    opts: &super::types::OrchestratorRuntimeOptions,
    profiles: super::frontier_pump_gear::FrontierInferenceProfiles,
    effort_override: Option<qioqio_core::ReasoningEffort>,
    model: &str,
    initial_gear: SlotGear,
) -> super::frontier_pump_slice::ProbeRuntimeGuardPlugin {
    guard = guard
        .with_effort_policy(opts.effort_policy.clone(), profiles, effort_override)
        .with_reasoning_prohibitions(opts.reasoning_prohibitions.clone());
    if opts.reasoning_pacing.enabled {
        let initial_tier = match initial_gear {
            SlotGear::Focus => ReasoningGuardTier::Focus,
            SlotGear::Probe => ReasoningGuardTier::Probe,
        };
        guard = guard.with_reasoning_pacing(
            opts.reasoning_pacing.clone(),
            model,
            initial_tier,
            opts.pacing_board.clone(),
        );
    }
    if let Some(sg) = &opts.static_skill_guard {
        guard = guard.with_static_skill_guard(Arc::clone(sg));
    }
    if let Some(tracker) = &opts.liveness_tracker {
        guard = guard.with_liveness_tracker(Arc::clone(tracker));
    }
    guard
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
