//! Campaign-wide shared read-only artifact store (`$QIOQIO_ARTIFACTS_DIR`) for `M14`.
//!
//! Cold workers run inside ephemeral isolated `$PWD` directories that are cleaned up on exit
//! so unexecuted free-text notes never leak across waves. Objective execution artifacts
//! (source dumps, lossless raw spills, verified `exit_code == 0` scripts, binary samples, and
//! structured datasets) are committed into `$QIOQIO_ARTIFACTS_DIR` with read-only permissions
//! (`0o444` / `0o555`) and indexed in `M14` for cross-wave discovery.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventId, EventLog, EventPayload, fnv1a_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m04_state_blackboard::types::LEDGER_QUERY_TOP_K;
use crate::state_bridge::consts::{ARTIFACTS_DIR_NAME, DEFAULT_ARTIFACTS_DIR_REL, ENV_ARTIFACTS_DIR};

use super::dimensions::{hosts_match, normalize_host_key};
use super::governance::is_entry_stale;

pub const ARTIFACT_KEY_PREFIX: &str = "frontier/artifact/";
pub const ARTIFACTS_DIR_ENV_VAR: &str = ENV_ARTIFACTS_DIR;

/// Strongly typed classification of durable shared read-only execution artifacts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    SourceDump,
    RawSpill,
    VerifiedScript,
    BinarySample,
    StructuredData,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceDump => "source_dump",
            Self::RawSpill => "raw_spill",
            Self::VerifiedScript => "verified_script",
            Self::BinarySample => "binary_sample",
            Self::StructuredData => "structured_data",
        }
    }

    pub fn subdir(self) -> &'static str {
        match self {
            Self::SourceDump => "source",
            Self::RawSpill => "spills",
            Self::VerifiedScript => "scripts",
            Self::BinarySample => "binaries",
            Self::StructuredData => "data",
        }
    }

    pub fn is_executable(self) -> bool {
        matches!(self, Self::VerifiedScript)
    }
}

/// Lifecycle status of a persisted [`ArtifactRecord`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStatus {
    #[default]
    Active,
    Superseded,
    Broken,
}

impl ArtifactStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Broken => "broken",
        }
    }
}

/// Persisted `M14` index entry pointing to a read-only file inside `$QIOQIO_ARTIFACTS_DIR`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub artifact_id: String,
    pub kind: ArtifactKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    /// Path relative to `$QIOQIO_ARTIFACTS_DIR`.
    pub rel_path: String,
    /// Original human-meaningful filename or label (e.g. `validator.dat`), used for carrier
    /// alias resolution without guessing file extensions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_name: Option<String>,
    /// Original source path provided at commit time (e.g. `/tmp/v.dat` or `src/a/mod.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_path: Option<String>,
    pub byte_len: u64,
    pub content_hash: String,
    pub evidence_event_id: String,
    #[serde(default)]
    pub status: ArtifactStatus,
    /// Optional reference (`artifact_id`, `source_name`, or `rel_path`) to an older artifact
    /// superseded by this record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    pub author: AgentId,
    pub recorded_at: DateTime<Utc>,
}

/// Typed commit request for persisting a worker-produced file into `$QIOQIO_ARTIFACTS_DIR`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactCommitRequest {
    pub kind: ArtifactKind,
    pub source_path: PathBuf,
    pub target_host: Option<String>,
    pub label: Option<String>,
    pub evidence_event_id: String,
    /// Required `Some(0)` for [`ArtifactKind::VerifiedScript`] to prevent committing unexecuted
    /// prose notes or broken scripts.
    pub tool_exit_code: Option<i32>,
    /// Optional reference (`artifact_id`, `source_name`, or `rel_path`) to an older artifact
    /// that this commit supersedes.
    pub supersedes: Option<String>,
    pub author: AgentId,
}

pub fn artifact_storage_key(artifact_id: &str) -> String {
    let trimmed = artifact_id.trim();
    if trimmed.starts_with(ARTIFACT_KEY_PREFIX) {
        trimmed.to_owned()
    } else {
        format!("{ARTIFACT_KEY_PREFIX}{trimmed}")
    }
}

