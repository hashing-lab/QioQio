use super::*;

/// Parses structured category token counts (for example CodeBuddy's
/// `codebuddy.ai/usageByCategory`: `{systemPrompt, conversation, tools, mcp, skills}`)
/// into a stable, ordered `(category_key, tokens)` list.
#[must_use]
pub(crate) fn parse_usage_by_category(val: &Value) -> Vec<(String, u64)> {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    const PREFERRED_ORDER: &[&str] = &["systemPrompt", "conversation", "tools", "mcp", "skills"];
    let mut out = Vec::new();
    for &key in PREFERRED_ORDER {
        if let Some(tokens) = obj.get(key).and_then(Value::as_u64).filter(|n| *n > 0) {
            out.push((key.to_owned(), tokens));
        }
    }
    let mut extra: Vec<(String, u64)> = obj
        .iter()
        .filter_map(|(k, v)| {
            if k == "version" || PREFERRED_ORDER.contains(&k.as_str()) {
                return None;
            }
            v.as_u64().filter(|n| *n > 0).map(|n| (k.clone(), n))
        })
        .collect();
    extra.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(extra);
    out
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
    parse_stream_json_value(&val, thread_id, turn_id)
}

/// Decodes a `RoomMemberStream` JSON payload by delegating to the standard `stream-json` decoder
/// so Room members reuse 100% of thinking, markdown, tool, and plan event decoding.
#[must_use]
pub fn decode_room_member_stream(
    thread_id: &str,
    turn_id: &str,
    payload: &Value,
) -> Option<LiveTurnEvent> {
    if let Some(raw_line) = payload.as_str() {
        parse_stream_json_line(raw_line, thread_id, turn_id)
    } else {
        parse_stream_json_value(payload, thread_id, turn_id)
    }
}

