//! Data-driven model inference override resolution (`ModelInferenceOverride` -> runtime
//! `FrontierInferenceProfiles`, `GenaiProviderConfig` wire overrides, `ReasoningPhaseGuardConfig`,
//! and `Synthesizer` reasoning effort) with zero hardcoded model-name branches in Rust.

use qioqio_core::ReasoningEffort;
use qioqio_llm::{
    AnthropicEffortRelayMode, ModelWireOverride, ReasoningGuardModelOverride,
    ReasoningPhaseGuardConfig,
};
use qioqio_plugins::m11_multi_agent_orchestrator::FrontierInferenceProfiles;
use qioqio_profiles::{GatewayThinkingMode, ProfileConfig, select_model_override};

use super::llm_chain::resolve_env_llm_chain;
use super::timeout_scale::{effective_reasoning_phase_guard_config, scale_u64, timeout_scale};

fn map_gateway_mode(mode: GatewayThinkingMode) -> AnthropicEffortRelayMode {
    match mode {
        GatewayThinkingMode::AdapterDefault => AnthropicEffortRelayMode::AdapterDefault,
        GatewayThinkingMode::AnthropicOutputConfigEffort => {
            AnthropicEffortRelayMode::OutputConfigEffort
        }
    }
}

/// Resolves the active model identifier for `role`, taking live `QIOQIO_LLM_MODEL` env chains
/// into account before falling back to role bindings and `profile.model.default_model`.
pub(crate) fn effective_active_model_for_role(profile: &ProfileConfig, role: &str) -> String {
    if let Some(chain) = resolve_env_llm_chain() {
        return chain.primary().model.clone();
    }
    profile
        .roles
        .get(role)
        .and_then(|r| r.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| {
            (role == "worker")
                .then(|| profile.model.classifier_model.clone())
                .flatten()
                .filter(|m| !m.trim().is_empty())
        })
        .unwrap_or_else(|| profile.model.default_model.clone())
}

/// Builds per-model wire overrides (`min_reasoning_effort`, `anthropic_effort_relay`) for
/// [`qioqio_llm::GenaiProviderConfig`] strictly from `profile.model.model_overrides`.
pub(crate) fn build_model_wire_overrides(profile: &ProfileConfig) -> Vec<ModelWireOverride> {
    profile
        .model
        .model_overrides
        .iter()
        .map(|rule| ModelWireOverride {
            model_pattern: rule.model_pattern.clone(),
            min_reasoning_effort: rule.min_effort_floor,
            anthropic_effort_relay: rule.gateway_thinking_mode.map(map_gateway_mode),
        })
        .collect()
}

/// Resolves per-role [`FrontierInferenceProfiles`] (`probe`, `focus`, `wrapup`) for `model_id`
/// using the most specific matching [`qioqio_profiles::ModelInferenceOverride`].
pub(crate) fn resolve_frontier_inference_profiles(
    profile: &ProfileConfig,
    model_id: &str,
) -> FrontierInferenceProfiles {
    let mut profiles = FrontierInferenceProfiles::default();
    if let Some(rule) = select_model_override(&profile.model.model_overrides, model_id) {
        if let Some(eff) = rule.role_efforts.probe {
            profiles.probe.reasoning_effort = eff;
        }
        if let Some(eff) = rule.role_efforts.focus {
            profiles.focus.reasoning_effort = eff;
        }
        if let Some(eff) = rule.role_efforts.wrapup {
            profiles.wrapup.reasoning_effort = eff;
        }
    }
    profiles
}

/// Resolves an optional `synthesizer` role [`ReasoningEffort`] override for `model_id`.
pub(crate) fn resolve_synthesizer_effort_override(
    profile: &ProfileConfig,
    model_id: &str,
) -> Option<ReasoningEffort> {
    select_model_override(&profile.model.model_overrides, model_id)
        .and_then(|rule| rule.role_efforts.synthesizer)
}

/// Builds [`ReasoningPhaseGuardConfig`] combining base defaults, `QIOQIO_TIMEOUT_SCALE` / env
/// overrides, and data-driven per-model rules from `profile.model.model_overrides`.
#[cfg(test)]
pub(crate) fn effective_reasoning_phase_guard_config_for_profile(
    profile: &ProfileConfig,
) -> ReasoningPhaseGuardConfig {
    effective_reasoning_phase_guard_config_for_profile_with_prohibitions(profile, &[])
}

/// Same as [`effective_reasoning_phase_guard_config_for_profile`] while attaching skill-declared
/// `prohibitions.on_reasoning_guard` entries (falling back to the generic default when empty).
pub(crate) fn effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
    profile: &ProfileConfig,
    prohibitions: &[String],
) -> ReasoningPhaseGuardConfig {
    let mut cfg = effective_reasoning_phase_guard_config();
    cfg.prohibitions = prohibitions.to_vec();
    let scale = timeout_scale();
    cfg.model_overrides = profile
        .model
        .model_overrides
        .iter()
        .filter_map(|rule| {
            let guard = rule.reasoning_guard.as_ref()?;
            let scale_opt = |secs: Option<u64>, floor: u64| {
                secs.map(|s| if s == 0 { 0 } else { scale_u64(s, scale, floor) })
            };
            Some(ReasoningGuardModelOverride {
                model_pattern: rule.model_pattern.clone(),
                enabled: guard.enabled,
                probe_max_reasoning_chars: guard.probe.and_then(|t| t.max_reasoning_chars),
                probe_max_reasoning_secs: scale_opt(
                    guard.probe.and_then(|t| t.max_reasoning_secs),
                    15,
                ),
                focus_max_reasoning_chars: guard.focus.and_then(|t| t.max_reasoning_chars),
                focus_max_reasoning_secs: scale_opt(
                    guard.focus.and_then(|t| t.max_reasoning_secs),
                    30,
                ),
                wrapup_max_reasoning_chars: guard.wrapup.and_then(|t| t.max_reasoning_chars),
                wrapup_max_reasoning_secs: scale_opt(
                    guard.wrapup.and_then(|t| t.max_reasoning_secs),
                    15,
                ),
                salvage_head_chars: guard.salvage_head_chars,
                salvage_tail_chars: guard.salvage_tail_chars,
                repetition_warmup_chars: guard.repetition_warmup_chars,
            })
        })
        .collect();
    cfg
}
