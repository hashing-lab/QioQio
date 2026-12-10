use super::*;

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
        "subagent_progress" => Some(LiveTurnEvent::DelegationProgress {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
            call_id: val.get("call_id")?.as_str()?.to_owned(),
            step: val.get("step")?.as_u64()?,
        }),
        "subagent_settled" => Some(LiveTurnEvent::DelegationSettled {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
            call_id: val.get("call_id")?.as_str()?.to_owned(),
            failed: val.get("failed")?.as_bool()?,
        }),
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
            let mut output = val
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
            if let Some(path) = val.get("spill_path").and_then(Value::as_str)
                && !output.contains(path)
            {
                output.push_str(&format!("\n\nFull output · {path}"));
            }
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


/// Parses ACP plan entries or native `update_plan` (`current_task`, `steps`, `milestones`) into desktop task & milestone items.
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
