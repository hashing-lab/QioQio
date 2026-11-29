//! Runtime policy bridges, secret redaction, path/URI guards, and `CodeMode` policy enforcement.

pub mod bridge_tools;
pub mod code_mode;
pub mod code_mode_interp;
pub mod guards;
pub mod plugins;
pub mod redactor;
pub mod runtime_policy;
pub mod session_wrappers;

#[cfg(test)]
mod tests;

pub use bridge_tools::{AuditedRgBridgeTool, DeferredToolWrapper, ToolSearchBridgeTool};
pub use code_mode::PolicyGuardedCodeModeTool;
pub use guards::{
    DEFAULT_ORCHESTRATOR_PLANNER_PROMPT, ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS,
    effective_role_prompt, ensure_qioqio_git_excluded, is_default_readonly_orchestrator_planner,
    resolve_git_target_branch,
};
pub(crate) use guards::{
    extract_patch_target_paths, parse_policy_uri_or_path, policy_normalize_rule_path,
    policy_path_within_writable,
};
pub use plugins::{
    AutoCommitWorktreeQueue, ConditionalCleanCriticPlugin, RubricNormalizingLlm,
    ScriptAwareScaffoldsPlugin,
};
pub use redactor::{SecretRedactor, collect_workspace_env_secrets, is_valid_explicit_secret};
pub use runtime_policy::{ActivePluginContexts, RuntimePolicyPlugin};
pub use session_wrappers::{EventEnrichingSession, SafetyObservingDispatcher, StdinHitlApprover};
