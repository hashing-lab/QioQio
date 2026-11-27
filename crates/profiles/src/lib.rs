//! 4-layer declarative TOML profile loader (`$unset` merge) and 4-D task recommender.

pub mod error;
pub mod loader;
pub mod recommender;
pub mod schema;

pub use error::{ProfileError, ProfileResult};
pub use loader::{
    APPEND_DIRECTIVE, CORE_DEFAULTS_TOML, CliOp, CliOverrides, ProfileLoader, ProfileSource,
    UNSET_SENTINEL, deep_merge_toml, strip_unset_sentinels,
};
pub use recommender::{
    CANONICAL_SCENARIOS, DEFAULT_LLM_CLASSIFIER_TIMEOUT, RecommendInput, RecommendationSource,
    SafetyLevel, TaskDiagnostics, TaskRecommendation, TaskRecommender,
    default_plugins_for_scenario,
};
pub use schema::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, AcpTemplate, BlackboardBackend,
    BudgetProfileConfig, CURRENT_SCHEMA_VERSION, FailoverConfig, KNOWN_PLUGIN_IDS,
    M01ExactSearchConfig, M02ProgressiveSkillsConfig, M03DeferredToolsConfig,
    M04StateBlackboardConfig, M05ContextHygieneConfig, M06SandboxIsolationConfig,
    M07DeterministicVerifierConfig, M08CleanCriticConfig, M09ModelRouterConfig,
    M10SafetyGuardConfig, M11MultiAgentOrchestratorConfig, M12TemporaryScaffoldsConfig,
    ModelDefaultsConfig, NetworkPolicy, PluginConfigs, PluginsConfig, ProfileConfig,
    ReasoningSandwichConfig, RoleBinding, SCAFFOLD_PLUGIN_IDS, SafetyConfig, SandboxConfig,
    ScenarioMetaConfig, TopologyKind,
};

pub use qioqio_core::{
    BudgetLimits, CacheMode, Durability, ExecutorKind, ExecutorKindTag, ReasoningEffort,
    SandboxKind, SandboxSpec,
};