/// Resolves the persistent campaign-wide shared artifacts directory with strict precedence:
/// 1. Explicit non-empty override (e.g. `QIOQIO_ARTIFACTS_DIR` environment variable).
/// 2. Sibling `<blackboard_path.parent()>/artifacts` so artifacts share the exact lifecycle of
///    the persistent `blackboard.db` across multi-round continuations.
/// 3. Fallback `<fallback_base>/artifacts`.
pub fn resolve_persistent_artifacts_dir(
    env_override: Option<&str>,
    blackboard_path: Option<&Path>,
    fallback_base: &Path,
) -> PathBuf {
    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(raw);
    }
    if let Some(parent) = blackboard_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return parent.join(ARTIFACTS_DIR_NAME);
    }
    fallback_base.join(ARTIFACTS_DIR_NAME)
}

/// Ensures the campaign-wide shared read-only artifact directory exists and returns its path.
pub fn ensure_artifacts_dir(base_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = if base_dir.ends_with(ARTIFACTS_DIR_NAME) {
        base_dir.to_path_buf()
    } else {
        base_dir.join(DEFAULT_ARTIFACTS_DIR_REL)
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn sanitize_artifact_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == '_');
    if trimmed.is_empty() {
        "artifact.dat".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

async fn verify_script_execution_event(
    event_log: Option<&dyn EventLog>,
    evidence_event_id: &str,
    tool_exit_code: Option<i32>,
) -> CoreResult<()> {
    if tool_exit_code != Some(0) {
        return Err(CoreError::Blackboard(
            "VerifiedScript artifact requires a verified tool execution with exit_code == 0"
                .to_owned(),
        ));
    }
    if let Some(log) = event_log
        && let Ok(Some(ev)) = log.get(&EventId::from_string(evidence_event_id)).await
        && let EventPayload::ToolResult { output, .. } = &ev.payload
    {
        let logged_exit = output
            .metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        if output.is_error || logged_exit.is_some_and(|c| c != 0) {
            return Err(CoreError::Blackboard(format!(
                "VerifiedScript artifact rejected: event '{evidence_event_id}' did not exit cleanly with code 0"
            )));
        }
    }
    Ok(())
}

fn set_readonly_permissions(path: &Path, executable: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o555 } else { 0o444 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = executable;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(path, perms)
    }
}

/// Normalizes an artifact's original path to be relative to `work_dir` (and free of ephemeral
/// `.qioqio/worker_scratch/worker-<id>/` prefixes) so top-level artifacts stay stable across
/// continuation rounds (`validator.bin`) while nested workspace paths (`src/a/mod.rs` vs
/// `src/b/mod.rs`) keep their multi-directory identity.
pub fn normalize_artifact_origin_path(source_path: &Path, work_dir: Option<&Path>) -> Option<String> {
    let rel_buf = if let Some(wd) = work_dir {
        if let Ok(rel) = source_path.strip_prefix(wd) {
            rel.to_path_buf()
        } else if let (Ok(canon_src), Ok(canon_wd)) =
            (std::fs::canonicalize(source_path), std::fs::canonicalize(wd))
            && let Ok(rel) = canon_src.strip_prefix(&canon_wd)
        {
            rel.to_path_buf()
        } else {
            source_path.to_path_buf()
        }
    } else {
        source_path.to_path_buf()
    };
    let raw = rel_buf.to_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let slash_norm = raw.replace('\\', "/");
    let stripped_scratch = [".qioqio/worker_scratch/worker-", ".qioqio/worker_scratch/lane-"]
        .into_iter()
        .find_map(|marker| {
            let idx = slash_norm.find(marker)?;
            let after = &slash_norm[idx + marker.len()..];
            after.find('/').map(|slash| &after[slash + 1..])
        })
        .unwrap_or(slash_norm.as_str());
    let mut cleaned = stripped_scratch.trim();
    while let Some(rest) = cleaned.strip_prefix("./") {
        cleaned = rest;
    }
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// Copies a verified worker file into `artifacts_dir` with read-only permissions (`0o444` or
/// `0o555` for verified scripts) and indexes the [`ArtifactRecord`] in `M14`.
pub async fn commit_artifact(
    store: &dyn BlackboardStore,
    event_log: Option<&dyn EventLog>,
    artifacts_dir: &Path,
    req: ArtifactCommitRequest,
) -> CoreResult<ArtifactRecord> {
    commit_artifact_in_workdir(store, event_log, artifacts_dir, None, req).await
}

/// Same as [`commit_artifact`] while normalizing `ArtifactRecord.origin_path` relative to
/// `work_dir` when the source file resides under `work_dir`.
pub async fn commit_artifact_in_workdir(
    store: &dyn BlackboardStore,
    event_log: Option<&dyn EventLog>,
    artifacts_dir: &Path,
    work_dir: Option<&Path>,
    req: ArtifactCommitRequest,
) -> CoreResult<ArtifactRecord> {
    let ev_id = req.evidence_event_id.trim();
    if ev_id.is_empty() {
        return Err(CoreError::Blackboard(
            "artifact commit requires non-empty evidence_event_id".to_owned(),
        ));
    }
    if req.kind == ArtifactKind::VerifiedScript {
        verify_script_execution_event(event_log, ev_id, req.tool_exit_code).await?;
    }
    let meta = std::fs::metadata(&req.source_path).map_err(|err| {
        CoreError::Blackboard(format!(
            "artifact source '{}' unreadable: {err}",
            req.source_path.display()
        ))
    })?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(CoreError::Blackboard(format!(
            "artifact source '{}' must be a non-empty regular file",
            req.source_path.display()
        )));
    }

    let bytes = std::fs::read(&req.source_path).map_err(|err| {
        CoreError::Blackboard(format!(
            "failed to read artifact source '{}': {err}",
            req.source_path.display()
        ))
    })?;
    let content_hash = fnv1a_hex(&bytes);
    let raw_name = req
        .label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| req.source_path.file_name().and_then(|s| s.to_str()))
        .unwrap_or("artifact.dat");
    let safe_name = sanitize_artifact_filename(raw_name);
    let artifact_id = format!("{}-{}", req.kind.as_str(), &content_hash[..12]);
    let rel_path = format!("{}/{}_{}", req.kind.subdir(), &content_hash[..8], safe_name);
    let dest_path = artifacts_dir.join(&rel_path);
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            CoreError::Blackboard(format!(
                "failed to create artifact subdir '{}': {err}",
                parent.display()
            ))
        })?;
    }

    // Write atomically via temp file + rename so concurrent readers never observe partial writes.
    if !dest_path.exists() {
        let tmp_name = format!(
            ".tmp_{}_{}",
            std::process::id(),
            &fnv1a_hex(format!("{rel_path}\0{ev_id}").as_bytes())[..8]
        );
        let tmp_path = dest_path
            .parent()
            .unwrap_or(artifacts_dir)
            .join(tmp_name);
        std::fs::write(&tmp_path, &bytes).map_err(|err| {
            CoreError::Blackboard(format!("failed to write artifact temp file: {err}"))
        })?;
        let _ = set_readonly_permissions(&tmp_path, req.kind.is_executable());
        if let Err(err) = std::fs::rename(&tmp_path, &dest_path) {
            let _ = std::fs::remove_file(&tmp_path);
            if !dest_path.exists() {
                return Err(CoreError::Blackboard(format!(
                    "failed to persist artifact '{}': {err}",
                    dest_path.display()
                )));
            }
        }
    }
    let _ = set_readonly_permissions(&dest_path, req.kind.is_executable());

    let target_host = req
        .target_host
        .as_deref()
        .map(normalize_host_key)
        .filter(|h| !h.is_empty());

    let origin_path = normalize_artifact_origin_path(&req.source_path, work_dir);
    let supersedes = req
        .supersedes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let record = ArtifactRecord {
        artifact_id: artifact_id.clone(),
        kind: req.kind,
        target_host,
        rel_path,
        source_name: Some(safe_name),
        origin_path,
        byte_len: bytes.len() as u64,
        content_hash,
        evidence_event_id: ev_id.to_owned(),
        status: ArtifactStatus::Active,
        supersedes: supersedes.clone(),
        author: req.author.clone(),
        recorded_at: Utc::now(),
    };

    let entry = BlackboardEntry::new(
        artifact_storage_key(&artifact_id),
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::to_value(&record)?,
        req.author.clone(),
    );
    store.write(entry).await?;

    if let Some(old_ref) = &supersedes {
        let existing = load_all_artifacts(store).await?;
        for mut old in existing {
            if old.artifact_id == record.artifact_id
                || old.status == ArtifactStatus::Superseded
                || !artifact_matches_ref(&old, old_ref)
            {
                continue;
            }
            old.status = ArtifactStatus::Superseded;
            let updated_entry = BlackboardEntry::new(
                artifact_storage_key(&old.artifact_id),
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&old)?,
                req.author.clone(),
            );
            store.write(updated_entry).await?;
        }
    }

    Ok(record)
}

