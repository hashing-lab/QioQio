use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::{Result, bail};
use qioqio_core::{
    DefaultSessionState, EventEnvelope, EventLog, EventPayload, JsonlTreeEventLog, SessionId,
    SessionState,
};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, SessionMetrics, build_transcript_from_lineage,
    resolve_resume_paths, restore_session_from_log, validate_event_log_integrity,
};
use crate::interactive::rewind::{build_rewind_timeline, ensure_session_dir_git_excluded, load_turn_snapshots};
use crate::policy::EventEnrichingSession;
use crate::wiring::{build_m06_sandbox_config, open_blackboard_store, resolve_blackboard_path};

/// Metadata summary for a discovered historical session on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub dir: PathBuf,
    pub timestamp: String,
    pub first_prompt: String,
    pub step_count: usize,
    pub modified_epoch_ms: u128,
    pub is_current: bool,
}

fn summarize_session_dir(dir: &Path, is_current: bool) -> Option<SessionSummary> {
    let log_path = dir.join("events.jsonl");
    if !log_path.is_file() {
        return None;
    }
    let modified_epoch_ms = std::fs::metadata(&log_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());

    let raw = std::fs::read_to_string(&log_path).unwrap_or_default();
    let mut timestamp = String::new();
    let mut first_prompt = String::new();
    let mut step_count = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<EventEnvelope>(trimmed) else {
            continue;
        };
        if timestamp.is_empty() {
            timestamp = ev.timestamp.format("%Y-%m-%d %H:%M:%S").to_string();
        }
        match ev.payload {
            EventPayload::UserInput { content, .. } if first_prompt.is_empty() => {
                let compact: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut preview: String = compact.chars().take(60).collect();
                if compact.chars().count() > 60 {
                    preview.push_str("...");
                }
                first_prompt = preview;
            }
            EventPayload::ModelResponse { .. } => {
                step_count = step_count.saturating_add(1);
            }
            _ => {}
        }
    }

    if first_prompt.is_empty() {
        first_prompt = "(empty session)".to_owned();
    }
    if timestamp.is_empty() {
        timestamp = "unknown".to_owned();
    }
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session")
        .to_owned();

    Some(SessionSummary {
        id,
        dir: dir.to_path_buf(),
        timestamp,
        first_prompt,
        step_count,
        modified_epoch_ms,
        is_current,
    })
}

/// Collects deduplicated session root directories (`<qioqio_home>/sessions`,
/// `<workdir>/.qioqio/sessions`, and `current_session_dir.parent()`).
pub fn session_discovery_roots(
    workdir: &Path,
    current_session_dir: &Path,
    qioqio_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut push_unique = |cand: PathBuf| {
        let canon = std::fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
        if !roots.iter().any(|r: &PathBuf| {
            std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()) == canon
        }) {
            roots.push(cand);
        }
    };
    if let Some(home) = qioqio_home {
        push_unique(home.join("sessions"));
    }
    push_unique(workdir.join(".qioqio").join("sessions"));
    if let Some(parent) = current_session_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        push_unique(parent.to_path_buf());
    }
    roots
}

/// Discovers persisted sessions under `<workdir>/.qioqio/sessions/*` and sibling session dirs,
/// sorting non-current sessions first by modification time descending.
pub fn discover_sessions(workdir: &Path, current_session_dir: &Path) -> Vec<SessionSummary> {
    discover_sessions_with_home(workdir, current_session_dir, None)
}

