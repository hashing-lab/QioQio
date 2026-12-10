//! Real local `qioqio-harness` streaming turn runner (`chat --print --output-format stream-json`).
//!
//! Launches a real `qioqio-harness` subprocess against a real workspace directory on disk,
//! parses its redacted NDJSON stream (`reasoning_delta`, `text_delta`, `tool_call_delta`,
//! `final_result`) into UI updates, and supports clean cancellation via child process kill.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::domain::{
    MilestoneSource, MilestoneStatus, TaskSource, TaskStepStatus, ThreadMilestone, ThreadTaskItem,
    ToolKind, ToolStatus, WorkLogEntry,
};
use crate::infra::service::{AgentBackend, find_tool_binary};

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

/// Parses sanitized `sessionConfigOptionDetails` (or raw `configOptions`, with fallback to
/// `models.availableModels`) from an ACP `session/new` capability snapshot.
#[must_use]
pub fn parse_acp_config_options(caps: &Value) -> Vec<AcpDynamicConfigOption> {
    let mut out = Vec::new();
    if let Some(arr) = caps
        .get("sessionConfigOptionDetails")
        .or_else(|| caps.get("configOptions"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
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
    }

    // Fallback: some ACP servers expose `models.availableModels` instead of `configOptions[id=model]`
    let has_model_opt = out.iter().any(|o| {
        (o.category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("model"))
            || o.id.eq_ignore_ascii_case("model"))
            && !o.choices.is_empty()
    });
    if !has_model_opt
        && let Some(models_obj) = caps.get("models")
        && let Some(avail) = models_obj
            .get("availableModels")
            .and_then(Value::as_array)
    {
        let current_value = models_obj
            .get("currentModelId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut choices = Vec::new();
        for item in avail {
            if let Some(val) = item
                .get("modelId")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("value"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let label = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(val)
                    .to_owned();
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                choices.push(AcpConfigChoice {
                    value: val.to_owned(),
                    label,
                    group: None,
                    description,
                });
            }
        }
        if !choices.is_empty() {
            out.push(AcpDynamicConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: Some("model".to_owned()),
                current_value,
                choices,
            });
        }
    }
    out
}

/// Resolves the command + args to launch an ACP backend for a lightweight `session/new` probe.
fn acp_probe_command(backend: AgentBackend) -> Result<(PathBuf, Vec<String>, u64), String> {
    match backend {
        AgentBackend::Native => Err("Native backend does not use ACP probing".to_owned()),
        AgentBackend::AcpClaudeCode => {
            if let Some(bin) = find_tool_binary("claude-agent-acp") {
                Ok((bin, Vec::new(), 12))
            } else if let Some(npx) = find_tool_binary("npx") {
                Ok((
                    npx,
                    vec![
                        "-y".to_owned(),
                        "@agentclientprotocol/claude-agent-acp".to_owned(),
                    ],
                    20,
                ))
            } else {
                Err("claude-agent-acp not found (install via npm or ensure npx is on PATH)".to_owned())
            }
        }
        AgentBackend::AcpCodex => {
            if let Some(bin) = find_tool_binary("codex-acp") {
                Ok((bin, Vec::new(), 12))
            } else if let Some(npx) = find_tool_binary("npx") {
                Ok((
                    npx,
                    vec![
                        "-y".to_owned(),
                        "@agentclientprotocol/codex-acp".to_owned(),
                    ],
                    20,
                ))
            } else {
                Err("codex-acp not found (install via npm or ensure npx is on PATH)".to_owned())
            }
        }
        AgentBackend::AcpAntigravity => {
            let bin = find_tool_binary("agy")
                .ok_or_else(|| "agy CLI not found on PATH".to_owned())?;
            Ok((bin, vec!["acp".to_owned()], 12))
        }
        AgentBackend::AcpZcode => {
            let bin = find_tool_binary("zcode-acp-server")
                .ok_or_else(|| "zcode-acp-server not found on PATH".to_owned())?;
            Ok((bin, Vec::new(), 12))
        }
        AgentBackend::AcpPi => {
            let bin = find_tool_binary("pi-acp")
                .ok_or_else(|| "pi-acp not found on PATH".to_owned())?;
            Ok((bin, Vec::new(), 12))
        }
    }
}

