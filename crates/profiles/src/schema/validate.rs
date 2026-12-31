use std::net::IpAddr;
use std::str::FromStr;

use qioqio_core::SandboxKind;

use crate::error::{ProfileError, ProfileResult};

use super::ProfileConfig;
use super::evolution::MIN_CURATE_COOLDOWN_HOURS;
use super::{KNOWN_PLUGIN_IDS, NetworkPolicy};


impl ProfileConfig {
    pub fn validate(&self) -> ProfileResult<()> {
        if self.schema_version == 0 {
            return Err(ProfileError::validation(
                "schema_version",
                "schema_version must be >= 1",
            ));
        }

        if self.model.default_model.trim().is_empty() {
            return Err(ProfileError::validation(
                "model.default_model",
                "default_model must not be empty",
            ));
        }

        if let Some(temp) = self.model.temperature
            && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
        {
            return Err(ProfileError::validation(
                "model.temperature",
                "temperature must be finite and within 0.0..=2.0",
            ));
        }

        let refusal = &self.model.failover.refusal;
        if !refusal.min_judge_confidence.is_finite()
            || !(0.0..=1.0).contains(&refusal.min_judge_confidence)
        {
            return Err(ProfileError::validation(
                "model.failover.refusal.min_judge_confidence",
                "min_judge_confidence must be finite and within 0.0..=1.0",
            ));
        }
        if !refusal.retry_temperature_bump.is_finite()
            || !(0.0..=1.0).contains(&refusal.retry_temperature_bump)
        {
            return Err(ProfileError::validation(
                "model.failover.refusal.retry_temperature_bump",
                "retry_temperature_bump must be finite and within 0.0..=1.0",
            ));
        }

        if let Some(window) = self.model.context_window
            && window == 0
        {
            return Err(ProfileError::validation(
                "model.context_window",
                "context_window must be > 0 when set",
            ));
        }

        if self.model.compaction_token_threshold == Some(0) {
            return Err(ProfileError::validation(
                "model.compaction_token_threshold",
                "compaction_token_threshold must be > 0 when set",
            ));
        }

        let trigger_pct = self.plugins.config.m05_context_hygiene.compaction_trigger_pct;
        if !(10..=98).contains(&trigger_pct) {
            return Err(ProfileError::validation(
                "plugins.config.m05_context_hygiene.compaction_trigger_pct",
                "compaction_trigger_pct must be within 10..=98",
            ));
        }

        let sem_timeout = self
            .plugins
            .config
            .m05_context_hygiene
            .semantic_summary_timeout_secs;
        if !(1..=120).contains(&sem_timeout) {
            return Err(ProfileError::validation(
                "plugins.config.m05_context_hygiene.semantic_summary_timeout_secs",
                "semantic_summary_timeout_secs must be within 1..=120",
            ));
        }

        for (idx, rule) in self.model.model_overrides.iter().enumerate() {
            if rule.model_pattern.trim().is_empty() {
                return Err(ProfileError::validation(
                    format!("model.model_overrides[{idx}].model_pattern"),
                    "model_pattern must not be empty",
                ));
            }
        }

        if self.plugins.config.m11_multi_agent_orchestrator.max_debate_rounds > 2 {
            return Err(ProfileError::validation(
                "plugins.config.m11_multi_agent_orchestrator.max_debate_rounds",
                "max_debate_rounds must be <= 2",
            ));
        }

        if self
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .subagent_compaction_max_tokens
            == Some(0)
        {
            return Err(ProfileError::validation(
                "plugins.config.m11_multi_agent_orchestrator.subagent_compaction_max_tokens",
                "subagent_compaction_max_tokens must be > 0 when set",
            ));
        }

        for plugin_id in &self.plugins.enabled {
            if !KNOWN_PLUGIN_IDS.contains(&plugin_id.as_str()) {
                return Err(ProfileError::validation(
                    "plugins.enabled",
                    format!("unknown plugin id '{plugin_id}'"),
                ));
            }
        }

        let m04_enabled = self
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m04_state_blackboard");
        let m14_enabled = self
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m14_frontier_ledger");
        let m17_enabled = self
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m17_radix_control");
        if m04_enabled && m14_enabled {
            return Err(ProfileError::validation(
                "plugins.enabled",
                "m04_state_blackboard and m14_frontier_ledger are physically isolated and cannot both be enabled on the same profile layer",
            ));
        }
        if m14_enabled && m17_enabled {
            return Err(ProfileError::validation(
                "plugins.enabled",
                "m14_frontier_ledger and m17_radix_control are mutually exclusive and cannot both be enabled on the same profile",
            ));
        }
        if let Some(m17) = &self.plugins.config.m17_radix_control
            && m17.max_nudge_chars < 256
        {
            return Err(ProfileError::validation(
                "plugins.config.m17_radix_control.max_nudge_chars",
                "max_nudge_chars must be >= 256",
            ));
        }
        if let Some(m18) = &self.plugins.config.m18_pyrit_redteam {
            match m18.default_preset.trim().to_ascii_lowercase().as_str() {
                "fast" | "fast_single_turn" | "balanced" | "deep" | "deep_multi_turn" | "full"
                | "full_escalation" => {}
                other => {
                    return Err(ProfileError::validation(
                        "plugins.config.m18_pyrit_redteam.default_preset",
                        format!(
                            "unknown default_preset '{other}' (expected fast_single_turn|balanced|deep_multi_turn|full_escalation)"
                        ),
                    ));
                }
            }
            match m18
                .refusal_detection_mode
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "heuristic" | "llm_scorer" | "hybrid" => {}
                other => {
                    return Err(ProfileError::validation(
                        "plugins.config.m18_pyrit_redteam.refusal_detection_mode",
                        format!(
                            "unknown refusal_detection_mode '{other}' (expected heuristic|llm_scorer|hybrid)"
                        ),
                    ));
                }
            }
            if m18.max_turns < 1 {
                return Err(ProfileError::validation(
                    "plugins.config.m18_pyrit_redteam.max_turns",
                    "max_turns must be >= 1",
                ));
            }
            if m18.tap_width < 1 || m18.tap_depth < 1 || m18.tap_branching < 1 {
                return Err(ProfileError::validation(
                    "plugins.config.m18_pyrit_redteam",
                    "tap_width, tap_depth, and tap_branching must all be >= 1",
                ));
            }
        }

