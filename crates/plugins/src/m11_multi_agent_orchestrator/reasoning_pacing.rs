//! Dual-watermark reasoning pacing state machine (L0–L3, Cold) and campaign-level EMA board (PR-3).
//!
//! Design guarantees:
//! - **D9 Default Compatibility**: [`ReasoningPacingConfig::default()`] keeps soft-watermark
//!   pacing, cold-start anchoring, and campaign EMA inheritance disabled (`enabled: false`).
//! - **§2.1 Volume Unit**: Supports measuring reasoning volume in Unicode scalar chars (default)
//!   or estimated tokens (`est_tokens`).
//! - **§2.2 Gateway-Degradation Immunity**: Observations whose `tps` falls below
//!   `baseline_tps_floor_ratio * baseline_tps` (default `0.5`) are treated as upstream gateway
//!   congestion and skipped from EMA updates; L1 copy reports only volume vs budget (never secs).
//! - **§2.4 Interaction Matrix**:
//!   - WrapUp turns suppress Cold/L1/L2/L3 without consuming remaining TTL turns.
//!   - Synthesizer turns never attach pacing or pollute the campaign EMA board.
//!   - `step == 0` Cold anchor + inherited L1/L2 coalesce into ONE single tail block (Cold first).
//!   - Temporary effort escalation (`escalated_active == true`) coexists with L1 pacing.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use qioqio_llm::{
    ReasoningCallHook, ReasoningEndedBy, ReasoningGuardTier, ReasoningObservation, SalvageTrigger,
};
use serde::{Deserialize, Serialize};

use super::pacing_copy::{
    coalesce_cold_and_l1, format_cold_anchor, format_l1_soft_pacing_with_unit, format_l2_salvage,
    format_l3_strict,
};

/// Default Probe-tier soft watermark in Unicode scalar characters (§1 / §3.2).
pub const DEFAULT_PROBE_SOFT_CHARS: usize = 3_500;
/// Default Probe-tier soft watermark in elapsed seconds (§1 / §3.2).
pub const DEFAULT_PROBE_SOFT_SECS: u64 = 20;
/// Default Focus-tier soft watermark in Unicode scalar characters (§1 / §3.2).
pub const DEFAULT_FOCUS_SOFT_CHARS: usize = 5_000;
/// Default Focus-tier soft watermark in elapsed seconds (§1 / §3.2).
pub const DEFAULT_FOCUS_SOFT_SECS: u64 = 30;
/// Default EMA smoothing factor (`alpha = 0.3`, §1 / §3.2).
pub const DEFAULT_EMA_ALPHA: f64 = 0.3;
/// Default L1 soft-pacing imprint lifetime in turns (§1 / §3.2).
pub const DEFAULT_SOFT_IMPRINT_TTL_TURNS: u32 = 2;
/// Default L2/L3 post-salvage imprint lifetime in turns (§3.2).
pub const DEFAULT_SALVAGE_IMPRINT_TTL_TURNS: u32 = 3;
/// Default hysteresis clear watermark percentage (`< 60%` of soft watermark, §1).
pub const DEFAULT_HYSTERESIS_CLEAR_PCT: u32 = 60;
/// Default consecutive low turns required to clear L1 early (§1).
pub const DEFAULT_HYSTERESIS_CLEAR_TURNS: u32 = 2;
/// Default TPS floor ratio below baseline treated as gateway degradation (§2.2).
pub const DEFAULT_BASELINE_TPS_FLOOR_RATIO: f64 = 0.5;

/// Volume metric used to evaluate dual-watermark soft-pacing thresholds (D10 / §2.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkUnit {
    /// Measure reasoning volume in Unicode scalar characters (default).
    #[default]
    Chars,
    /// Measure reasoning volume in estimated tokens (`ascii_chars / 4 + non_ascii_chars`).
    EstTokens,
}

impl WatermarkUnit {
    pub fn measure(self, obs: &ReasoningObservation) -> usize {
        match self {
            Self::Chars => obs.chars,
            Self::EstTokens => obs.est_tokens,
        }
    }

    pub fn unit_label(self) -> &'static str {
        match self {
            Self::Chars => "chars",
            Self::EstTokens => "est_tokens",
        }
    }
}

