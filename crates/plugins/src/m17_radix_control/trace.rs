//! Structured append-only `.qioqio/radix_trace.jsonl` telemetry sink for `M17`.
//!
//! Respects `untrusted_repo` containment (fail-closed on workspace-nested writes when untrusted),
//! redacts lines through `M10::Redactor` when available, and uses `O_APPEND` single-write JSONL.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::m10_safety_guard::{Redactor, canonicalize_with_nonexistent_tail};

use super::observer::now_epoch_ms;

pub const RADIX_TRACE_FILENAME: &str = "radix_trace.jsonl";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadixTraceEvent {
    pub ts_ms: u64,
    pub epoch: u64,
    pub step: u64,
    pub event: String,
    pub stage: String,
    #[serde(default)]
    pub vantage: String,
    #[serde(default)]
    pub details: Value,
}

impl RadixTraceEvent {
    pub fn new(
        event: impl Into<String>,
        epoch: u64,
        step: u64,
        stage: impl Into<String>,
        vantage: impl Into<String>,
        details: Value,
    ) -> Self {
        Self {
            ts_ms: now_epoch_ms(),
            epoch,
            step,
            event: event.into(),
            stage: stage.into(),
            vantage: vantage.into(),
            details,
        }
    }
}

#[derive(Clone)]
pub struct RadixTraceSink {
    path: PathBuf,
    redactor: Option<Arc<Redactor>>,
}

impl std::fmt::Debug for RadixTraceSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RadixTraceSink")
            .field("path", &self.path)
            .field("has_redactor", &self.redactor.is_some())
            .finish()
    }
}

impl RadixTraceSink {
    pub fn new(path: PathBuf, redactor: Option<Arc<Redactor>>) -> Self {
        Self { path, redactor }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn emit(&self, event: &RadixTraceEvent) {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(path = %self.path.display(), error = %err, "failed to create radix_trace parent dir");
            return;
        }
        let Ok(raw_line) = serde_json::to_string(event) else {
            return;
        };
        let line = match &self.redactor {
            Some(r) => r.redact_str_sync(&raw_line),
            None => raw_line,
        };
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        match opts.open(&self.path) {
            Ok(mut file) => {
                let mut buf = line.into_bytes();
                buf.push(b'\n');
                if let Err(err) = file.write_all(&buf) {
                    tracing::warn!(path = %self.path.display(), error = %err, "failed to append radix_trace.jsonl");
                }
            }
            Err(err) => {
                tracing::warn!(path = %self.path.display(), error = %err, "failed to open radix_trace.jsonl");
            }
        }
    }
}

fn is_nested_inside(candidate: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let norm_root = canonicalize_with_nonexistent_tail(root).unwrap_or_else(|_| root.to_path_buf());
    let Ok(norm_cand) = canonicalize_with_nonexistent_tail(candidate) else {
        return true;
    };
    norm_cand == norm_root || norm_cand.starts_with(&norm_root)
}

/// Resolves the trace path (`<session_dir>/radix_trace.jsonl` or `<workspace_root>/.qioqio/radix_trace.jsonl`).
/// Fails closed (returns `None`) if `untrusted_repo` is `true` and the resolved path lies inside
/// `workspace_root` or `work_dir`.
pub fn resolve_trace_path(
    trace_enabled: bool,
    untrusted_repo: bool,
    session_dir: Option<&Path>,
    state_path: Option<&Path>,
    workspace_root: &Path,
    work_dir: &Path,
) -> Option<PathBuf> {
    if !trace_enabled {
        return None;
    }
    let candidate = if let Some(sdir) = session_dir.filter(|p| !p.as_os_str().is_empty()) {
        sdir.join(RADIX_TRACE_FILENAME)
    } else if let Some(parent) = state_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
    {
        parent.join(RADIX_TRACE_FILENAME)
    } else if untrusted_repo || workspace_root.as_os_str().is_empty() {
        return None;
    } else {
        workspace_root.join(".qioqio").join(RADIX_TRACE_FILENAME)
    };

    if untrusted_repo
        && (is_nested_inside(&candidate, workspace_root) || is_nested_inside(&candidate, work_dir))
    {
        tracing::warn!(
            path = %candidate.display(),
            "refusing to write radix_trace.jsonl inside untrusted repository workspace"
        );
        return None;
    }

    Some(candidate)
}

pub fn trace_event_from_state(
    event: impl Into<String>,
    state: &super::state::RadixState,
    vantage: impl Into<String>,
    details: Value,
) -> RadixTraceEvent {
    RadixTraceEvent {
        ts_ms: now_epoch_ms(),
        epoch: state.telemetry.progress_epoch,
        step: state.telemetry.total_steps as u64,
        event: event.into(),
        stage: state.telemetry.stage.as_str().to_owned(),
        vantage: vantage.into(),
        details,
    }
}

pub fn empty_details() -> Value {
    json!({})
}
