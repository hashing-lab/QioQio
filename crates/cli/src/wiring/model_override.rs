//! Data-driven model inference override resolution (`ModelInferenceOverride` -> runtime
//! `FrontierInferenceProfiles`, `GenaiProviderConfig` wire overrides, `ReasoningPhaseGuardConfig`,
//! and `Synthesizer` reasoning effort) with zero hardcoded model-name branches in Rust.

use qioqio_core::ReasoningEffort;
use qioqio_llm::{
    AnthropicEffortRelayMode, EffortDownshiftOverride,
    MinEffortFloorScope as LlmMinEffortFloorScope, ModelWireOverride, ReasoningGuardModelOverride,
    ReasoningPhaseGuardConfig, ReasoningPhaseLimits, ReasoningSupervisorOverride,
    RoleBudgetTokens, SpinDetectorMode, SpinDetectorOverride,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    EffortPolicyConfig, FrontierInferenceProfiles, ReasoningPacingConfig, RoleEffortPolicy,
    WatermarkUnit as PacingWatermarkUnit,
};
use qioqio_profiles::{
    EffortDownshiftOverrideSpec, GatewayThinkingMode,
    MinEffortFloorScope as ProfileMinEffortFloorScope, ProfileConfig,
    ReasoningSupervisorOverrideSpec, RoleBudgetTokensOverride, SpinDetectorOverrideSpec, SpinMode,
    WatermarkUnit as ProfileWatermarkUnit, resolve_merged_model_override,
};

use super::llm_chain::{resolve_env_llm_chain, resolve_supervisor_env_llm_chain};
use super::timeout_scale::{
    effective_interactive_reasoning_phase_guard_config, effective_reasoning_phase_guard_config,
    scale_u64, timeout_scale,
};

fn map_gateway_mode(mode: GatewayThinkingMode) -> AnthropicEffortRelayMode {
    match mode {
        GatewayThinkingMode::AdapterDefault => AnthropicEffortRelayMode::AdapterDefault,
        GatewayThinkingMode::AnthropicOutputConfigEffort => {
            AnthropicEffortRelayMode::OutputConfigEffort
        }
    }
}

fn map_floor_scope(scope: ProfileMinEffortFloorScope) -> LlmMinEffortFloorScope {
    match scope {
        ProfileMinEffortFloorScope::All => LlmMinEffortFloorScope::All,
        ProfileMinEffortFloorScope::ToolTurns => LlmMinEffortFloorScope::ToolTurns,
    }
}

fn map_budget_tokens(spec: RoleBudgetTokensOverride) -> RoleBudgetTokens {
    RoleBudgetTokens {
        probe: spec.probe,
        focus: spec.focus,
        wrapup: spec.wrapup,
        synthesizer: spec.synthesizer,
    }
}

fn map_spin_mode(mode: SpinMode) -> SpinDetectorMode {
    match mode {
        SpinMode::Off => SpinDetectorMode::Off,
        SpinMode::Shadow => SpinDetectorMode::Shadow,
        SpinMode::Enforce => SpinDetectorMode::Enforce,
    }
}

fn map_spin_override(spec: &SpinDetectorOverrideSpec) -> SpinDetectorOverride {
    let pct_to_ratio = |pct: u8| f32::from(pct.min(100)) / 100.0;
    SpinDetectorOverride {
        mode: spec.mode.map(map_spin_mode),
        warmup_chars: spec.warmup_chars,
        window_chars: spec.window_chars,
        consecutive_windows: spec.consecutive_windows,
        symbolic_density_min: spec.symbolic_density_min_pct.map(pct_to_ratio),
        novelty_ratio_min: spec.novelty_ratio_min_pct.map(pct_to_ratio),
        context_echo_max: spec.context_echo_max_pct.map(pct_to_ratio),
        min_cap_chars: spec.min_cap_chars,
        cap_shrink_factor: None,
        symbolic_density_mode: spec.symbolic_density_mode.map(map_spin_mode),
        symbolic_density_max_cap_chars: spec.symbolic_density_max_cap_chars,
        backtrack_per_kchars_min: spec.backtrack_per_kchars_min.map(f32::from),
        backtrack_churn_mode: spec.backtrack_churn_mode.map(map_spin_mode),
        backtrack_churn_max_cap_chars: spec.backtrack_churn_max_cap_chars,
        novelty_saturation_mode: None,
    }
}