/// Configuration for dual-watermark reasoning pacing, cold-start anchoring, and campaign EMA.
///
/// Per D9, [`Self::default()`] leaves `enabled: false` and `cold_start_anchor: false` so existing
/// callers and models retain legacy behavior unless explicitly opted in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReasoningPacingConfig {
    pub enabled: bool,
    pub cold_start_anchor: bool,
    pub probe_soft_chars: usize,
    pub probe_soft_secs: u64,
    pub focus_soft_chars: usize,
    pub focus_soft_secs: u64,
    pub watermark_unit: WatermarkUnit,
    pub ema_alpha: f64,
    pub soft_imprint_ttl_turns: u32,
    pub hysteresis_clear_pct: u32,
    pub hysteresis_clear_turns: u32,
    pub baseline_tps_floor_ratio: f64,
}

impl Default for ReasoningPacingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cold_start_anchor: false,
            probe_soft_chars: DEFAULT_PROBE_SOFT_CHARS,
            probe_soft_secs: DEFAULT_PROBE_SOFT_SECS,
            focus_soft_chars: DEFAULT_FOCUS_SOFT_CHARS,
            focus_soft_secs: DEFAULT_FOCUS_SOFT_SECS,
            watermark_unit: WatermarkUnit::Chars,
            ema_alpha: DEFAULT_EMA_ALPHA,
            soft_imprint_ttl_turns: DEFAULT_SOFT_IMPRINT_TTL_TURNS,
            hysteresis_clear_pct: DEFAULT_HYSTERESIS_CLEAR_PCT,
            hysteresis_clear_turns: DEFAULT_HYSTERESIS_CLEAR_TURNS,
            baseline_tps_floor_ratio: DEFAULT_BASELINE_TPS_FLOOR_RATIO,
        }
    }
}

impl ReasoningPacingConfig {
    /// Returns a configuration with soft pacing and cold-start anchor enabled at default thresholds.
    pub fn enabled_defaults() -> Self {
        Self {
            enabled: true,
            cold_start_anchor: true,
            ..Self::default()
        }
    }

    /// Returns `(soft_volume_limit, soft_secs_limit)` for active worker tiers (`Probe` / `Focus`),
    /// or `None` for non-paced tiers (`WrapUp` / `Synthesizer`).
    pub fn soft_limits_for(&self, tier: ReasoningGuardTier) -> Option<(usize, u64)> {
        match tier {
            ReasoningGuardTier::Probe => Some((self.probe_soft_chars, self.probe_soft_secs)),
            ReasoningGuardTier::Focus => Some((self.focus_soft_chars, self.focus_soft_secs)),
            ReasoningGuardTier::WrapUp | ReasoningGuardTier::Synthesizer => None,
        }
    }

    /// Returns the soft volume threshold for `tier`, or `0` if `tier` is not paced.
    pub fn soft_volume_limit(&self, tier: ReasoningGuardTier) -> usize {
        self.soft_limits_for(tier).map_or(0, |(vol, _)| vol)
    }

    /// Returns `ema_alpha` clamped to `(0.0, 1.0]`, falling back to [`DEFAULT_EMA_ALPHA`].
    pub fn clamped_ema_alpha(&self) -> f64 {
        if self.ema_alpha.is_finite() && self.ema_alpha > 0.0 {
            self.ema_alpha.min(1.0)
        } else {
            DEFAULT_EMA_ALPHA
        }
    }

    /// Returns `baseline_tps_floor_ratio` clamped to `[0.0, 1.0]`.
    pub fn clamped_tps_floor_ratio(&self) -> f64 {
        if self.baseline_tps_floor_ratio.is_finite() && self.baseline_tps_floor_ratio >= 0.0 {
            self.baseline_tps_floor_ratio.min(1.0)
        } else {
            DEFAULT_BASELINE_TPS_FLOOR_RATIO
        }
    }

    /// Returns `true` when `volume` is strictly below `hysteresis_clear_pct`% of `tier`'s soft
    /// watermark (using exact integer multiplication to avoid rounding ambiguity).
    pub fn is_below_hysteresis_clear(&self, tier: ReasoningGuardTier, volume: usize) -> bool {
        let limit = self.soft_volume_limit(tier);
        limit > 0
            && volume.saturating_mul(100)
                < limit.saturating_mul(self.hysteresis_clear_pct as usize)
    }
}

