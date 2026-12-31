//! Read-only transcript loader for external ACP subagents (ZCode SQLite, JSONL,
//! and parent session `events.jsonl` / `work_log` fallback).
//!
//! Strictly read-only: never mutates external databases, never fabricates live
//! write capabilities, and bounds read size/timeout so UI frames never block.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::DesktopConfig;
use crate::domain::{ToolStatus, WorkLogEntry};

use super::child_threads::ChildEvent;

const MAX_EXTERNAL_EVENTS: usize = 320;
const MAX_TEXT_CHARS: usize = 24_000;
const MAX_TOOL_TARGET_CHARS: usize = 160;
const MAX_TOOL_OUTPUT_CHARS: usize = 1_600;
const MAX_JSONL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalChildStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalChildTranscript {
    pub(crate) agent_id: Option<String>,
    pub(crate) model_id: Option<String>,
    pub(crate) status: Option<ExternalChildStatus>,
    pub(crate) events: Vec<ChildEvent>,
    pub(crate) is_async_launch_receipt: bool,
    pub(crate) source_label: Option<String>,
}

/// Returns `true` when `detail_output` is only an internal async subagent launch receipt
/// (e.g. ZCode / Claude Code `"Async agent launched successfully..."`) rather than the
/// subagent's actual deliverable answer.
#[must_use]
pub(crate) fn is_async_launch_receipt(detail: &str) -> bool {
    let trimmed = detail.trim();
    trimmed.starts_with("Async agent launched successfully")
        || (trimmed.contains("Async agent launched successfully")
            && trimmed.contains("agentId:"))
}

#[must_use]
pub(crate) fn extract_agent_id(detail: &str) -> Option<String> {
    for line in detail.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("agentId:") {
            let token = rest
                .trim()
                .split(|c: char| c.is_whitespace() || c == '(' || c == ',' || c == ')')
                .next()
                .unwrap_or("")
                .trim_matches(|c| c == '"' || c == '\'');
            if !token.is_empty() {
                return Some(token.to_owned());
            }
        }
    }
    if let Ok(val) = serde_json::from_str::<Value>(detail)
        && let Some(id) = val
            .get("agentId")
            .or_else(|| val.get("agent_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(id.to_owned());
    }
    None
}

#[must_use]
pub(crate) fn extract_output_file(detail: &str) -> Option<PathBuf> {
    for line in detail.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("output_file:")
            .or_else(|| trimmed.strip_prefix("outputFile:"))
        {
            let path_str = rest.trim().trim_matches(|c| c == '"' || c == '\'');
            if !path_str.is_empty() {
                return Some(PathBuf::from(path_str));
            }
        }
    }
    if let Ok(val) = serde_json::from_str::<Value>(detail)
        && let Some(path_str) = val
            .get("output_file")
            .or_else(|| val.get("outputFile"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(path_str));
    }
    None
}

/// Loads a read-only conversation & thinking transcript for an external (ACP) subagent entry.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn load_external_child_transcript(
    parent_thread_id: &str,
    entry: &WorkLogEntry,
    turn_work_log: &[WorkLogEntry],
) -> Option<ExternalChildTranscript> {
    load_external_child_transcript_in_dir(parent_thread_id, None, entry, turn_work_log)
}

