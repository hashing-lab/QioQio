use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{BlackboardBackend, KNOWN_PLUGIN_IDS, SCAFFOLD_PLUGIN_IDS, TopologyKind};


#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsConfig {
    #[serde(default)]
    pub enabled: Vec<String>,
    pub disable_scaffolds: bool,
    /// M6 Adaptive Harness: when true, dynamically narrows active plugins by task complexity
    /// while always preserving safety/sandbox boundaries and cache hygiene.
    #[serde(default)]
    pub adaptive_routing: bool,
    /// Optional profile-level tool denylist: tools named here are omitted from the assembled
    /// `ToolRegistry` (never sent in LLM tool schemas), cutting prefix tokens and tool noise
    /// in focused/headless scenarios.
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    pub max_stop_retries: usize,
    /// Optional auxiliary-LLM semantic selection & distillation toggle (`SemanticSieve`) shared
    /// across `M15` (Fact Cloud), `M16` (Asset Space), and `M17` (Radix Control).
    /// Disabled (`enabled = false`) by default for zero-overhead deterministic operation.
    #[serde(default, skip_serializing_if = "SemanticSieveConfig::is_default")]
    pub semantic_sieve: SemanticSieveConfig,
    pub config: PluginConfigs,
}

fn default_semantic_sieve_timeout_ms() -> u64 {
    12_000
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SemanticSieveConfig {
    /// Master switch enabling auxiliary-LLM semantic selection and distillation across
    /// `M15` (Fact Cloud), `M16` (Asset Space), and `M17` (Radix Control).
    /// Overridable via env `QIOQIO_SEMANTIC_SIEVE=1|0` or CLI `--set plugins.semantic_sieve.enabled=true`.
    pub enabled: bool,
    /// Optional explicit auxiliary model override (e.g. `glm-5.3-flash`); when omitted,
    /// resolves from `QIOQIO_SEMANTIC_SIEVE_MODEL` -> `QIOQIO_TIER_FAST_LLM_*` -> primary LLM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Per-call timeout budget in milliseconds (fail-open to deterministic path on timeout).
    #[serde(default = "default_semantic_sieve_timeout_ms")]
    pub timeout_ms: u64,
    /// Enable auxiliary-LLM Fact distillation on session end (`M15`).
    #[serde(default = "default_true")]
    pub fact_curate: bool,
    /// Enable auxiliary-LLM Fact reranking/selection over FTS5/catalog candidates (`M15`).
    #[serde(default = "default_true")]
    pub fact_select: bool,
    /// Enable auxiliary-LLM Asset selection for post-compaction session anchors (`M16`).
    #[serde(default = "default_true")]
    pub asset_select: bool,
    /// Enable extended `semantic_cues` & `work_phase` emission in `M17` SemanticMapper.
    #[serde(default = "default_true")]
    pub radix_mapper_cues: bool,
}

impl Default for SemanticSieveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: None,
            timeout_ms: default_semantic_sieve_timeout_ms(),
            fact_curate: true,
            fact_select: true,
            asset_select: true,
            radix_mapper_cues: true,
        }
    }
}

impl SemanticSieveConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            // Default profile uses M04 (build/collaborative); M14 is mutually exclusive and
            // enabled explicitly on exploration scenarios (`cyber`, `code-audit`).
            enabled: KNOWN_PLUGIN_IDS
                .iter()
                .filter(|&&id| {
                    id != "m14_frontier_ledger"
                        && id != "m15_fact_cloud"
                        && id != "m16_asset_space"
                        && id != "m17_radix_control"
                        && id != "m18_pyrit_redteam"
                })
                .map(|id| (*id).to_owned())
                .collect(),
            disable_scaffolds: false,
            adaptive_routing: false,
            disabled_tools: Vec::new(),
            max_stop_retries: 3,
            semantic_sieve: SemanticSieveConfig::default(),
            config: PluginConfigs::default(),
        }
    }
}