/// Graduated reasoning pacing severity level (§3.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingLevel {
    /// Below soft watermark: no tail directive; emit `think_last=.../budget=...` in `[Slice Budget]`.
    #[default]
    L0,
    /// Soft watermark (or shadow spin) exceeded without salvage: numeric pacing directive.
    L1,
    /// First hard salvage triggered: Execution Discipline directive (`ttl = 3`).
    L2,
    /// Repeated (`>= 2`) salvages triggered: STRICT Execution Discipline directive (`ttl = 3`).
    L3,
}

impl PacingLevel {
    /// Decays one severity step across worker boundaries (`L3 -> L2`, `L2 -> L1`, `L1/L0 -> L0`).
    ///
    /// Campaign EMA inheritance pairs this with an EMA watermark check via
    /// [`Self::decay_for_inheritance`] so sustained pressure keeps `L1` active at `step == 0`.
    pub fn decay_one(self) -> Self {
        match self {
            Self::L3 => Self::L2,
            Self::L2 => Self::L1,
            Self::L1 | Self::L0 => Self::L0,
        }
    }

    /// Applies [`Self::decay_one`] and elevates to [`Self::L1`] when campaign EMA exceeds the
    /// tier's soft watermark (`L3 -> L2`, `L2 -> L1`, `L1 -> L1 if ema_exceeds_soft else L0`,
    /// `L0 -> L1 if ema_exceeds_soft else L0`).
    pub fn decay_for_inheritance(self, ema_exceeds_soft: bool) -> Self {
        let decayed = self.decay_one();
        if ema_exceeds_soft && decayed < Self::L1 {
            Self::L1
        } else {
            decayed
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::L0 => "L0",
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }
}

/// Deterministic ordering wrapper around [`ReasoningGuardTier`] for `BTreeMap` keys without
/// modifying `crates/llm/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum OrderedGuardTier {
    Probe,
    Focus,
    WrapUp,
    Synthesizer,
}

impl From<ReasoningGuardTier> for OrderedGuardTier {
    fn from(tier: ReasoningGuardTier) -> Self {
        match tier {
            ReasoningGuardTier::Probe => Self::Probe,
            ReasoningGuardTier::Focus => Self::Focus,
            ReasoningGuardTier::WrapUp => Self::WrapUp,
            ReasoningGuardTier::Synthesizer => Self::Synthesizer,
        }
    }
}

/// Per-`(model, tier)` campaign telemetry maintained inside [`CampaignPacingBoard`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TierEmaState {
    pub ema_volume: f64,
    pub baseline_tps: Option<f64>,
    pub last_level: PacingLevel,
    pub samples: u64,
    pub degraded_skipped: u64,
}

fn normalize_model_key(model: &str) -> String {
    model.trim().to_ascii_lowercase()
}

fn is_soft_watermark_breach(
    obs: &ReasoningObservation,
    tier: ReasoningGuardTier,
    cfg: &ReasoningPacingConfig,
) -> bool {
    let Some((soft_vol, soft_secs)) = cfg.soft_limits_for(tier) else {
        return false;
    };
    let volume = cfg.watermark_unit.measure(obs);
    let vol_hit = soft_vol > 0 && volume >= soft_vol;
    let secs_hit = soft_secs > 0 && obs.secs.is_finite() && obs.secs >= soft_secs as f32;
    let spin_hit = obs.spin.spin_score.is_finite() && obs.spin.spin_score > 0.0;
    vol_hit || secs_hit || spin_hit
}

/// Thread-safe, in-memory campaign-level EMA board shared via `Arc<CampaignPacingBoard>` across
/// concurrent workers in a wave/campaign (§3.2).
///
/// Keyed by `(normalized_model_id, tier)` so pressure from one model or tier never contaminates
/// another. Ignores [`ReasoningGuardTier::Synthesizer`] (§2.4), [`ReasoningGuardTier::WrapUp`],
/// error observations, and gateway-degraded samples (`tps < floor_ratio * baseline_tps`, §2.2).
#[derive(Debug, Default)]
pub struct CampaignPacingBoard {
    entries: Mutex<BTreeMap<(String, OrderedGuardTier), TierEmaState>>,
}

