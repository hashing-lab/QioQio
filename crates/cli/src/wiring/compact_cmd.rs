use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_core::{
    AgentId, CoreError, CoreResult, DefaultSessionState, DefaultToolDispatcher, EventLog,
    EventPayload, ExecutorKind, ExecutorRegistry, HarnessEngine, JsonlTreeEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginContext, SessionId, SessionState, ToolDispatcher,
    estimate_input_tokens,
};
use serde::Serialize;

use crate::commands::CompactArgs;
use crate::interactive::history::{restore_session_from_log, validate_event_log_integrity};
use crate::policy::{SafetyObservingDispatcher, StdinHitlApprover};
use super::assembly::assemble_plugins_and_tools_with_handles;
use super::blackboard::{open_blackboard_store, resolve_blackboard_path};
use super::exec_run::engine_config_for_profile;
use super::plugin_configs::build_sandbox_provider;
use super::profile::{load_effective_profile_5layer, resolve_profiles_dir};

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
    let log_path = std::fs::canonicalize(&log_path_raw).unwrap_or(log_path_raw);
    let session_dir = if let Some(sdir) = args.session_dir {
        std::fs::canonicalize(&sdir).unwrap_or(sdir)
    } else {
        log_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| anyhow::anyhow!("cannot derive session dir from '{}'", log_path.display()))?
    };

    if !args.workdir.exists() {
        bail!("--workdir '{}' does not exist", args.workdir.display());
    }
    let workspace_root = std::fs::canonicalize(&args.workdir).unwrap_or_else(|_| args.workdir.clone());
    let profiles_dir = resolve_profiles_dir(None);
    let (loaded, _has_overlays) = load_effective_profile_5layer(
        &profiles_dir,
        &workspace_root,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &[],
        None,
    )?;
    let profile = loaded.profile;
    let default_role = profile.scenario.default_role.clone();

    let event_log: Arc<dyn EventLog> = Arc::new(JsonlTreeEventLog::open(&log_path)?);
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
        });
    }

    let head_before = event_log.head().await?;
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
    )?;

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
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs)
        .await?;

    let head_after = event_log.head().await?;
    if head_after == head_before {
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
        });
    }

    let ckpt_id = head_after.as_ref().map(|e| e.as_str().to_owned());
    let mut summary = None;
    let mut pruned_up_to = None;
    let mut kept_messages_count = 0usize;
    if let Some(ref hid) = head_after {
        for ev in event_log.lineage(hid).await? {
            if &ev.id == hid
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
                break;
            }
        }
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
        checkpoint_event_id: ckpt_id,
        pruned_up_to,
        summary,
        before_messages,
        after_messages,
        kept_messages_count,
        before_estimated_tokens,
        after_estimated_tokens,
        reason: None,
    })
}
