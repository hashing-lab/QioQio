use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, Durability,
    ExecOutput, ExecRequest, ExecutionContext, ExecutorRegistry, FinishReason, HarnessEngine,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    PluginManager, RunTermination, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec,
    SessionId, SessionState, TaskId, TokenUsage, ToolRegistry,
};
use qioqio_plugins::{
    BlackboardPluginConfig, CleanCriticConfig, CleanCriticPlugin, ContextHygieneConfig,
    ContextHygienePlugin, DeferredToolsConfig, DeferredToolsPlugin, DeterministicVerifierConfig,
    DeterministicVerifierPlugin, ExactSearchConfig, ExactSearchPlugin, ModelRouterConfig,
    ModelRouterPlugin, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SafetyGuardConfig, SafetyGuardPlugin,
    SandboxIsolationConfig, SandboxIsolationPlugin, StateBlackboardPlugin,
    TemporaryScaffoldsConfig, TemporaryScaffoldsPlugin,
};
use tempfile::TempDir;

struct MockLocalSandbox {
    work_dir: PathBuf,
}

#[async_trait]
impl SandboxProvider for MockLocalSandbox {
    fn kind(&self) -> SandboxKind {
        SandboxKind::Local
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        Ok(SandboxHandle {
            id: "sb-int-1".to_owned(),
            kind: SandboxKind::Local,
            workspace_root: spec.workspace_root.clone(),
            work_dir: self.work_dir.clone(),
            branch: None,
            container_id: None,
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata: BTreeMap::new(),
        })
    }

    async fn exec(&self, _handle: &SandboxHandle, _req: ExecRequest) -> CoreResult<ExecOutput> {
        Ok(ExecOutput {
            exit_code: 0,
            stdout: "ok".to_owned(),
            stderr: String::new(),
            duration_ms: 1,
            timed_out: false,
            truncated: false,
        })
    }

    async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
        Ok(())
    }
}

struct SimpleOkLlm;

