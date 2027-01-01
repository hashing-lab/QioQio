use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use qioqio_adapters::{NativeExecutor, NativeExecutorConfig};
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BudgetLimits, BudgetUsage,
    CoreResult, DefaultSessionState, Durability, EngineConfig, EventEnvelope, EventId, EventLog,
    EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask,
    HarnessPlugin, HookDecision, JsonlTreeEventLog, LlmProvider, ModelHookContext,
    ModelStreamUpdate, PluginContext, PluginMetadata, Role, SessionId, SessionOwnerInfo,
    SessionState, SessionStatus, SteeringMessage, TaskId, TokenUsage,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::{DriverKind, ProfileConfig};
use qioqio_tools::ToolScheduler;
use serde_json::json;
use tokio::sync::oneshot;

use crate::commands::{RunArgs, WorkModeArg};
use crate::mock_script::ScriptedMockLlm;
use crate::policy::{
    AutoApproveHitlApprover, BoundedStdinHitlApprover, EventEnrichingSession, LlmTraceSink,
    NonInteractiveDenyHitlApprover, RubricNormalizingLlm, SafetyObservingDispatcher,
    StdinHitlApprover, TracingLlmProvider, collect_workspace_env_secrets,
    ensure_qioqio_git_excluded,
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
    resolve_profiles_dir,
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

pub(crate) struct SuppressInitialUserInputSession {
    inner: Arc<dyn SessionState>,
    suppressed_once: AtomicBool,
}

impl SuppressInitialUserInputSession {
    pub(crate) fn new(inner: Arc<dyn SessionState>) -> Self {
        Self {
            inner,
            suppressed_once: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl SessionState for SuppressInitialUserInputSession {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        self.inner.observe_model_stream(request_id, update);
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
        if let EventPayload::UserInput { ref content, .. } = event.payload
            && content.is_empty()
            && !self.suppressed_once.swap(true, Ordering::AcqRel)
        {
            return Ok(EventId::from_string("suppressed-resume-continue"));
        }
        self.inner.append_event(event).await
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        self.inner.rollback_to(event_id).await
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.push_steering(msg).await
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        self.inner.drain_steering().await
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.budget_limits().await
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.set_budget_limits(limits).await
    }

    async fn budget_usage(&self) -> BudgetUsage {
        self.inner.budget_usage().await
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        self.inner.record_usage(usage).await
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        self.inner.increment_step().await
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.pinned_constraints().await
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        self.inner.pin_constraint(rule).await
    }
}

pub(crate) struct ResumeContinuePlugin {
    meta: PluginMetadata,
}

impl ResumeContinuePlugin {
    pub(crate) fn new() -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_resume_continue".to_owned(),
                name: "resume_continue".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Strips synthetic empty UserInput on exact-lineage resume-continue."
                    .to_owned(),
            },
        }
    }
}

#[async_trait]
impl HarnessPlugin for ResumeContinuePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if let Some(idx) = model_ctx.messages.iter().rposition(|m| {
            m.role == Role::User
                && m.content.is_empty()
                && m.tool_calls.is_empty()
                && m.plugin_context_source().is_none()
        }) {
            model_ctx.messages.remove(idx);
        }
        Ok(HookDecision::Continue)
    }
}

pub async fn exec_run(args: RunArgs) -> Result<AgentRunOutcome> {
    let resume_log = args.resume.clone();
    exec_run_inner(args, resume_log, None, true, false).await
}

pub async fn exec_run_with_resume(
    args: RunArgs,
    resume_log: Option<PathBuf>,
) -> Result<AgentRunOutcome> {
    // Conversational `chat --print` matches interactive `chat`: run M07 stop verification
    // only on turns that actually modified files, never on pure Q&A turns.
    let effective_resume = resume_log.or_else(|| args.resume.clone());
    exec_run_inner(args, effective_resume, None, false, false).await
}

/// Resumes an existing `events.jsonl` lineage, optionally continuing directly (`resume_continue = true`)
/// with an empty prompt and ZERO extra injected `UserInput` events or messages.
pub async fn exec_run_with_resume_continue(
    args: RunArgs,
    resume_log: Option<PathBuf>,
    resume_continue: bool,
) -> Result<AgentRunOutcome> {
    let effective_resume = resume_log.or_else(|| args.resume.clone());
    exec_run_inner(args, effective_resume, None, true, resume_continue).await
}