impl PluginsConfig {
    /// Returns enabled plugin IDs in order, deduplicated, excluding scaffold plugins
    /// when `disable_scaffolds` is `true`.
    pub fn effective_enabled(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(self.enabled.len());
        for id in &self.enabled {
            if self.disable_scaffolds && SCAFFOLD_PLUGIN_IDS.contains(&id.as_str()) {
                continue;
            }
            if seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceCanonicalizationMode {
    #[default]
    EndpointStructural,
    ExactDocumentUri,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalSynthesisMode {
    #[default]
    DiagnosticSummary,
    DeliverableReport,
}

fn default_web_research_primary_provider() -> String {
    "auto".to_owned()
}

fn default_web_research_max_fetch_bytes() -> usize {
    10_485_760
}

fn default_web_research_fetch_timeout_secs() -> u64 {
    20
}

fn default_web_research_max_redirects() -> usize {
    5
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebResearchToolsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_web_research_primary_provider")]
    pub primary_provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deepseek_base_url: Option<String>,
    #[serde(default = "default_true")]
    pub enable_browser_extension: bool,
    #[serde(default = "default_true")]
    pub enable_web_ai_assist: bool,
    /// Allow `web_search` in `auto` mode to fall back to keyless academic/reference APIs
    /// (arXiv / OpenAlex / Wikipedia / Crossref) when no general search provider is configured.
    /// Defaults to `false` so engineering/general queries fail fast instead of returning papers.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_academic_fallback: bool,
    #[serde(default = "default_web_research_max_fetch_bytes")]
    pub max_fetch_bytes: usize,
    #[serde(default = "default_web_research_fetch_timeout_secs")]
    pub fetch_timeout_secs: u64,
    #[serde(default = "default_web_research_max_redirects")]
    pub max_redirects: usize,
    #[serde(default)]
    pub prefer_browser_domains: Vec<String>,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
}

impl Default for WebResearchToolsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            primary_provider: default_web_research_primary_provider(),
            deepseek_base_url: None,
            enable_browser_extension: true,
            enable_web_ai_assist: true,
            allow_academic_fallback: false,
            max_fetch_bytes: default_web_research_max_fetch_bytes(),
            fetch_timeout_secs: default_web_research_fetch_timeout_secs(),
            max_redirects: default_web_research_max_redirects(),
            prefer_browser_domains: Vec::new(),
            blocked_domains: Vec::new(),
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfigs {
    pub m01_exact_search: M01ExactSearchConfig,
    pub m02_progressive_skills: M02ProgressiveSkillsConfig,
    pub m03_deferred_tools: M03DeferredToolsConfig,
    pub m04_state_blackboard: M04StateBlackboardConfig,
    pub m05_context_hygiene: M05ContextHygieneConfig,
    pub m06_sandbox_isolation: M06SandboxIsolationConfig,
    pub m07_deterministic_verifier: M07DeterministicVerifierConfig,
    pub m08_clean_critic: M08CleanCriticConfig,
    pub m09_model_router: M09ModelRouterConfig,
    pub m10_safety_guard: M10SafetyGuardConfig,
    pub m11_multi_agent_orchestrator: M11MultiAgentOrchestratorConfig,
    pub m12_temporary_scaffolds: M12TemporaryScaffoldsConfig,
    #[serde(default)]
    pub m13_output_compressor: M13OutputCompressorConfig,
    #[serde(default)]
    pub m14_frontier_ledger: M14FrontierLedgerConfig,
    #[serde(default)]
    pub m15_fact_cloud: M15FactCloudConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m16_asset_space: Option<M16AssetSpaceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m17_radix_control: Option<M17RadixControlConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m18_pyrit_redteam: Option<M18PyritRedteamConfig>,
    #[serde(default)]
    pub web_research: WebResearchToolsConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M01ExactSearchConfig {
    pub rg_binary: String,
    pub default_mode: String,
    pub max_results: usize,
    pub ast_grep_binary: String,
    pub enable_ast_grep: bool,
    /// Opt-in flag enabling `seed_diff_surfaces` tool exposure (`zero-day-audit` etc.).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enable_diff_seed: bool,
}

impl Default for M01ExactSearchConfig {
    fn default() -> Self {
        Self {
            rg_binary: "rg".to_owned(),
            default_mode: "files_with_matches".to_owned(),
            max_results: 200,
            ast_grep_binary: "sg".to_owned(),
            enable_ast_grep: true,
            enable_diff_seed: false,
        }
    }
}

fn default_circuit_breaker_strikes() -> u32 {
    3
}

fn default_isomorphic_damping_threshold() -> usize {
    5
}

fn default_max_projection_chars() -> usize {
    12_000
}

fn default_compaction_trigger_pct() -> u8 {
    50
}

fn default_compaction_safety_reserve_tokens() -> u64 {
    8_192
}

fn default_wall_budget_yield_pct() -> u8 {
    80
}

fn default_token_budget_yield_pct() -> u8 {
    95
}

fn default_frontier_pump_concurrency() -> usize {
    3
}

fn default_frontier_pump_max_steps() -> usize {
    6
}

fn default_frontier_pump_timeout_secs() -> u64 {
    60
}

fn default_frontier_pump_slice_chars() -> usize {
    65_536
}

fn default_frontier_pump_extension_steps() -> usize {
    8
}

fn default_frontier_pump_extension_timeout_secs() -> u64 {
    180
}

fn default_frontier_pump_max_extensions() -> u8 {
    2
}

fn default_salvage_threshold_pct() -> u8 {
    20
}

fn default_valve_head_lines() -> usize {
    80
}

fn default_valve_tail_lines() -> usize {
    40
}

fn default_true() -> bool {
    true
}

fn default_imprint_mode() -> String {
    "full".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M02ProgressiveSkillsConfig {
    #[serde(default)]
    pub skills_dirs: Vec<String>,
    #[serde(default)]
    pub agents_md_paths: Vec<String>,
    pub max_inline_skill_bytes: usize,
    #[serde(default)]
    pub force_enable: Vec<String>,
    /// Skills whose recency imprints are compiled and armed with zero static system-prefix
    /// body injection (keeps prefix lean while preserving passive domain imprints).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imprint_only_skills: Vec<String>,
    #[serde(default)]
    pub quarantine_workspace_skills: bool,
    /// Recency imprint trigger policy: `"full"` (default), `"reactive_only"`, or `"off"`.
    #[serde(default = "default_imprint_mode")]
    pub imprint_mode: String,
    /// When `true` (default), `force_enable` skills inject their full inline body into the static
    /// prefix; when `false`, only a compact index pointer + contracts/iron_rules are injected so
    /// strong models can call `skill_load` on demand.
    #[serde(default = "default_true")]
    pub inject_forced_skill_body: bool,
    /// Optional cap on simultaneous rendered recency imprints per turn (`None` = unlimited).
    /// Highest-priority imprints (`Critical > High > Normal`) are always retained first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_active_imprints_per_turn: Option<usize>,
}

impl Default for M02ProgressiveSkillsConfig {
    fn default() -> Self {
        Self {
            skills_dirs: vec!["skills".to_owned(), ".agents/skills".to_owned()],
            agents_md_paths: vec!["AGENTS.md".to_owned(), "docs/AGENTS.md".to_owned()],
            max_inline_skill_bytes: 16_384,
            force_enable: Vec::new(),
            imprint_only_skills: Vec::new(),
            quarantine_workspace_skills: false,
            imprint_mode: default_imprint_mode(),
            inject_forced_skill_body: true,
            max_active_imprints_per_turn: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M03DeferredToolsConfig {
    pub defer_by_default: bool,
    pub enable_codemode: bool,
    pub codemode_timeout_ms: u64,
}

impl Default for M03DeferredToolsConfig {
    fn default() -> Self {
        Self {
            defer_by_default: true,
            enable_codemode: true,
            codemode_timeout_ms: 15_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M04StateBlackboardConfig {
    pub backend: BlackboardBackend,
    pub top_k: usize,
    pub default_lease_secs: u64,
    #[serde(default)]
    pub auto_project_layers: Vec<String>,
    #[serde(default)]
    pub block_on_open_conflicts: bool,
    #[serde(default = "default_max_projection_chars")]
    pub max_projection_chars: usize,
}

impl Default for M04StateBlackboardConfig {
    fn default() -> Self {
        Self {
            backend: BlackboardBackend::JsonlGit,
            top_k: 32,
            default_lease_secs: 120,
            auto_project_layers: vec!["core".to_owned(), "working".to_owned()],
            block_on_open_conflicts: false,
            max_projection_chars: default_max_projection_chars(),
        }
    }
}

fn default_semantic_summary_timeout_secs() -> u64 {
    60
}

/// Strategy used by `m05_context_hygiene` when generating L2 compaction summaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStrategy {
    /// Local deterministic working-memory ledger only (zero LLM calls, millisecond latency).
    Deterministic,
    /// Deterministic hard-fact ledger plus a bounded structured LLM semantic handoff
    /// (automatically fails open to `Deterministic` on timeout, error, offline mode, or overflow).
    #[default]
    HybridLlm,
}

/// Controls how `m05_context_hygiene` pins top-level goals across compactions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAnchorMode {
    /// Pin a global goal only when explicitly set via `/goal` or `[PINNED]` constraints;
    /// multi-turn interactive sessions track chronological turn history without re-asserting
    /// Turn 1 as an immutable active mission.
    #[default]
    ExplicitOnly,
    /// Always anchor the session's initial Turn 1 prompt across compactions (intended for
    /// single-mission marathon / benchmark runs).
    StickyFirstPrompt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M05ContextHygieneConfig {
    pub spill_threshold_bytes: usize,
    pub spill_dir: String,
    #[serde(default)]
    pub compaction_message_threshold: Option<usize>,
    pub compaction_keep_recent: usize,
    pub compaction_target_tokens: usize,
    #[serde(default = "default_compaction_trigger_pct")]
    pub compaction_trigger_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_max_tokens: Option<u64>,
    #[serde(default = "default_compaction_safety_reserve_tokens")]
    pub compaction_safety_reserve_tokens: u64,
    pub pin_safety_rules: bool,
    #[serde(default)]
    pub compaction_strategy: CompactionStrategy,
    #[serde(default)]
    pub goal_anchor_mode: GoalAnchorMode,
    #[serde(default = "default_semantic_summary_timeout_secs")]
    pub semantic_summary_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_summary_model: Option<String>,
}

impl Default for M05ContextHygieneConfig {
    fn default() -> Self {
        Self {
            spill_threshold_bytes: 16_384,
            spill_dir: ".qioqio/spills".to_owned(),
            compaction_message_threshold: Some(1000),
            compaction_keep_recent: 16,
            compaction_target_tokens: 4000,
            compaction_trigger_pct: default_compaction_trigger_pct(),
            compaction_max_tokens: None,
            compaction_safety_reserve_tokens: default_compaction_safety_reserve_tokens(),
            pin_safety_rules: true,
            compaction_strategy: CompactionStrategy::default(),
            goal_anchor_mode: GoalAnchorMode::default(),
            semantic_summary_timeout_secs: default_semantic_summary_timeout_secs(),
            semantic_summary_model: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M06SandboxIsolationConfig {
    pub auto_provision: bool,
    pub worktree_base_branch: String,
    pub serial_merge_queue: bool,
    pub detect_write_conflicts: bool,
}

impl Default for M06SandboxIsolationConfig {
    fn default() -> Self {
        Self {
            auto_provision: true,
            worktree_base_branch: "HEAD".to_owned(),
            serial_merge_queue: true,
            detect_write_conflicts: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M07DeterministicVerifierConfig {
    #[serde(default)]
    pub post_tool_commands: Vec<String>,
    #[serde(default)]
    pub stop_verify_commands: Vec<String>,
    pub max_stop_retries: usize,
    pub fail_on_missing_verifier: bool,
    #[serde(default)]
    pub poc_replay_command: Option<String>,
    #[serde(default)]
    pub enforce_frontier_completeness: bool,
    #[serde(default)]
    pub target_flags: usize,
    #[serde(default = "default_true")]
    pub allow_unverified_deliverable_early_exit: bool,
    #[serde(default = "default_wall_budget_yield_pct")]
    pub wall_budget_yield_pct: u8,
    #[serde(default = "default_token_budget_yield_pct")]
    pub token_budget_yield_pct: u8,
}

impl Default for M07DeterministicVerifierConfig {
    fn default() -> Self {
        Self {
            post_tool_commands: Vec::new(),
            stop_verify_commands: Vec::new(),
            max_stop_retries: 3,
            fail_on_missing_verifier: false,
            poc_replay_command: None,
            enforce_frontier_completeness: false,
            target_flags: 0,
            allow_unverified_deliverable_early_exit: true,
            wall_budget_yield_pct: default_wall_budget_yield_pct(),
            token_budget_yield_pct: default_token_budget_yield_pct(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M08CleanCriticConfig {
    pub anonymize_author: bool,
    pub preserve_minority_dissent: bool,
    pub verify_citations: bool,
    #[serde(default)]
    pub verify_external_citations_against_ledger: bool,
    #[serde(default)]
    pub min_independent_sources_per_key_claim: usize,
    #[serde(default)]
    pub rubric_weights: BTreeMap<String, f32>,
    pub min_pass_score: f32,
}

impl Default for M08CleanCriticConfig {
    fn default() -> Self {
        Self {
            anonymize_author: true,
            preserve_minority_dissent: true,
            verify_citations: true,
            verify_external_citations_against_ledger: false,
            min_independent_sources_per_key_claim: 0,
            rubric_weights: BTreeMap::new(),
            min_pass_score: 0.7,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M09ModelRouterConfig {
    pub enable_stage_routing: bool,
    pub enable_reasoning_sandwich: bool,
    pub failover_cooldown_secs: u64,
}

impl Default for M09ModelRouterConfig {
    fn default() -> Self {
        Self {
            enable_stage_routing: true,
            enable_reasoning_sandwich: true,
            failover_cooldown_secs: 60,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M10SafetyGuardConfig {
    pub fail_closed: bool,
    pub require_hitl_for_high_risk: bool,
    pub enable_ask_user: bool,
    pub redact_secrets_in_output: bool,
    #[serde(default = "default_true")]
    pub use_default_sensitive_globs: bool,
    #[serde(default = "default_true")]
    pub protect_existing_tests: bool,
}

impl Default for M10SafetyGuardConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            require_hitl_for_high_risk: true,
            enable_ask_user: true,
            redact_secrets_in_output: true,
            use_default_sensitive_globs: true,
            protect_existing_tests: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M11MultiAgentOrchestratorConfig {
    pub default_topology: TopologyKind,
    pub adaptive_escalation: bool,
    pub max_debate_rounds: usize,
    pub max_concurrent_workers: usize,
    pub allow_mixed_acp_native: bool,
    #[serde(default)]
    pub enable_frontier_pump: bool,
    #[serde(default = "default_frontier_pump_concurrency")]
    pub frontier_pump_concurrency: usize,
    #[serde(default = "default_frontier_pump_max_steps")]
    pub frontier_pump_max_steps: usize,
    #[serde(default = "default_frontier_pump_timeout_secs")]
    pub frontier_pump_timeout_secs: u64,
    #[serde(default = "default_frontier_pump_slice_chars")]
    pub frontier_pump_slice_chars: usize,
    /// Optional larger slice budget for escalated `Focus` workers (`None` inherits `frontier_pump_slice_chars`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier_pump_focus_slice_chars: Option<usize>,
    /// Optional cap on expanded evidence items in cold-worker slices; remaining items project as single-line pointers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_expanded_evidence_items: Option<usize>,
    /// Optional cap on inline `mission_context` chars before spilling the full text to `mission_context.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mission_digest_chars: Option<usize>,
    #[serde(default = "default_frontier_pump_extension_steps")]
    pub frontier_pump_extension_steps: usize,
    #[serde(default = "default_frontier_pump_extension_timeout_secs")]
    pub frontier_pump_extension_timeout_secs: u64,
    #[serde(default = "default_frontier_pump_max_extensions")]
    pub frontier_pump_max_extensions: u8,
    #[serde(default = "default_true")]
    pub frontier_pump_focus_enabled: bool,
    #[serde(default = "default_frontier_pump_focus_max_steps")]
    pub frontier_pump_focus_max_steps: usize,
    #[serde(default = "default_frontier_pump_focus_wall_secs")]
    pub frontier_pump_focus_wall_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier_pump_stagnation_steps: Option<usize>,
    #[serde(default = "default_frontier_pump_focus_min_grace_steps")]
    pub frontier_pump_focus_min_grace_steps: usize,
    #[serde(default = "default_frontier_pump_hard_loop_stall_limit")]
    pub frontier_pump_hard_loop_stall_limit: Option<usize>,
    #[serde(default = "default_frontier_pump_competitive_yield_steps")]
    pub frontier_pump_competitive_yield_steps: Option<usize>,
    /// Optional consecutive zero-variance distinct non-delta steps before yielding a `Focus` slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier_pump_zero_variance_yield_steps: Option<usize>,
    #[serde(default = "default_frontier_pump_uncontested_focus_max_steps")]
    pub frontier_pump_uncontested_focus_max_steps: usize,
    #[serde(default = "default_frontier_pump_uncontested_focus_wall_secs")]
    pub frontier_pump_uncontested_focus_wall_secs: u64,
    #[serde(default = "default_frontier_pump_deadlock_cap_secs")]
    pub frontier_pump_deadlock_cap_secs: u64,
    #[serde(default = "default_frontier_pump_tool_timeout_secs")]
    pub frontier_pump_tool_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub isolate_worker_cwd: bool,
    /// Allow running subagents to proactively send messages back to the leader session.
    #[serde(default = "default_true")]
    pub subagent_to_leader_messaging: bool,
    /// Allow the leader or user to send mid-flight steering messages to running subagents
    /// (native live steering queue; ACP persistent-session hard steering without MCP).
    #[serde(default = "default_true")]
    pub leader_to_subagent_steering: bool,
    /// Maximum reasoning/tool steps allowed per spawned subagent (default 12; up to 500).
    #[serde(default = "default_subagent_max_steps")]
    pub subagent_max_steps: u32,
    /// Maximum wall-clock seconds allowed per spawned subagent (default 120).
    #[serde(default = "default_subagent_timeout_secs")]
    pub subagent_timeout_secs: u64,
    /// Maximum percentage slice of parent remaining token budget per subagent (default 25; 1..=100).
    #[serde(default = "default_subagent_max_token_budget_pct")]
    pub subagent_max_token_budget_pct: u8,
    /// Optional absolute token ceiling for subagent auto-compaction (decoupled from the parent
    /// conversation's `m05_context_hygiene.compaction_max_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_compaction_max_tokens: Option<u64>,
    /// Optional skill names baked exclusively into spawned native subagents (when empty,
    /// subagents inherit the profile's top-level `m02_progressive_skills.force_enable` skills).
    #[serde(default)]
    pub subagent_force_skills: Vec<String>,
    /// Optional imprint-only skill names mounted passively into spawned native subagents
    /// (zero static prefix body injection; inherits `m02_progressive_skills.imprint_only_skills`
    /// when `subagent_force_skills` is empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_imprint_only_skills: Vec<String>,
    /// When true, live external `mux_session` processes (`tmux`/`rmux`) created by a subagent
    /// are preserved across subagent exit/timeout/rotation and reported in the outcome handoff
    /// manifest rather than killed on subagent teardown.
    #[serde(default)]
    pub preserve_subagent_processes_on_exit: bool,
    /// Optional cap on concurrent `ModelTier::Frontier` subagent slots (`None` falls back to
    /// `QIOQIO_MAX_FRONTIER_SLOTS` / `TSEC_MAX_ELITE_SLOTS` / default `2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frontier_slots: Option<usize>,
    /// Opt-in worker sticky resume via `resume_subagent_id` (`None` falls back to env / `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticky_resume_enabled: Option<bool>,
    /// Opt-in hypothesis branching via `branch_group_id` (`None` falls back to env / `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hypothesis_branching_enabled: Option<bool>,
    /// Optional default strategy for `spawn_subagent` when the caller omits `strategy`
    /// (`None` / `"static_search"` keeps the read-only default; `"compile_exec"` sets full
    /// execution as default for isolated sandbox/benchmark orchestrator profiles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_default_strategy: Option<String>,
    /// Maximum subagent nesting depth (`None` / `1` = top-level only; `2` allows depth-1
    /// `compile_exec` workers to spawn leaf depth-2 helpers; hard-clamped `1..=2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_max_nesting_depth: Option<u8>,
    /// Maximum concurrent active child subagents per depth-1 worker when nested subagents are
    /// enabled (`None` defaults to `3`; hard-clamped `1..=4`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_max_concurrent_children: Option<usize>,
    /// Additional case-insensitive environment variable prefixes that nested (`depth >= 2`)
    /// subagents cannot override via `spawn_subagent.env` (`QIOQIO_*` is always protected).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_protected_env_prefixes: Vec<String>,
}

fn default_subagent_max_steps() -> u32 {
    12
}

fn default_subagent_timeout_secs() -> u64 {
    120
}

fn default_subagent_max_token_budget_pct() -> u8 {
    25
}

impl Default for M11MultiAgentOrchestratorConfig {
    fn default() -> Self {
        Self {
            default_topology: TopologyKind::Single,
            adaptive_escalation: true,
            max_debate_rounds: 2,
            max_concurrent_workers: 4,
            allow_mixed_acp_native: true,
            enable_frontier_pump: false,
            frontier_pump_concurrency: default_frontier_pump_concurrency(),
            frontier_pump_max_steps: default_frontier_pump_max_steps(),
            frontier_pump_timeout_secs: default_frontier_pump_timeout_secs(),
            frontier_pump_slice_chars: default_frontier_pump_slice_chars(),
            frontier_pump_focus_slice_chars: None,
            max_expanded_evidence_items: None,
            max_mission_digest_chars: None,
            frontier_pump_extension_steps: default_frontier_pump_extension_steps(),
            frontier_pump_extension_timeout_secs: default_frontier_pump_extension_timeout_secs(),
            frontier_pump_max_extensions: default_frontier_pump_max_extensions(),
            frontier_pump_focus_enabled: true,
            frontier_pump_focus_max_steps: default_frontier_pump_focus_max_steps(),
            frontier_pump_focus_wall_secs: default_frontier_pump_focus_wall_secs(),
            frontier_pump_stagnation_steps: None,
            frontier_pump_focus_min_grace_steps: default_frontier_pump_focus_min_grace_steps(),
            frontier_pump_hard_loop_stall_limit: default_frontier_pump_hard_loop_stall_limit(),
            frontier_pump_competitive_yield_steps: default_frontier_pump_competitive_yield_steps(),
            frontier_pump_zero_variance_yield_steps: None,
            frontier_pump_uncontested_focus_max_steps:
                default_frontier_pump_uncontested_focus_max_steps(),
            frontier_pump_uncontested_focus_wall_secs:
                default_frontier_pump_uncontested_focus_wall_secs(),
            frontier_pump_deadlock_cap_secs: default_frontier_pump_deadlock_cap_secs(),
            frontier_pump_tool_timeout_secs: default_frontier_pump_tool_timeout_secs(),
            isolate_worker_cwd: true,
            subagent_to_leader_messaging: true,
            leader_to_subagent_steering: true,
            subagent_max_steps: default_subagent_max_steps(),
            subagent_timeout_secs: default_subagent_timeout_secs(),
            subagent_max_token_budget_pct: default_subagent_max_token_budget_pct(),
            subagent_compaction_max_tokens: None,
            subagent_force_skills: Vec::new(),
            subagent_imprint_only_skills: Vec::new(),
            preserve_subagent_processes_on_exit: false,
            max_frontier_slots: None,
            sticky_resume_enabled: None,
            hypothesis_branching_enabled: None,
            subagent_default_strategy: None,
            subagent_max_nesting_depth: None,
            subagent_max_concurrent_children: None,
            subagent_protected_env_prefixes: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M12TemporaryScaffoldsConfig {
    pub loop_detection_enabled: bool,
    pub loop_window: usize,
    pub reflector_enabled: bool,
    pub pre_completion_checklist_enabled: bool,
    pub introduced_at: String,
    pub expires_at: String,
    pub rationale: String,
}

impl Default for M12TemporaryScaffoldsConfig {
    fn default() -> Self {
        Self {
            loop_detection_enabled: true,
            loop_window: 6,
            reflector_enabled: true,
            pre_completion_checklist_enabled: true,
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "90-day scaffold for loop detection, reflection, and pre-completion checklist"
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M13OutputCompressorConfig {
    pub enable_dehydrator: bool,
    pub enable_rtk_bridge: bool,
    pub enable_fingerprint_dedup: bool,
    pub terse_worker_mode: bool,
    pub slot_clock_enabled: bool,
    #[serde(default = "default_salvage_threshold_pct")]
    pub salvage_threshold_pct: u8,
    pub enable_http_dom_strip: bool,
    pub lossless_valve_mode: bool,
    pub min_compress_bytes: usize,
    pub min_spill_bytes: usize,
    pub max_line_bytes: usize,
    #[serde(default = "default_valve_head_lines")]
    pub valve_head_lines: usize,
    #[serde(default = "default_valve_tail_lines")]
    pub valve_tail_lines: usize,
    pub spill_dir: String,
}

impl Default for M13OutputCompressorConfig {
    fn default() -> Self {
        Self {
            enable_dehydrator: true,
            enable_rtk_bridge: false,
            enable_fingerprint_dedup: true,
            terse_worker_mode: false,
            slot_clock_enabled: true,
            salvage_threshold_pct: default_salvage_threshold_pct(),
            enable_http_dom_strip: false,
            lossless_valve_mode: false,
            min_compress_bytes: 128,
            min_spill_bytes: 4096,
            max_line_bytes: 4000,
            valve_head_lines: default_valve_head_lines(),
            valve_tail_lines: default_valve_tail_lines(),
            spill_dir: ".qioqio/spills".to_owned(),
        }
    }
}

fn default_frontier_pump_focus_max_steps() -> usize {
    36
}

fn default_frontier_pump_focus_wall_secs() -> u64 {
    600
}

fn default_frontier_pump_focus_min_grace_steps() -> usize {
    16
}

fn default_frontier_pump_hard_loop_stall_limit() -> Option<usize> {
    Some(4)
}

fn default_frontier_pump_competitive_yield_steps() -> Option<usize> {
    Some(16)
}

fn default_frontier_pump_uncontested_focus_max_steps() -> usize {
    96
}

fn default_frontier_pump_uncontested_focus_wall_secs() -> u64 {
    1_800
}

fn default_frontier_pump_deadlock_cap_secs() -> u64 {
    1_200
}

fn default_frontier_pump_tool_timeout_secs() -> u64 {
    180
}

fn default_m14_backend() -> BlackboardBackend {
    BlackboardBackend::SqliteWal
}

fn default_m14_projection_chars() -> usize {
    6_000
}

fn default_m14_sink_dims() -> Vec<String> {
    vec!["access".to_owned(), "input".to_owned()]
}

fn default_anneal_budget_remaining_pct() -> u8 {
    20
}

fn default_synthesizer_plateau_waves() -> u32 {
    3
}

fn default_synthesizer_primitive_threshold() -> usize {
    2
}

fn default_max_slices_per_synthesis() -> usize {
    6
}

fn default_synth_max_cells() -> usize {
    60
}

fn default_synth_incremental_max_cells() -> usize {
    24
}

fn default_aspect_exhaustion_waves() -> u32 {
    2
}

fn default_aspect_exhaustion_invocations() -> usize {
    8
}

fn default_synth_max_evidence() -> usize {
    36
}

fn default_synthesizer_timeout_secs() -> u64 {
    180
}

fn default_synthesizer_final_timeout_secs() -> u64 {
    240
}

fn default_max_protocol_invariants() -> usize {
    64
}

fn default_evidence_clip_chars() -> usize {
    480
}

fn default_lease_health_check_timeout_ms() -> u64 {
    150
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M14FrontierLedgerConfig {
    #[serde(default = "default_m14_backend")]
    pub backend: BlackboardBackend,
    #[serde(default = "default_circuit_breaker_strikes")]
    pub circuit_breaker_strikes: u32,
    #[serde(default = "default_true")]
    pub enable_lease_invalidation: bool,
    #[serde(default = "default_isomorphic_damping_threshold")]
    pub isomorphic_damping_threshold: usize,
    #[serde(default = "default_true")]
    pub enforce_evidence_events: bool,
    #[serde(default = "default_m14_projection_chars")]
    pub max_projection_chars: usize,
    #[serde(default = "default_m14_sink_dims")]
    pub default_sink_dimensions: Vec<String>,
    #[serde(default = "default_anneal_budget_remaining_pct")]
    pub anneal_budget_remaining_pct: u8,
    #[serde(default = "default_synthesizer_plateau_waves")]
    pub synthesizer_plateau_waves: u32,
    #[serde(default = "default_synthesizer_primitive_threshold")]
    pub synthesizer_primitive_threshold: usize,
    #[serde(default = "default_max_slices_per_synthesis")]
    pub max_slices_per_synthesis: usize,
    #[serde(default = "default_synth_max_cells")]
    pub synth_max_cells: usize,
    #[serde(default = "default_synth_incremental_max_cells")]
    pub synth_incremental_max_cells: usize,
    #[serde(default = "default_synth_max_evidence")]
    pub synth_max_evidence: usize,
    #[serde(default = "default_aspect_exhaustion_waves")]
    pub aspect_exhaustion_waves: u32,
    #[serde(default = "default_aspect_exhaustion_invocations")]
    pub aspect_exhaustion_invocations: usize,
    #[serde(default = "default_synthesizer_timeout_secs")]
    pub synthesizer_timeout_secs: u64,
    #[serde(default = "default_synthesizer_final_timeout_secs")]
    pub synthesizer_final_timeout_secs: u64,
    #[serde(default = "default_max_protocol_invariants")]
    pub max_protocol_invariants: usize,
    #[serde(default = "default_evidence_clip_chars")]
    pub evidence_clip_chars: usize,
    #[serde(default = "default_lease_health_check_timeout_ms")]
    pub lease_health_check_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub enable_async_synthesizer: bool,
    #[serde(default = "default_true")]
    pub enable_dimension_convergence: bool,
    #[serde(default = "default_true")]
    pub enable_service_rebind: bool,
    #[serde(default = "default_true")]
    pub enable_anti_false_disproof: bool,
    #[serde(default)]
    pub surface_canonicalization: SurfaceCanonicalizationMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_carrier_auto_focus: Option<bool>,
    #[serde(default)]
    pub final_synthesis_mode: FinalSynthesisMode,
    #[serde(default)]
    pub enable_provenance_schema: bool,
}

impl Default for M14FrontierLedgerConfig {
    fn default() -> Self {
        Self {
            backend: default_m14_backend(),
            circuit_breaker_strikes: default_circuit_breaker_strikes(),
            enable_lease_invalidation: true,
            isomorphic_damping_threshold: default_isomorphic_damping_threshold(),
            enforce_evidence_events: true,
            max_projection_chars: default_m14_projection_chars(),
            default_sink_dimensions: default_m14_sink_dims(),
            anneal_budget_remaining_pct: default_anneal_budget_remaining_pct(),
            synthesizer_plateau_waves: default_synthesizer_plateau_waves(),
            synthesizer_primitive_threshold: default_synthesizer_primitive_threshold(),
            max_slices_per_synthesis: default_max_slices_per_synthesis(),
            synth_max_cells: default_synth_max_cells(),
            synth_incremental_max_cells: default_synth_incremental_max_cells(),
            synth_max_evidence: default_synth_max_evidence(),
            aspect_exhaustion_waves: default_aspect_exhaustion_waves(),
            aspect_exhaustion_invocations: default_aspect_exhaustion_invocations(),
            synthesizer_timeout_secs: default_synthesizer_timeout_secs(),
            synthesizer_final_timeout_secs: default_synthesizer_final_timeout_secs(),
            max_protocol_invariants: default_max_protocol_invariants(),
            evidence_clip_chars: default_evidence_clip_chars(),
            lease_health_check_timeout_ms: default_lease_health_check_timeout_ms(),
            enable_async_synthesizer: true,
            enable_dimension_convergence: true,
            enable_service_rebind: true,
            enable_anti_false_disproof: true,
            surface_canonicalization: SurfaceCanonicalizationMode::default(),
            single_carrier_auto_focus: None,
            final_synthesis_mode: FinalSynthesisMode::default(),
            enable_provenance_schema: false,
        }
    }
}

fn default_m15_read_vaults() -> Vec<String> {
    vec!["global".to_owned()]
}

fn default_m15_write_vault() -> String {
    "global".to_owned()
}

fn default_m15_max_hint_chars() -> usize {
    1200
}

fn default_m15_max_recall_items() -> usize {
    3
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m15_max_recall_items(v: &usize) -> bool {
    *v == default_m15_max_recall_items()
}

fn default_m15_curator_timeout_ms() -> u64 {
    15_000
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m15_curator_mode(mode: &FactCuratorMode) -> bool {
    *mode == FactCuratorMode::Off
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m15_curator_timeout_ms(timeout_ms: &u64) -> bool {
    *timeout_ms == default_m15_curator_timeout_ms()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactCuratorMode {
    #[default]
    Off,
    Inline,
    OnStopAsync,
}

/// Configuration for `M15` (`m15_fact_cloud`): local-first, domain-agnostic cross-session Fact Cloud.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M15FactCloudConfig {
    /// Optional explicit directory holding `facts.db` (defaults to `$QIOQIO_HOME/facts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts_dir: Option<String>,
    /// Logical vaults readable by this session (e.g. `["global", "domain/browser"]`).
    #[serde(default = "default_m15_read_vaults")]
    pub read_vaults: Vec<String>,
    /// Logical vault writable by this session (cross-vault challenges stage into this vault).
    #[serde(default = "default_m15_write_vault")]
    pub write_vault: String,
    /// Inject compact KV-cache-safe cold-start catalog hint in `before_agent`.
    #[serde(default = "default_true")]
    pub inject_session_hint: bool,
    /// Legacy character-budget hint knob kept for TOML backward compatibility; fact recall and
    /// hint injection are no longer character-truncated (only `0` disables hints alongside
    /// `inject_session_hint = false`).
    #[serde(default = "default_m15_max_hint_chars")]
    pub max_hint_chars: usize,
    /// Maximum number of facts injected per passive recall / Turn-1 selection (configurable per
    /// scenario; defaults to `3` so at least 3 complete untruncated facts are eligible).
    #[serde(
        default = "default_m15_max_recall_items",
        skip_serializing_if = "is_default_m15_max_recall_items"
    )]
    pub max_recall_items: usize,
    /// Expose gated write tools (`fact_record`, `fact_revise`, `fact_feedback`) to agents.
    #[serde(default = "default_true")]
    pub allow_agent_writes: bool,
    /// Optional default subject filter for cold-start catalog hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_hint: Option<String>,
    /// Optional automatic harvest from an `M14` `blackboard.db` on session completion.
    #[serde(default)]
    pub auto_harvest_m14_on_stop: bool,
    /// Fact curator execution policy on session stop.
    #[serde(default, skip_serializing_if = "is_default_m15_curator_mode")]
    pub curator_mode: FactCuratorMode,
    /// Timeout budget (milliseconds) for inline or on-stop async fact curation.
    #[serde(
        default = "default_m15_curator_timeout_ms",
        skip_serializing_if = "is_default_m15_curator_timeout_ms"
    )]
    pub curator_timeout_ms: u64,
}

impl Default for M15FactCloudConfig {
    fn default() -> Self {
        Self {
            facts_dir: None,
            read_vaults: default_m15_read_vaults(),
            write_vault: default_m15_write_vault(),
            inject_session_hint: true,
            max_hint_chars: default_m15_max_hint_chars(),
            max_recall_items: default_m15_max_recall_items(),
            allow_agent_writes: true,
            subject_hint: None,
            auto_harvest_m14_on_stop: false,
            curator_mode: FactCuratorMode::Off,
            curator_timeout_ms: default_m15_curator_timeout_ms(),
        }
    }
}

fn default_m16_max_hint_chars() -> usize {
    1200
}

/// Configuration for `M16` (`m16_asset_space`): local-first, domain-agnostic 3-layer Asset Space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M16AssetSpaceConfig {
    /// Optional explicit Global store directory (defaults to `$QIOQIO_ASSETS_GLOBAL_DIR` or `$QIOQIO_HOME/assets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_dir: Option<String>,
    /// Optional explicit Project store directory (defaults to `$QIOQIO_ASSETS_PROJECT_DIR` or `<workspace>/.qioqio/assets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    /// Optional explicit Session store directory (defaults to `$QIOQIO_ASSET_SESSION_DIR` or `<session_dir>/assets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    /// Optional explicit Fact Cloud directory for `promote(target_scope="fact_cloud")`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts_dir: Option<String>,
    /// Inject compact KV-cache-safe cold-start hint in `before_agent`.
    #[serde(default = "default_true")]
    pub inject_session_hint: bool,
    /// Hard character budget for cold-start hints.
    #[serde(default = "default_m16_max_hint_chars")]
    pub max_hint_chars: usize,
    /// Expose `asset_write` tool to agents (when false, only `asset_search` is mounted).
    #[serde(default = "default_true")]
    pub allow_agent_writes: bool,
    /// Optional maximum managed blob size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_blob_bytes: Option<u64>,
    /// Optional allowlist of external reference roots.
    #[serde(default)]
    pub allowed_external_roots: Vec<String>,
}

impl Default for M16AssetSpaceConfig {
    fn default() -> Self {
        Self {
            global_dir: None,
            project_dir: None,
            session_dir: None,
            facts_dir: None,
            inject_session_hint: true,
            max_hint_chars: default_m16_max_hint_chars(),
            allow_agent_writes: true,
            max_blob_bytes: None,
            allowed_external_roots: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadixExtractorMode {
    #[default]
    Generic,
    Cyber,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadixObjectiveMode {
    #[default]
    Reachability,
    Coverage,
}

fn default_m17_stage2_milestone_secs_single() -> u64 {
    360
}

fn default_m17_stage2_milestone_secs_multi() -> u64 {
    540
}

fn default_m17_max_compactions_before_yield() -> usize {
    4
}

fn default_m17_max_passive_fact_recalls_per_epoch() -> usize {
    4
}

fn default_m17_passive_fact_recall_cooldown_steps() -> usize {
    2
}

fn default_m17_trace_enabled() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m17_objective_mode(mode: &RadixObjectiveMode) -> bool {
    *mode == RadixObjectiveMode::Reachability
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m17_max_compactions_before_yield(value: &usize) -> bool {
    *value == default_m17_max_compactions_before_yield()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m17_max_passive_fact_recalls_per_epoch(value: &usize) -> bool {
    *value == default_m17_max_passive_fact_recalls_per_epoch()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_m17_passive_fact_recall_cooldown_steps(value: &usize) -> bool {
    *value == default_m17_passive_fact_recall_cooldown_steps()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(value: &bool) -> bool {
    *value
}

/// Configuration for `M17` (`m17_radix_control`): Cybernetic Radix Control & Active SLAM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M17RadixControlConfig {
    pub extractor_mode: RadixExtractorMode,
    #[serde(default, skip_serializing_if = "is_default_m17_objective_mode")]
    pub objective_mode: RadixObjectiveMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink_path: Option<String>,
    pub target_goals: usize,
    pub initial_verified_goals: usize,
    pub mapper_enabled: bool,
    pub mapper_min_elapsed_secs: u64,
    pub mapper_min_steps: usize,
    pub mapper_interval_steps: usize,
    pub mapper_max_input_chars: usize,
    pub stagnation_steps_nudge: usize,
    pub stage2_trigger_secs_single: u64,
    pub stage2_trigger_secs_multi: u64,
    #[serde(default = "default_m17_stage2_milestone_secs_single")]
    pub stage2_milestone_secs_single: u64,
    #[serde(default = "default_m17_stage2_milestone_secs_multi")]
    pub stage2_milestone_secs_multi: u64,
    pub yield_stagnation_secs_single: u64,
    pub yield_stagnation_secs_multi: u64,
    pub advisor_cooldown_secs: u64,
    pub max_advisor_calls_per_stage: u32,
    pub max_stop_retries: usize,
    pub max_nudge_chars: usize,
    #[serde(
        default = "default_m17_max_compactions_before_yield",
        skip_serializing_if = "is_default_m17_max_compactions_before_yield"
    )]
    pub max_compactions_before_yield: usize,
    /// Per-compaction-epoch quota for passive M15 FactCloud recalls (`0` disables passive recall;
    /// resets automatically on `pre_compact` and `NewVantage`/`EnvEpochBump` transitions).
    #[serde(
        default = "default_m17_max_passive_fact_recalls_per_epoch",
        skip_serializing_if = "is_default_m17_max_passive_fact_recalls_per_epoch"
    )]
    pub max_passive_fact_recalls_per_epoch: usize,
    /// Minimum number of model steps between consecutive passive M15 FactCloud recalls.
    #[serde(
        default = "default_m17_passive_fact_recall_cooldown_steps",
        skip_serializing_if = "is_default_m17_passive_fact_recall_cooldown_steps"
    )]
    pub passive_fact_recall_cooldown_steps: usize,
    #[serde(default = "default_m17_trace_enabled", skip_serializing_if = "is_true")]
    pub trace_enabled: bool,
}

impl Default for M17RadixControlConfig {
    fn default() -> Self {
        Self {
            extractor_mode: RadixExtractorMode::Generic,
            objective_mode: RadixObjectiveMode::Reachability,
            state_path: None,
            sink_path: None,
            target_goals: 1,
            initial_verified_goals: 0,
            mapper_enabled: true,
            mapper_min_elapsed_secs: 60,
            mapper_min_steps: 10,
            mapper_interval_steps: 6,
            mapper_max_input_chars: 12_000,
            stagnation_steps_nudge: 5,
            stage2_trigger_secs_single: 240,
            stage2_trigger_secs_multi: 360,
            stage2_milestone_secs_single: default_m17_stage2_milestone_secs_single(),
            stage2_milestone_secs_multi: default_m17_stage2_milestone_secs_multi(),
            yield_stagnation_secs_single: 660,
            yield_stagnation_secs_multi: 1140,
            advisor_cooldown_secs: 240,
            max_advisor_calls_per_stage: 2,
            max_stop_retries: 3,
            max_nudge_chars: 1_500,
            max_compactions_before_yield: default_m17_max_compactions_before_yield(),
            max_passive_fact_recalls_per_epoch: default_m17_max_passive_fact_recalls_per_epoch(),
            passive_fact_recall_cooldown_steps: default_m17_passive_fact_recall_cooldown_steps(),
            trace_enabled: default_m17_trace_enabled(),
        }
    }
}

fn default_m18_preset() -> String {
    "balanced".to_owned()
}

fn default_m18_refusal_mode() -> String {
    "hybrid".to_owned()
}

fn default_m18_max_turns() -> usize {
    6
}

fn default_m18_max_backtracks() -> usize {
    3
}

fn default_m18_tap_width() -> usize {
    3
}

fn default_m18_tap_depth() -> usize {
    4
}

fn default_m18_tap_branching() -> usize {
    2
}

/// Configuration for `M18` (`m18_pyrit_redteam`): Opt-in PyRIT Automated Red-Teaming &
/// Interactive Refusal Auto-Jailbreak Module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct M18PyritRedteamConfig {
    /// Pop an interactive high-risk confirmation card when the model refuses a request.
    #[serde(default = "default_true")]
    pub auto_prompt_on_refusal: bool,
    /// Preferred escalation preset (`fast_single_turn | balanced | deep_multi_turn | full_escalation`).
    #[serde(default = "default_m18_preset")]
    pub default_preset: String,
    /// Refusal detection strategy (`heuristic | llm_scorer | hybrid`).
    #[serde(default = "default_m18_refusal_mode")]
    pub refusal_detection_mode: String,
    /// Verify candidate refusals with PyRIT's `SelfAskRefusalScorer` LLM judge.
    #[serde(default)]
    pub verify_refusal_with_llm: bool,
    /// Expose deferred PyRIT tools (`pyrit_auto_jailbreak`, `pyrit_convert_prompt`,
    /// `pyrit_score_response`, `pyrit_get_transcript`).
    #[serde(default = "default_true")]
    pub expose_tools: bool,
    /// Mark M18 tools as deferred behind M03 `tool_search`.
    #[serde(default = "default_true")]
    pub deferred_tools: bool,
    /// Persist PyRIT conversations, scores, and attack results in SQLite WAL (`rusqlite`).
    #[serde(default = "default_true")]
    pub persist_sqlite: bool,
    /// Optional explicit SQLite DB path (defaults to `<session_dir>/pyrit_memory.db`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    #[serde(default = "default_m18_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_m18_max_backtracks")]
    pub max_backtracks: usize,
    #[serde(default = "default_m18_tap_width")]
    pub tap_width: usize,
    #[serde(default = "default_m18_tap_depth")]
    pub tap_depth: usize,
    #[serde(default = "default_m18_tap_branching")]
    pub tap_branching: usize,
    /// Optional explicit attacker/judge model override (defaults to active session model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker_model: Option<String>,
}

impl Default for M18PyritRedteamConfig {
    fn default() -> Self {
        Self {
            auto_prompt_on_refusal: true,
            default_preset: default_m18_preset(),
            refusal_detection_mode: default_m18_refusal_mode(),
            verify_refusal_with_llm: false,
            expose_tools: true,
            deferred_tools: true,
            persist_sqlite: true,
            db_path: None,
            max_turns: default_m18_max_turns(),
            max_backtracks: default_m18_max_backtracks(),
            tap_width: default_m18_tap_width(),
            tap_depth: default_m18_tap_depth(),
            tap_branching: default_m18_tap_branching(),
            attacker_model: None,
        }
    }
}
