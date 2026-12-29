//! 4-dimensional task diagnostic recommender (deterministic rules + low-cost LLM mode).
use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{
    CacheHint, CacheMode, ChatMessage, LlmProvider, LlmRequest, ReasoningEffort, SandboxKind,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::schema::TopologyKind;

mod llm;

use llm::parse_and_validate_llm_output;


pub const DEFAULT_LLM_CLASSIFIER_TIMEOUT: Duration = Duration::from_secs(10);

pub const CANONICAL_SCENARIOS: &[&str] = &[
    "minimal",
    "software-dev",
    "code-audit",
    "zero-day-audit",
    "cyber",
    "general-collab-proposal",
    "infinity",
    "research-fast",
    "deep-research",
];

/// Resolves legacy or shorthand scenario aliases (`"pentest-ctf"`, `"ctf"`, `"pentest"`,
/// `"fast-research"`, `"research"`, `"zero-day"`, `"0day"`, `"0day-audit"`) onto their
/// canonical scenario identifiers.
pub fn canonical_scenario_alias(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some("minimal"),
        "software-dev" | "dev" => Some("software-dev"),
        "code-audit" | "audit" => Some("code-audit"),
        "zero-day-audit" | "zero-day" | "0day" | "0day-audit" => Some("zero-day-audit"),
        "cyber" | "pentest-ctf" | "ctf" | "pentest" => Some("cyber"),
        "general-collab-proposal" | "collab" => Some("general-collab-proposal"),
        "infinity" => Some("infinity"),
        "research-fast" | "fast-research" | "research" => Some("research-fast"),
        "deep-research" => Some("deep-research"),
        _ => None,
    }
}

/// Normalizes a scenario name, mapping backward-compatible aliases (`pentest-ctf`, `ctf`,
/// `pentest`, `fast-research`, `research`, `zero-day`, `0day`, `0day-audit`) onto their
/// canonical identifiers while preserving unknown custom names trimmed.
pub fn normalize_scenario_name(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "zero-day-audit" | "zero-day" | "0day" | "0day-audit" => "zero-day-audit".to_owned(),
        "cyber" | "pentest-ctf" | "ctf" | "pentest" => "cyber".to_owned(),
        "research-fast" | "fast-research" | "research" => "research-fast".to_owned(),
        "deep-research" => "deep-research".to_owned(),
        other if CANONICAL_SCENARIOS.contains(&other) => other.to_owned(),
        _ => trimmed.to_owned(),
    }
}

const CLASSIFIER_STATIC_SYSTEM_PREFIX: &str = "\
You are a task diagnostic classifier for qioqio-harness.
Score the task on four normalized 0.0..=1.0 dimensions and select the matching profile.
Output ONLY a single JSON object with exact keys:
{
  \"verifiability\": <0.0..=1.0>,
  \"breadth_parallelism\": <0.0..=1.0>,
  \"write_coupling\": <0.0..=1.0>,
  \"side_effect_risk\": <0.0..=1.0>,
  \"scenario_profile\": \"software-dev\" | \"code-audit\" | \"cyber\" | \"general-collab-proposal\",
  \"topology\": \"single\" | \"orchestrator_worker\" | \"blackboard_swarm\" | \"group_debate\",
  \"sandbox_kind\": \"local\" | \"git_worktree\" | \"docker\",
  \"safety_level\": \"standard\" | \"elevated\" | \"strict\",
  \"rationale\": \"<concise explanation>\"
}";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskDiagnostics {
    /// How objectively verifiable the outcome is (tests/compilers/PoCs vs subjective prose).
    pub verifiability: f32,
    /// Degree to which the task fans out across independent files, modules, or hypotheses.
    pub breadth_parallelism: f32,
    /// Degree to which workers mutate overlapping files or shared state.
    pub write_coupling: f32,
    /// Risk of destructive side effects, network/scope violations, or secret exposure.
    pub side_effect_risk: f32,
}