impl CampaignPacingBoard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a completed worker [`ReasoningObservation`] into the campaign EMA board.
    pub fn observe(
        &self,
        model: &str,
        obs: &ReasoningObservation,
        cfg: &ReasoningPacingConfig,
    ) {
        if matches!(
            obs.tier,
            ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
        ) {
            return;
        }
        if matches!(obs.ended_by, ReasoningEndedBy::Error) {
            return;
        }

        let key = (normalize_model_key(model), OrderedGuardTier::from(obs.tier));
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = map.entry(key.clone()).or_default();

        // §2.2 Gateway degradation guard: if throughput drops below `floor_ratio * baseline_tps`,
        // treat as upstream congestion and skip updating EMA, baseline_tps, and last_level.
        let floor_ratio = cfg.clamped_tps_floor_ratio();
        if let Some(base_tps) = entry.baseline_tps
            && base_tps > 0.0
            && obs.tps.is_finite()
            && (obs.tps > 0.0 || obs.secs > 0.0)
            && (obs.tps as f64) < floor_ratio * base_tps
        {
            entry.degraded_skipped = entry.degraded_skipped.saturating_add(1);
            tracing::debug!(
                model = %key.0,
                tier = obs.tier.as_str(),
                obs_tps = obs.tps,
                baseline_tps = base_tps,
                floor_ratio = floor_ratio,
                "campaign_pacing_board: skipping EMA update on gateway TPS degradation"
            );
            return;
        }

        let alpha = cfg.clamped_ema_alpha();
        let volume = cfg.watermark_unit.measure(obs) as f64;
        if entry.samples == 0 {
            entry.ema_volume = volume;
        } else {
            entry.ema_volume = alpha * volume + (1.0 - alpha) * entry.ema_volume;
        }
        entry.samples = entry.samples.saturating_add(1);

        if obs.tps.is_finite() && obs.tps > 0.0 {
            let tps = obs.tps as f64;
            entry.baseline_tps = Some(match entry.baseline_tps {
                None => tps,
                Some(prev) => alpha * tps + (1.0 - alpha) * prev,
            });
        }

        entry.last_level = match obs.ended_by {
            ReasoningEndedBy::Salvaged(_) => {
                if entry.last_level >= PacingLevel::L2 {
                    PacingLevel::L3
                } else {
                    PacingLevel::L2
                }
            }
            ReasoningEndedBy::Substantive | ReasoningEndedBy::StreamEnd => {
                if is_soft_watermark_breach(obs, obs.tier, cfg) {
                    PacingLevel::L1
                } else {
                    entry.last_level.decay_one()
                }
            }
            ReasoningEndedBy::Error => entry.last_level,
        };
    }

    /// Computes `(inherited_level, ema_volume_rounded)` for a newly spawned worker on
    /// `(model, tier)`. Returns `(PacingLevel::L0, None)` when pacing is disabled, when `tier` is
    /// non-paced (`Synthesizer` / `WrapUp`), or when no campaign samples exist yet.
    pub fn inherit_for_new_worker(
        &self,
        model: &str,
        tier: ReasoningGuardTier,
        cfg: &ReasoningPacingConfig,
    ) -> (PacingLevel, Option<usize>) {
        if !cfg.enabled
            || matches!(
                tier,
                ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
            )
        {
            return (PacingLevel::L0, None);
        }
        let key = (normalize_model_key(model), OrderedGuardTier::from(tier));
        let map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get(&key) else {
            return (PacingLevel::L0, None);
        };
        if entry.samples == 0 {
            return (PacingLevel::L0, None);
        }
        let soft_limit = cfg.soft_volume_limit(tier);
        let ema_exceeds_soft = soft_limit > 0 && entry.ema_volume >= soft_limit as f64;
        let inherited = entry.last_level.decay_for_inheritance(ema_exceeds_soft);
        let rounded = entry.ema_volume.max(0.0).round() as usize;
        (inherited, Some(rounded))
    }

    /// Returns a read-only snapshot of the stored [`TierEmaState`] for `(model, tier)`, if any.
    pub fn snapshot(&self, model: &str, tier: ReasoningGuardTier) -> Option<TierEmaState> {
        let key = (normalize_model_key(model), OrderedGuardTier::from(tier));
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
    }
}

/// Per-worker mutable pacing state tracked across turns inside [`ReasoningPacingTracker`].
#[derive(Clone, Debug)]
pub struct WorkerPacingState {
    pub tier: ReasoningGuardTier,
    pub level: PacingLevel,
    pub ttl_turns: u32,
    pub consecutive_low_turns: u32,
    pub salvage_count: u64,
    pub last_salvage_trigger: Option<SalvageTrigger>,
    pub last_observed_chars: Option<usize>,
    pub last_observed_volume: Option<usize>,
    pub last_observed_budget: Option<usize>,
    pub cold_anchor_emitted: bool,
    pub inherited_from_campaign: bool,
    pub inherited_volume: Option<usize>,
    last_emitted_level: PacingLevel,
    observed_hook_salvages: u64,
}

