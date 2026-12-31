//! 4-layer declarative TOML profile loader (`$unset` merge) and 4-D task recommender.

pub mod adaptive;
pub mod capabilities;
pub mod error;
pub mod loader;
pub mod recommender;
pub mod schema;
pub mod team_presets;

pub use adaptive::{
    AdaptiveComplexityTier, AdaptivePluginPlan, HEAVY_COORDINATION_PLUGINS,
    SAFETY_CRITICAL_PLUGINS, classify_complexity_tier, plan_adaptive_plugins,
};
pub use error::{ProfileError, ProfileResult};
pub use loader::{
    APPEND_DIRECTIVE, CORE_DEFAULTS_TOML, CliOp, CliOverrides, FiveLayerSources, LoadedProfile,
    ProfileLoader, ProfileSource, QioqioHome, UNSET_SENTINEL, deep_merge_toml,
    extract_user_aux_config, load_effective_profile_with_user, strip_unset_sentinels,
};
pub use recommender::{
    CANONICAL_SCENARIOS, DEFAULT_LLM_CLASSIFIER_TIMEOUT, RecommendInput, RecommendationSource,
    SafetyLevel, TaskDiagnostics, TaskRecommendation, TaskRecommender, canonical_scenario_alias,
    default_plugin_bool_option_for_scenario, default_plugin_bool_options_for_scenario,
    default_plugins_for_scenario, known_default_plugins_for_scenario, normalize_scenario_name,
};
pub use schema::{
    AcpMcpInjectionMode, AcpPermissionPolicyConfig, AcpTemplate, BlackboardBackend,
    BudgetProfileConfig, CURRENT_SCHEMA_VERSION, CompactionStrategy, DriverKind,
    EffortDownshiftOverrideSpec, EffortPolicyOverride, FailoverConfig, FinalSynthesisMode,
    GatewayThinkingMode, GoalAnchorMode, KNOWN_PLUGIN_IDS, M01ExactSearchConfig,
    M02ProgressiveSkillsConfig, M03DeferredToolsConfig, M04StateBlackboardConfig,
    M05ContextHygieneConfig, M06SandboxIsolationConfig, M07DeterministicVerifierConfig,
    M08CleanCriticConfig, M09ModelRouterConfig, M10SafetyGuardConfig,
    M11MultiAgentOrchestratorConfig, M12TemporaryScaffoldsConfig, M13OutputCompressorConfig,
    M14FrontierLedgerConfig, M15FactCloudConfig, M16AssetSpaceConfig, M17RadixControlConfig,
    M18PyritRedteamConfig, MinEffortFloorScope, ModelDefaultsConfig, ModelInferenceOverride,
    NetworkPolicy,
    PluginConfigs, PluginsConfig, ProfileConfig, RadixExtractorMode, ReasoningGuardOverride,
    ReasoningGuardOverrideSpec, ReasoningGuardTierOverride, ReasoningSandwichConfig,
    ReasoningSupervisorOverrideSpec, RefusalDetectorModeConfig, RefusalExhaustedActionConfig,
    RefusalFailoverConfig, RoleBinding,
    RoleBudgetTokensOverride, RoleEffortOverrides, RoleEffortsOverride, SCAFFOLD_PLUGIN_IDS,
    SafetyConfig, SandboxConfig, ScenarioMetaConfig, SemanticSieveConfig, SoftPacingOverrideSpec,
    SpinDetectorOverrideSpec, SpinMode, SurfaceCanonicalizationMode, TopologyKind, UserAuxConfig,
    WatermarkUnit, WebResearchToolsConfig, model_pattern_matches, resolve_merged_model_override,
    select_model_override,
};
pub use team_presets::{
    TEAM_PRESETS_FILENAME, TeamPresetMemberSpec, TeamPresetSpec, TeamPresetsFile,
    builtin_team_presets, load_team_presets, normalize_member_handle, parse_team_presets_toml,
    validate_team_preset,
};

pub use qioqio_core::{
    BudgetLimits, CacheMode, Durability, ExecutorKind, ExecutorKindTag, ReasoningEffort,
    SandboxKind, SandboxSpec,
};
