use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use qioqio_core::{
    AgentId, CoreError, CoreResult, DefaultSessionState, DefaultToolDispatcher, EventLog,
    EventPayload, ExecutorKind, ExecutorRegistry, HarnessEngine, JsonlTreeEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginContext, SessionId, SessionOwnerInfo, SessionState,
    SessionWriteLock, ToolDispatcher, estimate_input_tokens,
};
use qioqio_daemon::{
    AttachOptions, AttachTarget, ClientFrame, IpcEndpoint, ServerFrame, attach_session,
};
use serde::Serialize;

use crate::commands::CompactArgs;
use crate::interactive::history::{restore_session_from_log, validate_event_log_integrity};
use crate::policy::{SafetyObservingDispatcher, StdinHitlApprover};
use super::assembly::assemble_plugins_and_tools_with_handles;
use super::blackboard::{open_blackboard_store, resolve_blackboard_path};
use super::exec_run::engine_config_for_profile;
use super::llm::build_llm_for_role_with_guard;
use super::model_override::effective_active_model_for_role;
use super::plugin_configs::build_sandbox_provider;
use super::profile::{
    apply_env_profile_defaults, load_effective_profile_5layer, resolve_profiles_dir,
};

/// SSOT helper that wires (or clears) `M05`'s `SemanticCompactor` across `exec_run`,
/// interactive/daemon controllers, and headless `qioqio-harness compact`.
///
/// Always unwraps `PrefixStabilityGuard` (when present) so compaction's dedicated system prompt
/// and tool-less request never collide with the session's locked `(static_system_prefix, tools)`
/// baseline, and skips LLM synthesis when running against scripted mocks or `deterministic` mode.
pub(crate) fn attach_m05_semantic_compactor(
    m05: Option<&Arc<qioqio_plugins::m05_context_hygiene::ContextHygienePlugin>>,
    profile: &qioqio_profiles::ProfileConfig,
    role_name: &str,
    llm: &Arc<dyn LlmProvider>,
    guard: Option<&Arc<qioqio_llm::PrefixStabilityGuard>>,
    llm_trace: Option<&Arc<crate::policy::LlmTraceSink>>,
    is_mock: bool,
) {
    let Some(m05) = m05 else {
        return;
    };
    let m05_cfg = &profile.plugins.config.m05_context_hygiene;
    if is_mock
        || m05_cfg.compaction_strategy != qioqio_profiles::CompactionStrategy::HybridLlm
    {
        m05.set_semantic_compactor(None);
        return;
    }
    let unguarded = guard
        .map(|g| match llm_trace {
            Some(trace) => crate::policy::TracingLlmProvider::wrap(
                Arc::clone(g.inner()),
                "m05-compact",
                Arc::clone(trace),
            ),
            None => Arc::clone(g.inner()),
        })
        .unwrap_or_else(|| Arc::clone(llm));
    let model = effective_active_model_for_role(profile, role_name);
    let compactor = qioqio_plugins::m05_context_hygiene::SemanticCompactor::new(
        unguarded,
        model,
        m05_cfg.semantic_summary_timeout_secs,
    );
    m05.set_semantic_compactor(Some(compactor));
}

struct CompactOfflineLlm;

#[async_trait::async_trait]
impl LlmProvider for CompactOfflineLlm {
    fn provider_id(&self) -> &str {
        "compact-offline"
    }

    async fn complete(&self, _req: LlmRequest) -> CoreResult<LlmResponse> {
        Err(CoreError::InvalidState(
            "compact offline provider cannot execute model turns".to_owned(),
        ))
    }
}

/// Structured result emitted by `qioqio-harness compact [--json]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompactOutcome {
    pub compacted: bool,
    pub session_dir: PathBuf,
    pub log_path: PathBuf,
    pub checkpoint_event_id: Option<String>,
    pub pruned_up_to: Option<String>,
    pub summary: Option<String>,
    pub before_messages: usize,
    pub after_messages: usize,
    pub kept_messages_count: usize,
    pub before_estimated_tokens: u64,
    pub after_estimated_tokens: u64,
    pub reason: Option<String>,
    #[serde(default)]
    pub idempotent_replay: bool,
}