#[async_trait]
impl LlmProvider for SimpleOkLlm {
    fn provider_id(&self) -> &str {
        "simple-ok"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        Ok(LlmResponse {
            model: request.model,
            content: "All checks complete.".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn build_all_12_plugins(
    work_dir: PathBuf,
    bb: Arc<dyn BlackboardStore>,
) -> Vec<Arc<dyn HarnessPlugin>> {
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let sb: Arc<dyn SandboxProvider> = Arc::new(MockLocalSandbox { work_dir });

    vec![
        Arc::new(ExactSearchPlugin::new(ExactSearchConfig::default())),
        Arc::new(ProgressiveSkillsPlugin::new(
            ProgressiveSkillsConfig::default(),
        )),
        Arc::new(DeferredToolsPlugin::new(DeferredToolsConfig::default())),
        Arc::new(StateBlackboardPlugin::new(
            BlackboardPluginConfig::default(),
            Arc::clone(&bb),
        )),
        Arc::new(ContextHygienePlugin::new(ContextHygieneConfig::default())),
        Arc::new(SandboxIsolationPlugin::new(
            SandboxIsolationConfig::default(),
            Some(sb),
            None,
        )),
        Arc::new(DeterministicVerifierPlugin::new(
            DeterministicVerifierConfig::default(),
        )),
        Arc::new(CleanCriticPlugin::new(
            CleanCriticConfig::default(),
            Vec::new(),
        )),
        Arc::new(ModelRouterPlugin::new(ModelRouterConfig::default())),
        Arc::new(SafetyGuardPlugin::new(SafetyGuardConfig::default(), None)),
        Arc::new(MultiAgentOrchestratorPlugin::new(
            MultiAgentOrchestratorConfig::default(),
            exec_reg,
            Some(bb),
        )),
        Arc::new(TemporaryScaffoldsPlugin::new(
            TemporaryScaffoldsConfig::default(),
        )),
    ]
}

#[tokio::test]
async fn mount_all_12_plugins_hot_detach_and_disable_scaffolds() {
    let dir = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugins = build_all_12_plugins(dir.path().to_path_buf(), Arc::clone(&bb));

    let pm = Arc::new(PluginManager::new(3));
    let mut reg = ToolRegistry::new();

    for p in &plugins {
        pm.mount(Arc::clone(p), &mut reg)
            .expect("all 12 plugins should mount without tool name collisions");
    }

    assert_eq!(pm.list().len(), 12);
    // Expected tools across M01-M12 (M01:2, M02:1, M03:2, M04:6, M07:0 default, M08:2, M10:1, M11:2 => 16)
    assert_eq!(reg.len(), 16);
    assert!(reg.contains("audited_rg"));
    assert!(reg.contains("ast_grep_wrapper"));
    assert!(reg.contains("skill_load"));
    assert!(reg.contains("tool_search"));
    assert!(reg.contains("code_mode_batch"));
    assert!(reg.contains("bb_read"));
    assert!(reg.contains("bb_write"));
    assert!(reg.contains("bb_delete"));
    assert!(reg.contains("bb_list"));
    assert!(reg.contains("bb_claim"));
    assert!(reg.contains("bb_release"));
    assert!(reg.contains("critic_review"));
    assert!(reg.contains("verify_citations"));
    assert!(reg.contains("ask_user"));
    assert!(reg.contains("orchestrate_team"));
    assert!(reg.contains("list_available_executors"));

    // Run HarnessEngine end-to-end with all 12 plugins mounted simultaneously
    let reg_arc = Arc::new(StdRwLock::new(reg));
    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(SimpleOkLlm),
        Arc::clone(&pm),
        Arc::clone(&reg_arc),
    );
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };
    let outcome = engine
        .run(
            AgentTask {
                task_id: TaskId::new(),
                prompt: "Verify full 12-plugin stack".to_owned(),
                role: "dev".to_owned(),
                static_system_prefix: "FROZEN".to_owned(),
                model: "mock".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(outcome.verified);
    assert_eq!(outcome.termination, RunTermination::Completed);

    // Hot-unmount M08 and M11 cleanly
    {
        let mut reg_guard = reg_arc.write().unwrap();
        assert!(pm.unmount("m08_clean_critic", &mut reg_guard).unwrap());
        assert!(pm
            .unmount("m11_multi_agent_orchestrator", &mut reg_guard)
            .unwrap());
        assert!(!reg_guard.contains("critic_review"));
        assert!(!reg_guard.contains("verify_citations"));
        assert!(!reg_guard.contains("orchestrate_team"));
        assert!(!reg_guard.contains("list_available_executors"));
        assert!(reg_guard.contains("audited_rg"));
        assert!(reg_guard.contains("ask_user"));
        assert_eq!(pm.list().len(), 10);

        // Remount cleanly
        let m08 = plugins
            .iter()
            .find(|p| p.metadata().id == "m08_clean_critic")
            .unwrap();
        let m11 = plugins
            .iter()
            .find(|p| p.metadata().id == "m11_multi_agent_orchestrator")
            .unwrap();
        pm.mount(Arc::clone(m08), &mut reg_guard).unwrap();
        pm.mount(Arc::clone(m11), &mut reg_guard).unwrap();
        assert_eq!(pm.list().len(), 12);
        assert!(reg_guard.contains("critic_review"));
        assert!(reg_guard.contains("orchestrate_team"));

        // unload_scaffolds removes ONLY m12_temporary_scaffolds
        let removed = pm.unload_scaffolds(&mut reg_guard).unwrap();
        assert_eq!(removed, vec!["m12_temporary_scaffolds"]);
        assert_eq!(pm.list().len(), 11);
        assert!(pm
            .list()
            .iter()
            .all(|m| !matches!(m.durability, Durability::Scaffold { .. })));
        assert_eq!(reg_guard.len(), 16);
    }

    // PluginManager::with_disable_scaffolds(3, true) skips M12 at mount time
    let pm_disabled = PluginManager::with_disable_scaffolds(3, true);
    let mut reg_disabled = ToolRegistry::new();
    for p in &plugins {
        pm_disabled.mount(Arc::clone(p), &mut reg_disabled).unwrap();
    }
    assert_eq!(pm_disabled.list().len(), 11);
    assert!(pm_disabled
        .list()
        .iter()
        .all(|m| m.id != "m12_temporary_scaffolds"));
}

#[test]
fn m01_and_m03_flags_gate_ast_grep_and_codemode_tools() {
    let m01_disabled = ExactSearchPlugin::new(ExactSearchConfig {
        enable_ast_grep: false,
        ..Default::default()
    });
    let m01_names: Vec<String> = m01_disabled
        .tools()
        .into_iter()
        .map(|t| t.spec().name)
        .collect();
    assert_eq!(m01_names, vec!["audited_rg"]);

    let m03_disabled = DeferredToolsPlugin::new(DeferredToolsConfig {
        enable_codemode: false,
        ..Default::default()
    });
    let m03_names: Vec<String> = m03_disabled
        .tools()
        .into_iter()
        .map(|t| t.spec().name)
        .collect();
    assert_eq!(m03_names, vec!["tool_search"]);
}
