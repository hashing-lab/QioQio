//! Data-driven per-model inference override configuration (`ModelInferenceOverride`).
//!
//! Enables declarative TOML profiles to decouple per-role reasoning effort, minimum effort
//! floors, native gateway thinking-field relay modes, and `ReasoningPhaseGuard` thresholds
//! across distinct model families with zero hardcoded model-name branches in Rust.

use qioqio_core::ReasoningEffort;
use serde::{Deserialize, Serialize};

/// Wire-level thinking / effort relay mode for native provider gateways.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayThinkingMode {
    /// Defer to the transport adapter's default reasoning-effort wire mapping.
    #[default]
    AdapterDefault,
    /// Relay Anthropic `output_config.effort` without emitting `thinking.type = "disabled"`.
    AnthropicOutputConfigEffort,
}

/// Controls which outgoing requests are subject to `min_effort_floor` clamping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinEffortFloorScope {
    /// Apply `min_effort_floor` to all normal turns (default, backward-compatible).
    #[default]
    All,
    /// Apply `min_effort_floor` only on turns that expose at least one effective tool;
    /// tool-less turns (e.g. structured wrap-up synthesis) remain unclamped.
    ToolTurns,
}

/// Unit used to evaluate dual-watermark soft-pacing thresholds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkUnit {
    /// Measure reasoning volume in Unicode scalar characters (default).
    #[default]
    Chars,
    /// Measure reasoning volume in estimated tokens (`ascii_chars / 4 + non_ascii_chars`).
    EstTokens,
}

/// Operating mode for content-level pure-reasoning spin detection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpinMode {
    /// Disabled (default).
    #[default]
    Off,
    /// Score and record spin observations without cutting off the stream.
    Shadow,
    /// Actively tighten effective pure-reasoning caps when spin persists.
    Enforce,
}

/// Optional per-role native thinking token budgets (`thinking.budget_tokens`).
/// All fields default to `None` (disabled) and auto-degrade if rejected by a gateway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleBudgetTokensOverride {
    pub probe: Option<u32>,
    pub focus: Option<u32>,
    pub wrapup: Option<u32>,
    pub synthesizer: Option<u32>,
    pub synthesizer_deep: Option<u32>,
}

impl RoleBudgetTokensOverride {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.probe.is_some() {
            self.probe = higher.probe;
        }
        if higher.focus.is_some() {
            self.focus = higher.focus;
        }
        if higher.wrapup.is_some() {
            self.wrapup = higher.wrapup;
        }
        if higher.synthesizer.is_some() {
            self.synthesizer = higher.synthesizer;
        }
        if higher.synthesizer_deep.is_some() {
            self.synthesizer_deep = higher.synthesizer_deep;
        }
    }
}

/// Optional effort-escalation, malformed-tool recovery, and native thinking-budget policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EffortPolicyOverride {
    /// Consecutive distinct focus steps without ledger delta before temporary escalation (`0` disables).
    pub focus_escalate_after_distinct_steps: Option<usize>,
    /// Target `ReasoningEffort` during temporary focus escalation.
    pub focus_escalate_to: Option<ReasoningEffort>,
    /// Minimum turns to hold an escalated effort tier (hysteresis for KV-cache stability).
    pub escalation_min_hold_turns: Option<u32>,
    /// Maximum single-turn retries with elevated effort upon malformed tool call names.
    pub malformed_tool_retry: Option<u32>,
    /// Subsequent turns to retain elevated effort after malformed-tool recovery.
    pub malformed_tool_sticky_turns: Option<u32>,
    /// Optional per-role native `thinking.budget_tokens` hints (auto-disabled if gateway rejects).
    pub thinking_budget_tokens: Option<RoleBudgetTokensOverride>,
}

impl EffortPolicyOverride {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.focus_escalate_after_distinct_steps.is_some() {
            self.focus_escalate_after_distinct_steps = higher.focus_escalate_after_distinct_steps;
        }
        if higher.focus_escalate_to.is_some() {
            self.focus_escalate_to = higher.focus_escalate_to;
        }
        if higher.escalation_min_hold_turns.is_some() {
            self.escalation_min_hold_turns = higher.escalation_min_hold_turns;
        }
        if higher.malformed_tool_retry.is_some() {
            self.malformed_tool_retry = higher.malformed_tool_retry;
        }
        if higher.malformed_tool_sticky_turns.is_some() {
            self.malformed_tool_sticky_turns = higher.malformed_tool_sticky_turns;
        }
        if let Some(higher_budgets) = &higher.thinking_budget_tokens {
            match &mut self.thinking_budget_tokens {
                Some(base) => base.merge_from(higher_budgets),
                None => self.thinking_budget_tokens = Some(*higher_budgets),
            }
        }
    }
}

