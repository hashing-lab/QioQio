//! Runtime policy bridges, secret redaction, path/URI guards, and `CodeMode` policy enforcement.

pub mod bridge_tools;
pub mod code_mode;
pub mod code_mode_interp;
pub mod dynamic_plugin;
pub mod guards;
pub(crate) mod hosted_tools;
pub mod introspection;
pub mod llm_trace;
pub mod plugins;
pub mod redactor;
pub mod runtime_policy;
pub mod scenario_switch;
pub mod session_wrappers;
pub mod telemetry;
pub mod telemetry_collector;

#[cfg(test)]
mod tests;

pub use bridge_tools::{AuditedRgBridgeTool, DeferredToolWrapper, ToolSearchBridgeTool};
pub use code_mode::PolicyGuardedCodeModeTool;
pub use dynamic_plugin::DynamicEnabledPlugin;
pub use guards::{
    DEFAULT_ORCHESTRATOR_PLANNER_PROMPT, MINIMAL_DEFAULT_WORKER_VISIBLE_TOOLS,
    ORCHESTRATOR_PLANNER_EXCLUDED_TOOLS, effective_role_prompt, effective_role_visible_tools,
    ensure_qioqio_git_excluded, is_default_readonly_orchestrator_planner, resolve_git_target_branch,
};
pub(crate) use guards::{
    extract_patch_target_paths, parse_policy_uri_or_path, policy_normalize_rule_path,
    policy_path_within_writable,
};
pub use introspection::{HarnessIntrospectionPlugin, HarnessStatusTool, attach_hud_tail_note};
pub use llm_trace::{
    LLM_TRACE_FILE_NAME, LLM_TRACE_SCHEMA_VERSION, LlmTraceRecord, LlmTraceRequest,
    LlmTraceResponse, LlmTraceSink, TracingLlmProvider,
};
pub use plugins::{
    AutoCommitWorktreeQueue, ConditionalCleanCriticPlugin, RubricNormalizingLlm,
    ScriptAwareScaffoldsPlugin,
};
pub use redactor::{SecretRedactor, collect_workspace_env_secrets, is_valid_explicit_secret};
pub use runtime_policy::{ActiveMasksMap, ActivePluginContexts, RuntimePolicyPlugin};
pub use scenario_switch::{
    ScenarioSwitchController, ScenarioSwitchEvent, ScenarioSwitchOutcome, SwitchScenarioTool,
    scenario_guidelines, scenario_restriction_rank, scenario_short_badge,
};
pub use session_wrappers::{
    AutoApproveHitlApprover, BoundedStdinHitlApprover, EventEnrichingSession,
    NonInteractiveDenyHitlApprover, SafetyObservingDispatcher, StdinHitlApprover,
};
pub use telemetry::{
    ContextBreakdown, DEFAULT_AUTOCOMPACT_TRIGGER_PCT, DEFAULT_CONTEXT_WINDOW_TOKENS,
    HUD_HIGH_WATERMARK_PCT, HarnessTelemetryCollector, HarnessTelemetrySnapshot,
    KNOWN_MODULE_IDS, McpServerTelemetry, ModulesStatus, SharedActiveMasks, SkillTelemetryEntry,
    SkillsStatus, ToolTelemetryEntry, ToolTokenEntry, ToolsMcpStatus, detect_mcp_server_name,
    estimate_text_tokens, estimate_tool_spec_tokens, format_compact_tokens,
    format_harness_hud_tag, short_module_id,
};