/// Loads a read-only conversation & thinking transcript using the caller-resolved parent
/// session directory (honoring custom config paths and sanitized schedule thread directories).
#[must_use]
pub(crate) fn load_external_child_transcript_in_dir(
    parent_thread_id: &str,
    parent_session_dir: Option<&Path>,
    entry: &WorkLogEntry,
    turn_work_log: &[WorkLogEntry],
) -> Option<ExternalChildTranscript> {
    let agent_id = extract_agent_id(&entry.detail_output);
    let output_file = extract_output_file(&entry.detail_output);
    let launch_receipt = is_async_launch_receipt(&entry.detail_output);

    // 1. Generic JSONL subagent transcript (e.g. Claude Code `output_file: .../agent-*.jsonl`)
    if let Some(path) = output_file.as_deref()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        && let Some(transcript) =
            load_jsonl_subagent_transcript(path, agent_id.clone(), launch_receipt)
    {
        return Some(transcript);
    }

    // 2. ZCode local subagent store (`metadata.json` + read-only `db/db.sqlite` + `output.txt`)
    if let Some(transcript) =
        load_zcode_subagent_transcript(agent_id.as_deref(), output_file.as_deref(), launch_receipt)
    {
        return Some(transcript);
    }

    // 3. Fallback: recover full delegated prompt from parent thread's `events.jsonl`
    //    + any streamed `tool_subagent_<agentId>_*` entries in the parent turn `work_log`
    //    + plain `output_file` text if present.
    let mut events = Vec::new();
    if let Some(prompt) =
        load_prompt_from_parent_events(parent_thread_id, parent_session_dir, &entry.id)
    {
        events.push(ChildEvent::Prompt { text: prompt });
    }
    if let Some(ref aid) = agent_id {
        let prefix = format!("tool_subagent_{aid}_");
        for item in turn_work_log {
            if item.id.starts_with(&prefix) {
                let preview = truncate_chars(&item.detail_output, MAX_TOOL_OUTPUT_CHARS);
                events.push(ChildEvent::Tool {
                    name: item.title.clone(),
                    target: truncate_chars(&item.target, MAX_TOOL_TARGET_CHARS),
                    output_preview: preview,
                    failed: item.status == ToolStatus::Failed,
                });
            }
        }
    }
    let mut status = if launch_receipt {
        Some(ExternalChildStatus::Running)
    } else {
        None
    };
    if let Some(path) = output_file.as_deref()
        && path.is_file()
        && let Ok(raw) = fs::read_to_string(path)
    {
        let clean = truncate_chars(&raw, MAX_TEXT_CHARS);
        if !clean.is_empty() {
            events.push(ChildEvent::Assistant { text: clean });
            status = Some(ExternalChildStatus::Completed);
        }
    }

    if events.is_empty() && !launch_receipt {
        return None;
    }
    cap_events(&mut events);
    Some(ExternalChildTranscript {
        agent_id,
        model_id: None,
        status,
        events,
        is_async_launch_receipt: launch_receipt,
        source_label: None,
    })
}