/// Optional dual-watermark soft-pacing and campaign EMA settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SoftPacingOverrideSpec {
    pub probe_chars: Option<usize>,
    pub probe_secs: Option<u64>,
    pub focus_chars: Option<usize>,
    pub focus_secs: Option<u64>,
    pub watermark_unit: Option<WatermarkUnit>,
    pub ema_alpha_pct: Option<u8>,
    pub soft_imprint_ttl_turns: Option<u32>,
    pub hysteresis_clear_pct: Option<u8>,
    pub hysteresis_clear_turns: Option<u32>,
    pub cold_start_anchor: Option<bool>,
}

impl SoftPacingOverrideSpec {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.probe_chars.is_some() {
            self.probe_chars = higher.probe_chars;
        }
        if higher.probe_secs.is_some() {
            self.probe_secs = higher.probe_secs;
        }
        if higher.focus_chars.is_some() {
            self.focus_chars = higher.focus_chars;
        }
        if higher.focus_secs.is_some() {
            self.focus_secs = higher.focus_secs;
        }
        if higher.watermark_unit.is_some() {
            self.watermark_unit = higher.watermark_unit;
        }
        if higher.ema_alpha_pct.is_some() {
            self.ema_alpha_pct = higher.ema_alpha_pct;
        }
        if higher.soft_imprint_ttl_turns.is_some() {
            self.soft_imprint_ttl_turns = higher.soft_imprint_ttl_turns;
        }
        if higher.hysteresis_clear_pct.is_some() {
            self.hysteresis_clear_pct = higher.hysteresis_clear_pct;
        }
        if higher.hysteresis_clear_turns.is_some() {
            self.hysteresis_clear_turns = higher.hysteresis_clear_turns;
        }
        if higher.cold_start_anchor.is_some() {
            self.cold_start_anchor = higher.cold_start_anchor;
        }
    }
}

/// Optional content-level pure-reasoning spin detector configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpinDetectorOverrideSpec {
    pub mode: Option<SpinMode>,
    pub warmup_chars: Option<usize>,
    pub window_chars: Option<usize>,
    pub consecutive_windows: Option<usize>,
    pub symbolic_density_min_pct: Option<u8>,
    pub novelty_ratio_min_pct: Option<u8>,
    pub context_echo_max_pct: Option<u8>,
    pub min_cap_chars: Option<usize>,
    pub symbolic_density_mode: Option<SpinMode>,
    pub symbolic_density_max_cap_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_per_kchars_min: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_mode: Option<SpinMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backtrack_churn_max_cap_chars: Option<usize>,
}

impl SpinDetectorOverrideSpec {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.mode.is_some() {
            self.mode = higher.mode;
        }
        if higher.warmup_chars.is_some() {
            self.warmup_chars = higher.warmup_chars;
        }
        if higher.window_chars.is_some() {
            self.window_chars = higher.window_chars;
        }
        if higher.consecutive_windows.is_some() {
            self.consecutive_windows = higher.consecutive_windows;
        }
        if higher.symbolic_density_min_pct.is_some() {
            self.symbolic_density_min_pct = higher.symbolic_density_min_pct;
        }
        if higher.novelty_ratio_min_pct.is_some() {
            self.novelty_ratio_min_pct = higher.novelty_ratio_min_pct;
        }
        if higher.context_echo_max_pct.is_some() {
            self.context_echo_max_pct = higher.context_echo_max_pct;
        }
        if higher.min_cap_chars.is_some() {
            self.min_cap_chars = higher.min_cap_chars;
        }
        if higher.symbolic_density_mode.is_some() {
            self.symbolic_density_mode = higher.symbolic_density_mode;
        }
        if higher.symbolic_density_max_cap_chars.is_some() {
            self.symbolic_density_max_cap_chars = higher.symbolic_density_max_cap_chars;
        }
        if higher.backtrack_per_kchars_min.is_some() {
            self.backtrack_per_kchars_min = higher.backtrack_per_kchars_min;
        }
        if higher.backtrack_churn_mode.is_some() {
            self.backtrack_churn_mode = higher.backtrack_churn_mode;
        }
        if higher.backtrack_churn_max_cap_chars.is_some() {
            self.backtrack_churn_max_cap_chars = higher.backtrack_churn_max_cap_chars;
        }
    }
}