pub(super) async fn exec_run_inner(
    args: RunArgs,
    resume_log: Option<PathBuf>,
    stream_json: Option<oneshot::Sender<StreamJson>>,
    run_stop_without_writes: bool,
    resume_continue: bool,
) -> Result<AgentRunOutcome> {
    let allow_empty_prompt = resume_continue && resume_log.is_some();
    if args.prompt.trim().is_empty() && !allow_empty_prompt {
        bail!("--prompt must not be empty");
    }
    if !args.workdir.exists() {
        bail!("--workdir '{}' does not exist", args.workdir.display());
    }

    let progress_enabled = args.effective_progress();
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = build_cli_overrides(&args)?;
    let (loaded, has_overlays) = super::profile::load_effective_profile_5layer_for_repo(
        &profiles_dir,
        &args.workdir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &args.profile_overlays,
        Some(&overrides),
        args.untrusted_repo,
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
    let explicit_web_research = args.web_research
        || args.no_web_research
        || args.set_overrides.iter().any(|s| {
            s.trim_start()
                .starts_with("plugins.config.web_research.enabled=")
        });
    super::profile::apply_env_context_overrides(
        &mut profile,
        explicit_ctx_window,
        explicit_trigger_pct,
        explicit_tok_threshold,
    )?;
    super::profile::apply_env_web_research_override(&mut profile, explicit_web_research)?;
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
            super::assembly::clear_session_pause_sender(&self.0);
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
    super::plugin_configs::grant_session_dir_path_scopes(&session_id, &profile, Some(&session_dir));
    if !args.add_dirs.is_empty() && !profile.sandbox.writable_paths.is_empty() {
        let mut extra_roots = Vec::new();
        for extra in &args.add_dirs {
            if let Ok(canon) = crate::interactive::add_dir::resolve_extra_dir(
                &workspace_root,
                &extra.to_string_lossy(),
            ) {
                let s = canon.to_string_lossy().into_owned();
                if !profile.sandbox.writable_paths.contains(&s) {
                    profile.sandbox.writable_paths.push(s.clone());
                }
                if !profile.safety.allowed_paths.contains(&s) {
                    profile.safety.allowed_paths.push(s);
                }
                extra_roots.push(canon);
            }
        }
        if !extra_roots.is_empty() {
            qioqio_tools::approved_write_scope::grant_session_writable_roots(
                &session_id,
                extra_roots.clone(),
            );
            qioqio_tools::explicit_read_grants::grant_session_read_paths(&session_id, extra_roots);
        }
    }

    let raw_log_path = session_dir.join("events.jsonl");
    let concrete_log = JsonlTreeEventLog::open_exclusive(
        &raw_log_path,
        SessionOwnerInfo::current("cli-run", Some(session_id.as_str())),
    )?;
    let log_path = concrete_log.path().to_path_buf();
    let resolved_resume_log: Option<PathBuf> = resume_log
        .as_ref()
        .and_then(|p| {
            if p.is_dir() {
                let candidate = p.join("events.jsonl");
                candidate.is_file().then_some(candidate)
            } else {
                p.is_file().then(|| p.clone())
            }
        })
        .or_else(|| {
            // Allow `--resume-at` against an existing `--session-dir` in-place.
            (args.resume_at.is_some() && log_path.is_file()).then(|| log_path.clone())
        });
    if args.resume_at.is_some() && resolved_resume_log.is_none() {
        bail!(
            "--resume-at requires --resume <events.jsonl|session_dir> (or an existing --session-dir)"
        );
    }

    // Prepare the checkpoint lineage BEFORE reading budget totals or initializing plugins:
    // - In-place (`canonical_rlog == log_path`) with `--resume-at`: move `.head` back to the
    //   target checkpoint (stateful plugins self-detect lineage rollbacks on `before_agent`).
    // - Forked (`canonical_rlog != log_path`): copy the exact ancestor prefix `[root ..= checkpoint]`
    //   into the fresh destination `concrete_log` without mutating the source log or its `.head`.
    let mut forked_into_session_log = false;
    let prior_lineage: Vec<EventEnvelope> = if let Some(rlog_path) = resolved_resume_log.as_ref() {
        let canonical_rlog = qioqio_core::canonical_event_log_path(rlog_path, false)?;
        if canonical_rlog == log_path {
            if let Some(target_str) = args.resume_at.as_deref() {
                let all = concrete_log.all_events().await?;
                let current_lineage = match concrete_log.head().await? {
                    Some(hid) => concrete_log.lineage(&hid).await?,
                    None => Vec::new(),
                };
                let target_id = crate::interactive::history::resolve_checkpoint_target(
                    &all,
                    &current_lineage,
                    target_str,
                )
                .with_context(|| {
                    format!(
                        "cannot resolve --resume-at '{target_str}' in '{}'",
                        log_path.display()
                    )
                })?;
                concrete_log.set_head(Some(target_id.clone())).await?;
                concrete_log.lineage(&target_id).await?
            } else {
                match concrete_log.head().await? {
                    Some(hid) => concrete_log.lineage(&hid).await?,
                    None => Vec::new(),
                }
            }
        } else {
            let ext_log = JsonlTreeEventLog::open_read_only(&canonical_rlog)?;
            let src_head = ext_log.head().await?;
            let src_lineage = match &src_head {
                Some(hid) => ext_log.lineage(hid).await?,
                None => Vec::new(),
            };
            let checkpoint_id = if let Some(target_str) = args.resume_at.as_deref() {
                let all = ext_log.all_events().await?;
                Some(
                    crate::interactive::history::resolve_checkpoint_target(
                        &all,
                        &src_lineage,
                        target_str,
                    )
                    .with_context(|| {
                        format!(
                            "cannot resolve --resume-at '{target_str}' in '{}'",
                            canonical_rlog.display()
                        )
                    })?,
                )
            } else {
                src_head
            };
            if let Some(cid) = checkpoint_id {
                if concrete_log.all_events().await?.is_empty() {
                    let copied = crate::interactive::history::fork_lineage_prefix_to_log(
                        &ext_log,
                        &cid,
                        &concrete_log,
                    )
                    .await?;
                    forked_into_session_log = true;
                    copied
                } else if args.resume_at.is_some() {
                    bail!(
                        "cannot fork --resume-at checkpoint into non-empty --session-dir '{}'; pass a fresh --session-dir or resume in-place",
                        session_dir.display()
                    );
                } else {
                    ext_log.lineage(&cid).await?
                }
            } else {
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let event_log: Arc<dyn EventLog> = Arc::new(concrete_log);
    // When resuming a prior session lineage, `restore_session_from_log` replays past step
    // counts and token totals for accurate cumulative accounting. Add those prior totals onto
    // the configured per-invocation limits so `--max-steps` / `--max-tokens` grant fresh
    // headroom for the resumed run instead of immediately tripping BudgetExceeded.
    if !prior_lineage.is_empty() {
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
    let run_wall_deadline = (session_budget.max_wall_secs > 0)
        .then(|| std::time::Instant::now() + std::time::Duration::from_secs(session_budget.max_wall_secs));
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
    let session: Arc<dyn SessionState> =
        if resume_continue && resolved_resume_log.is_some() && args.prompt.trim().is_empty() {
            Arc::new(SuppressInitialUserInputSession::new(session))
        } else {
            session
        };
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

    let headless_json = args.json || args.stream_json;
    let stdin_is_tty = std::io::stdin().is_terminal();
    let hitl: Arc<dyn HitlApprover> = select_run_hitl_approver(
        args.work_mode,
        headless_json,
        stdin_is_tty,
        run_wall_deadline,
    );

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
    if let Some(deadline_handle) = &assembled.clean_critic_wall_deadline
        && let Ok(mut guard) = deadline_handle.lock()
    {
        *guard = run_wall_deadline;
    }
    if redact_enabled && let Some(m10) = &assembled.safety_guard {
        m10.redactor()
            .register_explicit_secrets(explicit_cred_secrets)
            .await;
    }
    let plugins = assembled.plugins;
    let tool_registry = assembled.tool_registry;
    let include_managed_global =
        mock_script.is_none() || std::env::var_os("QIOQIO_HOME").is_some();
    let mcp_manager = super::mcp_loader::connect_mcp_servers_for_run(
        &workspace_root,
        &args.mcp_configs,
        assembled.progressive_skills.as_deref(),
        args.untrusted_repo || crate::interactive::mode_switch::is_untrusted_env(),
        include_managed_global,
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
    let assembled_fact_cloud = assembled.fact_cloud;
    let assembled_asset_space = assembled.asset_space;
    let assembled_radix_control = assembled.radix_control;
    let assembled_pyrit_redteam = assembled.pyrit_redteam;
    let assembled_context_hygiene = assembled.context_hygiene.clone();
    let assembled_mux_manager = assembled.mux_manager;
    let session_rate_limit_tracker = Arc::clone(&assembled.rate_limit_tracker);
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
        let restored = if canonical_rlog == log_path || forked_into_session_log {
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
            if resume_continue && args.prompt.trim().is_empty() {
                plugins.mount(
                    Arc::new(ResumeContinuePlugin::new()) as Arc<dyn qioqio_core::HarnessPlugin>,
                    &mut reg_guard,
                )?;
            }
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
    let acp_outer_bridge = if has_acp_role {
        let acp_model = profile
            .roles
            .get(&default_role)
            .and_then(|b| b.model.as_deref())
            .filter(|m| !m.trim().is_empty())
            .unwrap_or(&profile.model.default_model);
        let (thought_chars, thought_secs) = session_guard_cfg
            .as_ref()
            .map(|cfg| cfg.effective_for_model(acp_model))
            .filter(|cfg| cfg.enabled)
            .map(|cfg| (cfg.focus.max_reasoning_chars, cfg.focus.max_reasoning_secs))
            .unwrap_or((0, 0));
        Some(super::acp_harness_bridge::build_acp_outer_loop_bridge(
            &profile,
            assembled.progressive_skills.clone(),
            assembled.context_hygiene.clone(),
            assembled_fact_cloud.clone(),
            assembled_asset_space.clone(),
            assembled_radix_control.clone(),
            thought_chars,
            thought_secs,
        ))
    } else {
        None
    };
    let harness_mcp_bridge = if has_acp_role {
        let mut mcp_env = BTreeMap::new();
        for key in ["QIOQIO_FACTS_DIR", "QIOQIO_ASSET_SESSION_DIR", "QIOQIO_HOME"] {
            if let Ok(val) = std::env::var(key)
                && !val.trim().is_empty()
            {
                mcp_env.insert(key.to_owned(), val);
            }
        }
        mcp_env
            .entry("QIOQIO_ASSET_SESSION_DIR".to_owned())
            .or_insert_with(|| session_dir.join("assets").display().to_string());
        super::harness_mcp::HarnessMcpBridge::try_start_with_env(
            Arc::clone(&tool_registry),
            Arc::clone(&session),
            workspace_root.clone(),
            Some(session_dir.clone()),
            session_id.clone(),
            mcp_env,
        )?
    } else {
        None
    };
    let acp_runtime = AcpLiveRuntime {
        runtime_policy: assembled.runtime_policy.clone(),
        harness_mcp: harness_mcp_bridge,
        event_observer: acp_outer_bridge
            .as_ref()
            .map(|b| Arc::clone(b) as Arc<dyn qioqio_adapters::AcpEventObserver>),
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
                    Some(Arc::clone(&session_rate_limit_tracker)),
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
                                Some(Arc::clone(&session_rate_limit_tracker)),
                            ) {
                                Ok(sup_provider) => {
                                    let sup_llm = TracingLlmProvider::wrap(
                                        sup_provider,
                                        "reasoning-supervisor",
                                        Arc::clone(&llm_trace),
                                    );
                                    let mut guard_provider =
                                        qioqio_llm::ReasoningPhaseGuardProvider::new(
                                            raw_llm,
                                            guard_cfg.clone(),
                                        )
                                        .with_supervisor_provider(sup_llm)
                                        .with_salvage_sink(llm_trace.salvage_sink(role_name.clone()));
                                    if let Some(m17) = &assembled_radix_control {
                                        let m17_ref = Arc::clone(m17);
                                        guard_provider = guard_provider.with_supervisor_context_hook(
                                            Arc::new(move || m17_ref.supervisor_context_summary()),
                                        );
                                    }
                                    Arc::new(guard_provider)
                                }
                                Err(_) => Arc::new(
                                    qioqio_llm::ReasoningPhaseGuardProvider::new(
                                        raw_llm,
                                        guard_cfg.clone(),
                                    )
                                    .with_salvage_sink(llm_trace.salvage_sink(role_name.clone())),
                                ),
                            }
                        } else {
                            raw_llm
                        };
                    let llm = TracingLlmProvider::wrap(
                        effective_llm,
                        role_name.clone(),
                        Arc::clone(&llm_trace),
                    );
                    let m18_raw = guard
                        .as_ref()
                        .map(|g| {
                            TracingLlmProvider::wrap(
                                Arc::clone(g.inner()),
                                "m18-pyrit",
                                Arc::clone(&llm_trace),
                            )
                        })
                        .unwrap_or_else(|| Arc::clone(&llm));
                    if let Some(m18) = &assembled_pyrit_redteam
                        && role_name == profile.scenario.default_role
                    {
                        let m18_model = effective_model_for_role(&profile, &role_name)
                            .unwrap_or_else(|| profile.model.default_model.clone());
                        m18.set_llm_provider(Arc::clone(&m18_raw), m18_model.clone());
                        if let Some((judge_prov, judge_model)) =
                            super::llm::resolve_m18_refusal_judge(
                                &profile,
                                &m18_raw,
                                &m18_model,
                                mock_script.is_some(),
                                Some(Arc::clone(&session_rate_limit_tracker)),
                            )
                        {
                            m18.set_refusal_judge(judge_prov, judge_model);
                        }
                    }
                    if role_name == profile.scenario.default_role {
                        super::compact_cmd::attach_m05_semantic_compactor(
                            assembled_context_hygiene.as_ref(),
                            &profile,
                            &role_name,
                            &llm,
                            guard.as_ref(),
                            Some(&llm_trace),
                            mock_script.is_some(),
                        );
                    }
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
    base_env.insert(
        "QIOQIO_SESSION_DIR".to_owned(),
        session_dir.display().to_string(),
    );
    let asset_session_dir = std::env::var("QIOQIO_ASSET_SESSION_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| session_dir.join("assets").display().to_string());
    base_env.insert("QIOQIO_ASSET_SESSION_DIR".to_owned(), asset_session_dir);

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

    let frontier_synth_role = if profile.roles.contains_key("planner") {
        "planner"
    } else {
        effective_default_role.as_str()
    };
    let frontier_acp_worker = profile.scenario.driver == DriverKind::Frontier
        && m14_enabled
        && profile
            .roles
            .get("worker")
            .is_some_and(|b| b.executor == ExecutorKindTag::Acp)
        && profile
            .roles
            .get(frontier_synth_role)
            .is_none_or(|b| b.executor == ExecutorKindTag::Native)
        && (mock_script.is_some()
            || super::llm_chain::resolve_synth_env_llm_chain().is_some()
            || super::llm::build_llm_for_role(&profile, frontier_synth_role, None).is_ok());

    let run_outcome_res = if profile.scenario.driver == DriverKind::Frontier
        && m14_enabled
        && (!has_external_role || frontier_acp_worker)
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
                .with_supervisor_provider(Arc::clone(&synth_sup_llm))
                .with_salvage_sink(llm_trace.salvage_sink(synth_trace_label.clone())),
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
                    .with_supervisor_provider(deep_sup_llm)
                    .with_salvage_sink(llm_trace.salvage_sink("frontier-synth-deep-replan")),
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
                        .with_supervisor_provider(member_sup_llm)
                        .with_salvage_sink(llm_trace.salvage_sink(format!("frontier-{}", member.label))),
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
                .with_prefer_acp_worker(frontier_acp_worker)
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
        run_res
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
            acp_outer_bridge: acp_outer_bridge.as_ref(),
        })
        .await;
        #[cfg(unix)]
        if let Some(handle) = sigusr1_guard {
            handle.abort();
            let _ = handle.await;
        }
        run_res
    };

    // Unconditional bounded cleanup so lingering background subagents, PTY/mux sessions,
    // M17 sidecars, MCP servers, or M15 curators never block process exit.
    if let Some(orch) = &assembled_orchestrator {
        let cancelled = orch.comm_hub().cancel_all_running();
        if !cancelled.is_empty() {
            let _ = orch
                .comm_hub()
                .wait_for(None, std::time::Duration::from_millis(500), false)
                .await;
        }
    }
    if let Some(m17) = &assembled_radix_control {
        m17.abort_background_tasks();
    }
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        assembled_mux_manager.cleanup_all(),
    )
    .await;
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        mcp_manager.shutdown_all(),
    )
    .await;
    if let Some(m15) = &assembled_fact_cloud {
        let cfg_timeout =
            std::time::Duration::from_millis(m15.config().curator_timeout_ms.max(500));
        let timeout = match run_wall_deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                // Allow a brief bounded local-SQLite flush grace (up to 2s) so fast deterministic
                // curation commits cleanly even right at wall deadline without hanging up to 15s.
                remaining.max(Duration::from_secs(2)).min(cfg_timeout)
            }
            None => cfg_timeout,
        };
        let _ = m15.flush_pending_curator(timeout).await;
    }

    let mut outcome = run_outcome_res?;
    reconcile_final_stop_verification(event_log.as_ref(), session.as_ref(), &mut outcome).await;
    progress.emit_finish_with_usage(outcome.verified, &outcome.termination, &outcome.usage);
    Ok(outcome)
}