/// Returns `true` if `artifact_ref` matches `rec` by `artifact_id`, storage key, `rel_path`,
/// `source_name`, or canonical display name (case-insensitive).
pub fn artifact_matches_ref(rec: &ArtifactRecord, artifact_ref: &str) -> bool {
    let needle = artifact_ref.trim();
    if needle.is_empty() {
        return false;
    }
    let canon_key = artifact_storage_key(needle);
    rec.artifact_id.eq_ignore_ascii_case(needle)
        || artifact_storage_key(&rec.artifact_id).eq_ignore_ascii_case(&canon_key)
        || rec.rel_path.eq_ignore_ascii_case(needle)
        || rec
            .source_name
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(needle))
        || artifact_display_name(rec).eq_ignore_ascii_case(needle)
}

/// Updates the lifecycle status (`Active`, `Superseded`, `Broken`) of all indexed
/// [`ArtifactRecord`] entries matching `artifact_ref` (`artifact_id`, `source_name`, or `rel_path`).
pub async fn set_artifact_status(
    store: &dyn BlackboardStore,
    artifact_ref: &str,
    status: ArtifactStatus,
) -> CoreResult<Vec<ArtifactRecord>> {
    set_artifact_status_with_author(store, artifact_ref, status, None).await
}

/// Author-attributed variant of [`set_artifact_status`].
pub async fn set_artifact_status_with_author(
    store: &dyn BlackboardStore,
    artifact_ref: &str,
    status: ArtifactStatus,
    author: Option<&AgentId>,
) -> CoreResult<Vec<ArtifactRecord>> {
    let needle = artifact_ref.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let all = load_all_artifacts(store).await?;
    let mut updated = Vec::new();
    for mut rec in all {
        if !artifact_matches_ref(&rec, needle) || rec.status == status {
            continue;
        }
        rec.status = status;
        let writer = author.cloned().unwrap_or_else(|| rec.author.clone());
        let entry = BlackboardEntry::new(
            artifact_storage_key(&rec.artifact_id),
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            serde_json::to_value(&rec)?,
            writer,
        );
        store.write(entry).await?;
        updated.push(rec);
    }
    Ok(updated)
}