/// Performs a real, lightweight ACP v1 `initialize` + `session/new` handshake over stdio
/// to discover the live models & config options currently offered by `backend`.
/// Terminates the adapter child immediately after receiving the `session/new` response.
pub async fn probe_acp_backend_config_options(
    backend: AgentBackend,
    workdir: &Path,
) -> Result<Vec<AcpDynamicConfigOption>, String> {
    let (bin, args, timeout_secs) = acp_probe_command(backend)?;
    let mut cmd = Command::new(&bin);
    cmd.args(&args)
        .env("PATH", enriched_gui_path())
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning {} for ACP model probe: {e}", bin.display()))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ACP probe child missing stdin".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "ACP probe child missing stdout".to_owned())?;
    let mut reader = BufReader::new(stdout).lines();

    let cwd_str = workdir.to_string_lossy().to_string();
    let probe_fut = async move {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "qioqio-desktop", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let mut init_line = serde_json::to_string(&init_req).map_err(|e| e.to_string())?;
        init_line.push('\n');
        stdin
            .write_all(init_line.as_bytes())
            .await
            .map_err(|e| format!("failed writing ACP initialize: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("failed flushing ACP initialize: {e}"))?;

        let mut init_ok = false;
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_i64) == Some(1) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("ACP initialize failed: {err}"));
                }
                init_ok = true;
                break;
            }
        }
        if !init_ok {
            return Err("ACP adapter closed before initialize response".to_owned());
        }

        let new_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": cwd_str,
                "mcpServers": []
            }
        });
        let mut new_line = serde_json::to_string(&new_req).map_err(|e| e.to_string())?;
        new_line.push('\n');
        stdin
            .write_all(new_line.as_bytes())
            .await
            .map_err(|e| format!("failed writing ACP session/new: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("failed flushing ACP session/new: {e}"))?;

        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.starts_with('{') {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_i64) == Some(2) {
                if let Some(err) = msg.get("error") {
                    return Err(format!("ACP session/new failed: {err}"));
                }
                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                return Ok(parse_acp_config_options(&result));
            }
        }
        Err("ACP adapter closed before session/new response".to_owned())
    };

    let res = match tokio::time::timeout(Duration::from_secs(timeout_secs), probe_fut).await {
        Ok(inner) => inner,
        Err(_) => Err(format!(
            "timed out after {timeout_secs}s probing {} ACP models",
            backend.display_name()
        )),
    };
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
    res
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
    PlanUpdated {
        thread_id: String,
        turn_id: String,
        tasks: Vec<ThreadTaskItem>,
        milestones: Vec<ThreadMilestone>,
    },
    ScheduleUpdated {
        thread_id: String,
        turn_id: String,
        action: String,
    },
    ScenarioUpdated {
        thread_id: String,
        turn_id: String,
        scenario_id: String,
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

/// Parses a Node.js version directory/alias string like `"v24.22.2"` or `"24.22.2"` into `(major, minor, patch)`.
#[must_use]
pub fn parse_node_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts
        .next()
        .unwrap_or("0")
        .split(['-', '+'])
        .next()?
        .parse::<u64>()
        .ok()?;
    Some((major, minor, patch))
}

/// Resolves the preferred nvm `bin` directory under `home/.nvm`:
/// 1. Honors `home/.nvm/alias/default` when it points to an installed `versions/node/<ver>/bin`.
/// 2. Falls back to the highest semver under `home/.nvm/versions/node/*/bin`.
#[must_use]
pub fn resolve_preferred_nvm_bin(home: &Path) -> Option<PathBuf> {
    let nvm_nodes = home.join(".nvm/versions/node");
    if let Ok(default_raw) = std::fs::read_to_string(home.join(".nvm/alias/default")) {
        let alias = default_raw.trim();
        if !alias.is_empty() {
            let normalized = if alias.starts_with('v') {
                alias.to_owned()
            } else if alias.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                format!("v{alias}")
            } else {
                alias.to_owned()
            };
            for candidate_name in [alias, normalized.as_str()] {
                let candidate_bin = nvm_nodes.join(candidate_name).join("bin");
                if candidate_bin.is_dir() {
                    return Some(candidate_bin);
                }
            }
        }
    }
    let entries = std::fs::read_dir(&nvm_nodes).ok()?;
    entries
        .flatten()
        .filter_map(|entry| {
            let bin_dir = entry.path().join("bin");
            if !bin_dir.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let ver = parse_node_semver(&name);
            Some((ver, name, bin_dir))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, _, bin_dir)| bin_dir)
}