fn map_effort_downshift_override(spec: &EffortDownshiftOverrideSpec) -> EffortDownshiftOverride {
    EffortDownshiftOverride {
        watermark_chars: spec.watermark_chars,
        watermark_turns: spec.watermark_turns,
        salvage_turns: spec.salvage_turns,
        clear_below_pct: spec.clear_below_pct,
    }
}

fn map_supervisor_override(spec: &ReasoningSupervisorOverrideSpec) -> ReasoningSupervisorOverride {
    ReasoningSupervisorOverride {
        enabled: spec.enabled,
        probe_check_chars: spec.probe_check_chars,
        focus_check_chars: spec.focus_check_chars,
        synthesizer_check_chars: spec.synthesizer_check_chars,
        wrapup_check_chars: spec.wrapup_check_chars,
        recheck_interval_chars: spec.recheck_interval_chars,
        max_checks: spec.max_checks,
        early_spin_check_chars: spec.early_spin_check_chars,
        snapshot_head_chars: spec.snapshot_head_chars,
        snapshot_tail_chars: spec.snapshot_tail_chars,
        timeout_secs: spec.timeout_secs,
        max_tokens: spec.max_tokens,
        model: spec.model.clone(),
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

/// Builds per-model wire overrides (`min_reasoning_effort`, `min_effort_floor_scope`,
/// `anthropic_effort_relay`, and optional per-role `thinking_budget_tokens`) for
/// [`qioqio_llm::GenaiProviderConfig`] strictly from `profile.model.model_overrides`.
pub(crate) fn build_model_wire_overrides(profile: &ProfileConfig) -> Vec<ModelWireOverride> {
    profile
        .model
        .model_overrides
        .iter()
        .map(|rule| ModelWireOverride {
            model_pattern: rule.model_pattern.clone(),
            min_reasoning_effort: rule.min_effort_floor,
            max_reasoning_effort: rule.max_effort_ceiling,
            min_effort_floor_scope: rule.min_effort_floor_scope.map(map_floor_scope),
            anthropic_effort_relay: rule.gateway_thinking_mode.map(map_gateway_mode),
            thinking_budget_tokens: rule
                .effort_policy
                .as_ref()
                .and_then(|p| p.thinking_budget_tokens)
                .map(map_budget_tokens)
                .filter(|b| !b.is_empty()),
        })
        .collect()
}

/// Resolves per-role [`FrontierInferenceProfiles`] (`probe`, `focus`, `wrapup`) for `model_id`
/// by layering all matching [`qioqio_profiles::ModelInferenceOverride`] entries from least to
/// most specific.
pub(crate) fn resolve_frontier_inference_profiles(
    profile: &ProfileConfig,
    model_id: &str,
) -> FrontierInferenceProfiles {
    let mut profiles = FrontierInferenceProfiles::default();
    if let Some(rule) = resolve_merged_model_override(&profile.model.model_overrides, model_id) {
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

/// Resolved per-gear inference settings for the stateless Synthesizer (`Incremental` vs `DeepReplan`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SynthesizerGearInferenceProfile {
    pub effort: Option<ReasoningEffort>,
    pub budget_tokens: Option<u32>,
    pub guard_limits: Option<ReasoningPhaseLimits>,
}

/// Pair of resolved incremental and deep-replan Synthesizer inference profiles for `model_id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SynthesizerGearProfiles {
    pub incremental: SynthesizerGearInferenceProfile,
    pub deep: SynthesizerGearInferenceProfile,
}

/// Resolves an optional `synthesizer` role [`ReasoningEffort`] override for `model_id`.
pub(crate) fn resolve_synthesizer_effort_override(
    profile: &ProfileConfig,
    model_id: &str,
) -> Option<ReasoningEffort> {
    resolve_merged_model_override(&profile.model.model_overrides, model_id)
        .and_then(|rule| rule.role_efforts.synthesizer)
}

/// Resolves both `Incremental` (`synthesizer`) and `DeepReplan` (`synthesizer_deep`, falling back
/// to `synthesizer`) Synthesizer inference profiles for `model_id`.
pub(crate) fn resolve_synthesizer_gear_profiles(
    profile: &ProfileConfig,
    model_id: &str,
) -> SynthesizerGearProfiles {
    let Some(rule) = resolve_merged_model_override(&profile.model.model_overrides, model_id) else {
        return SynthesizerGearProfiles::default();
    };
    let scale = timeout_scale();
    let resolve_tier = |tier_override: Option<qioqio_profiles::ReasoningGuardTierOverride>,
                        fallback: Option<ReasoningPhaseLimits>| {
        tier_override.map(|t| {
            let base = fallback.unwrap_or(ReasoningPhaseLimits {
                max_reasoning_chars: 0,
                max_reasoning_secs: 0,
            });
            ReasoningPhaseLimits {
                max_reasoning_chars: t.max_reasoning_chars.unwrap_or(base.max_reasoning_chars),
                max_reasoning_secs: t
                    .max_reasoning_secs
                    .map(|s| if s == 0 { 0 } else { scale_u64(s, scale, 15) })
                    .unwrap_or(base.max_reasoning_secs),
            }
        })
    };
    let budgets = rule
        .effort_policy
        .as_ref()
        .and_then(|ep| ep.thinking_budget_tokens);
    let guard = rule.reasoning_guard.as_ref();
    let inc_limits = resolve_tier(guard.and_then(|g| g.synthesizer), None);
    let deep_limits = resolve_tier(guard.and_then(|g| g.synthesizer_deep), inc_limits).or(inc_limits);

    let inc_effort = rule.role_efforts.synthesizer;
    let deep_effort = rule.role_efforts.synthesizer_deep.or(inc_effort);
    let inc_budget = budgets.and_then(|b| b.synthesizer).filter(|&b| b > 0);
    let deep_budget = budgets
        .and_then(|b| b.synthesizer_deep)
        .filter(|&b| b > 0)
        .or(inc_budget);

    SynthesizerGearProfiles {
        incremental: SynthesizerGearInferenceProfile {
            effort: inc_effort,
            budget_tokens: inc_budget,
            guard_limits: inc_limits,
        },
        deep: SynthesizerGearInferenceProfile {
            effort: deep_effort,
            budget_tokens: deep_budget,
            guard_limits: deep_limits,
        },
    }
}

/// Resolves per-worker [`EffortPolicyConfig`] (role efforts, Focus stagnation escalation with
/// hysteresis, malformed-tool self-healing, and optional `thinking_budget_tokens`) for `model_id`.
/// Returns D9 all-disabled defaults when no override matches.
pub(crate) fn resolve_effort_policy(
    profile: &ProfileConfig,
    model_id: &str,
) -> EffortPolicyConfig {
    let mut cfg = EffortPolicyConfig::default();
    let Some(rule) = resolve_merged_model_override(&profile.model.model_overrides, model_id) else {
        return cfg;
    };
    cfg.role_efforts = RoleEffortPolicy {
        probe: rule.role_efforts.probe,
        focus: rule.role_efforts.focus,
        wrapup: rule.role_efforts.wrapup,
        synthesizer: rule.role_efforts.synthesizer,
    };
    if let Some(ep) = &rule.effort_policy {
        if let Some(steps) = ep.focus_escalate_after_distinct_steps {
            cfg.focus_escalate_after_distinct_steps = steps;
        }
        if let Some(to) = ep.focus_escalate_to {
            cfg.focus_escalate_to = to;
        }
        if let Some(hold) = ep.escalation_min_hold_turns {
            cfg.escalation_min_hold_turns = hold;
        }
        if let Some(retry) = ep.malformed_tool_retry {
            cfg.malformed_tool_retry = retry;
        }
        if let Some(sticky) = ep.malformed_tool_sticky_turns {
            cfg.malformed_tool_sticky_turns = sticky;
        }
        if let Some(budgets) = ep.thinking_budget_tokens {
            cfg.thinking_budget_tokens = map_budget_tokens(budgets);
        }
    }
    cfg
}

/// Resolves dual-watermark [`ReasoningPacingConfig`] for `model_id`.
/// Per D9, remains disabled (`enabled: false`) unless the matched `ModelInferenceOverride`
/// explicitly declares `[model.model_overrides.reasoning_guard.soft_pacing]`.
pub(crate) fn resolve_reasoning_pacing_config(
    profile: &ProfileConfig,
    model_id: &str,
) -> ReasoningPacingConfig {
    let Some(merged) = resolve_merged_model_override(&profile.model.model_overrides, model_id)
    else {
        return ReasoningPacingConfig::default();
    };
    let Some(sp) = merged
        .reasoning_guard
        .as_ref()
        .and_then(|guard| guard.soft_pacing.as_ref())
    else {
        return ReasoningPacingConfig::default();
    };
    let scale = timeout_scale();
    let mut cfg = ReasoningPacingConfig {
        enabled: true,
        cold_start_anchor: sp.cold_start_anchor.unwrap_or(false),
        ..ReasoningPacingConfig::default()
    };
    if let Some(chars) = sp.probe_chars {
        cfg.probe_soft_chars = chars;
    }
    if let Some(secs) = sp.probe_secs {
        cfg.probe_soft_secs = if secs == 0 { 0 } else { scale_u64(secs, scale, 10) };
    }
    if let Some(chars) = sp.focus_chars {
        cfg.focus_soft_chars = chars;
    }
    if let Some(secs) = sp.focus_secs {
        cfg.focus_soft_secs = if secs == 0 { 0 } else { scale_u64(secs, scale, 15) };
    }
    if let Some(unit) = sp.watermark_unit {
        cfg.watermark_unit = match unit {
            ProfileWatermarkUnit::Chars => PacingWatermarkUnit::Chars,
            ProfileWatermarkUnit::EstTokens => PacingWatermarkUnit::EstTokens,
        };
    }
    if let Some(alpha_pct) = sp.ema_alpha_pct {
        cfg.ema_alpha = f64::from(alpha_pct.clamp(1, 100)) / 100.0;
    }
    if let Some(ttl) = sp.soft_imprint_ttl_turns {
        cfg.soft_imprint_ttl_turns = ttl;
    }
    if let Some(pct) = sp.hysteresis_clear_pct {
        cfg.hysteresis_clear_pct = u32::from(pct.min(100));
    }
    if let Some(turns) = sp.hysteresis_clear_turns {
        cfg.hysteresis_clear_turns = turns;
    }
    cfg
}

/// Builds [`ReasoningPhaseGuardConfig`] combining base defaults, `QIOQIO_TIMEOUT_SCALE` / env
/// overrides, and data-driven per-model rules from `profile.model.model_overrides`.
#[cfg(test)]
pub(crate) fn effective_reasoning_phase_guard_config_for_profile(
    profile: &ProfileConfig,
) -> ReasoningPhaseGuardConfig {
    effective_reasoning_phase_guard_config_for_profile_with_prohibitions(profile, &[])
}

fn apply_profile_reasoning_guard_overrides(
    cfg: &mut ReasoningPhaseGuardConfig,
    profile: &ProfileConfig,
    prohibitions: &[String],
) {
    cfg.prohibitions = prohibitions.to_vec();
    if let Some(sup_chain) = resolve_supervisor_env_llm_chain() {
        cfg.supervisor.model = Some(sup_chain.primary().model.clone());
    }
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
                synthesizer_max_reasoning_chars: guard
                    .synthesizer
                    .and_then(|t| t.max_reasoning_chars),
                synthesizer_max_reasoning_secs: scale_opt(
                    guard.synthesizer.and_then(|t| t.max_reasoning_secs),
                    30,
                ),
                salvage_head_chars: guard.salvage_head_chars,
                salvage_tail_chars: guard.salvage_tail_chars,
                repetition_warmup_chars: guard.repetition_warmup_chars,
                spin: guard.spin.as_ref().map(map_spin_override),
                supervisor: guard.supervisor.as_ref().map(map_supervisor_override),
                effort_downshift: guard
                    .effort_downshift
                    .as_ref()
                    .map(map_effort_downshift_override),
            })
        })
        .collect();
}

