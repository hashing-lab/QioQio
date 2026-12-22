use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::{Result, bail};
use qioqio_core::{
    DefaultSessionState, EventEnvelope, EventLog, EventPayload, JsonlTreeEventLog, SessionId,
    SessionOwnerInfo, SessionState, canonical_lock_path,
};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, SessionMetrics, build_transcript_from_lineage,
    resolve_resume_paths, restore_session_from_log, validate_event_log_integrity,
};
use crate::interactive::rewind::{build_rewind_timeline, ensure_session_dir_git_excluded, load_turn_snapshots};
use crate::interactive::stream_session::ObservedSession;
use crate::policy::EventEnrichingSession;
use crate::wiring::{build_m06_sandbox_config, open_blackboard_store, resolve_blackboard_path};

/// Optional sidecar metadata persisted at `<session_dir>/session.meta.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

const SESSION_META_FILE: &str = "session.meta.json";

/// Reads `<session_dir>/session.meta.json` if present, defaulting on missing/corrupt files.
pub fn read_session_metadata(session_dir: &Path) -> SessionMetadata {
    let path = session_dir.join(SESSION_META_FILE);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<SessionMetadata>(&raw).ok())
        .unwrap_or_default()
}

/// Persists `<session_dir>/session.meta.json` atomically.
pub fn write_session_metadata(session_dir: &Path, meta: &SessionMetadata) -> Result<()> {
    std::fs::create_dir_all(session_dir)?;
    let path = session_dir.join(SESSION_META_FILE);
    let tmp = session_dir.join(format!(".{SESSION_META_FILE}.tmp"));
    let body = serde_json::to_string_pretty(meta)?;
    std::fs::write(&tmp, format!("{body}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Metadata summary for a discovered historical session on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub title: Option<String>,
    pub archived: bool,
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

    let meta = read_session_metadata(dir);
    Some(SessionSummary {
        id,
        title: meta.title,
        archived: meta.archived,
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
        let title_tag = sess
            .title
            .as_deref()
            .map(|t| format!(" [{t}]"))
            .unwrap_or_default();
        let arch_tag = if sess.archived { " [archived]" } else { "" };
        let _ = writeln!(
            out,
            "  [{}] {}{}{} | {} | {} steps{} | \"{}\"",
            idx + 1,
            sess.id,
            title_tag,
            arch_tag,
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
    if trimmed.eq_ignore_ascii_case("last") || trimmed.eq_ignore_ascii_case("--last") {
        if let Some(latest) = sessions.iter().find(|s| !s.is_current && !s.archived)
            .or_else(|| sessions.iter().find(|s| !s.archived))
            .or_else(|| sessions.first())
        {
            return Ok(latest.dir.clone());
        }
        bail!("{}", tr(locale, TextKey::ResumeNoSessions));
    }
    if let Some(exact) = sessions.iter().find(|s| {
        s.id == trimmed
            || s.title
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(trimmed))
    }) {
        return Ok(exact.dir.clone());
    }
    let prefix_matches: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| {
            s.id.starts_with(trimmed)
                || s.title
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().starts_with(&trimmed.to_ascii_lowercase()))
        })
        .collect();
    match prefix_matches.len() {
        1 => Ok(prefix_matches[0].dir.clone()),
        _ => bail!("{} '{trimmed}'", tr(locale, TextKey::ResumeNotFoundPrefix)),
    }
}

/// Resolves the most recently modified non-archived session on disk for CLI `--last`.
pub fn resolve_latest_session(
    workdir: &Path,
    qioqio_home: Option<&Path>,
) -> Result<SessionSummary> {
    let dummy_cur = workdir.join(".qioqio").join("sessions").join("__none__");
    let sessions = discover_sessions_with_home(workdir, &dummy_cur, qioqio_home);
    sessions
        .into_iter()
        .find(|s| !s.archived)
        .ok_or_else(|| anyhow::anyhow!("no saved sessions found for {}", workdir.display()))
}

/// Result of forking an existing session directory into an independent sibling copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkedSession {
    pub id: String,
    pub parent_id: String,
    pub dir: PathBuf,
    pub title: Option<String>,
}

/// Clones `source_dir` (`events.jsonl`, `.head`, `turn_snapshots.json`) into a
/// new independent sibling session directory under `<workdir>/.qioqio/sessions/<new_id>`,
/// leaving the parent session completely untouched.
pub fn fork_session_dir(
    source_dir: &Path,
    workdir: &Path,
    label: Option<&str>,
) -> Result<ForkedSession> {
    let parent_id = source_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("parent")
        .to_owned();
    let new_id = SessionId::new();
    let raw_dir = workdir
        .join(".qioqio")
        .join("sessions")
        .join(new_id.as_str());
    std::fs::create_dir_all(&raw_dir)?;
    let dest_dir = std::fs::canonicalize(&raw_dir).unwrap_or(raw_dir);
    ensure_session_dir_git_excluded(workdir, &dest_dir);

    let src_log = source_dir.join("events.jsonl");
    let dst_log = dest_dir.join("events.jsonl");
    if src_log.is_file() {
        std::fs::copy(&src_log, &dst_log)?;
    } else {
        std::fs::write(&dst_log, "")?;
    }
    for sidecar in [".head", "events.jsonl.head", "turn_snapshots.json"] {
        let src = source_dir.join(sidecar);
        if src.is_file() {
            let _ = std::fs::copy(&src, dest_dir.join(sidecar));
        }
    }

    let clean_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let now_secs = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let meta = SessionMetadata {
        title: clean_label.clone(),
        archived: false,
        parent_session_id: Some(parent_id.clone()),
        created_at: Some(now_secs.to_string()),
    };
    write_session_metadata(&dest_dir, &meta)?;

    Ok(ForkedSession {
        id: new_id.as_str().to_owned(),
        parent_id,
        dir: dest_dir,
        title: clean_label,
    })
}

/// Forks the active interactive session into a new sibling session and rebinds
/// `ActorState` to the fork while keeping the parent session untouched on disk.
pub(in crate::interactive) async fn switch_to_forked_session(
    state: &mut crate::interactive::controller::ActorState,
    label: Option<&str>,
) -> Result<(String, Vec<crate::interactive::history::TranscriptEntry>, SessionMetrics)> {
    let forked = fork_session_dir(&state.session_dir, &state.workdir, label)?;
    let rp = resolve_resume_paths(&forked.dir, None, state.bb_backend)?;
    let _ = state.persistent_sandbox.teardown_session(false).await;
    let new_id = SessionId::from_string(forked.id.clone());
    rebind_actor_session(state, new_id, rp.session_dir, rp.log_path, rp.bb_path, true).await?;

    let head = state.base_ctx.event_log.head().await?;
    let lineage = match &head {
        Some(hid) => state.base_ctx.event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let transcript = build_transcript_from_lineage(&lineage);
    let title_suffix = forked
        .title
        .as_deref()
        .map(|t| format!(" \"{t}\""))
        .unwrap_or_default();
    let notice = format!(
        "⑂ Forked session '{}'{title_suffix} from '{}' (steps={}, head={}).",
        forked.id,
        forked.parent_id,
        state.metrics.step_count,
        state.metrics.head_event_id.as_deref().unwrap_or("<none>")
    );
    Ok((notice, transcript, state.metrics.clone()))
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
    let target_lock_path = canonical_lock_path(&log_path)?;
    let existing_lock = state.shared_write_lock.read().ok().and_then(|g| g.clone());
    let (concrete_log, previous_lock_to_release) = match existing_lock {
        Some(ref cur) if cur.is_held() && cur.lock_path() == target_lock_path => (
            JsonlTreeEventLog::open_with_lock(&log_path, Arc::clone(cur))?,
            None,
        ),
        other => (
            JsonlTreeEventLog::open_exclusive(
                &log_path,
                SessionOwnerInfo::current("cli-interactive", Some(session_id.as_str())),
            )?,
            other,
        ),
    };
    let new_lock = concrete_log.write_lock().cloned();
    let event_log: Arc<dyn EventLog> = Arc::new(concrete_log);
    if restore_existing {
        validate_event_log_integrity(event_log.as_ref(), &log_path).await?;
    }
    let cli_settings = if state.cli_settings.is_some() {
        Some(super::hosted_state::HostedSessionState::open_cli(
            &session_dir, &state.profile.scenario.id, state.explicit_profile,
        )?)
    } else {
        None
    };
    let saved = cli_settings.as_ref().map(super::hosted_state::HostedSessionState::snapshot).transpose()?;
    let mut profile = state.profile.clone();
    if let Some(saved) = &saved
        && saved.scenario != profile.scenario.id
    {
        super::mode_switch::apply_scenario_overlay_preserving_prefix(&mut profile, &saved.scenario);
    }
    let (bb_path, bb_backend) = restore_existing
        .then(|| crate::wiring::blackboard::existing_session_blackboard(&session_dir, &bb_path))
        .flatten()
        .unwrap_or((bb_path, state.bb_backend));
    profile.plugins.config.m04_state_blackboard.backend = bb_backend;
    let effective_role = super::turn_exec::resolve_effective_default_role(&profile, state.mock_script.as_ref());
    let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        profile.safety.pinned_constraints.clone(),
    ));

    let (history, metrics, turn_index, timeline) = if restore_existing {
        let r = restore_session_from_log(
            event_log.as_ref(),
            base_session.as_ref(),
            &profile.scenario.id,
            &effective_role,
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
            profile_id: profile.scenario.id.clone(),
            role: effective_role.clone(),
            model: state.default_model.clone(),
            ..SessionMetrics::default()
        };
        (Vec::new(), m, 0usize, Vec::new())
    };

    let secrets = state.secret_redactor.snapshot_literals();
    let enriching_session = Arc::new(
        EventEnrichingSession::new(
            base_session,
            &profile,
            &effective_role,
            secrets,
        ),
    );
    let session: Arc<dyn SessionState> = Arc::new(ObservedSession::new(
        enriching_session.clone(),
        state.obs_tx.clone(),
    ));
    let blackboard = open_blackboard_store(bb_backend, &bb_path)?;
    let persistent_sandbox = Arc::new(
        PersistentSandboxPlugin::new(
            build_m06_sandbox_config(&profile, &state.workdir, false),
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
    if let Some(saved) = &saved {
        qioqio_tools::explicit_read_grants::grant_session_read_paths(
            &session_id, saved.read_grants.iter().cloned(),
        );
        state.scenario_switch.set_user_locked(saved.locked);
    }
    state.cli_settings = cli_settings;
    state.profile = profile;
    state.effective_default_role = effective_role;
    state.bb_backend = bb_backend;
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
    if let Ok(mut lock_slot) = state.shared_write_lock.write() {
        *lock_slot = new_lock;
    }
    if let Some(prev_lock) = previous_lock_to_release {
        prev_lock.release();
    }
    state.base_ctx.blackboard = blackboard;
    state.base_ctx.blackboard_path = Some(bb_path.clone());
    state
        .base_ctx
        .env
        .insert("QIOQIO_BLACKBOARD_PATH".to_owned(), bb_path.display().to_string());

    let _ = state.lease_manager.revoke_all().await;
    use super::mode_switch::InteractionMode;
    let fallback = InteractionMode::from_scenario_id(&state.profile.scenario.id);
    state.interaction_mode = saved.as_ref().and_then(|settings| settings.mode.as_deref())
        .and_then(InteractionMode::parse).unwrap_or_else(|| fallback.clone());
    state.pre_plan_mode = saved.as_ref().and_then(|settings| settings.pre_plan_mode.as_deref())
        .and_then(InteractionMode::parse).unwrap_or(fallback);
    state.plan_plugin.set_active(state.interaction_mode == InteractionMode::PlanMode);
    state.sync_shared_mode();
    state.turn05_attempted = restore_existing;
    state.turn05_snapshot = None;
    state.mode_manually_selected = false;

    state.sync_metrics_snapshot();
    state
        .rebuild_runtime_handles(true, true, false, true, true)
        .await?;
    state.telemetry.set_work_mode(state.interaction_mode.to_work_mode().as_str());
    state.emit(crate::interactive::controller::ControllerEvent::Turn05AutoSwitched(None));
    state.emit_mode_changed();
    state.refresh_hud_from_blackboard().await;
    state.emit_hud_updated();
    state.emit(crate::interactive::controller::ControllerEvent::RewindTimelineUpdated(timeline));
    Ok(())
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    #[test]
    fn fork_session_clones_log_preserves_parent_and_resolves_by_title_and_last() {
        let ws = std::env::temp_dir().join(format!("qioqio_fork_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        let parent_dir = ws.join(".qioqio/sessions/sess-parent");
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::write(parent_dir.join("events.jsonl"), "{\"id\":\"e1\"}\n").unwrap();
        std::fs::write(parent_dir.join(".head"), "e1").unwrap();
        std::fs::write(parent_dir.join("events.jsonl.head"), "e1").unwrap();

        let forked = fork_session_dir(&parent_dir, &ws, Some("refactor-exp")).expect("fork");
        assert_ne!(forked.dir, parent_dir);
        assert_eq!(forked.parent_id, "sess-parent");
        assert_eq!(forked.title.as_deref(), Some("refactor-exp"));
        assert_eq!(
            std::fs::read_to_string(forked.dir.join("events.jsonl")).unwrap(),
            "{\"id\":\"e1\"}\n"
        );
        assert_eq!(std::fs::read_to_string(forked.dir.join(".head")).unwrap(), "e1");
        assert_eq!(
            std::fs::read_to_string(forked.dir.join("events.jsonl.head")).unwrap(),
            "e1"
        );
        let meta = read_session_metadata(&forked.dir);
        assert_eq!(meta.parent_session_id.as_deref(), Some("sess-parent"));
        assert_eq!(meta.title.as_deref(), Some("refactor-exp"));

        // Resolving by title finds the forked session; `last` resolves to a valid session.
        let by_title = resolve_resume_target_with_home(&ws, &parent_dir, None, "refactor-exp", Locale::EnUs)
            .expect("resolve by title");
        assert_eq!(by_title, forked.dir);
        let latest = resolve_latest_session(&ws, None).expect("latest");
        assert!(latest.dir == forked.dir || latest.dir == std::fs::canonicalize(&parent_dir).unwrap());

        let _ = std::fs::remove_dir_all(&ws);
    }
}
