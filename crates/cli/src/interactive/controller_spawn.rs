use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::{Result, anyhow, bail};
use qioqio_core::{
    AgentId, DefaultSessionState, EventLog, ExecutionContext, ExecutorRegistry,
    HarnessPlugin, JsonlTreeEventLog, LlmProvider, SessionState, ToolDispatcher,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_profiles::{QioqioHome, UserAuxConfig};
use tokio::sync::{mpsc, watch};

use crate::interactive::backend_hook::LiveBackendBinding;
use crate::interactive::controller::{
    ActorMessage, ActorState, ControllerConfig, ControllerEvent, ControllerSpawnOptions,
    InteractiveSessionController, ProxyObserverRx,
};
use crate::interactive::controller_runtime::{build_compact_engine, resolve_redaction_secrets};
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, SessionMetrics, resolve_session_paths,
    restore_session_from_log, validate_event_log_integrity,
};
use crate::interactive::hitl::{ChannelHitlApprover, HitlUiRequest};
use crate::interactive::hosted_state::{
    HostedSessionOptions, HostedSessionState, constrain_hosted_acp_profile,
    hosted_interaction_mode,
};
use crate::interactive::hud::SwarmHudState;
use crate::interactive::mode_switch::{
    InteractionMode, apply_scenario_overlay_preserving_prefix, is_untrusted_env,
    is_untrusted_profile, is_untrusted_user_aux, read_project_default_scenario,
};
use crate::interactive::plan_lease::{PlanModePlugin, TaskScopedLeaseManager};
use crate::interactive::rewind::{
    build_rewind_timeline, ensure_session_dir_git_excluded, init_snapshot_provider,
    load_turn_snapshots,
};
use crate::interactive::settings::{SettingScope, load_user_aux_from_home};
use crate::interactive::stream_session::ObservedSession;
use crate::interactive::turn_exec::{
    build_role_executors_with_guards, hitl_proxy_loop, resolve_effective_default_role,
};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    EventEnrichingSession, RubricNormalizingLlm, SafetyObservingDispatcher,
    ensure_qioqio_git_excluded,
};
use crate::wiring::llm::RoleLlmWithGuard;
use crate::wiring::assembly::HostedAssembly;
use crate::wiring::{
    assemble_plugins_and_tools_with_handles, build_llm_for_role_with_guard,
    build_m06_sandbox_config_with_session, build_sandbox_provider_with_proxy,
    effective_model_for_role, is_offline_env, open_blackboard_store,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_tools::ToolScheduler;

pub(super) async fn spawn_controller_with_options(
    config: ControllerConfig,
    options: ControllerSpawnOptions,
) -> Result<(
    InteractiveSessionController,
    mpsc::UnboundedReceiver<ControllerEvent>,
    mpsc::Receiver<HitlUiRequest>,
)> {
    spawn_controller_with_role_llms(config, options, BTreeMap::new(), None).await
}

pub(super) async fn spawn_hosted_controller(
    config: ControllerConfig,
    options: ControllerSpawnOptions,
    hosted: HostedSessionOptions,
) -> Result<(
    InteractiveSessionController,
    mpsc::UnboundedReceiver<ControllerEvent>,
    mpsc::Receiver<HitlUiRequest>,
)> {
    spawn_controller_with_role_llms(config, options, BTreeMap::new(), Some(hosted)).await
}

async fn spawn_controller_with_role_llms(
    config: ControllerConfig,
    options: ControllerSpawnOptions,
    mut role_llms: BTreeMap<String, RoleLlmWithGuard>,
    mut hosted_options: Option<HostedSessionOptions>,
) -> Result<(
    InteractiveSessionController,
    mpsc::UnboundedReceiver<ControllerEvent>,
    mpsc::Receiver<HitlUiRequest>,
)> {
    let explicit_home = config.qioqio_home.is_some();
    let user_aux = match options.user_aux {
        Some(aux) => aux,
        None => {
            if !cfg!(test) || explicit_home {
                let home = config
                    .qioqio_home
                    .clone()
                    .unwrap_or_else(|| QioqioHome::resolve(None));
                load_user_aux_from_home(&home)
            } else {
                UserAuxConfig::default()
            }
        }
    };
    let backend_hook = options.backend_hook;
    let cli_or_env_untrusted = options.untrusted_repo || is_untrusted_env();
    let explicit_untrusted = cli_or_env_untrusted || is_untrusted_user_aux(&user_aux);
    if !config.workdir.exists() || !config.workdir.is_dir() {
        bail!(
            "chat workdir '{}' does not exist or is not a directory",
            config.workdir.display()
        );
    }
    let workspace_root =
        std::fs::canonicalize(&config.workdir).unwrap_or_else(|_| config.workdir.clone());
    ensure_qioqio_git_excluded(&workspace_root);

    let mut profile = config.profile;
    if !options.explicit_profile
        && (profile.scenario.id == "minimal" || profile.scenario.id == "software-dev")
        && let Some(saved_scenario) = read_project_default_scenario(&workspace_root)
        && saved_scenario != profile.scenario.id
    {
        apply_scenario_overlay_preserving_prefix(&mut profile, &saved_scenario);
    }
    let mut bb_backend = profile.plugins.config.m04_state_blackboard.backend;
    if hosted_options.is_some() && bb_backend == qioqio_profiles::BlackboardBackend::InMemory {
        bb_backend = qioqio_profiles::BlackboardBackend::JsonlGit;
    }
    let session_id = options.session_id.clone().unwrap_or_default();
    let (session_dir, log_path, mut bb_path, is_resumed) = resolve_session_paths(
        &workspace_root,
        &session_id,
        config.session_dir.as_deref(),
        config.resume.as_deref(),
        bb_backend,
    )?;
    ensure_session_dir_git_excluded(&workspace_root, &session_dir);
    let turn_snapshots = if is_resumed {
        load_turn_snapshots(&session_dir)
    } else {
        BTreeMap::new()
    };

    let concrete_log = JsonlTreeEventLog::open_exclusive(
        &log_path,
        qioqio_core::SessionOwnerInfo::current("cli-interactive", Some(session_id.as_str())),
    )?;
    let log_path = concrete_log.path().to_path_buf();
    let hosted_catalog_config = hosted_options.as_ref().map(|_| profile.plugins.config.clone());
    let hosted = if let Some(host_options) = &mut hosted_options {
        use qioqio_profiles::canonical_scenario_alias;
        let fallback = host_options.previous_scenario.as_deref()
            .and_then(canonical_scenario_alias)
            .unwrap_or(&profile.scenario.id);
        let hosted = Arc::new(HostedSessionState::open(
            &session_dir,
            fallback,
            options.explicit_profile,
            std::mem::take(&mut host_options.profiles),
            explicit_untrusted,
        )?);
        hosted.bind_session_id(session_id.clone());
        hosted.bind_acp_context(workspace_root.clone(), host_options.work_mode, &profile);
        let saved = hosted.snapshot()?;
        if saved.scenario != profile.scenario.id {
            let scenario = canonical_scenario_alias(&saved.scenario)
                .ok_or_else(|| anyhow!("unknown saved scenario '{}'", saved.scenario))?;
            hosted.apply_scenario(&mut profile, scenario)?;
        } else {
            hosted.constrain_profile(&mut profile)?;
            if profile.scenario.id == "cyber" {
                profile.sandbox.kind = qioqio_core::SandboxKind::Local;
            }
            let hosted_mode = hosted_interaction_mode(host_options.work_mode, &profile);
            constrain_hosted_acp_profile(&mut profile, &workspace_root, hosted_mode, explicit_untrusted);
        }
        if let Some((handle_role, role_prompt)) = host_options.room_member_role.as_ref() {
            profile.scenario.topology = qioqio_profiles::TopologyKind::Single;
            if !handle_role.trim().is_empty() {
                profile.scenario.default_role = handle_role.clone();
            }
            for key in ["worker", handle_role.as_str()] {
                if key.is_empty() {
                    continue;
                }
                let binding = profile.roles.entry(key.to_owned()).or_default();
                binding.executor = qioqio_core::ExecutorKindTag::Native;
                if let Some(rp) = role_prompt {
                    binding.role_prompt = Some(rp.clone());
                }
            }
        }
        qioqio_tools::explicit_read_grants::set_session_scenario_external_reads(
            &session_id,
            profile.sandbox.allow_external_reads,
        );
        qioqio_tools::explicit_read_grants::grant_session_read_paths(&session_id, saved.read_grants);
        qioqio_tools::explicit_read_grants::grant_session_external_read_paths(
            &session_id,
            saved.external_read_grants,
        );
        if saved.allow_all_external_reads {
            qioqio_tools::explicit_read_grants::grant_session_external_reads_all(&session_id);
        }
        qioqio_tools::explicit_read_grants::grant_session_read_paths(&session_id, [session_dir.join(".spills")]);
        hosted.save_scenario(&profile.scenario.id, saved.locked)?;
        Some(hosted)
    } else {
        None
    };
    let cli_settings = hosted.is_none().then(|| {
        HostedSessionState::open_cli(&session_dir, &profile.scenario.id, options.explicit_profile)
    }).transpose()?;
    let saved_cli = cli_settings.as_ref().map(HostedSessionState::snapshot).transpose()?;
    if let Some(saved) = &saved_cli {
        if saved.scenario != profile.scenario.id {
            apply_scenario_overlay_preserving_prefix(&mut profile, &saved.scenario);
        }
        qioqio_tools::explicit_read_grants::grant_session_read_paths(
            &session_id,
            saved.read_grants.iter().cloned(),
        );
        qioqio_tools::explicit_read_grants::grant_session_external_read_paths(
            &session_id,
            saved.external_read_grants.iter().cloned(),
        );
        if saved.allow_all_external_reads {
            qioqio_tools::explicit_read_grants::grant_session_external_reads_all(&session_id);
        }
    }
    crate::wiring::assembly::grant_profile_path_scopes(&session_id, &profile);
    let shared_blackboard = hosted_options
        .as_mut()
        .and_then(|host_options| host_options.shared_blackboard.take());
    if let Some((path, backend, _)) = &shared_blackboard {
        bb_path = path.clone();
        bb_backend = *backend;
    } else if (is_resumed || hosted.is_some())
        && let Some((path, backend)) =
            crate::wiring::blackboard::existing_session_blackboard(&session_dir, &bb_path)
    {
        bb_path = path;
        bb_backend = backend;
    }
    profile.plugins.config.m04_state_blackboard.backend = bb_backend;
    let (snapshot_provider, has_real_snapshot_provider) =
        init_snapshot_provider(&workspace_root, profile.sandbox.kind);
    let shared_write_lock = Arc::new(StdRwLock::new(concrete_log.write_lock().cloned()));
    let event_log: Arc<dyn EventLog> = Arc::new(concrete_log);
    if is_resumed {
        validate_event_log_integrity(event_log.as_ref(), &log_path).await?;
    }
    let explicit_lang = std::env::var("QIOQIO_LANG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| user_aux.language.clone().filter(|s| !s.trim().is_empty()));
    if let Some(raw_lang) = explicit_lang
        && let Some(locale) = crate::i18n::Locale::parse(&raw_lang)
    {
        let directive = match locale {
            crate::i18n::Locale::ZhCn => {
                "Language preference: respond to the user and phrase any `ask_user` questions and options in Simplified Chinese (简体中文), matching the user's language unless they explicitly request another language."
            }
            crate::i18n::Locale::EnUs => {
                "Language preference: respond to the user and phrase any `ask_user` questions and options in English, matching the user's language unless they explicitly request another language."
            }
        };
        if !profile
            .safety
            .pinned_constraints
            .iter()
            .any(|c| c.starts_with("Language preference:"))
        {
            profile.safety.pinned_constraints.push(directive.to_owned());
        }
    }
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        profile.safety.pinned_constraints.clone(),
    ));
    let mock_script = config
        .mock_script
        .as_ref()
        .map(|p| ScriptedMockLlm::from_file(p))
        .transpose()?;
    let default_role = profile.scenario.default_role.clone();
    let effective_default_role = resolve_effective_default_role(&profile, mock_script.as_ref());
    let default_model = effective_model_for_role(&profile, &effective_default_role)
        .unwrap_or_else(|| profile.model.default_model.clone());

    let (initial_history, initial_transcript, initial_metrics, initial_turn_index) = if is_resumed {
        let r = restore_session_from_log(
            event_log.as_ref(),
            base_session.as_ref(),
            &profile.scenario.id,
            &effective_default_role,
            &default_model,
        )
        .await?;
        (
            r.active_history,
            r.transcript,
            r.metrics,
            usize::from(r.head_event_id.is_some()),
        )
    } else {
        let m = SessionMetrics {
            profile_id: profile.scenario.id.clone(),
            role: effective_default_role.clone(),
            model: default_model.clone(),
            ..SessionMetrics::default()
        };
        (Vec::new(), Vec::new(), m, 0usize)
    };

    let qioqio_home = config
        .qioqio_home
        .unwrap_or_else(|| QioqioHome::resolve(None));
    let (workspace_secrets, explicit_cred_secrets) = resolve_redaction_secrets(
        &profile,
        &workspace_root,
        &qioqio_home,
        !cfg!(test) || explicit_home,
    );

    let (obs_tx, obs_rx) = mpsc::unbounded_channel();
    let enriching_session = Arc::new(
        EventEnrichingSession::new(
            base_session,
            &profile,
            &effective_default_role,
            workspace_secrets.clone(),
        ),
    );
    enriching_session.register_explicit_secrets(explicit_cred_secrets.clone());
    let session_redactor = enriching_session.redactor().clone();
    let observed_session: Arc<dyn SessionState> = Arc::new(ObservedSession::new(
        enriching_session.clone(),
        obs_tx.clone(),
    ));
    let session: Arc<dyn SessionState> = if options.resume_continue && is_resumed {
        Arc::new(crate::wiring::exec_run::SuppressInitialUserInputSession::new(
            observed_session,
        ))
    } else {
        observed_session
    };
    let blackboard = match shared_blackboard {
        Some((_, _, store)) => store,
        None => open_blackboard_store(bb_backend, &bb_path)?,
    };
    let sandbox_active = !matches!(
        crate::wiring::plugin_configs::resolve_sandbox_mode(&profile),
        qioqio_sandbox::SandboxMode::Off
    ) && profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m06_sandbox_isolation");
    let (sandbox_provider, merge_queue, proxy_source) = if sandbox_active {
        build_sandbox_provider_with_proxy(&profile, &workspace_root)
    } else {
        (
            None,
            None,
            crate::wiring::plugin_configs::SandboxProxySource::None,
        )
    };
    let (proxy_reg_tx, proxy_reg_rx): (_, ProxyObserverRx) = mpsc::unbounded_channel();
    let executor_registry = Arc::new(ExecutorRegistry::new());
    let exe_path = std::env::current_exe().ok();

    let (internal_hitl_tx, internal_hitl_rx) = mpsc::channel(16);
    let (ui_hitl_tx, ui_hitl_rx) = mpsc::channel(16);
    let hitl: Arc<dyn HitlApprover> = Arc::new(ChannelHitlApprover::new(internal_hitl_tx));
    let persistent_sandbox = Arc::new(
        PersistentSandboxPlugin::new(
            build_m06_sandbox_config_with_session(
                &profile,
                &workspace_root,
                Some(&session_dir),
                false,
            ),
            sandbox_provider.clone(),
            merge_queue.clone(),
        )
        .with_proxy_observer(proxy_source.clone(), proxy_reg_tx.clone())
        // Interactive chat: denylist hits escalate to the user (guard tier).
        .with_hitl(Arc::clone(&hitl)),
    );
    crate::wiring::grant_session_dir_path_scopes(&session_id, &profile, Some(&session_dir));
    for extra in &options.add_dirs {
        let _ = crate::interactive::add_dir::grant_extra_dir(
            &session_id,
            &workspace_root,
            &persistent_sandbox,
            &extra.display().to_string(),
        );
    }
    let profile_implied_untrusted = is_untrusted_profile(&profile);
    let untrusted_repo = explicit_untrusted || profile_implied_untrusted;
    let shared_untrusted = Arc::new(AtomicBool::new(untrusted_repo));
    let shared_explicit_untrusted = Arc::new(AtomicBool::new(explicit_untrusted));
    let history_plugin = Arc::new(
        InteractiveHistoryPlugin::new(initial_history)
            .with_project_memory(workspace_root.clone(), Arc::clone(&shared_untrusted)),
    );
    let mut extra_guards: Vec<Arc<PrefixStabilityGuard>> = Vec::new();
    let llm_trace =
        crate::policy::LlmTraceSink::for_session_dir(&session_dir, Some(&session_redactor));
    let reviewer_llm = if mock_script.is_some() || !is_offline_env() {
        build_llm_for_role_with_guard(&profile, "reviewer", mock_script.as_ref())
            .ok()
            .map(|(p, g)| {
                if let Some(guard) = g {
                    extra_guards.push(guard);
                }
                let traced = crate::policy::TracingLlmProvider::wrap(
                    p,
                    "reviewer",
                    Arc::clone(&llm_trace),
                );
                Arc::new(RubricNormalizingLlm::new(traced)) as Arc<dyn LlmProvider>
            })
    } else {
        None
    };

    let plan_plugin = Arc::new(PlanModePlugin::new());
    let read_only_only = hosted_options
        .as_ref()
        .is_some_and(|hosted| hosted.read_only_only);
    let interaction_mode = hosted_options.as_ref().map_or_else(
        || saved_cli.as_ref().and_then(|saved| saved.mode.as_deref())
            .and_then(InteractionMode::parse)
            .unwrap_or_else(|| InteractionMode::from_scenario_id(&profile.scenario.id)),
        |hosted| hosted_interaction_mode(hosted.work_mode, &profile),
    );
    let pre_plan_mode = saved_cli.as_ref().and_then(|saved| saved.pre_plan_mode.as_deref())
        .and_then(InteractionMode::parse)
        .unwrap_or_else(|| InteractionMode::from_scenario_id(&profile.scenario.id));
    plan_plugin.set_read_only_only(read_only_only);
    plan_plugin.set_active(interaction_mode == InteractionMode::PlanMode || read_only_only);
    let hosted_assembly = hosted.as_ref().map(|state| HostedAssembly {
        state: Arc::clone(state),
        plan: Arc::clone(&plan_plugin),
        catalog: hosted_catalog_config.clone().expect("prepared Desktop catalog config"),
    });
    let assembled = assemble_plugins_and_tools_with_handles(
        &profile,
        &workspace_root,
        Arc::clone(&session),
        Arc::clone(&blackboard),
        sandbox_provider.clone(),
        merge_queue.clone(),
        Arc::clone(&executor_registry),
        mock_script.as_ref(),
        reviewer_llm.clone(),
        workspace_secrets,
        Some(session_redactor.clone()),
        Arc::clone(&hitl),
        false,
        config.run_stop_without_writes,
        Some(Arc::clone(&persistent_sandbox) as Arc<dyn HarnessPlugin>),
        Some(&llm_trace),
        hosted_assembly.clone(),
        Some(&session_dir),
    )?;
    let plugins = assembled.plugins;
    let tool_registry = assembled.tool_registry;
    let safety_guard = assembled.safety_guard;
    let runtime_policy = assembled.runtime_policy;
    let progressive_skills = assembled.progressive_skills;
    if let Some(m02) = &progressive_skills {
        m02.set_untrusted_repo(untrusted_repo);
        if hosted.is_none() {
            let mut roots: Vec<std::path::PathBuf> =
                crate::wiring::profile::resolve_builtin_skills_dir()
                    .into_iter()
                    .collect();
            if let Some(gen_dir) = crate::wiring::profile::resolve_builtin_skills_dir()
                .and_then(|d| d.parent().map(|p| p.join("skills-general")))
                .filter(|d| d.is_dir())
            {
                roots.push(gen_dir);
            }
            m02.set_builtin_skill_roots(roots);
        }
    }
    if let Some(m10) = &safety_guard {
        m10.set_untrusted_repo(untrusted_repo);
        m10.redactor()
            .register_explicit_secrets(explicit_cred_secrets)
            .await;
        if let Ok(Some(head)) = event_log.head().await
            && let Ok(lineage) = event_log.lineage(&head).await
        {
            let created_paths: Vec<std::path::PathBuf> = lineage
                .into_iter()
                .filter_map(|ev| match ev.payload {
                    qioqio_core::EventPayload::ToolResult { output, .. }
                        if !output.is_error
                            && output
                                .metadata
                                .get("created")
                                .and_then(serde_json::Value::as_bool)
                                == Some(true) =>
                    {
                        output
                            .metadata
                            .get("path")
                            .and_then(serde_json::Value::as_str)
                            .map(std::path::PathBuf::from)
                    }
                    _ => None,
                })
                .collect();
            if !created_paths.is_empty() {
                m10.register_session_created_files(&session_id, created_paths)
                    .await;
            }
        }
    }
    let orchestrator = assembled.orchestrator;
    let output_compressor = assembled.output_compressor;
    let blackboard_plugin = assembled.blackboard_plugin;
    let pyrit_redteam = assembled.pyrit_redteam;
    let context_hygiene = assembled.context_hygiene;
    let telemetry = assembled.telemetry;
    let scenario_switch = assembled.scenario_switch;
    let rate_limit_tracker = assembled.rate_limit_tracker;
    let mux_manager = assembled.mux_manager;
    telemetry.set_plan_mode(plan_plugin.is_active());
    telemetry.set_work_mode(interaction_mode.to_work_mode().as_str());
    telemetry.set_sandbox_mode(match persistent_sandbox.sandbox_status().mode {
        qioqio_sandbox::SandboxMode::Guard => "guard",
        qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
        qioqio_sandbox::SandboxMode::Off => "off",
    });
    let shared_telemetry = Arc::new(StdRwLock::new(Arc::clone(&telemetry)));
    let shared_mux = Arc::new(StdRwLock::new(Arc::clone(&mux_manager)));
    let shared_compaction_supported = Arc::new(AtomicBool::new(false));
    let shared_context_window = Arc::new(StdRwLock::new(profile.model.context_window));
    let (scenario_tx, scenario_rx) = mpsc::unbounded_channel();
    scenario_switch.bind_plan_plugin(Arc::clone(&plan_plugin));
    scenario_switch.bind_event_sender(scenario_tx.clone());
    {
        let sb_for_switch = Arc::clone(&persistent_sandbox);
        scenario_switch.bind_sandbox_mode_sync(Arc::new(move |mode| {
            let _ = sb_for_switch.set_sandbox_mode(mode);
        }));
    }
    scenario_switch.sync_live_plugins(&profile);
    scenario_switch.set_user_locked(match &hosted {
        Some(state) => state.snapshot()?.locked,
        None => saved_cli.as_ref().is_some_and(|saved| saved.locked),
    });
    let hosted_scenario_switch = hosted.as_ref().map(|_| Arc::clone(&scenario_switch));
    let lease_manager = Arc::new(TaskScopedLeaseManager::new());
    {
        let mut reg_guard = tool_registry
            .write()
            .map_err(|_| anyhow!("tool registry lock poisoned"))?;
        plugins.mount(
            Arc::clone(&history_plugin) as Arc<dyn HarnessPlugin>,
            &mut reg_guard,
        )?;
        plugins.mount(
            Arc::clone(&plan_plugin) as Arc<dyn HarnessPlugin>,
            &mut reg_guard,
        )?;
        plugins.mount(
            Arc::clone(&lease_manager) as Arc<dyn HarnessPlugin>,
            &mut reg_guard,
        )?;
        if options.resume_continue && is_resumed {
            plugins.mount(
                Arc::new(crate::wiring::exec_run::ResumeContinuePlugin::new())
                    as Arc<dyn HarnessPlugin>,
                &mut reg_guard,
            )?;
        }
    }

    let engine_config =
        crate::policy::telemetry::effective_engine_config_for_profile(&profile, None);
    let dispatcher: Arc<dyn ToolDispatcher> = Arc::new(SafetyObservingDispatcher::new(
        Arc::new(ToolScheduler::new()),
        Arc::clone(&session),
    ));
    let harness_mcp_bridge = crate::wiring::harness_mcp::HarnessMcpBridge::try_start(
        Arc::clone(&tool_registry),
        Arc::clone(&session),
        workspace_root.clone(),
        Some(session_dir.clone()),
        session_id.clone(),
    )?;
    let (managed_mcp_manager, managed_mcp_tools, mcp_startup_warnings) =
        if mock_script.is_none() || explicit_home {
            let conn = crate::wiring::mcp_loader::connect_managed_mcp_servers(
                &qioqio_home,
                &workspace_root,
                untrusted_repo,
                &tool_registry,
            )
            .await;
            (Some(conn.manager), conn.registered_tools, conn.warnings)
        } else {
            (None, Vec::new(), Vec::new())
        };
    let acp_runtime = crate::wiring::AcpLiveRuntime {
        runtime_policy: runtime_policy.clone(),
        harness_mcp: harness_mcp_bridge.clone(),
        event_observer: None,
    };
    let role_executors = build_role_executors_with_guards(
        &profile,
        &default_role,
        &effective_default_role,
        &workspace_root,
        &session_id,
        &bb_path,
        bb_backend,
        exe_path.as_deref(),
        &engine_config,
        &plugins,
        &tool_registry,
        &dispatcher,
        &executor_registry,
        &hitl,
        &acp_runtime,
        mock_script.as_ref(),
        &mut role_llms,
        Some(&llm_trace),
        Some(&rate_limit_tracker),
    )?;
    if let Some(m18) = &pyrit_redteam
        && let Some((prov, guard)) = role_llms.get(&effective_default_role)
    {
        // Unwrap `PrefixStabilityGuard` so PyRIT's tool-less target/attacker probes do not
        // collide with the session's locked `(static_system_prefix, tools)` baseline.
        let unguarded = guard
            .as_ref()
            .map(|g| {
                crate::policy::TracingLlmProvider::wrap(
                    Arc::clone(g.inner()),
                    "m18-pyrit",
                    Arc::clone(&llm_trace),
                )
            })
            .unwrap_or_else(|| Arc::clone(prov));
        let m18_model = effective_model_for_role(&profile, &effective_default_role)
            .unwrap_or_else(|| profile.model.default_model.clone());
        m18.set_llm_provider(Arc::clone(&unguarded), m18_model.clone());
        if let Some((judge_prov, judge_model)) = crate::wiring::llm::resolve_m18_refusal_judge(
            &profile,
            &unguarded,
            &m18_model,
            mock_script.is_some(),
            Some(Arc::clone(&rate_limit_tracker)),
        ) {
            m18.set_refusal_judge(judge_prov, judge_model);
        }
    }
    if let Some((prov, guard)) = role_llms.get(&effective_default_role) {
        crate::wiring::compact_cmd::attach_m05_semantic_compactor(
            context_hygiene.as_ref(),
            &profile,
            &effective_default_role,
            prov,
            guard.as_ref(),
            Some(&llm_trace),
            mock_script.is_some(),
        );
    }
    shared_compaction_supported.store(
        role_executors
            .get(&effective_default_role)
            .is_some_and(|e| matches!(e.kind(), qioqio_core::ExecutorKind::Native)),
        std::sync::atomic::Ordering::Relaxed,
    );
    let has_initial_prompt = config
        .initial_prompt
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());
    if !role_executors.contains_key(&effective_default_role)
        && (has_initial_prompt || mock_script.is_some())
    {
        let _ =
            build_llm_for_role_with_guard(&profile, &effective_default_role, mock_script.as_ref())?;
        bail!("no executor configured for role '{effective_default_role}'");
    }
    let compact_engine = build_compact_engine(
        &profile,
        &effective_default_role,
        &role_llms,
        &mut extra_guards,
        &plugins,
        &tool_registry,
        &dispatcher,
        mock_script.as_ref(),
        engine_config,
    );

    let mut base_env = BTreeMap::new();
    if let Some(exe) = &exe_path {
        base_env.insert("QIOQIO_HARNESS_BIN".to_owned(), exe.display().to_string());
    }
    base_env.insert(
        "QIOQIO_BLACKBOARD_PATH".to_owned(),
        bb_path.display().to_string(),
    );
    if profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m14_frontier_ledger" || id == "m17_radix_control")
    {
        let raw_sink = session_dir.join("frontier_sink.jsonl");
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
    let base_ctx = ExecutionContext {
        session_id: session_id.clone(),
        agent_id: AgentId::from_string(effective_default_role.clone()),
        workspace_root: workspace_root.clone(),
        work_dir: workspace_root.clone(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&blackboard),
        sandbox: sandbox_provider,
        sandbox_handle: None,
        plugin_manager: Some(plugins),
        tool_registry: Some(Arc::clone(&tool_registry)),
        blackboard_path: Some(bb_path.clone()),
        env: base_env,
        cancel_rx: None,
    };

    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (actor_tx, actor_rx): (_, mpsc::UnboundedReceiver<ActorMessage>) =
        mpsc::unbounded_channel();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (hitl_state_tx, hitl_state_rx) = mpsc::unbounded_channel();
    let metrics_snapshot = Arc::new(StdRwLock::new(initial_metrics.clone()));
    let shared_locale = Arc::new(StdRwLock::new(config.locale));
    let shared_mode = Arc::new(StdRwLock::new(interaction_mode.clone()));
    let shared_guards = Arc::new(StdRwLock::new(Vec::new()));
    let hud = SwarmHudState {
        enabled: user_aux.hud_enabled.unwrap_or(true),
        ..SwarmHudState::default()
    };
    let _ = event_tx.send(ControllerEvent::LocaleChanged(config.locale));
    let _ = event_tx.send(ControllerEvent::ModeChanged {
        mode: interaction_mode.clone(),
        scenario_id: profile.scenario.id.clone(),
        plan_active: plan_plugin.is_active(),
    });
    let _ = event_tx.send(ControllerEvent::MetricsUpdated(initial_metrics.clone()));
    let _ = event_tx.send(ControllerEvent::HudUpdated(hud.clone()));
    let _ = event_tx.send(ControllerEvent::SandboxStatusChanged(
        persistent_sandbox.sandbox_status(),
    ));
    let _ = event_tx.send(ControllerEvent::SettingsSynced {
        profile: Box::new(profile.clone()),
        user_aux: Box::new(user_aux.clone()),
        scope: SettingScope::Session,
        explicit_untrusted,
    });
    if is_resumed
        && let Some(hid) = initial_metrics.head_event_id.as_deref()
        && let Ok(lineage) = event_log
            .lineage(&qioqio_core::EventId::from_string(hid))
            .await
    {
        let _ = event_tx.send(ControllerEvent::RewindTimelineUpdated(
            build_rewind_timeline(&lineage, &turn_snapshots),
        ));
    }
    if !initial_transcript.is_empty() {
        let _ = event_tx.send(ControllerEvent::HistoryReplaced(initial_transcript));
    }

    let mut actor_state = ActorState {
        profile,
        effective_default_role,
        default_model,
        base_ctx,
        enriching_session,
        history_plugin: Arc::clone(&history_plugin),
        plan_plugin: Arc::clone(&plan_plugin),
        lease_manager: Arc::clone(&lease_manager),
        persistent_sandbox: Arc::clone(&persistent_sandbox),
        compact_engine,
        role_executors,
        role_llms,
        extra_guards,
        shared_guards: Arc::clone(&shared_guards),
        merge_queue,
        mock_script,
        metrics: initial_metrics,
        metrics_snapshot: Arc::clone(&metrics_snapshot),
        turn_index: initial_turn_index,
        event_tx,
        shutdown_tx,
        stream_previews: Default::default(),
        obs_tx,
        locale: config.locale,
        shared_locale: Arc::clone(&shared_locale),
        interaction_mode: interaction_mode.clone(),
        pre_plan_mode,
        cli_settings,
        hosted_assembly,
        shared_mode: Arc::clone(&shared_mode),
        explicit_profile: options.explicit_profile,
        mode_manually_selected: false,
        turn05_attempted: is_resumed,
        turn05_snapshot: None,
        qioqio_home: qioqio_home.clone(),
        qioqio_home_explicit: explicit_home,
        workdir: workspace_root.clone(),
        session_dir: session_dir.clone(),
        session_id: session_id.clone(),
        bb_backend,
        bb_path: bb_path.clone(),
        exe_path,
        executor_registry,
        dispatcher,
        hitl,
        reviewer_llm,
        runtime_policy,
        safety_guard,
        progressive_skills,
        orchestrator,
        output_compressor,
        pyrit_redteam,
        context_hygiene,
        telemetry,
        shared_telemetry: Arc::clone(&shared_telemetry),
        shared_mux: Arc::clone(&shared_mux),
        scenario_switch,
        scenario_tx,
        harness_mcp_bridge,
        tool_registry: Arc::clone(&tool_registry),
        managed_mcp_manager,
        managed_mcp_tools,
        proxy_source,
        proxy_reg_tx,
        active_proxy: None,
        active_proxy_rx: None,
        last_m10_block: None,
        last_turn_verified: None,
        last_turn_prompt: None,
        pre_turn_head: None,
        heal: None,
        consecutive_policy_failures: 0,
        policy_streak_target: None,
        secret_redactor: session_redactor,
        llm_trace,
        persist_user_config: !cfg!(test) || explicit_home,
        user_aux,
        active_scope: SettingScope::Session,
        run_stop_without_writes: config.run_stop_without_writes,
        snapshot_provider,
        has_real_snapshot_provider,
        turn_snapshots,
        pending_bang_outputs: Vec::new(),
        allow_resume_continue: options.resume_continue && is_resumed,
        turn_started_at: None,
        hud,
        active_team_roles: Vec::new(),
        backend_hook: Arc::clone(&backend_hook),
        untrusted_repo,
        cli_or_env_untrusted,
        explicit_untrusted,
        profile_implied_untrusted,
        shared_untrusted: Arc::clone(&shared_untrusted),
        shared_explicit_untrusted: Arc::clone(&shared_explicit_untrusted),
        shared_compaction_supported: Arc::clone(&shared_compaction_supported),
        shared_context_window: Arc::clone(&shared_context_window),
        shared_write_lock: Arc::clone(&shared_write_lock),
        rate_limit_tracker,
        acp_needs_session_reset: false,
    };
    actor_state
        .backend_hook
        .bind_live_runtime(LiveBackendBinding {
            orchestrator: actor_state.orchestrator.clone(),
            blackboard_plugin,
            base_ctx: actor_state.base_ctx.clone(),
            detach_tx: None,
        });
    actor_state.sync_shared_guards();
    actor_state.persist_cli_runtime()?;
    actor_state
        .telemetry
        .set_shared_guards(Arc::clone(&actor_state.shared_guards));
    actor_state.refresh_hud_from_blackboard().await;
    actor_state.emit_hud_updated();
    let initial_todos = crate::interactive::todos::TodoList::load(&actor_state.session_dir).progress();
    if initial_todos.is_some() {
        actor_state.emit(ControllerEvent::TodoProgressUpdated(initial_todos));
    }
    for warn in mcp_startup_warnings {
        actor_state.emit(ControllerEvent::SystemNotice(format!("Warning: {warn}")));
    }

    let shared_redactor = actor_state.secret_redactor.clone();
    tokio::spawn(hitl_proxy_loop(
        internal_hitl_rx,
        ui_hitl_tx,
        hitl_state_tx,
    ));
    tokio::spawn(crate::interactive::controller_actor::run_actor(
        actor_state,
        actor_rx,
        obs_rx,
        hitl_state_rx,
        proxy_reg_rx,
        scenario_rx,
    ));

    let handle = InteractiveSessionController {
        actor_tx,
        shutdown_rx,
        session_id,
        session_dir,
        log_path,
        bb_path,
        event_log,
        blackboard,
        session,
        history_plugin,
        plan_plugin,
        lease_manager,
        persistent_sandbox,
        metrics_snapshot,
        shared_locale,
        shared_mode,
        shared_guards,
        shared_telemetry,
        shared_mux,
        backend_hook,
        shared_untrusted,
        shared_explicit_untrusted,
        shared_redactor,
        shared_compaction_supported,
        shared_context_window,
        shared_write_lock,
        hosted_scenario_switch,
        qioqio_home,
        workdir: workspace_root,
    };
    if let Some(prompt) = config.initial_prompt
        && !prompt.trim().is_empty()
    {
        handle.submit_input(prompt).await?;
    }
    Ok((handle, event_rx, ui_hitl_rx))
}

#[cfg(test)]
#[path = "tests_native_streaming.rs"]
mod streaming_tests;
