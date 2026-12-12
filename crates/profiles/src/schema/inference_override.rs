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

/// Optional per-tier pure-reasoning watchdog bounds (`0` disables that axis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningGuardTierOverride {
    pub max_reasoning_chars: Option<usize>,
    pub max_reasoning_secs: Option<u64>,
}

/// Optional `ReasoningPhaseGuard` threshold overrides scoped to a matched model family.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningGuardOverride {
    pub enabled: Option<bool>,
    pub probe: Option<ReasoningGuardTierOverride>,
    pub focus: Option<ReasoningGuardTierOverride>,
    pub wrapup: Option<ReasoningGuardTierOverride>,
    pub salvage_head_chars: Option<usize>,
    pub salvage_tail_chars: Option<usize>,
    pub repetition_warmup_chars: Option<usize>,
}

/// Optional per-role `ReasoningEffort` overrides (`probe`, `focus`, `synthesizer`, `wrapup`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleEffortOverrides {
    pub probe: Option<ReasoningEffort>,
    pub focus: Option<ReasoningEffort>,
    pub synthesizer: Option<ReasoningEffort>,
    pub wrapup: Option<ReasoningEffort>,
}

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
    /// Optional native gateway thinking / effort wire mapping override.
    pub gateway_thinking_mode: Option<GatewayThinkingMode>,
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
}
