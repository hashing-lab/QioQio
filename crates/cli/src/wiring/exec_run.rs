use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_adapters::{NativeExecutor, NativeExecutorConfig};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, DefaultSessionState, EngineConfig,
    EventLog, ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask,
    JsonlTreeEventLog, LlmProvider, SessionId, SessionOwnerInfo, SessionState, SteeringMessage,
    TaskId,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{DriverKind, ProfileConfig};
use qioqio_tools::ToolScheduler;
use serde_json::json;
use tokio::sync::oneshot;

use crate::commands::{RunArgs, WorkModeArg};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    AutoApproveHitlApprover, EventEnrichingSession, LlmTraceSink, RubricNormalizingLlm,
    SafetyObservingDispatcher, StdinHitlApprover, TracingLlmProvider,
    collect_workspace_env_secrets, ensure_qioqio_git_excluded,
};
use crate::progress::ProgressReporter;
use super::DEFAULT_STATIC_PREFIX;
use super::acp_exec::{
    AcpLiveRuntime, build_acp_executor_with_runtime, build_generic_cli_executor,
};
use super::assembly::assemble_plugins_and_tools_with_handles;
use super::blackboard::{open_blackboard_store, resolve_blackboard_path};
use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};
use super::driver_session::{SessionDriver, SessionDriverInput};
use super::llm::build_llm_for_role;
use super::plugin_configs::build_sandbox_provider;
use super::profile::{
    apply_env_profile_defaults, build_cli_overrides, is_offline_env,
    load_effective_profile_5layer, resolve_profiles_dir,
};
use super::stream_json::StreamJson;

