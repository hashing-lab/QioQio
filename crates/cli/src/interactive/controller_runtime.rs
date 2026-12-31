use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Result, anyhow};
use qioqio_core::{
    AgentId, CoreError, CoreResult, EngineConfig, EventPayload, ExecutorKind, HarnessEngine,
    HarnessPlugin, LlmProvider, LlmRequest, LlmResponse, PluginContext, PluginManager,
    ToolDispatcher, ToolRegistry, estimate_input_tokens,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_profiles::ProfileConfig;

use crate::interactive::controller::{ActorState, ControllerEvent};
pub(super) use crate::interactive::controller_actor::cancel_and_drain;
use crate::interactive::history::PersistentSandboxPlugin;
use crate::interactive::turn_exec::{apply_profile_updates, build_role_executors_with_guards};
use crate::mock_script::ScriptedMockLlm;
use crate::wiring::llm::RoleLlmWithGuard;
use crate::wiring::{
    assemble_plugins_and_tools_with_handles, build_llm_for_role_with_guard,
    build_m06_sandbox_config_with_session, build_sandbox_provider_with_proxy,
    grant_session_dir_path_scopes, open_blackboard_store, resolve_blackboard_path,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn build_compact_engine(
    profile: &ProfileConfig,
    role: &str,
    role_llms: &BTreeMap<String, RoleLlmWithGuard>,
    extra_guards: &mut Vec<Arc<PrefixStabilityGuard>>,
    plugins: &Arc<PluginManager>,
    tool_registry: &Arc<RwLock<ToolRegistry>>,
    dispatcher: &Arc<dyn ToolDispatcher>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    engine_config: EngineConfig,
) -> Arc<HarnessEngine> {
    let compact_llm = role_llms
        .get(role)
        .map(|(p, _)| Arc::clone(p))
        .or_else(|| {
            build_llm_for_role_with_guard(profile, role, mock_script)
                .ok()
                .map(|(p, g)| {
                    if let Some(guard) = g {
                        extra_guards.push(guard);
                    }
                    p
                })
        })
        .unwrap_or_else(|| Arc::new(CompactPlaceholderLlm));
    Arc::new(
        HarnessEngine::new(
            compact_llm,
            Arc::clone(plugins),
            Arc::clone(tool_registry),
            Arc::clone(dispatcher),
        )
        .with_config(engine_config),
    )
}

pub(super) fn resolve_redaction_secrets(
    profile: &ProfileConfig,
    workspace_root: &Path,
    qioqio_home: &Path,
    load_active_creds: bool,
) -> (Vec<String>, Vec<String>) {
    let enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m10_safety_guard")
        && profile
            .plugins
            .config
            .m10_safety_guard
            .redact_secrets_in_output;
    if !enabled {
        return (Vec::new(), Vec::new());
    }
    let mut env_secrets = crate::policy::collect_workspace_env_secrets(workspace_root);
    for s in crate::wiring::llm_chain::collect_env_llm_chain_secrets() {
        if !env_secrets.contains(&s) {
            env_secrets.push(s);
        }
    }
    let explicit_creds = if load_active_creds {
        let scan_env = crate::auth::scanner::ScannerEnv::from_env();
        crate::auth::store::collect_active_secret_literals(Some(qioqio_home), &scan_env)
    } else {
        Vec::new()
    };
    (env_secrets, explicit_creds)
}

pub(super) struct CompactPlaceholderLlm;

#[async_trait::async_trait]
impl LlmProvider for CompactPlaceholderLlm {
    fn provider_id(&self) -> &str {
        "compact-placeholder"
    }
    async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
        Err(CoreError::InvalidState(
            "compact placeholder LLM cannot execute model turns".to_owned(),
        ))
    }
}

impl ActorState {
    pub(super) async fn maybe_compact_before_turn(&mut self, prompt: &str) {
        if !self.profile.plugins.effective_enabled().iter().any(|id| id == "m05_context_hygiene") {
            return;
        }
        let history = self.history_plugin.history_handle();
        let max_keep = {
            let messages = history.read().await;
            let Some(first_conversation) = messages.iter().position(|message| {
                message.role != qioqio_core::Role::System
            }) else {
                return;
            };
            messages.len().saturating_sub(first_conversation + 1)
        };
        // The core's in-turn estimate runs before interactive history is inserted.
        // The session owner can measure that history before it starts the turn.
        let context = self.telemetry.collect(None).await.context;
        let prompt_tokens = crate::policy::telemetry::estimate_text_tokens(prompt);
        if context.used_tokens.saturating_add(prompt_tokens) < context.autocompact_trigger_tokens {
            return;
        }
        let keep = self.profile.plugins.config.m05_context_hygiene.compaction_keep_recent
            .min(max_keep);
        if let Err(err) = self.run_compact_structured(None, Some(keep), None).await {
            self.emit(ControllerEvent::ErrorNotice(format!("Automatic compaction failed: {err}")));
        }
    }

    pub(super) fn reset_prefix_guards(&self) {
        for (_, guard_opt) in self.role_llms.values() {
            if let Some(g) = guard_opt {
                g.reset();
            }
        }
        for g in &self.extra_guards {
            g.reset();
        }
    }

    pub(super) fn sync_shared_guards(&self) {
        if let Ok(mut list) = self.shared_guards.write() {
            list.clear();
            for (_, guard_opt) in self.role_llms.values() {
                if let Some(g) = guard_opt {
                    list.push(Arc::clone(g));
                }
            }
            for g in &self.extra_guards {
                list.push(Arc::clone(g));
            }
        }
    }

    pub(super) fn emit_settings_synced(&self) {
        self.emit(ControllerEvent::SettingsSynced {
            profile: Box::new(self.profile.clone()),
            user_aux: Box::new(self.user_aux.clone()),
            scope: self.active_scope,
            explicit_untrusted: self.explicit_untrusted,
        });
    }

    pub(super) fn clear_native_role_executors(&mut self) {
        self.reset_prefix_guards();
        let roles = &self.profile.roles;
        self.role_executors.retain(|role, _| {
            roles
                .get(role)
                .is_some_and(|b| b.executor != qioqio_core::ExecutorKindTag::Native)
        });
        self.role_llms.retain(|role, _| {
            roles
                .get(role)
                .is_some_and(|b| b.executor != qioqio_core::ExecutorKindTag::Native)
        });
        self.sync_shared_guards();
    }

    pub(super) fn apply_runtime_updates(
        &mut self,
        chosen_provider: Option<String>,
        chosen_model: Option<String>,
        chosen_scenario: Option<String>,
    ) {
        apply_profile_updates(
            &mut self.profile,
            &mut self.default_model,
            &mut self.metrics,
            chosen_provider,
            chosen_model,
            chosen_scenario,
        );
        if let Some(m18) = &self.pyrit_redteam
            && let Some((prov, guard)) = self.role_llms.get(&self.effective_default_role)
        {
            let unguarded = guard
                .as_ref()
                .map(|g| {
                    crate::policy::TracingLlmProvider::wrap(
                        Arc::clone(g.inner()),
                        "m18-pyrit",
                        Arc::clone(&self.llm_trace),
                    )
                })
                .unwrap_or_else(|| Arc::clone(prov));
            let m18_model = crate::wiring::effective_model_for_role(
                &self.profile,
                &self.effective_default_role,
            )
            .unwrap_or_else(|| self.profile.model.default_model.clone());
            m18.set_llm_provider(Arc::clone(&unguarded), m18_model.clone());
            if let Some((judge_prov, judge_model)) = crate::wiring::llm::resolve_m18_refusal_judge(
                &self.profile,
                &unguarded,
                &m18_model,
                self.mock_script.is_some(),
                Some(Arc::clone(&self.rate_limit_tracker)),
            ) {
                m18.set_refusal_judge(judge_prov, judge_model);
            }
        }
        if let Some((prov, guard)) = self.role_llms.get(&self.effective_default_role) {
            crate::wiring::compact_cmd::attach_m05_semantic_compactor(
                self.context_hygiene.as_ref(),
                &self.profile,
                &self.effective_default_role,
                prov,
                guard.as_ref(),
                Some(&self.llm_trace),
                self.mock_script.is_some(),
            );
        }

        self.sync_untrusted_repo();
        if let Some(rp) = &self.runtime_policy {
            rp.sync_profile(self.profile.clone());
        }
        self.enriching_session.sync_from_profile(&self.profile);
        self.sync_metrics_snapshot();
        self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
        self.emit_settings_synced();
    }

    pub(super) async fn run_compact(&mut self, target_override: Option<usize>) -> Result<String> {
        let out = self
            .run_compact_structured(target_override, None, None)
            .await?;
        if !out.compacted {
            return Ok(out
                .reason
                .unwrap_or_else(|| "Nothing to compact.".to_owned()));
        }
        let pinned_count = self.base_ctx.session.pinned_constraints().await.len();
        let target_note = target_override
            .map(|target| format!("target_tokens={target}, "))
            .unwrap_or_default();
        Ok(format!(
            "Compacted history from {} to {} message(s) ({target_note}preserved {pinned_count} pinned constraint(s)).",
            out.before_messages, out.after_messages
        ))
    }

    pub(super) async fn run_compact_structured(
        &mut self,
        target_override: Option<usize>,
        keep_recent_override: Option<usize>,
        request_id: Option<String>,
    ) -> Result<qioqio_daemon::DaemonCompactOutcome> {
        let history_handle = self.history_plugin.history_handle();
        let mut msgs = history_handle.read().await.clone();
        let before_messages = msgs.len();
        let before_estimated_tokens = if msgs.is_empty() {
            0
        } else {
            estimate_input_tokens("", &msgs, std::iter::empty())
        };
        if msgs.is_empty() {
            return Ok(qioqio_daemon::DaemonCompactOutcome {
                compacted: false,
                checkpoint_event_id: None,
                pruned_up_to: None,
                summary: None,
                before_messages: 0,
                after_messages: 0,
                kept_messages_count: 0,
                before_estimated_tokens: 0,
                after_estimated_tokens: 0,
                reason: Some("Nothing to compact (active history is empty).".to_owned()),
                idempotent_replay: false,
            });
        }
        let keep_recent = keep_recent_override
            .unwrap_or(self.profile.plugins.config.m05_context_hygiene.compaction_keep_recent);
        let sandbox_handle = self
            .persistent_sandbox
            .current_handle(&self.base_ctx.session_id)
            .await;
        let work_dir = sandbox_handle
            .as_ref()
            .map(|h| h.work_dir.clone())
            .unwrap_or_else(|| self.base_ctx.work_dir.clone());
        let plugin_ctx = PluginContext {
            session_id: self.base_ctx.session_id.clone(),
            agent_id: AgentId::from_string(self.effective_default_role.clone()),
            executor_kind: ExecutorKind::Native,
            workspace_root: self.base_ctx.workspace_root.clone(),
            work_dir,
            session: Arc::clone(&self.base_ctx.session),
            event_log: Arc::clone(&self.base_ctx.event_log),
            blackboard: Arc::clone(&self.base_ctx.blackboard),
            sandbox: self.base_ctx.sandbox.clone(),
            sandbox_handle,
            metadata: BTreeMap::new(),
        };
        let (ckpt_id_opt, idempotent_replay) = self
            .compact_engine_for(target_override, keep_recent_override)?
            .compact_messages_with_request_id(
                &plugin_ctx,
                self.base_ctx.session.as_ref(),
                &mut msgs,
                request_id,
            )
            .await?;
        let Some(ckpt_id) = ckpt_id_opt else {
            return Ok(qioqio_daemon::DaemonCompactOutcome {
                compacted: false,
                checkpoint_event_id: None,
                pruned_up_to: None,
                summary: None,
                before_messages,
                after_messages: before_messages,
                kept_messages_count: 0,
                before_estimated_tokens,
                after_estimated_tokens: before_estimated_tokens,
                reason: Some(format!(
                    "Nothing to compact (active history has {before_messages} message(s), keep_recent={keep_recent})."
                )),
                idempotent_replay: false,
            });
        };

        let mut summary = None;
        let mut pruned_up_to = None;
        let mut kept_messages_count = 0usize;
        if let Ok(Some(ev)) = self.base_ctx.event_log.get(&ckpt_id).await
            && let EventPayload::CompactionCheckpoint {
                summary: s,
                pruned_up_to: p,
                kept_messages,
                ..
            } = ev.payload
        {
            summary = Some(s);
            pruned_up_to = Some(p.as_str().to_owned());
            kept_messages_count = kept_messages.len();
        }
        if !idempotent_replay {
            *history_handle.write().await = msgs.clone();
        }
        let after_msgs = history_handle.read().await;
        let after_messages = after_msgs.len();
        let after_estimated_tokens = if after_msgs.is_empty() {
            0
        } else {
            estimate_input_tokens("", &after_msgs, std::iter::empty())
        };
        Ok(qioqio_daemon::DaemonCompactOutcome {
            compacted: true,
            checkpoint_event_id: Some(ckpt_id.as_str().to_owned()),
            pruned_up_to,
            summary,
            before_messages,
            after_messages,
            kept_messages_count,
            before_estimated_tokens,
            after_estimated_tokens,
            reason: None,
            idempotent_replay,
        })
    }

    /// Engine for one manual compaction. `/compact [target_tokens]` swaps in a one-shot
    /// engine whose target differs from the profile default; the session's own
    /// `compact_engine`, and with it automatic compaction, is left untouched.
    fn compact_engine_for(
        &self,
        target_override: Option<usize>,
        keep_recent_override: Option<usize>,
    ) -> Result<Arc<HarnessEngine>> {
        if target_override.is_none() && keep_recent_override.is_none() {
            return Ok(Arc::clone(&self.compact_engine));
        }
        let plugins = self
            .base_ctx
            .plugin_manager
            .clone()
            .ok_or_else(|| anyhow!("compact engine is not assembled yet"))?;
        let registry = self
            .base_ctx
            .tool_registry
            .clone()
            .ok_or_else(|| anyhow!("compact engine is not assembled yet"))?;
        let mut config =
            crate::policy::telemetry::effective_engine_config_for_profile(&self.profile, None);
        if let Some(keep) = keep_recent_override {
            config.compaction_keep_recent = keep;
        }
        if let Some(target) = target_override {
            config.compaction_target_tokens = target;
        }
        let mut extra_guards = Vec::new();
        Ok(build_compact_engine(
            &self.profile,
            &self.effective_default_role,
            &self.role_llms,
            &mut extra_guards,
            &plugins,
            &registry,
            &self.dispatcher,
            self.mock_script.as_ref(),
            config,
        ))
    }

    pub(super) async fn rebuild_runtime_handles(
        &mut self,
        reset_prefix: bool,
        rebuild_sandbox: bool,
        rebuild_blackboard: bool,
        rebuild_executors: bool,
        rebuild_plugins: bool,
    ) -> Result<()> {
        if reset_prefix {
            self.reset_prefix_guards();
        }
        self.enriching_session.sync_from_profile(&self.profile);
        if let Some(rp) = &self.runtime_policy {
            rp.sync_profile(self.profile.clone());
        }
        self.telemetry.sync_profile(self.profile.clone());
        self.telemetry.set_plan_mode(self.plan_plugin.is_active());
        self.telemetry.set_sandbox_mode(match self.persistent_sandbox.sandbox_status().mode {
            qioqio_sandbox::SandboxMode::Guard => "guard",
            qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
            qioqio_sandbox::SandboxMode::Off => "off",
        });

        let m14_active = self
            .profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m14_frontier_ledger");
        let sink_active = m14_active
            || self
                .profile
                .plugins
                .effective_enabled()
                .iter()
                .any(|id| id == "m17_radix_control");
        if sink_active {
            let raw_sink = self.session_dir.join("frontier_sink.jsonl");
            let sink_path = if raw_sink.is_relative() {
                std::env::current_dir()?.join(raw_sink)
            } else {
                raw_sink
            };
            self.base_ctx.env.insert(
                qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR.to_owned(),
                sink_path.display().to_string(),
            );
        } else {
            self.base_ctx
                .env
                .remove(qioqio_plugins::m14_frontier_ledger::FRONTIER_SINK_ENV_VAR);
        }

        if rebuild_blackboard {
            let bb_backend = if m14_active {
                self.profile.plugins.config.m14_frontier_ledger.backend
            } else {
                self.profile.plugins.config.m04_state_blackboard.backend
            };
            let bb_path = resolve_blackboard_path(None, &self.session_dir, bb_backend);
            let new_bb = open_blackboard_store(bb_backend, &bb_path)?;
            self.bb_backend = bb_backend;
            self.bb_path = bb_path.clone();
            self.base_ctx.blackboard = new_bb;
            self.base_ctx.blackboard_path = Some(bb_path.clone());
            self.base_ctx
                .env
                .insert("QIOQIO_BLACKBOARD_PATH".to_owned(), bb_path.display().to_string());
        }

        if rebuild_sandbox
            && self
                .persistent_sandbox
                .current_handle(&self.session_id)
                .await
                .is_none()
        {
            let (sb_provider, mq, proxy_source) =
            build_sandbox_provider_with_proxy(&self.profile, &self.workdir);
            self.merge_queue = mq.clone();
            self.proxy_source = proxy_source.clone();
            self.active_proxy = None;
            self.active_proxy_rx = None;
            self.base_ctx.sandbox = sb_provider.clone();
            self.persistent_sandbox = Arc::new(
                PersistentSandboxPlugin::new(
                    build_m06_sandbox_config_with_session(
                        &self.profile,
                        &self.base_ctx.workspace_root,
                        Some(&self.session_dir),
                        false,
                    ),
                    sb_provider,
                    mq,
                )
                .with_proxy_observer(proxy_source, self.proxy_reg_tx.clone()),
            );
            grant_session_dir_path_scopes(
                &self.session_id,
                &self.profile,
                Some(&self.session_dir),
            );
        }

        if rebuild_plugins || reset_prefix || rebuild_blackboard || rebuild_sandbox {
            let secrets = self.secret_redactor.snapshot_literals();
            let assembled = assemble_plugins_and_tools_with_handles(
                &self.profile,
                &self.base_ctx.workspace_root,
                Arc::clone(&self.base_ctx.session),
                Arc::clone(&self.base_ctx.blackboard),
                self.base_ctx.sandbox.clone(),
                self.merge_queue.clone(),
                Arc::clone(&self.executor_registry),
                self.mock_script.as_ref(),
                self.reviewer_llm.clone(),
                secrets,
                Some(self.secret_redactor.clone()),
                Arc::clone(&self.hitl),
                false,
                self.run_stop_without_writes,
                Some(Arc::clone(&self.persistent_sandbox) as Arc<dyn HarnessPlugin>),
                Some(&self.llm_trace),
                self.hosted_assembly.clone(),
                Some(&self.session_dir),
            )?;
            let plugins = assembled.plugins;
            let tool_registry = assembled.tool_registry;
            plugins.mount(
                Arc::clone(&self.history_plugin) as Arc<dyn HarnessPlugin>,
                &mut *tool_registry
                    .write()
                    .map_err(|_| anyhow!("tool registry lock poisoned"))?,
            )?;
            plugins.mount(
                Arc::clone(&self.plan_plugin) as Arc<dyn HarnessPlugin>,
                &mut *tool_registry
                    .write()
                    .map_err(|_| anyhow!("tool registry lock poisoned"))?,
            )?;
            plugins.mount(
                Arc::clone(&self.lease_manager) as Arc<dyn HarnessPlugin>,
                &mut *tool_registry
                    .write()
                    .map_err(|_| anyhow!("tool registry lock poisoned"))?,
            )?;
            self.safety_guard = assembled.safety_guard;
            self.runtime_policy = assembled.runtime_policy;
            self.progressive_skills = assembled.progressive_skills;
            self.wire_m02_evolution();
            self.orchestrator = assembled.orchestrator;
            self.output_compressor = assembled.output_compressor;
            self.pyrit_redteam = assembled.pyrit_redteam;
            self.context_hygiene = assembled.context_hygiene;
            self.rate_limit_tracker = assembled.rate_limit_tracker;
            assembled
                .telemetry
                .set_shared_guards(Arc::clone(&self.shared_guards));
            assembled.telemetry.set_plan_mode(self.plan_plugin.is_active());
            assembled.telemetry.set_sandbox_mode(match self.persistent_sandbox.sandbox_status().mode {
                qioqio_sandbox::SandboxMode::Guard => "guard",
                qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
                qioqio_sandbox::SandboxMode::Off => "off",
            });
            self.telemetry = Arc::clone(&assembled.telemetry);
            if let Ok(mut g) = self.shared_telemetry.write() {
                *g = assembled.telemetry;
            }
            if let Ok(mut g) = self.shared_mux.write() {
                *g = assembled.mux_manager;
            }
            let was_locked = self.scenario_switch.is_user_locked();
            assembled
                .scenario_switch
                .bind_plan_plugin(Arc::clone(&self.plan_plugin));
            assembled
                .scenario_switch
                .bind_event_sender(self.scenario_tx.clone());
            assembled.scenario_switch.set_user_locked(was_locked);
            self.scenario_switch = assembled.scenario_switch;
            self.base_ctx.plugin_manager = Some(Arc::clone(&plugins));
            self.base_ctx.tool_registry = Some(Arc::clone(&tool_registry));
            self.harness_mcp_bridge = crate::wiring::harness_mcp::HarnessMcpBridge::try_start(
                Arc::clone(&tool_registry),
                Arc::clone(&self.base_ctx.session),
                self.base_ctx.workspace_root.clone(),
                Some(self.session_dir.clone()),
                self.session_id.clone(),
            )?;
            self.backend_hook
                .bind_live_runtime(crate::interactive::backend_hook::LiveBackendBinding {
                    orchestrator: self.orchestrator.clone(),
                    blackboard_plugin: assembled.blackboard_plugin,
                    base_ctx: self.base_ctx.clone(),
                    detach_tx: None,
                });

            let engine_config =
                crate::policy::telemetry::effective_engine_config_for_profile(&self.profile, None);
            let compact_llm = self
                .role_llms
                .get(&self.effective_default_role)
                .map(|(p, _)| Arc::clone(p))
                .or_else(|| {
                    build_llm_for_role_with_guard(
                        &self.profile,
                        &self.effective_default_role,
                        self.mock_script.as_ref(),
                    )
                    .ok()
                    .map(|(p, _)| p)
                })
                .unwrap_or_else(|| Arc::new(CompactPlaceholderLlm));
            self.compact_engine = Arc::new(
                HarnessEngine::new(
                    compact_llm,
                    Arc::clone(&plugins),
                    Arc::clone(&tool_registry),
                    Arc::clone(&self.dispatcher),
                )
                .with_config(engine_config.clone()),
            );

            let def_role = self.profile.scenario.default_role.clone();
            let acp_runtime = crate::wiring::AcpLiveRuntime {
                runtime_policy: self.runtime_policy.clone(),
                harness_mcp: self.harness_mcp_bridge.clone(),
                event_observer: None,
            };
            self.role_executors = build_role_executors_with_guards(
                &self.profile,
                &def_role,
                &self.effective_default_role,
                &self.base_ctx.workspace_root,
                &self.session_id,
                &self.bb_path,
                self.bb_backend,
                self.exe_path.as_deref(),
                &engine_config,
                &plugins,
                &tool_registry,
                &self.dispatcher,
                &self.executor_registry,
                &self.hitl,
                &acp_runtime,
                self.mock_script.as_ref(),
                &mut self.role_llms,
                Some(&self.llm_trace),
                Some(&self.rate_limit_tracker),
            )?;
        } else if rebuild_executors
            && let (Some(plugins), Some(tool_registry)) =
                (&self.base_ctx.plugin_manager, &self.base_ctx.tool_registry)
        {
            let engine_config =
                crate::policy::telemetry::effective_engine_config_for_profile(&self.profile, None);
            let def_role = self.profile.scenario.default_role.clone();
            let acp_runtime = crate::wiring::AcpLiveRuntime {
                runtime_policy: self.runtime_policy.clone(),
                harness_mcp: self.harness_mcp_bridge.clone(),
                event_observer: None,
            };
            self.role_executors = build_role_executors_with_guards(
                &self.profile,
                &def_role,
                &self.effective_default_role,
                &self.base_ctx.workspace_root,
                &self.session_id,
                &self.bb_path,
                self.bb_backend,
                self.exe_path.as_deref(),
                &engine_config,
                plugins,
                tool_registry,
                &self.dispatcher,
                &self.executor_registry,
                &self.hitl,
                &acp_runtime,
                self.mock_script.as_ref(),
                &mut self.role_llms,
                Some(&self.llm_trace),
                Some(&self.rate_limit_tracker),
            )?;
        }

        if let Some(m18) = &self.pyrit_redteam
            && let Some((prov, guard)) = self.role_llms.get(&self.effective_default_role)
        {
            let unguarded = guard
                .as_ref()
                .map(|g| {
                    crate::policy::TracingLlmProvider::wrap(
                        Arc::clone(g.inner()),
                        "m18-pyrit",
                        Arc::clone(&self.llm_trace),
                    )
                })
                .unwrap_or_else(|| Arc::clone(prov));
            let m18_model = crate::wiring::effective_model_for_role(
                &self.profile,
                &self.effective_default_role,
            )
            .unwrap_or_else(|| self.profile.model.default_model.clone());
            m18.set_llm_provider(Arc::clone(&unguarded), m18_model.clone());
            if let Some((judge_prov, judge_model)) = crate::wiring::llm::resolve_m18_refusal_judge(
                &self.profile,
                &unguarded,
                &m18_model,
                self.mock_script.is_some(),
                Some(Arc::clone(&self.rate_limit_tracker)),
            ) {
                m18.set_refusal_judge(judge_prov, judge_model);
            }
        }
        if let Some((prov, guard)) = self.role_llms.get(&self.effective_default_role) {
            crate::wiring::compact_cmd::attach_m05_semantic_compactor(
                self.context_hygiene.as_ref(),
                &self.profile,
                &self.effective_default_role,
                prov,
                guard.as_ref(),
                Some(&self.llm_trace),
                self.mock_script.is_some(),
            );
        }

        self.sync_untrusted_repo();
        self.sync_shared_guards();
        self.shared_compaction_supported.store(
            self.role_executors
                .get(&self.effective_default_role)
                .is_some_and(|e| matches!(e.kind(), ExecutorKind::Native)),
            std::sync::atomic::Ordering::Relaxed,
        );
        if let Ok(mut g) = self.shared_context_window.write() {
            *g = self.profile.model.context_window;
        }
        Ok(())
    }
}