/// Returns the canonical display filename for an [`ArtifactRecord`], preferring explicit
/// `source_name` and falling back to stripping the `<8hex>_` hash prefix from `rel_path`.
pub fn artifact_display_name(rec: &ArtifactRecord) -> String {
    if let Some(name) = rec
        .source_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_owned();
    }
    if let Some(base) = rec.rel_path.rsplit('/').next().filter(|s| !s.is_empty()) {
        if base.len() > 9
            && base.as_bytes()[8] == b'_'
            && base[..8].bytes().all(|b| b.is_ascii_hexdigit())
        {
            return base[9..].to_owned();
        }
        return base.to_owned();
    }
    rec.artifact_id.clone()
}

/// Loads all indexed [`ArtifactRecord`] entries (including `Superseded` and `Broken`) sorted
/// newest-first.
pub async fn load_all_artifacts(store: &dyn BlackboardStore) -> CoreResult<Vec<ArtifactRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(ARTIFACT_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if let Ok(rec) = serde_json::from_value::<ArtifactRecord>(entry.value) {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| a.artifact_id.cmp(&b.artifact_id))
    });
    Ok(out)
}

/// Loads all active [`ArtifactRecord`] entries sorted newest-first, filtering out `Superseded`,
/// `Broken`, and archived/stale entries.
pub async fn load_artifacts(store: &dyn BlackboardStore) -> CoreResult<Vec<ArtifactRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(ARTIFACT_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut out = Vec::new();
    for entry in entries {
        if is_entry_stale(&entry) {
            continue;
        }
        if let Ok(rec) = serde_json::from_value::<ArtifactRecord>(entry.value)
            && rec.status == ArtifactStatus::Active
        {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| a.artifact_id.cmp(&b.artifact_id))
    });
    Ok(out)
}