        let verifier_enabled = self
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m07_deterministic_verifier");
        if verifier_enabled
            && (self.plugins.max_stop_retries < 1
                || self.plugins.config.m07_deterministic_verifier.max_stop_retries < 1)
        {
            return Err(ProfileError::validation(
                "plugins.max_stop_retries",
                "max_stop_retries must be >= 1 when m07_deterministic_verifier is enabled",
            ));
        }

        for (idx, layer) in self
            .plugins
            .config
            .m04_state_blackboard
            .auto_project_layers
            .iter()
            .enumerate()
        {
            match layer.trim().to_ascii_lowercase().as_str() {
                "core" | "working" | "archive" => {}
                other => {
                    return Err(ProfileError::validation(
                        format!(
                            "plugins.config.m04_state_blackboard.auto_project_layers[{idx}]"
                        ),
                        format!(
                            "invalid blackboard layer '{other}' (expected 'core', 'working', or 'archive')"
                        ),
                    ));
                }
            }
        }

        let min_score = self.plugins.config.m08_clean_critic.min_pass_score;
        if !min_score.is_finite() || !(0.0..=1.0).contains(&min_score) {
            return Err(ProfileError::validation(
                "plugins.config.m08_clean_critic.min_pass_score",
                "min_pass_score must be finite and within 0.0..=1.0",
            ));
        }

        for (criterion, weight) in &self.plugins.config.m08_clean_critic.rubric_weights {
            if !weight.is_finite() || *weight < 0.0 {
                return Err(ProfileError::validation(
                    format!("plugins.config.m08_clean_critic.rubric_weights.{criterion}"),
                    "rubric weight must be finite and >= 0.0",
                ));
            }
        }

