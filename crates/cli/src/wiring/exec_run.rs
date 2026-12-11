use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_adapters::{NativeExecutor, NativeExecutorConfig};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, DefaultSessionState, EngineConfig,
    EventLog, ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask,
    JsonlTreeEventLog, LlmProvider, SessionId, SessionOwnerInfo, SessionState, SteeringMessage,
    TaskId, TokenUsage,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{ProfileConfig, TopologyKind};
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
use super::acp_exec::{build_acp_executor, build_generic_cli_executor};
use super::assembly::assemble_plugins_and_tools_with_handles;
use super::blackboard::{open_blackboard_store, resolve_blackboard_path};
use super::debate::run_coordinated_group_debate;
use super::external_exec::execute_external_with_guards;
use super::llm::build_llm_for_role;
use super::orchestration::run_hybrid_orchestration;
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
    if crate::interactive::mode_switch::is_untrusted_env() || profile.sandbox.read_only_rootfs {
        metadata.insert("untrusted_repo".to_owned(), json!(true));
    }
    if let Some(stage) = stage_override {
        metadata.insert("stage".to_owned(), json!(stage));
    }
    if skip_stop_critic {
        metadata.insert("skip_stop_critic".to_owned(), json!(true));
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
    exec_run_inner(args, None, None, true).await
}

