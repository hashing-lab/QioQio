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
                        "description": "Optional settle delay (ms) after send_keys or before capture_pane."
                    }),
                ),
            ],
            &["action"],
        );
        ToolSpec::new(
            "mux_session",
            "Manage persistent background and interactive terminal sessions via host tmux, host rmux (rmux-sdk), or the built-in vt100 mux. Prefer mux_session over bash_pty backgrounding (nohup/setsid/&) for long-running servers, listeners, tunnels, relays, interactive SSH/shells, debuggers, and REPLs.",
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
                if let Some(ms) = parsed.wait_ms
                    && ms > 0
                {
                    tokio::time::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS))).await;
                }
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&info)?)
                    .with_metadata("session_id", json!(info.id))
                    .with_metadata("backend", json!(info.backend))
                    .with_metadata("alive", json!(info.alive)))
            }
            MuxAction::SendKeys => {
                let id = require_id()?;
                let keys = parsed.keys.as_deref().unwrap_or("");
                let mode = parsed.send_mode.unwrap_or_default();
                self.manager
                    .send_keys_with_mode_for_session(&id, keys, parsed.enter, mode, owner)
                    .await?;
                if let Some(ms) = parsed.wait_ms
                    && ms > 0
                {
                    tokio::time::sleep(Duration::from_millis(ms.min(MAX_WAIT_MS))).await;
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
