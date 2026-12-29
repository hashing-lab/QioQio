use std::sync::{Arc, RwLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

use qioqio_core::{EventEnvelope, EventId, SessionId, SessionStatus};

use crate::error::{DaemonError, DaemonResult};

/// Wire protocol version for NDJSON and WebSocket frames.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum permitted single-frame payload size (4 MiB).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Attachment metadata sent alongside a follow-up prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Authoritative per-session runtime capability status advertised over daemon IPC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCapability {
    Supported,
    Unsupported,
    #[default]
    Unknown,
}

/// Point-in-time context token metrics reported by an authoritative session owner.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContextSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context_tokens_est: Option<u64>,
    /// Prompt input tokens from the single latest model request in active lineage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u64>,
    /// Cumulative prompt input tokens summed across all model requests in the latest turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit_tokens: Option<u64>,
}

/// Structured outcome returned by an authoritative session owner for `ClientFrame::Compact`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonCompactOutcome {
    pub compacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned_up_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub before_messages: usize,
    pub after_messages: usize,
    pub kept_messages_count: usize,
    pub before_estimated_tokens: u64,
    pub after_estimated_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub idempotent_replay: bool,
}

/// Point-in-time session summary returned in `Welcome` and `StatusUpdate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStatusSnapshot {
    pub status: SessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_event_id: Option<EventId>,
    pub current_seq: u64,
    pub pending_hitl_count: usize,
    pub attached_clients: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub compaction_capability: SessionCapability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context_tokens_est: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit_tokens: Option<u64>,
}

/// Lifecycle status of a thread-bound Mission in `qioqiod`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    #[default]
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

/// Execution status of a single unit within a Mission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitStatus {
    #[default]
    Queued,
    Running,
    Paused,
    Suspended,
    Succeeded,
    Failed,
    BudgetExhausted,
    Cancelled,
}

/// Summary row for a single Mission unit projected over daemon IPC.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionUnitSummary {
    pub unit_id: String,
    pub title: String,
    pub status: UnitStatus,
    pub epoch: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_lock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vantage: Option<String>,
    pub verified_findings: usize,
    pub candidate_findings: usize,
    pub tokens_used: u64,
    pub wall_secs_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Summary row for a Cloud Web Worker task projected over daemon IPC.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudWorkerTaskSummary {
    pub task_id: String,
    pub kind: String,
    /// `"queued" | "leased" | "completed" | "failed" | "cancelled"`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    pub artifact_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_mission_id: Option<String>,
}

/// Authoritative Mission Queue + Cloud Web Worker summary snapshot pushed to attached clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionSummarySnapshot {
    /// `None` when only standalone `cloud_tasks` exist without an active Mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<MissionStatus>,
    pub active_slots: usize,
    pub max_slots: usize,
    pub queued_count: usize,
    /// Count of `Paused | Suspended | BudgetExhausted` units.
    pub stalled_count: usize,
    pub completed_count: usize,
    pub total_tokens_used: u64,
    pub mission_token_budget: u64,
    pub wall_secs_used: u64,
    pub mission_wall_budget_secs: u64,
    #[serde(default)]
    pub units: Vec<MissionUnitSummary>,
    #[serde(default)]
    pub cloud_tasks: Vec<CloudWorkerTaskSummary>,
    pub updated_at_ms: u64,
}

/// OS-neutral client-to-daemon NDJSON/WebSocket control frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello {
        protocol_version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_token: Option<String>,
        client_os: String,
        #[serde(default)]
        subscribe_from_seq: u64,
    },
    FollowUp {
        prompt: String,
        #[serde(default)]
        attachments: Vec<AttachmentRef>,
    },
    Steer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_agent: Option<String>,
        message: String,
    },
    HitlDecision {
        request_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_input: Option<String>,
    },
    CancelCurrentTurn {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_agent: Option<String>,
    },
    Rewind {
        target_event_id: String,
        #[serde(default)]
        include_workspace: bool,
    },
    Compact {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_tokens: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep_recent: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    Pause {
        #[serde(default)]
        release_lock: bool,
    },
    Resume,
    MissionControl {
        mission_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit_id: Option<String>,
        action: String,
        #[serde(default)]
        release_lock: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        additional_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        additional_wall_secs: Option<u64>,
    },
    ReloadMcp,
    Detach,
    ShutdownDaemon,
    Ping {
        ts_ms: u64,
    },
}

/// OS-neutral daemon-to-client NDJSON/WebSocket frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    Welcome {
        session_id: SessionId,
        server_os: String,
        current_head_seq: u64,
        status_snapshot: SessionStatusSnapshot,
    },
    StatusUpdate {
        status_snapshot: SessionStatusSnapshot,
    },
    CompactResult(DaemonCompactOutcome),
    MissionSummarySnapshot(MissionSummarySnapshot),
    EventDelta {
        seq: u64,
        event: EventEnvelope,
    },
    PendingHitl {
        request_id: String,
        prompt: String,
        high_risk_reason: String,
        /// Structured ask-user payload (e.g. `ask_user` tool or `M18` refusal cards) so
        /// attached clients render a real multi-option question card instead of a binary
        /// approval. Empty for plain tool approvals.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_option: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        high_risk: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_ask_user: bool,
    },
    ActionableAlert {
        kind: String,
        message: String,
        #[serde(default)]
        options: Vec<String>,
    },
    Error {
        code: String,
        message: String,
    },
    Pong {
        ts_ms: u64,
    },
}