/// Parses one decoded `stream-json` event value scoped to `(thread_id, turn_id)`.
#[must_use]
pub fn parse_stream_json_value(
    val: &Value,
    thread_id: &str,
    turn_id: &str,
) -> Option<LiveTurnEvent> {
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
            // A streamed tool-name fragment does not establish a delegation.
            if name == "spawn_subagent" {
                return None;
            }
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
        "tool_call" | "tool_call_planned" => {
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
            } else if name.eq_ignore_ascii_case("screenshot") && !is_error {
                extract_screenshot_result_summary(&output).unwrap_or_default()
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
        "acp_usage" => {
            let usage = val.get("usage")?;
            let used_tokens = usage
                .get("context_used")
                .or_else(|| usage.get("used"))
                .and_then(Value::as_u64)
                .filter(|n| *n > 0);
            let limit_tokens = usage
                .get("size")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0);
            let input_tokens = usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output_tokens = usage
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached_tokens = usage
                .get("cached_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let is_provider_usage = usage
                .get("is_provider_usage")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_cumulative = usage.get("cumulative").and_then(Value::as_bool);
            let usage_by_category = usage
                .get("usage_by_category")
                .map(parse_usage_by_category)
                .unwrap_or_default();
            if used_tokens.is_none()
                && limit_tokens.is_none()
                && input_tokens == 0
                && output_tokens == 0
                && usage_by_category.is_empty()
            {
                return None;
            }
            Some(LiveTurnEvent::ContextUsage {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                used_tokens,
                limit_tokens,
                input_tokens,
                output_tokens,
                cached_tokens,
                is_provider_usage,
                is_cumulative,
                usage_by_category,
            })
        }
        "plan_update" => {
            let plan = val.get("plan")?;
            let source = match val.get("source").and_then(Value::as_str) {
                Some("acp") => TaskSource::AcpPlan,
                _ => TaskSource::NativePlan,
            };
            let replace_all = plan
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (tasks, milestones) = parse_plan_update_payload(thread_id, source, plan);
            if tasks.is_empty() && milestones.is_empty() && !replace_all {
                return None;
            }
            Some(LiveTurnEvent::PlanUpdated {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                tasks,
                milestones,
                replace_all,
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
        "live_view_update" => {
            let payload = val.get("payload")?;
            let action = payload
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("register")
                .to_owned();
            let entry = payload.get("entry").and_then(parse_live_view_event_item);
            let items = payload
                .get("items")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(parse_live_view_event_item)
                        .collect()
                })
                .unwrap_or_default();
            let open_hint = payload.get("open").and_then(Value::as_bool);
            Some(LiveTurnEvent::LiveViewUpdated {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                action,
                entry,
                items,
                open_hint,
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
            let blocked_reason = res.get("termination").and_then(|term| {
                let is_error_kind = term
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| matches!(k, "blocked" | "budget_exceeded"));
                if is_error_kind {
                    term.get("reason")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                } else {
                    term.get("Blocked")
                        .or_else(|| term.get("BudgetExceeded"))
                        .and_then(|v| v.get("reason"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                }
            });
            let is_verified = res.get("verified").and_then(Value::as_bool).unwrap_or(true);
            if let Some(reason) = blocked_reason
                && (!is_verified
                    || final_text
                        .as_deref()
                        .is_none_or(|s| s.trim().is_empty()))
            {
                return Some(LiveTurnEvent::TurnError {
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    message: reason,
                });
            }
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
            let cached_tokens = res
                .get("total_cached_tokens")
                .or_else(|| res.get("usage").and_then(|u| u.get("cached_tokens")))
                .or_else(|| res.get("usage").and_then(|u| u.get("cache_read_tokens")))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Some(LiveTurnEvent::TurnComplete {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                final_text,
                tokens_in,
                tokens_out,
                cached_tokens,
            })
        }
        "error" => {
            let message = val
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Remote harness error")
                .to_owned();
            Some(LiveTurnEvent::TurnError {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                message,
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

pub(super) fn tool_kind_from_name(name: &str) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("bb_") || lower.contains("blackboard") {
        ToolKind::Blackboard
    } else if lower.contains("read")
        || lower.contains("view_file")
        || lower.contains("list_dir")
        || lower == "ls"
    {
        ToolKind::Read
    } else if lower.contains("write") || lower.contains("create_file") {
        ToolKind::Write
    } else if lower.contains("edit") || lower.contains("patch") || lower.contains("replace") {
        ToolKind::Edit
    } else if lower.contains("search")
        || lower.contains("glob")
        || lower.contains("rg")
        || lower.contains("grep")
        || lower.contains("find")
    {
        ToolKind::Search
    } else if lower.contains("subagent")
        || lower.contains("spawn")
        || lower.contains("delegate")
        || lower.contains("orchestrate")
        || lower.contains("swarm")
        || lower == "manage_room_member_memory"
        || lower == "agent"
        || lower == "task"
    {
        ToolKind::SubAgent
    } else if lower.contains("mcp") {
        ToolKind::Mcp
    } else if lower == "mux_session"
        || lower.contains("bash")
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

fn is_placeholder_tool_title(raw: &str) -> bool {
    let inner = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
        .trim();
    inner.is_empty()
        || matches!(
            inner.to_ascii_lowercase().as_str(),
            "undefined"
                | "null"
                | "none"
                | "[object object]"
                | "deferexecutetool"
                | "defer_execute_tool"
                | "execute_deferred_tool"
        )
}

fn clean_single_line_bash_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim().trim_matches('`').trim();
    let mut lines = trimmed.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or("");
    let has_more = lines.next().is_some();
    let mut out: String = first.chars().take(max_chars).collect();
    if first.chars().count() > max_chars || has_more {
        out.push('…');
    }
    out
}

fn tool_kind_from_call(name: &str, args: &Value) -> ToolKind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("bb_") || lower.contains("blackboard") {
        return ToolKind::Blackboard;
    }
    if args
        .get("subagent_type")
        .or_else(|| args.get("roster_role"))
        .or_else(|| args.get("Role"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return ToolKind::SubAgent;
    }
    if let Some(acp_kind) = args.get("_acp_kind").and_then(Value::as_str) {
        match acp_kind {
            "read" => return ToolKind::Read,
            "edit" | "delete" | "move" => return ToolKind::Edit,
            "search" => return ToolKind::Search,
            "execute" => return ToolKind::Bash,
            "fetch" => {
                if lower.contains("search")
                    || args.get("query").is_some()
                    || args.get("task").is_some()
                {
                    return ToolKind::Search;
                }
                return ToolKind::Mcp;
            }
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
        ToolKind::Bash => arg_str(
            args,
            &["command", "cmd", "CommandLine", "script", "input", "stdin", "session_id"],
        )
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
        ToolKind::Search => {
            let eff = args.get("params").filter(|v| v.is_object()).unwrap_or(args);
            arg_str(
                eff,
                &["pattern", "query", "Query", "task", "prompt", "glob", "url", "URL", "path"],
            )
            .or_else(|| {
                arg_str(
                    args,
                    &["pattern", "query", "Query", "task", "prompt", "glob", "url", "URL", "path"],
                )
            })
            .map(str::to_owned)
            .or_else(|| first_acp_location(args).map(str::to_owned))
            .unwrap_or_default()
        }
        ToolKind::SubAgent => {
            if name == "manage_room_member_memory" {
                let member = arg_str(args, &["member"]).map(|m| m.trim_start_matches('@'));
                let action = arg_str(args, &["action"]);
                return match (member, action) {
                    (Some(m), Some(a)) => format!("@{m} · {a}").chars().take(80).collect(),
                    (Some(m), None) => format!("@{m}").chars().take(80).collect(),
                    (None, Some(a)) => a.chars().take(80).collect(),
                    (None, None) => String::new(),
                };
            }
            let role = arg_str(
                args,
                &["roster_role", "role", "Role", "subagent_type", "agent", "name"],
            );
            let task = arg_str(
                args,
                &["task", "description", "Prompt", "prompt", "goal", "brief"],
            );
            match (role, task) {
                (Some(r), Some(t)) => format!("{r}: {t}").chars().take(80).collect(),
                (Some(r), None) => r.chars().take(80).collect(),
                (None, Some(t)) => t.chars().take(80).collect(),
                (None, None) => arg_str(args, &["_acp_title"])
                    .filter(|t| !t.eq_ignore_ascii_case(name))
                    .map(|s| s.chars().take(80).collect())
                    .unwrap_or_default(),
            }
        }
        ToolKind::Blackboard => arg_str(args, &["key", "prefix", "id", "name", "target"])
            .map(|s| s.chars().take(80).collect())
            .unwrap_or_default(),
        ToolKind::Mcp => {
            if name.eq_ignore_ascii_case("screenshot") {
                return arg_str(args, &["url", "caption", "target"])
                    .unwrap_or("screen")
                    .chars()
                    .take(80)
                    .collect();
            }
            let eff = args.get("params").filter(|v| v.is_object()).unwrap_or(args);
            arg_str(
                eff,
                &[
                    "scenario", "url", "URL", "query", "Query", "action", "task", "prompt",
                    "path", "key", "title", "command",
                ],
            )
            .or_else(|| {
                arg_str(
                    args,
                    &[
                        "scenario", "url", "URL", "query", "Query", "action", "task", "prompt",
                        "path", "key", "title", "command",
                    ],
                )
            })
            .or_else(|| {
                arg_str(args, &["_acp_title"]).filter(|t| !is_placeholder_tool_title(t))
            })
            .map(|s| s.chars().take(80).collect())
            .or_else(|| first_acp_location(args).map(str::to_owned))
            .unwrap_or_default()
        }
    }
}

fn extract_tool_call_title(name: &str, kind: ToolKind, args: &Value, target: &str) -> String {
    if name == "spawn_subagent" {
        return name.to_owned();
    }
    let clean_name = if is_placeholder_tool_title(name) {
        if kind == ToolKind::Search {
            "WebSearch"
        } else if args.get("_acp_kind").and_then(Value::as_str) == Some("fetch") {
            "WebFetch"
        } else {
            "tool"
        }
    } else {
        name
    };
    if let Some(acp_title) = arg_str(args, &["_acp_title"])
        .filter(|t| !is_placeholder_tool_title(t))
    {
        if kind == ToolKind::Bash {
            let cleaned = clean_single_line_bash_label(acp_title, 64);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        // When an ACP adapter (e.g. CodeBuddy) replaces `title` with a quoted copy of the
        // query/URL that is already captured in `target`, keep the canonical tool name so the
        // timeline renders `Searching <query>` instead of `Calling "<query>"` + duplicated body.
        let unquoted = acp_title.trim().trim_matches('"').trim();
        let duplicates_target = !target.trim().is_empty()
            && (unquoted == target.trim()
                || target.trim().starts_with(unquoted)
                || unquoted.starts_with(target.trim()));
        if !duplicates_target {
            return acp_title.to_owned();
        }
    }
    if let Some(summary) = arg_str(args, &["toolSummary", "description"]) {
        return summary.to_owned();
    }
    match kind {
        ToolKind::Bash if !target.is_empty() => clean_single_line_bash_label(target, 64),
        _ => clean_name.to_owned(),
    }
}

fn extract_tool_call_diff_stats(name: &str, args: &Value) -> Option<(usize, usize)> {
    if name == "edit" {
        let mut add = 0usize;
        let mut del = 0usize;
        if let Some(edits) = args.get("edits").and_then(Value::as_array) {
            for item in edits {
                if let Some(old_txt) = item
                    .get("old_text")
                    .or_else(|| item.get("oldText"))
                    .and_then(Value::as_str)
                {
                    del += old_txt.lines().count();
                }
                if let Some(new_txt) = item
                    .get("new_text")
                    .or_else(|| item.get("newText"))
                    .and_then(Value::as_str)
                {
                    add += new_txt.lines().count();
                }
            }
        } else {
            if let Some(old_txt) = args
                .get("old_text")
                .or_else(|| args.get("oldText"))
                .and_then(Value::as_str)
            {
                del += old_txt.lines().count();
            }
            if let Some(new_txt) = args
                .get("new_text")
                .or_else(|| args.get("newText"))
                .and_then(Value::as_str)
            {
                add += new_txt.lines().count();
            }
        }
        if add > 0 || del > 0 {
            return Some((add, del));
        }
    }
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

fn extract_screenshot_result_summary(output: &str) -> Option<String> {
    let val: Value = serde_json::from_str(output.trim()).ok()?;
    let w = val.get("width").and_then(Value::as_u64).unwrap_or(0);
    let h = val.get("height").and_then(Value::as_u64).unwrap_or(0);
    let mode = val
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (w > 0 && h > 0, mode) {
        (true, Some(m)) => Some(format!("{w}×{h} · {m}")),
        (true, None) => Some(format!("{w}×{h}")),
        (false, Some(m)) => Some(m.to_owned()),
        (false, None) => None,
    }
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
    } else if low.contains("codebuddy") || low.contains("code-buddy") || low == "cbc" {
        Some(crate::infra::service::AgentBackend::AcpCodeBuddy)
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
        .get("todos")
        .or_else(|| plan.get("entries"))
        .or_else(|| plan.get("steps"))
        .and_then(Value::as_array)
    {
        for (idx, item) in entries.iter().take(64).enumerate() {
            let Some(title) = item
                .get("content")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("text"))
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
            let item_source = match item
                .get("source")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("user") => TaskSource::User,
                Some("cli_todos") => TaskSource::CliTodos,
                Some("acp") => TaskSource::AcpPlan,
                Some("proposed") => TaskSource::ProposedPlan,
                _ => source,
            };
            tasks.push(ThreadTaskItem {
                id,
                thread_id: thread_id.to_owned(),
                title: title.to_owned(),
                status,
                source: item_source,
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

/// Reads `<session_dir>/todos.json` (shared with CLI `/todos` and Agent `todo` tool).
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
    let now_ms = session_todos_mtime_ms(session_dir)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let text = item
                .get("text")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)?
                .trim();
            if text.is_empty() {
                return None;
            }
            let status = match item
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("in_progress" | "inprogress" | "active" | "running" | "wip") => {
                    TaskStepStatus::InProgress
                }
                Some("done" | "completed" | "finished") => TaskStepStatus::Completed,
                _ => TaskStepStatus::Pending,
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("cli-todo-{}-{}", thread_id, idx + 1));
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let source = match item
                .get("source")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("user") => TaskSource::User,
                Some("agent" | "native") => TaskSource::NativePlan,
                Some("acp") => TaskSource::AcpPlan,
                Some("proposed") => TaskSource::ProposedPlan,
                _ => TaskSource::CliTodos,
            };
            Some(ThreadTaskItem {
                id,
                thread_id: thread_id.to_owned(),
                title: text.to_owned(),
                status,
                source,
                detail,
                updated_at_ms: now_ms,
            })
        })
        .collect()
}

/// Returns the modification timestamp (ms since Unix epoch) of `<session_dir>/todos.json`, if present.
#[must_use]
pub fn session_todos_mtime_ms(session_dir: &Path) -> Option<i64> {
    let meta = std::fs::metadata(session_dir.join("todos.json")).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_millis()).ok()
}

/// Atomically mirrors Desktop thread tasks to `<session_dir>/todos.json` so CLI `/todos`
/// and the Agent `todo` tool observe user edits immediately.
pub fn save_session_todos_tasks(session_dir: &Path, tasks: &[ThreadTaskItem]) {
    if std::fs::create_dir_all(session_dir).is_err() {
        return;
    }
    let items: Vec<Value> = tasks
        .iter()
        .map(|t| {
            let status = match t.status {
                TaskStepStatus::Pending => "pending",
                TaskStepStatus::InProgress => "in_progress",
                TaskStepStatus::Completed => "done",
            };
            let source = match t.source {
                TaskSource::User => "user",
                TaskSource::NativePlan => "agent",
                TaskSource::AcpPlan => "acp",
                TaskSource::ProposedPlan => "proposed",
                TaskSource::CliTodos => "cli_todos",
            };
            let mut obj = serde_json::json!({
                "id": t.id,
                "text": t.title,
                "status": status,
                "source": source,
            });
            if !t.detail.trim().is_empty()
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("detail".to_owned(), Value::String(t.detail.clone()));
            }
            obj
        })
        .collect();
    let doc = serde_json::json!({ "items": items });
    let Ok(body) = serde_json::to_string_pretty(&doc) else {
        return;
    };
    let path = session_dir.join("todos.json");
    let tmp = session_dir.join(format!(".todos.json.{}.tmp", uuid::Uuid::new_v4()));
    if std::fs::write(&tmp, format!("{body}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn parse_live_view_source(raw: Option<&str>) -> LiveViewSource {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("agent") => LiveViewSource::Agent,
        Some("user") => LiveViewSource::User,
        _ => LiveViewSource::AutoDiscovered,
    }
}

fn parse_live_view_event_item(v: &Value) -> Option<LiveViewEventItem> {
    let url = v.get("url").and_then(Value::as_str)?.trim();
    if url.is_empty() {
        return None;
    }
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let subtitle = v
        .get("subtitle")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let source = parse_live_view_source(v.get("source").and_then(Value::as_str));
    Some(LiveViewEventItem {
        id,
        title,
        subtitle,
        url: url.to_owned(),
        source,
    })
}

/// Returns the modification timestamp (ms since Unix epoch) of `<session_dir>/live_views.json`, if present.
#[must_use]
pub fn session_live_views_mtime_ms(session_dir: &Path) -> Option<i64> {
    let meta = std::fs::metadata(session_dir.join("live_views.json")).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_millis()).ok()
}

/// Reads `<session_dir>/live_views.json` (shared with Agent `live_view` tool).
#[must_use]
pub fn load_session_live_views(thread_id: &str, session_dir: &Path) -> Vec<LiveViewEntry> {
    let raw = match std::fs::read_to_string(session_dir.join("live_views.json")) {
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
    let now_ms = session_live_views_mtime_ms(session_dir)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let parsed = parse_live_view_event_item(item)?;
            let normalized = crate::domain::normalize_live_view_url(&parsed.url).ok()?;
            let updated_at_ms = item
                .get("updated_at_ms")
                .and_then(Value::as_i64)
                .unwrap_or(now_ms);
            Some(LiveViewEntry {
                id: parsed
                    .id
                    .unwrap_or_else(|| format!("lv-{thread_id}-{}", idx + 1)),
                thread_id: thread_id.to_owned(),
                title: parsed.title,
                subtitle: parsed.subtitle,
                url: normalized,
                source: parsed.source,
                position: idx,
                created_at_ms: updated_at_ms,
                updated_at_ms,
                health: LiveViewHealth::Unknown,
                last_checked_ms: 0,
            })
        })
        .collect()
}

/// Atomically mirrors Desktop thread Live Views to `<session_dir>/live_views.json`.
pub fn save_session_live_views(session_dir: &Path, entries: &[&LiveViewEntry]) {
    if std::fs::create_dir_all(session_dir).is_err() {
        return;
    }
    let items: Vec<Value> = entries
        .iter()
        .map(|e| {
            let source = match e.source {
                LiveViewSource::Agent => "agent",
                LiveViewSource::User => "user",
                LiveViewSource::AutoDiscovered => "auto_discovered",
            };
            serde_json::json!({
                "id": e.id,
                "title": e.title,
                "subtitle": e.subtitle,
                "url": e.url,
                "source": source,
                "updated_at_ms": e.updated_at_ms,
            })
        })
        .collect();
    let doc = serde_json::json!({ "items": items });
    let Ok(body) = serde_json::to_string_pretty(&doc) else {
        return;
    };
    let path = session_dir.join("live_views.json");
    let tmp = session_dir.join(format!(".live_views.json.{}.tmp", uuid::Uuid::new_v4()));
    if std::fs::write(&tmp, format!("{body}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_todos_round_trip_preserves_id_status_source_and_detail() {
        let dir = std::env::temp_dir().join(format!("qioqio_desktop_todos_{}", uuid::Uuid::new_v4()));
        let input = vec![
            ThreadTaskItem {
                id: "u-1".into(),
                thread_id: "thr-1".into(),
                title: "User todo".into(),
                status: TaskStepStatus::Completed,
                source: TaskSource::User,
                detail: "checked".into(),
                updated_at_ms: 10,
            },
            ThreadTaskItem {
                id: "a-2".into(),
                thread_id: "thr-1".into(),
                title: "Agent todo".into(),
                status: TaskStepStatus::InProgress,
                source: TaskSource::NativePlan,
                detail: "running".into(),
                updated_at_ms: 20,
            },
        ];
        save_session_todos_tasks(&dir, &input);
        assert!(session_todos_mtime_ms(&dir).is_some());
        let loaded = load_session_todos_tasks("thr-1", &dir);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, "u-1");
        assert_eq!(loaded[0].status, TaskStepStatus::Completed);
        assert_eq!(loaded[0].source, TaskSource::User);
        assert_eq!(loaded[0].detail, "checked");
        assert_eq!(loaded[1].id, "a-2");
        assert_eq!(loaded[1].status, TaskStepStatus::InProgress);
        assert_eq!(loaded[1].source, TaskSource::NativePlan);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_stream_plan_update_parses_todos_and_replace_all_flag() {
        let line = serde_json::json!({
            "type": "plan_update",
            "source": "native",
            "plan": {
                "replace_all": true,
                "todos": [
                    { "id": "u-1", "title": "Keep user item", "status": "completed", "source": "user" },
                    { "id": "t-2", "title": "Next step", "status": "pending", "source": "agent" }
                ]
            }
        })
        .to_string();
        let ev = parse_stream_json_line(&line, "thr-1", "turn-1").expect("decoded event");
        let LiveTurnEvent::PlanUpdated {
            tasks, replace_all, ..
        } = ev
        else {
            panic!("expected PlanUpdated");
        };
        assert!(replace_all);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].source, TaskSource::User);
        assert_eq!(tasks[0].status, TaskStepStatus::Completed);
        assert_eq!(tasks[1].source, TaskSource::NativePlan);
    }
}