impl TaskDiagnostics {
    pub fn is_valid(self) -> bool {
        [
            self.verifiability,
            self.breadth_parallelism,
            self.write_coupling,
            self.side_effect_risk,
        ]
        .into_iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(&v))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyLevel {
    #[default]
    Standard,
    Elevated,
    Strict,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendInput {
    pub task_text: String,
    pub repo_file_count: Option<usize>,
    pub has_tests: Option<bool>,
    pub has_git: Option<bool>,
    pub target_scope_provided: Option<bool>,
    pub explicit_read_only: Option<bool>,
    pub requested_agents: Option<usize>,
    pub tags: Vec<String>,
}

impl RecommendInput {
    pub fn new(task_text: impl Into<String>) -> Self {
        Self {
            task_text: task_text.into(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum RecommendationSource {
    DeterministicRules,
    LlmClassified { model: String },
    LlmFallbackToRules { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskRecommendation {
    pub diagnostics: TaskDiagnostics,
    pub scenario_profile: String,
    pub topology: TopologyKind,
    pub sandbox_kind: SandboxKind,
    pub safety_level: SafetyLevel,
    pub recommended_plugins: Vec<String>,
    pub source: RecommendationSource,
    pub rationale: String,
}

pub struct TaskRecommender;

impl TaskRecommender {
    /// Pure deterministic 4-D task diagnostic classification (zero network / LLM calls).
    pub fn recommend_deterministic(input: &RecommendInput) -> TaskRecommendation {
        let mut combined = input.task_text.to_lowercase();
        for tag in &input.tags {
            combined.push(' ');
            combined.push_str(&tag.to_lowercase());
        }

        let pentest_hits = count_hits(
            &combined,
            &[
                "cyber",
                "pentest",
                "penetration test",
                "ctf",
                "exploit",
                "cve-",
                "pwn",
                "nmap",
                "cidr",
                "poc",
                "reverse shell",
                "privilege escalation",
                "sql injection",
                "渗透",
                "靶场",
                "漏洞利用",
                "打靶",
                "红队",
            ],
        );

        let audit_hits = count_hits(
            &combined,
            &[
                "audit",
                "code review",
                "security review",
                "static analysis",
                "threat model",
                "vulnerability scan",
                "read-only analysis",
                "read-only review",
                "审计",
                "代码审查",
                "安全检查",
                "安全审查",
                "漏洞扫描",
                "漏洞排查",
                "静态分析",
                "只读分析",
            ],
        );

        let proposal_hits = count_hits(
            &combined,
            &[
                "proposal",
                "rfc",
                "architecture",
                "system architecture",
                "architecture analysis",
                "design doc",
                "debate",
                "tradeoff",
                "compare",
                "brainstorm",
                "方案",
                "系统架构",
                "架构设计",
                "架构分析",
                "技术方案",
                "对比",
                "协作",
                "讨论",
            ],
        );

        let dev_hits = count_hits(
            &combined,
            &[
                "implement",
                "fix",
                "bug",
                "refactor",
                "feature",
                "cargo test",
                "cargo check",
                "pytest",
                "compile",
                "build",
                "unit test",
                "实现",
                "修复",
                "重构",
                "开发",
                "单测",
                "单元测试",
            ],
        );

        let parallel_hits = count_hits(
            &combined,
            &[
                "across",
                "multiple",
                "parallel",
                "all crates",
                "workspace",
                "repository",
                "entire",
                "multi-agent",
                "并行",
                "多个",
                "全局",
                "全仓",
                "多 agent",
            ],
        );

        let write_hits = count_hits(
            &combined,
            &[
                "edit",
                "write",
                "modify",
                "patch",
                "refactor",
                "implement",
                "fix",
                "create",
                "修改",
                "编写",
                "实现",
                "重构",
                "修复",
            ],
        );

        let read_only_text = count_hits(
            &combined,
            &[
                "read-only",
                "read only",
                "without modifying",
                "do not modify",
                "只读",
                "不修改",
            ],
        ) > 0;
        let is_read_only = input.explicit_read_only.unwrap_or(read_only_text);

        let mut verifiability: f32 = 0.50;
        let mut breadth_parallelism: f32 = 0.35;
        let mut write_coupling: f32 = 0.45;
        let mut side_effect_risk: f32 = 0.25;

        if dev_hits > 0 {
            verifiability += 0.20 + 0.05 * (dev_hits.min(3) as f32);
            write_coupling += 0.15;
        }
        if audit_hits > 0 {
            verifiability += 0.10;
            breadth_parallelism += 0.20;
            write_coupling -= 0.25;
            side_effect_risk += 0.20;
        }
        if pentest_hits > 0 {
            verifiability += 0.15;
            breadth_parallelism += 0.25;
            write_coupling -= 0.10;
            side_effect_risk += 0.55;
        }
        if proposal_hits > 0 && dev_hits == 0 && pentest_hits == 0 {
            verifiability -= 0.20;
            breadth_parallelism += 0.25;
            write_coupling -= 0.20;
            side_effect_risk -= 0.10;
        } else if proposal_hits > 0 {
            breadth_parallelism += 0.15;
        }

        if parallel_hits > 0 {
            breadth_parallelism += 0.20;
        }
        if write_hits > 0 && !is_read_only {
            write_coupling += 0.10;
        }

        if input.has_tests == Some(true) {
            verifiability += 0.15;
        }
        if input.repo_file_count.is_some_and(|c| c >= 50) {
            breadth_parallelism += 0.20;
        }
        if input.requested_agents.is_some_and(|n| n > 1) {
            breadth_parallelism += 0.20;
        }
        if input.target_scope_provided == Some(true) && pentest_hits > 0 {
            side_effect_risk = side_effect_risk.max(0.80);
        }
        if is_read_only {
            write_coupling = write_coupling.min(0.15);
        }

        let diagnostics = TaskDiagnostics {
            verifiability: verifiability.clamp(0.0, 1.0),
            breadth_parallelism: breadth_parallelism.clamp(0.0, 1.0),
            write_coupling: write_coupling.clamp(0.0, 1.0),
            side_effect_risk: side_effect_risk.clamp(0.0, 1.0),
        };

        let scenario_profile = if pentest_hits > 0 || diagnostics.side_effect_risk >= 0.75 {
            "cyber"
        } else if audit_hits > 0
            || (is_read_only
                && diagnostics.side_effect_risk >= 0.40
                && diagnostics.write_coupling <= 0.30)
        {
            "code-audit"
        } else if proposal_hits > 0 && dev_hits == 0
            || (diagnostics.verifiability < 0.45
                && diagnostics.breadth_parallelism >= 0.55
                && diagnostics.write_coupling <= 0.35)
        {
            "general-collab-proposal"
        } else {
            "software-dev"
        };

        let topology = if input.requested_agents == Some(1) {
            TopologyKind::Single
        } else if scenario_profile == "general-collab-proposal"
            || (diagnostics.verifiability < 0.45 && diagnostics.breadth_parallelism >= 0.60)
        {
            TopologyKind::GroupDebate
        } else if scenario_profile == "cyber"
            || (diagnostics.breadth_parallelism >= 0.60 && diagnostics.write_coupling < 0.50)
        {
            TopologyKind::BlackboardSwarm
        } else if diagnostics.breadth_parallelism >= 0.50 && diagnostics.write_coupling >= 0.50 {
            TopologyKind::OrchestratorWorker
        } else {
            TopologyKind::Single
        };

        let sandbox_kind = if diagnostics.side_effect_risk >= 0.75 || scenario_profile == "cyber"
        {
            SandboxKind::Docker
        } else if !is_read_only
            && scenario_profile != "code-audit"
            && scenario_profile != "general-collab-proposal"
            && (diagnostics.write_coupling >= 0.40
                || matches!(
                    topology,
                    TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm
                ))
        {
            if input.has_git == Some(false) {
                SandboxKind::Local
            } else {
                SandboxKind::GitWorktree
            }
        } else {
            SandboxKind::Local
        };

        let safety_level = if diagnostics.side_effect_risk >= 0.75 {
            SafetyLevel::Strict
        } else if diagnostics.side_effect_risk >= 0.45 {
            SafetyLevel::Elevated
        } else {
            SafetyLevel::Standard
        };

        let recommended_plugins = default_plugins_for_scenario(scenario_profile);
        let rationale = format!(
            "Deterministic 4-D score (verifiability={:.2}, breadth={:.2}, write_coupling={:.2}, risk={:.2}) -> scenario={scenario_profile}, topology={topology:?}, sandbox={sandbox_kind:?}, safety={safety_level:?}",
            diagnostics.verifiability,
            diagnostics.breadth_parallelism,
            diagnostics.write_coupling,
            diagnostics.side_effect_risk,
        );

        TaskRecommendation {
            diagnostics,
            scenario_profile: scenario_profile.to_owned(),
            topology,
            sandbox_kind,
            safety_level,
            recommended_plugins,
            source: RecommendationSource::DeterministicRules,
            rationale,
        }
    }

    /// Low-cost LLM classification mode with strict JSON/range validation and
    /// automatic fallback to `recommend_deterministic` on error, timeout, or invalid output.
    pub async fn recommend_with_llm(
        input: &RecommendInput,
        provider: Arc<dyn LlmProvider>,
        classifier_model: impl Into<String>,
    ) -> TaskRecommendation {
        Self::recommend_with_llm_timeout(
            input,
            provider,
            classifier_model,
            DEFAULT_LLM_CLASSIFIER_TIMEOUT,
        )
        .await
    }

    /// Low-cost LLM classification mode with an explicit timeout duration.
    pub async fn recommend_with_llm_timeout(
        input: &RecommendInput,
        provider: Arc<dyn LlmProvider>,
        classifier_model: impl Into<String>,
        timeout: Duration,
    ) -> TaskRecommendation {
        let model_name = classifier_model.into();
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        let user_prompt = build_compact_classifier_prompt(input);

        let request = LlmRequest {
            model: model_name.clone(),
            static_system_prefix: CLASSIFIER_STATIC_SYSTEM_PREFIX.to_owned(),
            messages: vec![ChatMessage::user(user_prompt)],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: Some(ReasoningEffort::Low),
            cache_hint: Some(CacheHint {
                mode: CacheMode::Ephemeral,
                cache_key: None,
            }),
            temperature: Some(0.0),
            max_tokens: Some(256),
            timeout_ms: Some(timeout_ms),
        };

        debug!(model = %model_name, timeout_ms, "running low-cost LLM 4-D task classifier");

        let response = match tokio::time::timeout(timeout, provider.complete(request)).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                return fallback_recommendation(input, format!("llm provider error: {err}"));
            }
            Err(_) => {
                return fallback_recommendation(
                    input,
                    format!("llm classification timed out after {}ms", timeout.as_millis()),
                );
            }
        };

        match parse_and_validate_llm_output(&response.content, &model_name) {
            Ok(rec) => rec,
            Err(reason) => fallback_recommendation(input, reason),
        }
    }
}

fn fallback_recommendation(input: &RecommendInput, reason: String) -> TaskRecommendation {
    warn!(reason = %reason, "LLM task classification failed; falling back to deterministic rules");
    let mut rec = TaskRecommender::recommend_deterministic(input);
    rec.source = RecommendationSource::LlmFallbackToRules { reason };
    rec
}

fn count_hits(haystack: &str, keywords: &[&str]) -> usize {
    keywords.iter().filter(|kw| haystack.contains(*kw)).count()
}

fn build_compact_classifier_prompt(input: &RecommendInput) -> String {
    let tags = if input.tags.is_empty() {
        "none".to_owned()
    } else {
        input.tags.join(",")
    };
    format!(
        "task: {}\nrepo_files: {:?}\nhas_tests: {:?}\nhas_git: {:?}\nscope_provided: {:?}\nread_only: {:?}\nrequested_agents: {:?}\ntags: {}",
        input.task_text,
        input.repo_file_count,
        input.has_tests,
        input.has_git,
        input.target_scope_provided,
        input.explicit_read_only,
        input.requested_agents,
        tags
    )
}

/// Returns the canonical `plugins.enabled` list for built-in scenario profiles,
/// or `None` for custom/unknown scenario names.
pub fn known_default_plugins_for_scenario(scenario_profile: &str) -> Option<Vec<String>> {
    let normalized = normalize_scenario_name(scenario_profile);
    let ids: &[&str] = match normalized.as_str() {
        "infinity" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m03_deferred_tools",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m07_deterministic_verifier",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m12_temporary_scaffolds",
            "m13_output_compressor",
            "m15_fact_cloud",
        ],
        "minimal" => &[
            "m02_progressive_skills",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m10_safety_guard",
            "m13_output_compressor",
        ],
        "commander" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m07_deterministic_verifier",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m13_output_compressor",
            "m15_fact_cloud",
        ],
        "cyber" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m07_deterministic_verifier",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m13_output_compressor",
            "m14_frontier_ledger",
            "m15_fact_cloud",
        ],
        "code-audit" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m03_deferred_tools",
            "m05_context_hygiene",
            "m07_deterministic_verifier",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m12_temporary_scaffolds",
            "m13_output_compressor",
            "m14_frontier_ledger",
            "m15_fact_cloud",
        ],
        "general-collab-proposal" => &[
            "m02_progressive_skills",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m12_temporary_scaffolds",
            "m13_output_compressor",
        ],
        "research-fast" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m13_output_compressor",
        ],
        "deep-research" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m05_context_hygiene",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m13_output_compressor",
            "m14_frontier_ledger",
            "m15_fact_cloud",
        ],
        "zero-day-audit" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m07_deterministic_verifier",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m13_output_compressor",
            "m15_fact_cloud",
            "m16_asset_space",
            "m17_radix_control",
        ],
        "software-dev" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m03_deferred_tools",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m06_sandbox_isolation",
            "m07_deterministic_verifier",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m12_temporary_scaffolds",
            "m13_output_compressor",
        ],
        _ => return None,
    };
    Some(ids.iter().map(|id| (*id).to_owned()).collect())
}

