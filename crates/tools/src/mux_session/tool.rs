use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};
use crate::fs_tools::{build_object_schema, resolve_workspace_path};

use super::{
    MAX_PANE_LINES, MAX_WAIT_MS, MuxSendMode, MuxSessionManager, validate_tool_env_overrides,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MuxAction {
    #[serde(alias = "new-session")]
    NewSession,
    #[serde(alias = "send-keys")]
    SendKeys,
    #[serde(alias = "capture-pane")]
    CapturePane,
    #[serde(alias = "list-sessions")]
    ListSessions,
    #[serde(alias = "kill-session")]
    KillSession,
    #[serde(alias = "wait-for")]
    WaitFor,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MuxPatternKind {
    #[default]
    Substring,
    Regex,
}

#[derive(Debug, Deserialize)]
struct MuxToolArgs {
    action: MuxAction,
    #[serde(default, alias = "id")]
    session_id: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    keys: Option<String>,
    #[serde(default = "default_true")]
    enter: bool,
    #[serde(default)]
    send_mode: Option<MuxSendMode>,
    #[serde(default)]
    tail_lines: Option<usize>,
    #[serde(default)]
    wait_ms: Option<u64>,
    #[serde(default)]
    pattern: Option<String>,
    #[serde(default)]
    pattern_kind: Option<MuxPatternKind>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

fn default_true() -> bool {
    true
}

pub struct MuxSessionTool {
    manager: Arc<MuxSessionManager>,
}

impl MuxSessionTool {
    pub fn new(manager: Arc<MuxSessionManager>) -> Self {
        Self { manager }
    }

    pub fn manager(&self) -> &Arc<MuxSessionManager> {
        &self.manager
    }
}

#[async_trait]
impl Tool for MuxSessionTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "action",
                    json!({
                        "type": "string",
                        "enum": [
                            "new_session", "send_keys", "capture_pane",
                            "wait_for", "list_sessions", "kill_session"
                        ],
                        "description": "Multiplexer operation to perform."
                    }),
                ),
                (
                    "command",
                    json!({
                        "type": "string",
                        "description": "Shell command to launch for new_session."
                    }),
                ),
                (
                    "cwd",
                    json!({
                        "type": "string",
                        "description": "Workspace-bounded working directory for new_session."
                    }),
                ),
                (
                    "enter",
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "Whether send_keys appends Enter/CR."
                    }),
                ),
                (
                    "env",
                    json!({
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Extra environment variables for new_session."
                    }),
                ),
                (
                    "keys",
                    json!({
                        "type": "string",
                        "description": "Input text or control key (e.g. 'C-c') for send_keys."
                    }),
                ),
                (
                    "pattern",
                    json!({
                        "type": "string",
                        "description": "Substring or regex the pane text must contain for wait_for."
                    }),
                ),
                (
                    "pattern_kind",
                    json!({
                        "type": "string",
                        "enum": ["substring", "regex"],
                        "default": "substring",
                        "description": "How the wait_for pattern is interpreted."
                    }),
                ),
                (
                    "send_mode",
                    json!({
                        "type": "string",
                        "enum": ["auto", "paste_buffer"],
                        "default": "auto",
                        "description": "Input transport: auto chunking, or forced buffer bridge."
                    }),
                ),
                (
                    "session_id",
                    json!({
                        "type": "string",
                        "description": "Session identifier ([A-Za-z0-9_.-]+, 1..=64 chars)."
                    }),
                ),
                (
                    "tail_lines",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PANE_LINES,
                        "description": "Number of trailing scrollback lines for capture_pane."
                    }),
                ),
                (
                    "timeout_ms",
                    json!({
                        "type": "integer",
                        "minimum": 50,
                        "maximum": 60_000,
                        "description": "Deadline for wait_for."
                    }),
                ),
                (
                    "wait_ms",
                    json!({
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_WAIT_MS,
                        "description": "Optional settle delay (ms) after new_session/send_keys or before capture_pane. When > 0 on new_session or send_keys, automatically captures and returns trailing pane output in the same call."
                    }),
                ),
            ],
            &["action"],
        );
        ToolSpec::new(
            "mux_session",
            "Manage persistent background and interactive terminal sessions via host tmux, host rmux (rmux-sdk), or the built-in vt100 mux. Prefer mux_session over bash_pty backgrounding (nohup/setsid/&) for long-running servers, listeners, tunnels, relays, interactive SSH/shells, debuggers, and REPLs. Passing wait_ms > 0 (or tail_lines) on send_keys/new_session returns the trailing pane output directly without needing a separate capture_pane call.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["mux".to_owned(), "pty".to_owned(), "terminal".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }

        let parsed: MuxToolArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "mux_session".to_owned(),
                message: e.to_string(),
            })?;

        let require_id = || -> ToolsResult<String> {
            parsed.session_id.clone().ok_or_else(|| ToolError::InvalidInput {
                tool: "mux_session".to_owned(),
                message: "session_id is required for this action".to_owned(),
            })
        };

        let is_mutating = matches!(
            parsed.action,
            MuxAction::NewSession | MuxAction::SendKeys | MuxAction::KillSession
        );
        if ctx.read_only && is_mutating {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "mux_session".to_owned(),
                action: "mutate persistent terminal session".to_owned(),
            }
            .into());
        }

        let owner = Some(ctx.session_id.as_str());
        match parsed.action {
            MuxAction::NewSession => {
                let id = require_id()?;
                let command = parsed.command.as_deref().unwrap_or("").trim();
                if command.is_empty() {
                    return Err(ToolError::InvalidInput {
                        tool: "mux_session".to_owned(),
                        message: "command is required for new_session".to_owned(),
                    }
                    .into());
                }
                validate_tool_env_overrides("mux_session", &parsed.env)?;
                // Persistent mux sessions outlive isolated worker scratch dirs; when `cwd` is
                // omitted, prefer the durable `workspace_root` over an ephemeral `work_dir`.
                let resolved_cwd = match parsed.cwd.as_deref() {
                    Some(cwd_raw) => {
                        resolve_workspace_path("mux_session", cwd_raw, ctx, false, false)?
                    }
                    None if ctx.workspace_root.is_dir() => resolve_workspace_path(
                        "mux_session",
                        &ctx.workspace_root.to_string_lossy(),
                        ctx,
                        false,
                        false,
                    )?,
                    None => resolve_workspace_path("mux_session", ".", ctx, false, false)?,
                };
                let mut merged_env = ctx.env.clone();
                merged_env.extend(parsed.env);
                let info = self
                    .manager
                    .new_session_for_session(&id, command, &resolved_cwd, &merged_env, owner)
                    .await?;
                let should_capture = parsed.wait_ms.is_some_and(|ms| ms > 0)
                    || parsed.tail_lines.is_some();
                if let Some(ms) = parsed.wait_ms
                    && ms > 0
                {
                    tokio::time::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS))).await;
                }
                let mut payload = serde_json::to_value(&info)?;
                let mut captured = false;
                if should_capture
                    && let Ok(text) = self
                        .manager
                        .capture_pane_for_session(&id, parsed.tail_lines.or(Some(40)), owner)
                        .await
                    && !text.trim().is_empty()
                {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("pane_output".to_owned(), json!(text));
                    }
                    captured = true;
                }
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                    .with_metadata("session_id", json!(info.id))
                    .with_metadata("backend", json!(info.backend))
                    .with_metadata("alive", json!(info.alive))
                    .with_metadata("captured", json!(captured)))
            }
            MuxAction::SendKeys => {
                let id = require_id()?;
                let keys = parsed.keys.as_deref().unwrap_or("");
                let mode = parsed.send_mode.unwrap_or_default();
                let should_capture = parsed.wait_ms.is_some_and(|ms| ms > 0)
                    || parsed.tail_lines.is_some();
                let before_pane = if should_capture {
                    self.manager
                        .capture_pane_for_session(&id, None, owner)
                        .await
                        .ok()
                } else {
                    None
                };
                self.manager
                    .send_keys_with_mode_for_session(&id, keys, parsed.enter, mode, owner)
                    .await?;
                if let Some(ms) = parsed.wait_ms
                    && ms > 0
                {
                    tokio::time::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS))).await;
                }
                if should_capture
                    && let Ok(after_pane) = self
                        .manager
                        .capture_pane_for_session(&id, None, owner)
                        .await
                {
                    let max_lines = parsed.tail_lines.unwrap_or(60).clamp(1, MAX_PANE_LINES);
                    let delta = match before_pane.as_deref() {
                        Some(before) => extract_pane_delta(before, &after_pane, max_lines),
                        None => tail_slice_lines(&after_pane, max_lines),
                    };
                    let content = if delta.trim().is_empty() {
                        format!("sent keys to session '{id}'")
                    } else {
                        format!("sent keys to session '{id}'\n--- pane output ---\n{delta}")
                    };
                    return Ok(ToolOutput::ok(content)
                        .with_metadata("session_id", json!(id))
                        .with_metadata("backend", json!(self.manager.backend_kind()))
                        .with_metadata("captured", json!(true)));
                }
                Ok(ToolOutput::ok(format!("sent keys to session '{id}'"))
                    .with_metadata("session_id", json!(id))
                    .with_metadata("backend", json!(self.manager.backend_kind())))
            }
            MuxAction::CapturePane => {
                let id = require_id()?;
                if let Some(ms) = parsed.wait_ms
                    && ms > 0
                {
                    tokio::time::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS))).await;
                }
                let text = self
                    .manager
                    .capture_pane_for_session(&id, parsed.tail_lines, owner)
                    .await?;
                Ok(ToolOutput::ok(text)
                    .with_metadata("session_id", json!(id))
                    .with_metadata("backend", json!(self.manager.backend_kind())))
            }
            MuxAction::WaitFor => {
                let id = require_id()?;
                let pattern = parsed.pattern.as_deref().unwrap_or("");
                let is_regex = matches!(parsed.pattern_kind, Some(MuxPatternKind::Regex));
                let timeout_ms = parsed.timeout_ms.unwrap_or(10_000);
                let text = self
                    .manager
                    .wait_for_session(&id, pattern, is_regex, timeout_ms, owner)
                    .await?;
                Ok(ToolOutput::ok(text)
                    .with_metadata("session_id", json!(id))
                    .with_metadata("backend", json!(self.manager.backend_kind()))
                    .with_metadata("matched", json!(true)))
            }
            MuxAction::ListSessions => {
                let list = self.manager.list_sessions_for_session(owner).await?;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&list)?)
                    .with_metadata("count", json!(list.len()))
                    .with_metadata("backend", json!(self.manager.backend_kind())))
            }
            MuxAction::KillSession => {
                let id = require_id()?;
                self.manager.kill_session_for_session(&id, owner).await?;
                Ok(ToolOutput::ok(format!("killed session '{id}'"))
                    .with_metadata("session_id", json!(id))
                    .with_metadata("backend", json!(self.manager.backend_kind())))
            }
        }
    }
}