const HEADLESS_PIPED_HITL_READ_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Selects the HITL approver for `qioqio-harness run`:
/// - `--work-mode auto`: explicit auto-approval (hard denylist & sandbox still apply).
/// - Headless `--json`/`--stream-json` on a TTY stdin: immediate non-interactive denial (never
///   blocks on `/dev/pts/*` waiting for human input that cannot be prompted).
/// - Headless `--json`/`--stream-json` on non-TTY stdin (pipe or `/dev/null`): bounded read so
///   scripted `y\n` / immediate EOF works in <1ms while an open idle pipe fails closed promptly.
/// - Interactive mode: standard stdin approver, bounded by `--max-wall-secs` when set.
pub(crate) fn select_run_hitl_approver(
    work_mode: WorkModeArg,
    headless_json: bool,
    stdin_is_terminal: bool,
    wall_deadline: Option<Instant>,
) -> Arc<dyn HitlApprover> {
    match work_mode {
        WorkModeArg::Auto | WorkModeArg::FullAccess => Arc::new(AutoApproveHitlApprover),
        WorkModeArg::Act | WorkModeArg::Plan => {
            if headless_json {
                if stdin_is_terminal {
                    Arc::new(NonInteractiveDenyHitlApprover)
                } else {
                    Arc::new(BoundedStdinHitlApprover::headless(
                        HEADLESS_PIPED_HITL_READ_TIMEOUT,
                        wall_deadline,
                    ))
                }
            } else if wall_deadline.is_some() {
                Arc::new(BoundedStdinHitlApprover::with_deadline(wall_deadline))
            } else {
                Arc::new(StdinHitlApprover)
            }
        }
    }
}