/// Pure helper constructing a GUI-safe `PATH` where an active/preferred nvm Node `bin` directory
/// is placed ahead of `~/.local/bin` and system directories so stale `node` binaries do not shadow nvm.
#[must_use]
pub fn build_enriched_gui_path(
    exe_dir: Option<PathBuf>,
    existing_path: Option<&str>,
    home: Option<&Path>,
) -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = exe_dir {
        dirs.push(parent);
    }
    if let Some(existing) = existing_path {
        for p in std::env::split_paths(existing) {
            if !p.as_os_str().is_empty() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    let nvm_bin = dirs
        .iter()
        .find(|p| p.to_string_lossy().contains(".nvm/versions/node/"))
        .cloned()
        .or_else(|| home.and_then(resolve_preferred_nvm_bin));
    let local_bin = home.map(|h| h.join(".local/bin"));
    let is_shadow_dir = |p: &PathBuf| {
        local_bin.as_ref().is_some_and(|lb| p == lb)
            || matches!(
                p.to_str(),
                Some("/opt/homebrew/bin" | "/usr/local/bin" | "/usr/bin" | "/bin")
            )
    };
    if let Some(nvm) = nvm_bin {
        let shadow_idx = dirs.iter().position(is_shadow_dir);
        if let Some(cur_idx) = dirs.iter().position(|p| *p == nvm) {
            if let Some(s_idx) = shadow_idx
                && cur_idx > s_idx
            {
                dirs.remove(cur_idx);
                dirs.insert(s_idx, nvm);
            }
        } else if let Some(s_idx) = shadow_idx {
            dirs.insert(s_idx, nvm);
        } else {
            dirs.push(nvm);
        }
    }
    if let Some(h) = home {
        for rel in [".cargo/bin", ".local/bin", ".npm-global/bin"] {
            let p = h.join(rel);
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for sys in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        let p = PathBuf::from(sys);
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    std::env::join_paths(dirs)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| existing_path.unwrap_or_default().to_owned())
}

/// Builds a macOS/Linux GUI-safe `PATH` that preserves the existing `PATH` while appending
/// standard user/Homebrew/Cargo/nvm binary locations that macOS Finder/Dock launches omit.
#[must_use]
pub fn enriched_gui_path() -> String {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let existing = std::env::var("PATH").ok();
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    build_enriched_gui_path(exe_dir, existing.as_deref(), home.as_deref())
}

/// Locates the `qioqio-harness` CLI binary (`QIOQIO_HARNESS_BIN` > sibling of current exe >
/// `PATH` > standard macOS/Linux user & Homebrew bin directories).
#[must_use]
pub fn find_qioqio_harness_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(5) {
            let candidate = dir.join("qioqio-harness");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in std::env::split_paths(&enriched_gui_path()) {
        let candidate = dir.join("qioqio-harness");
        if candidate.is_file() {
            return Some(candidate);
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
                    target: String::new(),
                    status: ToolStatus::Running,
                    duration_ms: 0,
                    summary: String::new(),
                    detail_output: String::new(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                },
            })
        }
        "tool_call" => {
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool");
            let call_id = val
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool-0");
            let args = val.get("arguments").unwrap_or(&Value::Null);
            let kind = tool_kind_from_call(name, args);
            let target = extract_tool_call_target(name, kind, args);
            let title = extract_tool_call_title(name, kind, args, &target);
            let diff_stats = extract_tool_call_diff_stats(name, args);
            let delegated_agent = extract_delegated_agent(name, args);
            Some(LiveTurnEvent::ToolUpdate {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                entry: WorkLogEntry {
                    id: call_id.to_owned(),
                    kind,
                    title,
                    target,
                    status: ToolStatus::Running,
                    duration_ms: 0,
                    summary: String::new(),
                    detail_output: String::new(),
                    expanded: false,
                    diff_stats,
                    delegated_agent,
                },
            })
        }
        "tool_result" => {
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool");
            let call_id = val
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool-0");
            let is_error = val
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let duration_ms = val
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = val
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let kind = tool_kind_from_name(name);
            let summary = if kind == ToolKind::SubAgent && !is_error {
                extract_subagent_result_summary(&output).unwrap_or_default()
            } else {
                String::new()
            };
            Some(LiveTurnEvent::ToolUpdate {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                entry: WorkLogEntry {
                    id: call_id.to_owned(),
                    kind,
                    title: name.to_owned(),
                    target: String::new(),
                    status: if is_error {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Success
                    },
                    duration_ms,
                    summary,
                    detail_output: output,
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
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
        "plan_update" => {
            let plan = val.get("plan")?;
            let source = match val.get("source").and_then(Value::as_str) {
                Some("acp") => TaskSource::AcpPlan,
                _ => TaskSource::NativePlan,
            };
            let (tasks, milestones) = parse_plan_update_payload(thread_id, source, plan);
            if tasks.is_empty() && milestones.is_empty() {
                return None;
            }
            Some(LiveTurnEvent::PlanUpdated {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                tasks,
                milestones,
            })
        }
        "schedule_update" => {
            let action = val
                .get("payload")
                .and_then(|p| p.get("action"))
                .and_then(Value::as_str)
                .unwrap_or("updated")
                .to_owned();
            Some(LiveTurnEvent::ScheduleUpdated {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action,
            })
        }
        "scenario_update" => {
            let scenario_id = val
                .get("scenario")
                .or_else(|| val.get("to"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            Some(LiveTurnEvent::ScenarioUpdated {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                scenario_id,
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

/// Extracts the optional top-level `"scenario"` field emitted on a `stream-json` `final_result` line.
#[must_use]
pub fn extract_final_result_scenario(line: &str) -> Option<String> {
    let val: Value = serde_json::from_str(line.trim()).ok()?;
    if val.get("type").and_then(Value::as_str) != Some("final_result") {
        return None;
    }
    val.get("scenario")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn tool_kind_from_name(name: &str) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("bb_") || lower.contains("blackboard") {
        ToolKind::Blackboard
    } else if lower.contains("read")
        || lower.contains("view_file")
        || lower.contains("list_dir")
        || lower.contains("glob")
    {
        ToolKind::Read
    } else if lower.contains("write") || lower.contains("create_file") {
        ToolKind::Write
    } else if lower.contains("edit") || lower.contains("patch") || lower.contains("replace") {
        ToolKind::Edit
    } else if lower.contains("search")
        || lower.contains("rg")
        || lower.contains("grep")
        || lower.contains("find")
    {
        ToolKind::Search
    } else if lower.contains("subagent")
        || lower.contains("spawn")
        || lower.contains("delegate")
        || lower.contains("orchestrate")
    {
        ToolKind::SubAgent
    } else if lower.contains("mcp") {
        ToolKind::Mcp
    } else if lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("exec")
        || lower.contains("command")
        || lower.contains("terminal")
        || lower.contains("run")
    {
        ToolKind::Bash
    } else {
        ToolKind::Mcp
    }
}

fn tool_kind_from_call(name: &str, args: &Value) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("bb_") || lower.contains("blackboard") {
        return ToolKind::Blackboard;
    }
    if let Some(acp_kind) = args.get("_acp_kind").and_then(Value::as_str) {
        match acp_kind {
            "read" => return ToolKind::Read,
            "edit" | "delete" | "move" => return ToolKind::Edit,
            "search" => return ToolKind::Search,
            "execute" => return ToolKind::Bash,
            "fetch" => return ToolKind::Mcp,
            _ => {}
        }
    }
    if args
        .get("command")
        .or_else(|| args.get("cmd"))
        .or_else(|| args.get("CommandLine"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return ToolKind::Bash;
    }
    tool_kind_from_name(name)
}

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = args
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s);
        }
    }
    None
}

fn first_acp_location(args: &Value) -> Option<&str> {
    args.get("_acp_locations")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn first_patch_target(patch: &str) -> Option<String> {
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let path = rest.trim().trim_start_matches("b/");
            if !path.is_empty() && path != "/dev/null" {
                return Some(path.to_owned());
            }
        }
    }
    None
}

fn extract_tool_call_target(name: &str, kind: ToolKind, args: &Value) -> String {
    match kind {
        ToolKind::Bash => arg_str(args, &["command", "cmd", "CommandLine", "script"])
            .map(str::to_owned)
            .or_else(|| {
                arg_str(args, &["_acp_title"])
                    .filter(|t| !t.eq_ignore_ascii_case(name))
                    .map(str::to_owned)
            })
            .unwrap_or_default(),
        ToolKind::Read | ToolKind::Write | ToolKind::Edit => {
            if let Some(path) = arg_str(
                args,
                &["path", "file_path", "Path", "TargetFile", "AbsolutePath", "file"],
            ) {
                return path.to_owned();
            }
            if let Some(patch) = arg_str(args, &["patch"])
                && let Some(path) = first_patch_target(patch)
            {
                return path;
            }
            first_acp_location(args)
                .map(str::to_owned)
                .unwrap_or_default()
        }
        ToolKind::Search => arg_str(args, &["pattern", "query", "Query", "glob", "path"])
            .map(str::to_owned)
            .or_else(|| first_acp_location(args).map(str::to_owned))
            .unwrap_or_default(),
        ToolKind::SubAgent => {
            let role = arg_str(args, &["roster_role", "role", "Role", "agent"]);
            let task = arg_str(args, &["task", "Prompt", "goal"]);
            match (role, task) {
                (Some(r), Some(t)) => format!("{r}: {t}").chars().take(80).collect(),
                (Some(r), None) => r.chars().take(80).collect(),
                (None, Some(t)) => t.chars().take(80).collect(),
                (None, None) => String::new(),
            }
        }
        ToolKind::Blackboard => arg_str(args, &["key", "prefix", "id", "name", "target"])
            .map(|s| s.chars().take(80).collect())
            .unwrap_or_default(),
        ToolKind::Mcp => arg_str(args, &["url", "query", "path", "key", "command", "_acp_title"])
            .map(|s| s.chars().take(80).collect())
            .or_else(|| first_acp_location(args).map(str::to_owned))
            .unwrap_or_default(),
    }
}

fn extract_tool_call_title(name: &str, kind: ToolKind, args: &Value, target: &str) -> String {
    if let Some(acp_title) = arg_str(args, &["_acp_title"]) {
        return acp_title.to_owned();
    }
    if let Some(summary) = arg_str(args, &["toolSummary", "description"]) {
        return summary.to_owned();
    }
    match kind {
        ToolKind::Bash if !target.is_empty() => target.chars().take(64).collect(),
        _ => name.to_owned(),
    }
}

fn extract_tool_call_diff_stats(name: &str, args: &Value) -> Option<(usize, usize)> {
    if name == "apply_patch"
        && let Some(patch) = arg_str(args, &["patch"])
    {
        let mut add = 0usize;
        let mut del = 0usize;
        for line in patch.lines() {
            if line.starts_with('+') && !line.starts_with("+++ ") {
                add += 1;
            } else if line.starts_with('-') && !line.starts_with("--- ") {
                del += 1;
            }
        }
        if add > 0 || del > 0 {
            return Some((add, del));
        }
    }
    if name == "write"
        && let Some(content) = args.get("content").and_then(Value::as_str)
    {
        let lines = content.lines().count();
        if lines > 0 {
            return Some((lines, 0));
        }
    }
    None
}

fn extract_subagent_result_summary(output: &str) -> Option<String> {
    let val: Value = serde_json::from_str(output.trim()).ok()?;
    let raw_summary = val
        .get("summary")
        .or_else(|| val.get("final_summary"))
        .and_then(Value::as_str)?;
    let first_line = raw_summary
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let mut clipped: String = first_line.chars().take(100).collect();
    if first_line.chars().count() > 100 {
        clipped.push('…');
    }
    Some(clipped)
}

fn extract_delegated_agent(name: &str, args: &Value) -> Option<crate::infra::service::AgentBackend> {
    if !name.to_ascii_lowercase().contains("subagent") && !name.to_ascii_lowercase().contains("spawn")
    {
        return None;
    }
    let agent = arg_str(args, &["agent", "executor", "backend"])?;
    let low = agent.to_ascii_lowercase();
    if low.contains("claude") {
        Some(crate::infra::service::AgentBackend::AcpClaudeCode)
    } else if low.contains("codex") {
        Some(crate::infra::service::AgentBackend::AcpCodex)
    } else if low.contains("zcode") {
        Some(crate::infra::service::AgentBackend::AcpZcode)
    } else if low.contains("antigravity") || low == "agy" {
        Some(crate::infra::service::AgentBackend::AcpAntigravity)
    } else if low.contains("pi") {
        Some(crate::infra::service::AgentBackend::AcpPi)
    } else {
        None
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
    pub provider: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub executor: Option<String>,
    pub scenario_id: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub profile_overlays: Vec<PathBuf>,
    pub mock_script: Option<PathBuf>,
    pub adaptive_plugins: bool,
    pub extra_env: Vec<(String, String)>,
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
        provider,
        model_id,
        effort,
        executor,
        scenario_id,
        session_dir,
        profile_overlays,
        mock_script,
        adaptive_plugins,
        extra_env,
    } = req;
    let (tx, rx) = mpsc::unbounded_channel();
    let (cancel_tx, mut cancel_rx) = oneshot::channel();

    rt.spawn(async move {
        let mut cmd = Command::new(&harness_bin);
        cmd.env("PATH", enriched_gui_path())
            .arg("chat")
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
        if let Some(sc) = scenario_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--profile").arg(sc);
        }
        for overlay in &profile_overlays {
            cmd.arg("--profile-overlay").arg(overlay);
        }
        if let Some(p) = provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--provider").arg(p);
        }
        if let Some(m) = model_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--model").arg(m);
        }
        if let Some(eff) = effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--effort").arg(eff);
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
        if adaptive_plugins {
            cmd.env("QIOQIO_ADAPTIVE_PLUGINS", "1");
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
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
                                        if let Some(scenario_id) = extract_final_result_scenario(&line)
                                            && tx
                                                .send(LiveTurnEvent::ScenarioUpdated {
                                                    thread_id: thread_id.clone(),
                                                    turn_id: turn_id.clone(),
                                                    scenario_id,
                                                })
                                                .is_err()
                                        {
                                            let _ = child.kill().await;
                                            return;
                                        }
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

/// Parses either ACP `SessionUpdate::Plan`/`PlanUpdate` (`entries: [{ content, status }]`) or
/// Native `update_plan` (`current_task`, `steps`, `milestones`) into desktop task & milestone items.
#[must_use]
pub fn parse_plan_update_payload(
    thread_id: &str,
    source: TaskSource,
    plan: &Value,
) -> (Vec<ThreadTaskItem>, Vec<ThreadMilestone>) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut tasks = Vec::new();
    let mut milestones = Vec::new();

    if let Some(entries) = plan
        .get("entries")
        .or_else(|| plan.get("steps"))
        .and_then(Value::as_array)
    {
        for (idx, item) in entries.iter().take(64).enumerate() {
            let Some(title) = item
                .get("content")
                .or_else(|| item.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let status = match item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "in_progress" | "inprogress" | "active" | "running" | "wip" => {
                    TaskStepStatus::InProgress
                }
                "completed" | "done" | "finished" => TaskStepStatus::Completed,
                _ => TaskStepStatus::Pending,
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("plan-{}-{}", thread_id, idx + 1));
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            tasks.push(ThreadTaskItem {
                id,
                thread_id: thread_id.to_owned(),
                title: title.to_owned(),
                status,
                source,
                detail,
                updated_at_ms: now_ms,
            });
        }
    }

    if let Some(current_title) = plan
        .get("current_task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !tasks.iter().any(|t| t.status == TaskStepStatus::InProgress)
    {
        if let Some(existing) = tasks.iter_mut().find(|t| t.title == current_title) {
            existing.status = TaskStepStatus::InProgress;
        } else {
            tasks.insert(
                0,
                ThreadTaskItem {
                    id: format!("plan-cur-{thread_id}"),
                    thread_id: thread_id.to_owned(),
                    title: current_title.to_owned(),
                    status: TaskStepStatus::InProgress,
                    source,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                },
            );
        }
    }

    if let Some(ms_arr) = plan.get("milestones").and_then(Value::as_array) {
        for (idx, item) in ms_arr.iter().take(32).enumerate() {
            let Some(title) = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let status = match item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("planned")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "active" | "in_progress" => MilestoneStatus::Active,
                "reached" | "completed" | "done" => MilestoneStatus::Reached,
                _ => MilestoneStatus::Planned,
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("ms-{}-{}", thread_id, idx + 1));
            milestones.push(ThreadMilestone {
                id,
                thread_id: thread_id.to_owned(),
                title: title.to_owned(),
                status,
                source: MilestoneSource::Agent,
                checkpoint_git_ref: None,
                reached_at_ms: (status == MilestoneStatus::Reached).then_some(now_ms),
            });
        }
    }

    (tasks, milestones)
}

/// Reads optional CLI `/todos` (`<session_dir>/todos.json`) as a read-only fallback source.
#[must_use]
pub fn load_session_todos_tasks(thread_id: &str, session_dir: &Path) -> Vec<ThreadTaskItem> {
    let raw = match std::fs::read_to_string(session_dir.join("todos.json")) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let text = item.get("text").and_then(Value::as_str)?.trim();
            if text.is_empty() {
                return None;
            }
            let status = match item.get("status").and_then(Value::as_str) {
                Some("in_progress") => TaskStepStatus::InProgress,
                Some("done") => TaskStepStatus::Completed,
                _ => TaskStepStatus::Pending,
            };
            Some(ThreadTaskItem {
                id: format!("cli-todo-{}-{}", thread_id, idx + 1),
                thread_id: thread_id.to_owned(),
                title: text.to_owned(),
                status,
                source: TaskSource::CliTodos,
                detail: String::new(),
                updated_at_ms: now_ms,
            })
        })
        .collect()
}

/// Compact summary of one event in a thread's persistent `JsonlTreeEventLog` (`events.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEventSummary {
    pub event_id: String,
    pub parent_id: Option<String>,
    pub kind: String,
    pub preview: String,
    pub is_head: bool,
    pub depth: usize,
}

/// Reads a thread's real `events.jsonl` event log into compact UI-ready summaries
/// (single source of truth per Contract D12), annotated with active `HEAD` and branch depth.
#[must_use]
pub fn load_thread_session_events(session_dir: &Path) -> Vec<SessionEventSummary> {
    let raw_log_path = session_dir.join("events.jsonl");
    let log_path =
        qioqio_core::canonical_event_log_path(&raw_log_path, false).unwrap_or(raw_log_path);
    let Ok(raw) = std::fs::read_to_string(&log_path) else {
        return Vec::new();
    };
    let head_path = {
        let mut os = log_path.as_os_str().to_os_string();
        os.push(".head");
        PathBuf::from(os)
    };
    let has_head_sidecar = head_path.exists();
    let sidecar_head: Option<String> = if has_head_sidecar {
        std::fs::read_to_string(&head_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("head").and_then(Value::as_str).map(str::to_owned))
    } else {
        None
    };
    let mut parent_of: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let mut children_count: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut last_event_id: Option<String> = None;
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(env) = serde_json::from_str::<qioqio_core::EventEnvelope>(trimmed) else {
            continue;
        };
        let eid = env.id.as_str().to_owned();
        let pid = env.parent_id.map(|p| p.as_str().to_owned());
        if let Some(ref p) = pid {
            *children_count.entry(p.clone()).or_insert(0) += 1;
        }
        parent_of.insert(eid.clone(), pid.clone());
        last_event_id = Some(eid.clone());
        let (kind, preview) = match &env.payload {
            qioqio_core::EventPayload::UserInput { content, .. } => {
                ("user", truncate_preview(content, 72))
            }
            qioqio_core::EventPayload::ModelResponse { content, .. } => {
                ("assistant", truncate_preview(content, 72))
            }
            qioqio_core::EventPayload::ToolCall { tool_name, .. } => {
                ("tool_call", tool_name.clone())
            }
            qioqio_core::EventPayload::ToolResult { tool_name, .. } => {
                ("tool_result", tool_name.clone())
            }
            qioqio_core::EventPayload::ExternalAgentOutput {
                stream,
                content,
                is_final: true,
                ..
            } if stream == "stdout" => ("acp_reply", truncate_preview(content, 72)),
            _ => continue,
        };
        // Compute branch fork depth (increments only when an ancestor has >1 children)
        let mut branch_depth = 0usize;
        let mut cur = pid.clone();
        let mut hops = 0usize;
        while let Some(p) = cur {
            if children_count.get(&p).copied().unwrap_or(0) > 1 {
                branch_depth += 1;
            }
            cur = parent_of.get(&p).cloned().flatten();
            hops += 1;
            if hops > 64 {
                break;
            }
        }
        out.push(SessionEventSummary {
            event_id: eid,
            parent_id: pid,
            kind: kind.to_owned(),
            preview,
            is_head: false,
            depth: branch_depth,
        });
    }
    let resolved_head = if has_head_sidecar {
        sidecar_head
    } else {
        last_event_id
    };
    if let Some(ref head_id) = resolved_head {
        for item in &mut out {
            if item.event_id == *head_id {
                item.is_head = true;
            }
        }
    }
    out
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let single: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Rolls back a thread's `JsonlTreeEventLog` head pointer to `target_event_id` so subsequent
/// `--resume` turns branch cleanly from that checkpoint.
pub fn rollback_thread_session_to(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
    target_event_id: &str,
) -> Result<(), String> {
    let log_path = session_dir.join("events.jsonl");
    if !log_path.is_file() {
        return Err(format!("No events.jsonl at {}", log_path.display()));
    }
    let log = qioqio_core::JsonlTreeEventLog::open_exclusive(
        &log_path,
        qioqio_core::SessionOwnerInfo::current("desktop-rollback", None),
    )
    .map_err(|e| format!("open event log failed: {e}"))?;
    let target = qioqio_core::EventId::from_string(target_event_id.to_owned());
    rt.block_on(async { qioqio_core::EventLog::set_head(&log, Some(target)).await })
        .map_err(|e| format!("rollback failed: {e}"))
}

/// Compact summary of one entry read from a local `BlackboardStore` (`blackboard.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlackboardEntrySummary {
    pub key: String,
    pub owner: String,
    pub status: String,
    pub preview: String,
}

/// Reads real blackboard entries from `<session_dir>/blackboard.jsonl` or `<workdir>/.qioqio/blackboard.jsonl`.
#[must_use]
pub fn load_workspace_blackboard_entries(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> Vec<BlackboardEntrySummary> {
    let mut candidates = Vec::new();
    if let Some(sd) = session_dir {
        candidates.push(sd.join("blackboard.jsonl"));
    }
    if let Some(wd) = workdir {
        candidates.push(wd.join(".qioqio").join("blackboard.jsonl"));
        candidates.push(wd.join(".qioqio").join("blackboard").join("entries.jsonl"));
    }
    let Some(raw) = candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| std::fs::read_to_string(p).ok())
    else {
        return Vec::new();
    };
    let mut by_key: std::collections::BTreeMap<String, BlackboardEntrySummary> =
        std::collections::BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(op) = val.get("op").and_then(Value::as_str) {
            match op {
                "write" => {
                    let Some(entry) = val.get("entry") else { continue };
                    let Some(key) = entry
                        .get("key")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let owner = entry
                        .get("author")
                        .and_then(Value::as_str)
                        .unwrap_or("shared")
                        .to_owned();
                    let status = entry
                        .get("layer")
                        .and_then(Value::as_str)
                        .unwrap_or("working")
                        .to_owned();
                    let content_raw = entry
                        .get("value")
                        .map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    by_key.insert(
                        key.to_owned(),
                        BlackboardEntrySummary {
                            key: key.to_owned(),
                            owner,
                            status,
                            preview: truncate_preview(&content_raw, 80),
                        },
                    );
                }
                "delete" => {
                    if let Some(key) = val.get("key").and_then(Value::as_str) {
                        by_key.remove(key);
                    }
                }
                _ => {}
            }
            continue;
        }
        let Some(key) = val.get("key").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let owner = val
            .get("owner")
            .or_else(|| val.get("author"))
            .or_else(|| val.get("claimed_by"))
            .and_then(Value::as_str)
            .unwrap_or("shared")
            .to_owned();
        let status = val
            .get("status")
            .or_else(|| val.get("layer"))
            .and_then(Value::as_str)
            .unwrap_or("active")
            .to_owned();
        let content_raw = val
            .get("value")
            .or_else(|| val.get("content"))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        by_key.insert(
            key.to_owned(),
            BlackboardEntrySummary {
                key: key.to_owned(),
                owner,
                status,
                preview: truncate_preview(&content_raw, 80),
            },
        );
    }
    by_key.into_values().collect()
}

/// Appends one user-authored entry to the session or workspace `blackboard.jsonl` store
/// in real `JsonlGitStore`-compatible tagged record format (`<session_dir>`-first).
pub fn append_workspace_blackboard_entry(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    key: &str,
    value: &str,
) -> Result<PathBuf, String> {
    let clean_key = key.trim();
    let clean_val = value.trim();
    if clean_key.is_empty() {
        return Err("Blackboard key cannot be empty".to_owned());
    }
    let path = if let Some(sd) = session_dir {
        sd.join("blackboard.jsonl")
    } else if let Some(wd) = workdir {
        wd.join(".qioqio").join("blackboard.jsonl")
    } else {
        return Err("No active workspace or session directory".to_owned());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    }
    let now = chrono::Utc::now();
    let entry = qioqio_core::BlackboardEntry::new(
        clean_key.to_owned(),
        qioqio_core::BlackboardLayer::Working,
        qioqio_core::BlackboardEntryKind::Finding,
        crate::state::blackboard::parse_blackboard_value_input(clean_val),
        qioqio_core::AgentId::from_string("user".to_owned()),
    );
    let line = serde_json::json!({
        "op": "write",
        "entry": entry,
        "ts": now.to_rfc3339(),
    })
    .to_string();
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("failed opening {}: {e}", path.display()))?;
    writeln!(file, "{line}")
        .map_err(|e| format!("failed writing {}: {e}", path.display()))?;
    Ok(path)
}