/// Loads shared artifacts applicable to `target_host` (matching host first, then global hostless).
pub async fn load_artifacts_for_host(
    store: &dyn BlackboardStore,
    target_host: Option<&str>,
) -> CoreResult<Vec<ArtifactRecord>> {
    let all = load_artifacts(store).await?;
    let Some(host) = target_host.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(all);
    };
    let mut matching = Vec::new();
    let mut global = Vec::new();
    for rec in all {
        match rec.target_host.as_deref() {
            Some(h) if hosts_match(h, host) => matching.push(rec),
            None => global.push(rec),
            Some(_) => {}
        }
    }
    matching.extend(global);
    Ok(matching)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_persistent_artifacts_dir_prefers_env_then_blackboard_parent_then_fallback() {
        let bb = Path::new("/data/campaign/task-a/blackboard.db");
        let fallback = Path::new("/data/campaign/task-a/round-1/session");

        // 1. Explicit env override wins.
        assert_eq!(
            resolve_persistent_artifacts_dir(Some("/custom/artifacts"), Some(bb), fallback),
            PathBuf::from("/custom/artifacts")
        );
        // Blank env override falls through to blackboard parent sibling.
        assert_eq!(
            resolve_persistent_artifacts_dir(Some("   "), Some(bb), fallback),
            PathBuf::from("/data/campaign/task-a/artifacts")
        );
        // 2. Without env override, co-locates next to persistent blackboard.db across rounds.
        assert_eq!(
            resolve_persistent_artifacts_dir(None, Some(bb), fallback),
            PathBuf::from("/data/campaign/task-a/artifacts")
        );
        // 3. Bare filename blackboard with empty parent falls back to session dir.
        assert_eq!(
            resolve_persistent_artifacts_dir(None, Some(Path::new("blackboard.db")), fallback),
            PathBuf::from("/data/campaign/task-a/round-1/session/artifacts")
        );
        // 4. Missing blackboard path falls back to session dir.
        assert_eq!(
            resolve_persistent_artifacts_dir(None, None, fallback),
            PathBuf::from("/data/campaign/task-a/round-1/session/artifacts")
        );
    }

    #[test]
    fn normalize_artifact_origin_path_strips_workdir_and_worker_scratch_preserving_nested_subdirs() {
        let wd = Path::new("/data/campaign/round-1/work");
        assert_eq!(
            normalize_artifact_origin_path(&wd.join("sample.dat"), Some(wd)),
            Some("sample.dat".to_owned())
        );
        assert_eq!(
            normalize_artifact_origin_path(&wd.join("src/a/mod.rs"), Some(wd)),
            Some("src/a/mod.rs".to_owned())
        );
        assert_eq!(
            normalize_artifact_origin_path(
                Path::new("/data/campaign/round-1/work/.qioqio/worker_scratch/worker-abc/sample.dat"),
                None
            ),
            Some("sample.dat".to_owned())
        );
        assert_eq!(
            normalize_artifact_origin_path(
                Path::new("/data/campaign/round-1/work/.qioqio/worker_scratch/lane-slot-2/sub/sample.dat"),
                None
            ),
            Some("sub/sample.dat".to_owned())
        );
        assert_eq!(
            normalize_artifact_origin_path(Path::new("/opt/shared/tool.dat"), Some(wd)),
            Some("/opt/shared/tool.dat".to_owned())
        );
    }

    #[tokio::test]
    async fn artifact_supersession_marks_old_superseded_and_prompt_highlights_newest_active_script() {
        use crate::m11_multi_agent_orchestrator::{
            SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
        };
        use crate::m14_frontier_ledger::matrix::{FrontierCell, FrontierCellState, FrontierTrust};
        use crate::m14_frontier_ledger::policy::FrontierWavePhase;
        use qioqio_core::InMemoryBlackboardStore;

        let tmp = std::env::temp_dir().join(format!(
            "qioqio-art-sup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let art_dir = tmp.join("artifacts");
        std::fs::create_dir_all(&art_dir).unwrap();
        let s1 = tmp.join("probe_v1.py");
        let s2 = tmp.join("probe_v2.py");
        let s3 = tmp.join("broken_helper.py");
        std::fs::write(&s1, b"#!/usr/bin/env python3\nprint('v1')\n").unwrap();
        std::fs::write(&s2, b"#!/usr/bin/env python3\nprint('v2')\n").unwrap();
        std::fs::write(&s3, b"#!/usr/bin/env python3\nprint('broken')\n").unwrap();

        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("w1");

        let r1 = commit_artifact(
            &store,
            None,
            &art_dir,
            ArtifactCommitRequest {
                kind: ArtifactKind::VerifiedScript,
                source_path: s1,
                target_host: Some("10.0.0.5:8080".to_owned()),
                label: Some("probe_v1.py".to_owned()),
                evidence_event_id: "ev-1".to_owned(),
                tool_exit_code: Some(0),
                supersedes: None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(r1.status, ArtifactStatus::Active);

        // Commit v2 superseding v1 by source_name; v1 must transition to Superseded.
        let r2 = commit_artifact(
            &store,
            None,
            &art_dir,
            ArtifactCommitRequest {
                kind: ArtifactKind::VerifiedScript,
                source_path: s2,
                target_host: Some("10.0.0.5:8080".to_owned()),
                label: Some("probe_v2.py".to_owned()),
                evidence_event_id: "ev-2".to_owned(),
                tool_exit_code: Some(0),
                supersedes: Some("probe_v1.py".to_owned()),
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(r2.status, ArtifactStatus::Active);
        assert_eq!(r2.supersedes.as_deref(), Some("probe_v1.py"));

        // Commit third script and mark it Broken via set_artifact_status.
        let r3 = commit_artifact(
            &store,
            None,
            &art_dir,
            ArtifactCommitRequest {
                kind: ArtifactKind::VerifiedScript,
                source_path: s3,
                target_host: Some("10.0.0.5:8080".to_owned()),
                label: Some("broken_helper.py".to_owned()),
                evidence_event_id: "ev-3".to_owned(),
                tool_exit_code: Some(0),
                supersedes: None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        let broken_updated = set_artifact_status(&store, &r3.artifact_id, ArtifactStatus::Broken)
            .await
            .unwrap();
        assert_eq!(broken_updated.len(), 1);
        assert_eq!(broken_updated[0].status, ArtifactStatus::Broken);

        // Verify store states: load_all_artifacts sees all 3 statuses; load_artifacts returns only Active (r2).
        let all = load_all_artifacts(&store).await.unwrap();
        assert_eq!(all.len(), 3);
        let old_rec = all.iter().find(|a| a.artifact_id == r1.artifact_id).unwrap();
        assert_eq!(old_rec.status, ArtifactStatus::Superseded);
        let brk_rec = all.iter().find(|a| a.artifact_id == r3.artifact_id).unwrap();
        assert_eq!(brk_rec.status, ArtifactStatus::Broken);

        let active_only = load_artifacts(&store).await.unwrap();
        assert_eq!(active_only.len(), 1);
        assert_eq!(active_only[0].artifact_id, r2.artifact_id);

        // Even when all records (including Superseded & Broken) are passed to slice prompt
        // rendering, Superseded/Broken are hidden and newest Active VerifiedScript is highlighted.
        let cell = FrontierCell {
            cell_key: "frontier/cell/test".to_owned(),
            surface_key: "http://10.0.0.5:8080/svc".to_owned(),
            dimension: "dataflow_and_input".to_owned(),
            path_prefix: "/svc".to_owned(),
            state: FrontierCellState::Uncovered,
            trust: FrontierTrust::Confirmed,
            base_priority: 1.0,
            priority_tier: None,
            canonical_dimension: None,
            intent_tags: Default::default(),
            sub_anchors: Default::default(),
            linked_evidence_ids: Default::default(),
            wait_condition: Default::default(),
            active_boosts: Vec::new(),
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: Default::default(),
            closure_origin: Default::default(),
            closed_at_version: 0,
            is_decoy_candidate: false,
            zero_gain_streak: 0,
            consecutive_scoped_strikes: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            evidence_event_id: None,
            meta: None,
            created_at_version: 1,
            last_fact_version: None,
            last_priority_breakdown: None,
            ledger_version: 1,
            updated_at: Utc::now(),
        };
        let prompt = render_probe_slice_structured(SliceProjectionInput {
            cell: &cell,
            phase: FrontierWavePhase::BreadthFirst,
            mission_context: None,
            invariants: &[],
            active_assets: &[],
            artifacts: &all,
            prior_invocations: &[],
            evidence: &[],
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &[],
            max_steps: 6,
            work_dir: None,
            artifacts_dir: Some(&art_dir),
            active_sibling_slots: Vec::new(),
            config: SliceProjectionConfig::default(),
        });
        assert!(
            prompt.contains(&r2.artifact_id)
                && prompt.contains(
                    "[LATEST ACTIVE VERIFIED SCRIPT — verify assumptions against live state before reusing]",
                ),
            "prompt must highlight newest active VerifiedScript:\n{prompt}"
        );
        assert!(
            !prompt.contains(&r1.artifact_id),
            "superseded artifact must be hidden from worker prompt:\n{prompt}"
        );
        assert!(
            !prompt.contains(&r3.artifact_id),
            "broken artifact must be hidden from worker prompt:\n{prompt}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
