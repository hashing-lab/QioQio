use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use qioqio_core::{
    ChatMessage, CoreError, CoreResult, EventEnvelope, EventLog, EventPayload,
    JsonlTreeEventLog, Role, SessionOwnerInfo,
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
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

pub(crate) struct PersistentSubagentSession {
    pub log: Arc<JsonlTreeEventLog>,
    pub meta_path: PathBuf,
    pub prior_history: Vec<ChatMessage>,
    pub persisted_work_dir: Option<PathBuf>,
    pub persisted_env: BTreeMap<String, String>,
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(meta_path, std::fs::Permissions::from_mode(0o600));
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
    let existing_env = read_subagent_meta(meta_path)
        .map(|m| m.env)
        .unwrap_or_default();
    update_subagent_meta_status_with_env(meta_path, subagent_id, role, work_dir, status, existing_env);
}

pub(crate) fn update_subagent_meta_status_with_env(
    meta_path: &Path,
    subagent_id: &str,
    role: &str,
    work_dir: &Path,
    status: &str,
    env: BTreeMap<String, String>,
) {
    let meta = SubagentMeta {
        subagent_id: subagent_id.to_owned(),
        role: role.to_owned(),
        work_dir: work_dir.to_string_lossy().into_owned(),
        status: status.to_owned(),
        updated_at: Utc::now().to_rfc3339(),
        env,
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

    let (persisted_work_dir, persisted_env) = if is_resume {
        match read_subagent_meta(&meta_path) {
            Some(m) => {
                let wd = PathBuf::from(&m.work_dir);
                (wd.is_dir().then_some(wd), m.env)
            }
            None => (None, BTreeMap::new()),
        }
    } else {
        (None, BTreeMap::new())
    };

    Ok(PersistentSubagentSession {
        log,
        meta_path,
        prior_history,
        persisted_work_dir,
        persisted_env,
    })
}

fn push_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::SteeringInject { content, source } => {
            if qioqio_core::is_plugin_context_source(source) {
                rebuilt.push(ChatMessage::persisted_plugin_context(
                    source.clone(),
                    content.clone(),
                ));
            } else {
                rebuilt.push(ChatMessage::user(content.clone()));
            }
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
