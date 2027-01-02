//! Atomic tools, read-parallel/write-barrier scheduler, deferred ToolSearch, and CodeMode.

pub mod approved_write_scope;
pub mod bash_pty;
pub mod browser_discovery;
pub mod cloud_worker;
pub mod codemode;
pub mod deferred;
pub mod error;
pub mod explicit_read_grants;
pub mod fs_tools;
pub mod mission;
pub mod mux_session;
pub mod python_repl;
pub mod rule_globs;
pub mod scheduler;
pub mod screenshot;
pub mod search;
pub mod subagent;
pub mod test_guard;
pub mod web;

use std::sync::{Arc, RwLock};

pub use bash_pty::BashPtyTool;
pub use browser_discovery::{
    chromium_install_guidance, find_chromium_binary, is_executable_binary,
};
pub use cloud_worker::{
    CloudWorkerCancelTool, CloudWorkerCollectTool, CloudWorkerEnqueueTool, CloudWorkerStatusTool,
    CloudWorkerToolsConfig, register_cloud_worker_tools,
};
pub use codemode::{CodeModeConfig, CodeModeTool};
pub use deferred::{DeferredToolMask, ToolSearchTool};
pub use error::{ToolError, ToolsResult};
pub use fs_tools::{
    EditTool, GlobTool, LINE_HASH_LEN, LsTool, ReadTool, WriteTool, compute_line_hash,
    preview_edit_text, resolve_workspace_path,
};
pub use mission::{
    MissionControlClient, MissionControlParams, MissionControlTool, MissionEnqueueParams,
    MissionEnqueueTool, MissionStatusParams, MissionStatusTool, VALID_MISSION_CONTROL_ACTIONS,
    is_mission_escalation_approved, register_mission_tools, with_approved_mission_escalation,
};
pub use mux_session::{
    AutoDetachConfig, BackgroundJobSnapshot, BashRunOrDetach, DEFAULT_MAX_WAIT_FOR_MS,
    INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig, MuxSendMode, MuxSessionInfo,
    MuxSessionManager, MuxSessionTool, WaitForOutcome, describe_active_backend, detect_rmux,
    detect_tmux, resolve_backend_kind, rmux_host_available, validate_session_id,
};
pub use python_repl::PythonReplTool;
pub use qioqio_core::{Tool, ToolRegistry};
pub use rule_globs::{
    RuleDoc, load_workspace_rules, match_rules_for_path, normalize_workspace_rel_path,
    parse_rule_doc,
};
pub use scheduler::ToolScheduler;
pub use screenshot::ScreenshotTool;
pub use search::{AstGrepWrapperTool, AuditedRgTool};
pub use subagent::{
    DEFAULT_SUBAGENT_MAX_STEPS, DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT,
    MAX_CONFIGURABLE_SUBAGENT_STEPS, MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT,
    MAX_SUBAGENT_MAX_STEPS, MAX_SUBAGENT_TOKEN_BUDGET_PCT, SpawnSubagentTool, SubagentDelegate,
    SubagentIsolation, SubagentOutcome, SubagentRequest, SubagentStrategy,
    validate_subagent_executor,
};
pub use test_guard::{
    TestTamperFinding, TestTamperKind, detect_apply_patch_test_tampering,
    detect_test_assertion_tampering, detect_tool_test_tampering, is_assertion_line,
    is_test_file_path, preview_edit,
};
pub use web::{
    BrowserExtensionClient, BrowserResearchTool, DocumentParseProvider, DocumentParseRequest,
    ParsedDocumentMarkdown, WebEgressPolicy, WebFetchTool, WebSearchTool, WebToolsConfig,
    register_web_research_tools,
};

pub fn register_atomic_tools(registry: &mut ToolRegistry) -> qioqio_core::CoreResult<()> {
    registry.register_builtin(Arc::new(ReadTool::new()))?;
    registry.register_builtin(Arc::new(WriteTool::new()))?;
    registry.register_builtin(Arc::new(EditTool::new()))?;
    registry.register_builtin(Arc::new(GlobTool::new()))?;
    registry.register_builtin(Arc::new(LsTool::new()))?;
    registry.register_builtin(Arc::new(BashPtyTool::new()))?;
    registry.register_builtin(Arc::new(AuditedRgTool::new()))?;
    registry.register_builtin(Arc::new(AstGrepWrapperTool::new()))?;
    Ok(())
}

pub fn register_meta_tools(
    registry: &mut ToolRegistry,
    shared_registry: Arc<RwLock<ToolRegistry>>,
    mask: Arc<DeferredToolMask>,
) -> qioqio_core::CoreResult<()> {
    registry.register_builtin(Arc::new(ToolSearchTool::new(shared_registry.clone(), mask)))?;
    registry.register_builtin(Arc::new(CodeModeTool::new(shared_registry)))?;
    Ok(())
}

pub fn register_session_tools(
    registry: &mut ToolRegistry,
    mux_manager: Arc<MuxSessionManager>,
    subagent_delegate: Option<Arc<dyn SubagentDelegate>>,
) -> qioqio_core::CoreResult<()> {
    registry.register_builtin(Arc::new(MuxSessionTool::new(mux_manager)))?;
    if let Some(delegate) = subagent_delegate {
        registry.register_builtin(Arc::new(SpawnSubagentTool::new(delegate)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::canonical_json_string;
    use serde_json::Value;

    #[test]
    fn register_atomic_and_meta_tools_schemas_are_canonical_and_accurate() {
        let mut reg = ToolRegistry::new();
        register_atomic_tools(&mut reg).unwrap();
        assert_eq!(reg.len(), 8);

        let shared = Arc::new(RwLock::new(ToolRegistry::new()));
        let mask = Arc::new(DeferredToolMask::new());
        register_meta_tools(&mut reg, shared, mask).unwrap();
        assert_eq!(reg.len(), 10);

        let expected_read_only = [
            ("read", true, true),
            ("write", false, false),
            ("edit", false, false),
            ("glob", true, true),
            ("ls", true, true),
            ("bash_pty", false, false),
            ("audited_rg", true, true),
            ("ast_grep_wrapper", true, true),
            ("tool_search", true, true),
            ("code_mode", false, false),
        ];

        for (name, ro, safe) in expected_read_only {
            let entry = reg.get_registered(name).expect(name);
            assert_eq!(entry.spec.read_only, ro, "read_only mismatch for {name}");
            assert_eq!(
                entry.tool.is_concurrency_safe(),
                safe,
                "is_concurrency_safe mismatch for {name}"
            );
            let schema_val = Value::Object(
                entry
                    .spec
                    .parameters_schema
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            assert_eq!(
                entry.spec.canonical_schema_json(),
                canonical_json_string(&schema_val)
            );
        }
    }
}