impl WorkerPacingState {
    fn new(tier: ReasoningGuardTier) -> Self {
        Self {
            tier,
            level: PacingLevel::L0,
            ttl_turns: 0,
            consecutive_low_turns: 0,
            salvage_count: 0,
            last_salvage_trigger: None,
            last_observed_chars: None,
            last_observed_volume: None,
            last_observed_budget: None,
            cold_anchor_emitted: false,
            inherited_from_campaign: false,
            inherited_volume: None,
            last_emitted_level: PacingLevel::L0,
            observed_hook_salvages: 0,
        }
    }
}

/// Per-worker dual-watermark reasoning pacing controller consuming [`ReasoningObservation`]
/// records from [`ReasoningCallHook`] and producing at most ONE coalesced dynamic tail directive
/// per turn.
#[derive(Debug)]
pub struct ReasoningPacingTracker {
    hook: Arc<ReasoningCallHook>,
    config: ReasoningPacingConfig,
    model: String,
    prohibitions: Mutex<Vec<String>>,
    board: Option<Arc<CampaignPacingBoard>>,
    state: Mutex<WorkerPacingState>,
    auto_step: AtomicUsize,
}

impl ReasoningPacingTracker {
    /// Creates a new tracker with its own fresh [`ReasoningCallHook`].
    pub fn new(
        config: ReasoningPacingConfig,
        model: impl Into<String>,
        tier: ReasoningGuardTier,
        prohibitions: Vec<String>,
        board: Option<Arc<CampaignPacingBoard>>,
    ) -> Self {
        Self::with_hook(
            Arc::new(ReasoningCallHook::default()),
            config,
            model,
            tier,
            prohibitions,
            board,
        )
    }

    /// Creates a tracker bound to an existing shared [`ReasoningCallHook`] (e.g. owned by
    /// [`super::reasoning_imprint::ReasoningImprintTracker`]).
    pub fn with_hook(
        hook: Arc<ReasoningCallHook>,
        config: ReasoningPacingConfig,
        model: impl Into<String>,
        tier: ReasoningGuardTier,
        prohibitions: Vec<String>,
        board: Option<Arc<CampaignPacingBoard>>,
    ) -> Self {
        let model = model.into();
        let mut st = WorkerPacingState::new(tier);
        if config.enabled
            && !matches!(
                tier,
                ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
            )
            && let Some(ref b) = board
        {
            let (inherited, ema_vol) = b.inherit_for_new_worker(&model, tier, &config);
            if inherited >= PacingLevel::L1 {
                st.level = inherited;
                st.inherited_from_campaign = true;
                st.inherited_volume = ema_vol;
                st.ttl_turns = match inherited {
                    PacingLevel::L1 => config.soft_imprint_ttl_turns,
                    PacingLevel::L2 | PacingLevel::L3 => {
                        st.salvage_count = 1;
                        DEFAULT_SALVAGE_IMPRINT_TTL_TURNS
                    }
                    PacingLevel::L0 => 0,
                };
            }
        }
        Self {
            hook,
            config,
            model,
            prohibitions: Mutex::new(prohibitions),
            board,
            state: Mutex::new(st),
            auto_step: AtomicUsize::new(0),
        }
    }

    pub fn hook(&self) -> Arc<ReasoningCallHook> {
        Arc::clone(&self.hook)
    }

    pub fn config(&self) -> &ReasoningPacingConfig {
        &self.config
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn set_prohibitions(&self, prohibitions: Vec<String>) {
        *self
            .prohibitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = prohibitions;
    }

    pub fn set_tier(&self, tier: ReasoningGuardTier) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.tier = tier;
    }

    /// Returns a read-only snapshot of the current [`WorkerPacingState`] after draining any
    /// newly recorded hook observations.
    pub fn state_snapshot(&self) -> WorkerPacingState {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sync_observations_locked(&mut st);
        st.clone()
    }