/// Mandatory outbound sanitization hook applied before any `ServerFrame` or webhook payload leaves
/// daemon memory.
pub trait OutboundRedactor: Send + Sync {
    /// Scrubs sensitive credentials or tokens from arbitrary text.
    fn redact_text(&self, input: &str) -> String;

    /// Recursively scrubs all string values inside a JSON tree.
    fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(s) => {
                let scrubbed = self.redact_text(s);
                if scrubbed != *s {
                    *s = scrubbed;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_value(item);
                }
            }
            Value::Object(map) => {
                for (key, val) in map {
                    // A secret filed under a sensitive key is scrubbed wholesale: the `key=value`
                    // text patterns never see the key once it is JSON-quoted on the wire.
                    if !matches!(val, Value::Null | Value::Bool(_) | Value::Number(_))
                        && is_sensitive_json_key(key)
                    {
                        *val = Value::String("[REDACTED]".to_owned());
                    } else {
                        self.redact_value(val);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    /// Returns a cloned `ServerFrame` with every nested string field redacted.
    fn redact_server_frame(&self, frame: &ServerFrame) -> DaemonResult<ServerFrame> {
        let mut val = serde_json::to_value(frame)?;
        self.redact_value(&mut val);
        Ok(serde_json::from_value(val)?)
    }
}

/// `true` for object keys that name a credential (`password`, `api_key`, `auth_token`,
/// `GITHUB_TOKEN`, `client_secret`, ...), compared on their alphanumeric lowercase form.
fn is_sensitive_json_key(key: &str) -> bool {
    const EXACT: [&str; 7] = [
        "password", "passwd", "apikey", "token", "authorization", "secret", "credentials",
    ];
    const SUFFIX: [&str; 8] = [
        "password", "passwd", "apikey", "token", "secret", "credential", "credentials",
        "privatekey",
    ];
    let norm: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    EXACT.contains(&norm.as_str()) || SUFFIX.iter().any(|s| norm.ends_with(s))
}

/// Default pattern-and-literal outbound secret redactor.
#[derive(Clone, Debug)]
pub struct DefaultSecretRedactor {
    literals: Arc<RwLock<Vec<String>>>,
    patterns: Arc<Vec<(Regex, &'static str)>>,
}

impl Default for DefaultSecretRedactor {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultSecretRedactor {
    /// Creates a redactor preloaded with common API key, token, and private-key regex rules.
    pub fn new() -> Self {
        Self::with_literals(std::iter::empty::<String>())
    }

    /// Creates a redactor preloaded with common regex rules plus explicit literal secret strings.
    pub fn with_literals<I, S>(literals: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut sorted: Vec<String> = literals
            .into_iter()
            .map(Into::into)
            .filter(|s| s.len() >= 6)
            .collect();
        sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
        sorted.dedup();

        let raw_patterns: [(&str, &str); 9] = [
            (
                r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
                "[REDACTED_PRIVATE_KEY]",
            ),
            (r"sk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}", "[REDACTED_KEY]"),
            (
                r"(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})",
                "[REDACTED_GH_TOKEN]",
            ),
            (r"AKIA[0-9A-Z]{16}", "[REDACTED_AWS_KEY]"),
            (r"AIza[0-9A-Za-z_-]{30,}", "[REDACTED_GOOGLE_KEY]"),
            (
                r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{16,}",
                "${1}[REDACTED]",
            ),
            // The key may be JSON-quoted on the wire (`"api_key": "..."`): tolerate the quote.
            (
                r#"(?i)((?:api[_-]?key|access[_-]?token|auth[_-]?token|secret[_-]?key|client[_-]?secret|password|passwd|token)["']?\s*[:=]\s*["']?)([A-Za-z0-9._~+/=-]{12,})"#,
                "${1}[REDACTED]",
            ),
            // Credentials in a URL userinfo (`postgres://app:pass@db`, `https://admin:pw@host`).
            (r#"(?i)\b([a-z][a-z0-9+.-]*://)[^/\s:@"']+:[^/\s@"']+@"#, "${1}[REDACTED]@"),
            // `curl -u user:pass` / `--user user:pass`.
            (r#"(?i)(\s(?:-u|--user)\s+)[^\s"':]+:[^\s"']+"#, "${1}[REDACTED]"),
        ];

        let patterns = raw_patterns
            .into_iter()
            .filter_map(|(pat, rep)| Regex::new(pat).ok().map(|re| (re, rep)))
            .collect();

        Self {
            literals: Arc::new(RwLock::new(sorted)),
            patterns: Arc::new(patterns),
        }
    }

    /// Registers an additional exact secret literal to scrub from future outbound frames.
    pub fn add_literal(&self, literal: impl Into<String>) {
        let s = literal.into();
        if s.len() < 6 {
            return;
        }
        if let Ok(mut guard) = self.literals.write()
            && !guard.contains(&s)
        {
            guard.push(s);
            guard.sort_by_key(|item| std::cmp::Reverse(item.len()));
        }
    }

    /// Registers an explicit high-confidence secret (`len >= 4`, excluding common boolean/null
    /// literals `true`/`false`/`null`/`none`) so short cookies/tokens are always scrubbed.
    pub fn register_explicit_secret(&self, literal: impl Into<String>) {
        self.register_explicit_secrets(std::iter::once(literal.into()));
    }

    /// Batch-registers explicit high-confidence secrets (`len >= 4`, excluding boolean/null literals).
    pub fn register_explicit_secrets(&self, literals: impl IntoIterator<Item = String>) {
        if let Ok(mut guard) = self.literals.write() {
            let mut changed = false;
            for raw in literals {
                let trimmed = raw.trim();
                if is_valid_explicit_secret(trimmed) && !guard.iter().any(|x| x == trimmed) {
                    guard.push(trimmed.to_owned());
                    changed = true;
                }
            }
            if changed {
                guard.sort_by_key(|item| std::cmp::Reverse(item.len()));
            }
        }
    }
}

/// Returns `true` when an explicitly supplied secret (`>= 4` chars) is valid for literal scrubbing.
pub fn is_valid_explicit_secret(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 4 {
        return false;
    }
    !matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "none"
    )
}

impl OutboundRedactor for DefaultSecretRedactor {
    fn redact_text(&self, input: &str) -> String {
        let mut out = input.to_owned();
        if let Ok(guard) = self.literals.read() {
            for secret in guard.iter() {
                if !secret.is_empty() && out.contains(secret.as_str()) {
                    out = out.replace(secret.as_str(), "[REDACTED]");
                }
            }
        }
        for (regex, replacement) in self.patterns.iter() {
            if regex.is_match(&out) {
                out = regex.replace_all(&out, *replacement).into_owned();
            }
        }
        out
    }
}

/// Constant-time comparison using SHA-256 digests and an unoptimized XOR fold.
///
/// Comparing SHA-256 digests avoids leaking token length or prefix matches through timing.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let da = Sha256::digest(a);
    let db = Sha256::digest(b);
    let mut diff: u8 = 0;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= std::hint::black_box(*x ^ *y);
    }
    diff == 0
}

/// Encodes a `ClientFrame` as a single compact UTF-8 NDJSON line terminated by `\n`.
pub fn encode_client_frame(frame: &ClientFrame) -> DaemonResult<String> {
    let mut line = serde_json::to_string(frame)?;
    line.push('\n');
    Ok(line)
}

/// Redacts and encodes a `ServerFrame` as a single compact UTF-8 NDJSON line terminated by `\n`.
pub fn encode_server_frame(
    frame: &ServerFrame,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<String> {
    let mut line = encode_server_frame_inline(frame, redactor)?;
    line.push('\n');
    Ok(line)
}

/// Redacts and encodes a `ServerFrame` as compact JSON without a trailing newline (for WebSocket).
pub fn encode_server_frame_inline(
    frame: &ServerFrame,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<String> {
    let sanitized = redactor.redact_server_frame(frame)?;
    Ok(serde_json::to_string(&sanitized)?)
}

/// Decodes a `ClientFrame`, stripping any trailing `\r` or `\n` line terminators.
pub fn decode_client_frame(raw: &str) -> DaemonResult<ClientFrame> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(DaemonError::Protocol("empty client frame".to_owned()));
    }
    Ok(serde_json::from_str(trimmed)?)
}

/// Decodes a `ServerFrame`, stripping any trailing `\r` or `\n` line terminators.
pub fn decode_server_frame(raw: &str) -> DaemonResult<ServerFrame> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(DaemonError::Protocol("empty server frame".to_owned()));
    }
    Ok(serde_json::from_str(trimmed)?)
}

/// Reads a single UTF-8 NDJSON line up to `max_bytes`, stripping `\r\n` or `\n`.
///
/// Returns `Ok(None)` cleanly on EOF with no trailing bytes.
pub async fn read_ndjson_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> DaemonResult<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(DaemonError::Protocol(format!(
                    "NDJSON frame exceeds max size of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        if buf.len().saturating_add(available.len()) > max_bytes {
            return Err(DaemonError::Protocol(format!(
                "NDJSON frame exceeds max size of {max_bytes} bytes"
            )));
        }
        let len = available.len();
        buf.extend_from_slice(available);
        reader.consume(len);
    }

    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }

    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| DaemonError::Protocol(format!("invalid UTF-8 frame: {e}")))
}
