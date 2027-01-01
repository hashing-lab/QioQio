use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock};

use anyhow::{Result, anyhow};
use qioqio_core::{
    BlackboardStore, ExecutorRegistry, HarnessPlugin, LlmProvider, PluginManager,
    SandboxProvider, SessionState, Tool, ToolRegistry, WorktreeMergeQueue,
};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::m01_exact_search::{ExactSearchConfig, ExactSearchPlugin};
use qioqio_plugins::m02_progressive_skills::{
    M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SkillImprintMode,
};
use qioqio_plugins::m03_deferred_tools::{DeferredToolsConfig, DeferredToolsPlugin};
use qioqio_plugins::m04_state_blackboard::{BlackboardPluginConfig, StateBlackboardPlugin};
use qioqio_plugins::m05_context_hygiene::{
    CompactionStrategy as M05CompactionStrategy, ContextHygieneConfig, ContextHygienePlugin,
    GoalAnchorMode as M05GoalAnchorMode,
};
use qioqio_plugins::m06_sandbox_isolation::SandboxIsolationPlugin;
use qioqio_plugins::m07_deterministic_verifier::{
    DeterministicVerifierConfig, DeterministicVerifierOptions, DeterministicVerifierPlugin,
};
use qioqio_plugins::m08_clean_critic::{CleanCriticPlugin, CriticPanelMember};
use qioqio_plugins::m09_model_router::ModelRouterPlugin;
use qioqio_plugins::m10_safety_guard::{
    HitlApprover, SafetyGuardConfig, SafetyGuardOptions, SafetyGuardPlugin,
    default_sensitive_file_globs,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
};
use qioqio_plugins::m12_temporary_scaffolds::{
    TemporaryScaffoldsConfig, TemporaryScaffoldsPlugin,
};
use qioqio_plugins::m13_output_compressor::OutputCompressorPlugin;
use qioqio_plugins::m14_frontier_ledger::FrontierLedgerPlugin;
use qioqio_plugins::m17_radix_control::RadixControlPlugin;
use qioqio_plugins::m18_pyrit_redteam::PyritRedteamPlugin;
use qioqio_plugins::state_bridge::{
    AssetSyncProvider, BridgeSinkRecord, BridgeSinkReport, CompactionFatigueCounter,
    DigestAnchorProvider, FactRecallProvider, FrontierSinkHandle, PauseState, StopGateProvider,
};
use qioqio_profiles::{NetworkPolicy, ProfileConfig};
use qioqio_tools::{
    AstGrepWrapperTool, AutoDetachConfig, BashPtyTool, CloudWorkerToolsConfig, CodeModeConfig,
    DeferredToolMask, EditTool, GlobTool, LsTool, MuxConfig, MuxSessionManager, MuxSessionTool,
    PythonReplTool, ReadTool, ScreenshotTool, ToolSearchTool, WebEgressPolicy, WebToolsConfig,
    WriteTool, register_cloud_worker_tools, register_mission_tools, register_web_research_tools,
};

use crate::interactive::hosted_state::HostedSessionState;
use crate::interactive::plan_lease::PlanModePlugin;
use crate::mock_script::ScriptedMockLlm;
use crate::policy::hosted_tools::{HostedDelegationProgress, HostedToolGate, HostedTools};
use crate::policy::{
    ActivePluginContexts, AuditedRgBridgeTool, ConditionalCleanCriticPlugin, DeferredToolWrapper,
    DynamicEnabledPlugin, HarnessIntrospectionPlugin, HarnessStatusTool, HarnessTelemetryCollector,
    LlmTraceSink, PolicyGuardedCodeModeTool, RuntimePolicyPlugin, ScenarioSwitchController,
    ScriptAwareScaffoldsPlugin, SecretRedactor, SwitchScenarioTool, ToolSearchBridgeTool,
    collect_workspace_env_secrets,
};
use super::DEFAULT_STATIC_PREFIX;
use super::blackboard::parse_bb_layer;
use super::frontier_sweep::{FrontierSweepRunner, FrontierSweepTool};
use super::plugin_configs::{
    bake_frontier_static_skills, bake_static_skills_bundle_with_imprints,
    build_m06_sandbox_config_with_session, resolve_session_writable_dirs,
    build_m07_post_checks, build_m07_stop_checklist, build_m08_config, build_m09_config,
    build_m11_runtime_options, build_m13_plugin_with_mux, build_m14_plugin, build_m15_plugin,
    build_m16_plugin, build_m17_plugin, build_m18_plugin, build_semantic_sieve_handle,
    regex_escape_pattern,
};
pub(crate) use super::plugin_configs::grant_profile_path_scopes;
use super::profile::resolve_builtin_skills_dir;