/// Optional adaptive wire-effort downshift cooldown overrides scoped to a matched model family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EffortDownshiftOverrideSpec {
    pub watermark_chars: Option<usize>,
    pub watermark_turns: Option<u32>,
    pub salvage_turns: Option<u32>,
    pub clear_below_pct: Option<u8>,
}

impl EffortDownshiftOverrideSpec {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.watermark_chars.is_some() {
            self.watermark_chars = higher.watermark_chars;
        }
        if higher.watermark_turns.is_some() {
            self.watermark_turns = higher.watermark_turns;
        }
        if higher.salvage_turns.is_some() {
            self.salvage_turns = higher.salvage_turns;
        }
        if higher.clear_below_pct.is_some() {
            self.clear_below_pct = higher.clear_below_pct;
        }
    }
}

/// Optional per-tier pure-reasoning watchdog bounds (`0` disables that axis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningGuardTierOverride {
    pub max_reasoning_chars: Option<usize>,
    pub max_reasoning_secs: Option<u64>,
}

impl ReasoningGuardTierOverride {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.max_reasoning_chars.is_some() {
            self.max_reasoning_chars = higher.max_reasoning_chars;
        }
        if higher.max_reasoning_secs.is_some() {
            self.max_reasoning_secs = higher.max_reasoning_secs;
        }
    }
}

/// Optional asynchronous AI reasoning supervisor overrides scoped to a matched model family.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningSupervisorOverrideSpec {
    pub enabled: Option<bool>,
    pub probe_check_chars: Option<usize>,
    pub focus_check_chars: Option<usize>,
    pub synthesizer_check_chars: Option<usize>,
    pub wrapup_check_chars: Option<usize>,
    pub recheck_interval_chars: Option<usize>,
    pub max_checks: Option<usize>,
    pub early_spin_check_chars: Option<usize>,
    pub snapshot_head_chars: Option<usize>,
    pub snapshot_tail_chars: Option<usize>,
    pub timeout_secs: Option<u64>,
    pub max_tokens: Option<u32>,
    pub model: Option<String>,
}

impl ReasoningSupervisorOverrideSpec {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.enabled.is_some() {
            self.enabled = higher.enabled;
        }
        if higher.probe_check_chars.is_some() {
            self.probe_check_chars = higher.probe_check_chars;
        }
        if higher.focus_check_chars.is_some() {
            self.focus_check_chars = higher.focus_check_chars;
        }
        if higher.synthesizer_check_chars.is_some() {
            self.synthesizer_check_chars = higher.synthesizer_check_chars;
        }
        if higher.wrapup_check_chars.is_some() {
            self.wrapup_check_chars = higher.wrapup_check_chars;
        }
        if higher.recheck_interval_chars.is_some() {
            self.recheck_interval_chars = higher.recheck_interval_chars;
        }
        if higher.max_checks.is_some() {
            self.max_checks = higher.max_checks;
        }
        if higher.early_spin_check_chars.is_some() {
            self.early_spin_check_chars = higher.early_spin_check_chars;
        }
        if higher.snapshot_head_chars.is_some() {
            self.snapshot_head_chars = higher.snapshot_head_chars;
        }
        if higher.snapshot_tail_chars.is_some() {
            self.snapshot_tail_chars = higher.snapshot_tail_chars;
        }
        if higher.timeout_secs.is_some() {
            self.timeout_secs = higher.timeout_secs;
        }
        if higher.max_tokens.is_some() {
            self.max_tokens = higher.max_tokens;
        }
        if higher.model.is_some() {
            self.model = higher.model.clone();
        }
    }
}

/// Optional `ReasoningPhaseGuard` threshold overrides scoped to a matched model family.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningGuardOverride {
    pub enabled: Option<bool>,
    pub probe: Option<ReasoningGuardTierOverride>,
    pub focus: Option<ReasoningGuardTierOverride>,
    pub wrapup: Option<ReasoningGuardTierOverride>,
    pub synthesizer: Option<ReasoningGuardTierOverride>,
    pub synthesizer_deep: Option<ReasoningGuardTierOverride>,
    pub salvage_head_chars: Option<usize>,
    pub salvage_tail_chars: Option<usize>,
    pub repetition_warmup_chars: Option<usize>,
    pub soft_pacing: Option<SoftPacingOverrideSpec>,
    pub spin: Option<SpinDetectorOverrideSpec>,
    pub supervisor: Option<ReasoningSupervisorOverrideSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_downshift: Option<EffortDownshiftOverrideSpec>,
}