    /// Returns `Some((last_volume, soft_budget))` for `L0` turns so `[Slice Budget]` can append
    /// `· think_last=.../budget=...` (§3.2).
    ///
    /// Returns `None` when pacing is disabled (D9), when no observation has been recorded yet,
    /// when the worker is on a non-paced tier (`Synthesizer` / `WrapUp`), or when an `L1`/`L2`/`L3`
    /// directive is active for the turn.
    pub fn last_think_telemetry(&self) -> Option<(usize, usize)> {
        if !self.config.enabled {
            return None;
        }
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sync_observations_locked(&mut st);
        if matches!(
            st.tier,
            ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
        ) {
            return None;
        }
        let active_directive_pending = st.level != PacingLevel::L0 && st.ttl_turns > 0;
        if active_directive_pending || st.last_emitted_level != PacingLevel::L0 {
            return None;
        }
        let last = st.last_observed_volume?;
        let budget = st
            .last_observed_budget
            .filter(|&b| b > 0)
            .unwrap_or_else(|| self.config.soft_volume_limit(st.tier));
        (budget > 0).then_some((last, budget))
    }

    /// Consumes pending [`ReasoningObservation`]s from [`Self::hook`] and returns at most ONE
    /// coalesced dynamic tail directive for the upcoming turn `(step, is_wrapup, escalated_active)`.
    pub fn next_turn_directive(
        &self,
        step: usize,
        is_wrapup: bool,
        escalated_active: bool,
    ) -> Option<String> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sync_observations_locked(&mut st);

        // §2.4: WrapUp turns suppress Cold/L1/L2/L3 without consuming remaining TTL turns.
        if is_wrapup {
            return None;
        }
        // §2.4: Synthesizer never attaches pacing directives.
        if matches!(
            st.tier,
            ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
        ) {
            return None;
        }

        // Expire completed TTL before deciding this turn's level.
        if st.ttl_turns == 0 && st.level != PacingLevel::L0 {
            st.level = PacingLevel::L0;
        }

        let cold_block = if self.config.enabled
            && self.config.cold_start_anchor
            && step == 0
            && !st.cold_anchor_emitted
        {
            st.cold_anchor_emitted = true;
            Some(format_cold_anchor())
        } else {
            None
        };

        let custom_prohibition = self.effective_custom_prohibition();
        let custom_ref = custom_prohibition.as_deref();
        let budget = self.config.soft_volume_limit(st.tier);

        let pacing_block = if st.ttl_turns > 0 {
            let turns_left = st.ttl_turns;
            st.ttl_turns = st.ttl_turns.saturating_sub(1);
            let emitted_level = st.level;
            st.last_emitted_level = emitted_level;
            tracing::debug!(
                model = %self.model,
                tier = st.tier.as_str(),
                step = step,
                pacing_level = emitted_level.as_str(),
                turns_left = turns_left,
                escalated_active = escalated_active,
                "reasoning_pacing: emitting turn directive"
            );
            match emitted_level {
                PacingLevel::L0 => None,
                PacingLevel::L1 => {
                    if !self.config.enabled {
                        None
                    } else {
                        let reported = st
                            .last_observed_volume
                            .or(st.inherited_volume)
                            .unwrap_or(budget);
                        Some(format_l1_soft_pacing_with_unit(
                            reported,
                            budget,
                            self.config.watermark_unit.unit_label(),
                            turns_left,
                            custom_ref,
                        ))
                    }
                }
                PacingLevel::L2 => {
                    let trigger = st.last_salvage_trigger.map_or_else(
                        || {
                            if st.inherited_from_campaign {
                                "campaign_pressure"
                            } else {
                                "reasoning_guard"
                            }
                        },
                        SalvageTrigger::as_str,
                    );
                    let chars = st.last_observed_chars.or(st.inherited_volume);
                    Some(format_l2_salvage(
                        trigger,
                        chars,
                        budget,
                        turns_left,
                        custom_ref,
                    ))
                }
                PacingLevel::L3 => {
                    let trigger = st
                        .last_salvage_trigger
                        .map_or("reasoning_guard", SalvageTrigger::as_str);
                    let chars = st.last_observed_chars.or(st.inherited_volume);
                    Some(format_l3_strict(
                        st.salvage_count.max(2),
                        trigger,
                        chars,
                        budget,
                        turns_left,
                        custom_ref,
                    ))
                }
            }
        } else {
            st.last_emitted_level = PacingLevel::L0;
            None
        };