fn env_enables_asset_space() -> bool {
    std::env::var_os("QIOQIO_ASSET_SESSION_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var("QIOQIO_ASSET_SPACE")
            .ok()
            .is_some_and(|raw| {
                matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
}

fn env_flag_enabled(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

type PauseSenderMap = StdMutex<HashMap<qioqio_core::SessionId, tokio::sync::watch::Sender<PauseState>>>;

fn pause_senders() -> &'static PauseSenderMap {
    static MAP: OnceLock<PauseSenderMap> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(crate) fn register_session_pause_sender(
    session_id: &qioqio_core::SessionId,
    tx: tokio::sync::watch::Sender<PauseState>,
) {
    if let Ok(mut guard) = pause_senders().lock() {
        guard.insert(session_id.clone(), tx);
    }
}

pub(crate) fn get_session_pause_sender(
    session_id: &qioqio_core::SessionId,
) -> Option<tokio::sync::watch::Sender<PauseState>> {
    pause_senders()
        .lock()
        .ok()
        .and_then(|guard| guard.get(session_id).cloned())
}

pub(crate) fn clear_session_pause_sender(session_id: &qioqio_core::SessionId) {
    if let Ok(mut guard) = pause_senders().lock() {
        guard.remove(session_id);
    }
}

struct FanoutFrontierSinkHandle {
    primary: Arc<dyn FrontierSinkHandle>,
    secondary: Arc<dyn FrontierSinkHandle>,
}

#[async_trait::async_trait]
impl FrontierSinkHandle for FanoutFrontierSinkHandle {
    async fn ingest_records(
        &self,
        store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &qioqio_core::AgentId,
    ) -> qioqio_core::CoreResult<BridgeSinkReport> {
        let report = self
            .primary
            .ingest_records(store, records, default_dims, evidence_event_id, author)
            .await?;
        let _ = self
            .secondary
            .ingest_records(store, records, default_dims, evidence_event_id, author)
            .await;
        Ok(report)
    }
}

fn build_web_tools_config(profile: &ProfileConfig) -> WebToolsConfig {
    let web = &profile.plugins.config.web_research;
    let sandbox_mode = super::plugin_configs::resolve_sandbox_mode(profile);
    // Align with `build_local_sandbox_config`: Guard (and explicit `--no-sandbox`) profiles
    // whose default `network_mode = "offline"` exists solely because `fail_closed = true`
    // forbids `unrestricted` permit public web research under `GuardedPublic` (which
    // hard-blocks private/RFC1918/loopback/metadata IPs), whereas `--untrusted-repo`
    // (`StrictUntrusted`) and explicitly scoped-offline profiles stay strictly `Offline`.
    let guard_public_default = web.enabled
        && matches!(
            sandbox_mode,
            qioqio_sandbox::SandboxMode::Guard | qioqio_sandbox::SandboxMode::Off
        )
        && profile.safety.network_mode == NetworkPolicy::Offline;
    let egress_policy = if matches!(sandbox_mode, qioqio_sandbox::SandboxMode::StrictUntrusted)
        || (!guard_public_default
            && (!profile.sandbox.network_allowed
                || profile.safety.network_mode == NetworkPolicy::Offline))
    {
        WebEgressPolicy::Offline
    } else if profile.safety.network_mode == NetworkPolicy::ScopedWhitelist {
        let allowed_cidrs = profile
            .safety
            .allowed_cidrs
            .iter()
            .filter_map(|c| c.parse::<ipnet::IpNet>().ok())
            .collect();
        WebEgressPolicy::ScopedWhitelist {
            allowed_domains: profile.safety.allowed_domains.clone(),
            allowed_cidrs,
        }
    } else {
        WebEgressPolicy::GuardedPublic {
            blocked_domains: web.blocked_domains.clone(),
            allow_loopback_hosts: Vec::new(),
        }
    };

    let proxy_url = [
        "QIOQIO_WEB_PROXY",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .into_iter()
    .find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    });

    WebToolsConfig {
        primary_provider: web.primary_provider.clone(),
        deepseek_base_url: web.deepseek_base_url.clone(),
        enable_browser_extension: web.enable_browser_extension,
        enable_web_ai_assist: web.enable_web_ai_assist,
        allow_academic_fallback: web.allow_academic_fallback,
        max_fetch_bytes: web.max_fetch_bytes,
        fetch_timeout_secs: web.fetch_timeout_secs,
        max_redirects: web.max_redirects,
        prefer_browser_domains: web.prefer_browser_domains.clone(),
        egress_policy,
        proxy_url,
    }
}

fn wrap_tool_deferred(registry: &mut ToolRegistry, name: &str) -> Result<()> {
    let Some(existing) = registry.get_registered(name).cloned() else {
        return Ok(());
    };
    if existing.spec.deferred {
        return Ok(());
    }
    registry.unregister(name);
    let wrapped: Arc<dyn Tool> = Arc::new(DeferredToolWrapper::new(existing.tool));
    match existing.owner_plugin {
        Some(owner) => registry.register_for_plugin(owner, wrapped)?,
        None => registry.register_builtin(wrapped)?,
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct HostedAssembly {
    pub state: Arc<HostedSessionState>,
    pub plan: Arc<PlanModePlugin>,
    pub catalog: qioqio_profiles::schema::PluginConfigs,
}

pub(crate) struct AssembledPlugins {
    pub plugins: Arc<PluginManager>,
    pub tool_registry: Arc<RwLock<ToolRegistry>>,
    pub safety_guard: Option<Arc<SafetyGuardPlugin>>,
    pub runtime_policy: Option<Arc<RuntimePolicyPlugin>>,
    pub progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    pub context_hygiene: Option<Arc<ContextHygienePlugin>>,
    pub output_compressor: Option<Arc<OutputCompressorPlugin>>,
    pub orchestrator: Option<Arc<MultiAgentOrchestratorPlugin>>,
    pub blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    pub frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    pub fact_cloud: Option<Arc<qioqio_plugins::FactCloudPlugin>>,
    pub asset_space: Option<Arc<qioqio_plugins::AssetSpacePlugin>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub radix_control: Option<Arc<RadixControlPlugin>>,
    pub pyrit_redteam: Option<Arc<PyritRedteamPlugin>>,
    #[allow(dead_code)]
    pub pause_tx: tokio::sync::watch::Sender<PauseState>,
    pub frontier_worker_static_prefix: String,
    pub forced_skill_iron_rules: Vec<String>,
    pub forced_skill_synthesizer_rules: Vec<String>,
    pub forced_skill_reasoning_prohibitions: Vec<String>,
    pub static_skill_cmd_guard: Option<Arc<dyn HarnessPlugin>>,
    pub telemetry: Arc<HarnessTelemetryCollector>,
    pub scenario_switch: Arc<ScenarioSwitchController>,
    pub rate_limit_tracker: Arc<RateLimitTracker>,
    pub mux_manager: Arc<MuxSessionManager>,
    pub clean_critic_wall_deadline: Option<Arc<std::sync::Mutex<Option<std::time::Instant>>>>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_plugins_and_tools(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session: Arc<dyn SessionState>,
    blackboard: Arc<dyn BlackboardStore>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    executor_registry: Arc<ExecutorRegistry>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    reviewer_llm: Option<Arc<dyn LlmProvider>>,
    secret_literals: Vec<String>,
    hitl: Arc<dyn HitlApprover>,
    teardown_on_exit: bool,
    run_stop_without_writes: bool,
    sandbox_plugin_override: Option<Arc<dyn HarnessPlugin>>,
) -> Result<(Arc<PluginManager>, Arc<RwLock<ToolRegistry>>)> {
    let assembled = assemble_plugins_and_tools_with_handles(
        profile,
        workspace_root,
        session,
        blackboard,
        sandbox_provider,
        merge_queue,
        executor_registry,
        mock_script,
        reviewer_llm,
        secret_literals,
        None,
        hitl,
        teardown_on_exit,
        run_stop_without_writes,
        sandbox_plugin_override,
        None,
        None,
        None,
    )?;
    Ok((assembled.plugins, assembled.tool_registry))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_plugins_and_tools_with_handles(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session: Arc<dyn SessionState>,
    blackboard: Arc<dyn BlackboardStore>,
    sandbox_provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    executor_registry: Arc<ExecutorRegistry>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    reviewer_llm: Option<Arc<dyn LlmProvider>>,
    secret_literals: Vec<String>,
    shared_redactor: Option<SecretRedactor>,
    hitl: Arc<dyn HitlApprover>,
    teardown_on_exit: bool,
    run_stop_without_writes: bool,
    mut sandbox_plugin_override: Option<Arc<dyn HarnessPlugin>>,
    llm_trace: Option<&Arc<LlmTraceSink>>,
    hosted: Option<HostedAssembly>,
    session_dir: Option<&Path>,
) -> Result<AssembledPlugins> {
    let is_hosted = hosted.is_some();
    let catalog_config = hosted.as_ref().map_or(&profile.plugins.config, |host| &host.catalog);
    let enabled_ids = profile.plugins.effective_enabled();
    let effective_max_stop_retries = if enabled_ids
        .iter()
        .any(|id| id == "m07_deterministic_verifier")
    {
        profile
            .plugins
            .max_stop_retries
            .min(profile.plugins.config.m07_deterministic_verifier.max_stop_retries)
    } else {
        profile.plugins.max_stop_retries
    };
    let pm = Arc::new(PluginManager::with_disable_scaffolds(
        effective_max_stop_retries,
        profile.plugins.disable_scaffolds,
    ));
    let mut reg = ToolRegistry::new();

    // Register 6 core FS/PTY tools + mux_session persistent terminal tool
    reg.register_builtin(Arc::new(ReadTool::new()))?;
    reg.register_builtin(Arc::new(WriteTool::new()))?;
    reg.register_builtin(Arc::new(EditTool::new()))?;
    reg.register_builtin(Arc::new(GlobTool::new()))?;
    reg.register_builtin(Arc::new(LsTool::new()))?;
    let sandbox_mode = super::plugin_configs::resolve_sandbox_mode(profile);
    let unsandboxed_pty = matches!(sandbox_mode, qioqio_sandbox::SandboxMode::Off);
    let local_bg_detach = !matches!(sandbox_mode, qioqio_sandbox::SandboxMode::StrictUntrusted);
    let mut mux_cfg = MuxConfig::default();
    if profile.safety.budget.max_wall_secs > 0 {
        mux_cfg = mux_cfg.with_outer_tool_timeout_ms(
            profile.safety.budget.max_wall_secs.saturating_mul(1_000),
        );
    }
    let mux_manager = Arc::new(MuxSessionManager::new(mux_cfg, workspace_root)?);
    let auto_detach_cfg = AutoDetachConfig {
        sync_detach_ms: profile.sandbox.bash_sync_detach_ms,
        max_background_jobs: profile.sandbox.max_background_jobs,
        background_job_max_wall_secs: profile.sandbox.background_job_max_wall_secs,
    };
    let bash_pty_tool = Arc::new(
        BashPtyTool::new()
            .with_unsandboxed_fallback(unsandboxed_pty)
            .with_local_background_detach(local_bg_detach)
            .with_mux_detach(Arc::clone(&mux_manager), auto_detach_cfg),
    );
    reg.register_builtin(Arc::clone(&bash_pty_tool) as Arc<dyn Tool>)?;
    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(&mux_manager))))?;
    if (is_hosted || profile.sandbox.enable_python_repl) && local_bg_detach {
        reg.register_builtin(Arc::new(
            PythonReplTool::new().with_allow_local_process(true),
        ))?;
    }
    let session_dir_owned = session_dir.map(Path::to_path_buf);
    let m04_enabled = enabled_ids.iter().any(|id| id == "m04_state_blackboard");
    let m14_enabled = enabled_ids.iter().any(|id| id == "m14_frontier_ledger");
    let m14_only = m14_enabled && !m04_enabled && !is_hosted;
    if !m14_only {
        reg.register_builtin(Arc::new(
            qioqio_plugins::m04_state_blackboard::TodoTool::with_session_dir(
                Arc::clone(&blackboard),
                session_dir_owned.clone(),
            ),
        ))?;
        reg.register_builtin(Arc::new(
            qioqio_plugins::m04_state_blackboard::UpdatePlanTool::with_session_dir(
                Arc::clone(&blackboard),
                session_dir_owned.clone(),
            ),
        ))?;
    }
    if !m14_only && (is_hosted || !profile.scenario.id.starts_with("cyber")) {
        reg.register_builtin(Arc::new(
            qioqio_plugins::m04_state_blackboard::LiveViewTool::with_session_dir(
                Arc::clone(&blackboard),
                session_dir_owned.clone(),
            ),
        ))?;
        reg.register_builtin(Arc::new(ScreenshotTool::with_session_dir(
            session_dir_owned,
        )))?;
    }
    reg.register_builtin(Arc::new(
        qioqio_plugins::m04_state_blackboard::ScheduleTool::new(),
    ))?;
    // Strictly opt-in (5-Lock TSecBench Contract): mount web research tools ONLY when
    // `profile.plugins.config.web_research.enabled == true`.
    if profile.plugins.config.web_research.enabled {
        register_web_research_tools(&mut reg, build_web_tools_config(profile))?;
    }

    let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let active_contexts: ActivePluginContexts = Arc::new(RwLock::new(BTreeMap::new()));
    if catalog_config.m03_deferred_tools.enable_codemode {
        reg.register_builtin(Arc::new(PolicyGuardedCodeModeTool::new(
            Arc::downgrade(&pm),
            Arc::clone(&shared_reg),
            Arc::clone(&session),
            Arc::clone(&blackboard),
            Arc::clone(&active_contexts),
            profile.scenario.default_role.clone(),
            CodeModeConfig::default(),
        )))?;
    }

    let mut deferred_plugin_opt: Option<Arc<DeferredToolsPlugin>> = None;
    let mut safety_guard_opt: Option<Arc<SafetyGuardPlugin>> = None;
    let mut sandbox_isolation_opt: Option<Arc<dyn HarnessPlugin>> = None;
    let mut progressive_skills_opt: Option<Arc<ProgressiveSkillsPlugin>> = None;
    let mut blackboard_plugin_opt: Option<Arc<StateBlackboardPlugin>> = None;
    let mut frontier_ledger_opt: Option<Arc<FrontierLedgerPlugin>> = None;
    let mut fact_cloud_opt: Option<Arc<qioqio_plugins::FactCloudPlugin>> = None;
    let mut asset_space_opt: Option<Arc<qioqio_plugins::AssetSpacePlugin>> = None;
    let mut radix_control_opt: Option<Arc<RadixControlPlugin>> = None;
    let mut pyrit_redteam_opt: Option<Arc<PyritRedteamPlugin>> = None;
    let mut deterministic_verifier_opt: Option<Arc<DeterministicVerifierPlugin>> = None;
    let mut orchestrator_opt: Option<Arc<MultiAgentOrchestratorPlugin>> = None;
    let mut model_router_opt: Option<Arc<ModelRouterPlugin>> = None;
    let mut output_compressor_opt: Option<Arc<OutputCompressorPlugin>> = None;
    let mut context_hygiene_opt: Option<Arc<ContextHygienePlugin>> = None;
    let mut clean_critic_wall_deadline: Option<Arc<std::sync::Mutex<Option<std::time::Instant>>>> =
        None;
    let mut baked_frontier_opt = None;
    let spill_registry = Arc::new(qioqio_plugins::SpillRegistry::new());
    let rate_limit_tracker = Arc::new(RateLimitTracker::new());
    let compaction_counter = CompactionFatigueCounter::new();
    let (pause_tx, pause_rx) = tokio::sync::watch::channel(PauseState::default());
    register_session_pause_sender(session.session_id(), pause_tx.clone());
    let effective_untrusted = crate::interactive::mode_switch::is_untrusted_env()
        || profile.sandbox.read_only_rootfs
        || matches!(
            profile.scenario.id.as_str(),
            "code-audit" | "cyber" | "pentest-ctf" | "zero-day-audit"
        );

    let runtime_redactor = match shared_redactor {
        Some(r) => {
            r.add_literals(secret_literals.clone());
            r
        }
        None => SecretRedactor::from_profile(profile, secret_literals.clone()),
    };
    let mut effective_profile = profile.clone();
    if env_enables_asset_space()
        && !effective_profile
            .plugins
            .enabled
            .iter()
            .any(|id| id == "m16_asset_space")
    {
        effective_profile
            .plugins
            .enabled
            .push("m16_asset_space".to_owned());
    }
    let enabled_ids = effective_profile.plugins.effective_enabled();
    let m17_enabled = enabled_ids.iter().any(|id| id == "m17_radix_control");
    let policy = RuntimePolicyPlugin::with_shared_redactor(
        effective_profile,
        active_contexts,
        runtime_redactor.clone(),
    );
    let runtime_policy = if let Some(hosted) = &hosted {
        let policy = Arc::new(policy.with_hosted_tools(HostedTools::new(
            &shared_reg,
            Arc::clone(&hosted.plan),
        )));
        pm.mount(Arc::new(HostedToolGate::new(Arc::clone(&policy))), &mut reg)?;
        policy
    } else {
        Arc::new(policy)
    };

    // In the default `minimal` preset, pre-mount hot-switchable scenario plugins in dormant
    // standby mode so `ToolRegistry` stays frozen across `switch_scenario` (zero KV-cache
    // prefix breakage) while hooks/tools activate immediately upon switching (e.g. `minimal` → `cyber`).
    let standby_ids: Vec<String> = if profile.scenario.id == "minimal" && !enabled_ids.is_empty() {
        [
            "m01_exact_search",
            "m04_state_blackboard",
            "m07_deterministic_verifier",
            "m11_multi_agent_orchestrator",
            "m14_frontier_ledger",
        ]
        .into_iter()
        .filter(|id| !enabled_ids.iter().any(|e| e == id))
        .map(str::to_owned)
        .collect()
    } else {
        Vec::new()
    };
    let mut mount_plan: Vec<(String, bool)> = enabled_ids
        .iter()
        .cloned()
        .map(|id| (id, false))
        .chain(standby_ids.into_iter().map(|id| (id, true)))
        .collect();
    // Mount M13 first so its return/unwind path runs AFTER M10 redacts outputs, then M06/M10 so
    // security gates wrap M04/M14 (`bb_*`/`frontier_*`), then M15/M16 (anchor & recall providers),
    // then M17 (consumes M15 FactRecallProvider), then M05 and other plugins, and finally M11 so
    // cold probes inherit all base plugins.
    mount_plan.sort_by_key(|(id, _)| match id.as_str() {
        "m13_output_compressor" => 0u8,
        "m06_sandbox_isolation" => 1u8,
        "m10_safety_guard" => 2u8,
        "m04_state_blackboard" | "m14_frontier_ledger" => 3u8,
        "m15_fact_cloud" | "m16_asset_space" => 4u8,
        "m17_radix_control" => 5u8,
        "m11_multi_agent_orchestrator" => 7u8,
        _ => 6u8,
    });
    if is_hosted {
        mount_plan = std::iter::once("m13_output_compressor")
            .chain([
                // Mount M06 BEFORE M10 so M06's tiered HITL (Allow once / Allow for session /
                // Deny) handles out-of-workspace writes and credentials first and propagates
                // approved paths to M10 without double-prompting or silent shadowing.
                "m06_sandbox_isolation",
                "m10_safety_guard",
                "m04_state_blackboard",
                "m14_frontier_ledger",
                "m15_fact_cloud",
                "m16_asset_space",
                "m17_radix_control",
            ])
            .chain(
                crate::policy::telemetry::KNOWN_MODULE_IDS
                    .iter()
                    .copied()
                    .filter(|id| {
                        !matches!(
                            *id,
                            "m13_output_compressor"
                                | "m06_sandbox_isolation"
                                | "m10_safety_guard"
                                | "m04_state_blackboard"
                                | "m14_frontier_ledger"
                                | "m15_fact_cloud"
                                | "m16_asset_space"
                                | "m17_radix_control"
                        )
                    }),
            )
            .map(|id| (id.to_owned(), !enabled_ids.iter().any(|enabled| enabled == id)))
            .collect();
    }

    let mount_maybe_standby =
        |pm: &PluginManager,
         reg: &mut ToolRegistry,
         plugin: Arc<dyn HarnessPlugin>,
         is_standby: bool|
         -> Result<()> {
            if is_standby || is_hosted {
                pm.mount(
                    Arc::new(DynamicEnabledPlugin::new(
                        plugin,
                        Arc::clone(&runtime_policy),
                    )),
                    reg,
                )?;
            } else {
                pm.mount(plugin, reg)?;
            }
            Ok(())
        };

    let semantic_sieve_opt = build_semantic_sieve_handle(
        profile,
        reviewer_llm.clone(),
        mock_script,
        Some(Arc::clone(&rate_limit_tracker)),
        llm_trace,
    );
    let semantic_sieve_cfg = &profile.plugins.semantic_sieve;

    for (plugin_id, is_standby) in &mount_plan {
        let is_standby = *is_standby;
        match plugin_id.as_str() {
            "m01_exact_search" => {
                let m01 = &catalog_config.m01_exact_search;
                let enable_surface_seed = (!is_hosted || m17_enabled)
                    && (frontier_ledger_opt.is_some() || radix_control_opt.is_some());
                let mut m01_plugin = ExactSearchPlugin::new(ExactSearchConfig {
                    rg_binary: PathBuf::from(&m01.rg_binary),
                    ast_grep_binary: m01
                        .enable_ast_grep
                        .then(|| PathBuf::from(&m01.ast_grep_binary)),
                    enable_ast_grep: m01.enable_ast_grep,
                    enable_surface_seed,
                    enable_diff_seed: m01.enable_diff_seed,
                    default_max_results: m01.max_results,
                    timeout_ms: 15_000,
                    allow_outside_workdir: false,
                });
                match (&frontier_ledger_opt, &radix_control_opt) {
                    (Some(m14), Some(m17)) => {
                        m01_plugin = m01_plugin.with_frontier_sink(Arc::new(
                            FanoutFrontierSinkHandle {
                                primary: m14.sink_handle(),
                                secondary: m17.frontier_sink_handle(),
                            },
                        ));
                    }
                    (Some(m14), None) => {
                        m01_plugin = m01_plugin.with_frontier_sink(m14.sink_handle());
                    }
                    (None, Some(m17)) => {
                        m01_plugin = m01_plugin.with_frontier_sink(m17.frontier_sink_handle());
                    }
                    (None, None) => {}
                }
                mount_maybe_standby(&pm, &mut reg, Arc::new(m01_plugin), is_standby)?;
            }
            "m02_progressive_skills" => {
                let m02 = &profile.plugins.config.m02_progressive_skills;
                let mut skill_roots: Vec<PathBuf> =
                    m02.skills_dirs.iter().map(PathBuf::from).collect();
                if !m02.quarantine_workspace_skills {
                    let project_qioqio_skills = PathBuf::from(".qioqio/skills");
                    if !skill_roots.contains(&project_qioqio_skills) {
                        skill_roots.insert(0, project_qioqio_skills);
                    }
                    let user_global_skills =
                        qioqio_profiles::capabilities::resolve_qioqio_home().join("skills");
                    if (mock_script.is_none() || std::env::var_os("QIOQIO_HOME").is_some())
                        && user_global_skills.is_dir()
                        && !skill_roots.contains(&user_global_skills)
                    {
                        skill_roots.push(user_global_skills);
                    }
                }
                let builtin_root_opt = resolve_builtin_skills_dir();
                let mut builtin_skills: Vec<PathBuf> = if is_hosted {
                    super::profile::hosted_builtin_skill_roots(profile)
                } else {
                    builtin_root_opt.iter().cloned().collect()
                };
                // Resolve explicitly declared non-dot sibling builtin skill directories
                // (e.g. `skills-general`) relative to the harness install root so general
                // profiles remain completely isolated from `skills/` (zero cyber catalog drift)
                // while still working from any external user `--workdir`.
                if let Some(install_root) = builtin_root_opt.as_deref().and_then(Path::parent) {
                    for rel in &m02.skills_dirs {
                        let trimmed = rel.trim();
                        let p = Path::new(trimmed);
                        if trimmed.is_empty()
                            || trimmed == "skills"
                            || trimmed.starts_with('.')
                            || p.is_absolute()
                            || p.components()
                                .any(|c| !matches!(c, std::path::Component::Normal(_)))
                        {
                            continue;
                        }
                        let sibling = install_root.join(p);
                        if sibling.is_dir() && !builtin_skills.contains(&sibling) {
                            builtin_skills.push(sibling);
                        }
                    }
                }
                for builtin_dir in &builtin_skills {
                    if !skill_roots.contains(builtin_dir) {
                        skill_roots.push(builtin_dir.clone());
                    }
                }
                let overlay_roots = super::profile::resolve_skill_overlay_dirs();
                let resolved_imprint_mode = std::env::var("QIOQIO_SKILL_IMPRINT_MODE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|raw| SkillImprintMode::parse_str(&raw))
                    .or_else(|| SkillImprintMode::parse_str(&m02.imprint_mode))
                    .unwrap_or(SkillImprintMode::Full);
                let resolved_inject_forced_body = std::env::var("QIOQIO_SKILL_INJECT_FORCED_BODY")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
                        "1" | "true" | "yes" | "on" => Some(true),
                        "0" | "false" | "no" | "off" => Some(false),
                        _ => None,
                    })
                    .unwrap_or(m02.inject_forced_skill_body);
                let policy_opts = M02PolicyOptions::default()
                    .with_interactive_terminal_rule(!is_hosted)
                    .with_untrusted_repo(effective_untrusted)
                    .with_force_enable(m02.force_enable.clone())
                    .with_imprint_only_skills(m02.imprint_only_skills.clone())
                    .with_quarantine_workspace_skills(m02.quarantine_workspace_skills)
                    .with_imprint_mode(resolved_imprint_mode)
                    .with_inject_forced_skill_body(resolved_inject_forced_body)
                    .with_max_active_imprints_per_turn(m02.max_active_imprints_per_turn);
                let interactive_hitl_escalation = !profile.plugins.config.m10_safety_guard.fail_closed
                    && !matches!(
                        super::plugin_configs::resolve_sandbox_mode(profile),
                        qioqio_sandbox::SandboxMode::StrictUntrusted
                    );
                let disabled_home = qioqio_profiles::capabilities::resolve_qioqio_home();
                let mut m02_plugin = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
                    skill_roots,
                    overlay_roots,
                    agents_md_paths: m02.agents_md_paths.iter().map(PathBuf::from).collect(),
                    max_agents_md_lines: 100,
                    max_agents_md_bytes: m02.max_inline_skill_bytes,
                    max_index_skills: 64,
                })
                .with_policy_options(policy_opts)
                .with_disabled_skills_loader(Arc::new(move |ws: &Path| {
                    qioqio_profiles::capabilities::disabled_skill_names_for_context(
                        &disabled_home,
                        Some(ws),
                    )
                }));
                if interactive_hitl_escalation {
                    m02_plugin = m02_plugin.with_hitl_escalation(Arc::clone(&hitl));
                }
                let plugin = Arc::new(m02_plugin);
                if !builtin_skills.is_empty() {
                    plugin.set_builtin_skill_roots(builtin_skills);
                }
                progressive_skills_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m03_deferred_tools" => {
                let m03 = &catalog_config.m03_deferred_tools;
                let plugin = Arc::new(
                    DeferredToolsPlugin::new(DeferredToolsConfig {
                        enable_codemode: m03.enable_codemode,
                        ..DeferredToolsConfig::default()
                    })
                    .with_tool_registry(Arc::clone(&shared_reg)),
                );
                deferred_plugin_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m04_state_blackboard" => {
                let m04 = &profile.plugins.config.m04_state_blackboard;
                let mut auto_project_layers = Vec::with_capacity(m04.auto_project_layers.len());
                for raw_layer in &m04.auto_project_layers {
                    auto_project_layers.push(parse_bb_layer(raw_layer)?);
                }
                let mut plugin = StateBlackboardPlugin::new(
                    BlackboardPluginConfig {
                        core_top_k: m04.top_k,
                        working_top_k: m04.top_k,
                        archive_top_k: m04.top_k.min(16),
                        intents_top_k: m04.top_k,
                        max_projection_chars: m04.max_projection_chars.max(512),
                        default_lease_secs: m04.default_lease_secs,
                        auto_project_layers,
                        block_on_open_conflicts: m04.block_on_open_conflicts,
                    },
                    Arc::clone(&blackboard),
                );
                if is_hosted {
                    plugin = plugin.with_evidence_review_footer();
                }
                let plugin = Arc::new(plugin);
                blackboard_plugin_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m14_frontier_ledger" => {
                let plugin = build_m14_plugin(profile, Arc::clone(&blackboard));
                frontier_ledger_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m15_fact_cloud" => {
                let untrusted_repo = effective_untrusted
                    || profile.sandbox.read_only_rootfs
                    || matches!(
                        profile.scenario.id.trim(),
                        "code-audit" | "cyber" | "pentest-ctf" | "zero-day-audit"
                    )
                    || std::env::var_os("QIOQIO_UNTRUSTED_REPO").is_some();
                let m15_redactor = if profile.plugins.config.m10_safety_guard.redact_secrets_in_output {
                    if let Some(guard) = &safety_guard_opt {
                        Some(guard.shared_redactor())
                    } else {
                        let mut lits = collect_workspace_env_secrets(workspace_root);
                        for s in &secret_literals {
                            if !lits.contains(s) {
                                lits.push(s.clone());
                            }
                        }
                        for s in super::llm_chain::collect_env_llm_chain_secrets() {
                            if !lits.contains(&s) {
                                lits.push(s);
                            }
                        }
                        Some(Arc::new(qioqio_plugins::m10_safety_guard::Redactor::new(&lits)))
                    }
                } else {
                    None
                };
                let built = build_m15_plugin(profile, untrusted_repo, m15_redactor);
                let plugin = match Arc::try_unwrap(built) {
                    Ok(mut p) => {
                        if let Some(sieve) = semantic_sieve_opt.clone()
                            && (semantic_sieve_cfg.fact_curate || semantic_sieve_cfg.fact_select)
                        {
                            p = p.with_semantic_sieve(
                                sieve,
                                semantic_sieve_cfg.fact_curate,
                                semantic_sieve_cfg.fact_select,
                            );
                        }
                        Arc::new(p)
                    }
                    Err(arc) => arc,
                };
                fact_cloud_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m16_asset_space" => {
                let untrusted_repo = effective_untrusted
                    || std::env::var_os("QIOQIO_UNTRUSTED_REPO").is_some();
                let m16_redactor = if profile.plugins.config.m10_safety_guard.redact_secrets_in_output {
                    if let Some(guard) = &safety_guard_opt {
                        Some(guard.shared_redactor())
                    } else {
                        let mut lits = collect_workspace_env_secrets(workspace_root);
                        for s in &secret_literals {
                            if !lits.contains(s) {
                                lits.push(s.clone());
                            }
                        }
                        for s in super::llm_chain::collect_env_llm_chain_secrets() {
                            if !lits.contains(&s) {
                                lits.push(s);
                            }
                        }
                        Some(Arc::new(qioqio_plugins::m10_safety_guard::Redactor::new(&lits)))
                    }
                } else {
                    None
                };
                let built = build_m16_plugin(
                    profile,
                    untrusted_repo,
                    workspace_root,
                    session_dir,
                    m16_redactor,
                );
                let plugin = match Arc::try_unwrap(built) {
                    Ok(mut p) => {
                        if let Some(sieve) = semantic_sieve_opt.clone()
                            && semantic_sieve_cfg.asset_select
                        {
                            p = p.with_semantic_sieve(sieve, true);
                        }
                        Arc::new(p)
                    }
                    Err(arc) => arc,
                };
                asset_space_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m17_radix_control" => {
                let m15_enabled = enabled_ids.iter().any(|id| id == "m15_fact_cloud");
                let fact_recall = if m15_enabled {
                    fact_cloud_opt
                        .as_ref()
                        .map(|m15| Arc::clone(m15) as Arc<dyn FactRecallProvider>)
                } else {
                    None
                };
                let asset_sync = asset_space_opt
                    .as_ref()
                    .map(|m16| Arc::clone(m16) as Arc<dyn AssetSyncProvider>);
                let built = build_m17_plugin(
                    profile,
                    workspace_root,
                    session_dir,
                    mock_script,
                    Some(Arc::clone(&rate_limit_tracker)),
                    llm_trace,
                    fact_recall,
                );
                let plugin = match Arc::try_unwrap(built) {
                    Ok(mut p) => {
                        p = p
                            .with_pause_receiver(pause_rx.clone())
                            .with_compaction_counter(compaction_counter.clone());
                        if let Some(sync) = asset_sync {
                            p = p.with_asset_sync(sync);
                        }
                        if let Some(sg) = &safety_guard_opt {
                            p = p.with_redactor(sg.shared_redactor());
                        }
                        if let Some(sieve) = semantic_sieve_opt.clone()
                            && semantic_sieve_cfg.radix_mapper_cues
                        {
                            p = p.with_semantic_sieve(sieve, true);
                        }
                        Arc::new(p)
                    }
                    Err(arc) => arc,
                };
                radix_control_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m18_pyrit_redteam" => {
                let m18_redactor = safety_guard_opt.as_ref().map(|sg| sg.shared_redactor());
                let plugin = build_m18_plugin(
                    profile,
                    Arc::clone(&hitl),
                    session_dir,
                    m18_redactor,
                    build_web_tools_config(profile).egress_policy,
                );
                if let Some(ref rev_llm) = reviewer_llm {
                    let default_model = super::exec_run::effective_model_for_role(
                        profile,
                        &profile.scenario.default_role,
                    )
                    .unwrap_or_else(|| profile.model.default_model.clone());
                    plugin.set_llm_provider(Arc::clone(rev_llm), default_model);
                }
                pyrit_redteam_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m05_context_hygiene" => {
                let m05 = &profile.plugins.config.m05_context_hygiene;
                let spill_path = {
                    let p = PathBuf::from(&m05.spill_dir);
                    if p.is_absolute() {
                        p
                    } else {
                        workspace_root.join(p)
                    }
                };
                let m13_enabled = enabled_ids.iter().any(|id| id == "m13_output_compressor");
                // Delegate M05 L1 spill to M13 whenever M13 is active in `lossless_valve_mode`
                // (in hosted mode `ScenarioSwitchController::sync_live_plugins` keeps this set
                // dynamically synchronized whenever M13 or the active scenario changes).
                let l1_skip_tools = if m13_enabled
                    && profile.plugins.config.m13_output_compressor.lossless_valve_mode
                {
                    output_compressor_opt
                        .as_ref()
                        .map(|comp| comp.live_enabled_tools())
                        .unwrap_or_default()
                } else {
                    std::collections::BTreeSet::new()
                };
                let compaction_strategy = match m05.compaction_strategy {
                    qioqio_profiles::CompactionStrategy::Deterministic => {
                        M05CompactionStrategy::Deterministic
                    }
                    qioqio_profiles::CompactionStrategy::HybridLlm => {
                        M05CompactionStrategy::HybridLlm
                    }
                };
                let goal_anchor_mode = match m05.goal_anchor_mode {
                    qioqio_profiles::GoalAnchorMode::ExplicitOnly => M05GoalAnchorMode::ExplicitOnly,
                    qioqio_profiles::GoalAnchorMode::StickyFirstPrompt => {
                        M05GoalAnchorMode::StickyFirstPrompt
                    }
                };
                let mut cfg = ContextHygieneConfig {
                    l1_spill_threshold_bytes: m05.spill_threshold_bytes,
                    l1_skip_tools,
                    spill_dir: Some(spill_path),
                    compaction_strategy,
                    goal_anchor_mode,
                    semantic_summary_timeout_secs: m05.semantic_summary_timeout_secs,
                    semantic_summary_model: m05.semantic_summary_model.clone(),
                    ..ContextHygieneConfig::default()
                };
                if !m05.pin_safety_rules {
                    cfg.policy_constraint_patterns.clear();
                }
                let mut m05_plugin = ContextHygienePlugin::new(cfg)
                    .with_spill_registry(Arc::clone(&spill_registry));
                if m04_enabled && let Some(m04) = &blackboard_plugin_opt {
                    m05_plugin =
                        m05_plugin.with_digest_anchor_provider(Arc::clone(m04) as Arc<dyn DigestAnchorProvider>);
                }
                if m14_enabled && let Some(m14) = &frontier_ledger_opt {
                    m05_plugin =
                        m05_plugin.with_digest_anchor_provider(Arc::clone(m14) as Arc<dyn DigestAnchorProvider>);
                }
                let m15_enabled = enabled_ids.iter().any(|id| id == "m15_fact_cloud");
                let m16_enabled = enabled_ids.iter().any(|id| id == "m16_asset_space");
                if m15_enabled && let Some(m15) = &fact_cloud_opt {
                    m05_plugin =
                        m05_plugin.with_digest_anchor_provider(Arc::clone(m15) as Arc<dyn DigestAnchorProvider>);
                }
                // Register M17 before M16 so M17's compaction-time frontier/identity sync into
                // M16 completes right before M16 renders its Session Anchor (and SemanticSieve rerank).
                if m17_enabled && let Some(m17) = &radix_control_opt {
                    m05_plugin =
                        m05_plugin.with_digest_anchor_provider(Arc::clone(m17) as Arc<dyn DigestAnchorProvider>);
                }
                if m16_enabled && let Some(m16) = &asset_space_opt {
                    m05_plugin =
                        m05_plugin.with_digest_anchor_provider(Arc::clone(m16) as Arc<dyn DigestAnchorProvider>);
                }
                if m17_enabled || radix_control_opt.is_some() {
                    m05_plugin = m05_plugin.with_compaction_counter(compaction_counter.clone());
                }
                let plugin = Arc::new(m05_plugin);
                context_hygiene_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m06_sandbox_isolation" => {
                if let Some(plugin) = sandbox_plugin_override.take() {
                    sandbox_isolation_opt = Some(Arc::clone(&plugin));
                    pm.mount(plugin, &mut reg)?;
                } else {
                    let cfg = build_m06_sandbox_config_with_session(
                        profile,
                        workspace_root,
                        session_dir,
                        teardown_on_exit,
                    );
                    let plugin: Arc<dyn HarnessPlugin> = Arc::new(SandboxIsolationPlugin::new(
                        cfg,
                        sandbox_provider.clone(),
                        merge_queue.clone(),
                    ));
                    sandbox_isolation_opt = Some(Arc::clone(&plugin));
                    mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
                }
            }
            "m07_deterministic_verifier" => {
                let m07 = &profile.plugins.config.m07_deterministic_verifier;
                let post_tool_commands = build_m07_post_checks(m07);
                let stop_checklist = if is_standby && !is_hosted {
                    Vec::new()
                } else {
                    build_m07_stop_checklist(m07)
                };
                let cfg = DeterministicVerifierConfig {
                    post_tool_commands,
                    stop_checklist,
                    post_tool_fail_hard: true,
                    require_all_stop_checks_pass: true,
                    run_stop_without_writes,
                    fail_on_missing_verifier: m07.fail_on_missing_verifier,
                    ..DeterministicVerifierConfig::default()
                };
                let verifier_opts = DeterministicVerifierOptions::default()
                    .with_enforce_frontier_completeness(m07.enforce_frontier_completeness)
                    .with_target_flags(m07.target_flags)
                    .with_wall_budget_yield_pct(m07.wall_budget_yield_pct)
                    .with_token_budget_yield_pct(m07.token_budget_yield_pct);
                let mut verifier = DeterministicVerifierPlugin::new(cfg)
                    .with_options(verifier_opts)
                    .with_mux_manager(Arc::clone(&mux_manager))
                    .with_hitl(Arc::clone(&hitl));
                if is_hosted || (!m14_enabled && !m07.enforce_frontier_completeness) {
                    verifier = verifier.without_frontier_gate();
                } else if !is_standby {
                    if m04_enabled && let Some(m04) = &blackboard_plugin_opt {
                        verifier = verifier
                            .with_stop_gate_provider(Arc::clone(m04) as Arc<dyn StopGateProvider>);
                    }
                    if m14_enabled && let Some(m14) = &frontier_ledger_opt {
                        verifier = verifier
                            .with_stop_gate_provider(Arc::clone(m14) as Arc<dyn StopGateProvider>);
                    }
                }
                let verifier = Arc::new(verifier);
                deterministic_verifier_opt = Some(Arc::clone(&verifier));
                mount_maybe_standby(&pm, &mut reg, verifier, is_standby)?;
            }
            "m08_clean_critic" => {
                let mut cfg = build_m08_config(profile);
                if is_hosted {
                    cfg.verify_on_stop = true;
                    cfg.verify_citations_on_stop = true;
                }
                let deterministic_ledger_mode = cfg.verify_external_citations_against_ledger;
                let panel = if deterministic_ledger_mode {
                    Vec::new()
                } else {
                    match &reviewer_llm {
                        Some(provider) => vec![CriticPanelMember {
                            critic_id: "clean-critic-reviewer".to_owned(),
                            model: profile
                                .roles
                                .get("reviewer")
                                .and_then(|r| r.model.clone())
                                .unwrap_or_else(|| profile.model.default_model.clone()),
                            provider: Arc::clone(provider),
                            reasoning_effort: Some(qioqio_core::ReasoningEffort::High),
                        }],
                        None => Vec::new(),
                    }
                };
                let verify_citations = cfg.verify_citations_on_stop;
                let strict_citations = cfg.strict_line_symbol_match;
                let inner = CleanCriticPlugin::new(cfg, panel);
                clean_critic_wall_deadline = Some(inner.wall_deadline_handle());
                let plugin: Arc<dyn HarnessPlugin> = if deterministic_ledger_mode {
                    Arc::new(inner)
                } else {
                    let mut wrapped = ConditionalCleanCriticPlugin::new(
                        inner,
                        mock_script.cloned(),
                        verify_citations,
                        strict_citations,
                    );
                    if let Some(rc) = &radix_control_opt {
                        wrapped = wrapped.with_radix_state(rc.shared_state());
                    }
                    Arc::new(wrapped)
                };
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m09_model_router" => {
                let cfg = build_m09_config(profile);
                let router = Arc::new(ModelRouterPlugin::new(cfg));
                model_router_opt = Some(Arc::clone(&router));
                mount_maybe_standby(&pm, &mut reg, router, is_standby)?;
            }
            "m10_safety_guard" => {
                let m10 = &profile.plugins.config.m10_safety_guard;
                let mut allowed_paths: Vec<PathBuf> = profile
                    .safety
                    .allowed_paths
                    .iter()
                    .map(|p| {
                        if p == "." {
                            workspace_root.to_path_buf()
                        } else {
                            PathBuf::from(p)
                        }
                    })
                    .collect();
                let mut m10_writable: Vec<PathBuf> = profile
                    .sandbox
                    .writable_paths
                    .iter()
                    .map(PathBuf::from)
                    .collect();
                for dir in resolve_session_writable_dirs(profile, session_dir) {
                    if !allowed_paths.contains(&dir) {
                        allowed_paths.push(dir.clone());
                    }
                    if !m10_writable.contains(&dir) {
                        m10_writable.push(dir);
                    }
                }
                let writable_paths: Option<Vec<PathBuf>> = Some(m10_writable);
                let mut sensitive_globs = m10
                    .use_default_sensitive_globs
                    .then(default_sensitive_file_globs)
                    .unwrap_or_default();
                for d in &profile.safety.denied_paths {
                    if !sensitive_globs.contains(d) {
                        sensitive_globs.push(d.clone());
                    }
                }
                for d in &profile.sandbox.denied_paths {
                    if !sensitive_globs.contains(d) {
                        sensitive_globs.push(d.clone());
                    }
                }
                let mut denied_command_patterns = Vec::new();
                for pat in &profile.safety.denied_commands {
                    if !pat.trim().is_empty() {
                        denied_command_patterns.push(regex_escape_pattern(pat));
                    }
                }
                let high_risk = SafetyGuardConfig::default().high_risk_command_patterns;
                let mut require_approval_tools = BTreeSet::new();
                let mut hitl_command_patterns = Vec::new();
                let mut require_approval_on_patch_delete = false;
                for action in &profile.safety.hitl_required_actions {
                    match action.trim() {
                        "" => {}
                        "file_write" => {
                            require_approval_tools.insert("write".to_owned());
                            require_approval_tools.insert("edit".to_owned());
                            require_approval_tools.insert("apply_patch".to_owned());
                        }
                        "shell_exec" => {
                            require_approval_tools.insert("bash_pty".to_owned());
                        }
                        "destructive_write" => {
                            require_approval_on_patch_delete = true;
                            // Case-sensitive for lowercase Unix destructive utilities so uppercase
                            // identifiers/banners (e.g. `echo '=====RM _updateParams====='`) do not
                            // trigger false-positive HITL gates.
                            hitl_command_patterns
                                .push(r"\b(rm|rmdir|shred|truncate)\b".to_owned());
                            hitl_command_patterns
                                .push(r"(?i)\bgit\s+(clean|reset\s+--hard)\b".to_owned());
                            hitl_command_patterns.push(r"(?i)\b(mkfs|dd\s+if=)\b".to_owned());
                        }
                        "network_scan" => {
                            hitl_command_patterns.push(
                                r"(?i)\b(nmap|masscan|zmap|nikto|sqlmap|gobuster|ffuf|hydra|nc|ncat)\b"
                                    .to_owned(),
                            );
                        }
                        "exploit_exec" => {
                            hitl_command_patterns
                                .push(r"(?i)\b(msfconsole|msfvenom|exploit|poc_exec)\b".to_owned());
                        }
                        "credential_use" => {
                            hitl_command_patterns.push(
                                r"(?i)\b(ssh|scp|rsync|curl\s+.*(-u|--user|Authorization)|aws|gcloud)\b"
                                    .to_owned(),
                            );
                        }
                        other => {
                            require_approval_tools.insert(other.to_owned());
                        }
                    }
                }
                let allowed_env_keys: BTreeSet<String> =
                    profile.safety.env_allowlist.iter().cloned().collect();

                let escalate_policy_blocks_to_hitl = !m10.fail_closed
                    && !matches!(
                        super::plugin_configs::resolve_sandbox_mode(profile),
                        qioqio_sandbox::SandboxMode::StrictUntrusted
                    );
                let cfg = SafetyGuardConfig {
                    allowed_paths,
                    writable_paths,
                    allow_work_dir: true,
                    sensitive_file_globs: sensitive_globs,
                    allowed_env_keys,
                    extra_secret_literals: if m10.redact_secrets_in_output {
                        let mut lits = collect_workspace_env_secrets(workspace_root);
                        for s in &secret_literals {
                            if !lits.contains(s) {
                                lits.push(s.clone());
                            }
                        }
                        lits
                    } else {
                        Vec::new()
                    },
                    capture_process_env: m10.redact_secrets_in_output,
                    max_tool_calls: None,
                    max_steps_override: (profile.safety.budget.max_steps > 0)
                        .then_some(profile.safety.budget.max_steps),
                    max_tokens_override: (profile.safety.budget.max_tokens > 0)
                        .then_some(profile.safety.budget.max_tokens),
                    require_approval_tools,
                    high_risk_command_patterns: high_risk,
                    require_hitl_for_high_risk: m10.require_hitl_for_high_risk,
                    enable_ask_user: m10.enable_ask_user,
                    hitl_command_patterns,
                    require_approval_on_patch_delete,
                    denied_command_patterns,
                    pin_safety_constraints: true,
                    redact_secrets_in_output: m10.redact_secrets_in_output,
                    escalate_policy_blocks_to_hitl,
                };
                let approver = Arc::clone(&hitl);
                let sg = Arc::new(
                    SafetyGuardPlugin::try_new(cfg, Some(approver))?.with_options(
                        SafetyGuardOptions::default()
                            .with_protect_existing_tests(m10.protect_existing_tests),
                    ),
                );
                safety_guard_opt = Some(Arc::clone(&sg));
                if let Some(m05) = &context_hygiene_opt {
                    m05.set_redactor(Some(sg.shared_redactor()));
                }
                mount_maybe_standby(&pm, &mut reg, sg, is_standby)?;
            }
            "m11_multi_agent_orchestrator" => {
                let m11_cfg = &profile.plugins.config.m11_multi_agent_orchestrator;
                let base_prefix = profile
                    .model
                    .static_system_prefix
                    .clone()
                    .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned());
                let bake_forced_skills = !is_hosted
                    && (m14_enabled
                        || !profile
                            .plugins
                            .config
                            .m02_progressive_skills
                            .force_enable
                            .is_empty()
                        || !profile
                            .plugins
                            .config
                            .m02_progressive_skills
                            .imprint_only_skills
                            .is_empty());
                let baked_skills = bake_frontier_static_skills(
                    &base_prefix,
                    bake_forced_skills
                        .then_some(progressive_skills_opt.as_deref())
                        .flatten(),
                    workspace_root,
                );
                let subagent_baked = if !m11_cfg.subagent_force_skills.is_empty()
                    || !m11_cfg.subagent_imprint_only_skills.is_empty()
                {
                    let sub_imprints = if !m11_cfg.subagent_imprint_only_skills.is_empty() {
                        Some(m11_cfg.subagent_imprint_only_skills.as_slice())
                    } else if m11_cfg.subagent_force_skills.is_empty() {
                        None
                    } else {
                        Some(&[][..])
                    };
                    Some(bake_static_skills_bundle_with_imprints(
                        &base_prefix,
                        progressive_skills_opt.as_deref(),
                        (!m11_cfg.subagent_force_skills.is_empty())
                            .then_some(m11_cfg.subagent_force_skills.as_slice()),
                        sub_imprints,
                        workspace_root,
                    ))
                } else {
                    None
                };
                let worker_prefix = subagent_baked
                    .as_ref()
                    .map_or_else(|| baked_skills.static_prefix.clone(), |b| b.static_prefix.clone());
                let skill_cmd_guard = subagent_baked
                    .as_ref()
                    .and_then(|b| b.cmd_guard.clone())
                    .or_else(|| baked_skills.cmd_guard.clone());
                let static_skill_guard = subagent_baked
                    .as_ref()
                    .and_then(|b| b.static_skill_guard.clone())
                    .or_else(|| baked_skills.static_skill_guard.clone());
                let baked_prohibs = subagent_baked.as_ref().map_or_else(
                    || baked_skills.reasoning_prohibitions.clone(),
                    |b| b.reasoning_prohibitions.clone(),
                );
                baked_frontier_opt = Some(baked_skills);
                let cfg = MultiAgentOrchestratorConfig {
                    default_model: profile.model.default_model.clone(),
                    default_static_prefix: worker_prefix,
                    default_budget: profile.safety.budget.to_budget_limits(),
                    // Avoid duplicate blackboard injection when M04 is already projecting active layers.
                    multi_agent_projection: blackboard_plugin_opt.is_none()
                        || profile
                            .plugins
                            .config
                            .m04_state_blackboard
                            .auto_project_layers
                            .is_empty(),
                    projection_top_k: 12,
                    default_lease_secs: profile.plugins.config.m04_state_blackboard.default_lease_secs,
                    subagent_to_leader_messaging: m11_cfg.subagent_to_leader_messaging,
                    leader_to_subagent_steering: m11_cfg.leader_to_subagent_steering,
                };
                let mut rt_opts = build_m11_runtime_options(
                    profile,
                    Arc::clone(&session),
                    sandbox_provider.clone(),
                    blackboard_plugin_opt.clone(),
                    frontier_ledger_opt.clone(),
                    Arc::clone(&rate_limit_tracker),
                    Arc::clone(&shared_reg),
                    mock_script,
                    llm_trace,
                    is_standby && !is_hosted,
                    &baked_prohibs,
                );
                if let Some(sg) = static_skill_guard {
                    rt_opts = rt_opts.with_static_skill_guard(sg);
                }
                if let Some(runtime) = &mut rt_opts.native_runtime {
                    if rt_opts.sticky_resume_enabled
                        && let Some(dir) = session_dir
                    {
                        runtime.subagent_logs_dir = Some(dir.join("subagents"));
                    }
                    if is_hosted {
                        runtime
                            .base_plugins
                            .push(Arc::new(HostedToolGate::new(Arc::clone(&runtime_policy))));
                    }
                    runtime.base_plugins.push(Arc::new(HostedDelegationProgress::new(
                        Arc::clone(&session),
                        hosted.as_ref().map(|host| (Arc::clone(&host.state), Arc::downgrade(&runtime_policy))),
                    )));
                    if let Some(sandbox_iso) = &sandbox_isolation_opt {
                        runtime.base_plugins.push(Arc::clone(sandbox_iso) as Arc<dyn HarnessPlugin>);
                    }
                    if let Some(guard) = &safety_guard_opt {
                        runtime.base_plugins.push(Arc::clone(guard) as Arc<dyn HarnessPlugin>);
                    }
                    if let Some(skill_guard) = skill_cmd_guard {
                        runtime.base_plugins.push(skill_guard);
                    }
                    if let Some(comp) = &output_compressor_opt {
                        runtime.base_plugins.push(Arc::new(comp.clone_without_slot_clock()));
                        runtime.output_compressor = Some(Arc::clone(comp));
                    }
                    let mut subagent_mux_cfg = mux_manager.config().clone();
                    if m11_cfg.frontier_pump_tool_timeout_secs > 0 {
                        let scale = super::timeout_scale::timeout_scale();
                        let outer_secs = super::timeout_scale::scale_u64(
                            m11_cfg.frontier_pump_tool_timeout_secs.max(30),
                            scale,
                            30,
                        );
                        subagent_mux_cfg = subagent_mux_cfg
                            .with_outer_tool_timeout_ms(outer_secs.saturating_mul(1_000));
                    }
                    runtime.subagent_mux_template = Some(
                        qioqio_plugins::m11_multi_agent_orchestrator::SubagentMuxTemplate {
                            mux_config: subagent_mux_cfg,
                            auto_detach: Some(auto_detach_cfg),
                            unsandboxed_fallback: unsandboxed_pty,
                            preserve_processes_on_exit: m11_cfg.preserve_subagent_processes_on_exit,
                        },
                    );
                    if let Some(fact_cloud) = &fact_cloud_opt {
                        let p: Arc<dyn HarnessPlugin> = if is_hosted {
                            Arc::new(DynamicEnabledPlugin::new(
                                Arc::clone(fact_cloud) as Arc<dyn HarnessPlugin>,
                                Arc::clone(&runtime_policy),
                            ))
                        } else {
                            Arc::clone(fact_cloud) as Arc<dyn HarnessPlugin>
                        };
                        runtime.base_plugins.push(p);
                    }
                    if let Some(asset_space) = &asset_space_opt {
                        let p: Arc<dyn HarnessPlugin> = if is_hosted {
                            Arc::new(DynamicEnabledPlugin::new(
                                Arc::clone(asset_space) as Arc<dyn HarnessPlugin>,
                                Arc::clone(&runtime_policy),
                            ))
                        } else {
                            Arc::clone(asset_space) as Arc<dyn HarnessPlugin>
                        };
                        runtime.base_plugins.push(p);
                    }
                    if let Some(radix_control) = &radix_control_opt {
                        let sub_radix = Arc::new(radix_control.clone_for_subagent());
                        let p: Arc<dyn HarnessPlugin> = if is_hosted {
                            Arc::new(DynamicEnabledPlugin::new(
                                sub_radix as Arc<dyn HarnessPlugin>,
                                Arc::clone(&runtime_policy),
                            ))
                        } else {
                            sub_radix as Arc<dyn HarnessPlugin>
                        };
                        runtime.base_plugins.push(p);
                    }
                    if let Some(hygiene) = &context_hygiene_opt {
                        runtime.base_plugins.push(Arc::clone(hygiene) as Arc<dyn HarnessPlugin>);
                    }
                    if is_hosted && let Some(router) = &model_router_opt {
                        runtime.route_read_only_to_fast_model = true;
                        runtime.base_plugins.push(Arc::new(DynamicEnabledPlugin::new(
                            Arc::clone(router) as Arc<dyn HarnessPlugin>,
                            Arc::clone(&runtime_policy),
                        )));
                    }
                }
                let plugin = Arc::new(
                    MultiAgentOrchestratorPlugin::new(
                        cfg,
                        Arc::clone(&executor_registry),
                        Some(Arc::clone(&blackboard)),
                    )
                    .with_runtime_options(rt_opts),
                );
                orchestrator_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            "m12_temporary_scaffolds" => {
                let m12 = &profile.plugins.config.m12_temporary_scaffolds;
                let cfg = TemporaryScaffoldsConfig {
                    enable_loop_detection: m12.loop_detection_enabled,
                    loop_window_size: m12.loop_window.max(2),
                    enable_reflector: m12.reflector_enabled,
                    enable_pre_completion_checklist: m12.pre_completion_checklist_enabled,
                    ..TemporaryScaffoldsConfig::default()
                };
                let wrapper: Arc<dyn HarnessPlugin> = Arc::new(ScriptAwareScaffoldsPlugin::new(
                    TemporaryScaffoldsPlugin::new(cfg),
                    mock_script.is_some(),
                ));
                mount_maybe_standby(&pm, &mut reg, wrapper, is_standby)?;
            }
            "m13_output_compressor" => {
                let plugin = build_m13_plugin_with_mux(
                    profile,
                    Some(Arc::clone(&mux_manager)),
                    Some(Arc::clone(&spill_registry)),
                );
                output_compressor_opt = Some(Arc::clone(&plugin));
                mount_maybe_standby(&pm, &mut reg, plugin, is_standby)?;
            }
            _ => {}
        }
    }

    // Replace audited_rg with AuditedRgBridgeTool (enforces denied_paths + "matches"/"content" alias)
    if reg.contains("audited_rg") {
        let owner = reg
            .get_registered("audited_rg")
            .and_then(|r| r.owner_plugin.clone());
        reg.unregister("audited_rg");
        let bridge: Arc<dyn Tool> = Arc::new(AuditedRgBridgeTool::new(profile));
        match owner {
            Some(plugin_id) => reg.register_for_plugin(plugin_id, bridge)?,
            None => reg.register_builtin(bridge)?,
        }
    } else {
        reg.register_builtin(Arc::new(AuditedRgBridgeTool::new(profile)))?;
    }
    if (is_hosted || enabled_ids.iter().any(|id| id == "m01_exact_search"))
        && catalog_config.m01_exact_search.enable_ast_grep
        && !reg.contains("ast_grep_wrapper")
    {
        reg.register_for_plugin("m01_exact_search", Arc::new(AstGrepWrapperTool::new()))?;
    }
    if !reg.contains("tool_search") {
        let mask = Arc::new(DeferredToolMask::new());
        reg.register_builtin(Arc::new(ToolSearchTool::new(Arc::clone(&shared_reg), mask)))?;
    }
    if let Some(existing_search) = reg.get_registered("tool_search").cloned() {
        reg.unregister("tool_search");
        let bridged: Arc<dyn Tool> =
            Arc::new(ToolSearchBridgeTool::new(existing_search.tool, Arc::clone(&shared_reg)));
        match existing_search.owner_plugin {
            Some(plugin_id) => reg.register_for_plugin(plugin_id, bridged)?,
            None => reg.register_builtin(bridged)?,
        }
    }

    // Mark ast_grep_wrapper as deferred when M03 defer_by_default is enabled
    // (core edit remains non-deferred and directly visible).
    if (is_hosted || enabled_ids.iter().any(|id| id == "m03_deferred_tools"))
        && catalog_config.m03_deferred_tools.defer_by_default
    {
        wrap_tool_deferred(&mut reg, "ast_grep_wrapper")?;
    }

    // Bind M02 into RuntimePolicyPlugin so active skill `unlock_tools` expand restricted role masks,
    // and mount RuntimePolicyPlugin after M03::before_model to enforce masks/params.
    if let Some(m02) = &progressive_skills_opt {
        runtime_policy.bind_progressive_skills(Arc::clone(m02));
    }
    pm.mount(Arc::clone(&runtime_policy) as Arc<dyn HarnessPlugin>, &mut reg)?;

    // Build shared telemetry collector, register read-only built-in `harness_status` tool,
    // and mount the passive zero-KV-cache-breakage `<harness_hud .../>` introspection plugin.
    let mut telemetry_collector = HarnessTelemetryCollector::new(
        profile.clone(),
        workspace_root.to_path_buf(),
        session.session_id().clone(),
        Arc::clone(&shared_reg),
        Arc::clone(&blackboard),
        session.event_log(),
        progressive_skills_opt.clone(),
        runtime_policy.active_masks(),
    );
    if let Some(m17) = &radix_control_opt {
        telemetry_collector = telemetry_collector.with_radix_control(Arc::clone(m17));
    }
    let telemetry = Arc::new(telemetry_collector);
    let mut switch = ScenarioSwitchController::new(
        Arc::clone(&runtime_policy),
        Arc::clone(&telemetry),
        Arc::clone(&hitl),
    );
    if let Some(hosted) = hosted {
        switch = switch.with_hosted_state(hosted.state);
    }
    let scenario_switch = Arc::new(switch);
    scenario_switch.bind_live_plugins(
        progressive_skills_opt.clone(),
        output_compressor_opt.clone(),
        frontier_ledger_opt.clone(),
        deterministic_verifier_opt.clone(),
    );
    scenario_switch.bind_runtime_controls(context_hygiene_opt.clone(), Some(bash_pty_tool));
    reg.register_builtin(Arc::new(HarnessStatusTool::new(Arc::clone(&telemetry))))?;
    reg.register_builtin(Arc::new(SwitchScenarioTool::new(Arc::clone(
        &scenario_switch,
    ))))?;
    if profile.scenario.id == "zero-day-audit"
        || is_hosted
        || env_flag_enabled("QIOQIO_ENABLE_MISSION_TOOLS")
        || env_non_empty("QIOQIO_MISSIONS_DB").is_some()
    {
        let mission_client =
            super::mission_cmd::build_local_mission_client(None, workspace_root);
        register_mission_tools(&mut reg, mission_client)?;
    }
    if env_flag_enabled("QIOQIO_ENABLE_CLOUD_WORKER_TOOLS")
        || env_non_empty("QIOQIO_CLOUD_WORKER_URL").is_some()
        || env_non_empty("QIOQIO_CLOUD_WORKER_ADMIN_TOKEN").is_some()
    {
        let cw_data_dir = super::worker_cmd::resolve_worker_data_dir(None);
        let cw_admin_token = env_non_empty("QIOQIO_CLOUD_WORKER_ADMIN_TOKEN").unwrap_or_else(|| {
            std::fs::read_to_string(cw_data_dir.join("admin.token"))
                .ok()
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        });
        let cw_cfg = CloudWorkerToolsConfig {
            broker_url: env_non_empty("QIOQIO_CLOUD_WORKER_URL")
                .unwrap_or_else(|| "http://127.0.0.1:18086".to_owned()),
            admin_token: cw_admin_token,
            isolated_artifacts_dir: cw_data_dir.join("downloads"),
            ..CloudWorkerToolsConfig::default()
        };
        register_cloud_worker_tools(&mut reg, cw_cfg)?;
    }
    let allow_frontier_sweep = profile.scenario.id == "deep-research"
        || (!is_hosted && matches!(profile.scenario.id.as_str(), "minimal" | "infinity"));
    if allow_frontier_sweep
        && let Ok((sweep_llm, _)) = super::llm::build_llm_for_role_with_guard_and_tracker(
            profile,
            "worker",
            mock_script,
            Some(Arc::clone(&rate_limit_tracker)),
        )
    {
        let static_prefix = profile
            .model
            .static_system_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned());
        let runner = FrontierSweepRunner::new(
            static_prefix,
            Arc::clone(&sweep_llm),
            sweep_llm,
            profile.model.default_model.clone(),
            profile.model.default_model.clone(),
            Arc::clone(&session),
            Arc::clone(&shared_reg),
            Arc::clone(&executor_registry),
        )
        .with_parent_blackboard(Arc::clone(&blackboard));
        reg.register_builtin(Arc::new(FrontierSweepTool::new(runner)))?;
    }
    pm.mount(
        Arc::new(HarnessIntrospectionPlugin::new(Arc::clone(&telemetry))) as Arc<dyn HarnessPlugin>,
        &mut reg,
    )?;

    // Prune profile-level disabled tools in non-hosted runs to keep LLM tool schemas lean
    // and avoid paying prefix tokens for unused tools in focused/headless scenarios.
    if !is_hosted {
        for tool_name in &profile.plugins.disabled_tools {
            let trimmed = tool_name.trim();
            if !trimmed.is_empty() {
                reg.unregister(trimmed);
            }
        }
    }

    // Synchronize shared_reg so ToolSearchTool & PolicyGuardedCodeModeTool see the exact final ToolRegistry
    {
        let mut shared_guard = shared_reg
            .write()
            .map_err(|_| anyhow!("shared tool registry lock poisoned"))?;
        *shared_guard = reg.clone();
    }

    if let Some(m03) = deferred_plugin_opt
        && let Ok(handle) = tokio::runtime::Handle::try_current()
    {
        let specs = reg.all_specs();
        let m03_clone = Arc::clone(&m03);
        tokio::task::block_in_place(|| handle.block_on(async move { m03_clone.seed_catalog(specs).await }));
    }

    let baked = baked_frontier_opt.unwrap_or_else(|| {
        let base_prefix = profile.model.static_system_prefix.as_deref().unwrap_or(DEFAULT_STATIC_PREFIX);
        let bake_forced_skills = !is_hosted
            && (m14_enabled
                || !profile
                    .plugins
                    .config
                    .m02_progressive_skills
                    .force_enable
                    .is_empty());
        let m02_ref = bake_forced_skills
            .then_some(progressive_skills_opt.as_deref())
            .flatten();
        bake_frontier_static_skills(base_prefix, m02_ref, workspace_root)
    });

    Ok(AssembledPlugins {
        plugins: pm,
        tool_registry: shared_reg,
        safety_guard: safety_guard_opt,
        runtime_policy: Some(runtime_policy),
        progressive_skills: progressive_skills_opt,
        context_hygiene: context_hygiene_opt,
        output_compressor: output_compressor_opt,
        orchestrator: orchestrator_opt,
        blackboard_plugin: blackboard_plugin_opt,
        frontier_ledger: frontier_ledger_opt,
        fact_cloud: fact_cloud_opt,
        asset_space: asset_space_opt,
        radix_control: radix_control_opt,
        pyrit_redteam: pyrit_redteam_opt,
        pause_tx,
        frontier_worker_static_prefix: baked.static_prefix,
        forced_skill_iron_rules: baked.iron_rules,
        forced_skill_synthesizer_rules: baked.synthesizer_rules,
        forced_skill_reasoning_prohibitions: baked.reasoning_prohibitions,
        static_skill_cmd_guard: baked.cmd_guard,
        telemetry,
        scenario_switch,
        rate_limit_tracker,
        mux_manager,
        clean_critic_wall_deadline,
    })
}