/// Snapshot parsed from `qioqio-harness doctor --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessDoctorSnapshot {
    pub auth_authority: String,
    pub registered_providers: u64,
    pub daemon_status: String,
    pub hosted_session_count: u64,
    pub acp_ready_count: usize,
    pub acp_total_count: usize,
    pub acp_summary: String,
}

/// Runs `qioqio-harness doctor --json` and parses its structured diagnostic snapshot.
pub fn run_harness_doctor_blocking() -> Result<HarnessDoctorSnapshot, String> {
    let bin = find_qioqio_harness_bin()
        .ok_or_else(|| "qioqio-harness binary not found on PATH or next to desktop".to_owned())?;
    let out = std::process::Command::new(&bin)
        .args(["doctor", "--json"])
        .output()
        .map_err(|e| format!("failed launching {}: {e}", bin.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "qioqio-harness doctor exited with failure".to_owned()
        } else {
            stderr
        });
    }
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("invalid doctor JSON output: {e}"))?;
    let auth_authority = val
        .pointer("/auth/authority")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let registered_providers = val
        .pointer("/auth/registered_providers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let daemon_status = val
        .pointer("/daemon/status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let hosted_session_count = val
        .pointer("/daemon/hosted_session_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let adapters = val
        .pointer("/acp/adapters")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let acp_total_count = adapters.len();
    let mut ready_names = Vec::new();
    for item in &adapters {
        if item.get("on_path").and_then(Value::as_bool) == Some(true)
            && let Some(b) = item.get("binary").and_then(Value::as_str)
        {
            ready_names.push(b.to_owned());
        }
    }
    let acp_ready_count = ready_names.len();
    let acp_summary = if ready_names.is_empty() {
        "No ACP binaries on PATH".to_owned()
    } else {
        ready_names.join(", ")
    };
    Ok(HarnessDoctorSnapshot {
        auth_authority,
        registered_providers,
        daemon_status,
        hosted_session_count,
        acp_ready_count,
        acp_total_count,
        acp_summary,
    })
}

/// Structured result parsed from `qioqio-harness compact --json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct HarnessCompactOutcome {
    pub compacted: bool,
    pub checkpoint_event_id: Option<String>,
    pub pruned_up_to: Option<String>,
    pub summary: Option<String>,
    pub before_messages: usize,
    pub after_messages: usize,
    pub kept_messages_count: usize,
    pub before_estimated_tokens: u64,
    pub after_estimated_tokens: u64,
    pub reason: Option<String>,
    #[serde(default)]
    pub idempotent_replay: bool,
}

/// Classifies a local `qioqio-harness compact` invocation error so Desktop can distinguish
/// definitive pre-commit rejection from an unconfirmed/unknown outcome (e.g. lost stdout JSON or
/// signal termination) and retain the original `request_id` for idempotent retry/reconciliation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompactionInvokeError {
    DefinitiveRejection(String),
    UnknownOutcome(String),
}