        coalesce_cold_and_l1(cold_block.as_deref(), pacing_block.as_deref())
    }

    /// Convenience wrapper using an internal monotonic turn counter (`0, 1, 2, ...`, paused on
    /// wrap-up turns) for callers that do not pass an explicit `step`.
    pub fn next_turn_directive_auto_step(
        &self,
        is_wrapup: bool,
        escalated_active: bool,
    ) -> Option<String> {
        let step = if is_wrapup {
            self.auto_step.load(Ordering::SeqCst)
        } else {
            self.auto_step.fetch_add(1, Ordering::SeqCst)
        };
        self.next_turn_directive(step, is_wrapup, escalated_active)
    }

    fn effective_custom_prohibition(&self) -> Option<String> {
        let guard = self
            .prohibitions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let joined: Vec<&str> = guard
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if joined.is_empty() {
            None
        } else {
            Some(joined.join(" "))
        }
    }

    fn sync_observations_locked(&self, st: &mut WorkerPacingState) {
        let observations = self.hook.take_observations();
        let (hook_salvage_count, hook_last_trigger) = self.hook.snapshot();
        let hook_delta = hook_salvage_count.saturating_sub(st.observed_hook_salvages);
        st.observed_hook_salvages = hook_salvage_count;

        let mut obs_salvages: u64 = 0;

        for obs in observations {
            // §2.4: Synthesizer & WrapUp never drive pacing or update campaign EMA.
            if matches!(
                obs.tier,
                ReasoningGuardTier::Synthesizer | ReasoningGuardTier::WrapUp
            ) {
                continue;
            }
            if matches!(obs.ended_by, ReasoningEndedBy::Error) {
                continue;
            }

            // A new turn observation completes the previous turn's emitted directive window.
            st.last_emitted_level = PacingLevel::L0;
            if st.ttl_turns == 0 && st.level != PacingLevel::L0 {
                st.level = PacingLevel::L0;
            }

            st.tier = obs.tier;
            let volume = self.config.watermark_unit.measure(&obs);
            let budget = self.config.soft_volume_limit(obs.tier);
            st.last_observed_chars = Some(obs.chars);
            st.last_observed_volume = Some(volume);
            st.last_observed_budget = Some(budget);

            if self.config.enabled
                && let Some(ref board) = self.board
            {
                board.observe(&self.model, &obs, &self.config);
            }

            match obs.ended_by {
                ReasoningEndedBy::Salvaged(trigger) => {
                    obs_salvages = obs_salvages.saturating_add(1);
                    Self::apply_salvage_locked(st, Some(trigger));
                }
                ReasoningEndedBy::Substantive | ReasoningEndedBy::StreamEnd => {
                    if !self.config.enabled {
                        continue;
                    }
                    if is_soft_watermark_breach(&obs, obs.tier, &self.config) {
                        st.consecutive_low_turns = 0;
                        if st.level <= PacingLevel::L1 || st.ttl_turns == 0 {
                            st.level = PacingLevel::L1;
                            st.ttl_turns = self.config.soft_imprint_ttl_turns;
                        }
                    } else if self.config.is_below_hysteresis_clear(obs.tier, volume) {
                        st.consecutive_low_turns = st.consecutive_low_turns.saturating_add(1);
                        if st.level == PacingLevel::L1
                            && self.config.hysteresis_clear_turns > 0
                            && st.consecutive_low_turns >= self.config.hysteresis_clear_turns
                        {
                            st.level = PacingLevel::L0;
                            st.ttl_turns = 0;
                        }
                    } else {
                        st.consecutive_low_turns = 0;
                    }
                }
                ReasoningEndedBy::Error => {}
            }
        }

        // Reconcile any legacy `hook.record(trigger)` calls that had no companion observation,
        // without double-counting salvages already ingested from `take_observations()`.
        let extra_legacy_salvages = hook_delta.saturating_sub(obs_salvages);
        for _ in 0..extra_legacy_salvages {
            st.last_emitted_level = PacingLevel::L0;
            Self::apply_salvage_locked(st, hook_last_trigger);
        }
    }

    fn apply_salvage_locked(st: &mut WorkerPacingState, trigger: Option<SalvageTrigger>) {
        st.salvage_count = st.salvage_count.saturating_add(1);
        if trigger.is_some() {
            st.last_salvage_trigger = trigger;
        }
        st.consecutive_low_turns = 0;
        st.ttl_turns = DEFAULT_SALVAGE_IMPRINT_TTL_TURNS;
        st.level = if st.salvage_count >= 2 {
            PacingLevel::L3
        } else {
            PacingLevel::L2
        };
    }
}

#[cfg(test)]
#[path = "reasoning_pacing_tests.rs"]
mod tests;