/// Same as [`effective_reasoning_phase_guard_config_for_profile`] while attaching skill-declared
/// `prohibitions.on_reasoning_guard` entries (falling back to the generic default when empty).
pub(crate) fn effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
    profile: &ProfileConfig,
    prohibitions: &[String],
) -> ReasoningPhaseGuardConfig {
    let mut cfg = effective_reasoning_phase_guard_config();
    apply_profile_reasoning_guard_overrides(&mut cfg, profile, prohibitions);
    cfg
}

/// Builds interactive-session [`ReasoningPhaseGuardConfig`]: leaves normal deep thinking
/// unbounded by default while guarding against repetitive reasoning collapse, and still layering
/// explicit profile `model_overrides.reasoning_guard` rules when present.
pub(crate) fn effective_interactive_reasoning_guard_config_for_profile(
    profile: &ProfileConfig,
) -> ReasoningPhaseGuardConfig {
    let mut cfg = effective_interactive_reasoning_phase_guard_config();
    apply_profile_reasoning_guard_overrides(&mut cfg, profile, &[]);
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_llm::{GenaiProviderConfig, ReasoningGuardTier};
    use qioqio_profiles::{
        EffortPolicyOverride, ModelInferenceOverride, ReasoningGuardOverride,
        ReasoningGuardTierOverride, RoleEffortOverrides,
    };

    #[test]
    fn model_override_wires_floor_scope_budget_tokens_and_guard_tiers() {
        let mut profile = ProfileConfig::default();
        profile.model.model_overrides = vec![
            ModelInferenceOverride {
                model_pattern: "family-x*".to_owned(),
                role_efforts: RoleEffortOverrides {
                    probe: Some(ReasoningEffort::Medium),
                    focus: Some(ReasoningEffort::Medium),
                    wrapup: Some(ReasoningEffort::Low),
                    synthesizer: Some(ReasoningEffort::High),
                    synthesizer_deep: None,
                },
                min_effort_floor: Some(ReasoningEffort::Medium),
                max_effort_ceiling: None,
                min_effort_floor_scope: Some(ProfileMinEffortFloorScope::ToolTurns),
                gateway_thinking_mode: Some(GatewayThinkingMode::AnthropicOutputConfigEffort),
                effort_policy: Some(EffortPolicyOverride {
                    thinking_budget_tokens: Some(RoleBudgetTokensOverride {
                        wrapup: Some(1024),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                reasoning_guard: Some(ReasoningGuardOverride {
                    enabled: Some(true),
                    probe: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(9_000),
                        max_reasoning_secs: Some(60),
                    }),
                    focus: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(18_000),
                        max_reasoning_secs: Some(120),
                    }),
                    wrapup: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(4_000),
                        max_reasoning_secs: Some(30),
                    }),
                    synthesizer: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(28_000),
                        max_reasoning_secs: Some(150),
                    }),
                    ..Default::default()
                }),
            },
            ModelInferenceOverride {
                model_pattern: "family-y*".to_owned(),
                min_effort_floor: Some(ReasoningEffort::High),
                reasoning_guard: Some(ReasoningGuardOverride {
                    focus: Some(ReasoningGuardTierOverride {
                        max_reasoning_chars: Some(22_000),
                        max_reasoning_secs: Some(110),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];

        let wire_cfg = GenaiProviderConfig::new("custom")
            .with_model_wire_overrides(build_model_wire_overrides(&profile));
        let x_wire = wire_cfg.resolve_wire_settings("anthropic::family-x-pro");
        assert_eq!(x_wire.min_reasoning_effort, Some(ReasoningEffort::Medium));
        assert_eq!(
            x_wire.min_effort_floor_scope,
            LlmMinEffortFloorScope::ToolTurns
        );
        assert_eq!(
            x_wire.anthropic_effort_relay,
            AnthropicEffortRelayMode::OutputConfigEffort
        );
        assert_eq!(
            x_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::WrapUp)),
            Some(1024)
        );
        assert_eq!(
            x_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::Probe)),
            None
        );

        let y_wire = wire_cfg.resolve_wire_settings("family-y-fast");
        assert_eq!(y_wire.min_reasoning_effort, Some(ReasoningEffort::High));
        assert_eq!(y_wire.min_effort_floor_scope, LlmMinEffortFloorScope::All);
        assert_eq!(y_wire.thinking_budget_tokens, None);

        let guard_cfg = effective_reasoning_phase_guard_config_for_profile(&profile);
        let x_guard = guard_cfg.effective_for_model("anthropic::family-x-pro");
        assert_eq!(
            x_guard.limits_for(ReasoningGuardTier::WrapUp).max_reasoning_chars,
            4_000
        );
        assert_eq!(
            x_guard
                .limits_for(ReasoningGuardTier::Synthesizer)
                .max_reasoning_chars,
            28_000
        );

        // When synthesizer limits are unspecified, it cleanly inherits the focus budget.
        let y_guard = guard_cfg.effective_for_model("family-y-fast");
        assert_eq!(
            y_guard.limits_for(ReasoningGuardTier::Synthesizer),
            y_guard.limits_for(ReasoningGuardTier::Focus)
        );
        assert_eq!(
            y_guard
                .limits_for(ReasoningGuardTier::Synthesizer)
                .max_reasoning_chars,
            22_000
        );
        // Unspecified spin override preserves D9 default (Off).
        assert_eq!(y_guard.spin.mode, SpinDetectorMode::Off);
    }

    #[test]
    fn model_override_wires_reasoning_guard_spin_fields() {
        let mut profile = ProfileConfig::default();
        profile.model.model_overrides = vec![
            ModelInferenceOverride {
                model_pattern: "family-spin-shadow*".to_owned(),
                reasoning_guard: Some(ReasoningGuardOverride {
                    spin: Some(SpinDetectorOverrideSpec {
                        mode: Some(SpinMode::Shadow),
                        warmup_chars: Some(2_800),
                        window_chars: Some(640),
                        consecutive_windows: Some(3),
                        symbolic_density_min_pct: Some(40),
                        novelty_ratio_min_pct: Some(25),
                        context_echo_max_pct: Some(50),
                        min_cap_chars: Some(4_200),
                        symbolic_density_mode: None,
                        symbolic_density_max_cap_chars: None,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ModelInferenceOverride {
                model_pattern: "family-spin-enforce*".to_owned(),
                reasoning_guard: Some(ReasoningGuardOverride {
                    spin: Some(SpinDetectorOverrideSpec {
                        mode: Some(SpinMode::Enforce),
                        symbolic_density_min_pct: Some(120), // clamped to 1.0
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];

        let guard_cfg = effective_reasoning_phase_guard_config_for_profile(&profile);
        let shadow = guard_cfg.effective_for_model("anthropic::family-spin-shadow-v1");
        assert_eq!(shadow.spin.mode, SpinDetectorMode::Shadow);
        assert_eq!(shadow.spin.warmup_chars, 2_800);
        assert_eq!(shadow.spin.window_chars, 640);
        assert_eq!(shadow.spin.consecutive_windows, 3);
        assert!((shadow.spin.symbolic_density_min - 0.40).abs() < 1e-6);
        assert!((shadow.spin.novelty_ratio_min - 0.25).abs() < 1e-6);
        assert!((shadow.spin.context_echo_max - 0.50).abs() < 1e-6);
        assert_eq!(shadow.spin.min_cap_chars, 4_200);

        let enforce = guard_cfg.effective_for_model("family-spin-enforce-v2");
        assert_eq!(enforce.spin.mode, SpinDetectorMode::Enforce);
        assert!((enforce.spin.symbolic_density_min - 1.0).abs() < 1e-6);

        let unmatched = guard_cfg.effective_for_model("other-model");
        assert_eq!(unmatched.spin.mode, SpinDetectorMode::Off);
    }

    #[test]
    fn cyber_session_profile_loads_v3_reasoning_governance_with_d9_isolation() {
        let profiles_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("profiles");
        let profile = qioqio_profiles::ProfileLoader::from_profiles_dir(
            &profiles_dir,
            None,
            Some("cyber-session"),
            None,
        )
        .expect("cyber-session.toml must pass deny_unknown_fields and validation");

        // Matched glm-5* model receives full opt-in reasoning governance & two-gear Synthesizer.
        let wire_cfg = GenaiProviderConfig::new("custom")
            .with_model_wire_overrides(build_model_wire_overrides(&profile));
        let glm_wire = wire_cfg.resolve_wire_settings("anthropic::glm-5.3");
        assert_eq!(glm_wire.min_reasoning_effort, Some(ReasoningEffort::Medium));
        assert_eq!(glm_wire.max_reasoning_effort, Some(ReasoningEffort::High));
        assert_eq!(
            glm_wire.min_effort_floor_scope,
            LlmMinEffortFloorScope::ToolTurns
        );
        assert_eq!(
            glm_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::Probe)),
            Some(10240)
        );
        assert_eq!(
            glm_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::Focus)),
            Some(16384)
        );
        assert_eq!(
            glm_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::WrapUp)),
            Some(1024)
        );
        assert_eq!(
            glm_wire
                .thinking_budget_tokens
                .and_then(|b| b.for_tier(ReasoningGuardTier::Synthesizer)),
            Some(2048)
        );

        let ep = resolve_effort_policy(&profile, "anthropic::glm-5.3");
        assert_eq!(ep.role_efforts.probe, Some(ReasoningEffort::Medium));
        assert_eq!(ep.role_efforts.focus, Some(ReasoningEffort::Medium));
        assert_eq!(ep.role_efforts.wrapup, Some(ReasoningEffort::Low));
        assert_eq!(ep.role_efforts.synthesizer, Some(ReasoningEffort::Medium));
        assert_eq!(ep.focus_escalate_after_distinct_steps, 4);
        assert_eq!(ep.focus_escalate_to, ReasoningEffort::High);
        assert_eq!(ep.escalation_min_hold_turns, 3);
        assert_eq!(ep.malformed_tool_retry, 1);
        assert_eq!(ep.malformed_tool_sticky_turns, 2);

        let synth_gears = resolve_synthesizer_gear_profiles(&profile, "anthropic::glm-5.3");
        assert_eq!(synth_gears.incremental.effort, Some(ReasoningEffort::Medium));
        assert_eq!(synth_gears.incremental.budget_tokens, Some(2048));
        assert_eq!(
            synth_gears
                .incremental
                .guard_limits
                .map(|l| (l.max_reasoning_chars, l.max_reasoning_secs)),
            Some((100_000, 0))
        );
        assert_eq!(synth_gears.deep.effort, Some(ReasoningEffort::High));
        assert_eq!(synth_gears.deep.budget_tokens, Some(5120));
        assert_eq!(
            synth_gears
                .deep
                .guard_limits
                .map(|l| (l.max_reasoning_chars, l.max_reasoning_secs)),
            Some((120_000, 0))
        );

        let pacing = resolve_reasoning_pacing_config(&profile, "anthropic::glm-5.3");
        assert!(pacing.enabled);
        assert!(!pacing.cold_start_anchor);
        assert_eq!(pacing.probe_soft_chars, 8_000);
        assert_eq!(pacing.probe_soft_secs, 0);
        assert_eq!(pacing.focus_soft_chars, 12_000);
        assert_eq!(pacing.focus_soft_secs, 0);
        assert_eq!(pacing.soft_imprint_ttl_turns, 2);
        assert_eq!(pacing.hysteresis_clear_pct, 60);
        assert_eq!(pacing.hysteresis_clear_turns, 2);

        let guard_cfg = effective_reasoning_phase_guard_config_for_profile(&profile);
        let glm_guard = guard_cfg.effective_for_model("anthropic::glm-5.3");
        assert_eq!(
            glm_guard.limits_for(ReasoningGuardTier::WrapUp).max_reasoning_chars,
            24_000
        );
        assert_eq!(
            glm_guard.limits_for(ReasoningGuardTier::WrapUp).max_reasoning_secs,
            0
        );
        assert_eq!(
            glm_guard
                .limits_for(ReasoningGuardTier::Synthesizer)
                .max_reasoning_chars,
            100_000
        );
        assert_eq!(glm_guard.salvage_tail_chars, 3_600);
        assert!(glm_guard.supervisor.enabled);
        assert_eq!(glm_guard.supervisor.probe_check_chars, 16_000);
        assert_eq!(glm_guard.supervisor.focus_check_chars, 24_000);
        assert_eq!(glm_guard.supervisor.synthesizer_check_chars, 24_000);
        assert_eq!(glm_guard.supervisor.wrapup_check_chars, 8_000);
        assert_eq!(glm_guard.supervisor.early_spin_check_chars, 6_000);
        assert_eq!(glm_guard.supervisor.max_checks, 6);
        assert_eq!(glm_guard.supervisor.timeout_secs, 25);
        assert_eq!(glm_guard.supervisor.max_tokens, 2_048);
        assert_eq!(glm_guard.spin.mode, SpinDetectorMode::Shadow);
        assert_eq!(
            glm_guard.spin.symbolic_density_mode,
            Some(SpinDetectorMode::Enforce)
        );
        assert_eq!(glm_guard.spin.symbolic_density_max_cap_chars, Some(4_500));
        assert_eq!(glm_guard.spin.warmup_chars, 2_500);

        // DeepSeek models inherit calibrated `deepseek*` overrides (enforce spin + tighter caps)
        // WITHOUT GLM-5 vendor wire quirks.
        {
            let wire = wire_cfg.resolve_wire_settings("deepseek-flash");
            assert_eq!(wire.min_reasoning_effort, None);
            assert_eq!(wire.anthropic_effort_relay, AnthropicEffortRelayMode::AdapterDefault);
            assert_eq!(wire.thinking_budget_tokens, None);

            let ds_ep = resolve_effort_policy(&profile, "deepseek-flash");
            assert_eq!(ds_ep.role_efforts.probe, Some(ReasoningEffort::Medium));
            assert_eq!(ds_ep.role_efforts.focus, Some(ReasoningEffort::High));
            assert_eq!(ds_ep.role_efforts.wrapup, Some(ReasoningEffort::Low));
            assert_eq!(ds_ep.focus_escalate_after_distinct_steps, 3);

            let ds_guard = guard_cfg.effective_for_model("deepseek-flash");
            assert_eq!(
                ds_guard.limits_for(ReasoningGuardTier::Probe).max_reasoning_chars,
                32_000
            );
            assert_eq!(
                ds_guard.limits_for(ReasoningGuardTier::Focus).max_reasoning_chars,
                48_000
            );
            assert_eq!(ds_guard.spin.mode, SpinDetectorMode::Enforce);
            assert_eq!(ds_guard.spin.symbolic_density_mode, Some(SpinDetectorMode::Enforce));
        }

        // Other non-GLM / non-DeepSeek models inherit universal `*` baseline governance cleanly.
        {
            let model = "claude-sonnet-4-5";
            let wire = wire_cfg.resolve_wire_settings(model);
            assert_eq!(wire.min_reasoning_effort, None);
            assert_eq!(wire.anthropic_effort_relay, AnthropicEffortRelayMode::AdapterDefault);
            assert_eq!(wire.thinking_budget_tokens, None);

            let other_ep = resolve_effort_policy(&profile, model);
            assert_eq!(other_ep.role_efforts.probe, Some(ReasoningEffort::Medium));
            assert_eq!(other_ep.role_efforts.wrapup, Some(ReasoningEffort::Low));
            assert_eq!(other_ep.focus_escalate_after_distinct_steps, 4);
            assert_eq!(other_ep.malformed_tool_retry, 1);

            let other_pacing = resolve_reasoning_pacing_config(&profile, model);
            assert!(other_pacing.enabled);
            assert!(!other_pacing.cold_start_anchor);

            let other_guard = guard_cfg.effective_for_model(model);
            assert!(other_guard.supervisor.enabled);
            assert_eq!(other_guard.supervisor.probe_check_chars, 16_000);
            assert_eq!(other_guard.spin.mode, SpinDetectorMode::Shadow);
            assert_eq!(other_guard.spin.symbolic_density_mode, None);
        }

        // Profiles without `*` overrides preserve D9 default-OFF isolation for unmatched models.
        let bare = ProfileConfig::default();
        assert_eq!(resolve_effort_policy(&bare, "claude-sonnet-4-5").focus_escalate_after_distinct_steps, 0);
        assert!(!resolve_reasoning_pacing_config(&bare, "claude-sonnet-4-5").enabled);
    }

    #[test]
    fn cyber_radix_profile_enables_effort_downshift_s5_backtrack_supervisor_and_python_repl() {
        let profiles_dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
        let profile = qioqio_profiles::ProfileLoader::from_profiles_dir(
            &profiles_dir,
            None,
            Some("cyber-radix"),
            None,
        )
        .expect("cyber-radix.toml must pass deny_unknown_fields and validation");

        assert!(profile.sandbox.enable_python_repl);

        let wire_cfg = GenaiProviderConfig::new("anthropic")
            .with_model_wire_overrides(build_model_wire_overrides(&profile));
        let glm_wire = wire_cfg.resolve_wire_settings("glm-5.3");
        assert_eq!(glm_wire.min_reasoning_effort, Some(ReasoningEffort::Low));
        assert_eq!(glm_wire.max_reasoning_effort, Some(ReasoningEffort::High));

        let guard_cfg = effective_reasoning_phase_guard_config_for_profile(&profile);
        let glm_guard = guard_cfg.effective_for_model("glm-5.3");
        assert!(glm_guard.supervisor.enabled);
        assert_eq!(glm_guard.effort_downshift.watermark_chars, 12_000);
        assert_eq!(glm_guard.effort_downshift.watermark_turns, 2);
        assert_eq!(glm_guard.effort_downshift.salvage_turns, 3);
        assert_eq!(glm_guard.effort_downshift.clear_below_pct, 50);
        assert_eq!(glm_guard.spin.backtrack_per_kchars_min, 8.0);
        assert_eq!(
            glm_guard.spin.backtrack_churn_mode,
            Some(SpinDetectorMode::Enforce)
        );
        assert_eq!(glm_guard.spin.backtrack_churn_max_cap_chars, Some(18_000));
    }
}