impl ReasoningGuardOverride {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.enabled.is_some() {
            self.enabled = higher.enabled;
        }
        let merge_tier = |dst: &mut Option<ReasoningGuardTierOverride>,
                          src: Option<ReasoningGuardTierOverride>| {
            if let Some(s) = src {
                match dst {
                    Some(d) => d.merge_from(&s),
                    None => *dst = Some(s),
                }
            }
        };
        merge_tier(&mut self.probe, higher.probe);
        merge_tier(&mut self.focus, higher.focus);
        merge_tier(&mut self.wrapup, higher.wrapup);
        merge_tier(&mut self.synthesizer, higher.synthesizer);
        merge_tier(&mut self.synthesizer_deep, higher.synthesizer_deep);
        if higher.salvage_head_chars.is_some() {
            self.salvage_head_chars = higher.salvage_head_chars;
        }
        if higher.salvage_tail_chars.is_some() {
            self.salvage_tail_chars = higher.salvage_tail_chars;
        }
        if higher.repetition_warmup_chars.is_some() {
            self.repetition_warmup_chars = higher.repetition_warmup_chars;
        }
        if let Some(higher_sp) = &higher.soft_pacing {
            match &mut self.soft_pacing {
                Some(base) => base.merge_from(higher_sp),
                None => self.soft_pacing = Some(higher_sp.clone()),
            }
        }
        if let Some(higher_spin) = &higher.spin {
            match &mut self.spin {
                Some(base) => base.merge_from(higher_spin),
                None => self.spin = Some(higher_spin.clone()),
            }
        }
        if let Some(higher_sup) = &higher.supervisor {
            match &mut self.supervisor {
                Some(base) => base.merge_from(higher_sup),
                None => self.supervisor = Some(higher_sup.clone()),
            }
        }
        if let Some(higher_ds) = &higher.effort_downshift {
            match &mut self.effort_downshift {
                Some(base) => base.merge_from(higher_ds),
                None => self.effort_downshift = Some(*higher_ds),
            }
        }
    }
}

/// Alias matching design-spec naming for [`ReasoningGuardOverride`].
pub type ReasoningGuardOverrideSpec = ReasoningGuardOverride;

/// Optional per-role `ReasoningEffort` overrides (`probe`, `focus`, `synthesizer`, `wrapup`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleEffortOverrides {
    pub probe: Option<ReasoningEffort>,
    pub focus: Option<ReasoningEffort>,
    pub synthesizer: Option<ReasoningEffort>,
    pub synthesizer_deep: Option<ReasoningEffort>,
    pub wrapup: Option<ReasoningEffort>,
}

impl RoleEffortOverrides {
    pub fn merge_from(&mut self, higher: &Self) {
        if higher.probe.is_some() {
            self.probe = higher.probe;
        }
        if higher.focus.is_some() {
            self.focus = higher.focus;
        }
        if higher.synthesizer.is_some() {
            self.synthesizer = higher.synthesizer;
        }
        if higher.synthesizer_deep.is_some() {
            self.synthesizer_deep = higher.synthesizer_deep;
        }
        if higher.wrapup.is_some() {
            self.wrapup = higher.wrapup;
        }
    }
}

/// Alias matching design-spec naming for [`RoleEffortOverrides`].
pub type RoleEffortsOverride = RoleEffortOverrides;