async fn route_compact_to_daemon(
    ipc_endpoint: &str,
    auth_token: Option<String>,
    target_tokens: Option<usize>,
    keep_recent: Option<usize>,
    request_id: Option<String>,
    session_dir: PathBuf,
    log_path: PathBuf,
) -> Result<CompactOutcome> {
    let endpoint = IpcEndpoint::from_target_string(ipc_endpoint);
    let mut attached = attach_session(
        AttachTarget::Ipc(endpoint),
        AttachOptions {
            subscribe_from_seq: u64::MAX,
            auth_token,
            ..AttachOptions::default()
        },
    )
    .await
    .map_err(|e| {
            anyhow::anyhow!(
                "failed routing compaction through active daemon at '{ipc_endpoint}': {e}"
            )
        })?;
    attached
        .send(&ClientFrame::Compact {
            target_tokens,
            keep_recent,
            request_id,
        })
        .await
        .map_err(|e| anyhow::anyhow!("failed sending compact frame to daemon: {e}"))?;

    let reply = tokio::time::timeout(Duration::from_secs(150), async {
        loop {
            match attached.recv().await {
                Ok(Some(ServerFrame::CompactResult(outcome))) => return Ok(outcome),
                Ok(Some(ServerFrame::Error { code, message })) => {
                    bail!("daemon rejected compaction ({code}): {message}");
                }
                Ok(Some(_)) => continue,
                Ok(None) => bail!("daemon closed IPC connection before compaction completed"),
                Err(err) => bail!("daemon IPC receive failed during compaction: {err}"),
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for daemon compaction result"))?;
    let _ = attached.detach().await;
    let out = reply?;
    Ok(CompactOutcome {
        compacted: out.compacted,
        session_dir,
        log_path,
        checkpoint_event_id: out.checkpoint_event_id,
        pruned_up_to: out.pruned_up_to,
        summary: out.summary,
        before_messages: out.before_messages,
        after_messages: out.after_messages,
        kept_messages_count: out.kept_messages_count,
        before_estimated_tokens: out.before_estimated_tokens,
        after_estimated_tokens: out.after_estimated_tokens,
        reason: out.reason,
        idempotent_replay: out.idempotent_replay,
    })
}

/// Executes authoritative L2 compaction against a persisted session event log without mutating
/// historical events (`events.jsonl` remains append-only; a `CompactionCheckpoint` is appended).
pub async fn exec_compact(args: CompactArgs) -> Result<CompactOutcome> {
    let log_path_raw = if let Some(log) = args.log.clone() {
        log
    } else if let Some(sdir) = args.session_dir.as_ref() {
        sdir.join("events.jsonl")
    } else {
        bail!("--session-dir or --log is required for compact");
    };
    if !log_path_raw.is_file() {
        bail!(
            "no session event log found at '{}'",
            log_path_raw.display()
        );
    }
    let log_path = qioqio_core::canonical_event_log_path(&log_path_raw, false)?;
    let session_dir = if let Some(sdir) = args.session_dir {
        std::fs::canonicalize(&sdir).unwrap_or(sdir)
    } else {
        log_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| anyhow::anyhow!("cannot derive session dir from '{}'", log_path.display()))?
    };

    // Acquire exclusive session write ownership BEFORE reading/restoring the event log.
    // If a live Daemon owns this session over IPC, delegate compaction to the Daemon instead
    // of bypassing it.
    let write_lock = match SessionWriteLock::try_acquire_detailed(
        &log_path,
        SessionOwnerInfo::current("cli-compact", None),
    ) {
        Ok(lock) => Arc::new(lock),
        Err(Ok(conflict)) => {
            if let Some(owner) = conflict.owner.as_ref()
                && owner.owner_kind == "daemon"
                && let Some(ep) = owner.ipc_endpoint.as_deref()
            {
                if owner.ipc_requires_auth && args.token.is_none() {
                    bail!(
                        "session is owned by an authenticated daemon (pid={}, ipc={ep}); pass --token / QIOQIO_DAEMON_TOKEN or run /compact via `qioqio-harness attach`",
                        owner.pid
                    );
                }
                return route_compact_to_daemon(
                    ep,
                    args.token,
                    args.target_tokens,
                    args.keep_recent,
                    args.request_id,
                    session_dir,
                    log_path,
                )
                .await;
            }
            return Err(conflict.into_core_error().into());
        }
        Err(Err(err)) => return Err(err.into()),
    };

    if !args.workdir.exists() {
        bail!("--workdir '{}' does not exist", args.workdir.display());
    }
    let workspace_root = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
    let profiles_dir = resolve_profiles_dir(None);
    let (loaded, has_overlays) = load_effective_profile_5layer(
        &profiles_dir,
        &workspace_root,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &[],
        None,
    )?;
    let mut profile = loaded.profile;
    let explicit_provider = args
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(provider) = explicit_provider {
        profile.model.provider = provider.to_owned();
    }
    let explicit_model = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(model) = explicit_model {
        let old_default = profile.model.default_model.clone();
        profile.model.default_model = model.to_owned();
        for binding in profile.roles.values_mut() {
            if binding.executor == qioqio_core::ExecutorKindTag::Native
                && (binding.model.is_none()
                    || binding.model.as_deref() == Some(old_default.as_str()))
            {
                binding.model = Some(model.to_owned());
            }
        }
        profile.model.fallback_models.clear();
    }
    let _ = apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        explicit_provider.is_some(),
        explicit_model.is_some(),
        false,
        args.offline,
    );
    if args.offline {
        profile
            .plugins
            .config
            .m05_context_hygiene
            .compaction_strategy = qioqio_profiles::CompactionStrategy::Deterministic;
    }
    let default_role = profile.scenario.default_role.clone();

    let event_log: Arc<dyn EventLog> =
        Arc::new(JsonlTreeEventLog::open_with_lock(&log_path, write_lock)?);
    validate_event_log_integrity(event_log.as_ref(), &log_path).await?;
    let session_id = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(SessionId::from_string)
        .unwrap_or_default();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        profile.safety.pinned_constraints.clone(),
    ));

    let restored = restore_session_from_log(
        event_log.as_ref(),
        session.as_ref(),
        &profile.scenario.id,
        &default_role,
        &profile.model.default_model,
    )
    .await?;
    let mut msgs = restored.active_history;
    let before_messages = msgs.len();
    let before_estimated_tokens = if msgs.is_empty() {
        0
    } else {
        estimate_input_tokens("", &msgs, std::iter::empty())
    };
    if msgs.is_empty() {
        return Ok(CompactOutcome {
            compacted: false,
            session_dir,
            log_path,
            checkpoint_event_id: None,
            pruned_up_to: None,
            summary: None,
            before_messages,
            after_messages: 0,
            kept_messages_count: 0,
            before_estimated_tokens,
            after_estimated_tokens: 0,
            reason: Some("Nothing to compact (active history is empty).".to_owned()),
            idempotent_replay: false,
        });
    }

    let bb_backend = profile.plugins.config.m04_state_blackboard.backend;
    let raw_bb = resolve_blackboard_path(None, &session_dir, bb_backend);
    let blackboard = open_blackboard_store(bb_backend, &raw_bb)?;
    let (sandbox_provider, merge_queue) = build_sandbox_provider(&profile, &workspace_root);
    let executor_registry = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);
    let assembled = assemble_plugins_and_tools_with_handles(
        &profile,
        &workspace_root,
        Arc::clone(&session),
        Arc::clone(&blackboard),
        sandbox_provider.clone(),
        merge_queue,
        executor_registry,
        None,
        None,
        Vec::new(),
        None,
        hitl,
        false,
        true,
        None,
        None,
        None,
        Some(&session_dir),
    )?;

    if !args.offline
        && profile
            .plugins
            .config
            .m05_context_hygiene
            .compaction_strategy
            == qioqio_profiles::CompactionStrategy::HybridLlm
    {
        match build_llm_for_role_with_guard(&profile, &default_role, None) {
            Ok((llm, guard)) => {
                attach_m05_semantic_compactor(
                    assembled.context_hygiene.as_ref(),
                    &profile,
                    &default_role,
                    &llm,
                    guard.as_ref(),
                    None,
                    false,
                );
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "compact: live LLM unavailable; falling back to deterministic compaction"
                );
            }
        }
    }

    let mut engine_config = engine_config_for_profile(&profile);
    if let Some(target) = args.target_tokens {
        engine_config.compaction_target_tokens = target.max(1);
    }
    if let Some(keep_recent) = args.keep_recent {
        engine_config.compaction_keep_recent = keep_recent;
    }
    let keep_recent = engine_config.compaction_keep_recent;

    let dispatcher: Arc<dyn ToolDispatcher> = Arc::new(SafetyObservingDispatcher::new(
        Arc::new(DefaultToolDispatcher),
        Arc::clone(&session),
    ));
    let engine = HarnessEngine::new(
        Arc::new(CompactOfflineLlm),
        Arc::clone(&assembled.plugins),
        Arc::clone(&assembled.tool_registry),
        dispatcher,
    )
    .with_config(engine_config);

    let plugin_ctx = PluginContext {
        session_id,
        agent_id: AgentId::from_string(default_role),
        executor_kind: ExecutorKind::Native,
        workspace_root: workspace_root.clone(),
        work_dir: workspace_root,
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard,
        sandbox: sandbox_provider,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let (ckpt_id_opt, idempotent_replay) = engine
        .compact_messages_with_request_id(
            &plugin_ctx,
            session.as_ref(),
            &mut msgs,
            args.request_id.clone(),
        )
        .await?;

    let Some(ckpt_id) = ckpt_id_opt else {
        return Ok(CompactOutcome {
            compacted: false,
            session_dir,
            log_path,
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

    if !idempotent_replay {
        let head_after = event_log.head().await?;
        if head_after.as_ref() != Some(&ckpt_id) {
            bail!(
                "compaction checkpoint '{}' was not committed as active head (head={:?})",
                ckpt_id,
                head_after
            );
        }
    }

    let mut summary = None;
    let mut pruned_up_to = None;
    let mut kept_messages_count = 0usize;
    if let Some(ev) = event_log.get(&ckpt_id).await?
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

    let after_messages = msgs.len();
    let after_estimated_tokens = if msgs.is_empty() {
        0
    } else {
        estimate_input_tokens("", &msgs, std::iter::empty())
    };
    Ok(CompactOutcome {
        compacted: true,
        session_dir,
        log_path,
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