impl CompactionInvokeError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::DefinitiveRejection(m) | Self::UnknownOutcome(m) => m.as_str(),
        }
    }
}

/// Runs authoritative `qioqio-harness compact --session-dir <dir> --json` against the active
/// session event log without mutating historical records.
pub fn run_harness_compact_blocking(
    harness_bin: &Path,
    session_dir: &Path,
    workdir: &Path,
    target_tokens: Option<usize>,
    request_id: Option<&str>,
    extra_env: &[(String, String)],
) -> Result<HarnessCompactOutcome, CompactionInvokeError> {
    let mut cmd = std::process::Command::new(harness_bin);
    cmd.env("PATH", enriched_gui_path());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.arg("compact")
        .arg("--session-dir")
        .arg(session_dir)
        .arg("--workdir")
        .arg(workdir)
        .arg("--json");
    if let Some(target) = target_tokens {
        cmd.arg("--target-tokens").arg(target.to_string());
    }
    if let Some(req_id) = request_id {
        cmd.arg("--request-id").arg(req_id);
    }
    let out = cmd.output().map_err(|e| {
        CompactionInvokeError::DefinitiveRejection(format!(
            "failed launching {}: {e}",
            harness_bin.display()
        ))
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Signal termination (no exit code) or silent exit cannot guarantee whether runtime
        // committed before exit -> treat as unknown outcome so retry reuses `request_id`.
        if out.status.code().is_none() || stderr.is_empty() {
            return Err(CompactionInvokeError::UnknownOutcome(if stderr.is_empty() {
                format!(
                    "qioqio-harness compact terminated without diagnostic (status {:?})",
                    out.status.code()
                )
            } else {
                stderr
            }));
        }
        return Err(CompactionInvokeError::DefinitiveRejection(stderr));
    }
    serde_json::from_slice::<HarnessCompactOutcome>(&out.stdout).map_err(|e| {
        CompactionInvokeError::UnknownOutcome(format!(
            "compaction response could not be parsed (outcome unconfirmed): {e}"
        ))
    })
}

/// Authoritative compaction checkpoint record projected from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCompactionRecord {
    pub checkpoint_event_id: String,
    pub request_id: Option<String>,
    pub summary: String,
    pub before_messages: usize,
    pub after_messages: usize,
    pub before_estimated_tokens: Option<u64>,
    pub after_estimated_tokens: Option<u64>,
    pub timestamp: String,
}

