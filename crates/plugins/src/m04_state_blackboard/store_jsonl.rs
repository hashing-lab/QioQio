use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, IntentClaim,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::error::PluginResult;

use super::types::clamp_intent_lease_secs;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonlGitConfig {
    pub path: PathBuf,
    pub auto_git_commit: bool,
    pub commit_prefix: String,
}

impl JsonlGitConfig {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            auto_git_commit: false,
            commit_prefix: "qioqio-bb".to_owned(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum JsonlRecord {
    Write {
        entry: BlackboardEntry,
        ts: DateTime<Utc>,
    },
    Delete {
        key: String,
        author: AgentId,
        ts: DateTime<Utc>,
    },
    ClaimIntent {
        claim: IntentClaim,
        ts: DateTime<Utc>,
    },
    ReleaseIntent {
        key: String,
        owner: AgentId,
        ts: DateTime<Utc>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDesktopNote {
    key: String,
    owner: String,
    status: String,
    value: String,
    ts: DateTime<Utc>,
}

fn decode_record(line: &str) -> Result<JsonlRecord, serde_json::Error> {
    match serde_json::from_str::<JsonlRecord>(line) {
        Ok(record) => Ok(record),
        Err(err) => {
            let Ok(note) = serde_json::from_str::<LegacyDesktopNote>(line) else {
                return Err(err);
            };
            if note.owner != "user" || note.status != "active" || note.key.trim().is_empty() {
                return Err(err);
            }
            let mut entry = BlackboardEntry::new(
                note.key,
                BlackboardLayer::Working,
                BlackboardEntryKind::Hint,
                serde_json::Value::String(note.value),
                AgentId::from_string(note.owner),
            );
            entry.updated_at = note.ts;
            Ok(JsonlRecord::Write { entry, ts: note.ts })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardValidationIssue {
    pub line: usize,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardValidationReport {
    pub valid: bool,
    pub backend: String,
    pub path: String,
    pub exists: bool,
    pub total_lines: usize,
    pub valid_records: usize,
    pub blank_lines: usize,
    pub active_entries: usize,
    pub active_intents: usize,
    pub corrupt_lines: usize,
    pub issues: Vec<BlackboardValidationIssue>,
}

/// Strictly read-only validator for a JSONL blackboard store.
///
/// Inspects every line without creating, locking, or mutating the file on disk, returning
/// structured counts and exact 1-based corrupt line numbers and parse diagnostics.
pub fn validate_jsonl_store(path: &Path) -> PluginResult<BlackboardValidationReport> {
    if !path.exists() {
        return Ok(BlackboardValidationReport {
            valid: false,
            backend: "jsonl".to_owned(),
            path: path.display().to_string(),
            exists: false,
            total_lines: 0,
            valid_records: 0,
            blank_lines: 0,
            active_entries: 0,
            active_intents: 0,
            corrupt_lines: 0,
            issues: vec![BlackboardValidationIssue {
                line: 0,
                message: "blackboard store file does not exist".to_owned(),
            }],
        });
    }

    let bytes = std::fs::read(path)?;
    let mut state = JsonlState::default();
    let mut pos = 0usize;
    let mut total_lines = 0usize;
    let mut valid_records = 0usize;
    let mut blank_lines = 0usize;
    let mut corrupt_lines = 0usize;
    let mut issues = Vec::new();

    while pos < bytes.len() {
        total_lines += 1;
        let line_no = total_lines;
        let rel_nl = bytes[pos..].iter().position(|&b| b == b'\n');
        let (line_end, next_pos) = match rel_nl {
            Some(offset) => (pos + offset, pos + offset + 1),
            None => (bytes.len(), bytes.len()),
        };
        let line_slice = &bytes[pos..line_end];
        match std::str::from_utf8(line_slice) {
            Ok(line_str) => {
                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    blank_lines += 1;
                } else {
                    match decode_record(trimmed) {
                        Ok(rec) => {
                            state.apply_record(rec);
                            valid_records += 1;
                        }
                        Err(err) => {
                            corrupt_lines += 1;
                            issues.push(BlackboardValidationIssue {
                                line: line_no,
                                message: format!("malformed record: {err}"),
                            });
                        }
                    }
                }
            }
            Err(err) => {
                corrupt_lines += 1;
                issues.push(BlackboardValidationIssue {
                    line: line_no,
                    message: format!("non-utf8 line: {err}"),
                });
            }
        }
        pos = next_pos;
    }

    let now = Utc::now();
    state.intents.retain(|_, claim| !claim.is_expired_at(now));

    Ok(BlackboardValidationReport {
        valid: issues.is_empty(),
        backend: "jsonl".to_owned(),
        path: path.display().to_string(),
        exists: true,
        total_lines,
        valid_records,
        blank_lines,
        active_entries: state.entries.len(),
        active_intents: state.intents.len(),
        corrupt_lines,
        issues,
    })
}

#[derive(Default)]
struct JsonlState {
    entries: BTreeMap<String, BlackboardEntry>,
    intents: BTreeMap<String, IntentClaim>,
    last_byte_len: u64,
    ends_with_newline: bool,
    line_count: usize,
}

impl JsonlState {
    fn apply_record(&mut self, rec: JsonlRecord) {
        match rec {
            JsonlRecord::Write { mut entry, .. } => {
                let next_version = self
                    .entries
                    .get(&entry.key)
                    .map_or(1, |prev| prev.version.saturating_add(1));
                if entry.version == 0 {
                    entry.version = next_version;
                }
                self.entries.insert(entry.key.clone(), entry);
            }
            JsonlRecord::Delete { key, .. } => {
                self.entries.remove(&key);
            }
            JsonlRecord::ClaimIntent { mut claim, .. } => {
                // Every replayed record passes through here before any expiry check: a lease
                // written before the clamp existed is sanitized on load instead of bricking the
                // store for every later reader.
                claim.lease_secs = clamp_intent_lease_secs(claim.lease_secs);
                self.intents.insert(claim.key.clone(), claim);
            }
            JsonlRecord::ReleaseIntent { key, .. } => {
                self.intents.remove(&key);
            }
        }
    }
}

pub(crate) fn lockfile_path_for(jsonl_path: &Path) -> PathBuf {
    let mut os = jsonl_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

struct AdvisoryFileLock(File);

impl AdvisoryFileLock {
    fn acquire_exclusive(lock_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock()?;
        Ok(Self(file))
    }

    fn acquire_shared(lock_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock_shared()?;
        Ok(Self(file))
    }
}

impl Drop for AdvisoryFileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn sync_jsonl_state(path: &Path, state: &mut JsonlState) -> CoreResult<()> {
    if !path.exists() {
        if state.last_byte_len > 0 {
            *state = JsonlState::default();
        }
        return Ok(());
    }
    let meta = std::fs::metadata(path)?;
    let len = meta.len();
    if len < state.last_byte_len {
        *state = JsonlState::default();
    } else if len == state.last_byte_len {
        return Ok(());
    }

    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(state.last_byte_len))?;
    let mut delta = Vec::new();
    file.read_to_end(&mut delta)?;

    let mut pos = 0usize;
    let mut consumed = 0usize;
    while pos < delta.len() {
        let Some(offset) = delta[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line_end = pos + offset;
        let next_pos = line_end + 1;
        state.line_count = state.line_count.saturating_add(1);
        let line_no = state.line_count;
        match std::str::from_utf8(&delta[pos..line_end]) {
            Ok(line_str) => {
                let trimmed = line_str.trim();
                if !trimmed.is_empty() {
                    match decode_record(trimmed) {
                        Ok(rec) => state.apply_record(rec),
                        Err(err) => {
                            tracing::warn!(
                                path = %path.display(),
                                line = line_no,
                                error = %err,
                                "skipping corrupt delta record in blackboard jsonl"
                            );
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    line = line_no,
                    error = %err,
                    "skipping non-utf8 delta line in blackboard jsonl"
                );
            }
        }
        consumed = next_pos;
        pos = next_pos;
    }

    if consumed > 0 {
        state.last_byte_len = state.last_byte_len.saturating_add(consumed as u64);
        state.ends_with_newline = true;
    }
    Ok(())
}

fn append_jsonl_record(path: &Path, state: &mut JsonlState, rec: &JsonlRecord) -> CoreResult<()> {
    let mut line = String::new();
    if !state.ends_with_newline {
        line.push('\n');
    }
    line.push_str(&serde_json::to_string(rec)?);
    line.push('\n');

    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_data()?;

    state.ends_with_newline = true;
    state.line_count = state.line_count.saturating_add(1);
    state.last_byte_len = std::fs::metadata(path)
        .map(|m| m.len())
        .unwrap_or_else(|_| state.last_byte_len.saturating_add(line.len() as u64));
    Ok(())
}

fn maybe_git_commit(config: &JsonlGitConfig, op_label: &str, key: &str) -> CoreResult<()> {
    if !config.auto_git_commit {
        return Ok(());
    }
    let dir = config
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = config
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("blackboard.jsonl");

    let add_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "--"])
        .arg(file_name)
        .output()
        .map_err(|e| CoreError::Blackboard(format!("git add failed: {e}")))?;
    if !add_out.status.success() {
        return Err(CoreError::Blackboard(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add_out.stderr).trim()
        )));
    }

    let msg = format!("{}: {} {}", config.commit_prefix, op_label, key);
    let has_user_name = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name"])
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());

    let mut commit_cmd = Command::new("git");
    commit_cmd.arg("-C").arg(dir);
    if !has_user_name {
        commit_cmd
            .args(["-c", "user.name=qioqio-harness"])
            .args(["-c", "user.email=qioqio@localhost"]);
    }
    commit_cmd
        .args(["commit", "--no-gpg-sign", "-m"])
        .arg(&msg)
        .arg("--")
        .arg(file_name);

    let commit_out = commit_cmd
        .output()
        .map_err(|e| CoreError::Blackboard(format!("git commit failed: {e}")))?;
    if !commit_out.status.success() {
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&commit_out.stdout),
            String::from_utf8_lossy(&commit_out.stderr)
        );
        if !combined.contains("nothing to commit") {
            return Err(CoreError::Blackboard(format!(
                "git commit failed: {}",
                combined.trim()
            )));
        }
    }
    Ok(())
}

pub struct JsonlGitStore {
    config: Arc<JsonlGitConfig>,
    state: Arc<Mutex<JsonlState>>,
    lock_path: Arc<PathBuf>,
}

impl JsonlGitStore {
    pub fn open(config: JsonlGitConfig) -> PluginResult<Self> {
        if let Some(parent) = config.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let lock_path = lockfile_path_for(&config.path);
        let _file_lock = AdvisoryFileLock::acquire_exclusive(&lock_path)
            .map_err(|e| crate::error::PluginError::Blackboard(e.to_string()))?;

        let mut state = JsonlState {
            entries: BTreeMap::new(),
            intents: BTreeMap::new(),
            last_byte_len: 0,
            ends_with_newline: true,
            line_count: 0,
        };

        if config.path.exists() {
            let bytes = std::fs::read(&config.path)?;
            let mut pos = 0usize;
            let mut line_no = 0usize;
            let mut last_valid_end = 0usize;
            let mut truncate_to: Option<usize> = None;

            while pos < bytes.len() {
                line_no += 1;
                let rel_nl = bytes[pos..].iter().position(|&b| b == b'\n');
                let (line_end, has_nl, next_pos) = match rel_nl {
                    Some(offset) => (pos + offset, true, pos + offset + 1),
                    None => (bytes.len(), false, bytes.len()),
                };
                let is_last_line = next_pos == bytes.len();
                let line_slice = &bytes[pos..line_end];

                let line_str = match std::str::from_utf8(line_slice) {
                    Ok(s) => s,
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %config.path.display(),
                                line = line_no,
                                error = %err,
                                "recovering truncated non-utf8 trailing line in blackboard jsonl"
                            );
                            truncate_to = Some(last_valid_end);
                            line_no = line_no.saturating_sub(1);
                            break;
                        }
                        tracing::warn!(
                            path = %config.path.display(),
                            line = line_no,
                            error = %err,
                            "skipping non-utf8 line in blackboard jsonl"
                        );
                        last_valid_end = next_pos;
                        pos = next_pos;
                        continue;
                    }
                };

                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    last_valid_end = next_pos;
                    pos = next_pos;
                    continue;
                }

                match decode_record(trimmed) {
                    Ok(rec) => {
                        state.apply_record(rec);
                        last_valid_end = next_pos;
                    }
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %config.path.display(),
                                line = line_no,
                                error = %err,
                                "recovering truncated trailing line in blackboard jsonl"
                            );
                            truncate_to = Some(last_valid_end);
                            line_no = line_no.saturating_sub(1);
                            break;
                        }
                        tracing::warn!(
                            path = %config.path.display(),
                            line = line_no,
                            error = %err,
                            "skipping corrupt record in blackboard jsonl"
                        );
                        last_valid_end = next_pos;
                    }
                }
                pos = next_pos;
            }

            let effective_len = if let Some(len) = truncate_to {
                let file = OpenOptions::new().write(true).open(&config.path)?;
                file.set_len(u64::try_from(len).unwrap_or(u64::MAX))?;
                file.sync_all()?;
                len.min(bytes.len())
            } else {
                bytes.len()
            };

            let remaining = &bytes[..effective_len];
            state.last_byte_len = u64::try_from(effective_len).unwrap_or(0);
            state.ends_with_newline = remaining.is_empty() || remaining.ends_with(b"\n");
            state.line_count = line_no;
        }

        Ok(Self {
            config: Arc::new(config),
            state: Arc::new(Mutex::new(state)),
            lock_path: Arc::new(lock_path),
        })
    }

    pub fn path(&self) -> &Path {
        &self.config.path
    }

    async fn with_locked_tx<F, T>(&self, exclusive: bool, f: F) -> CoreResult<T>
    where
        F: FnOnce(&JsonlGitConfig, &mut JsonlState) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let mut guard = Arc::clone(&self.state).lock_owned().await;
        let config = Arc::clone(&self.config);
        let lock_path = Arc::clone(&self.lock_path);
        tokio::task::spawn_blocking(move || {
            let _file_lock = if exclusive {
                AdvisoryFileLock::acquire_exclusive(&lock_path)?
            } else {
                AdvisoryFileLock::acquire_shared(&lock_path)?
            };
            sync_jsonl_state(&config.path, &mut guard)?;
            f(&config, &mut guard)
        })
        .await
        .map_err(|e| CoreError::Blackboard(format!("jsonl blocking task failed: {e}")))?
    }
}