/// Declarative per-model-family inference override matched by exact model ID or `*` glob pattern.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelInferenceOverride {
    /// Case-insensitive model ID pattern (`*` matches any substring, e.g. `"model-a*"` or `"model-x"`).
    pub model_pattern: String,
    /// Per-role reasoning effort defaults for frontier execution roles.
    pub role_efforts: RoleEffortOverrides,
    /// Optional minimum wire `ReasoningEffort` floor for normal turns (bypassed on salvage `Minimal`).
    pub min_effort_floor: Option<ReasoningEffort>,
    /// Optional maximum wire `ReasoningEffort` ceiling for normal turns (e.g. cap a model family at `"high"`
    /// so it naturally converges without escalating to `"max"` or getting mid-stream aborted).
    pub max_effort_ceiling: Option<ReasoningEffort>,
    /// Optional scope restricting which requests are clamped by `min_effort_floor` (default: `All`).
    pub min_effort_floor_scope: Option<MinEffortFloorScope>,
    /// Optional native gateway thinking / effort wire mapping override.
    pub gateway_thinking_mode: Option<GatewayThinkingMode>,
    /// Optional dynamic effort-escalation, malformed-tool recovery, and thinking-budget policy.
    pub effort_policy: Option<EffortPolicyOverride>,
    /// Optional `ReasoningPhaseGuard` threshold overrides.
    pub reasoning_guard: Option<ReasoningGuardOverride>,
}

impl ModelInferenceOverride {
    /// Returns `true` when `model_id` (or its namespace-stripped suffix after `::`) matches
    /// `self.model_pattern` case-insensitively.
    pub fn matches_model(&self, model_id: &str) -> bool {
        model_pattern_matches(&self.model_pattern, model_id)
    }

    /// Specificity score used to rank overlapping patterns (exact match > longer literal stem).
    pub fn specificity(&self) -> (bool, usize) {
        let trimmed = self.model_pattern.trim();
        let exact = !trimmed.contains('*');
        let literal_len = trimmed.chars().filter(|&c| c != '*').count();
        (exact, literal_len)
    }

    /// Merges non-`None` fields from a higher-precedence override layer onto `self`.
    pub fn merge_from(&mut self, higher: &Self) {
        if !higher.model_pattern.trim().is_empty() {
            self.model_pattern = higher.model_pattern.clone();
        }
        self.role_efforts.merge_from(&higher.role_efforts);
        if higher.min_effort_floor.is_some() {
            self.min_effort_floor = higher.min_effort_floor;
        }
        if higher.max_effort_ceiling.is_some() {
            self.max_effort_ceiling = higher.max_effort_ceiling;
        }
        if higher.min_effort_floor_scope.is_some() {
            self.min_effort_floor_scope = higher.min_effort_floor_scope;
        }
        if higher.gateway_thinking_mode.is_some() {
            self.gateway_thinking_mode = higher.gateway_thinking_mode;
        }
        if let Some(higher_ep) = &higher.effort_policy {
            match &mut self.effort_policy {
                Some(base) => base.merge_from(higher_ep),
                None => self.effort_policy = Some(higher_ep.clone()),
            }
        }
        if let Some(higher_guard) = &higher.reasoning_guard {
            match &mut self.reasoning_guard {
                Some(base) => base.merge_from(higher_guard),
                None => self.reasoning_guard = Some(higher_guard.clone()),
            }
        }
    }
}