pub fn default_plugins_for_scenario(scenario_profile: &str) -> Vec<String> {
    known_default_plugins_for_scenario(scenario_profile)
        .unwrap_or_else(|| known_default_plugins_for_scenario("software-dev").expect("software-dev"))
}

/// Returns scenario-specific boolean plugin config overrides that differ from the base
/// `PluginConfigs` defaults (kept in 1:1 sync with `profiles/scenarios/*.toml`).
pub fn default_plugin_bool_options_for_scenario(
    scenario_profile: &str,
) -> &'static [(&'static str, bool)] {
    let normalized = normalize_scenario_name(scenario_profile);
    match normalized.as_str() {
        "code-audit" | "deep-research" => &[("m15_fact_cloud.auto_harvest_m14_on_stop", true)],
        "zero-day-audit" => &[("m15_fact_cloud.allow_agent_writes", false)],
        "cyber" => &[
            ("m10_safety_guard.redact_secrets_in_output", false),
            ("m15_fact_cloud.allow_agent_writes", false),
            ("m15_fact_cloud.auto_harvest_m14_on_stop", true),
        ],
        "general-collab-proposal" => &[("m10_safety_guard.require_hitl_for_high_risk", false)],
        _ => &[],
    }
}

/// Looks up a scenario-specific boolean plugin option default (`"<module_id>.<toml_key>"`).
pub fn default_plugin_bool_option_for_scenario(
    scenario_profile: &str,
    option_key: &str,
) -> Option<bool> {
    default_plugin_bool_options_for_scenario(scenario_profile)
        .iter()
        .find(|(k, _)| *k == option_key)
        .map(|(_, v)| *v)
}