/// Read-only authoritative runtime projection recovered from `<session_dir>/events.jsonl` active lineage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionLineageProjection {
    pub compactions: Vec<SessionCompactionRecord>,
    pub active_context_tokens_est: Option<u64>,
    /// Prompt input tokens from the single latest model request in active lineage.
    pub last_request_input_tokens: Option<u64>,
    /// Cumulative prompt input tokens summed across all model requests in the latest turn.
    pub last_turn_input_tokens: Option<u64>,
}

/// Reads active lineage from `<session_dir>/events.jsonl` strictly read-only to recover committed
/// runtime compaction checkpoints and truthful active-context / request-vs-turn token usage.
#[must_use]
pub fn read_session_lineage_projection(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
) -> Option<SessionLineageProjection> {
    let log_path = session_dir.join("events.jsonl");
    if !log_path.is_file() {
        return None;
    }
    let log = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path).ok()?;
    let lineage = rt.block_on(async {
        let head = qioqio_core::EventLog::head(&log).await.ok()??;
        qioqio_core::EventLog::lineage(&log, &head).await.ok()
    })?;
    if lineage.is_empty() {
        return Some(SessionLineageProjection::default());
    }
    let mut active: Vec<qioqio_core::ChatMessage> = Vec::new();
    let mut compactions = Vec::new();
    for (idx, env) in lineage.iter().enumerate() {
        match &env.payload {
            qioqio_core::EventPayload::CompactionCheckpoint {
                summary,
                pruned_up_to,
                kept_messages,
                request_id,
                ..
            } => {
                let before_messages = active.len();
                let before_estimated_tokens = (!active.is_empty())
                    .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
                active.clear();
                active.push(qioqio_core::ChatMessage::system(format!(
                    "Compaction summary:\n{summary}"
                )));
                if !kept_messages.is_empty() {
                    active.extend(kept_messages.iter().cloned());
                } else if let Some(pos) = lineage[..idx].iter().position(|e| &e.id == pruned_up_to) {
                    for ev in &lineage[pos + 1..idx] {
                        push_active_msg_from_event(&ev.payload, &mut active);
                    }
                }
                let after_messages = active.len();
                let after_estimated_tokens = (!active.is_empty())
                    .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
                compactions.push(SessionCompactionRecord {
                    checkpoint_event_id: env.id.as_str().to_owned(),
                    request_id: request_id.clone(),
                    summary: summary.clone(),
                    before_messages,
                    after_messages,
                    before_estimated_tokens,
                    after_estimated_tokens,
                    timestamp: env
                        .timestamp
                        .with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string(),
                });
            }
            other => push_active_msg_from_event(other, &mut active),
        }
    }
    let active_context_tokens_est = (!active.is_empty())
        .then(|| qioqio_core::estimate_input_tokens("", &active, std::iter::empty()));
    let last_request_input_tokens = lineage.iter().rev().find_map(|env| match &env.payload {
        qioqio_core::EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
            Some(usage.input_tokens)
        }
        _ => None,
    });
    let last_user_idx = lineage
        .iter()
        .rposition(|env| matches!(env.payload, qioqio_core::EventPayload::UserInput { .. }))
        .unwrap_or(0);
    let turn_input_sum: u64 = lineage[last_user_idx..]
        .iter()
        .filter_map(|env| match &env.payload {
            qioqio_core::EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
                Some(usage.input_tokens)
            }
            _ => None,
        })
        .sum();
    let last_turn_input_tokens = (turn_input_sum > 0).then_some(turn_input_sum);
    Some(SessionLineageProjection {
        compactions,
        active_context_tokens_est,
        last_request_input_tokens,
        last_turn_input_tokens,
    })
}