pub(crate) fn make_agent_task(
    profile: &ProfileConfig,
    role: &str,
    prompt: String,
    stage_override: Option<&str>,
    skip_stop_critic: bool,
) -> AgentTask {
    let role_binding = profile.roles.get(role);
    let model = role_binding
        .and_then(|r| r.model.clone())
        .unwrap_or_else(|| profile.model.default_model.clone());
    let static_system_prefix = profile
        .model
        .static_system_prefix
        .clone()
        .unwrap_or_else(|| DEFAULT_STATIC_PREFIX.to_owned());

    // Native roles receive role_prompt dynamically via RuntimePolicyPlugin::before_model
    // so static_system_prefix / KV-cache prefix_hash remain untouched.
    // External adapters (Acp / GenericCli) bypass before_model, so prepend role_prompt
    // to their task prompt here.
    let prompt = if role_binding.is_some_and(|r| r.executor != ExecutorKindTag::Native)
        && let Some(rp) = crate::policy::effective_role_prompt(profile, role)
    {
        format!("[Role Instructions ({role})]\n{rp}\n\n{prompt}")
    } else {
        prompt
    };

    let mut metadata = BTreeMap::new();
    metadata.insert("role".to_owned(), json!(role));
    metadata.insert("scenario_id".to_owned(), json!(profile.scenario.id));
    let role_explicit_model = role_binding
        .and_then(|r| r.model.as_deref())
        .map(str::trim)
        .is_some_and(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"));
    if role_explicit_model {
        metadata.insert("explicit_model".to_owned(), json!(true));
    }
    if role_binding.is_some_and(|r| r.executor == ExecutorKindTag::Acp)
        && let Some(eff) = role_binding.and_then(|r| r.reasoning_effort)
    {
        let eff_str = match eff {
            qioqio_core::ReasoningEffort::Zero => "none",
            qioqio_core::ReasoningEffort::Minimal | qioqio_core::ReasoningEffort::Low => "low",
            qioqio_core::ReasoningEffort::Medium => "medium",
            qioqio_core::ReasoningEffort::High => "high",
            qioqio_core::ReasoningEffort::Max => "max",
        };
        metadata.insert("reasoning_effort".to_owned(), json!(eff_str));
    }
    if crate::interactive::mode_switch::is_untrusted_env() || profile.sandbox.read_only_rootfs {
        metadata.insert("untrusted_repo".to_owned(), json!(true));
    }
    if let Some(stage) = stage_override {
        metadata.insert("stage".to_owned(), json!(stage));
    }
    if skip_stop_critic {
        metadata.insert("skip_stop_critic".to_owned(), json!(true));
    }
    let m17_active = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m17_radix_control");
    if m17_active
        && !cfg!(test)
        && let Ok(raw) = std::env::var("QIOQIO_RADIX_TARGET_GOALS")
        && let Ok(parsed) = raw.trim().parse::<u64>()
        && parsed > 0
    {
        metadata.insert("target_flags".to_owned(), json!(parsed));
    } else if m17_active
        && let Some(m17) = &profile.plugins.config.m17_radix_control
        && m17.target_goals > 0
    {
        metadata.insert("target_flags".to_owned(), json!(m17.target_goals));
    }

    AgentTask {
        task_id: TaskId::new(),
        prompt,
        role: role.to_owned(),
        static_system_prefix,
        model,
        budget: profile.safety.budget.to_budget_limits(),
        metadata,
    }
}

pub(crate) fn engine_config_for_profile(profile: &ProfileConfig) -> EngineConfig {
    let m05 = &profile.plugins.config.m05_context_hygiene;
    EngineConfig {
        compaction_message_threshold: m05.compaction_message_threshold,
        compaction_token_threshold: profile.model.compaction_token_threshold,
        compaction_keep_recent: m05.compaction_keep_recent,
        compaction_target_tokens: m05.compaction_target_tokens,
    }
}

pub async fn exec_run(args: RunArgs) -> Result<AgentRunOutcome> {
    let resume_log = args.resume.clone();
    exec_run_inner(args, resume_log, None, true).await
}

pub async fn exec_run_with_resume(
    args: RunArgs,
    resume_log: Option<PathBuf>,
) -> Result<AgentRunOutcome> {
    // Conversational `chat --print` matches interactive `chat`: run M07 stop verification
    // only on turns that actually modified files, never on pure Q&A turns.
    let effective_resume = resume_log.or_else(|| args.resume.clone());
    exec_run_inner(args, effective_resume, None, false).await
}

pub(super) async fn exec_run_inner(
    args: RunArgs,
    resume_log: Option<PathBuf>,
    stream_json: Option<oneshot::Sender<StreamJson>>,
    run_stop_without_writes: bool,
) -> Result<AgentRunOutcome> {
    if args.prompt.trim().is_empty() {
        bail!("--prompt must not be empty");
    }
    if !args.workdir.exists() {
        bail!("--workdir '{}' does not exist", args.workdir.display());
    }

    let progress_enabled = args.effective_progress();
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = build_cli_overrides(&args)?;
    let (loaded, has_overlays) = load_effective_profile_5layer(
        &profiles_dir,
        &args.workdir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &args.profile_overlays,
        Some(&overrides),
    )?;
    let mut profile = loaded.profile;
    let explicit_ctx_window = args.context_window.is_some()
        || args
            .set_overrides
            .iter()
            .any(|s| s.trim_start().starts_with("model.context_window="));
    let explicit_trigger_pct = args.compaction_trigger_pct.is_some()
        || args.set_overrides.iter().any(|s| {
            s.trim_start()
                .starts_with("plugins.config.m05_context_hygiene.compaction_trigger_pct=")
        });
    let explicit_tok_threshold = args.compaction_token_threshold.is_some()
        || args
            .set_overrides
            .iter()
            .any(|s| s.trim_start().starts_with("model.compaction_token_threshold="));
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        args.sandbox.is_some(),
        args.mock_script.is_some() || is_offline_env(),
    )?;
    super::profile::apply_env_context_overrides(
        &mut profile,
        explicit_ctx_window,
        explicit_trigger_pct,
        explicit_tok_threshold,
    )?;
    // Sandbox mode: CLI overrides win (`--no-sandbox` → off, `--untrusted-repo` → strict),
    // otherwise the profile's `sandbox.mode` (denylist-only default `guard`) applies. Headless
    // `run` stays deterministic: HITL escalation is disabled (no approver attached).
    crate::wiring::plugin_configs::apply_sandbox_mode_override(
        &mut profile,
        args.untrusted_repo,
        args.no_sandbox,
    );
    if let Some(m) = args.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for binding in profile.roles.values_mut() {
            if binding.executor == ExecutorKindTag::Acp && binding.model.is_none() {
                binding.model = Some(m.to_owned());
            }
        }
    }

    let env_adaptive = std::env::var("QIOQIO_ADAPTIVE_PLUGINS")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        .unwrap_or(false);
    if profile.plugins.adaptive_routing || env_adaptive {
        let plan = qioqio_profiles::plan_adaptive_plugins(&args.prompt, &profile.plugins);
        tracing::info!(
            tier = ?plan.tier,
            active_count = plan.active_plugins.len(),
            deferred = ?plan.deferred_plugins,
            rationale = %plan.rationale,
            "M6 adaptive plugin routing applied"
        );
        profile.plugins.enabled = plan.active_plugins;
    }

    let workspace_root = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
    ensure_qioqio_git_excluded(&workspace_root);

    let session_id = SessionId::new();
    super::assembly::grant_profile_path_scopes(&session_id, &profile);
    struct SessionPathGrantCleanup(SessionId);
    impl Drop for SessionPathGrantCleanup {
        fn drop(&mut self) {
            qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
            qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
        }
    }
    let _path_grant_cleanup = SessionPathGrantCleanup(session_id.clone());
    let session_dir_raw = args.session_dir.clone().unwrap_or_else(|| {
        workspace_root
            .join(".qioqio")
            .join("sessions")
            .join(session_id.as_str())
    });
    std::fs::create_dir_all(&session_dir_raw)?;
    let session_dir = std::fs::canonicalize(&session_dir_raw).unwrap_or(session_dir_raw);

    let raw_log_path = session_dir.join("events.jsonl");
    let concrete_log = JsonlTreeEventLog::open_exclusive(
        &raw_log_path,
        SessionOwnerInfo::current("cli-run", Some(session_id.as_str())),
    )?;
    let log_path = concrete_log.path().to_path_buf();
    let event_log: Arc<dyn EventLog> = Arc::new(concrete_log);
    let resolved_resume_log: Option<PathBuf> = resume_log.as_ref().and_then(|p| {
        if p.is_dir() {
            let candidate = p.join("events.jsonl");
            candidate.is_file().then_some(candidate)
        } else {
            p.is_file().then(|| p.clone())
        }
    });
    // When resuming a prior session lineage, `restore_session_from_log` replays past step
    // counts and token totals for accurate cumulative accounting. Add those prior totals onto
    // the configured per-invocation limits so `--max-steps` / `--max-tokens` grant fresh
    // headroom for the resumed run instead of immediately tripping BudgetExceeded.
    if let Some(rlog_path) = resolved_resume_log.as_ref() {
        let canonical_rlog = qioqio_core::canonical_event_log_path(rlog_path, false)?;
        let prior_lineage = if canonical_rlog == log_path {
            match event_log.head().await? {
                Some(hid) => event_log.lineage(&hid).await?,
                None => Vec::new(),
            }
        } else {
            let ext_log = JsonlTreeEventLog::open_read_only(&canonical_rlog)?;
            match ext_log.head().await? {
                Some(hid) => ext_log.lineage(&hid).await?,
                None => Vec::new(),
            }
        };
        let (prior_steps, prior_tokens) =
            prior_lineage
                .iter()
                .fold((0usize, 0u64), |(steps, tokens), env| {
                    if let qioqio_core::EventPayload::ModelResponse { usage, .. } = &env.payload {
                        (steps.saturating_add(1), tokens.saturating_add(usage.total()))
                    } else {
                        (steps, tokens)
                    }
                });
        if profile.safety.budget.max_steps > 0 {
            profile.safety.budget.max_steps =
                profile.safety.budget.max_steps.saturating_add(prior_steps);
        }
        if profile.safety.budget.max_tokens > 0 {
            profile.safety.budget.max_tokens =
                profile.safety.budget.max_tokens.saturating_add(prior_tokens);
        }
    }
    let session_budget = profile.safety.budget.to_budget_limits();
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        session_budget,
        profile.safety.pinned_constraints.clone(),
    ));

    let default_role = profile.scenario.default_role.clone();
    let redact_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m10_safety_guard")
        && profile
            .plugins
            .config
            .m10_safety_guard
            .redact_secrets_in_output;
    let workspace_secrets = if redact_enabled || stream_json.is_some() {
        collect_workspace_env_secrets(&workspace_root)
    } else {
        Vec::new()
    };
    let explicit_cred_secrets = if (redact_enabled || stream_json.is_some()) && !cfg!(test) {
        let home = qioqio_profiles::QioqioHome::resolve(None);
        let scan_env = crate::auth::scanner::ScannerEnv::from_env();
        let mut secrets = crate::auth::store::collect_active_secret_literals(Some(&home), &scan_env);
        for s in super::llm_chain::collect_env_llm_chain_secrets() {
            if !secrets.contains(&s) {
                secrets.push(s);
            }
        }
        secrets
    } else {
        Vec::new()
    };
    let progress = Arc::new(ProgressReporter::new_stderr(
        progress_enabled,
        profile.safety.budget.max_steps,
    ));
    let enriching_session = Arc::new(
        EventEnrichingSession::new(
            Arc::clone(&base_session),
            &profile,
            &default_role,
            workspace_secrets.clone(),
        )
        .with_progress(Arc::clone(&progress)),
    );
    if redact_enabled {
        enriching_session.register_explicit_secrets(explicit_cred_secrets.clone());
    }
    let liveness = Arc::new(qioqio_plugins::LivenessTracker::new());
    let llm_trace = LlmTraceSink::for_session_dir_with_liveness(
        &session_dir,
        Some(enriching_session.redactor()),
        Arc::clone(&liveness),
    );
    let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;
    let session = if let Some(sender) = stream_json {
        let (session, output) = StreamJson::observe(
            session,
            workspace_secrets.clone(),
            &explicit_cred_secrets,
            profile.scenario.id.clone(),
            Arc::clone(&liveness),
        );
        let _ = sender.send(output);
        session
    } else {
        session
    };

    for steer in &args.steering {
        session
            .push_steering(SteeringMessage::new(steer.clone(), "cli"))
            .await?;
    }
    for fu in &args.follow_ups {
        session
            .enqueue_followup(FollowUpTask::new(fu.clone()))
            .await?;
    }

    let mock_script: Option<Arc<ScriptedMockLlm>> = match &args.mock_script {
        Some(path) => Some(ScriptedMockLlm::from_file(path)?),
        None => None,
    };

    let m14_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m14_frontier_ledger");
    let m17_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m17_radix_control");
    let bb_backend = if m14_enabled {
        profile.plugins.config.m14_frontier_ledger.backend
    } else {
        profile.plugins.config.m04_state_blackboard.backend
    };
    let env_bb_path = std::env::var_os("QIOQIO_BLACKBOARD_PATH").map(PathBuf::from);
    let raw_bb_path = resolve_blackboard_path(env_bb_path, &session_dir, bb_backend);
    let bb_path = if raw_bb_path.is_relative() {
        std::env::current_dir()?.join(raw_bb_path)
    } else {
        raw_bb_path
    };
    let blackboard = open_blackboard_store(bb_backend, &bb_path)?;

    let sandbox_active = !matches!(
        super::plugin_configs::resolve_sandbox_mode(&profile),
        qioqio_sandbox::SandboxMode::Off
    ) && profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m06_sandbox_isolation");
    let (sandbox_provider, merge_queue) = if sandbox_active {
        build_sandbox_provider(&profile, &workspace_root)
    } else {
        (None, None)
    };
    let executor_registry = Arc::new(ExecutorRegistry::new());
    struct ExecutorRegistryCleanup(Arc<ExecutorRegistry>);
    impl Drop for ExecutorRegistryCleanup {
        fn drop(&mut self) {
            for exec in self.0.list() {
                let _ = self.0.unregister(exec.id());
            }
        }
    }
    let _exec_registry_cleanup = ExecutorRegistryCleanup(Arc::clone(&executor_registry));
    let exe_path = std::env::current_exe().ok();

    let reviewer_llm: Option<Arc<dyn LlmProvider>> = if mock_script.is_some() || !is_offline_env() {
        build_llm_for_role(&profile, "reviewer", mock_script.as_ref())
            .ok()
            .map(|p| {
                let traced = TracingLlmProvider::wrap(p, "reviewer", Arc::clone(&llm_trace));
                Arc::new(RubricNormalizingLlm::new(traced)) as Arc<dyn LlmProvider>
            })
    } else {
        None
    };

    let hitl: Arc<dyn HitlApprover> = match args.work_mode {
        WorkModeArg::Auto => Arc::new(AutoApproveHitlApprover),
        WorkModeArg::Act | WorkModeArg::Plan => Arc::new(StdinHitlApprover),
    };

    let assembled = assemble_plugins_and_tools_with_handles(
        &profile,
        &workspace_root,
        Arc::clone(&session),
        Arc::clone(&blackboard),
        sandbox_provider.clone(),
        merge_queue.clone(),
        Arc::clone(&executor_registry),
        mock_script.as_ref(),
        reviewer_llm,
        workspace_secrets,
        Some(enriching_session.redactor().clone()),
        Arc::clone(&hitl),
        true,
        run_stop_without_writes,
        None,
        Some(&llm_trace),
        None,
        Some(&session_dir),
    )?;
    if redact_enabled && let Some(m10) = &assembled.safety_guard {
        m10.redactor()
            .register_explicit_secrets(explicit_cred_secrets)
            .await;
    }
    let plugins = assembled.plugins;
    let tool_registry = assembled.tool_registry;
    let mcp_manager = super::mcp_loader::connect_mcp_servers_for_run(
        &workspace_root,
        &args.mcp_configs,
        assembled.progressive_skills.as_deref(),
        args.untrusted_repo || crate::interactive::mode_switch::is_untrusted_env(),
        &tool_registry,
    )
    .await?;
    // Break `ToolRegistry -> HarnessStatusTool/FrontierSweepTool -> ToolRegistry + EventLog`
    // reference cycles on exit so `SessionWriteLock` is released immediately for in-process callers.
    struct ToolRegistryCleanup(Arc<std::sync::RwLock<qioqio_core::ToolRegistry>>);
    impl Drop for ToolRegistryCleanup {
        fn drop(&mut self) {
            if let Ok(mut reg) = self.0.write() {
                *reg = qioqio_core::ToolRegistry::new();
            }
        }
    }
    let _tool_registry_cleanup = ToolRegistryCleanup(Arc::clone(&tool_registry));
    let assembled_orchestrator = assembled.orchestrator;
    let assembled_frontier_ledger = assembled.frontier_ledger;
    let frontier_worker_static_prefix = assembled.frontier_worker_static_prefix;
    let forced_skill_iron_rules = assembled.forced_skill_iron_rules;
    let forced_skill_synthesizer_rules = assembled.forced_skill_synthesizer_rules;
    let forced_skill_reasoning_prohibitions = assembled.forced_skill_reasoning_prohibitions;
    let mut frontier_seed_plugins: Vec<Arc<dyn qioqio_core::HarnessPlugin>> = Vec::new();
    if let Some(m02) = &assembled.progressive_skills {
        frontier_seed_plugins.push(Arc::clone(m02) as Arc<dyn qioqio_core::HarnessPlugin>);
    }
    if let Some(skill_guard) = &assembled.static_skill_cmd_guard {
        frontier_seed_plugins.push(Arc::clone(skill_guard));
    }
    if let Some(m10) = &assembled.safety_guard {
        frontier_seed_plugins.push(Arc::clone(m10) as Arc<dyn qioqio_core::HarnessPlugin>);
    }
    if let Some(m05) = &assembled.context_hygiene {
        frontier_seed_plugins.push(Arc::clone(m05) as Arc<dyn qioqio_core::HarnessPlugin>);
    }
    if let Some(m13) = &assembled.output_compressor {
        frontier_seed_plugins.push(Arc::new(m13.clone_without_slot_clock()) as Arc<dyn qioqio_core::HarnessPlugin>);
    }
    if args.work_mode == WorkModeArg::Plan {
        let plan_plugin = Arc::new(crate::interactive::plan_lease::PlanModePlugin::new());
        plan_plugin.set_active(true);
        let mut reg_guard = tool_registry
            .write()
            .map_err(|_| anyhow::anyhow!("tool registry lock poisoned"))?;
        plugins.mount(
            plan_plugin as Arc<dyn qioqio_core::HarnessPlugin>,
            &mut reg_guard,
        )?;
    }
    let restored_history = if let Some(rlog_path) = resolved_resume_log.as_ref() {
        let canonical_rlog = qioqio_core::canonical_event_log_path(rlog_path, false)?;
        let restored = if canonical_rlog == log_path {
            crate::interactive::history::restore_session_from_log(
                event_log.as_ref(),
                session.as_ref(),
                &profile.scenario.id,
                &default_role,
                &profile.model.default_model,
            )
            .await?
        } else {
            let ext_log = JsonlTreeEventLog::open_read_only(&canonical_rlog)?;
            crate::interactive::history::restore_session_from_log(
                &ext_log,
                session.as_ref(),
                &profile.scenario.id,
                &default_role,
                &profile.model.default_model,
            )
            .await?
        };
        if !restored.active_history.is_empty() {
            let hist = Arc::new(crate::interactive::history::InteractiveHistoryPlugin::new(
                restored.active_history.clone(),
            ));
            let mut reg_guard = tool_registry
                .write()
                .map_err(|_| anyhow::anyhow!("tool registry lock poisoned"))?;
            plugins.mount(
                hist as Arc<dyn qioqio_core::HarnessPlugin>,
                &mut reg_guard,
            )?;
        }
        restored.active_history
    } else {
        Vec::new()
    };

    let engine_config =
        crate::policy::telemetry::effective_engine_config_for_profile(&profile, None);

    let dispatcher: Arc<dyn qioqio_core::ToolDispatcher> = Arc::new(
        SafetyObservingDispatcher::new(Arc::new(ToolScheduler::new()), Arc::clone(&session)),
    );

    // Register active role executors (planner, worker, reviewer, and default_role if distinct)
    let mut active_roles: BTreeSet<String> = ["planner", "worker", "reviewer"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    active_roles.insert(default_role.clone());

    let session_guard_cfg = (mock_script.is_none() && profile.scenario.driver != DriverKind::Frontier)
        .then(|| {
            super::model_override::effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
                &profile,
                &forced_skill_reasoning_prohibitions,
            )
        });

    let has_acp_role = active_roles.iter().any(|role_name| {
        profile
            .roles
            .get(role_name)
            .is_some_and(|b| b.executor == ExecutorKindTag::Acp)
    });
    let harness_mcp_bridge = if has_acp_role {
        super::harness_mcp::HarnessMcpBridge::try_start(
            Arc::clone(&tool_registry),
            Arc::clone(&session),
            workspace_root.clone(),
            Some(session_dir.clone()),
            session_id.clone(),
        )?
    } else {
        None
    };
    let acp_runtime = AcpLiveRuntime {
        runtime_policy: assembled.runtime_policy.clone(),
        harness_mcp: harness_mcp_bridge,
    };

    let mut role_executors: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
    for role_name in active_roles {
        let binding = profile
            .roles
            .get(&role_name)
            .cloned()
            .unwrap_or_default();
        let exec: Arc<dyn AgentExecutor> = match binding.executor {
            ExecutorKindTag::Native => {
                // Only build native LLM if needed later, or fail-closed if no mock_script & offline when executed
                if let Ok((raw_llm, guard)) = super::llm::build_llm_for_role_with_guard_and_tracker(
                    &profile,
                    &role_name,
                    mock_script.as_ref(),
                    None,
                ) {
                    let effective_llm: Arc<dyn LlmProvider> =
                        if let Some(guard_cfg) = session_guard_cfg.as_ref() {
                            let sup_fallback = guard
                                .as_ref()
                                .map(|g| Arc::clone(g.inner()))
                                .unwrap_or_else(|| Arc::clone(&raw_llm));
                            match super::llm_chain::build_supervisor_llm_provider(
                                &profile,
                                sup_fallback,
                                false,
                                None,
                            ) {
                                Ok(sup_provider) => {
                                    let sup_llm = TracingLlmProvider::wrap(
                                        sup_provider,
                                        "reasoning-supervisor",
                                        Arc::clone(&llm_trace),
                                    );
                                    Arc::new(
                                        qioqio_llm::ReasoningPhaseGuardProvider::new(
                                            raw_llm,
                                            guard_cfg.clone(),
                                        )
                                        .with_supervisor_provider(sup_llm),
                                    )
                                }
                                Err(_) => Arc::new(qioqio_llm::ReasoningPhaseGuardProvider::new(
                                    raw_llm,
                                    guard_cfg.clone(),
                                )),
                            }
                        } else {
                            raw_llm
                        };
                    let llm = TracingLlmProvider::wrap(
                        effective_llm,
                        role_name.clone(),
                        Arc::clone(&llm_trace),
                    );
                    let cfg = NativeExecutorConfig::new(format!("native-{role_name}"))
                        .with_supported_roles(vec![role_name.clone()])
                        .with_engine_config(engine_config.clone());
                    Arc::new(NativeExecutor::with_dispatcher(
                        cfg,
                        llm,
                        Arc::clone(&plugins),
                        Arc::clone(&tool_registry),
                        Some(Arc::clone(&dispatcher)),
                    ))
                } else {
                    continue;
                }
            }
            ExecutorKindTag::Acp => {
                build_acp_executor_with_runtime(
                    &role_name,
                    &binding,
                    &profile,
                    &workspace_root,
                    session_id.clone(),
                    Arc::clone(&hitl),
                    exe_path.as_deref(),
                    bb_backend,
                    &bb_path,
                    acp_runtime.clone(),
                )?
            }
            ExecutorKindTag::GenericCli => {
                build_generic_cli_executor(&role_name, &binding, exe_path.as_deref())?
            }
        };
        let _ = executor_registry.register(Arc::clone(&exec));
        role_executors.insert(role_name, exec);
    }

    let mut base_env = BTreeMap::new();
    if let Some(exe) = &exe_path {
        base_env.insert("QIOQIO_HARNESS_BIN".to_owned(), exe.display().to_string());
    }
    base_env.insert(
        "QIOQIO_BLACKBOARD_PATH".to_owned(),
        bb_path.display().to_string(),
    );
    if m14_enabled || m17_enabled {
        let raw_sink = if !m14_enabled {
            std::env::var_os(qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    profile
                        .plugins
                        .config
                        .m17_radix_control
                        .as_ref()
                        .and_then(|c| c.sink_path.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                })
                .unwrap_or_else(|| {
                    session_dir.join(qioqio_plugins::state_bridge::consts::FRONTIER_SINK_FILENAME)
                })
        } else {
            session_dir.join(qioqio_plugins::state_bridge::consts::FRONTIER_SINK_FILENAME)
        };
        let sink_path = if raw_sink.is_relative() {
            std::env::current_dir()?.join(raw_sink)
        } else {
            raw_sink
        };
        base_env.insert(
            qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR.to_owned(),
            sink_path.display().to_string(),
        );
    }
    if m14_enabled {
        let env_artifacts =
            std::env::var(qioqio_plugins::m14_frontier_ledger::ARTIFACTS_DIR_ENV_VAR).ok();
        let raw_artifacts =
            qioqio_plugins::m14_frontier_ledger::resolve_persistent_artifacts_dir(
                env_artifacts.as_deref(),
                Some(&bb_path),
                &session_dir,
            );
        let artifacts_path = if raw_artifacts.is_relative() {
            std::env::current_dir()?.join(raw_artifacts)
        } else {
            raw_artifacts
        };
        let _ = std::fs::create_dir_all(&artifacts_path);
        base_env.insert(
            qioqio_plugins::m14_frontier_ledger::ARTIFACTS_DIR_ENV_VAR.to_owned(),
            artifacts_path.display().to_string(),
        );
        if let Ok(raw_shared) = std::env::var("QIOQIO_SHARED_WORKSPACE")
            && !raw_shared.trim().is_empty()
        {
            base_env.insert(
                "QIOQIO_SHARED_WORKSPACE".to_owned(),
                raw_shared.trim().to_owned(),
            );
        }
    }
    if m17_enabled {
        let raw_state = std::env::var_os("QIOQIO_RADIX_STATE_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                profile
                    .plugins
                    .config
                    .m17_radix_control
                    .as_ref()
                    .and_then(|c| c.state_path.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| session_dir.join("radix_state.json"));
        let state_path = if raw_state.is_relative() {
            std::env::current_dir()?.join(raw_state)
        } else {
            raw_state
        };
        base_env.insert(
            "QIOQIO_RADIX_STATE_PATH".to_owned(),
            state_path.display().to_string(),
        );
    }

    let mut base_ctx = ExecutionContext {
        session_id: session_id.clone(),
        agent_id: AgentId::from_string(default_role.clone()),
        workspace_root: workspace_root.clone(),
        work_dir: workspace_root.clone(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&blackboard),
        sandbox: sandbox_provider,
        sandbox_handle: None,
        plugin_manager: Some(Arc::clone(&plugins)),
        tool_registry: Some(Arc::clone(&tool_registry)),
        blackboard_path: Some(bb_path.clone()),
        env: base_env,
        cancel_rx: None,
    };

    let has_external_role = ["planner", "worker", "reviewer"]
        .into_iter()
        .chain(std::iter::once(default_role.as_str()))
        .any(|r| {
            profile
                .roles
                .get(r)
                .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        });

    let effective_default_role = if mock_script.is_some()
        && profile
            .roles
            .get(&default_role)
            .is_none_or(|b| b.executor == ExecutorKindTag::Native)
        && let Some(script) = &mock_script
        && !script.initial_has_role(&default_role)
        && script.initial_has_role("worker")
    {
        "worker".to_owned()
    } else {
        default_role.clone()
    };

    // Fail closed if the primary role requires a native LLM and offline/missing API key without --mock-script
    let ensure_role_executor = |role: &str| -> Result<Arc<dyn AgentExecutor>> {
        if let Some(exec) = role_executors.get(role) {
            return Ok(Arc::clone(exec));
        }
        // Try building native provider to surface exact offline / missing-API-key diagnostic
        let _ = build_llm_for_role(&profile, role, mock_script.as_ref())?;
        bail!("no executor configured for role '{role}'")
    };

    let untrusted_override = args.untrusted_repo || crate::interactive::mode_switch::is_untrusted_env();

    let outcome = if profile.scenario.driver == DriverKind::Frontier
        && m14_enabled
        && !has_external_role
        && let Some(orch) = assembled_orchestrator.as_ref()
    {
        let synth_role = if profile.roles.contains_key("planner") {
            "planner"
        } else {
            effective_default_role.as_str()
        };
        let shared_rl_tracker = orch.rate_limit_tracker();
        let synth_guard_cfg =
            super::model_override::effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
                &profile,
                &forced_skill_reasoning_prohibitions,
            );
        let (raw_synth_llm, synth_guard, synth_trace_label) = if mock_script.is_none()
            && let Some(synth_chain) = super::llm_chain::resolve_synth_env_llm_chain()
        {
            let (pool, guard) = super::llm_chain::build_env_llm_pool(
                &profile,
                &synth_chain,
                Some(Arc::clone(&shared_rl_tracker)),
            )?;
            (pool, guard, "frontier-synth-env".to_owned())
        } else {
            let (llm, guard) = super::llm::build_llm_for_role_with_guard_and_tracker(
                &profile,
                synth_role,
                mock_script.as_ref(),
                Some(Arc::clone(&shared_rl_tracker)),
            )?;
            (llm, guard, format!("frontier-synth-{synth_role}"))
        };
        let synth_sup_fallback = synth_guard
            .as_ref()
            .map(|g| Arc::clone(g.inner()))
            .unwrap_or_else(|| Arc::clone(&raw_synth_llm));
        let synth_sup_llm = TracingLlmProvider::wrap(
            super::llm_chain::build_supervisor_llm_provider(
                &profile,
                synth_sup_fallback,
                mock_script.is_some(),
                Some(Arc::clone(&shared_rl_tracker)),
            )?,
            "reasoning-supervisor",
            Arc::clone(&llm_trace),
        );
        let guarded_synth_llm: Arc<dyn qioqio_core::LlmProvider> = Arc::new(
            qioqio_llm::ReasoningPhaseGuardProvider::new(raw_synth_llm, synth_guard_cfg.clone())
                .with_supervisor_provider(Arc::clone(&synth_sup_llm)),
        );
        let synth_llm = TracingLlmProvider::wrap(
            guarded_synth_llm,
            synth_trace_label,
            Arc::clone(&llm_trace),
        );
        let deep_replan_llm = if mock_script.is_none()
            && let Some(deep_chain) = super::llm_chain::resolve_deep_replan_env_llm_chain()
        {
            let (pool, deep_guard) = super::llm_chain::build_env_llm_pool(
                &profile,
                &deep_chain,
                Some(Arc::clone(&shared_rl_tracker)),
            )?;
            let deep_sup_fallback = deep_guard
                .as_ref()
                .map(|g| Arc::clone(g.inner()))
                .unwrap_or_else(|| Arc::clone(&pool));
            let deep_sup_llm = TracingLlmProvider::wrap(
                super::llm_chain::build_supervisor_llm_provider(
                    &profile,
                    deep_sup_fallback,
                    false,
                    Some(Arc::clone(&shared_rl_tracker)),
                )?,
                "reasoning-supervisor",
                Arc::clone(&llm_trace),
            );
            let guarded: Arc<dyn qioqio_core::LlmProvider> = Arc::new(
                qioqio_llm::ReasoningPhaseGuardProvider::new(pool, synth_guard_cfg.clone())
                    .with_supervisor_provider(deep_sup_llm),
            );
            Some(TracingLlmProvider::wrap(
                guarded,
                "frontier-synth-deep-replan",
                Arc::clone(&llm_trace),
            ))
        } else {
            None
        };
        let mut council_consultants = Vec::new();
        if mock_script.is_none() {
            let primary_url = super::llm_chain::resolve_env_llm_chain()
                .map(|c| c.primary().url.trim_end_matches('/').to_ascii_lowercase());
            for member in super::llm_chain::resolve_council_env_llm_chains() {
                let same_host = primary_url.as_deref()
                    == Some(
                        member
                            .chain
                            .primary()
                            .url
                            .trim_end_matches('/')
                            .to_ascii_lowercase()
                            .as_str(),
                    );
                let (pool, member_guard) = super::llm_chain::build_env_llm_pool(
                    &profile,
                    &member.chain,
                    same_host.then(|| Arc::clone(&shared_rl_tracker)),
                )?;
                let member_sup_fallback = member_guard
                    .as_ref()
                    .map(|g| Arc::clone(g.inner()))
                    .unwrap_or_else(|| Arc::clone(&pool));
                let member_sup_llm = TracingLlmProvider::wrap(
                    super::llm_chain::build_supervisor_llm_provider(
                        &profile,
                        member_sup_fallback,
                        false,
                        same_host.then(|| Arc::clone(&shared_rl_tracker)),
                    )?,
                    "reasoning-supervisor",
                    Arc::clone(&llm_trace),
                );
                let guarded: Arc<dyn qioqio_core::LlmProvider> = Arc::new(
                    qioqio_llm::ReasoningPhaseGuardProvider::new(pool, synth_guard_cfg.clone())
                        .with_supervisor_provider(member_sup_llm),
                );
                let traced = TracingLlmProvider::wrap(
                    guarded,
                    format!("frontier-{}", member.label),
                    Arc::clone(&llm_trace),
                );
                council_consultants.push(super::driver_frontier_council::CouncilConsultant {
                    label: member.label,
                    model: member.chain.primary().model.clone(),
                    llm: traced,
                });
            }
        }
        for rule in &forced_skill_iron_rules {
            let _ = base_ctx.session.pin_constraint(rule.clone()).await;
        }
        let mut driver_cfg = FrontierDriverConfig::from_profile(&profile);
        let planning_prefix = if forced_skill_synthesizer_rules.is_empty() {
            driver_cfg.static_system_prefix.clone()
        } else {
            let rules_block = forced_skill_synthesizer_rules
                .iter()
                .map(|r| format!("- {r}"))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{}\n\n<skill_synthesizer_rules>\n{rules_block}\n</skill_synthesizer_rules>",
                driver_cfg.static_system_prefix
            )
        };
        driver_cfg.static_system_prefix = frontier_worker_static_prefix;
        driver_cfg.synthesizer_system_prefix = Some(planning_prefix);
        let mut driver = FrontierDriver::new(
            driver_cfg,
            orch.build_frontier_pump()
                .with_liveness_tracker(Arc::clone(&liveness)),
            synth_llm,
            Arc::clone(&tool_registry),
            assembled_frontier_ledger,
        )
        .with_seed_plugins(frontier_seed_plugins)
        .with_progress(Arc::clone(&progress))
        .with_rate_limit_tracker(shared_rl_tracker);
        if let Some(deep_llm) = deep_replan_llm {
            driver = driver.with_deep_replan_llm(deep_llm);
        }
        if !council_consultants.is_empty() {
            driver = driver.with_council_consultants(council_consultants);
        }
        let wrapup_epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        #[cfg(unix)]
        let sigusr1_guard = {
            let epoch = Arc::clone(&wrapup_epoch);
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1()) {
                Ok(mut sig) => Some(tokio::spawn(async move {
                    while sig.recv().await.is_some() {
                        let next = epoch
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                            .saturating_add(1);
                        tracing::info!(
                            wrapup_epoch = next,
                            "received SIGUSR1: signaling active frontier slots for graceful wrap-up"
                        );
                    }
                })),
                Err(err) => {
                    tracing::warn!(%err, "failed to install SIGUSR1 graceful wrap-up listener");
                    None
                }
            }
        };
        driver = driver.with_external_wrapup_epoch(wrapup_epoch);
        if let Some(m02) = &assembled.progressive_skills {
            m02.refresh_index(&base_ctx.workspace_root, &base_ctx.work_dir)
                .await;
        }
        let run_res = driver.run(&args.prompt, &base_ctx).await;
        #[cfg(unix)]
        if let Some(handle) = sigusr1_guard {
            handle.abort();
            let _ = handle.await;
        }
        let _ = mcp_manager.shutdown_all().await;
        run_res?
    } else {
        for rule in &forced_skill_iron_rules {
            let _ = base_ctx.session.pin_constraint(rule.clone()).await;
        }
        if let Some(m02) = &assembled.progressive_skills {
            m02.refresh_index(&base_ctx.workspace_root, &base_ctx.work_dir)
                .await;
            if !restored_history.is_empty() {
                m02.on_session_resume(&base_ctx.session_id);
            }
        }
        #[cfg(unix)]
        let sigusr1_guard = {
            let sig_session = Arc::downgrade(&base_ctx.session);
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1()) {
                Ok(mut sig) => Some(tokio::spawn(async move {
                    while sig.recv().await.is_some() {
                        let Some(active_session) = sig_session.upgrade() else {
                            break;
                        };
                        tracing::info!(
                            "received SIGUSR1: injecting graceful wrap-up steering into session driver"
                        );
                        let _ = active_session
                            .push_steering(SteeringMessage::new(
                                "GRACEFUL WRAP-UP SIGNAL (SIGUSR1): Stop starting broad new probes. Immediately persist verified findings, artifacts, and open hypotheses, verify any ready deliverables, and output your concise structured final summary now.",
                                "sigusr1",
                            ))
                            .await;
                    }
                })),
                Err(err) => {
                    tracing::warn!(%err, "failed to install SIGUSR1 graceful wrap-up listener");
                    None
                }
            }
        };
        let run_res = SessionDriver::run(SessionDriverInput {
            profile: &profile,
            prompt: &args.prompt,
            effective_default_role: &effective_default_role,
            has_external_role,
            untrusted_override,
            restored_history: &restored_history,
            role_executors: &role_executors,
            ensure_role_executor,
            enriching_session: &enriching_session,
            progress: &progress,
            base_ctx: &mut base_ctx,
            merge_queue: merge_queue.as_ref(),
            mock_script: mock_script.as_ref(),
            llm_trace: &llm_trace,
        })
        .await;
        #[cfg(unix)]
        if let Some(handle) = sigusr1_guard {
            handle.abort();
            let _ = handle.await;
        }
        let _ = mcp_manager.shutdown_all().await;
        run_res?
    };

    let _ = mcp_manager.shutdown_all().await;
    progress.emit_finish_with_usage(outcome.verified, &outcome.termination, &outcome.usage);
    Ok(outcome)
}

pub(crate) fn effective_model_for_role(profile: &ProfileConfig, role: &str) -> Option<String> {
    profile
        .roles
        .get(role)
        .and_then(|b| b.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| Some(profile.model.default_model.clone()))
}

pub(crate) fn is_external_executor(exec: &dyn AgentExecutor) -> bool {
    matches!(
        exec.kind(),
        ExecutorKind::Acp { .. } | ExecutorKind::GenericCli { .. }
    )
}