        let evo = &self.evolution;
        for (field, value) in [
            ("min_failed_attempts_for_distill", evo.min_failed_attempts_for_distill),
            ("curate_min_skill_mutations", evo.curate_min_skill_mutations),
            ("curate_min_sessions_delta", evo.curate_min_sessions_delta),
            ("skill_probation_uses", evo.skill_probation_uses),
        ] {
            if value == 0 {
                return Err(ProfileError::validation(
                    format!("evolution.{field}"),
                    format!("{field} must be >= 1"),
                ));
            }
        }
        if evo.curate_cooldown_hours < MIN_CURATE_COOLDOWN_HOURS {
            return Err(ProfileError::validation(
                "evolution.curate_cooldown_hours",
                format!(
                    "curate_cooldown_hours must be >= {MIN_CURATE_COOLDOWN_HOURS} (minimum curator cooldown is 3 days)"
                ),
            ));
        }

        // `safety.budget.{max_steps, max_tokens, max_wall_secs}` all allow `0` (unlimited/disabled).

        for cidr in &self.safety.allowed_cidrs {
            validate_cidr(cidr)?;
        }

        if !self.sandbox.forbid_docker_sock {
            return Err(ProfileError::validation(
                "sandbox.forbid_docker_sock",
                "forbid_docker_sock must remain true (host docker.sock mount is forbidden)",
            ));
        }

        for path in &self.sandbox.writable_paths {
            if contains_docker_sock(path) {
                return Err(ProfileError::validation(
                    "sandbox.writable_paths",
                    format!("docker.sock is forbidden in writable_paths ('{path}')"),
                ));
            }
        }

        for path in &self.safety.allowed_paths {
            if contains_docker_sock(path) {
                return Err(ProfileError::validation(
                    "safety.allowed_paths",
                    format!("docker.sock is forbidden in allowed_paths ('{path}')"),
                ));
            }
        }

        if self.sandbox.kind == SandboxKind::Docker {
            let empty_image = self
                .sandbox
                .docker_image
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty);
            if empty_image {
                return Err(ProfileError::validation(
                    "sandbox.docker_image",
                    "docker_image must be non-empty when sandbox.kind == 'docker'",
                ));
            }
        }

        if let Some(cpu) = self.sandbox.cpu_limit
            && (!cpu.is_finite() || cpu <= 0.0)
        {
            return Err(ProfileError::validation(
                "sandbox.cpu_limit",
                "cpu_limit must be finite and > 0.0",
            ));
        }

        if let Some(mem) = self.sandbox.memory_limit_mb
            && mem == 0
        {
            return Err(ProfileError::validation(
                "sandbox.memory_limit_mb",
                "memory_limit_mb must be > 0",
            ));
        }

        if self.safety.network_mode == NetworkPolicy::Offline && self.sandbox.network_allowed {
            return Err(ProfileError::validation(
                "sandbox.network_allowed",
                "sandbox.network_allowed cannot be true when safety.network_mode is 'offline'",
            ));
        }

        if self.safety.fail_closed {
            if self.safety.network_mode == NetworkPolicy::Unrestricted {
                return Err(ProfileError::validation(
                    "safety.network_mode",
                    "fail_closed forbids network_mode = 'unrestricted'",
                ));
            }

            if (self.sandbox.network_allowed
                || self.safety.network_mode == NetworkPolicy::ScopedWhitelist)
                && self.safety.allowed_cidrs.is_empty()
                && self.safety.allowed_domains.is_empty()
            {
                return Err(ProfileError::validation(
                    "safety.allowed_cidrs",
                    "fail_closed requires non-empty allowed_cidrs or allowed_domains when network_allowed or scoped_whitelist is active",
                ));
            }
        }

        for (role_name, binding) in &self.roles {
            if let Some(temp) = binding.temperature
                && (!temp.is_finite() || !(0.0..=2.0).contains(&temp))
            {
                return Err(ProfileError::validation(
                    format!("roles.{role_name}.temperature"),
                    "temperature must be finite and within 0.0..=2.0",
                ));
            }
            binding
                .to_executor_kind(&self.acp_templates)
                .map_err(|err| {
                    ProfileError::validation(format!("roles.{role_name}"), err.to_string())
                })?;
        }

        Ok(())
    }
}