#[cfg(test)]
mod web_research_mount_tests {
    use super::*;
    use qioqio_core::{
        BudgetLimits, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog, LlmRequest,
        SessionId,
    };
    use qioqio_llm::{MockLlmProvider, PrefixStabilityGuard};

    use crate::policy::StdinHitlApprover;
    use crate::wiring::profile::{load_effective_profile, resolve_profiles_dir};

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "qioqio_web_mount_{label}_{}_{}",
                std::process::id(),
                SessionId::new()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn assemble_for_scenario(scenario: &str, ws: &Path) -> AssembledPlugins {
        let profiles_dir = resolve_profiles_dir(None);
        let profile = load_effective_profile(&profiles_dir, None, Some(scenario), &[], None)
            .unwrap_or_else(|e| panic!("load {scenario}: {e}"));
        let log = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let exec_reg = Arc::new(ExecutorRegistry::new());
        let hitl = Arc::new(StdinHitlApprover);
        assemble_plugins_and_tools_with_handles(
            &profile,
            ws,
            session,
            bb,
            None,
            None,
            exec_reg,
            None,
            None,
            Vec::new(),
            None,
            hitl,
            false,
            false,
            None,
            None,
            None,
            None,
        )
        .unwrap_or_else(|e| panic!("assemble {scenario}: {e}"))
    }

