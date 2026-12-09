use qioqio_core::SandboxKind;
use serde::{Deserialize, Deserializer};

use crate::schema::{KNOWN_PLUGIN_IDS, TopologyKind};

use super::{
    CANONICAL_SCENARIOS, RecommendationSource, SafetyLevel, TaskDiagnostics, TaskRecommendation,
    default_plugins_for_scenario, normalize_scenario_name,
};


#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmClassifierOutput {
    verifiability: f32,
    breadth_parallelism: f32,
    write_coupling: f32,
    side_effect_risk: f32,
    scenario_profile: String,
    topology: TopologyKind,
    #[serde(deserialize_with = "deserialize_recommender_sandbox_kind")]
    sandbox_kind: SandboxKind,
    safety_level: SafetyLevel,
    #[serde(default)]
    recommended_plugins: Option<Vec<String>>,
    #[serde(default)]
    rationale: String,
}

fn deserialize_recommender_sandbox_kind<'de, D>(deserializer: D) -> Result<SandboxKind, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    match raw.as_str() {
        "local" => Ok(SandboxKind::Local),
        "git_worktree" | "worktree" => Ok(SandboxKind::GitWorktree),
        "docker" => Ok(SandboxKind::Docker),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["local", "git_worktree", "worktree", "docker"],
        )),
    }
}

fn extract_json_payload(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty LLM classifier response".to_owned());
    }

    let mut search_from = 0;
    while let Some(rel_open) = trimmed[search_from..].find("```") {
        let open_idx = search_from + rel_open;
        let after_open = &trimmed[open_idx + 3..];
        let Some(rel_close) = after_open.find("```") else {
            break;
        };
        let block = &after_open[..rel_close];
        let inner = if let Some(nl) = block.find('\n') {
            block[nl + 1..].trim()
        } else if let Some(rest) = block.trim_start().strip_prefix("json") {
            rest.trim()
        } else {
            block.trim()
        };
        if inner.starts_with('{') && inner.ends_with('}') {
            return Ok(inner);
        }
        search_from = open_idx + 3 + rel_close + 3;
    }

    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start < end
    {
        return Ok(&trimmed[start..=end]);
    }

    Err("no JSON object found in LLM classifier response".to_owned())
}

pub(super) fn parse_and_validate_llm_output(
    raw_content: &str,
    model_name: &str,
) -> Result<TaskRecommendation, String> {
    let json_slice = extract_json_payload(raw_content)?;
    let parsed: LlmClassifierOutput =
        serde_json::from_str(json_slice).map_err(|err| format!("malformed classifier JSON: {err}"))?;

    let diagnostics = TaskDiagnostics {
        verifiability: parsed.verifiability,
        breadth_parallelism: parsed.breadth_parallelism,
        write_coupling: parsed.write_coupling,
        side_effect_risk: parsed.side_effect_risk,
    };

    if !diagnostics.is_valid() {
        return Err("classifier 4-D scores must be finite and within 0.0..=1.0".to_owned());
    }

    let scenario_profile = normalize_scenario_name(&parsed.scenario_profile);
    if !CANONICAL_SCENARIOS.contains(&scenario_profile.as_str()) {
        return Err(format!(
            "unknown scenario_profile '{}' in classifier output",
            parsed.scenario_profile
        ));
    }

    let recommended_plugins = match parsed.recommended_plugins {
        Some(list) if !list.is_empty() => {
            for id in &list {
                if !KNOWN_PLUGIN_IDS.contains(&id.as_str()) {
                    return Err(format!(
                        "unknown plugin id '{id}' in classifier recommended_plugins"
                    ));
                }
            }
            list
        }
        _ => default_plugins_for_scenario(&scenario_profile),
    };

    let rationale = if parsed.rationale.trim().is_empty() {
        format!(
            "LLM-classified scenario={} topology={:?} sandbox={:?}",
            scenario_profile, parsed.topology, parsed.sandbox_kind
        )
    } else {
        parsed.rationale
    };

    Ok(TaskRecommendation {
        diagnostics,
        scenario_profile,
        topology: parsed.topology,
        sandbox_kind: parsed.sandbox_kind,
        safety_level: parsed.safety_level,
        recommended_plugins,
        source: RecommendationSource::LlmClassified {
            model: model_name.to_owned(),
        },
        rationale,
    })
}
