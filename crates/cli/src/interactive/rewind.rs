use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_core::{
    EventEnvelope, EventId, EventPayload, SandboxHandle, SandboxKind, SnapshotCapable, SnapshotId,
};
use qioqio_sandbox::{NoopSnapshotProvider, WorktreeSnapshotProvider};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::{SessionMetrics, resolve_event_id, rollback_session_tree};
use crate::interactive::slash::SlashOutcome;

/// Dual-mode `/rewind` execution target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewindMode {
    MemoryOnly,
    MemoryAndWorkspace,
}

impl RewindMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "memory" | "mem" => Some(Self::MemoryOnly),
            "2" | "workspace" | "both" | "snapshot" | "all" => Some(Self::MemoryAndWorkspace),
            _ => None,
        }
    }
}

/// Summary of one user turn along the active branch lineage for `/rewind`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindTurnNode {
    pub turn_index: usize,
    pub target_event_id: EventId,
    pub user_event_id: EventId,
    pub timestamp: String,
    pub prompt_preview: String,
    pub step_count: usize,
    pub changed_files_count: usize,
    pub snapshot_id: Option<SnapshotId>,
}

/// Checks whether `dir` resides inside a `.git` repository.
pub fn is_inside_git_repo(dir: &Path) -> bool {
    let start = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    start.ancestors().any(|anc| anc.join(".git").exists())
}

/// Initializes `WorktreeSnapshotProvider` for git repositories (excluding Docker), else `NoopSnapshotProvider`.
pub fn init_snapshot_provider(
    workdir: &Path,
    sandbox_kind: SandboxKind,
) -> (Arc<dyn SnapshotCapable>, bool) {
    if sandbox_kind != SandboxKind::Docker && is_inside_git_repo(workdir) {
        (Arc::new(WorktreeSnapshotProvider::new()), true)
    } else {
        (Arc::new(NoopSnapshotProvider::new()), false)
    }
}