    #[test]
    fn cyber_radix_defaults_offline_supports_web_toggle_and_preserves_stable_hash() {
        let tmp = TestTempDir::new("radix");
        let assembled_a = assemble_for_scenario("cyber-radix", tmp.path());
        let assembled_b = assemble_for_scenario("cyber-radix", tmp.path());

        let specs_a = assembled_a.tool_registry.read().unwrap().all_specs();
        let names_a: BTreeSet<String> = specs_a.iter().map(|s| s.name.clone()).collect();
        let expected: BTreeSet<String> = [
            "asset_search",
            "asset_write",
            "audited_rg",
            "bash_pty",
            "edit",
            "fact_get",
            "fact_graph",
            "fact_search",
            "glob",
            "ls",
            "mux_session",
            "python_repl",
            "read",
            "skill_load",
            "spawn_subagent",
            "steer_subagent",
            "wait_subagent",
            "write",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(names_a, expected);
        for forbidden in ["web_search", "web_fetch", "browser_research"] {
            assert!(!names_a.contains(forbidden));
        }
        assert!(
            !assembled_a
                .frontier_worker_static_prefix
                .to_ascii_lowercase()
                .contains("deep-research"),
            "deep-research skill must never leak into cyber-radix prefix"
        );
        assert_eq!(
            assembled_a.frontier_worker_static_prefix,
            assembled_b.frontier_worker_static_prefix
        );

        let guard = PrefixStabilityGuard::from_provider(MockLlmProvider::new("mock"));
        let req_a = LlmRequest {
            model: "test-model".to_owned(),
            static_system_prefix: assembled_a.frontier_worker_static_prefix.clone(),
            messages: Vec::new(),
            tools: specs_a,
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };
        let req_b = LlmRequest {
            static_system_prefix: assembled_b.frontier_worker_static_prefix.clone(),
            tools: assembled_b.tool_registry.read().unwrap().all_specs(),
            ..req_a.clone()
        };
        guard.validate(&req_a).expect("first prefix baseline");
        let hash_a = guard.baseline_hash().expect("hash recorded");
        guard
            .validate(&req_b)
            .expect("second identical assembly must match epoch-0 hash");
        assert_eq!(guard.epoch(), 0);
        assert_eq!(guard.baseline_hash().as_deref(), Some(hash_a.as_str()));
    }

    #[test]
    fn cyber_session_has_zero_frontier_tools_and_keeps_forced_skill_guards() {
        let tmp = TestTempDir::new("cyber_session");
        let assembled = assemble_for_scenario("cyber-session", tmp.path());

        let specs = assembled.tool_registry.read().unwrap().all_specs();
        let names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
        let expected: BTreeSet<String> = [
            "audited_rg",
            "bash_pty",
            "edit",
            "fact_feedback",
            "fact_get",
            "fact_graph",
            "fact_record",
            "fact_revise",
            "fact_search",
            "glob",
            "ls",
            "mux_session",
            "read",
            "skill_load",
            "spawn_subagent",
            "steer_subagent",
            "todo",
            "wait_subagent",
            "web_fetch",
            "web_search",
            "write",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(names, expected);
        for forbidden in [
            "pump_frontier_wave",
            "frontier_upsert",
            "frontier_record_result",
            "frontier_record_evidence",
            "frontier_register_invariant",
            "seed_code_surfaces",
            "browser_research",
        ] {
            assert!(!names.contains(forbidden), "cyber-session must not expose {forbidden}");
        }
        assert!(assembled.frontier_ledger.is_none());
        assert!(
            !assembled.forced_skill_iron_rules.is_empty(),
            "cyber-session must preserve forced-skill iron_rules"
        );
        assert!(
            !assembled.forced_skill_reasoning_prohibitions.is_empty(),
            "cyber-session must preserve on_reasoning_guard prohibitions"
        );
        assert!(
            assembled.static_skill_cmd_guard.is_some(),
            "cyber-session must preserve forbid_cmd_regex guard for subagents"
        );
        assert!(
            !assembled
                .frontier_worker_static_prefix
                .contains("FrontierMatrix"),
            "cyber-session baked prefix must not mention FrontierMatrix"
        );
    }

    #[test]
    fn cyber_commander_loads_cleanly_separates_worker_skills_and_enables_steering() {
        let tmp = TestTempDir::new("cyber_commander");
        let assembled = assemble_for_scenario("cyber-commander", tmp.path());

        let specs = assembled.tool_registry.read().unwrap().all_specs();
        let names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
        for required in [
            "spawn_subagent",
            "wait_subagent",
            "steer_subagent",
            "bash_pty",
            "read",
            "write",
            "edit",
            "glob",
            "ls",
            "todo",
            "web_search",
            "web_fetch",
        ] {
            assert!(
                names.contains(required),
                "cyber-commander must expose {required}"
            );
        }
        for forbidden in [
            "pump_frontier_wave",
            "frontier_upsert",
            "frontier_record_result",
            "seed_code_surfaces",
            "browser_research",
        ] {
            assert!(
                !names.contains(forbidden),
                "cyber-commander must not expose {forbidden}"
            );
        }
        let orch = assembled
            .orchestrator
            .as_ref()
            .expect("cyber-commander must mount m11_multi_agent_orchestrator");
        assert_eq!(orch.runtime_options().max_concurrent_workers, 6);
        assert_eq!(orch.runtime_options().subagent_max_steps, 260);
        assert_eq!(orch.runtime_options().default_hypothesis_timeout_secs, 2400);
        assert_eq!(orch.runtime_options().subagent_max_token_budget_pct, 50);
        assert_eq!(
            orch.runtime_options().subagent_default_strategy,
            qioqio_tools::SubagentStrategy::CompileExec
        );
        assert!(
            orch.config().default_static_prefix.contains("cyber-session"),
            "worker static prefix must bake subagent_force_skills (cyber-session)"
        );
        assert!(
            !orch.config().default_static_prefix.contains("cyber-commander"),
            "worker static prefix must stay isolated from top-level commander skill"
        );
        assert!(
            assembled
                .frontier_worker_static_prefix
                .contains("cyber-commander"),
            "top-level commander prefix must include cyber-commander skill"
        );
    }

    #[test]
    fn build_web_tools_config_allows_guarded_public_under_guard_and_stays_offline_under_strict_untrusted() {
        let profiles_dir = resolve_profiles_dir(None);
        for scenario in ["minimal", "software-dev", "infinity", "commander"] {
            let mut profile =
                load_effective_profile(&profiles_dir, None, Some(scenario), &[], None)
                    .unwrap_or_else(|e| panic!("load {scenario}: {e}"));
            assert!(profile.plugins.config.web_research.enabled);
            let cfg = build_web_tools_config(&profile);
            assert!(
                matches!(cfg.egress_policy, WebEgressPolicy::GuardedPublic { .. }),
                "{scenario} under Guard mode must open GuardedPublic egress, got {:?}",
                cfg.egress_policy
            );

            // --untrusted-repo forces StrictUntrusted -> strictly Offline
            crate::wiring::plugin_configs::apply_sandbox_mode_override(&mut profile, true, false);
            let strict_cfg = build_web_tools_config(&profile);
            assert!(
                matches!(strict_cfg.egress_policy, WebEgressPolicy::Offline),
                "{scenario} under StrictUntrusted must stay Offline, got {:?}",
                strict_cfg.egress_policy
            );
        }

        let audit = load_effective_profile(&profiles_dir, None, Some("code-audit"), &[], None)
            .expect("load code-audit");
        assert!(!audit.plugins.config.web_research.enabled);
        assert!(matches!(
            build_web_tools_config(&audit).egress_policy,
            WebEgressPolicy::Offline
        ));
    }

    #[test]
    fn research_profiles_mount_read_only_concurrency_safe_web_tools() {
        let tmp = TestTempDir::new("research");
        for scenario in ["research-fast", "deep-research"] {
            let assembled = assemble_for_scenario(scenario, tmp.path());
            let reg = assembled.tool_registry.read().unwrap();
            for tool_name in ["web_search", "web_fetch", "browser_research"] {
                let entry = reg
                    .get_registered(tool_name)
                    .unwrap_or_else(|| panic!("{scenario} missing {tool_name}"));
                assert!(entry.spec.read_only, "{tool_name} must be read_only");
                assert!(
                    entry.tool.is_concurrency_safe(),
                    "{tool_name} must be concurrency-safe"
                );
            }
        }
    }

    #[test]
    fn deep_research_unlocks_frontier_sweep_in_hosted_desktop_while_cyber_forbids_it() {
        let tmp = TestTempDir::new("hosted_sweep");
        let profiles_dir = resolve_profiles_dir(None);
        let mock_script = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
            "mock",
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "turns": []
            }))
            .unwrap(),
        ));

        let assemble_with_hosted = |scenario: &str, is_hosted: bool| -> AssembledPlugins {
            let profile = load_effective_profile(&profiles_dir, None, Some(scenario), &[], None)
                .unwrap_or_else(|e| panic!("load {scenario}: {e}"));
            let log = Arc::new(InMemoryEventLog::new());
            let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log,
                BudgetLimits::default(),
                Vec::new(),
            ));
            let bb = Arc::new(InMemoryBlackboardStore::new());
            let exec_reg = Arc::new(ExecutorRegistry::new());
            let hitl = Arc::new(StdinHitlApprover);
            let hosted = is_hosted.then(|| {
                let state = Arc::new(
                    HostedSessionState::open(tmp.path(), scenario, false, BTreeMap::new(), false)
                        .unwrap(),
                );
                let plan = Arc::new(PlanModePlugin::new());
                HostedAssembly {
                    state,
                    plan,
                    catalog: profile.plugins.config.clone(),
                }
            });
            assemble_plugins_and_tools_with_handles(
                &profile,
                tmp.path(),
                session,
                bb,
                None,
                None,
                exec_reg,
                Some(&mock_script),
                None,
                Vec::new(),
                None,
                hitl,
                false,
                false,
                None,
                None,
                hosted,
                None,
            )
            .unwrap_or_else(|e| panic!("assemble {scenario} hosted={is_hosted}: {e}"))
        };

        // 1. Desktop hosted deep-research unlocks frontier_sweep + provenance schema.
        let deep_hosted = assemble_with_hosted("deep-research", true);
        {
            let reg = deep_hosted.tool_registry.read().unwrap();
            let sweep = reg
                .get_registered("frontier_sweep")
                .expect("deep-research MUST mount frontier_sweep even when is_hosted=true");
            let scenario_enum = sweep
                .spec
                .parameters_schema
                .get("properties")
                .and_then(|p| p.get("scenario"))
                .and_then(|s| s.get("enum"))
                .and_then(serde_json::Value::as_array)
                .expect("scenario enum");
            let vals: Vec<&str> = scenario_enum
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            assert_eq!(vals, vec!["cyber", "code-audit", "deep-research"]);
            assert!(
                sweep
                    .spec
                    .parameters_schema
                    .get("properties")
                    .and_then(|p| p.get("max_wall_secs"))
                    .is_some()
            );
            assert!(
                sweep
                    .spec
                    .parameters_schema
                    .get("properties")
                    .and_then(|p| p.get("max_tokens"))
                    .is_some()
            );
            let rec_ev = reg
                .get_registered("frontier_record_evidence")
                .expect("deep-research mounts frontier_record_evidence");
            assert!(
                rec_ev
                    .spec
                    .parameters_schema
                    .get("properties")
                    .and_then(|p| p.get("provenance"))
                    .is_some(),
                "deep-research must expose provenance schema on frontier_record_evidence"
            );
        }

        // 2. Non-hosted cyber NEVER mounts frontier_sweep and NEVER exposes provenance schema.
        let cyber = assemble_with_hosted("cyber", false);
        {
            let reg = cyber.tool_registry.read().unwrap();
            assert!(
                reg.get_registered("frontier_sweep").is_none(),
                "cyber must NEVER mount frontier_sweep"
            );
            let rec_ev = reg
                .get_registered("frontier_record_evidence")
                .expect("cyber mounts frontier_record_evidence");
            assert!(
                rec_ev
                    .spec
                    .parameters_schema
                    .get("properties")
                    .and_then(|p| p.get("provenance"))
                    .is_none(),
                "cyber frontier_record_evidence schema must remain bit-for-bit identical without provenance"
            );
        }
    }

    #[test]
    fn sticky_resume_sets_subagent_logs_dir_only_when_enabled_with_session_dir() {
        let tmp = TestTempDir::new("sticky_logs");
        let profiles_dir = resolve_profiles_dir(None);
        let mut profile = load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], None)
            .expect("load software-dev");
        let mock_script = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
            "mock",
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "turns": []
            }))
            .unwrap(),
        ));

        let assemble_with_profile = |prof: &ProfileConfig, sdir: Option<&Path>| {
            let log = Arc::new(InMemoryEventLog::new());
            let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log,
                BudgetLimits::default(),
                Vec::new(),
            ));
            let bb = Arc::new(InMemoryBlackboardStore::new());
            let exec_reg = Arc::new(ExecutorRegistry::new());
            let hitl = Arc::new(StdinHitlApprover);
            assemble_plugins_and_tools_with_handles(
                prof,
                tmp.path(),
                session,
                bb,
                None,
                None,
                exec_reg,
                Some(&mock_script),
                None,
                Vec::new(),
                None,
                hitl,
                false,
                false,
                None,
                None,
                None,
                sdir,
            )
            .unwrap()
        };

        let disabled = assemble_with_profile(&profile, Some(tmp.path()));
        let rt_disabled = disabled
            .orchestrator
            .as_ref()
            .unwrap()
            .runtime_options()
            .native_runtime
            .clone()
            .unwrap();
        assert!(rt_disabled.subagent_logs_dir.is_none());

        profile
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .sticky_resume_enabled = Some(true);
        let enabled = assemble_with_profile(&profile, Some(tmp.path()));
        let opts_enabled = enabled.orchestrator.as_ref().unwrap().runtime_options();
        assert!(opts_enabled.sticky_resume_enabled);
        assert_eq!(
            opts_enabled
                .native_runtime
                .as_ref()
                .unwrap()
                .subagent_logs_dir
                .as_deref(),
            Some(tmp.path().join("subagents").as_path())
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn m16_asset_space_mounts_and_propagates_to_subagent_base_plugins() {
        let tmp = TestTempDir::new("m16_prop");
        let sess_a = tmp.path().join("chal_a_assets");
        let sess_b = tmp.path().join("chal_b_assets");
        let proj_dir = tmp.path().join("project_assets");
        let glob_dir = tmp.path().join("global_assets");

        let overlay_path = tmp.path().join("asset-overlay.toml");
        std::fs::write(
            &overlay_path,
            format!(
                r#"
[plugins.enabled]
"$append" = ["m16_asset_space"]

[plugins.config.m16_asset_space]
global_dir = "{glob}"
project_dir = "{proj}"
inject_session_hint = true
allow_agent_writes = true
"#,
                glob = glob_dir.to_string_lossy().replace('\\', "\\\\"),
                proj = proj_dir.to_string_lossy().replace('\\', "\\\\"),
            ),
        )
        .unwrap();

        let profiles_dir = resolve_profiles_dir(None);
        let profile = load_effective_profile(
            &profiles_dir,
            None,
            Some("software-dev"),
            &[overlay_path],
            None,
        )
        .expect("load software-dev + m16_asset_space overlay");

        let log = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let exec_reg = Arc::new(ExecutorRegistry::new());
        let hitl = Arc::new(StdinHitlApprover);
        let mock_script = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
            "mock",
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "turns": []
            }))
            .unwrap(),
        ));
        let assembled = assemble_plugins_and_tools_with_handles(
            &profile,
            tmp.path(),
            session,
            bb,
            None,
            None,
            exec_reg,
            Some(&mock_script),
            None,
            Vec::new(),
            None,
            hitl,
            false,
            false,
            None,
            None,
            None,
            Some(tmp.path()),
        )
        .expect("assemble software-dev with m16_asset_space");

        let (write_tool, search_tool) = {
            let reg = assembled.tool_registry.read().unwrap();
            (
                reg.get_registered("asset_write")
                    .expect("asset_write mounted")
                    .tool
                    .clone(),
                reg.get_registered("asset_search")
                    .expect("asset_search mounted")
                    .tool
                    .clone(),
            )
        };
        let rt = assembled
            .orchestrator
            .as_ref()
            .expect("orchestrator mounted")
            .runtime_options()
            .native_runtime
            .clone()
            .expect("native_runtime mounted");
        assert!(
            rt.base_plugins
                .iter()
                .any(|p| p.metadata().id == qioqio_plugins::M16_PLUGIN_ID),
            "m16_asset_space must propagate into NativeSubagentRuntime::base_plugins"
        );

        let mut ctx_a = qioqio_core::ToolContext::new(
            SessionId::new(),
            qioqio_core::AgentId::from_string("sub-a"),
            tmp.path().to_path_buf(),
        );
        ctx_a.env.insert(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess_a.to_string_lossy().into_owned(),
        );
        let mut ctx_b = qioqio_core::ToolContext::new(
            SessionId::new(),
            qioqio_core::AgentId::from_string("sub-b"),
            tmp.path().to_path_buf(),
        );
        ctx_b.env.insert(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess_b.to_string_lossy().into_owned(),
        );

        let out_a = write_tool
            .execute(
                serde_json::json!({
                    "action": "put",
                    "kind": "note",
                    "title": "SubA Isolated Note",
                    "content": "only A"
                }),
                &ctx_a,
            )
            .await
            .unwrap();
        assert!(!out_a.is_error, "{}", out_a.content);

        let out_b = write_tool
            .execute(
                serde_json::json!({
                    "action": "put",
                    "kind": "note",
                    "title": "SubB Isolated Note",
                    "content": "only B"
                }),
                &ctx_b,
            )
            .await
            .unwrap();
        assert!(!out_b.is_error, "{}", out_b.content);

        let hits_a: serde_json::Value = serde_json::from_str(
            &search_tool
                .execute(serde_json::json!({"mode": "query", "scope": "session"}), &ctx_a)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(hits_a["count"], 1);
        assert_eq!(hits_a["results"][0]["title"], "SubA Isolated Note");

        let hits_b: serde_json::Value = serde_json::from_str(
            &search_tool
                .execute(serde_json::json!({"mode": "query", "scope": "session"}), &ctx_b)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(hits_b["count"], 1);
        assert_eq!(hits_b["results"][0]["title"], "SubB Isolated Note");
    }
}
