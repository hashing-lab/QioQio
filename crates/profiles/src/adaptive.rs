//! M6 Adaptive Harness: complexity-aware on-demand plugin activation.
//!
//! Keeps simple tasks lightweight (zero unnecessary orchestrator / critic / blackboard overhead)
//! while activating verification and multi-agent plugins on demand for complex tasks.
//!
//! Hard invariants:
//! - Security & sandbox plugins (`m06_sandbox_isolation`, `m10_safety_guard`) are NEVER deactivated.
//! - Cache-stability hygiene (`m05_context_hygiene`) is preserved whenever enabled in the profile.
//! - Adaptive routing ONLY narrows `plugins.effective_enabled()` — it never enables a plugin the
//!   user explicitly disabled.

use serde::{Deserialize, Serialize};

use crate::recommender::{RecommendInput, TaskRecommender};
use crate::schema::PluginsConfig;

/// Safety/sandbox boundary plugins that adaptive routing is strictly forbidden from disabling.
pub const SAFETY_CRITICAL_PLUGINS: &[&str] = &["m06_sandbox_isolation", "m10_safety_guard"];

/// Heavy coordination / scaffold plugins deferred on simple tasks.
pub const HEAVY_COORDINATION_PLUGINS: &[&str] = &[
    "m04_state_blackboard",
    "m08_clean_critic",
    "m11_multi_agent_orchestrator",
    "m12_temporary_scaffolds",
    "m14_frontier_ledger",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdaptiveComplexityTier {
    /// Short read-only Q&A, explanations, quick single-file lookups.
    Lightweight,
    /// Focused code edit, single-module bugfix, or targeted verification task.
    Standard,
    /// Multi-module refactor, security audit, parallel swarm, or high-risk mutation.
    Complex,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptivePluginPlan {
    pub tier: AdaptiveComplexityTier,
    pub active_plugins: Vec<String>,
    pub deferred_plugins: Vec<String>,
    pub rationale: String,
}

/// Classifies a prompt's execution tier deterministically (zero LLM latency) using
/// `TaskRecommender` 4-D diagnostics combined with task-scope cues.
#[must_use]
pub fn classify_complexity_tier(prompt: &str) -> (AdaptiveComplexityTier, String) {
    let trimmed = prompt.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rec = TaskRecommender::recommend_deterministic(&RecommendInput::new(trimmed));
    let d = rec.diagnostics;

    let complex_cue = [
        "audit",
        "pentest",
        "ctf",
        "vulnerabilit",
        "refactor",
        "migrate",
        "architecture",
        "multi-agent",
        "subagent",
        "parallel",
        "swarm",
        "across all",
        "entire workspace",
        "重构",
        "审计",
        "架构",
        "多模块",
        "并发",
        "子代理",
        "子智能体",
    ]
    .iter()
    .any(|kw| lower.contains(kw));

    if complex_cue
        || d.breadth_parallelism >= 0.65
        || d.side_effect_risk >= 0.65
        || trimmed.chars().count() >= 500
    {
        return (
            AdaptiveComplexityTier::Complex,
            format!(
                "complex tier (breadth={:.2}, risk={:.2}, cue={complex_cue})",
                d.breadth_parallelism, d.side_effect_risk
            ),
        );
    }

    let edit_or_verify_cue = [
        "fix",
        "bug",
        "implement",
        "add ",
        "update ",
        "edit",
        "patch",
        "write ",
        "create ",
        "test",
        "build",
        "compile",
        "verify",
        "validate",
        "cargo",
        "pytest",
        "修复",
        "实现",
        "修改",
        "新增",
        "写入",
        "编写",
        "保存",
        "删除",
        "校验",
        "验证",
        "测试",
        "运行",
    ]
    .iter()
    .any(|kw| lower.contains(kw));

    if edit_or_verify_cue || d.write_coupling > 0.50 || d.verifiability >= 0.70 {
        return (
            AdaptiveComplexityTier::Standard,
            format!(
                "standard tier (verifiability={:.2}, write_coupling={:.2})",
                d.verifiability, d.write_coupling
            ),
        );
    }

    (
        AdaptiveComplexityTier::Lightweight,
        format!(
            "lightweight tier (breadth={:.2}, verifiability={:.2}, risk={:.2})",
            d.breadth_parallelism, d.verifiability, d.side_effect_risk
        ),
    )
}

/// Computes the on-demand active plugin list for `prompt` without weakening security/sandbox
/// boundaries or re-enabling user-disabled plugins.
#[must_use]
pub fn plan_adaptive_plugins(prompt: &str, plugins: &PluginsConfig) -> AdaptivePluginPlan {
    let base = plugins.effective_enabled();
    let (tier, rationale) = classify_complexity_tier(prompt);

    let mut active_plugins = Vec::with_capacity(base.len());
    let mut deferred_plugins = Vec::new();

    for id in base {
        let is_safety = SAFETY_CRITICAL_PLUGINS.contains(&id.as_str());
        let should_defer = if is_safety {
            false
        } else {
            match tier {
                AdaptiveComplexityTier::Complex => false,
                AdaptiveComplexityTier::Standard => {
                    matches!(
                        id.as_str(),
                        "m04_state_blackboard"
                            | "m08_clean_critic"
                            | "m11_multi_agent_orchestrator"
                            | "m14_frontier_ledger"
                    )
                }
                AdaptiveComplexityTier::Lightweight => {
                    HEAVY_COORDINATION_PLUGINS.contains(&id.as_str())
                        || id == "m07_deterministic_verifier"
                }
            }
        };

        if should_defer {
            deferred_plugins.push(id);
        } else {
            active_plugins.push(id);
        }
    }

    AdaptivePluginPlan {
        tier,
        active_plugins,
        deferred_plugins,
        rationale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightweight_prompt_defers_heavy_scaffolds_but_preserves_safety_and_cache() {
        let cfg = PluginsConfig::default();
        let plan = plan_adaptive_plugins("What does README.md say about installation?", &cfg);
        assert_eq!(plan.tier, AdaptiveComplexityTier::Lightweight);
        assert!(plan.active_plugins.iter().any(|p| p == "m06_sandbox_isolation"));
        assert!(plan.active_plugins.iter().any(|p| p == "m10_safety_guard"));
        assert!(plan.active_plugins.iter().any(|p| p == "m05_context_hygiene"));
        assert!(plan.deferred_plugins.iter().any(|p| p == "m11_multi_agent_orchestrator"));
        assert!(plan.deferred_plugins.iter().any(|p| p == "m04_state_blackboard"));
    }

    #[test]
    fn standard_bugfix_keeps_verifier_and_defers_swarm_orchestrator() {
        let cfg = PluginsConfig::default();
        let plan = plan_adaptive_plugins("Fix the off-by-one bug in parser.rs and run unit tests", &cfg);
        assert_eq!(plan.tier, AdaptiveComplexityTier::Standard);
        assert!(plan.active_plugins.iter().any(|p| p == "m07_deterministic_verifier"));
        assert!(plan.active_plugins.iter().any(|p| p == "m10_safety_guard"));
        assert!(plan.deferred_plugins.iter().any(|p| p == "m11_multi_agent_orchestrator"));
    }

    #[test]
    fn chinese_write_and_verify_prompt_stays_standard_with_m07_enabled() {
        let cfg = PluginsConfig::default();
        let plan = plan_adaptive_plugins("将多语言工作记录写入 records.json，使用工具读回，再完成校验。", &cfg);
        assert_eq!(plan.tier, AdaptiveComplexityTier::Standard);
        assert!(plan.active_plugins.iter().any(|p| p == "m07_deterministic_verifier"));
    }

    #[test]
    fn complex_audit_activates_full_enabled_suite_without_re_enabling_disabled_plugins() {
        let mut cfg = PluginsConfig::default();
        cfg.enabled.retain(|id| id != "m12_temporary_scaffolds");
        let plan = plan_adaptive_plugins(
            "Perform a full security audit and multi-module refactor across the workspace",
            &cfg,
        );
        assert_eq!(plan.tier, AdaptiveComplexityTier::Complex);
        assert!(plan.deferred_plugins.is_empty());
        assert!(plan.active_plugins.iter().any(|p| p == "m11_multi_agent_orchestrator"));
        assert!(plan.active_plugins.iter().any(|p| p == "m04_state_blackboard"));
        assert!(!plan.active_plugins.iter().any(|p| p == "m12_temporary_scaffolds"));
    }

    #[test]
    fn subagent_prompt_stays_complex_and_keeps_m11_enabled() {
        let cfg = PluginsConfig::default();
        let plan = plan_adaptive_plugins("请创建子代理检查认证模块", &cfg);
        assert_eq!(plan.tier, AdaptiveComplexityTier::Complex);
        assert!(plan.active_plugins.iter().any(|p| p == "m11_multi_agent_orchestrator"));
    }
}