/// Reconciles `outcome.verified` against the active lineage's final stop-gate pass (all
/// `EventPayload::VerificationResult` events emitted after the last `ModelResponse`,
/// `ExternalAgentOutput { is_final: true }`, or `UserInput`). Earlier retry turns that failed
/// and were subsequently fixed on a later turn do not affect the final outcome, whereas any
/// failing `VerificationResult` in the final stop-gate pass (such as `m08_clean_critic`
/// skipping/allowing stop at `--max-wall-secs` with `passed: false`) truthfully flips
/// `outcome.verified` to `false`.
pub(crate) async fn reconcile_final_stop_verification(
    event_log: &dyn EventLog,
    session: &dyn SessionState,
    outcome: &mut AgentRunOutcome,
) {
    if !outcome.verified {
        return;
    }
    let events = match outcome.head_event_id.as_ref() {
        Some(head) => event_log.lineage(head).await.unwrap_or_default(),
        None => match event_log.head().await.ok().flatten() {
            Some(head) => event_log.lineage(&head).await.unwrap_or_default(),
            None => event_log.all_events().await.unwrap_or_default(),
        },
    };
    let mut final_pass_failed = false;
    for ev in events.iter().rev() {
        match &ev.payload {
            EventPayload::VerificationResult { passed: false, .. } => {
                final_pass_failed = true;
            }
            EventPayload::ModelResponse { .. }
            | EventPayload::ExternalAgentOutput { is_final: true, .. }
            | EventPayload::UserInput { .. } => break,
            _ => {}
        }
    }
    if final_pass_failed {
        outcome.verified = false;
        let _ = session.set_status(qioqio_core::SessionStatus::Failed).await;
    }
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

#[cfg(test)]
mod resume_continue_tests {
    use super::*;
    use qioqio_core::ChatMessage;
    use qioqio_profiles::BlackboardBackend;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn suppress_initial_user_input_skips_first_user_input_only() {
        let dir = TempDirGuard::new("qioqio_rc_sess");
        let log_arc = Arc::new(JsonlTreeEventLog::open(dir.0.join("events.jsonl")).unwrap());
        let log: Arc<dyn EventLog> = log_arc.clone();
        let sid = SessionId::from_string("s-resume");
        let base: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let wrapped = SuppressInitialUserInputSession::new(base);
        let agent = AgentId::from_string("worker");
        wrapped
            .append_event(EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: String::new(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        wrapped
            .append_event(EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "continued".to_owned(),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    opaque_state: None,
                    finish_reason: qioqio_core::FinishReason::Stop,
                    usage: TokenUsage::default(),
                },
            ))
            .await
            .unwrap();
        wrapped
            .append_event(EventEnvelope::new(
                None,
                agent,
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "follow-up".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();

        let events = log.all_events().await.unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].payload, EventPayload::ModelResponse { .. }));
        assert!(matches!(
            &events[1].payload,
            EventPayload::UserInput { content, .. } if content == "follow-up"
        ));
    }

    #[tokio::test]
    async fn resume_continue_plugin_removes_empty_trailing_user_even_before_plugin_context() {
        let dir = TempDirGuard::new("qioqio_rc_plugin");
        let log: Arc<dyn EventLog> =
            Arc::new(JsonlTreeEventLog::open(dir.0.join("events.jsonl")).unwrap());
        let sid = SessionId::from_string("s-rc");
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let blackboard =
            open_blackboard_store(BlackboardBackend::default(), &dir.0.join("bb.db")).unwrap();
        let plugin = ResumeContinuePlugin::new();
        let ctx = PluginContext {
            session_id: sid,
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.0.clone(),
            work_dir: dir.0.clone(),
            session,
            event_log: log,
            blackboard,
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let mut msgs = vec![
            ChatMessage::user("prior user"),
            ChatMessage::assistant("prior assistant"),
            ChatMessage::user(""),
            ChatMessage::plugin_context("cli_harness_introspection", "<harness_hud />"),
        ];
        let mut mask = None;
        let mut hook_ctx = ModelHookContext {
            step: 0,
            static_system_prefix: "",
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "worker",
        };
        plugin.before_model(&ctx, &mut hook_ctx).await.unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].content, "prior user");
        assert_eq!(msgs[1].content, "prior assistant");
        assert_eq!(msgs[2].content, "<harness_hud />");

        // Step 2+ after tool call: HarnessEngine re-clones `messages` still holding empty User("").
        // ResumeContinuePlugin must strip it again on every step without `stripped_once`.
        let mut step2_msgs = vec![
            ChatMessage::user("prior user"),
            ChatMessage::assistant("prior assistant"),
            ChatMessage::user(""),
            ChatMessage::plugin_context("cli_harness_introspection", "<harness_hud />"),
            ChatMessage::assistant("calling read"),
            ChatMessage::tool("call-1".into(), "read", "ok"),
        ];
        let mut step2_mask = None;
        let mut step2_ctx = ModelHookContext {
            step: 1,
            static_system_prefix: "",
            messages: &mut step2_msgs,
            tools: &[],
            visible_tool_mask: &mut step2_mask,
            pinned_constraints: &[],
            role: "worker",
        };
        plugin.before_model(&ctx, &mut step2_ctx).await.unwrap();
        assert_eq!(step2_msgs.len(), 5);
        assert!(!step2_msgs.iter().any(|m| m.role == Role::User && m.content.is_empty()));
    }

    #[tokio::test]
    async fn reconcile_final_stop_verification_handles_retry_recovery_and_wall_skip() {
        use qioqio_core::{
            FinishReason, HookStage, InMemoryEventLog, RunTermination, SessionStatus, TaskId,
            TokenUsage,
        };

        // Case A: Turn 1 fails VerificationResult -> retry -> Turn 2 passes VerificationResult
        // => final outcome MUST stay `verified == true`.
        {
            let log = Arc::new(InMemoryEventLog::new());
            let sid = SessionId::from_string("sess-retry-pass");
            let aid = AgentId::from_string("reviewer");
            let sess = Arc::new(DefaultSessionState::new(
                sid,
                log.clone(),
                BudgetLimits::default(),
                Vec::new(),
            ));
            let ev1 = sess
                .append_event(EventEnvelope::new(
                    None,
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::ModelResponse {
                        model: "m".to_owned(),
                        content: "draft with bad citation".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    },
                ))
                .await
                .unwrap();
            let ev2 = sess
                .append_event(EventEnvelope::new(
                    Some(ev1),
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::VerificationResult {
                        verifier: "m08_clean_critic".to_owned(),
                        passed: false,
                        summary: "Broken citation".to_owned(),
                        diagnostics: vec!["Broken citation".to_owned()],
                    },
                ))
                .await
                .unwrap();
            let ev3 = sess
                .append_event(EventEnvelope::new(
                    Some(ev2),
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::HookDecision {
                        stage: HookStage::OnStop,
                        plugin_id: "m08_clean_critic".to_owned(),
                        decision: "retry".to_owned(),
                        reason: Some("fix citation".to_owned()),
                    },
                ))
                .await
                .unwrap();
            let ev4 = sess
                .append_event(EventEnvelope::new(
                    Some(ev3),
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::ModelResponse {
                        model: "m".to_owned(),
                        content: "fixed final report".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    },
                ))
                .await
                .unwrap();
            let ev5 = sess
                .append_event(EventEnvelope::new(
                    Some(ev4),
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::VerificationResult {
                        verifier: "m08_clean_critic".to_owned(),
                        passed: true,
                        summary: "Clean critic verification passed".to_owned(),
                        diagnostics: Vec::new(),
                    },
                ))
                .await
                .unwrap();

            let mut outcome = AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: aid,
                executor_kind: ExecutorKind::Native,
                final_output: "fixed final report".to_owned(),
                steps: 2,
                usage: TokenUsage::default(),
                head_event_id: Some(ev5),
                verified: true,
                termination: RunTermination::Completed,
            };
            reconcile_final_stop_verification(log.as_ref(), sess.as_ref(), &mut outcome).await;
            assert!(
                outcome.verified,
                "earlier failed verification fixed on final turn must keep verified=true"
            );
        }

        // Case B: Final turn emits VerificationResult { passed: false, summary: "...wall_budget_exhausted_skipping_critic..." }
        // while allowing stop (`HookDecision::Continue`) => top-level outcome MUST become `verified == false`.
        {
            let log = Arc::new(InMemoryEventLog::new());
            let sid = SessionId::from_string("sess-wall-skip");
            let aid = AgentId::from_string("reviewer");
            let sess = Arc::new(DefaultSessionState::new(
                sid,
                log.clone(),
                BudgetLimits::default(),
                Vec::new(),
            ));
            let ev1 = sess
                .append_event(EventEnvelope::new(
                    None,
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::ModelResponse {
                        model: "m".to_owned(),
                        content: "salvage report with broken citation".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    },
                ))
                .await
                .unwrap();
            let ev2 = sess
                .append_event(EventEnvelope::new(
                    Some(ev1),
                    aid.clone(),
                    ExecutorKind::Native,
                    EventPayload::VerificationResult {
                        verifier: "m08_clean_critic".to_owned(),
                        passed: false,
                        summary: "Clean critic skipped (wall_budget_exhausted_skipping_critic)"
                            .to_owned(),
                        diagnostics: vec![
                            "Broken citation".to_owned(),
                            "wall_budget_exhausted_skipping_critic".to_owned(),
                        ],
                    },
                ))
                .await
                .unwrap();

            let mut outcome = AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: aid,
                executor_kind: ExecutorKind::Native,
                final_output: "salvage report with broken citation".to_owned(),
                steps: 1,
                usage: TokenUsage::default(),
                head_event_id: Some(ev2),
                verified: true,
                termination: RunTermination::Completed,
            };
            reconcile_final_stop_verification(log.as_ref(), sess.as_ref(), &mut outcome).await;
            assert!(
                !outcome.verified,
                "final stop-gate failing VerificationResult must force outcome.verified=false"
            );
            assert_eq!(sess.status().await, SessionStatus::Failed);
        }
    }

    #[tokio::test]
    async fn headless_json_tty_and_expired_wall_hitl_approvers_fail_closed_without_blocking() {
        use qioqio_plugins::m10_safety_guard::ApprovalRequest;

        let req = ApprovalRequest {
            session_id: SessionId::from_string("sess-hitl"),
            agent_id: AgentId::from_string("reviewer"),
            tool_name: "bash_pty".to_owned(),
            arguments: json!({ "command": "rm -rf /tmp/scratch" }),
            reason: "destructive_write".to_owned(),
        };

        // Case A: headless --json on a TTY stdin must immediately fail closed without reading stdin.
        let tty_approver = select_run_hitl_approver(WorkModeArg::Act, true, true, None);
        let t0 = Instant::now();
        let resp = tty_approver.request_approval(req.clone()).await.unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "headless --json TTY HITL must return immediately, took {:?}",
            t0.elapsed()
        );
        assert!(!resp.approved);
        let note = resp.note.unwrap_or_default();
        assert!(
            note.contains("non-interactive --json mode cannot prompt for HITL approval"),
            "unexpected denial note: {note}"
        );

        // Case B: expired wall deadline fails closed immediately even on piped/interactive approver.
        let expired = Instant::now().checked_sub(Duration::from_secs(1));
        let deadline_approver = select_run_hitl_approver(WorkModeArg::Act, true, false, expired);
        let t1 = Instant::now();
        let resp_deadline = deadline_approver.request_approval(req).await.unwrap();
        assert!(t1.elapsed() < Duration::from_millis(200));
        assert!(!resp_deadline.approved);

        // Case C: `destructive_write` rm/rmdir/shred/truncate pattern is case-sensitive so
        // uppercase identifiers/banners do not false-positive while lowercase commands still match.
        let re = regex::Regex::new(r"\b(rm|rmdir|shred|truncate)\b").unwrap();
        assert!(
            !re.is_match("echo '=====RM _updateParams====='"),
            "uppercase RM banner must not match destructive_write"
        );
        for cmd in [
            "rm -rf /tmp/x",
            "rmdir empty_dir",
            "shred secret.key",
            "truncate -s 0 file.log",
        ] {
            assert!(re.is_match(cmd), "expected destructive_write to match `{cmd}`");
        }
    }

    #[tokio::test]
    async fn checkpoint_step_rollback_and_non_destructive_fork_resume_work_end_to_end() {
        use qioqio_core::{FinishReason, ToolCallId, ToolCallSpec};

        let dir = TempDirGuard::new("qioqio_ckpt_fork");
        let src_dir = dir.0.join("src_session");
        let dst_dir = dir.0.join("fork_session");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_log_path = src_dir.join("events.jsonl");
        let src_log = JsonlTreeEventLog::open_exclusive(
            &src_log_path,
            SessionOwnerInfo::current("test-src", None),
        )
        .unwrap();
        let agent = AgentId::from_string("planner");

        let e_user = src_log
            .append(EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "initial task".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        let e_step1_resp = src_log
            .append(EventEnvelope::new(
                Some(e_user),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: String::new(),
                    tool_calls: vec![ToolCallSpec {
                        call_id: ToolCallId::from("c1"),
                        name: "read".to_owned(),
                        arguments: json!({"path": "a.txt"}),
                        opaque_state: None,
                    }],
                    reasoning_content: None,
                    opaque_state: None,
                    finish_reason: FinishReason::ToolCalls,
                    usage: TokenUsage::default(),
                },
            ))
            .await
            .unwrap();
        let e_step1_tool = src_log
            .append(EventEnvelope::new(
                Some(e_step1_resp),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::from("c1"),
                    tool_name: "read".to_owned(),
                    output: qioqio_core::ToolOutput::ok("step1-ok"),
                    duration_ms: 5,
                },
            ))
            .await
            .unwrap();
        let e_step2_resp = src_log
            .append(EventEnvelope::new(
                Some(e_step1_tool.clone()),
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "bad step 2".to_owned(),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                    opaque_state: None,
                    finish_reason: FinishReason::Stop,
                    usage: TokenUsage::default(),
                },
            ))
            .await
            .unwrap();
        // Write an arbitrary plugin-owned sibling file in src_dir to verify generic rollback
        // stays plugin-agnostic and leaves plugin state management to each plugin itself.
        std::fs::write(src_dir.join("radix_state.json"), r#"{"stale":true}"#).unwrap();

        let all = src_log.all_events().await.unwrap();
        let lineage = src_log.lineage(&e_step2_resp).await.unwrap();
        let cps = crate::interactive::history::list_step_checkpoints(&lineage);
        assert_eq!(cps.len(), 2);
        assert_eq!(cps[0].step, 1);
        assert_eq!(cps[0].event_id, e_step1_tool, "step:1 must end at its closing ToolResult");
        assert_eq!(cps[1].step, 2);
        assert_eq!(cps[1].event_id, e_step2_resp);

        // Resolve step:1 and fork into a fresh destination log without mutating source head.
        let resolved =
            crate::interactive::history::resolve_checkpoint_target(&all, &lineage, "step:1")
                .unwrap();
        assert_eq!(resolved, e_step1_tool);

        let dst_log = JsonlTreeEventLog::open_exclusive(
            dst_dir.join("events.jsonl"),
            SessionOwnerInfo::current("test-dst", None),
        )
        .unwrap();
        let forked = crate::interactive::history::fork_lineage_prefix_to_log(
            &src_log,
            &resolved,
            &dst_log,
        )
        .await
        .unwrap();
        assert_eq!(forked.len(), 3, "fork must contain [UserInput, Step1Resp, Step1ToolResult]");
        assert_eq!(dst_log.head().await.unwrap(), Some(e_step1_tool.clone()));
        assert_eq!(
            src_log.head().await.unwrap(),
            Some(e_step2_resp),
            "non-destructive fork must leave source head untouched"
        );
        // Refuses to clobber non-empty destination log.
        assert!(
            crate::interactive::history::fork_lineage_prefix_to_log(&src_log, &resolved, &dst_log)
                .await
                .is_err()
        );

        // In-place `tree --rollback step:1` moves `.head` without touching plugin-owned files.
        drop(src_log);
        let tree_out = crate::wiring::exec_tree(crate::commands::TreeArgs {
            log: src_log_path.clone(),
            rollback: Some("step:1".to_owned()),
            steps: true,
            json: true,
        })
        .await
        .unwrap();
        assert_eq!(tree_out["head"], e_step1_tool.as_str());
        assert!(tree_out.get("archived_radix_state").is_none());
        assert!(
            src_dir.join("radix_state.json").exists(),
            "generic `tree --rollback` must not hardcode or mutate plugin-private state files"
        );
        assert_eq!(tree_out["checkpoints"].as_array().unwrap().len(), 1);
    }
}