/// Ensures an explicit `session_dir` inside `workspace_root` is git-excluded so `restore_snapshot`
/// (`git reset --hard` + `git clean -fd`) never touches `events.jsonl` or `rewind_snapshots.json`.
pub fn ensure_session_dir_git_excluded(workspace_root: &Path, session_dir: &Path) {
    let Ok(canon_ws) = std::fs::canonicalize(workspace_root) else {
        return;
    };
    let Ok(canon_sess) = std::fs::canonicalize(session_dir) else {
        return;
    };
    let Ok(rel) = canon_sess.strip_prefix(&canon_ws) else {
        return;
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let rel_trimmed = rel_str.trim_matches('/');
    if rel_trimmed.is_empty()
        || rel_trimmed == ".qioqio"
        || rel_trimmed.starts_with(".qioqio/")
        || rel_trimmed.starts_with(".git")
    {
        return;
    }

    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(&canon_ws)
        .args(["rev-parse", "--git-common-dir"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let common_dir = {
        let p = PathBuf::from(raw);
        if p.is_absolute() { p } else { canon_ws.join(p) }
    };
    let info_dir = common_dir.join("info");
    if std::fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let rule = format!("{rel_trimmed}/");
    let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == rule) {
        return;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&rule);
    updated.push('\n');
    let _ = std::fs::write(&exclude_path, updated);
}

/// Loads persisted `(event_id -> SnapshotId)` map from `<session_dir>/rewind_snapshots.json`.
pub fn load_turn_snapshots(session_dir: &Path) -> BTreeMap<String, SnapshotId> {
    let path = session_dir.join("rewind_snapshots.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(raw_map) = serde_json::from_str::<BTreeMap<String, String>>(&raw) else {
        return BTreeMap::new();
    };
    raw_map
        .into_iter()
        .map(|(k, v)| (k, SnapshotId(v)))
        .collect()
}

/// Persists `(event_id -> SnapshotId)` map atomically to `<session_dir>/rewind_snapshots.json`.
pub fn save_turn_snapshots(
    session_dir: &Path,
    snapshots: &BTreeMap<String, SnapshotId>,
) -> Result<()> {
    let path = session_dir.join("rewind_snapshots.json");
    let tmp = session_dir.join("rewind_snapshots.json.tmp");
    let ser: BTreeMap<&str, &str> = snapshots
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let json = serde_json::to_string_pretty(&ser)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn clean_prompt_preview(raw: &str) -> String {
    let base = raw
        .split("\n\n[Attached Workspace Files]")
        .next()
        .unwrap_or(raw);
    let compact: String = base.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(64).collect();
    if compact.chars().count() > 64 {
        out.push_str("...");
    }
    out
}

fn extract_changed_paths(tool_name: &str, args: &serde_json::Value, changed: &mut BTreeSet<String>) {
    if !matches!(tool_name, "write" | "hashline_edit" | "apply_patch") {
        return;
    }
    for key in ["path", "file_path", "target_file"] {
        if let Some(p) = args.get(key).and_then(|v| v.as_str())
            && !p.trim().is_empty()
        {
            changed.insert(p.trim().to_owned());
            return;
        }
    }
    if tool_name == "apply_patch"
        && let Some(patch) = args.get("patch").and_then(|v: &serde_json::Value| v.as_str())
    {
        for line in patch.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed
                .strip_prefix("*** Update File: ")
                .or_else(|| trimmed.strip_prefix("*** Add File: "))
                .or_else(|| trimmed.strip_prefix("*** Delete File: "))
            {
                let p = rest.trim();
                if !p.is_empty() {
                    changed.insert(p.to_owned());
                }
            }
        }
        // The real `apply_patch` tool consumes unified diffs: harvest `+++ b/<path>`
        // headers (skipping `/dev/null`) the same way `parse_unified_diff` does.
        for line in patch.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("+++ ") {
                let target = rest.split_whitespace().next().unwrap_or("").trim();
                let clean = target.strip_prefix("b/").unwrap_or(target);
                if !clean.is_empty() && clean != "/dev/null" && !clean.starts_with('/') {
                    changed.insert(clean.to_owned());
                }
            }
        }
    }
}

/// Builds per-turn rewind nodes from active branch `lineage`.
pub fn build_rewind_timeline(
    lineage: &[EventEnvelope],
    snapshots: &BTreeMap<String, SnapshotId>,
) -> Vec<RewindTurnNode> {
    let mut nodes: Vec<RewindTurnNode> = Vec::new();
    let mut current_files: BTreeSet<String> = BTreeSet::new();

    for ev in lineage {
        match &ev.payload {
            EventPayload::UserInput { content, .. } => {
                if let Some(last) = nodes.last_mut() {
                    last.changed_files_count = current_files.len();
                    last.snapshot_id = snapshots.get(last.target_event_id.as_str()).cloned();
                }
                current_files.clear();
                let turn_index = nodes.len() + 1;
                nodes.push(RewindTurnNode {
                    turn_index,
                    target_event_id: ev.id.clone(),
                    user_event_id: ev.id.clone(),
                    timestamp: ev.timestamp.format("%H:%M:%S").to_string(),
                    prompt_preview: clean_prompt_preview(content),
                    step_count: 0,
                    changed_files_count: 0,
                    snapshot_id: None,
                });
            }
            other => {
                if let Some(cur) = nodes.last_mut() {
                    cur.target_event_id = ev.id.clone();
                    match other {
                        EventPayload::ModelResponse { .. } => {
                            cur.step_count = cur.step_count.saturating_add(1);
                        }
                        EventPayload::ToolCall {
                            tool_name,
                            arguments,
                            ..
                        } => {
                            extract_changed_paths(tool_name, arguments, &mut current_files);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    if let Some(last) = nodes.last_mut() {
        last.changed_files_count = current_files.len();
        last.snapshot_id = snapshots.get(last.target_event_id.as_str()).cloned();
    }
    nodes
}

/// Parses `/rewind`, `/rewind <turn_or_id>`, `/rewind <turn_or_id> <1|2>`, or `/rewind <turn_or_id> --mode <1|2>`.
pub fn parse_rewind_args(
    args: &[&str],
    locale: Locale,
) -> std::result::Result<(Option<String>, Option<RewindMode>, bool), String> {
    let mut positional: Vec<&str> = Vec::new();
    let mut mode: Option<RewindMode> = None;
    let mut force = false;
    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i];
        if tok == "--mode" {
            let Some(val) = args.get(i + 1) else {
                return Err("usage: /rewind [<turn_or_event_id>] [--mode 1|2] [--force]".to_owned());
            };
            let parsed = RewindMode::parse(val)
                .ok_or_else(|| tr(locale, TextKey::RewindInvalidModeErr).to_owned())?;
            mode = Some(parsed);
            i += 2;
        } else if let Some(val) = tok.strip_prefix("--mode=") {
            let parsed = RewindMode::parse(val)
                .ok_or_else(|| tr(locale, TextKey::RewindInvalidModeErr).to_owned())?;
            mode = Some(parsed);
            i += 1;
        } else if tok == "--force" {
            force = true;
            i += 1;
        } else if tok.starts_with('-') {
            return Err("usage: /rewind [<turn_or_event_id>] [--mode 1|2] [--force]".to_owned());
        } else {
            positional.push(tok);
            i += 1;
        }
    }

    match positional.as_slice() {
        [] => Ok((None, mode, force)),
        [target] => Ok((Some((*target).to_owned()), mode, force)),
        [target, raw_mode] if mode.is_none() => {
            let parsed = RewindMode::parse(raw_mode)
                .ok_or_else(|| tr(locale, TextKey::RewindInvalidModeErr).to_owned())?;
            Ok((Some((*target).to_owned()), Some(parsed), force))
        }
        _ => Err("usage: /rewind [<turn_or_event_id>] [--mode 1|2] [--force]".to_owned()),
    }
}

/// Returns `true` when more than one session has run in this shared workdir: a whole-tree
/// workspace restore (`/rewind --mode 2`) would then discard other sessions' uncommitted
/// file changes, so it needs explicit `--force`.
pub fn detect_shared_workspace_hazard(workdir: &Path) -> bool {
    let sessions = workdir.join(".qioqio").join("sessions");
    let Ok(rd) = std::fs::read_dir(&sessions) else {
        return false;
    };
    rd.flatten().filter(|e| e.path().is_dir()).count() > 1
}

/// Loads this session's cumulative `files_touched.json` manifest (session-scoped by
/// construction: derived only from this session's own event log).
pub fn load_files_touched(session_dir: &Path) -> BTreeSet<String> {
    let Ok(raw) = std::fs::read_to_string(session_dir.join("files_touched.json")) else {
        return BTreeSet::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Persists the session file manifest atomically to `<session_dir>/files_touched.json`.
pub fn save_files_touched(session_dir: &Path, files: &BTreeSet<String>) -> Result<()> {
    let path = session_dir.join("files_touched.json");
    let tmp = session_dir.join("files_touched.json.tmp");
    let json = serde_json::to_string_pretty(files)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Extends `files` with every workspace path this session's lineage shows as changed by
/// the structured write tools. Best-effort by design: shell-mediated writes are invisible.
pub fn collect_files_touched_from_lineage(lineage: &[EventEnvelope], files: &mut BTreeSet<String>) {
    for ev in lineage {
        match &ev.payload {
            EventPayload::ToolCall { tool_name, arguments, .. } => {
                extract_changed_paths(tool_name, arguments, files);
            }
            // Resolved absolute paths recorded by the tools themselves (write / hashline_edit)
            // take precedence over the relative argument form.
            EventPayload::ToolResult { output, .. } => {
                if let Some(p) = output.metadata.get("path").and_then(|v| v.as_str())
                    && !p.trim().is_empty()
                {
                    files.insert(p.trim().to_owned());
                }
            }
            _ => {}
        }
    }
}

/// Formats timeline choices for `--ui plain`.
pub fn format_rewind_timeline_plain(nodes: &[RewindTurnNode], locale: Locale) -> String {
    if nodes.is_empty() {
        return tr(locale, TextKey::RewindEmpty).to_owned();
    }
    let mut out = String::new();
    let header = match locale {
        Locale::EnUs => "Rewind Timeline (/rewind):",
        Locale::ZhCn => "时间机器回退时间线 (/rewind):",
    };
    let _ = writeln!(out, "{header}");
    for node in nodes {
        let snap_tag = if node.snapshot_id.is_some() {
            " [snapshot]"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  [{}] {} | steps={} files={}{} | \"{}\"",
            node.turn_index,
            node.timestamp,
            node.step_count,
            node.changed_files_count,
            snap_tag,
            node.prompt_preview
        );
    }
    out.trim_end().to_owned()
}

/// Executes a resolved `/rewind` (Mode 1 Memory Only vs Mode 2 Memory + Workspace Snapshot).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_rewind(
    session: &dyn qioqio_core::SessionState,
    active_history: &Arc<tokio::sync::RwLock<Vec<qioqio_core::ChatMessage>>>,
    snapshot_provider: &Arc<dyn SnapshotCapable>,
    has_real_snapshot_provider: bool,
    sandbox_handle: &SandboxHandle,
    turn_snapshots: &BTreeMap<String, SnapshotId>,
    raw_target: &str,
    mode: RewindMode,
    force: bool,
    workdir: &Path,
    session_dir: &Path,
    profile_id: &str,
    role: &str,
    default_model: &str,
    locale: Locale,
) -> Result<(SlashOutcome, Vec<RewindTurnNode>)> {
    let event_log = session.event_log();
    let head = event_log.head().await?;
    let lineage = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let timeline = build_rewind_timeline(&lineage, turn_snapshots);
    if timeline.is_empty() {
        bail!("{}", tr(locale, TextKey::RewindEmpty));
    }

    let trimmed = raw_target.trim();
    let (target_turn_idx, target_event_id, snap_id) = if let Ok(idx) = trimmed.parse::<usize>() {
        if idx == 0 || idx > timeline.len() {
            bail!(
                "{} (1..={})",
                tr(locale, TextKey::RewindOutOfRangeErr),
                timeline.len()
            );
        }
        let node = &timeline[idx - 1];
        (Some(node.turn_index), node.target_event_id.clone(), node.snapshot_id.clone())
    } else {
        let all = event_log.all_events().await?;
        let eid = resolve_event_id(&all, trimmed)?;
        let node_opt = timeline.iter().find(|n| n.target_event_id == eid || n.user_event_id == eid);
        let snap = node_opt
            .and_then(|n| n.snapshot_id.clone())
            .or_else(|| turn_snapshots.get(eid.as_str()).cloned());
        (node_opt.map(|n| n.turn_index), eid, snap)
    };

    // Session-scoped file manifest, derived from this session's own lineage only.
    let mut files_touched = load_files_touched(session_dir);
    collect_files_touched_from_lineage(&lineage, &mut files_touched);
    let _ = save_files_touched(session_dir, &files_touched);

    if mode == RewindMode::MemoryAndWorkspace {
        if detect_shared_workspace_hazard(workdir) && !force {
            bail!(
                "shared-workspace hazard: >1 session has run in this workdir; \
                 --mode 2 restores a whole-tree snapshot that discards other sessions' \
                 file changes. Re-run with --force to proceed, or use --mode 1 \
                 (conversation only, files untouched)."
            );
        }
        if !has_real_snapshot_provider {
            bail!("{}", tr(locale, TextKey::RewindNoSnapshotProviderWarn));
        }
        let Some(sid) = snap_id else {
            bail!("{}", tr(locale, TextKey::RewindMissingSnapshotWarn));
        };
        snapshot_provider
            .restore_snapshot(sandbox_handle, &sid)
            .await?;
    }

    let res = rollback_session_tree(
        session,
        active_history,
        target_event_id.as_str(),
        profile_id,
        role,
        default_model,
    )
    .await?;

    let new_lineage = match event_log.head().await? {
        Some(hid) => event_log.lineage(&hid).await?,
        None => Vec::new(),
    };
    let updated_timeline = build_rewind_timeline(&new_lineage, turn_snapshots);

    let turn_desc = target_turn_idx
        .map(|t| format!("turn {t} "))
        .unwrap_or_default();
    let mode_desc = match mode {
        RewindMode::MemoryOnly => "memory only",
        RewindMode::MemoryAndWorkspace => "memory + workspace snapshot",
    };
    let files_note = if files_touched.is_empty() {
        String::new()
    } else {
        let preview: Vec<&str> = files_touched.iter().take(5).map(String::as_str).collect();
        let more = files_touched.len() - preview.len();
        let more_tag = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        format!(
            " Session touched {} file(s) (all left untouched): {}{more_tag}.",
            files_touched.len(),
            preview.join(", ")
        )
    };
    let notice = format!(
        "Rewound {turn_desc}({mode_desc}) to event '{}'.{files_note}",
        res.target_id
    );
    Ok((
        SlashOutcome::HistorySynced {
            notice,
            entries: res.entries,
            metrics: res.metrics,
        },
        updated_timeline,
    ))
}

/// Helper for computing default `SessionMetrics` fallback if lineage is empty after rewind.
pub fn empty_metrics_for(profile_id: &str, role: &str, model: &str) -> SessionMetrics {
    SessionMetrics {
        profile_id: profile_id.to_owned(),
        role: role.to_owned(),
        model: model.to_owned(),
        ..SessionMetrics::default()
    }
}