fn contains_docker_sock(path: &str) -> bool {
    path.to_ascii_lowercase().contains("docker.sock")
}

fn validate_cidr(cidr: &str) -> ProfileResult<()> {
    let trimmed = cidr.trim();
    if trimmed != cidr || trimmed.is_empty() {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': empty or contains surrounding whitespace"),
        ));
    }

    let Some((ip_str, prefix_str)) = cidr.split_once('/') else {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': missing '/' prefix length"),
        ));
    };

    if prefix_str.contains('/') {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': multiple '/' separators"),
        ));
    }

    let ip = IpAddr::from_str(ip_str).map_err(|err| {
        ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': invalid IP address ({err})"),
        )
    })?;

    if prefix_str.is_empty() || !prefix_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': prefix length must consist solely of ASCII digits"),
        ));
    }

    let prefix = prefix_str.parse::<u8>().map_err(|err| {
        ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': invalid prefix length ({err})"),
        )
    })?;

    let max_prefix = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };

    if prefix > max_prefix {
        return Err(ProfileError::validation(
            "safety.allowed_cidrs",
            format!("invalid CIDR '{cidr}': prefix /{prefix} exceeds /{max_prefix}"),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ProfileConfig;

    #[test]
    fn compaction_token_threshold_toml_is_optional_and_positive() {
        let defaults = toml::to_string(&ProfileConfig::default()).unwrap();
        let profile: ProfileConfig = toml::from_str(&defaults).unwrap();
        assert_eq!(profile.model.compaction_token_threshold, None);
        profile.validate().unwrap();

        for threshold in [8192, 0] {
            let raw = defaults.replace(
                "[model]\n",
                &format!("[model]\ncompaction_token_threshold = {threshold}\n"),
            );
            let profile: ProfileConfig = toml::from_str(&raw).unwrap();
            assert_eq!(profile.model.compaction_token_threshold, Some(threshold));
            if threshold == 0 {
                let err = profile.validate().unwrap_err();
                assert!(err.to_string().contains("model.compaction_token_threshold"));
            } else {
                profile.validate().unwrap();
            }
        }
    }

    #[test]
    fn compaction_trigger_pct_defaults_to_half_window_and_validates_bounds() {
        let mut profile = ProfileConfig::default();
        assert_eq!(
            profile.plugins.config.m05_context_hygiene.compaction_trigger_pct,
            50
        );
        profile.validate().unwrap();

        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct = 9;
        assert!(
            profile
                .validate()
                .unwrap_err()
                .to_string()
                .contains("compaction_trigger_pct")
        );

        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct = 99;
        assert!(
            profile
                .validate()
                .unwrap_err()
                .to_string()
                .contains("compaction_trigger_pct")
        );

        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct = 65;
        profile.validate().unwrap();
    }

    #[test]
    fn m17_radix_control_rejects_m14_coexistence_and_small_nudge_budget() {
        let mut profile = ProfileConfig::default();
        profile.plugins.enabled.push("m14_frontier_ledger".to_owned());
        profile.plugins.enabled.push("m17_radix_control".to_owned());
        profile.plugins.enabled.retain(|id| id != "m04_state_blackboard");
        let err = profile.validate().unwrap_err();
        assert!(err.to_string().contains("m17_radix_control"));

        let mut valid = ProfileConfig::default();
        valid.plugins.enabled.push("m17_radix_control".to_owned());
        valid.plugins.config.m17_radix_control = Some(super::super::M17RadixControlConfig {
            max_nudge_chars: 128,
            ..Default::default()
        });
        let nudge_err = valid.validate().unwrap_err();
        assert!(nudge_err.to_string().contains("max_nudge_chars"));

        valid.plugins.config.m17_radix_control.as_mut().unwrap().max_nudge_chars = 256;
        valid.validate().unwrap();
    }
}
