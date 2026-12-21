use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    ChatMessage, CoreError, CoreResult, Durability, EventEnvelope, EventLog, EventPayload,
    HarnessPlugin, HookDecision, JsonlTreeEventLog, ModelHookContext, PluginContext,
    PluginMetadata, Role, SessionOwnerInfo,
};
use serde::{Deserialize, Serialize};

const INTERRUPTED_TOOL_PLACEHOLDER: &str = "[tool call interrupted before completion]";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SubagentMeta {
    pub subagent_id: String,
    pub role: String,
    pub work_dir: String,
    pub status: String,
    pub updated_at: String,
}

pub(crate) struct PersistentSubagentSession {
    pub log: Arc<JsonlTreeEventLog>,
    pub meta_path: PathBuf,
    pub prior_history: Vec<ChatMessage>,
    pub persisted_work_dir: Option<PathBuf>,
}

pub(crate) fn validate_resume_subagent_id(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::tool(
            "spawn_subagent",
            "resume_subagent_id must not be empty",
        ));
    }
    if trimmed.contains('\0')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CoreError::SafetyViolation(format!(
            "invalid resume_subagent_id '{trimmed}': expected [A-Za-z0-9_-]+"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn write_subagent_meta_atomic(meta_path: &Path, meta: &SubagentMeta) -> CoreResult<()> {
    if let Some(parent) = meta_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = meta_path.with_extension(format!("json.tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(meta)?;
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&tmp_path, meta_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }
    Ok(())
}

pub(crate) fn read_subagent_meta(meta_path: &Path) -> Option<SubagentMeta> {
    let bytes = std::fs::read(meta_path).ok()?;
    serde_json::from_slice::<SubagentMeta>(&bytes).ok()
}

pub(crate) fn update_subagent_meta_status(
    meta_path: &Path,
    subagent_id: &str,
    role: &str,
    work_dir: &Path,
    status: &str,
) {
    let meta = SubagentMeta {
        subagent_id: subagent_id.to_owned(),
        role: role.to_owned(),
        work_dir: work_dir.to_string_lossy().into_owned(),
        status: status.to_owned(),
        updated_at: Utc::now().to_rfc3339(),
    };
    let _ = write_subagent_meta_atomic(meta_path, &meta);
}

pub(crate) async fn open_subagent_persistent_log(
    logs_dir: &Path,
    subagent_id: &str,
    is_resume: bool,
) -> CoreResult<PersistentSubagentSession> {
    let clean_id = validate_resume_subagent_id(subagent_id)?;
    let dir = logs_dir.join(&clean_id);
    let log_path = dir.join("events.jsonl");
    let meta_path = dir.join("meta.json");

    if is_resume && !log_path.is_file() {
        return Err(CoreError::NotFound(format!(
            "resumable subagent log '{}' not found for '{clean_id}'",
            log_path.display()
        )));
    }
    if !is_resume {
        std::fs::create_dir_all(&dir)?;
    }

    let log = Arc::new(JsonlTreeEventLog::open_exclusive(
        &log_path,
        SessionOwnerInfo::current("m11-subagent", Some(&clean_id)),
    )?);

    let prior_history = if is_resume {
        match log.head().await? {
            Some(head_id) => {
                let lineage = log.lineage(&head_id).await?;
                rebuild_messages_from_lineage(&lineage)
            }
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let persisted_work_dir = if is_resume {
        read_subagent_meta(&meta_path)
            .map(|m| PathBuf::from(m.work_dir))
            .filter(|p| p.is_dir())
    } else {
        None
    };

    Ok(PersistentSubagentSession {
        log,
        meta_path,
        prior_history,
        persisted_work_dir,
    })
}

fn push_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } | EventPayload::SteeringInject { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::ModelResponse {
            content,
            reasoning_content,
            tool_calls,
            opaque_state,
            ..
        } => {
            let mut msg = if tool_calls.is_empty() {
                ChatMessage::assistant(content.clone())
            } else {
                ChatMessage::assistant_tool_calls(content.clone(), tool_calls.clone())
            };
            msg.reasoning_content = reasoning_content.clone();
            msg.opaque_state = opaque_state.clone();
            rebuilt.push(msg);
        }
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } if output.metadata.get("after_model_rejected") != Some(&serde_json::Value::Bool(true)) => {
            rebuilt.push(ChatMessage::tool_result(
                call_id.clone(),
                tool_name.clone(),
                output.content.clone(),
            ));
        }
        EventPayload::ExternalAgentOutput {
            stream,
            content,
            is_final: true,
            ..
        } if stream == "stdout" && !content.trim().is_empty() => {
            rebuilt.push(ChatMessage::assistant(content.clone()));
        }
        _ => {}
    }
}

fn sanitize_unpaired_tool_calls(messages: &mut Vec<ChatMessage>) {
    let mut sanitized = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let msg = messages[i].clone();
        if msg.role == Role::Assistant && !msg.tool_calls.is_empty() {
            let mut expected = msg.tool_calls.clone();
            sanitized.push(msg);
            i += 1;
            while i < messages.len() && messages[i].role == Role::Tool {
                if let Some(position) = expected
                    .iter()
                    .position(|call| messages[i].tool_call_id.as_ref() == Some(&call.call_id))
                {
                    expected.remove(position);
                    sanitized.push(messages[i].clone());
                }
                i += 1;
            }
            for tc in expected {
                sanitized.push(ChatMessage::tool_result(
                    tc.call_id,
                    tc.name,
                    INTERRUPTED_TOOL_PLACEHOLDER,
                ));
            }
        } else {
            if msg.role != Role::Tool {
                sanitized.push(msg);
            }
            i += 1;
        }
    }
    *messages = sanitized;
}

pub(crate) fn rebuild_messages_from_lineage(lineage: &[EventEnvelope]) -> Vec<ChatMessage> {
    let mut rebuilt = Vec::new();
    for (idx, env) in lineage.iter().enumerate() {
        match &env.payload {
            EventPayload::CompactionCheckpoint {
                summary,
                pruned_up_to,
                kept_messages,
                ..
            } => {
                rebuilt.clear();
                rebuilt.push(ChatMessage::system(format!(
                    "Compaction summary:\n{summary}"
                )));
                if !kept_messages.is_empty() {
                    rebuilt.extend(kept_messages.iter().cloned());
                } else if let Some(pruned_idx) =
                    lineage[..idx].iter().position(|e| &e.id == pruned_up_to)
                {
                    for kept_env in &lineage[pruned_idx + 1..idx] {
                        push_message_from_payload(&kept_env.payload, &mut rebuilt);
                    }
                }
            }
            other => push_message_from_payload(other, &mut rebuilt),
        }
    }
    sanitize_unpaired_tool_calls(&mut rebuilt);
    rebuilt
}

/// Injects restored prior-turn lineage messages for resumed subagents right before the
/// first non-system message while preserving `static_system_prefix` invariance.
pub(crate) struct SubagentHistoryPlugin {
    meta: PluginMetadata,
    prior_history: Vec<ChatMessage>,
}

impl SubagentHistoryPlugin {
    pub(crate) fn new(prior_history: Vec<ChatMessage>) -> Self {
        Self {
            meta: PluginMetadata {
                id: "m11_subagent_history".to_owned(),
                name: "subagent_history".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Splices restored prior-turn subagent history before the active turn without mutating static_system_prefix.".to_owned(),
            },
            prior_history,
        }
    }
}

#[async_trait]
impl HarnessPlugin for SubagentHistoryPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.prior_history.is_empty() {
            return Ok(HookDecision::Continue);
        }
        if model_ctx
            .messages
            .iter()
            .any(|m| m.role == Role::System && m.content.starts_with("Compaction summary:\n"))
        {
            return Ok(HookDecision::Continue);
        }
        let insert_at = model_ctx
            .messages
            .iter()
            .position(|m| m.role != Role::System)
            .unwrap_or(model_ctx.messages.len());
        model_ctx
            .messages
            .splice(insert_at..insert_at, self.prior_history.iter().cloned());
        Ok(HookDecision::Continue)
    }
}
