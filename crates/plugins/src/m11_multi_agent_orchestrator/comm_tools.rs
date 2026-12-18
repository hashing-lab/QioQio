//! Tools exposing bidirectional M11 subagent communication:
//! - `message_leader` (mounted inside native subagents when `subagent_to_leader_messaging` is on)
//! - `steer_subagent` (mounted on the leader when `leader_to_subagent_steering` is on)
//! - `wait_subagent` (mounted on the leader to collect background subagent results / messages)

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::comm::{SubagentCommHub, SubagentMessageKind};

/// Tool mounted exclusively inside native subagents to proactively message the leader.
pub(crate) struct MessageLeaderTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
    pub(crate) subagent_id: String,
    pub(crate) role: String,
}

#[async_trait]
impl Tool for MessageLeaderTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "kind": {
                    "type": "string",
                    "enum": ["progress", "question", "finding", "alert"],
                    "default": "progress",
                    "description": "Message category: progress update, question for leader, verified finding, or urgent alert."
                },
                "message": {
                    "type": "string",
                    "description": "Concise message to deliver proactively to the leader session."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["message"]));
        ToolSpec::new(
            "message_leader",
            "Proactively send a progress update, finding, question, or alert back to the leader session while still running.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("message_leader", "missing required string 'message'"))?;
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .map(SubagentMessageKind::parse)
            .unwrap_or_default();
        let delivered = self
            .comm_hub
            .send_to_leader(&self.subagent_id, &self.role, kind, message)
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&delivered)?)
            .with_metadata("message_id", json!(delivered.id))
            .with_metadata("kind", json!(delivered.kind)))
    }
}

/// Tool exposed to the leader to send mid-flight steering messages to a running subagent
/// (live steering queue for Native; hard steering cancel+re-prompt on persistent session for ACP).
pub(crate) struct SteerSubagentTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
}

#[async_trait]
impl Tool for SteerSubagentTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "cancel": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, cancel/abort the running subagent instead of sending a steering directive."
                },
                "message": {
                    "type": "string",
                    "description": "Mid-flight steering directive or answer to deliver to the running subagent (optional when cancel=true)."
                },
                "target": {
                    "type": "string",
                    "description": "Running subagent_id (e.g. 'sub-hunter-1') or active roster role name."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["target"]));
        ToolSpec::new(
            "steer_subagent",
            "Send a mid-flight steering directive to a running subagent, or cancel/abort it when cancel=true.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let target = args
            .get("target")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("steer_subagent", "missing required string 'target'"))?;
        let cancel = args.get("cancel").and_then(Value::as_bool).unwrap_or(false);
        if cancel {
            let reason = args
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(cancelled_id) = self.comm_hub.cancel_subagent(target) else {
                return Err(CoreError::NotFound(format!(
                    "no running subagent matching '{target}'"
                )));
            };
            let payload = json!({
                "subagent_id": cancelled_id,
                "cancelled": true,
                "mode": "cancelled",
                "reason": reason,
            });
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                .with_metadata("subagent_id", json!(cancelled_id))
                .with_metadata("cancelled", json!(true))
                .with_metadata("mode", json!("cancelled")));
        }
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::tool("steer_subagent", "missing required string 'message'")
            })?;
        let res = self
            .comm_hub
            .steer_subagent(target, message, "leader")
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?)
            .with_metadata("subagent_id", json!(res.subagent_id))
            .with_metadata("mode", json!(res.mode)))
    }
}

/// Tool exposed to the leader to wait for background subagent completion or incoming messages.
pub(crate) struct WaitSubagentTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
}

#[async_trait]
impl Tool for WaitSubagentTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "subagent_id": {
                    "type": "string",
                    "description": "Optional subagent_id or role to wait on; omit to monitor all active subagents."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 300,
                    "default": 60,
                    "description": "Maximum seconds to wait before returning current status and messages."
                },
                "wake_on_message": {
                    "type": "boolean",
                    "default": true,
                    "description": "When true, return immediately if a running subagent sends a proactive message to the leader."
                },
                "wait_any": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, wake up as soon as any single matching subagent reaches a terminal state instead of waiting for all."
                },
                "after_seq": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optional monotonic lifecycle event cursor; returns incremental events after this sequence with latest_seq and events_reset."
                }
            }),
        );
        ToolSpec::new(
            "wait_subagent",
            "Wait for one or all background subagents to complete or deliver a proactive message to the leader.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let target = args.get("subagent_id").and_then(Value::as_str);
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, 300);
        let wake_on_message = args
            .get("wake_on_message")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let wait_any = args
            .get("wait_any")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let after_seq = args.get("after_seq").and_then(Value::as_u64);
        let res = self
            .comm_hub
            .wait_for_with_options(
                target,
                Duration::from_secs(timeout_secs),
                wake_on_message,
                wait_any,
                after_seq,
            )
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?)
            .with_metadata("completed", json!(res.completed))
            .with_metadata("any_completed", json!(res.any_completed))
            .with_metadata("timed_out", json!(res.timed_out))
            .with_metadata("message_count", json!(res.messages.len()))
            .with_metadata("latest_seq", json!(res.latest_seq))
            .with_metadata("events_reset", json!(res.events_reset)))
    }
}