pub async fn exec_run_with_resume(
    args: RunArgs,
    resume_log: Option<PathBuf>,
) -> Result<AgentRunOutcome> {
    // Conversational `chat --print` matches interactive `chat`: run M07 stop verification
    // only on turns that actually modified files, never on pure Q&A turns.
    exec_run_inner(args, resume_log, None, false).await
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
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        args.sandbox.is_some(),
        args.mock_script.is_some() || is_offline_env(),
    )?;
    // Sandbox mode: CLI overrides win (`--no-sandbox` → off, `--untrusted-repo` → strict),
    // otherwise the profile's `sandbox.mode` (denylist-only default `guard`) applies. Headless
    // `run` stays deterministic: HITL escalation is disabled (no approver attached).
    crate::wiring::plugin_configs::apply_sandbox_mode_override(
        &mut profile,
        args.untrusted_repo,
        args.no_sandbox,
    );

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
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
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
    let llm_trace = LlmTraceSink::for_session_dir(&session_dir, Some(enriching_session.redactor()));
    let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;
    let session = if let Some(sender) = stream_json {
        let (session, output) = StreamJson::observe(
            session,
            workspace_secrets.clone(),
            &explicit_cred_secrets,
            profile.scenario.id.clone(),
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

    let bb_backend = profile.plugins.config.m04_state_blackboard.backend;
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
    let restored_history = if let Some(rlog_path) = resume_log.as_ref().filter(|p| p.is_file()) {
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
                if let Ok(llm) = build_llm_for_role(&profile, &role_name, mock_script.as_ref()) {
                    let llm = TracingLlmProvider::wrap(llm, role_name.clone(), Arc::clone(&llm_trace));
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
                build_acp_executor(
                    &role_name,
                    &binding,
                    &profile,
                    &workspace_root,
                    session_id.clone(),
                    Arc::clone(&hitl),
                    exe_path.as_deref(),
                    bb_backend,
                    &bb_path,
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
    if profile.plugins.config.m04_state_blackboard.enable_frontier_matrix {
        let raw_sink = session_dir.join("frontier_sink.jsonl");
        let sink_path = if raw_sink.is_relative() {
            std::env::current_dir()?.join(raw_sink)
        } else {
            raw_sink
        };
        base_env.insert(
            qioqio_plugins::m04_state_blackboard::FRONTIER_SINK_ENV_VAR.to_owned(),
            sink_path.display().to_string(),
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
    let stamp_untrusted = |task: &mut AgentTask| {
        if untrusted_override {
            task.metadata.insert("untrusted_repo".to_owned(), json!(true));
        }
    };

    let outcome = match profile.scenario.topology {
        TopologyKind::Single => {
            let exec = ensure_role_executor(&effective_default_role)?;
            enriching_session.set_current_role(&effective_default_role);
            progress.emit_stage(
                &effective_default_role,
                &exec.kind(),
                effective_model_for_role(&profile, &effective_default_role).as_deref(),
            );
            let role_id = AgentId::from_string(effective_default_role.clone());
            base_ctx.agent_id = role_id.clone();
            let prompt_for_exec = if is_external_executor(exec.as_ref()) && !restored_history.is_empty() {
                crate::interactive::history::format_external_history_prompt(
                    &restored_history,
                    &args.prompt,
                )
            } else {
                args.prompt.clone()
            };
            let mut task =
                make_agent_task(&profile, &effective_default_role, prompt_for_exec, None, false);
            stamp_untrusted(&mut task);
            if is_external_executor(exec.as_ref()) {
                execute_external_with_guards(
                    &profile,
                    exec.as_ref(),
                    task,
                    &base_ctx,
                    merge_queue.as_ref(),
                    true,
                )
                .await?
            } else {
                exec.execute(task, &base_ctx).await?
            }
        }

        TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm => {
            if has_external_role {
                let ext_prompt = if restored_history.is_empty() {
                    args.prompt.clone()
                } else {
                    crate::interactive::history::format_external_history_prompt(
                        &restored_history,
                        &args.prompt,
                    )
                };
                run_hybrid_orchestration(
                    &profile,
                    &ext_prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    merge_queue.as_ref(),
                    mock_script.as_ref(),
                    Some(&llm_trace),
                )
                .await?
            } else if mock_script.as_ref().is_some_and(|s| {
                s.initial_has_role("planner") && s.initial_has_role("worker")
            }) {
                // Pure-native multi-stage (e.g. planner -> worker for Reasoning Sandwich)
                let mut total_usage = TokenUsage::default();
                let mut total_steps = 0usize;

                let planner = ensure_role_executor("planner")?;
                enriching_session.set_current_role("planner");
                progress.emit_stage(
                    "planner",
                    &planner.kind(),
                    effective_model_for_role(&profile, "planner").as_deref(),
                );
                let mut p_ctx = base_ctx.clone();
                p_ctx.agent_id = AgentId::from_string("planner");
                let mut p_task =
                    make_agent_task(&profile, "planner", args.prompt.clone(), Some("plan"), true);
                p_task
                    .metadata
                    .insert("skip_stop_verify".to_owned(), json!(true));
                stamp_untrusted(&mut p_task);
                let p_out = planner.execute(p_task, &p_ctx).await?;
                total_usage.accumulate(&p_out.usage);
                total_steps = total_steps.saturating_add(p_out.steps);
                if !p_out.verified {
                    progress.emit_finish(p_out.verified, &p_out.termination);
                    return Ok(p_out);
                }

                let worker = ensure_role_executor("worker")?;
                enriching_session.set_current_role("worker");
                progress.emit_stage(
                    "worker",
                    &worker.kind(),
                    effective_model_for_role(&profile, "worker").as_deref(),
                );
                let mut w_ctx = base_ctx.clone();
                w_ctx.agent_id = AgentId::from_string("worker");
                let w_prompt = if p_out.final_output.is_empty() {
                    args.prompt.clone()
                } else {
                    format!("{}\n\nPlan:\n{}", args.prompt, p_out.final_output)
                };
                let mut w_task = make_agent_task(&profile, "worker", w_prompt, Some("execute"), false);
                stamp_untrusted(&mut w_task);
                let mut w_out = worker.execute(w_task, &w_ctx).await?;
                total_usage.accumulate(&w_out.usage);
                w_out.steps = total_steps.saturating_add(w_out.steps);
                w_out.usage = total_usage;
                w_out
            } else {
                let exec = ensure_role_executor(&effective_default_role)?;
                enriching_session.set_current_role(&effective_default_role);
                progress.emit_stage(
                    &effective_default_role,
                    &exec.kind(),
                    effective_model_for_role(&profile, &effective_default_role).as_deref(),
                );
                base_ctx.agent_id = AgentId::from_string(effective_default_role.clone());
                let mut task =
                    make_agent_task(&profile, &effective_default_role, args.prompt.clone(), None, false);
                stamp_untrusted(&mut task);
                exec.execute(task, &base_ctx).await?
            }
        }

        TopologyKind::GroupDebate => {
            let has_debate_roles = mock_script.as_ref().is_some_and(|s| {
                s.initial_has_role("planner") && s.initial_has_role("worker")
            });
            if has_external_role {
                run_hybrid_orchestration(
                    &profile,
                    &args.prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    merge_queue.as_ref(),
                    mock_script.as_ref(),
                    Some(&llm_trace),
                )
                .await?
            } else if has_debate_roles || (mock_script.is_none() && role_executors.len() >= 2) {
                run_coordinated_group_debate(
                    &profile,
                    &args.prompt,
                    &role_executors,
                    &ensure_role_executor,
                    &enriching_session,
                    &progress,
                    &base_ctx,
                    mock_script.as_ref(),
                    Some(&llm_trace),
                )
                .await?
            } else {
                let exec = ensure_role_executor(&effective_default_role)?;
                enriching_session.set_current_role(&effective_default_role);
                progress.emit_stage(
                    &effective_default_role,
                    &exec.kind(),
                    effective_model_for_role(&profile, &effective_default_role).as_deref(),
                );
                base_ctx.agent_id = AgentId::from_string(effective_default_role.clone());
                let mut task =
                    make_agent_task(&profile, &effective_default_role, args.prompt.clone(), None, false);
                stamp_untrusted(&mut task);
                exec.execute(task, &base_ctx).await?
            }
        }
    };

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