fn load_zcode_subagent_transcript(
    agent_id: Option<&str>,
    output_file: Option<&Path>,
    launch_receipt: bool,
) -> Option<ExternalChildTranscript> {
    let mut child_session_id: Option<String> = None;
    let mut metadata_prompt: Option<String> = None;
    let mut zcode_cli_root: Option<PathBuf> = None;
    let mut resolved_output_file = output_file.map(Path::to_path_buf);

    if let Some(out_path) = output_file
        && let Some(agent_dir) = out_path.parent()
    {
        let meta_path = agent_dir.join("metadata.json");
        if meta_path.is_file()
            && let Ok(raw) = fs::read_to_string(&meta_path)
            && let Ok(meta) = serde_json::from_str::<Value>(&raw)
        {
            child_session_id = meta
                .get("childSessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            metadata_prompt = meta
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, MAX_TEXT_CHARS));
            if resolved_output_file.is_none()
                && let Some(of) = meta.get("outputFile").and_then(Value::as_str)
            {
                resolved_output_file = Some(PathBuf::from(of));
            }
        }
        // `<zcode_cli>/agents/<parent_sess>/<agent_id>/output.txt` -> `<zcode_cli>`
        if let Some(agents_dir) = agent_dir.parent().and_then(Path::parent)
            && agents_dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "agents")
            && let Some(cli_root) = agents_dir.parent()
        {
            zcode_cli_root = Some(cli_root.to_path_buf());
        }
    }

    if child_session_id.is_none()
        && let Some(aid) = agent_id
    {
        child_session_id = Some(format!("sess_subagent_{aid}"));
    }
    if zcode_cli_root.is_none()
        && let Ok(home) = std::env::var("HOME")
    {
        let candidate = PathBuf::from(home).join(".zcode").join("cli");
        if candidate.join("db").join("db.sqlite").is_file() {
            zcode_cli_root = Some(candidate);
        }
    }

    let db_path = zcode_cli_root?.join("db").join("db.sqlite");
    let session_id = child_session_id?;
    if !db_path.is_file() {
        return None;
    }

    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(150));

    let session_row: Option<Option<String>> = conn
        .query_row(
            "SELECT last_outcome FROM session WHERE id = ?1",
            [&session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .ok();
    if session_row.is_none() && metadata_prompt.is_none() {
        return None;
    }
    let last_outcome = session_row.flatten();

    let mut stmt = conn
        .prepare(
            "SELECT m.data, p.data
             FROM part p
             JOIN message m ON m.id = p.message_id
             WHERE p.session_id = ?1
             ORDER BY m.sequence ASC, m.time_created ASC, p.sequence ASC, p.time_created ASC",
        )
        .ok()?;
    let rows = stmt
        .query_map([&session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;

    let mut events = Vec::new();
    let mut model_id: Option<String> = None;
    let mut seen_prompt = false;
    let mut saw_running_tool = false;

    for row in rows.flatten() {
        let Ok(msg) = serde_json::from_str::<Value>(&row.0) else {
            continue;
        };
        let Ok(part) = serde_json::from_str::<Value>(&row.1) else {
            continue;
        };
        if model_id.is_none()
            && let Some(mid) = msg
                .get("modelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            model_id = Some(mid.to_owned());
        }
        let meta = msg.get("metadata");
        let is_model_only = meta
            .and_then(|m| m.get("visibility"))
            .and_then(Value::as_str)
            .is_some_and(|v| v == "model-only");
        let is_runtime_msg = meta.and_then(|m| m.get("runtimeMessage")).is_some();
        if is_model_only || is_runtime_msg {
            continue;
        }
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let part_type = part.get("type").and_then(Value::as_str).unwrap_or("");

        match part_type {
            "text" => {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s, MAX_TEXT_CHARS))
                    .unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                if role == "user" {
                    if !seen_prompt {
                        seen_prompt = true;
                        events.push(ChildEvent::Prompt { text });
                    } else {
                        events.push(ChildEvent::Message {
                            text,
                            received: true,
                        });
                    }
                } else if role == "assistant" {
                    events.push(ChildEvent::Assistant { text });
                }
            }
            "reasoning" => {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s, MAX_TEXT_CHARS))
                    .unwrap_or_default();
                if text.is_empty() {
                    continue;
                }
                let duration_ms = part
                    .get("time")
                    .and_then(|t| {
                        let start = t.get("start").and_then(Value::as_u64)?;
                        let end = t.get("end").and_then(Value::as_u64)?;
                        Some(end.saturating_sub(start))
                    })
                    .unwrap_or(0);
                events.push(ChildEvent::Thinking { text, duration_ms });
            }
            "tool" => {
                let name = part
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let state = part.get("state");
                let st_str = state
                    .and_then(|s| s.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let failed = matches!(st_str, "error" | "failed" | "cancelled");
                if matches!(st_str, "running" | "pending" | "in_progress") {
                    saw_running_tool = true;
                }
                let target = state
                    .and_then(|s| s.get("input"))
                    .and_then(extract_tool_target)
                    .unwrap_or_default();
                let output_raw = state
                    .and_then(|s| {
                        s.get("output")
                            .or_else(|| s.get("error"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("");
                let output_preview = truncate_chars(output_raw, MAX_TOOL_OUTPUT_CHARS);
                events.push(ChildEvent::Tool {
                    name,
                    target,
                    output_preview,
                    failed,
                });
            }
            _ => {}
        }
    }

    if !seen_prompt && let Some(prompt) = metadata_prompt {
        events.insert(0, ChildEvent::Prompt { text: prompt });
    }

    let mut has_output_file_content = false;
    if let Some(out_path) = resolved_output_file.as_deref()
        && out_path.is_file()
        && let Ok(raw) = fs::read_to_string(out_path)
    {
        let clean = truncate_chars(&raw, MAX_TEXT_CHARS);
        if !clean.is_empty() {
            has_output_file_content = true;
            let already_present = events.iter().rev().any(|e| match e {
                ChildEvent::Assistant { text } => text == &clean,
                _ => false,
            });
            if !already_present {
                events.push(ChildEvent::Assistant { text: clean });
            }
        }
    }

    if events.is_empty() {
        return None;
    }

    let status = match last_outcome
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("completed" | "success" | "succeeded" | "done") => Some(ExternalChildStatus::Completed),
        Some("failed" | "error" | "cancelled" | "aborted") => Some(ExternalChildStatus::Failed),
        _ if has_output_file_content => Some(ExternalChildStatus::Completed),
        _ if saw_running_tool || launch_receipt => Some(ExternalChildStatus::Running),
        _ => None,
    };

    cap_events(&mut events);
    Some(ExternalChildTranscript {
        agent_id: agent_id.map(str::to_owned),
        model_id,
        status,
        events,
        is_async_launch_receipt: launch_receipt,
        source_label: Some("ZCode".to_owned()),
    })
}

fn load_jsonl_subagent_transcript(
    path: &Path,
    agent_id: Option<String>,
    launch_receipt: bool,
) -> Option<ExternalChildTranscript> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_JSONL_BYTES {
        return None;
    }
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut model_id: Option<String> = None;
    let mut seen_prompt = false;
    let mut tool_idx_by_id: HashMap<String, usize> = HashMap::new();

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let msg = val.get("message").unwrap_or(&val);
        if model_id.is_none()
            && let Some(mid) = msg
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            model_id = Some(mid.to_owned());
        }
        let role = msg
            .get("role")
            .or_else(|| val.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if let Some(text) = msg.get("content").and_then(Value::as_str) {
            let clean = truncate_chars(text, MAX_TEXT_CHARS);
            if !clean.is_empty() {
                if role == "user" {
                    if !seen_prompt {
                        seen_prompt = true;
                        events.push(ChildEvent::Prompt { text: clean });
                    } else {
                        events.push(ChildEvent::Message {
                            text: clean,
                            received: true,
                        });
                    }
                } else if role == "assistant" {
                    events.push(ChildEvent::Assistant { text: clean });
                }
            }
            continue;
        }

        let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
            match btype {
                "thinking" | "reasoning" => {
                    let text = block
                        .get("thinking")
                        .or_else(|| block.get("text"))
                        .and_then(Value::as_str)
                        .map(|s| truncate_chars(s, MAX_TEXT_CHARS))
                        .unwrap_or_default();
                    if !text.is_empty() {
                        events.push(ChildEvent::Thinking {
                            text,
                            duration_ms: 0,
                        });
                    }
                }
                "text" => {
                    let text = block
                        .get("text")
                        .and_then(Value::as_str)
                        .map(|s| truncate_chars(s, MAX_TEXT_CHARS))
                        .unwrap_or_default();
                    if text.is_empty() {
                        continue;
                    }
                    if role == "user" {
                        if !seen_prompt {
                            seen_prompt = true;
                            events.push(ChildEvent::Prompt { text });
                        } else {
                            events.push(ChildEvent::Message {
                                text,
                                received: true,
                            });
                        }
                    } else if role == "assistant" {
                        events.push(ChildEvent::Assistant { text });
                    }
                }
                "tool_use" => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned();
                    let target = block
                        .get("input")
                        .and_then(extract_tool_target)
                        .unwrap_or_default();
                    let idx = events.len();
                    if let Some(tid) = block.get("id").and_then(Value::as_str) {
                        tool_idx_by_id.insert(tid.to_owned(), idx);
                    }
                    events.push(ChildEvent::Tool {
                        name,
                        target,
                        output_preview: String::new(),
                        failed: false,
                    });
                }
                "tool_result" => {
                    let is_err = block
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let preview = extract_tool_result_preview(block.get("content"));
                    if let Some(tid) = block.get("tool_use_id").and_then(Value::as_str)
                        && let Some(&idx) = tool_idx_by_id.get(tid)
                        && let Some(ChildEvent::Tool {
                            output_preview,
                            failed,
                            ..
                        }) = events.get_mut(idx)
                    {
                        *failed = is_err;
                        if !preview.is_empty() {
                            *output_preview = preview;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if events.is_empty() {
        return None;
    }
    cap_events(&mut events);
    Some(ExternalChildTranscript {
        agent_id,
        model_id,
        status: None,
        events,
        is_async_launch_receipt: launch_receipt,
        source_label: None,
    })
}

fn load_prompt_from_parent_events(
    parent_thread_id: &str,
    parent_session_dir: Option<&Path>,
    call_id: &str,
) -> Option<String> {
    if parent_thread_id.trim().is_empty() || call_id.trim().is_empty() {
        return None;
    }
    let path = parent_session_dir
        .map(|d| d.join("events.jsonl"))
        .unwrap_or_else(|| {
            DesktopConfig::desktop_home_dir()
                .join("sessions")
                .join(parent_thread_id)
                .join("events.jsonl")
        });
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
        return None;
    }
    let file = File::open(&path).ok()?;
    let reader = BufReader::new(file);
    let mut found = None;
    for line in reader.lines().map_while(Result::ok) {
        if !line.contains(call_id) || !line.contains("\"tool_call\"") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let payload = val.get("payload")?;
        if payload.get("type").and_then(Value::as_str) != Some("tool_call") {
            continue;
        }
        if payload.get("call_id").and_then(Value::as_str) != Some(call_id) {
            continue;
        }
        let args = payload.get("arguments")?;
        for key in ["prompt", "task", "brief", "goal", "Prompt"] {
            if let Some(s) = args
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                found = Some(truncate_chars(s, MAX_TEXT_CHARS));
                break;
            }
        }
    }
    found
}

fn extract_tool_target(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    for key in [
        "file_path",
        "path",
        "command",
        "pattern",
        "query",
        "url",
        "glob",
        "description",
        "task",
        "key",
    ] {
        if let Some(val) = obj.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
                return Some(truncate_chars(first_line, MAX_TOOL_TARGET_CHARS));
            }
        }
    }
    if let Some(todos) = obj.get("todos").and_then(Value::as_array)
        && !todos.is_empty()
    {
        return Some(format!("{} items", todos.len()));
    }
    None
}

fn extract_tool_result_preview(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return truncate_chars(s, MAX_TOOL_OUTPUT_CHARS);
    }
    if let Some(arr) = val.as_array() {
        let mut buf = String::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(t);
                if buf.chars().count() >= MAX_TOOL_OUTPUT_CHARS {
                    break;
                }
            }
        }
        return truncate_chars(&buf, MAX_TOOL_OUTPUT_CHARS);
    }
    String::new()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn cap_events(events: &mut Vec<ChildEvent>) {
    if events.len() <= MAX_EXTERNAL_EVENTS {
        return;
    }
    // Preserve the opening Prompt event when trimming long middle history.
    let keep_prompt = matches!(events.first(), Some(ChildEvent::Prompt { .. }));
    let tail_keep = MAX_EXTERNAL_EVENTS.saturating_sub(usize::from(keep_prompt));
    let drop_start = usize::from(keep_prompt);
    let drop_end = events.len().saturating_sub(tail_keep);
    if drop_end > drop_start {
        events.drain(drop_start..drop_end);
    }
}