/// Discovers persisted sessions across `<qioqio_home>/sessions/*`, `<workdir>/.qioqio/sessions/*`,
/// and `current_session_dir.parent()`.
pub fn discover_sessions_with_home(
    workdir: &Path,
    current_session_dir: &Path,
    qioqio_home: Option<&Path>,
) -> Vec<SessionSummary> {
    let roots = session_discovery_roots(workdir, current_session_dir, qioqio_home);

    let canon_cur =
        std::fs::canonicalize(current_session_dir).unwrap_or_else(|_| current_session_dir.to_path_buf());
    let mut seen_dirs = BTreeSet::new();
    let mut summaries = Vec::new();

    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if !seen_dirs.insert(canon.clone()) {
                continue;
            }
            let is_current = canon == canon_cur;
            if let Some(summary) = summarize_session_dir(&canon, is_current) {
                summaries.push(summary);
            }
        }
    }

    summaries.sort_by(|a, b| {
        a.is_current
            .cmp(&b.is_current)
            .then_with(|| b.modified_epoch_ms.cmp(&a.modified_epoch_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    summaries
}

/// Formats session summaries for `--ui plain` `/resume` interactive selection.
pub fn format_session_picker_plain(sessions: &[SessionSummary], locale: Locale) -> String {
    if sessions.is_empty() {
        return tr(locale, TextKey::ResumeNoSessions).to_owned();
    }
    let mut out = String::new();
    let header = match locale {
        Locale::EnUs => "Available sessions (/resume):",
        Locale::ZhCn => "可恢复的历史会话 (/resume):",
    };
    let _ = writeln!(out, "{header}");
    for (idx, sess) in sessions.iter().enumerate() {
        let cur_tag = if sess.is_current { " (current)" } else { "" };
        let _ = writeln!(
            out,
            "  [{}] {} | {} | {} steps{} | \"{}\"",
            idx + 1,
            sess.id,
            sess.timestamp,
            sess.step_count,
            cur_tag,
            sess.first_prompt
        );
    }
    out.trim_end().to_owned()
}

/// Resolves `/resume <id_or_path>` into a concrete session directory containing `events.jsonl`.
pub fn resolve_resume_target(
    workdir: &Path,
    current_session_dir: &Path,
    raw_target: &str,
    locale: Locale,
) -> Result<PathBuf> {
    resolve_resume_target_with_home(workdir, current_session_dir, None, raw_target, locale)
}

/// Resolves `/resume <id_or_path>` searching `<qioqio_home>/sessions`, `<workdir>/.qioqio/sessions`,
/// and `current_session_dir.parent()`.
pub fn resolve_resume_target_with_home(
    workdir: &Path,
    current_session_dir: &Path,
    qioqio_home: Option<&Path>,
    raw_target: &str,
    locale: Locale,
) -> Result<PathBuf> {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        bail!("{} ''", tr(locale, TextKey::ResumeNotFoundPrefix));
    }
    let as_path = Path::new(trimmed);
    if as_path.exists() {
        let resolved = if as_path.is_dir() && as_path.join("events.jsonl").is_file() {
            as_path.to_path_buf()
        } else if as_path.is_file() {
            as_path.parent().unwrap_or(as_path).to_path_buf()
        } else {
            bail!("{} '{trimmed}'", tr(locale, TextKey::ResumeNotFoundPrefix));
        };
        return Ok(std::fs::canonicalize(&resolved).unwrap_or(resolved));
    }

    let sessions = discover_sessions_with_home(workdir, current_session_dir, qioqio_home);
    if let Some(exact) = sessions.iter().find(|s| s.id == trimmed) {
        return Ok(exact.dir.clone());
    }
    let prefix_matches: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| s.id.starts_with(trimmed))
        .collect();
    match prefix_matches.len() {
        1 => Ok(prefix_matches[0].dir.clone()),
        _ => bail!("{} '{trimmed}'", tr(locale, TextKey::ResumeNotFoundPrefix)),
    }
}

/// Switches `ActorState` to a brand new empty session (preserving prior sessions on disk).
pub(in crate::interactive) async fn switch_to_new_session(
    state: &mut crate::interactive::controller::ActorState,
) -> Result<(String, Vec<crate::interactive::history::TranscriptEntry>, SessionMetrics)> {
    let _ = state.persistent_sandbox.teardown_session(false).await;
    let new_id = SessionId::new();
    let raw_dir = state
        .workdir
        .join(".qioqio")
        .join("sessions")
        .join(new_id.as_str());
    std::fs::create_dir_all(&raw_dir)?;
    let session_dir = std::fs::canonicalize(&raw_dir).unwrap_or(raw_dir);
    let log_path = session_dir.join("events.jsonl");
    let bb_path = resolve_blackboard_path(None, &session_dir, state.bb_backend);

    rebind_actor_session(state, new_id, session_dir, log_path, bb_path, false).await?;
    let notice = tr(state.locale, TextKey::NewSessionStarted).to_owned();
    Ok((notice, Vec::new(), state.metrics.clone()))
}

/// Switches `ActorState` to an existing session directory and restores its history/metrics/snapshots.
pub(in crate::interactive) async fn switch_to_resumed_session(
    state: &mut crate::interactive::controller::ActorState,
    target: &str,
) -> Result<(String, Vec<crate::interactive::history::TranscriptEntry>, SessionMetrics)> {
    let resolved_dir = resolve_resume_target_with_home(
        &state.workdir,
        &state.session_dir,
        Some(&state.qioqio_home),
        target,
        state.locale,
    )?;
    let rp = resolve_resume_paths(&resolved_dir, None, state.bb_backend)?;
    let _ = state.persistent_sandbox.teardown_session(false).await;
    let new_id = SessionId::new();
    rebind_actor_session(state, new_id, rp.session_dir, rp.log_path, rp.bb_path, true).await?;

    let head = state.base_ctx.event_log.head().await?;
    let lineage = match &head {
        Some(hid) => state.base_ctx.event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let transcript = build_transcript_from_lineage(&lineage);
    let dir_name = state
        .session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session");
    let notice = format!(
        "Resumed session '{dir_name}' (steps={}, head={}).",
        state.metrics.step_count,
        state.metrics.head_event_id.as_deref().unwrap_or("<none>")
    );
    Ok((notice, transcript, state.metrics.clone()))
}

async fn rebind_actor_session(
    state: &mut crate::interactive::controller::ActorState,
    session_id: SessionId,
    session_dir: PathBuf,
    log_path: PathBuf,
    bb_path: PathBuf,
    restore_existing: bool,
) -> Result<()> {
    ensure_session_dir_git_excluded(&state.workdir, &session_dir);
    let event_log: Arc<dyn EventLog> = Arc::new(JsonlTreeEventLog::open(&log_path)?);
    if restore_existing {
        validate_event_log_integrity(event_log.as_ref(), &log_path).await?;
    }
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        state.profile.safety.budget.to_budget_limits(),
        state.profile.safety.pinned_constraints.clone(),
    ));

    let (history, metrics, turn_index, timeline) = if restore_existing {
        let r = restore_session_from_log(
            event_log.as_ref(),
            base_session.as_ref(),
            &state.profile.scenario.id,
            &state.effective_default_role,
            &state.default_model,
        )
        .await?;
        let snaps = load_turn_snapshots(&session_dir);
        let lineage = match &r.head_event_id {
            Some(hid) => event_log.lineage(hid).await?,
            None => Vec::new(),
        };
        let tl = build_rewind_timeline(&lineage, &snaps);
        state.turn_snapshots = snaps;
        (r.active_history, r.metrics, tl.len(), tl)
    } else {
        state.turn_snapshots.clear();
        let m = SessionMetrics {
            profile_id: state.profile.scenario.id.clone(),
            role: state.effective_default_role.clone(),
            model: state.default_model.clone(),
            ..SessionMetrics::default()
        };
        (Vec::new(), m, 0usize, Vec::new())
    };

    let secrets = state.secret_redactor.snapshot_literals();
    let enriching_session = Arc::new(
        EventEnrichingSession::new(
            base_session,
            &state.profile,
            &state.effective_default_role,
            secrets,
        )
        .with_event_observer(state.obs_tx.clone()),
    );
    let session: Arc<dyn SessionState> = Arc::clone(&enriching_session) as Arc<dyn SessionState>;
    let blackboard = open_blackboard_store(state.bb_backend, &bb_path)?;
    let persistent_sandbox = Arc::new(
        PersistentSandboxPlugin::new(
            build_m06_sandbox_config(&state.profile, &state.workdir, false),
            state.base_ctx.sandbox.clone(),
            state.merge_queue.clone(),
        )
        .with_proxy_observer(state.proxy_source.clone(), state.proxy_reg_tx.clone()),
    );
    let history_plugin = Arc::new(
        InteractiveHistoryPlugin::new(history)
            .with_project_memory(state.workdir.clone(), Arc::clone(&state.shared_untrusted)),
    );

    qioqio_tools::explicit_read_grants::clear_session_read_grants(&state.session_id);
    state.session_id = session_id.clone();
    state.session_dir = session_dir;
    state.bb_path = bb_path.clone();
    state.enriching_session = enriching_session;
    state.history_plugin = history_plugin;
    state.persistent_sandbox = persistent_sandbox;
    state.active_proxy = None;
    state.active_proxy_rx = None;
    state.last_m10_block = None;
    state.last_turn_verified = None;
    state.metrics = metrics;
    state.turn_index = turn_index;
    state.pending_bang_outputs.clear();
    state.turn_started_at = None;
    state.hud.lanes.clear();
    state.hud.focused_lane = None;
    state.hud.agent_streams.clear();
    state.hud.last_input_tokens = 0;
    state.active_team_roles.clear();

    state.base_ctx.session_id = session_id;
    state.base_ctx.session = session;
    state.base_ctx.event_log = event_log;
    state.base_ctx.blackboard = blackboard;
    state.base_ctx.blackboard_path = Some(bb_path.clone());
    state
        .base_ctx
        .env
        .insert("QIOQIO_BLACKBOARD_PATH".to_owned(), bb_path.display().to_string());

    state.plan_plugin.set_active(false);
    let _ = state.lease_manager.revoke_all().await;
    if state.interaction_mode == crate::interactive::mode_switch::InteractionMode::PlanMode {
        state.interaction_mode = state.pre_plan_mode.clone();
    }
    state.sync_shared_mode();
    state.turn05_attempted = restore_existing;
    state.turn05_snapshot = None;
    state.mode_manually_selected = false;

    state.sync_metrics_snapshot();
    state
        .rebuild_runtime_handles(true, true, false, true, true)
        .await?;
    state.emit(crate::interactive::controller::ControllerEvent::Turn05AutoSwitched(None));
    state.emit_mode_changed();
    state.refresh_hud_from_blackboard().await;
    state.emit_hud_updated();
    state.emit(crate::interactive::controller::ControllerEvent::RewindTimelineUpdated(timeline));
    Ok(())
}