#[cfg(test)]
mod default_plugin_sync_tests {
    use super::{default_plugin_bool_option_for_scenario, default_plugins_for_scenario};

    const SYNCED_SCENARIOS: &[&str] = &[
        "code-audit",
        "commander",
        "cyber",
        "deep-research",
        "general-collab-proposal",
        "infinity",
        "minimal",
        "research-fast",
        "software-dev",
        "zero-day-audit",
    ];

    const TRACKED_BOOL_OPTIONS: &[(&str, bool)] = &[
        ("m01_exact_search.enable_ast_grep", true),
        ("m03_deferred_tools.enable_codemode", true),
        ("m05_context_hygiene.pin_safety_rules", true),
        ("m08_clean_critic.verify_citations", true),
        ("m08_clean_critic.anonymize_author", true),
        ("m09_model_router.enable_reasoning_sandwich", true),
        ("m10_safety_guard.require_hitl_for_high_risk", true),
        ("m10_safety_guard.redact_secrets_in_output", true),
        ("m10_safety_guard.protect_existing_tests", true),
        ("m11_multi_agent_orchestrator.subagent_to_leader_messaging", true),
        ("m11_multi_agent_orchestrator.leader_to_subagent_steering", true),
        ("m11_multi_agent_orchestrator.allow_mixed_acp_native", true),
        ("m12_temporary_scaffolds.loop_detection_enabled", true),
        ("m12_temporary_scaffolds.reflector_enabled", true),
        ("m15_fact_cloud.inject_session_hint", true),
        ("m15_fact_cloud.allow_agent_writes", true),
        ("m15_fact_cloud.auto_harvest_m14_on_stop", false),
        ("m16_asset_space.inject_session_hint", true),
        ("m16_asset_space.allow_agent_writes", true),
        ("m18_pyrit_redteam.auto_prompt_on_refusal", true),
        ("m18_pyrit_redteam.expose_tools", true),
        ("m18_pyrit_redteam.persist_sqlite", true),
        ("m18_pyrit_redteam.verify_refusal_with_llm", false),
    ];