/// Case-insensitive wildcard matcher supporting `*` (matches zero or more characters) against
/// both the full `model_id` and its optional `adapter::model` suffix.
pub fn model_pattern_matches(pattern: &str, model_id: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    let full = model_id.trim().to_ascii_lowercase();
    if wildcard_match(&pat, &full) {
        return true;
    }
    if let Some((_, stripped)) = full.split_once("::") {
        return wildcard_match(&pat, stripped);
    }
    false
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Selects the most specific matching [`ModelInferenceOverride`] for `model_id` (ties broken
/// in favor of the later entry so profile overlays take precedence).
pub fn select_model_override<'a>(
    overrides: &'a [ModelInferenceOverride],
    model_id: &str,
) -> Option<&'a ModelInferenceOverride> {
    let mut best: Option<((bool, usize), usize, &'a ModelInferenceOverride)> = None;
    for (idx, rule) in overrides.iter().enumerate() {
        if !rule.matches_model(model_id) {
            continue;
        }
        let spec = rule.specificity();
        let replace = match best {
            None => true,
            Some((best_spec, best_idx, _)) => spec > best_spec || (spec == best_spec && idx > best_idx),
        };
        if replace {
            best = Some((spec, idx, rule));
        }
    }
    best.map(|(_, _, rule)| rule)
}

/// Resolves all matching [`ModelInferenceOverride`] layers for `model_id`, merging from least
/// specific (e.g. `"*"`) to most specific (e.g. `"family-a*"` -> `"family-a-pro"`), with equal
/// specificity ties merged in declaration order so later overlays win.
pub fn resolve_merged_model_override(
    overrides: &[ModelInferenceOverride],
    model_id: &str,
) -> Option<ModelInferenceOverride> {
    let mut matched: Vec<((bool, usize), usize, &ModelInferenceOverride)> = overrides
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.matches_model(model_id))
        .map(|(idx, rule)| (rule.specificity(), idx, rule))
        .collect();
    if matched.is_empty() {
        return None;
    }
    matched.sort_by_key(|&(spec, idx, _)| (spec, idx));
    let mut iter = matched.into_iter().map(|(_, _, rule)| rule);
    let mut merged = iter.next()?.clone();
    for rule in iter {
        merged.merge_from(rule);
    }
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_and_specificity_selection_respects_exact_and_overlay_order() {
        let rules = vec![
            ModelInferenceOverride {
                model_pattern: "family-a*".to_owned(),
                min_effort_floor: Some(ReasoningEffort::Medium),
                ..Default::default()
            },
            ModelInferenceOverride {
                model_pattern: "family-a-pro".to_owned(),
                min_effort_floor: Some(ReasoningEffort::High),
                ..Default::default()
            },
            ModelInferenceOverride {
                model_pattern: "family-b-*".to_owned(),
                min_effort_floor: Some(ReasoningEffort::Low),
                ..Default::default()
            },
        ];

        assert_eq!(
            select_model_override(&rules, "anthropic::family-a-pro")
                .and_then(|r| r.min_effort_floor),
            Some(ReasoningEffort::High)
        );
        assert_eq!(
            select_model_override(&rules, "family-a-lite").and_then(|r| r.min_effort_floor),
            Some(ReasoningEffort::Medium)
        );
        assert_eq!(
            select_model_override(&rules, "openai::family-b-fast").and_then(|r| r.min_effort_floor),
            Some(ReasoningEffort::Low)
        );
        assert!(select_model_override(&rules, "other-model").is_none());
    }

    #[test]
    fn full_model_inference_override_toml_parses_and_defaults_off() {
        let minimal: ModelInferenceOverride = toml::from_str(
            r#"
            model_pattern = "model-a*"
            "#,
        )
        .expect("minimal override must deserialize");
        assert_eq!(minimal.min_effort_floor, None);
        assert_eq!(minimal.min_effort_floor_scope, None);
        assert_eq!(minimal.effort_policy, None);
        assert_eq!(minimal.reasoning_guard, None);
        assert_eq!(MinEffortFloorScope::default(), MinEffortFloorScope::All);
        assert_eq!(WatermarkUnit::default(), WatermarkUnit::Chars);
        assert_eq!(SpinMode::default(), SpinMode::Off);

        let full: ModelInferenceOverride = toml::from_str(
            r#"
            model_pattern = "model-a*"
            gateway_thinking_mode = "anthropic_output_config_effort"
            min_effort_floor = "medium"
            min_effort_floor_scope = "tool_turns"
            role_efforts = { probe = "medium", focus = "medium", wrapup = "low", synthesizer = "high" }

            [effort_policy]
            focus_escalate_after_distinct_steps = 4
            focus_escalate_to = "high"
            escalation_min_hold_turns = 3
            malformed_tool_retry = 1
            malformed_tool_sticky_turns = 2
            thinking_budget_tokens = { probe = 2048, wrapup = 1024 }

            [reasoning_guard]
            enabled = true
            repetition_warmup_chars = 6000

            [reasoning_guard.wrapup]
            max_reasoning_chars = 4000
            max_reasoning_secs = 30

            [reasoning_guard.synthesizer]
            max_reasoning_chars = 24000
            max_reasoning_secs = 150

            [reasoning_guard.soft_pacing]
            probe_chars = 3500
            probe_secs = 20
            focus_chars = 5000
            focus_secs = 30
            watermark_unit = "est_tokens"
            ema_alpha_pct = 30
            soft_imprint_ttl_turns = 2
            hysteresis_clear_pct = 60
            hysteresis_clear_turns = 2
            cold_start_anchor = true

            [reasoning_guard.spin]
            mode = "shadow"
            warmup_chars = 2500
            window_chars = 512
            consecutive_windows = 3
            symbolic_density_min_pct = 35
            novelty_ratio_min_pct = 25
            context_echo_max_pct = 45
            min_cap_chars = 3000
            "#,
        )
        .expect("full override TOML must deserialize cleanly");

        assert_eq!(
            full.min_effort_floor_scope,
            Some(MinEffortFloorScope::ToolTurns)
        );
        assert_eq!(full.role_efforts.probe, Some(ReasoningEffort::Medium));
        assert_eq!(full.role_efforts.wrapup, Some(ReasoningEffort::Low));
        assert_eq!(full.role_efforts.synthesizer, Some(ReasoningEffort::High));
        let policy = full.effort_policy.expect("effort_policy present");
        assert_eq!(policy.focus_escalate_after_distinct_steps, Some(4));
        assert_eq!(policy.focus_escalate_to, Some(ReasoningEffort::High));
        assert_eq!(policy.escalation_min_hold_turns, Some(3));
        assert_eq!(policy.malformed_tool_retry, Some(1));
        assert_eq!(policy.malformed_tool_sticky_turns, Some(2));
        let budgets = policy.thinking_budget_tokens.expect("budget_tokens present");
        assert_eq!(budgets.probe, Some(2048));
        assert_eq!(budgets.focus, None);
        assert_eq!(budgets.wrapup, Some(1024));
        assert_eq!(budgets.synthesizer, None);

        let guard = full.reasoning_guard.expect("reasoning_guard present");
        assert_eq!(
            guard.wrapup,
            Some(ReasoningGuardTierOverride {
                max_reasoning_chars: Some(4000),
                max_reasoning_secs: Some(30),
            })
        );
        assert_eq!(
            guard.synthesizer,
            Some(ReasoningGuardTierOverride {
                max_reasoning_chars: Some(24000),
                max_reasoning_secs: Some(150),
            })
        );
        let pacing = guard.soft_pacing.expect("soft_pacing present");
        assert_eq!(pacing.watermark_unit, Some(WatermarkUnit::EstTokens));
        assert_eq!(pacing.ema_alpha_pct, Some(30));
        assert_eq!(pacing.cold_start_anchor, Some(true));
        let spin = guard.spin.expect("spin present");
        assert_eq!(spin.mode, Some(SpinMode::Shadow));
        assert_eq!(spin.min_cap_chars, Some(3000));
    }

    #[test]
    fn deny_unknown_fields_rejects_typos_in_override_nested_tables() {
        let bad_top: Result<ModelInferenceOverride, _> = toml::from_str(
            r#"
            model_pattern = "model-a*"
            unknown_top_key = true
            "#,
        );
        assert!(bad_top.is_err());

        let bad_policy: Result<ModelInferenceOverride, _> = toml::from_str(
            r#"
            model_pattern = "model-a*"
            [effort_policy]
            bogus_field = 1
            "#,
        );
        assert!(bad_policy.is_err());

        let bad_pacing: Result<ModelInferenceOverride, _> = toml::from_str(
            r#"
            model_pattern = "model-a*"
            [reasoning_guard.soft_pacing]
            bogus_pacing = 1
            "#,
        );
        assert!(bad_pacing.is_err());

        let bad_spin: Result<ModelInferenceOverride, _> = toml::from_str(
            r#"
            model_pattern = "model-a*"
            [reasoning_guard.spin]
            bogus_spin = 1
            "#,
        );
        assert!(bad_spin.is_err());
    }

    #[test]
    fn resolve_merged_model_override_layers_wildcard_baseline_with_vendor_override() {
        let rules = vec![
            ModelInferenceOverride {
                model_pattern: "*".to_owned(),
                role_efforts: RoleEffortOverrides {
                    probe: Some(ReasoningEffort::Medium),
                    focus: Some(ReasoningEffort::Medium),
                    wrapup: Some(ReasoningEffort::Low),
                    synthesizer: Some(ReasoningEffort::Medium),
                    synthesizer_deep: Some(ReasoningEffort::High),
                },
                effort_policy: Some(EffortPolicyOverride {
                    focus_escalate_after_distinct_steps: Some(4),
                    malformed_tool_retry: Some(1),
                    ..Default::default()
                }),
                reasoning_guard: Some(ReasoningGuardOverride {
                    probe: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(12_000),
                        max_reasoning_secs: Some(75),
                    }),
                    spin: Some(SpinDetectorOverrideSpec {
                        mode: Some(SpinMode::Shadow),
                        warmup_chars: Some(2_500),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ModelInferenceOverride {
                model_pattern: "family-x*".to_owned(),
                min_effort_floor: Some(ReasoningEffort::Medium),
                min_effort_floor_scope: Some(MinEffortFloorScope::ToolTurns),
                gateway_thinking_mode: Some(GatewayThinkingMode::AnthropicOutputConfigEffort),
                effort_policy: Some(EffortPolicyOverride {
                    thinking_budget_tokens: Some(RoleBudgetTokensOverride {
                        wrapup: Some(1024),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                reasoning_guard: Some(ReasoningGuardOverride {
                    spin: Some(SpinDetectorOverrideSpec {
                        symbolic_density_mode: Some(SpinMode::Enforce),
                        symbolic_density_max_cap_chars: Some(4_500),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];

        // Vendor model gets both `*` baseline and `family-x*` thin quirk layer merged recursively.
        let merged_x = resolve_merged_model_override(&rules, "anthropic::family-x-pro")
            .expect("family-x* matches");
        assert_eq!(merged_x.role_efforts.probe, Some(ReasoningEffort::Medium));
        assert_eq!(merged_x.role_efforts.wrapup, Some(ReasoningEffort::Low));
        assert_eq!(merged_x.min_effort_floor, Some(ReasoningEffort::Medium));
        assert_eq!(
            merged_x.min_effort_floor_scope,
            Some(MinEffortFloorScope::ToolTurns)
        );
        assert_eq!(
            merged_x.gateway_thinking_mode,
            Some(GatewayThinkingMode::AnthropicOutputConfigEffort)
        );
        let ep_x = merged_x.effort_policy.as_ref().expect("merged effort_policy");
        assert_eq!(ep_x.focus_escalate_after_distinct_steps, Some(4));
        assert_eq!(ep_x.malformed_tool_retry, Some(1));
        assert_eq!(
            ep_x.thinking_budget_tokens.and_then(|b| b.wrapup),
            Some(1024)
        );
        let guard_x = merged_x
            .reasoning_guard
            .as_ref()
            .expect("merged reasoning_guard");
        assert_eq!(
            guard_x.probe.and_then(|p| p.max_reasoning_chars),
            Some(12_000)
        );
        let spin_x = guard_x.spin.as_ref().expect("merged spin");
        assert_eq!(spin_x.mode, Some(SpinMode::Shadow));
        assert_eq!(spin_x.warmup_chars, Some(2_500));
        assert_eq!(spin_x.symbolic_density_mode, Some(SpinMode::Enforce));
        assert_eq!(spin_x.symbolic_density_max_cap_chars, Some(4_500));

        // Unmatched vendor model inherits only `*` baseline without `family-x*` quirks.
        let merged_other =
            resolve_merged_model_override(&rules, "other-fast-model").expect("* matches");
        assert_eq!(merged_other.role_efforts.probe, Some(ReasoningEffort::Medium));
        assert_eq!(merged_other.min_effort_floor, None);
        assert_eq!(merged_other.gateway_thinking_mode, None);
        assert_eq!(
            merged_other
                .effort_policy
                .as_ref()
                .and_then(|e| e.thinking_budget_tokens),
            None
        );
        assert_eq!(
            merged_other
                .reasoning_guard
                .as_ref()
                .and_then(|g| g.spin.as_ref())
                .and_then(|s| s.symbolic_density_mode),
            None
        );
    }

    #[test]
    fn max_effort_ceiling_parses_and_merges_by_specificity() {
        let parsed: ModelInferenceOverride = toml::from_str(
            r#"
model_pattern = "glm-5*"
min_effort_floor = "medium"
max_effort_ceiling = "high"
"#,
        )
        .expect("max_effort_ceiling parses cleanly");
        assert_eq!(parsed.min_effort_floor, Some(ReasoningEffort::Medium));
        assert_eq!(parsed.max_effort_ceiling, Some(ReasoningEffort::High));

        let rules = vec![
            ModelInferenceOverride {
                model_pattern: "*".to_owned(),
                max_effort_ceiling: Some(ReasoningEffort::Max),
                ..Default::default()
            },
            parsed,
        ];
        let glm = resolve_merged_model_override(&rules, "anthropic::glm-5.3").expect("match");
        assert_eq!(glm.max_effort_ceiling, Some(ReasoningEffort::High));
        let other = resolve_merged_model_override(&rules, "other-model").expect("wildcard");
        assert_eq!(other.max_effort_ceiling, Some(ReasoningEffort::Max));
    }
}
