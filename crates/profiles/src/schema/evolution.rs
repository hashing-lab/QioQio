use serde::{Deserialize, Serialize};


#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurateMode {
    #[default]
    Off,
    Prompt,
    DaemonIdle,
}

/// Floor for `EvolutionConfig::curate_cooldown_hours` (3 days).
pub const MIN_CURATE_COOLDOWN_HOURS: u64 = 72;

/// v0.7.0 skill-evolution feedback loop: `/distill` patch mode, skill telemetry,
/// and the `/curate` anti-rot curator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EvolutionConfig {
    pub distill_on_verified_recovery: bool,
    pub min_failed_attempts_for_distill: usize,
    pub apply_only_between_sessions: bool,
    pub auto_curate_mode: CurateMode,
    pub curate_min_skill_mutations: usize,
    pub curate_min_sessions_delta: usize,
    pub curate_cooldown_hours: u64,
    pub skill_probation_uses: usize,
}

impl Default for EvolutionConfig {
    fn default() -> Self {
        Self {
            distill_on_verified_recovery: true,
            min_failed_attempts_for_distill: 2,
            apply_only_between_sessions: true,
            auto_curate_mode: CurateMode::Prompt,
            curate_min_skill_mutations: 10,
            curate_min_sessions_delta: 25,
            curate_cooldown_hours: 72,
            skill_probation_uses: 5,
        }
    }
}

impl EvolutionConfig {
    /// Curator cooldown as a `Duration` (never shorter than 3 days once validated).
    pub fn curate_cooldown(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.curate_cooldown_hours.saturating_mul(3600))
    }
}