fn tail_slice_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// Computes the newly appended pane lines between `before` and `after`, eliminating repeated
/// scrollback headers/MOTDs on interactive `send_keys` turns while falling back to the trailing
/// `max_lines` slice whenever full-screen TUIs redraw in place.
fn extract_pane_delta(before: &str, after: &str, max_lines: usize) -> String {
    if before.trim().is_empty() || before == after {
        return tail_slice_lines(after, max_lines);
    }
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    if before_lines.is_empty() || after_lines.is_empty() {
        return tail_slice_lines(after, max_lines);
    }

    // 1. Common leading prefix (normal non-scrolled terminal append).
    let mut common = 0usize;
    while common < before_lines.len()
        && common < after_lines.len()
        && before_lines[common] == after_lines[common]
    {
        common += 1;
    }
    if common > 0 && common >= before_lines.len().saturating_sub(1) && common < after_lines.len() {
        let delta = &after_lines[common..];
        let start = delta.len().saturating_sub(max_lines);
        return delta[start..].join("\n");
    }

    // 2. Scrolled terminal: match a 2-line anchor from the end of `before` (excluding its last
    //    prompt line, which usually gets the echoed command appended) inside `after`.
    if before_lines.len() >= 3 {
        let anchor_end = before_lines.len() - 1;
        let anchor = &before_lines[anchor_end - 2..anchor_end];
        if let Some(pos) = after_lines.windows(2).rposition(|w| w == anchor) {
            let new_start = (pos + 2).min(after_lines.len());
            if new_start < after_lines.len() {
                let delta = &after_lines[new_start..];
                let start = delta.len().saturating_sub(max_lines);
                return delta[start..].join("\n");
            }
        }
    }

    tail_slice_lines(after, max_lines)
}

#[cfg(test)]
mod tests {
    use super::extract_pane_delta;

    #[test]
    fn extract_pane_delta_omits_repeated_scrollback_and_keeps_new_output() {
        let before = "Welcome to Alpine!\nLine 2\n~ $ ";
        let after = "Welcome to Alpine!\nLine 2\n~ $ echo HELLO_DELTA\nHELLO_DELTA\n~ $ ";
        let delta = extract_pane_delta(before, after, 60);
        assert!(!delta.contains("Welcome to Alpine!"), "stale MOTD repeated: {delta}");
        assert!(delta.contains("HELLO_DELTA"), "new output missing: {delta}");
    }
}
