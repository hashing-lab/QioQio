//! Real local `qioqio-harness` streaming turn runner (`chat --print --output-format stream-json`).
//!
//! Launches a real `qioqio-harness` subprocess against a real workspace directory on disk,
//! parses its redacted NDJSON stream (`reasoning_delta`, `text_delta`, `tool_call_delta`,
//! `final_result`) into UI updates, and supports clean cancellation via child process kill.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::domain::{ToolKind, ToolStatus, WorkLogEntry};

/// One selectable value returned by an ACP agent's `session/new` `configOptions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpConfigChoice {
    pub value: String,
    pub label: String,
    pub group: Option<String>,
    pub description: Option<String>,
}

/// Sanitized dynamic config option advertised by an ACP agent (e.g. `model`, `thought_level`, `mode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpDynamicConfigOption {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub current_value: Option<String>,
    pub choices: Vec<AcpConfigChoice>,
}

/// Parses sanitized `sessionConfigOptionDetails` (or raw `configOptions`) from an ACP capability snapshot.
#[must_use]
pub fn parse_acp_config_options(caps: &Value) -> Vec<AcpDynamicConfigOption> {
    let Some(arr) = caps
        .get("sessionConfigOptionDetails")
        .or_else(|| caps.get("configOptions"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_owned();
        let category = item
            .get("category")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let current_value = item
            .get("currentValue")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut choices = Vec::new();
        if let Some(opts) = item.get("options").and_then(Value::as_array) {
            for opt in opts {
                if let Some(group_opts) = opt.get("options").and_then(Value::as_array) {
                    let group = opt
                        .get("name")
                        .or_else(|| opt.get("group"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    for sub in group_opts {
                        if let Some(val) = sub.get("value").and_then(Value::as_str) {
                            choices.push(AcpConfigChoice {
                                value: val.to_owned(),
                                label: sub
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or(val)
                                    .to_owned(),
                                group: group.clone(),
                                description: sub
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            });
                        }
                    }
                } else if let Some(val) = opt.get("value").and_then(Value::as_str) {
                    choices.push(AcpConfigChoice {
                        value: val.to_owned(),
                        label: opt
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(val)
                            .to_owned(),
                        group: opt
                            .get("group")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        description: opt
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    });
                }
            }
        }
        out.push(AcpDynamicConfigOption {
            id: id.to_owned(),
            name,
            category,
            current_value,
            choices,
        });
    }
    out
}

/// Live streaming event emitted by a real `qioqio-harness` subprocess turn.
#[derive(Clone, Debug)]
pub enum LiveTurnEvent {
    ThinkingDelta {
        thread_id: String,
        turn_id: String,
        delta: String,
    },
    MarkdownChunk {
        thread_id: String,
        turn_id: String,
        chunk: String,
    },
    ToolUpdate {
        thread_id: String,
        turn_id: String,
        entry: WorkLogEntry,
    },
    AcpCapabilities {
        thread_id: String,
        turn_id: String,
        executor_id: String,
        options: Vec<AcpDynamicConfigOption>,
    },
    TurnComplete {
        thread_id: String,
        turn_id: String,
        final_text: Option<String>,
        tokens_in: u64,
        tokens_out: u64,
    },
    TurnError {
        thread_id: String,
        turn_id: String,
        message: String,
    },
}

/// Handle allowing the UI Stop button to cancel an in-flight live `qioqio-harness` subprocess.
pub struct LiveTurnHandle {
    cancel_tx: Option<oneshot::Sender<()>>,
}

impl LiveTurnHandle {
    pub fn cancel(mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Locates the `qioqio-harness` CLI binary (`QIOQIO_HARNESS_BIN` > sibling of current exe > PATH).
#[must_use]
pub fn find_qioqio_harness_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("qioqio-harness");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("qioqio-harness");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Parses one NDJSON line emitted by `qioqio-harness chat --print --output-format stream-json`.
#[must_use]
pub fn parse_stream_json_line(
    line: &str,
    thread_id: &str,
    turn_id: &str,
) -> Option<LiveTurnEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let ty = val.get("type")?.as_str()?;
    match ty {
        "reasoning_delta" => {
            let delta = val.get("delta")?.as_str()?.to_string();
            Some(LiveTurnEvent::ThinkingDelta {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                delta,
            })
        }
        "text_delta" => {
            let chunk = val.get("delta")?.as_str()?.to_string();
            Some(LiveTurnEvent::MarkdownChunk {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                chunk,
            })
        }
        "tool_call_delta" => {
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let call_id = val
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool-0");
            Some(LiveTurnEvent::ToolUpdate {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                entry: WorkLogEntry {
                    id: call_id.to_owned(),
                    kind: tool_kind_from_name(name),
                    title: name.to_owned(),
                    target: "live harness".to_owned(),
                    status: ToolStatus::Running,
                    duration_ms: 0,
                    summary: format!("Running {name}"),
                    detail_output: String::new(),
                    expanded: false,
                    diff_stats: None,
                },
            })
        }
        "acp_capabilities" => {
            let caps = val.get("capabilities")?;
            let options = parse_acp_config_options(caps);
            let executor_id = val
                .get("executor_id")
                .and_then(Value::as_str)
                .unwrap_or("acp")
                .to_owned();
            Some(LiveTurnEvent::AcpCapabilities {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                executor_id,
                options,
            })
        }
        "final_result" => {
            let res = val.get("result")?;
            let final_text = res
                .get("final_output")
                .or_else(|| res.get("final_response"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tokens_in = res
                .get("total_input_tokens")
                .or_else(|| res.get("usage").and_then(|u| u.get("input_tokens")))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let tokens_out = res
                .get("total_output_tokens")
                .or_else(|| res.get("usage").and_then(|u| u.get("output_tokens")))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Some(LiveTurnEvent::TurnComplete {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                final_text,
                tokens_in,
                tokens_out,
            })
        }
        _ => None,
    }
}

fn tool_kind_from_name(name: &str) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("read") {
        ToolKind::Read
    } else if lower.contains("write") {
        ToolKind::Write
    } else if lower.contains("edit") || lower.contains("patch") {
        ToolKind::Edit
    } else if lower.contains("search") || lower.contains("rg") || lower.contains("grep") {
        ToolKind::Search
    } else if lower.contains("subagent") || lower.contains("spawn") {
        ToolKind::SubAgent
    } else if lower.contains("mcp") {
        ToolKind::Mcp
    } else {
        ToolKind::Bash
    }
}

/// Parameters for spawning a real local `qioqio-harness` streaming turn.
#[derive(Clone, Debug)]
pub struct LiveTurnRequest {
    pub harness_bin: PathBuf,
    pub workdir: PathBuf,
    pub thread_id: String,
    pub turn_id: String,
    pub prompt: String,
    pub model_id: Option<String>,
    pub executor: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub mock_script: Option<PathBuf>,
}

/// Spawns a real `qioqio-harness chat --print --output-format stream-json` turn in `workdir`.
pub fn spawn_live_harness_turn(
    rt: &Arc<tokio::runtime::Runtime>,
    req: LiveTurnRequest,
) -> (LiveTurnHandle, mpsc::UnboundedReceiver<LiveTurnEvent>) {
    let LiveTurnRequest {
        harness_bin,
        workdir,
        thread_id,
        turn_id,
        prompt,
        model_id,
        executor,
        session_dir,
        mock_script,
    } = req;
    let (tx, rx) = mpsc::unbounded_channel();
    let (cancel_tx, mut cancel_rx) = oneshot::channel();

    rt.spawn(async move {
        let mut cmd = Command::new(&harness_bin);
        cmd.arg("chat")
            .arg("--print")
            .arg("--output-format")
            .arg("stream-json")
            .arg("--workdir")
            .arg(&workdir)
            .arg("--prompt")
            .arg(&prompt)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(ref sdir) = session_dir {
            let _ = std::fs::create_dir_all(sdir);
            cmd.arg("--session-dir").arg(sdir);
            let existing_log = sdir.join("events.jsonl");
            if existing_log.is_file() {
                cmd.arg("--resume").arg(existing_log);
            }
        }
        if let Some(m) = model_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--model").arg(m);
        }
        if let Some(exec) = executor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--executor").arg(exec);
        }
        let resolved_mock = mock_script.or_else(|| {
            std::env::var("QIOQIO_DESKTOP_HARNESS_MOCK_SCRIPT")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
        if let Some(script_path) = resolved_mock {
            cmd.arg("--mock-script").arg(script_path);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let _ = tx.send(LiveTurnEvent::TurnError {
                    thread_id,
                    turn_id,
                    message: format!("Failed launching {}: {err}", harness_bin.display()),
                });
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            let mut out = String::new();
            if let Some(err_stream) = stderr {
                let mut reader = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if out.len() < 4096 {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(&line);
                    }
                }
            }
            out
        });

        let mut saw_final = false;
        let mut cancelled = false;
        if let Some(out_stream) = stdout {
            let mut lines = BufReader::new(out_stream).lines();
            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        let _ = child.kill().await;
                        break;
                    }
                    next = lines.next_line() => {
                        match next {
                            Ok(Some(line)) => {
                                if let Some(ev) = parse_stream_json_line(&line, &thread_id, &turn_id) {
                                    if matches!(ev, LiveTurnEvent::TurnComplete { .. }) {
                                        saw_final = true;
                                    }
                                    if tx.send(ev).is_err() {
                                        let _ = child.kill().await;
                                        return;
                                    }
                                }
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
        }

        let status = child.wait().await.ok();
        let stderr_text = stderr_task.await.unwrap_or_default();

        if cancelled {
            return;
        }
        if !saw_final {
            let ok = status.is_some_and(|s| s.success());
            if ok {
                let _ = tx.send(LiveTurnEvent::TurnComplete {
                    thread_id,
                    turn_id,
                    final_text: None,
                    tokens_in: 0,
                    tokens_out: 0,
                });
            } else {
                let detail = if stderr_text.trim().is_empty() {
                    format!(
                        "qioqio-harness exited with status {:?}",
                        status.and_then(|s| s.code())
                    )
                } else {
                    stderr_text.trim().to_owned()
                };
                let _ = tx.send(LiveTurnEvent::TurnError {
                    thread_id,
                    turn_id,
                    message: detail,
                });
            }
        }
    });

    (
        LiveTurnHandle {
            cancel_tx: Some(cancel_tx),
        },
        rx,
    )
}

/// Helper checking whether `dir` is a valid real project directory eligible for live execution.
#[must_use]
pub fn is_live_project_dir(dir: &Path) -> bool {
    dir.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stream_json_reasoning_text_tool_and_final_result() {
        let r = parse_stream_json_line(
            r#"{"type":"reasoning_delta","request_id":"r1","attempt":0,"delta":"step 1"}"#,
            "t1",
            "turn1",
        )
        .expect("reasoning");
        assert!(matches!(r, LiveTurnEvent::ThinkingDelta { delta, .. } if delta == "step 1"));

        let t = parse_stream_json_line(
            r#"{"type":"text_delta","request_id":"r1","attempt":0,"delta":"hello"}"#,
            "t1",
            "turn1",
        )
        .expect("text");
        assert!(matches!(t, LiveTurnEvent::MarkdownChunk { chunk, .. } if chunk == "hello"));

        let tool = parse_stream_json_line(
            r#"{"type":"tool_call_delta","call_id":"c1","name":"read"}"#,
            "t1",
            "turn1",
        )
        .expect("tool");
        assert!(
            matches!(tool, LiveTurnEvent::ToolUpdate { entry, .. } if entry.title == "read" && entry.kind == ToolKind::Read)
        );

        let done = parse_stream_json_line(
            r#"{"type":"final_result","result":{"final_response":"ALL DONE","total_input_tokens":50,"total_output_tokens":12}}"#,
            "t1",
            "turn1",
        )
        .expect("final");
        assert!(matches!(
            done,
            LiveTurnEvent::TurnComplete {
                final_text: Some(txt),
                tokens_in: 50,
                tokens_out: 12,
                ..
            } if txt == "ALL DONE"
        ));
    }
}