    #[test]
    fn default_plugins_match_canonical_scenario_tomls() {
        let scenarios_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../profiles/scenarios");
        for scenario in SYNCED_SCENARIOS {
            let path = scenarios_dir.join(format!("{scenario}.toml"));
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
            let doc: toml::Value = toml::from_str(&raw).expect("valid scenario toml");
            let expected: Vec<String> = doc
                .get("plugins")
                .and_then(|p| p.get("enabled"))
                .and_then(toml::Value::as_array)
                .expect("plugins.enabled array")
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect();
            assert_eq!(
                default_plugins_for_scenario(scenario),
                expected,
                "default_plugins_for_scenario({scenario:?}) drifted from {}",
                path.display()
            );
        }
    }

    #[test]
    fn default_plugin_bool_options_match_canonical_scenario_tomls() {
        let scenarios_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../profiles/scenarios");
        for scenario in SYNCED_SCENARIOS {
            let path = scenarios_dir.join(format!("{scenario}.toml"));
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
            let doc: toml::Value = toml::from_str(&raw).expect("valid scenario toml");
            let cfg_tbl = doc
                .get("plugins")
                .and_then(|p| p.get("config"))
                .and_then(toml::Value::as_table);

            for &(full_key, base_default) in TRACKED_BOOL_OPTIONS {
                let (mod_id, opt_key) = full_key.split_once('.').expect("module.option key");
                let toml_val = cfg_tbl
                    .and_then(|cfg| cfg.get(mod_id))
                    .and_then(toml::Value::as_table)
                    .and_then(|m| m.get(opt_key))
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(base_default);
                let actual = default_plugin_bool_option_for_scenario(scenario, full_key)
                    .unwrap_or(base_default);
                assert_eq!(
                    actual,
                    toml_val,
                    "default_plugin_bool_option_for_scenario({scenario:?}, {full_key:?}) drifted from {}",
                    path.display()
                );
            }
        }
    }
}
