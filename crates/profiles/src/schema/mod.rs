use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub mod evolution;
pub mod inference_override;
pub mod model_roles;
pub mod plugins;
pub mod safety_sandbox;
pub mod validate;

pub use evolution::{CurateMode, EvolutionConfig, MIN_CURATE_COOLDOWN_HOURS};
pub use inference_override::{
    EffortDownshiftOverrideSpec, EffortPolicyOverride, GatewayThinkingMode, MinEffortFloorScope,
    ModelInferenceOverride, ReasoningGuardOverride, ReasoningGuardOverrideSpec,
    ReasoningGuardTierOverride, ReasoningSupervisorOverrideSpec, RoleBudgetTokensOverride,
    RoleEffortOverrides, RoleEffortsOverride, SoftPacingOverrideSpec, SpinDetectorOverrideSpec,
    SpinMode, WatermarkUnit, model_pattern_matches, resolve_merged_model_override,
    select_model_override,
};
pub use model_roles::{
    AcpTemplate, DriverKind, FailoverConfig, ModelDefaultsConfig, ReasoningSandwichConfig,
    RefusalDetectorModeConfig, RefusalExhaustedActionConfig, RefusalFailoverConfig, RoleBinding,
    ScenarioMetaConfig,
};
pub use plugins::{
    CompactionStrategy, FinalSynthesisMode, GoalAnchorMode, M01ExactSearchConfig,
    M02ProgressiveSkillsConfig, M03DeferredToolsConfig, M04StateBlackboardConfig,
    M05ContextHygieneConfig, M06SandboxIsolationConfig, M07DeterministicVerifierConfig,
    M08CleanCriticConfig, M09ModelRouterConfig, M10SafetyGuardConfig,
    M11MultiAgentOrchestratorConfig, M12TemporaryScaffoldsConfig, M13OutputCompressorConfig,
    M14FrontierLedgerConfig, M15FactCloudConfig, M16AssetSpaceConfig, M17RadixControlConfig,
    M18PyritRedteamConfig, PluginConfigs, PluginsConfig, RadixExtractorMode, SemanticSieveConfig,
    SurfaceCanonicalizationMode, WebResearchToolsConfig,
};
pub use safety_sandbox::{BudgetProfileConfig, SafetyConfig, SandboxConfig};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

pub const KNOWN_PLUGIN_IDS: &[&str] = &[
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
    "m14_frontier_ledger",
    "m15_fact_cloud",
    "m16_asset_space",
    "m17_radix_control",
    "m18_pyrit_redteam",
];

pub const SCAFFOLD_PLUGIN_IDS: &[&str] = &["m12_temporary_scaffolds"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopologyKind {
    #[default]
    Single,
    OrchestratorWorker,
    BlackboardSwarm,
    GroupDebate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlackboardBackend {
    #[default]
    JsonlGit,
    SqliteWal,
    InMemory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    #[default]
    Offline,
    ScopedWhitelist,
    Unrestricted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpPermissionPolicyConfig {
    #[default]
    ApproveSafeOnly,
    ApproveSafeAndBlackboard,
    ApproveBlackboardAndWorkspace,
    DelegateHitl,
    DenyAll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpMcpInjectionMode {
    #[default]
    AcpNative,
    PiMcpJson,
    Both,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub schema_version: u32,
    pub profile_name: String,
    #[serde(default)]
    pub description: String,
    pub model: ModelDefaultsConfig,
    pub scenario: ScenarioMetaConfig,
    #[serde(default)]
    pub evolution: EvolutionConfig,
    #[serde(default)]
    pub roles: BTreeMap<String, RoleBinding>,
    #[serde(default)]
    pub acp_templates: BTreeMap<String, AcpTemplate>,
    pub plugins: PluginsConfig,
    pub safety: SafetyConfig,
    pub sandbox: SandboxConfig,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            profile_name: "default".to_owned(),
            description: "Default qioqio-harness profile".to_owned(),
            model: ModelDefaultsConfig::default(),
            scenario: ScenarioMetaConfig::default(),
            evolution: EvolutionConfig::default(),
            roles: BTreeMap::new(),
            acp_templates: AcpTemplate::builtin_presets(),
            plugins: PluginsConfig::default(),
            safety: SafetyConfig::default(),
            sandbox: SandboxConfig::default(),
        }
    }
}

/// Auxiliary user-level UI/UX/Auth configuration sections extracted from
/// `[ui]`, `[ux]`, and `[auth]` top-level TOML tables prior to `ProfileConfig`
/// deserialization (preserving `#[serde(deny_unknown_fields)]` on `ProfileConfig`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserAuxConfig {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub default_ui: Option<String>,
    #[serde(default)]
    pub bell_on_idle: Option<bool>,
    #[serde(default)]
    pub hud_enabled: Option<bool>,
    /// Automatic session self-healing: when a turn fails on LLM quota exhaustion, the
    /// pending prompt is re-driven on a fixed interval until it succeeds or the user
    /// disables this. Defaults to enabled.
    #[serde(default)]
    pub self_heal: Option<bool>,
    /// Self-heal retry interval in seconds (default 300 = 5 minutes).
    #[serde(default)]
    pub self_heal_interval_secs: Option<u64>,
    #[serde(default)]
    pub recent_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<toml::Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ux: Option<toml::Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<toml::Table>,
}