/// Checks whether a live `WorkLogEntry` update belongs to an open external child's `agent_id`
/// (e.g. ZCode ACP `tool_subagent_<agentId>_call_...` or the subagent tool call itself).
#[must_use]
pub(crate) fn entry_belongs_to_agent(entry_id: &str, agent_id: &str) -> bool {
    !agent_id.is_empty()
        && entry_id.starts_with("tool_subagent_")
        && entry_id[14..].starts_with(agent_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ToolKind;

    #[test]
    fn extracts_agent_id_and_output_file_from_zcode_launch_receipt() {
        let receipt = "Async agent launched successfully. (This tool result is internal metadata)\n\
            agentId: agent_6c15e2f4-2d83-48b6-af4a-1129a4a5ece9 (internal ID)\n\
            output_file: /tmp/zcode/cli/agents/sess_1/agent_6c15e2f4-2d83-48b6-af4a-1129a4a5ece9/output.txt";
        assert!(is_async_launch_receipt(receipt));
        assert_eq!(
            extract_agent_id(receipt).as_deref(),
            Some("agent_6c15e2f4-2d83-48b6-af4a-1129a4a5ece9")
        );
        assert_eq!(
            extract_output_file(receipt),
            Some(PathBuf::from(
                "/tmp/zcode/cli/agents/sess_1/agent_6c15e2f4-2d83-48b6-af4a-1129a4a5ece9/output.txt"
            ))
        );
    }

    #[test]
    fn loads_zcode_sqlite_transcript_in_chronological_order_with_reasoning() {
        let dir = tempfile::tempdir().unwrap();
        let cli_root = dir.path();
        let db_dir = cli_root.join("db");
        let agent_dir = cli_root.join("agents").join("sess_parent").join("agent_abc");
        fs::create_dir_all(&db_dir).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();

        let output_file = agent_dir.join("output.txt");
        fs::write(
            agent_dir.join("metadata.json"),
            serde_json::json!({
                "agentId": "agent_abc",
                "childSessionId": "sess_subagent_agent_abc",
                "prompt": "Audit payment endpoints",
                "outputFile": output_file.to_string_lossy(),
            })
            .to_string(),
        )
        .unwrap();

        let conn = Connection::open(db_dir.join("db.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, last_outcome TEXT, title TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, sequence INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, sequence INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('sess_subagent_agent_abc', 'completed', 'Audit')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m1', 'sess_subagent_agent_abc', 100, 1, ?1)",
            [r#"{"role":"user"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m2', 'sess_subagent_agent_abc', 101, 2, ?1)",
            [r#"{"role":"user","metadata":{"visibility":"model-only","runtimeMessage":{"source":"environment"}}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('m3', 'sess_subagent_agent_abc', 200, 3, ?1)",
            [r#"{"role":"assistant","modelId":"GLM-5.3-Flash"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p1', 'm1', 'sess_subagent_agent_abc', 100, 0, ?1)",
            [r#"{"type":"text","text":"Audit payment endpoints"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p2', 'm2', 'sess_subagent_agent_abc', 101, 0, ?1)",
            [r#"{"type":"text","text":"Hidden env boilerplate"}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p3', 'm3', 'sess_subagent_agent_abc', 200, 1, ?1)",
            [r#"{"type":"reasoning","text":"Checking Pay.asp signature verification","time":{"start":200,"end":1450}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p4', 'm3', 'sess_subagent_agent_abc', 205, 2, ?1)",
            [r#"{"type":"tool","tool":"Read","state":{"status":"completed","input":{"file_path":"/repo/Pay.asp"},"output":"<% Verify() %>"}}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('p5', 'm3', 'sess_subagent_agent_abc', 210, 3, ?1)",
            [r#"{"type":"text","text":"Found missing signature check in Pay.asp."}"#],
        )
        .unwrap();

        let entry = WorkLogEntry {
            id: "call_1".into(),
            kind: ToolKind::SubAgent,
            title: "Agent: Audit".into(),
            target: "Explore: Audit".into(),
            status: ToolStatus::Success,
            duration_ms: 316,
            summary: String::new(),
            detail_output: format!(
                "Async agent launched successfully.\nagentId: agent_abc\noutput_file: {}",
                output_file.display()
            ),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let transcript =
            load_external_child_transcript("th-test", &entry, &[]).expect("loaded transcript");
        assert_eq!(transcript.model_id.as_deref(), Some("GLM-5.3-Flash"));
        assert_eq!(transcript.status, Some(ExternalChildStatus::Completed));
        assert!(transcript.is_async_launch_receipt);
        assert_eq!(
            transcript.events,
            vec![
                ChildEvent::Prompt {
                    text: "Audit payment endpoints".into(),
                },
                ChildEvent::Thinking {
                    text: "Checking Pay.asp signature verification".into(),
                    duration_ms: 1250,
                },
                ChildEvent::Tool {
                    name: "Read".into(),
                    target: "/repo/Pay.asp".into(),
                    output_preview: "<% Verify() %>".into(),
                    failed: false,
                },
                ChildEvent::Assistant {
                    text: "Found missing signature check in Pay.asp.".into(),
                },
            ]
        );
    }

    #[test]
    fn loads_jsonl_subagent_transcript_with_thinking_and_tools() {
        let dir = tempfile::tempdir().unwrap();
        let jsonl = dir.path().join("agent-123.jsonl");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"Check auth bypass"}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"thinking","thinking":"Inspecting session cookie handling"},{"type":"tool_use","id":"tu1","name":"Read","input":{"file_path":"auth.asp"}}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"Session(\"admin\") = Request(\"u\")","is_error":false}]}}"#,
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Critical auth bypass confirmed."}]}}"#,
        ];
        fs::write(&jsonl, lines.join("\n")).unwrap();

        let entry = WorkLogEntry {
            id: "call_2".into(),
            kind: ToolKind::SubAgent,
            title: "Agent".into(),
            target: "Check auth".into(),
            status: ToolStatus::Success,
            duration_ms: 120,
            summary: String::new(),
            detail_output: format!(
                "Async agent launched successfully.\nagentId: agent-123\noutput_file: {}",
                jsonl.display()
            ),
            expanded: false,
            diff_stats: None,
            delegated_agent: None,
        };
        let transcript = load_external_child_transcript("th-test", &entry, &[]).unwrap();
        assert_eq!(transcript.model_id.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(transcript.events.len(), 4);
        assert!(matches!(&transcript.events[1], ChildEvent::Thinking { text, .. } if text.contains("session cookie")));
        assert!(matches!(&transcript.events[2], ChildEvent::Tool { name, target, output_preview, failed: false } if name == "Read" && target == "auth.asp" && output_preview.contains("Session")));
        assert!(matches!(&transcript.events[3], ChildEvent::Assistant { text } if text.contains("Critical auth bypass")));
    }
}