/// Estimates active model-context tokens from `<session_dir>/events.jsonl` lineage,
/// respecting the latest `CompactionCheckpoint` (`summary` + `kept_messages`).
#[must_use]
pub fn estimate_session_active_context_tokens(
    rt: &tokio::runtime::Runtime,
    session_dir: &Path,
) -> Option<u64> {
    read_session_lineage_projection(rt, session_dir).and_then(|p| p.active_context_tokens_est)
}

fn push_active_msg_from_event(
    payload: &qioqio_core::EventPayload,
    out: &mut Vec<qioqio_core::ChatMessage>,
) {
    match payload {
        qioqio_core::EventPayload::UserInput { content, .. }
        | qioqio_core::EventPayload::SteeringInject { content, .. } => {
            out.push(qioqio_core::ChatMessage::user(content.clone()));
        }
        qioqio_core::EventPayload::ModelResponse {
            content,
            tool_calls,
            ..
        } => {
            if tool_calls.is_empty() {
                out.push(qioqio_core::ChatMessage::assistant(content.clone()));
            } else {
                out.push(qioqio_core::ChatMessage::assistant_tool_calls(
                    content.clone(),
                    tool_calls.clone(),
                ));
            }
        }
        qioqio_core::EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => {
            out.push(qioqio_core::ChatMessage::tool_result(
                call_id.clone(),
                tool_name.clone(),
                output.content.clone(),
            ));
        }
        qioqio_core::EventPayload::ExternalAgentOutput {
            stream,
            content,
            is_final: true,
            ..
        } if stream == "stdout" && !content.trim().is_empty() => {
            out.push(qioqio_core::ChatMessage::assistant(content.clone()));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
