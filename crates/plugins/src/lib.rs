//! Standard hot-pluggable M01–M12 `HarnessPlugin` implementations for `qioqio-harness`.

pub mod error;
pub mod m01_exact_search;
pub mod m02_progressive_skills;
pub mod m03_deferred_tools;
pub mod m04_state_blackboard;
pub mod m05_context_hygiene;
pub mod m06_sandbox_isolation;
pub mod m07_deterministic_verifier;
pub mod m08_clean_critic;
pub mod m09_model_router;
pub mod m10_safety_guard;
pub mod m11_multi_agent_orchestrator;
pub mod m12_temporary_scaffolds;

pub use qioqio_core::{Durability, HarnessPlugin, PluginMetadata};

pub use error::{PluginError, PluginResult};
pub use m01_exact_search::{AstGrepTool, AuditedRgTool, ExactSearchConfig, ExactSearchPlugin};
pub use m02_progressive_skills::{
    ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SkillCatalog, SkillEntry, SkillFrontmatter,
    SkillLoadTool, discover_skills, parse_skill_md,
};
pub use m03_deferred_tools::{
    CodeModeBatchTool, DeferredToolsConfig, DeferredToolsPlugin, ToolSearchTool,
};
pub use m04_state_blackboard::{
    BlackboardPluginConfig, JsonlGitConfig, JsonlGitStore, SqliteWalStore, StateBlackboardPlugin,
};
pub use m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin, TreeRollbackHelper};
pub use m06_sandbox_isolation::{SandboxIsolationConfig, SandboxIsolationPlugin};
pub use m07_deterministic_verifier::{
    CommandCheckOutcome, DeterministicVerifierConfig, DeterministicVerifierPlugin, LightCheckRule,
    VerificationReport, VerifierCommand, run_verifier_command,
};
pub use m08_clean_critic::{
    AnonymizedCandidate, Anonymizer, BrokenCitation, CandidateScore, CitationRef,
    CitationVerificationReport, CitationVerifier, CleanCriticConfig, CleanCriticPlugin,
    CriticPanelMember, DissentRecord, PanelReviewReport, ReviewArtifact, Rubric, RubricCriterion,
};
pub use m09_model_router::{
    CooldownEntry, ModelRouterConfig, ModelRouterPlugin, StageRouteConfig, WorkflowStage,
};
pub use m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, AskUserTool,
    FailClosedHitlApprover, HitlApprover, NetworkTargets, SafetyGuardConfig, SafetyGuardPlugin,
    canonicalize_with_nonexistent_tail, cidr_allowed, collect_paths_from_args,
    default_sensitive_file_globs, domain_allowed, extract_network_targets, is_env_dump_command,
};
pub use m11_multi_agent_orchestrator::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    OrchestrationRequest, OrchestrationResult, OrchestrationTopology, SubtaskSpec,
    WorkerOutcomeRecord, anonymize_debate_positions, anonymize_text,
};
pub use m12_temporary_scaffolds::{
    SCAFFOLD_EXPIRES_AT, SCAFFOLD_INTRODUCED_AT, TemporaryScaffoldsConfig,
    TemporaryScaffoldsPlugin,
};