#[async_trait]
impl BlackboardStore for JsonlGitStore {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>> {
        let key = key.to_owned();
        self.with_locked_tx(false, move |_, state| Ok(state.entries.get(&key).cloned()))
            .await
    }

    async fn write(&self, mut entry: BlackboardEntry) -> CoreResult<u64> {
        if entry.key.is_empty() {
            return Err(CoreError::Blackboard(
                "blackboard entry key must not be empty".to_owned(),
            ));
        }
        self.with_locked_tx(true, move |config, state| {
            let next_version = state
                .entries
                .get(&entry.key)
                .map_or(1, |prev| prev.version.saturating_add(1));
            entry.version = next_version;
            let rec = JsonlRecord::Write {
                entry: entry.clone(),
                ts: Utc::now(),
            };
            append_jsonl_record(&config.path, state, &rec)?;
            let key = entry.key.clone();
            state.entries.insert(key.clone(), entry);
            maybe_git_commit(config, "write", &key)?;
            Ok(next_version)
        })
        .await
    }

    async fn delete(&self, key: &str, author: &AgentId) -> CoreResult<bool> {
        let key = key.to_owned();
        let author = author.clone();
        self.with_locked_tx(true, move |config, state| {
            if !state.entries.contains_key(&key) {
                return Ok(false);
            }
            let rec = JsonlRecord::Delete {
                key: key.clone(),
                author,
                ts: Utc::now(),
            };
            append_jsonl_record(&config.path, state, &rec)?;
            state.entries.remove(&key);
            maybe_git_commit(config, "delete", &key)?;
            Ok(true)
        })
        .await
    }

    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>> {
        self.with_locked_tx(false, move |_, state| {
            let mut matches: Vec<BlackboardEntry> = state
                .entries
                .values()
                .filter(|entry| {
                    if let Some(layer) = query.layer
                        && entry.layer != layer
                    {
                        return false;
                    }
                    if let Some(kind) = query.kind
                        && entry.kind != kind
                    {
                        return false;
                    }
                    if let Some(prefix) = &query.prefix
                        && !entry.key.starts_with(prefix)
                    {
                        return false;
                    }
                    true
                })
                .cloned()
                .collect();

            matches.sort_by(|a, b| {
                a.layer
                    .cmp(&b.layer)
                    .then_with(|| Reverse(a.updated_at).cmp(&Reverse(b.updated_at)))
                    .then_with(|| a.key.cmp(&b.key))
            });
            matches.truncate(query.top_k);
            Ok(matches)
        })
        .await
    }

    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool> {
        if claim.key.is_empty() {
            return Err(CoreError::Blackboard(
                "intent claim key must not be empty".to_owned(),
            ));
        }
        // Never let a hostile lease reach the log: the persisted record and the in-memory state
        // both carry the clamped value.
        let claim = IntentClaim {
            lease_secs: clamp_intent_lease_secs(claim.lease_secs),
            ..claim
        };
        let now = Utc::now();
        self.with_locked_tx(true, move |config, state| {
            if let Some(existing) = state.intents.get(&claim.key)
                && !existing.is_expired_at(now)
                && existing.owner != claim.owner
            {
                return Ok(false);
            }
            let rec = JsonlRecord::ClaimIntent {
                claim: claim.clone(),
                ts: now,
            };
            append_jsonl_record(&config.path, state, &rec)?;
            let key = claim.key.clone();
            state.intents.insert(key.clone(), claim);
            maybe_git_commit(config, "claim_intent", &key)?;
            Ok(true)
        })
        .await
    }

    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool> {
        let now = Utc::now();
        let key = key.to_owned();
        let owner = owner.clone();
        self.with_locked_tx(true, move |config, state| {
            let outcome = match state.intents.get(&key) {
                Some(existing) if existing.is_expired_at(now) => {
                    Some((false, "release_expired_intent"))
                }
                Some(existing) if existing.owner == owner => Some((true, "release_intent")),
                _ => None,
            };
            let Some((released, commit_label)) = outcome else {
                return Ok(false);
            };
            let rec = JsonlRecord::ReleaseIntent {
                key: key.clone(),
                owner,
                ts: now,
            };
            append_jsonl_record(&config.path, state, &rec)?;
            state.intents.remove(&key);
            maybe_git_commit(config, commit_label, &key)?;
            Ok(released)
        })
        .await
    }

    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>> {
        let now = Utc::now();
        self.with_locked_tx(true, move |_, state| {
            state.intents.retain(|_, claim| !claim.is_expired_at(now));
            Ok(state.intents.values().cloned().collect())
        })
        .await
    }
}
