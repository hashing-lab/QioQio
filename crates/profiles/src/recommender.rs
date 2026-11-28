//! 4-dimensional task diagnostic recommender (deterministic rules + low-cost LLM mode).

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{
    CacheHint, CacheMode, ChatMessage, LlmProvider, LlmRequest, ReasoningEffort, SandboxKind,
};
use serde::{Deserialize, Deserializer, Serialize};
use tracing::{debug, warn};

use crate::schema::{KNOWN_PLUGIN_IDS, TopologyKind};

pub const DEFAULT_LLM_CLASSIFIER_TIMEOUT: Duration = Duration::from_secs(10);

pub const CANONICAL_SCENARIOS: &[&str] = &[
    "software-dev",
    "code-audit",
    "pentest-ctf",
    "general-collab-proposal",
];

const CLASSIFIER_STATIC_SYSTEM_PREFIX: &str = "\
You are a task diagnostic classifier for qioqio-harness.
Score the task on four normalized 0.0..=1.0 dimensions and select the matching profile.
Output ONLY a single JSON object with exact keys:
{
  \"verifiability\": <0.0..=1.0>,
  \"breadth_parallelism\": <0.0..=1.0>,
  \"write_coupling\": <0.0..=1.0>,
  \"side_effect_risk\": <0.0..=1.0>,
  \"scenario_profile\": \"software-dev\" | \"code-audit\" | \"pentest-ctf\" | \"general-collab-proposal\",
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
            "pentest-ctf"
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
        } else if scenario_profile == "pentest-ctf"
            || (diagnostics.breadth_parallelism >= 0.60 && diagnostics.write_coupling < 0.50)
        {
            TopologyKind::BlackboardSwarm
        } else if diagnostics.breadth_parallelism >= 0.50 && diagnostics.write_coupling >= 0.50 {
            TopologyKind::OrchestratorWorker
        } else {
            TopologyKind::Single
        };

        let sandbox_kind = if diagnostics.side_effect_risk >= 0.75 || scenario_profile == "pentest-ctf"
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

fn parse_and_validate_llm_output(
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

    if !CANONICAL_SCENARIOS.contains(&parsed.scenario_profile.as_str()) {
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
        _ => default_plugins_for_scenario(&parsed.scenario_profile),
    };

    let rationale = if parsed.rationale.trim().is_empty() {
        format!(
            "LLM-classified scenario={} topology={:?} sandbox={:?}",
            parsed.scenario_profile, parsed.topology, parsed.sandbox_kind
        )
    } else {
        parsed.rationale
    };

    Ok(TaskRecommendation {
        diagnostics,
        scenario_profile: parsed.scenario_profile,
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

pub fn default_plugins_for_scenario(scenario_profile: &str) -> Vec<String> {
    let ids: &[&str] = match scenario_profile {
        "pentest-ctf" => &[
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
        ],
        "code-audit" => &[
            "m01_exact_search",
            "m02_progressive_skills",
            "m03_deferred_tools",
            "m04_state_blackboard",
            "m05_context_hygiene",
            "m07_deterministic_verifier",
            "m08_clean_critic",
            "m09_model_router",
            "m10_safety_guard",
            "m11_multi_agent_orchestrator",
            "m12_temporary_scaffolds",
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
        ],
        _ => &[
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
        ],
    };
    ids.iter().map(|id| (*id).to_owned()).collect()
}
