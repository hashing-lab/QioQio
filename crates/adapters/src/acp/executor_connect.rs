use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, InitializeResponse, McpServer,
    NewSessionRequest, PromptRequest, RequestPermissionRequest, RequestPermissionResponse,
    SessionConfigId, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigValueId, SessionId as AcpSessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, TextContent, ToolCallContent, ToolCallLocation, ToolCallStatus,
    ToolKind,
};
use agent_client_protocol::{AcpAgent, Agent, Client, LineDirection};
use qioqio_core::{
    AgentTask, EventPayload, HookStage, TokenUsage, ToolCallId, ToolOutput,
};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::adapter::{
    AcpAgentAdapter, RunResultSlot, StreamItem, parse_acp_meta_usage,
    parse_prompt_response_usage, wall_cancel_grace_windows,
};
use super::policy::{
    evaluate_sync_policy, extract_content_text, resolve_permission_outcome, to_permission_view,
    tool_kind_to_str,
};
use super::types::{AcpPermissionDecision, AcpPermissionPolicy, AcpSupervisorAction};

fn extract_acp_meta_tool_name(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    let map = meta?;
    map.get("codebuddy.ai/toolName")
        .or_else(|| map.get("toolName"))
        .or_else(|| map.get("tool_name"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_placeholder_acp_title(s))
        .map(str::to_owned)
}

fn is_placeholder_acp_title(raw: &str) -> bool {
    let inner = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`'))
        .trim();
    inner.is_empty()
        || matches!(
            inner.to_ascii_lowercase().as_str(),
            "undefined" | "null" | "none" | "[object object]"
        )
}

fn sanitize_acp_title(title: Option<&str>) -> Option<&str> {
    title
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_placeholder_acp_title(s))
}

fn is_quoted_acp_display_title(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"')
}

fn is_generic_acp_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty()
        || is_placeholder_acp_title(trimmed)
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "acp_tool"
                | "tool"
                | "deferexecutetool"
                | "defer_execute_tool"
                | "execute_deferred_tool"
        )
}

fn acp_args_only_metadata(args: &serde_json::Value) -> bool {
    match args {
        serde_json::Value::Object(map) => map.keys().all(|k| k.starts_with("_acp_")),
        serde_json::Value::Null => true,
        _ => false,
    }
}

fn unwrap_acp_tool_name(
    raw_name: Option<&str>,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    raw_title: Option<&str>,
    raw_input: Option<&serde_json::Value>,
    tracked_name: Option<&str>,
) -> Option<String> {
    let clean_name = raw_name
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_placeholder_acp_title(s));
    let meta_name = extract_acp_meta_tool_name(meta);
    let clean_tracked = tracked_name
        .map(str::trim)
        .filter(|s| !is_generic_acp_tool_name(s) && !is_quoted_acp_display_title(s));
    let clean_title = sanitize_acp_title(raw_title);

    // Prefer protocol `name`, then provider `_meta["codebuddy.ai/toolName"]` / `toolName`,
    // then an already-tracked canonical name (so mutated display titles like `"\"query\""` or
    // `"\"undefined\""` never clobber `"WebSearch"`), and finally a sanitized `title`.
    let base = clean_name
        .or(meta_name.as_deref())
        .or(clean_tracked)
        .or(clean_title)?;
    if matches!(
        base.to_ascii_lowercase().as_str(),
        "deferexecutetool" | "defer_execute_tool" | "execute_deferred_tool"
    ) && let Some(inner) = raw_input
        .and_then(serde_json::Value::as_object)
        .and_then(|m| m.get("toolName").or_else(|| m.get("tool_name")))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_placeholder_acp_title(s))
    {
        return Some(inner.to_owned());
    }
    Some(base.to_owned())
}

const MAX_ACP_TOOL_META_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(super) struct ActiveToolState {
    pub(super) name: String,
    pub(super) started: std::time::Instant,
    pub(super) streamed_output: String,
    pub(super) last_emitted_call: Option<(String, serde_json::Value)>,
}

impl ActiveToolState {
    fn new(name: String) -> Self {
        Self {
            name,
            started: std::time::Instant::now(),
            streamed_output: String::new(),
            last_emitted_call: None,
        }
    }

    fn append_output(&mut self, chunk: &str) {
        if chunk.is_empty() || self.streamed_output.len() >= MAX_ACP_TOOL_META_OUTPUT_BYTES {
            return;
        }
        let rem = MAX_ACP_TOOL_META_OUTPUT_BYTES.saturating_sub(self.streamed_output.len());
        if chunk.len() <= rem {
            self.streamed_output.push_str(chunk);
        } else {
            let mut end = rem;
            while end > 0 && !chunk.is_char_boundary(end) {
                end -= 1;
            }
            self.streamed_output.push_str(&chunk[..end]);
        }
    }
}

pub(super) type ActiveToolMap = Arc<Mutex<HashMap<String, ActiveToolState>>>;

/// Formats an ACP RPC error for the user. `authRequired` errors (e.g. pi-acp's
/// "Configure an API key or log in") are translated into an actionable login
/// notice instead of dumping the raw `authMethods` JSON blob into the transcript.
pub(super) fn format_acp_error(stage: &str, err: &agent_client_protocol::Error) -> String {
    if err.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED {
        let msg = err.message.trim().trim_end_matches('.');
        let mut out = String::from("external agent requires login");
        if !msg.is_empty() {
            out.push_str(": ");
            out.push_str(msg);
        }
        if let Some(cmd) = extract_terminal_login_hint(err.data.as_ref()) {
            out.push_str(". Open a terminal and run: `");
            out.push_str(&cmd);
            out.push_str("`, then retry.");
        } else {
            out.push_str(". Run the agent's login/API-key setup in a terminal, then retry.");
        }
        return format!("{stage}: {out}");
    }
    format!("{stage}: {err}")
}

/// Appends a bounded diagnostic excerpt from child `stderr` when an opaque ACP RPC
/// error fails outside `AUTH_REQUIRED` (for example a crashed subprocess masking a
/// missing Node built-in module or CLI panic behind `"Internal error"`).
pub(super) fn format_acp_error_with_stderr(
    stage: &str,
    err: &agent_client_protocol::Error,
    stderr_tail: &[String],
) -> String {
    let base = format_acp_error(stage, err);
    if err.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED || stderr_tail.is_empty() {
        return base;
    }

    let is_root_cause = |line: &str| {
        line.contains("Error [")
            || line.contains("No such built-in module")
            || line.contains("Cannot find module")
            || line.contains("Node.js v")
            || line.contains("panic")
            || line.contains("FATAL")
    };
    let is_exit_summary = |line: &str| {
        line.contains("exited code=")
            || line.contains("exited with")
            || line.contains("killed by signal")
    };
    let is_code_frame = |line: &str| line.contains("throw new ");
    let is_diagnostic = |line: &str| {
        line.contains("ERR_")
            || line.contains("Error")
            || line.contains("Exception")
            || line.contains("No such")
            || line.contains("failed")
            || line.contains("exited")
    };

    fn push_unique<'a>(target: &mut Vec<&'a str>, line: &'a str) {
        if !target.contains(&line) {
            target.push(line);
        }
    }

    let mut root_causes: Vec<&str> = Vec::new();
    let mut exit_lines: Vec<&str> = Vec::new();
    let mut diag_lines: Vec<&str> = Vec::new();
    for line in stderr_tail {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_root_cause(trimmed) {
            push_unique(&mut root_causes, trimmed);
        }
        if is_exit_summary(trimmed) {
            push_unique(&mut exit_lines, trimmed);
        }
        if is_diagnostic(trimmed) {
            push_unique(&mut diag_lines, trimmed);
        }
    }

    let mut picked: Vec<&str> = Vec::new();
    if !root_causes.is_empty() {
        let primary_cause = root_causes
            .iter()
            .rev()
            .copied()
            .find(|l| !l.contains("Node.js v"))
            .unwrap_or_else(|| root_causes[root_causes.len() - 1]);
        push_unique(&mut picked, primary_cause);
        if let Some(&exit_line) = exit_lines.last() {
            push_unique(&mut picked, exit_line);
        } else if let Some(&node_ver) = root_causes.iter().rev().find(|l| l.contains("Node.js v")) {
            push_unique(&mut picked, node_ver);
        }
    } else if !diag_lines.is_empty() {
        let non_frame: Vec<&str> = diag_lines
            .iter()
            .copied()
            .filter(|l| !is_code_frame(l))
            .collect();
        picked = if non_frame.is_empty() {
            diag_lines
        } else {
            non_frame
        };
    }

    if picked.is_empty() {
        for line in stderr_tail.iter().rev().take(2).collect::<Vec<_>>().into_iter().rev() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                push_unique(&mut picked, trimmed);
            }
        }
    }
    if picked.is_empty() {
        return base;
    }
    if picked.len() > 2 {
        picked = picked[picked.len() - 2..].to_vec();
    }

    let mut excerpt = picked.join(" | ");
    const MAX_EXCERPT_CHARS: usize = 260;
    if excerpt.chars().count() > MAX_EXCERPT_CHARS {
        let keep = MAX_EXCERPT_CHARS.saturating_sub(1);
        excerpt = excerpt.chars().take(keep).collect();
        excerpt.push('…');
    }
    if base.contains(&excerpt) {
        return base;
    }
    format!("{base} (stderr: {excerpt})")
}

/// Extracts a concrete terminal-login command from `authRequired` error data:
/// the first `type: "terminal"` auth method, preferring the agent-provided
/// `_meta.terminal-auth` launch spec (`pi-acp --terminal-login` etc.).
fn extract_terminal_login_hint(data: Option<&serde_json::Value>) -> Option<String> {
    let methods = data?.get("authMethods")?.as_array()?;
    for method in methods {
        if method.get("type").and_then(serde_json::Value::as_str) != Some("terminal") {
            continue;
        }
        if let Some(launch) = method.pointer("/_meta/terminal-auth") {
            let command = launch.get("command")?.as_str()?;
            let args: Vec<&str> = launch
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
                .unwrap_or_default();
            let joined = format!("{} {}", command, args.join(" "));
            let joined = joined.trim();
            if !joined.is_empty() {
                return Some(joined.to_owned());
            }
        }
    }
    None
}

pub(super) fn extract_explicit_model(task: &AgentTask) -> Option<String> {
    let explicit = task
        .metadata
        .get("explicit_model")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let m = task.model.trim();
    if explicit && !m.is_empty() && !m.eq_ignore_ascii_case("default") {
        Some(m.to_owned())
    } else {
        None
    }
}

pub(super) fn extract_explicit_effort(task: &AgentTask) -> Option<String> {
    task.metadata
        .get("reasoning_effort")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        .map(str::to_owned)
}

fn extract_config_option_entries(opt: &SessionConfigOption) -> Vec<(String, Option<String>)> {
    let raw = serde_json::to_value(opt).unwrap_or_else(|_| json!({}));
    let mut entries = Vec::new();
    let push_item = |item: &serde_json::Value, out: &mut Vec<(String, Option<String>)>| {
        if let Some(val) = item.get("value").and_then(serde_json::Value::as_str) {
            let name = item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            out.push((val.to_owned(), name));
        }
    };
    if let Some(options) = raw.get("options").and_then(serde_json::Value::as_array) {
        for item in options {
            if let Some(group_items) = item.get("options").and_then(serde_json::Value::as_array) {
                for choice in group_items {
                    push_item(choice, &mut entries);
                }
            } else {
                push_item(item, &mut entries);
            }
        }
    }
    entries
}

fn extract_config_option_values(opt: &SessionConfigOption) -> Vec<String> {
    extract_config_option_entries(opt)
        .into_iter()
        .map(|(v, _)| v)
        .collect()
}

fn find_model_config(
    config_options: Option<&[SessionConfigOption]>,
) -> (SessionConfigId, Vec<(String, Option<String>)>) {
    if let Some(opts) = config_options {
        if let Some(opt) = opts
            .iter()
            .find(|o| matches!(o.category, Some(SessionConfigOptionCategory::Model)))
        {
            return (opt.id.clone(), extract_config_option_entries(opt));
        }
        if let Some(opt) = opts
            .iter()
            .find(|o| o.id.0.as_ref().eq_ignore_ascii_case("model"))
        {
            return (opt.id.clone(), extract_config_option_entries(opt));
        }
    }
    (SessionConfigId::new("model"), Vec::new())
}

fn match_advertised_model(
    requested: &str,
    entries: &[(String, Option<String>)],
) -> Option<String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() || entries.is_empty() {
        return None;
    }
    // 1. Exact case-insensitive match on option `value`.
    if let Some((val, _)) = entries
        .iter()
        .find(|(v, _)| v.trim().eq_ignore_ascii_case(trimmed))
    {
        return Some(val.clone());
    }
    // 2. Exact case-insensitive match on display `name` (e.g. `GLM-5.3-Flash`).
    if let Some((val, _)) = entries.iter().find(|(_, name)| {
        name.as_deref()
            .is_some_and(|n| n.trim().eq_ignore_ascii_case(trimmed))
    }) {
        return Some(val.clone());
    }
    // 3. Provider-qualified suffix match after `\` or `/` (e.g. `account:...\GLM-5.3-Flash`).
    if !trimmed.contains(['\\', '/'])
        && let Some((val, _)) = entries.iter().find(|(v, _)| {
            v.rsplit_once(['\\', '/'])
                .is_some_and(|(_, tail)| tail.trim().eq_ignore_ascii_case(trimmed))
        })
    {
        return Some(val.clone());
    }
    None
}

fn find_thought_level_config(
    config_options: Option<&[SessionConfigOption]>,
) -> Option<(SessionConfigId, Vec<String>)> {
    let opts = config_options?;
    if let Some(opt) = opts
        .iter()
        .find(|o| matches!(o.category, Some(SessionConfigOptionCategory::ThoughtLevel)))
    {
        return Some((opt.id.clone(), extract_config_option_values(opt)));
    }
    opts.iter()
        .find(|o| {
            let id = o.id.0.as_ref().to_ascii_lowercase();
            id == "thought_level"
                || id.contains("effort")
                || id.contains("reasoning")
                || id.contains("thinking")
        })
        .map(|opt| (opt.id.clone(), extract_config_option_values(opt)))
}

pub(super) fn resolve_thought_level_value(
    requested: &str,
    advertised_values: &[String],
) -> Option<String> {
    let norm = requested.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }
    if advertised_values.is_empty() {
        return Some(norm);
    }
    if let Some(exact) = advertised_values
        .iter()
        .find(|v| v.trim().eq_ignore_ascii_case(&norm))
    {
        return Some(exact.clone());
    }
    let candidates: &[&str] = match norm.as_str() {
        "max" | "xhigh" | "extra_high" | "extra-high" | "highest" => {
            &["xhigh", "max", "extra_high", "extra-high", "highest"]
        }
        "high" => &["high"],
        "medium" | "med" => &["medium", "med"],
        "low" | "minimal" => &["low", "minimal"],
        "none" | "off" => &["none", "off", "minimal", "low"],
        _ => &[],
    };
    for cand in candidates {
        if let Some(found) = advertised_values
            .iter()
            .find(|v| v.trim().eq_ignore_ascii_case(cand))
        {
            return Some(found.clone());
        }
    }
    for cand in candidates {
        if let Some(found) = advertised_values.iter().find(|v| {
            let vl = v.trim().to_ascii_lowercase();
            if *cand == "high" && (vl.contains("xhigh") || vl.contains("extra")) {
                return false;
            }
            vl.contains(cand)
        }) {
            return Some(found.clone());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedAcpConfigUpdates {
    pub(super) model: Option<(SessionConfigId, String)>,
    pub(super) thought_level: Option<(SessionConfigId, String, String)>,
}

/// Resolves requested `(model, reasoning_effort)` against the agent's advertised ACP
/// `configOptions`, handling both direct option IDs (`gemini-4-neon` + `max` -> `xhigh`)
/// and combined model IDs (`gemini-4-neon-xhigh` -> `gemini-4-neon` + `xhigh`).
pub(super) fn resolve_session_config_updates(
    config_options: Option<&[SessionConfigOption]>,
    explicit_model: Option<&str>,
    explicit_effort: Option<&str>,
) -> ResolvedAcpConfigUpdates {
    let (model_id, model_entries) = find_model_config(config_options);
    let thought_cfg = find_thought_level_config(config_options);

    let mut inferred_effort: Option<String> = None;
    let resolved_model = explicit_model.map(|raw| {
        let trimmed = raw.trim();
        if let Some(canonical) = match_advertised_model(trimmed, &model_entries) {
            return (model_id.clone(), canonical);
        }
        if !model_entries.is_empty()
            && let Some((base, suffix)) = trimmed.rsplit_once('-')
            && let Some(canonical_base) = match_advertised_model(base, &model_entries)
            && let Some((_, ref thought_vals)) = thought_cfg
            && resolve_thought_level_value(suffix, thought_vals).is_some()
        {
            inferred_effort = Some(suffix.to_owned());
            return (model_id.clone(), canonical_base);
        }
        (model_id.clone(), trimmed.to_owned())
    });

    let requested_effort = explicit_effort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(inferred_effort);
    let resolved_thought = requested_effort.and_then(|req_eff| {
        let (cfg_id, thought_vals) = thought_cfg.as_ref()?;
        let val = resolve_thought_level_value(&req_eff, thought_vals)?;
        Some((cfg_id.clone(), req_eff, val))
    });

    ResolvedAcpConfigUpdates {
        model: resolved_model,
        thought_level: resolved_thought,
    }
}

/// Applies `session/set_config_option` for one boolean ACP config option (e.g. CodeBuddy
/// `multitask`), returning `true` when the agent accepted the value.
pub(super) async fn apply_session_config_bool_best_effort(
    cx: &ConnectionTo<Agent>,
    acp_session_id: &AcpSessionId,
    config_id: SessionConfigId,
    value: bool,
) -> bool {
    let config_label = config_id.0.to_string();
    let req = SetSessionConfigOptionRequest::new(
        acp_session_id.clone(),
        config_id,
        SessionConfigOptionValue::Boolean { value },
    );
    match cx.send_request(req).block_task().await {
        Ok(_) => true,
        Err(err) => {
            tracing::debug!(
                config_id = %config_label,
                value,
                error = %err,
                "ACP agent ignored or rejected boolean session/set_config_option"
            );
            false
        }
    }
}

/// Applies `session/set_config_option` for one ACP config option, returning `true`
/// when the agent accepted the value. Failures stay non-fatal so agents without
/// dynamic config negotiation simply keep their defaults.
pub(super) async fn apply_session_config_option_best_effort(
    cx: &ConnectionTo<Agent>,
    acp_session_id: &AcpSessionId,
    config_id: SessionConfigId,
    value: &str,
) -> bool {
    let config_label = config_id.0.to_string();
    let req = SetSessionConfigOptionRequest::new(
        acp_session_id.clone(),
        config_id,
        SessionConfigOptionValue::ValueId {
            value: SessionConfigValueId::new(value.to_owned()),
        },
    );
    match cx.send_request(req).block_task().await {
        Ok(_) => true,
        Err(err) => {
            tracing::debug!(
                config_id = %config_label,
                value = %value,
                error = %err,
                "ACP agent ignored or rejected session/set_config_option"
            );
            false
        }
    }
}

/// Builds a sanitized capability snapshot from the `initialize` response and
/// the `session/new` config options. Only agent-declared metadata (protocol
/// version, agent info, capability flags, auth method ids/names/types, config
/// option ids) is recorded — never credentials or launch secrets — so it can
/// be persisted into the session event log as interop evidence.
pub(crate) fn capability_snapshot(
    init_resp: &InitializeResponse,
    config_options: Option<&[SessionConfigOption]>,
) -> serde_json::Value {
    let raw = serde_json::to_value(init_resp).unwrap_or_else(|_| json!({}));
    let auth_methods: Vec<serde_json::Value> = raw
        .get("authMethods")
        .and_then(serde_json::Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .map(|m| {
                    json!({
                        "id": m.get("id").cloned().unwrap_or(serde_json::Value::Null),
                        "name": m.get("name").cloned().unwrap_or(serde_json::Value::Null),
                        "type": m.get("type").cloned().unwrap_or(serde_json::Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let config_option_ids: Vec<String> = config_options
        .map(|opts| opts.iter().map(|o| o.id.0.to_string()).collect())
        .unwrap_or_default();
    let config_option_details: Vec<serde_json::Value> = config_options
        .map(|opts| opts.iter().map(sanitize_config_option).collect())
        .unwrap_or_default();
    json!({
        "protocolVersion": raw.get("protocolVersion").cloned().unwrap_or(serde_json::Value::Null),
        "agentInfo": raw.get("agentInfo").cloned().unwrap_or(serde_json::Value::Null),
        "agentCapabilities": raw.get("agentCapabilities").cloned().unwrap_or(serde_json::Value::Null),
        "authMethods": auth_methods,
        "sessionConfigOptions": config_option_ids,
        "sessionConfigOptionDetails": config_option_details,
    })
}

/// Sanitizes one ACP `SessionConfigOption` (supporting both flat and grouped select options)
/// so UIs can render live model / thought-level / mode selectors without ever leaking secrets.
fn sanitize_config_option(opt: &SessionConfigOption) -> serde_json::Value {
    let raw = serde_json::to_value(opt).unwrap_or_else(|_| json!({}));
    let mut flat_choices: Vec<serde_json::Value> = Vec::new();
    if let Some(options) = raw.get("options").and_then(serde_json::Value::as_array) {
        for item in options {
            if let Some(group_items) = item.get("options").and_then(serde_json::Value::as_array) {
                let group_name = item
                    .get("name")
                    .or_else(|| item.get("group"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                for choice in group_items {
                    if let Some(val) = choice.get("value").and_then(serde_json::Value::as_str) {
                        flat_choices.push(json!({
                            "value": val,
                            "name": choice.get("name").and_then(serde_json::Value::as_str).unwrap_or(val),
                            "description": choice.get("description").and_then(serde_json::Value::as_str),
                            "group": group_name,
                        }));
                    }
                }
            } else if let Some(val) = item.get("value").and_then(serde_json::Value::as_str) {
                flat_choices.push(json!({
                    "value": val,
                    "name": item.get("name").and_then(serde_json::Value::as_str).unwrap_or(val),
                    "description": item.get("description").and_then(serde_json::Value::as_str),
                    "group": serde_json::Value::Null,
                }));
            }
        }
    }
    json!({
        "id": raw.get("id").cloned().unwrap_or(serde_json::Value::Null),
        "name": raw.get("name").cloned().unwrap_or(serde_json::Value::Null),
        "type": raw.get("type").cloned().unwrap_or(serde_json::Value::Null),
        "category": raw.get("category").cloned().unwrap_or(serde_json::Value::Null),
        "currentValue": raw.get("currentValue").cloned().unwrap_or(serde_json::Value::Null),
        "options": flat_choices,
    })
}

/// Emits a capability-negotiation record on the dedicated `capability` stream
/// so real-adapter interop facts land in `events.jsonl`.
pub(super) fn emit_capability_event(
    stream_tx: &mpsc::UnboundedSender<StreamItem>,
    executor_id: &str,
    snapshot: serde_json::Value,
) {
    let _ = stream_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
        executor_id: executor_id.to_owned(),
        stream: "capability".to_owned(),
        content: snapshot.to_string(),
        is_final: false,
    }));
}

#[allow(clippy::too_many_lines)]
pub(super) fn dispatch_session_notification(
    notif: SessionNotification,
    notif_tx: &mpsc::UnboundedSender<StreamItem>,
    notif_exec_id: &str,
    notif_active_tools: &ActiveToolMap,
) {
    match notif.update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                if let Some(member_meta) = chunk
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("codebuddy.ai/memberEvent"))
                {
                    let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                        executor_id: notif_exec_id.to_owned(),
                        stream: "team_member_event".to_owned(),
                        content: json!({
                            "kind": "message",
                            "member": member_meta,
                            "text": text,
                        })
                        .to_string(),
                        is_final: false,
                    }));
                } else {
                    let _ = notif_tx.send(StreamItem::TextChunk(text.clone()));
                    let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                        executor_id: notif_exec_id.to_owned(),
                        stream: "stdout".to_owned(),
                        content: text,
                        is_final: false,
                    }));
                }
            }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                if let Some(member_meta) = chunk
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("codebuddy.ai/memberEvent"))
                {
                    let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                        executor_id: notif_exec_id.to_owned(),
                        stream: "team_member_event".to_owned(),
                        content: json!({
                            "kind": "thought",
                            "member": member_meta,
                            "text": text,
                        })
                        .to_string(),
                        is_final: false,
                    }));
                } else {
                    let _ = notif_tx.send(StreamItem::ThoughtChunk(text.clone()));
                    let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                        executor_id: notif_exec_id.to_owned(),
                        stream: "thought".to_owned(),
                        content: text,
                        is_final: false,
                    }));
                }
            }
        }
        SessionUpdate::UserMessageChunk(chunk) => {
            let text = extract_content_text(&chunk.content);
            if !text.is_empty() {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "user_echo".to_owned(),
                    content: text,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::ToolCall(tc) => {
            let call_id_str = tc.tool_call_id.to_string();
            let tool_name = unwrap_acp_tool_name(
                tc.name.as_deref(),
                tc.meta.as_ref(),
                Some(tc.title.as_str()),
                tc.raw_input.as_ref(),
                None,
            )
            .unwrap_or_else(|| "acp_tool".to_owned());
            let args = build_acp_tool_arguments(
                tc.raw_input.as_ref(),
                sanitize_acp_title(Some(tc.title.as_str())),
                Some(tc.kind),
                (!tc.locations.is_empty()).then_some(tc.locations.as_slice()),
            );
            if let Ok(mut active) = notif_active_tools.lock() {
                let mut state = ActiveToolState::new(tool_name.clone());
                state.last_emitted_call = Some((tool_name.clone(), args.clone()));
                active.insert(call_id_str.clone(), state);
            }
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolCall {
                call_id: ToolCallId::from_string(call_id_str),
                tool_name,
                arguments: args,
            }));
        }
        SessionUpdate::ToolCallUpdate(tcu) => {
            let call_id_str = tcu.tool_call_id.to_string();
            let status = tcu.fields.status;
            let is_terminal = matches!(
                status,
                Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
            );
            let args_complete = tcu
                .meta
                .as_ref()
                .and_then(|m| m.get("codebuddy.ai/toolArgumentsComplete"))
                .and_then(serde_json::Value::as_bool);
            if let Some(meta_out) = extract_acp_meta_tool_output(tcu.meta.as_ref())
                && let Ok(mut active) = notif_active_tools.lock()
            {
                let entry = active.entry(call_id_str.clone()).or_insert_with(|| {
                    let fallback_name = unwrap_acp_tool_name(
                        tcu.fields.name.as_deref(),
                        tcu.meta.as_ref(),
                        tcu.fields.title.as_deref(),
                        tcu.fields.raw_input.as_ref(),
                        None,
                    )
                    .unwrap_or_else(|| "acp_tool".to_owned());
                    ActiveToolState::new(fallback_name)
                });
                entry.append_output(&meta_out);
            }
            let has_call_meta = tcu.fields.raw_input.is_some()
                || sanitize_acp_title(tcu.fields.title.as_deref()).is_some()
                || tcu.fields.kind.is_some()
                || tcu.fields.locations.as_ref().is_some_and(|l| !l.is_empty());
            if has_call_meta {
                let (tracked_name, already_emitted_same, already_emitted_any) = notif_active_tools
                    .lock()
                    .ok()
                    .and_then(|active| {
                        active.get(&call_id_str).map(|s| {
                            (
                                Some(s.name.clone()),
                                s.last_emitted_call.clone(),
                                s.last_emitted_call.is_some(),
                            )
                        })
                    })
                    .unwrap_or((None, None, false));
                let tool_name = unwrap_acp_tool_name(
                    tcu.fields.name.as_deref(),
                    tcu.meta.as_ref(),
                    tcu.fields.title.as_deref(),
                    tcu.fields.raw_input.as_ref(),
                    tracked_name.as_deref(),
                )
                .filter(|n| !n.eq_ignore_ascii_case("DeferExecuteTool"))
                .or(tracked_name)
                .or_else(|| {
                    tcu.fields
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty() && !is_placeholder_acp_title(n))
                })
                .or_else(|| {
                    sanitize_acp_title(tcu.fields.title.as_deref()).map(str::to_owned)
                })
                .unwrap_or_else(|| "acp_tool".to_owned());
                let args = build_acp_tool_arguments(
                    tcu.fields.raw_input.as_ref(),
                    sanitize_acp_title(tcu.fields.title.as_deref()),
                    tcu.fields.kind,
                    tcu.fields.locations.as_deref(),
                );
                let is_partial_arg_stream = !is_terminal
                    && (args_complete == Some(false)
                        || (already_emitted_any
                            && status.is_none()
                            && tcu.fields.kind.is_none()
                            && tcu.fields.title.is_none()
                            && tcu.fields.locations.is_none()
                            && tcu.fields.raw_output.is_none()));
                let unchanged = already_emitted_same
                    .as_ref()
                    .is_some_and(|(prev_name, prev_args)| {
                        prev_name == &tool_name && prev_args == &args
                    });
                let terminal_fills_missing_args = is_terminal
                    && !unchanged
                    && !acp_args_only_metadata(&args)
                    && already_emitted_same
                        .as_ref()
                        .is_none_or(|(_, prev_args)| acp_args_only_metadata(prev_args));
                let should_emit = if is_partial_arg_stream && already_emitted_any {
                    false
                } else {
                    !already_emitted_any || (!is_terminal && !unchanged) || terminal_fills_missing_args
                };
                if should_emit {
                    if let Ok(mut active) = notif_active_tools.lock() {
                        let entry = active
                            .entry(call_id_str.clone())
                            .or_insert_with(|| ActiveToolState::new(tool_name.clone()));
                        entry.name = tool_name.clone();
                        entry.last_emitted_call = Some((tool_name.clone(), args.clone()));
                    }
                    let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolCall {
                        call_id: ToolCallId::from_string(call_id_str.clone()),
                        tool_name,
                        arguments: args,
                    }));
                } else if !is_generic_acp_tool_name(&tool_name)
                    && let Ok(mut active) = notif_active_tools.lock()
                    && let Some(entry) = active.get_mut(&call_id_str)
                    && is_generic_acp_tool_name(&entry.name)
                {
                    entry.name = tool_name;
                }
            }
            let is_explicitly_non_terminal = matches!(
                status,
                Some(ToolCallStatus::Pending | ToolCallStatus::InProgress)
            );
            let has_nonempty_untyped_output = !is_explicitly_non_terminal
                && status.is_none()
                && tcu
                    .fields
                    .raw_output
                    .as_ref()
                    .is_some_and(|v| !format_raw_output_value(v).trim().is_empty());
            if is_terminal || has_nonempty_untyped_output {
                let tracked = notif_active_tools
                    .lock()
                    .ok()
                    .and_then(|mut active| active.remove(&call_id_str));
                let (tracked_name, duration_ms, buffered_output) = match tracked {
                    Some(st) => (
                        Some(st.name),
                        st.started.elapsed().as_millis() as u64,
                        st.streamed_output,
                    ),
                    None => (None, 0, String::new()),
                };
                let tool_name = unwrap_acp_tool_name(
                    tcu.fields.name.as_deref(),
                    tcu.meta.as_ref(),
                    tcu.fields.title.as_deref(),
                    tcu.fields.raw_input.as_ref(),
                    tracked_name.as_deref(),
                )
                .filter(|n| !n.eq_ignore_ascii_case("DeferExecuteTool"))
                .or(tracked_name)
                .or_else(|| {
                    tcu.fields
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty() && !is_placeholder_acp_title(n))
                })
                .or_else(|| {
                    sanitize_acp_title(tcu.fields.title.as_deref()).map(str::to_owned)
                })
                .unwrap_or_else(|| "acp_tool".to_owned());
                let content = extract_acp_tool_result_text_with_buffered(
                    tcu.fields.raw_output.as_ref(),
                    tcu.fields.content.as_deref(),
                    &buffered_output,
                );
                let output = if matches!(status, Some(ToolCallStatus::Failed)) {
                    ToolOutput::err(content)
                } else {
                    ToolOutput::ok(content)
                };
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ToolResult {
                    call_id: ToolCallId::from_string(call_id_str),
                    tool_name,
                    output,
                    duration_ms,
                }));
            } else if !has_call_meta {
                let summary =
                    serde_json::to_string(&tcu).unwrap_or_else(|_| "tool_call_update".to_owned());
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "tool_call_update".to_owned(),
                    content: summary,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::Plan(plan) => {
            let summary = serde_json::to_string(&plan).unwrap_or_else(|_| "plan".to_owned());
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "plan".to_owned(),
                content: summary,
                is_final: false,
            }));
        }
        SessionUpdate::PlanUpdate(plan_upd) => {
            let summary =
                serde_json::to_string(&plan_upd).unwrap_or_else(|_| "plan_update".to_owned());
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "plan_update".to_owned(),
                content: summary,
                is_final: false,
            }));
        }
        SessionUpdate::AvailableCommandsUpdate(cmd_upd) => {
            if let Ok(raw) = serde_json::to_string(&cmd_upd) {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "available_commands".to_owned(),
                    content: raw,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::ConfigOptionUpdate(cfg_upd) => {
            let details: Vec<serde_json::Value> = cfg_upd
                .config_options
                .iter()
                .map(sanitize_config_option)
                .collect();
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "capability".to_owned(),
                content: json!({
                    "type": "config_option_update",
                    "sessionConfigOptionDetails": details,
                })
                .to_string(),
                is_final: false,
            }));
        }
        SessionUpdate::SessionInfoUpdate(info_upd) => {
            if let Some(team_upd) = info_upd
                .meta
                .as_ref()
                .and_then(|m| m.get("codebuddy.ai/teamUpdate"))
            {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "team_update".to_owned(),
                    content: team_upd.to_string(),
                    is_final: false,
                }));
            } else if let Some(unsolicited) = info_upd
                .meta
                .as_ref()
                .and_then(|m| m.get("codebuddy.ai/unsolicitedTurn"))
            {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "unsolicited_turn".to_owned(),
                    content: unsolicited.to_string(),
                    is_final: false,
                }));
            } else if let Ok(raw) = serde_json::to_string(&info_upd) {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "session_info".to_owned(),
                    content: raw,
                    is_final: false,
                }));
            }
        }
        SessionUpdate::UsageUpdate(usage) => {
            let usage_by_category = usage
                .meta
                .as_ref()
                .and_then(|m| m.get("codebuddy.ai/usageByCategory"))
                .cloned();
            let has_nested_provider_usage = usage
                .meta
                .as_ref()
                .and_then(|m| m.get("usage"))
                .is_some_and(serde_json::Value::is_object);
            let is_category_estimate = !has_nested_provider_usage && usage_by_category.is_some();
            let parsed_meta = parse_acp_meta_usage(usage.meta.as_ref());
            let (stream_usage, cumulative, is_provider_usage) = if has_nested_provider_usage {
                let mut u = parsed_meta.unwrap_or_default();
                if u.total_tokens() == 0 && usage.used > 0 {
                    u.input_tokens = usage.used;
                }
                (u, false, true)
            } else if is_category_estimate {
                (TokenUsage::default(), false, false)
            } else {
                let u = parsed_meta
                    .map(|mut u| {
                        if u.total_tokens() == 0 && usage.used > 0 {
                            u.input_tokens = usage.used;
                        }
                        u
                    })
                    .unwrap_or(TokenUsage {
                        input_tokens: usage.used,
                        ..TokenUsage::default()
                    });
                (u, true, parsed_meta.is_some())
            };
            let context_used = if is_provider_usage && stream_usage.input_tokens > 0 {
                stream_usage.input_tokens
            } else {
                usage.used
            };
            let _ = notif_tx.send(StreamItem::Usage {
                usage: stream_usage,
                cumulative,
                context_used,
                context_size: usage.size,
                is_provider_usage,
            });
            let mut payload = json!({
                "used": usage.used,
                "size": usage.size,
                "context_used": context_used,
                "is_provider_usage": is_provider_usage,
                "cumulative": cumulative,
                "input_tokens": if is_provider_usage { stream_usage.input_tokens } else { 0 },
                "output_tokens": if is_provider_usage { stream_usage.output_tokens } else { 0 },
                "cached_tokens": if is_provider_usage { stream_usage.cached_tokens } else { 0 },
                "reasoning_tokens": if is_provider_usage { stream_usage.reasoning_tokens } else { 0 },
            });
            if let Some(cat) = usage_by_category
                && let Some(obj) = payload.as_object_mut()
            {
                obj.insert("usage_by_category".to_owned(), cat);
            }
            let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                executor_id: notif_exec_id.to_owned(),
                stream: "usage".to_owned(),
                content: payload.to_string(),
                is_final: false,
            }));
        }
        other => {
            if let Ok(raw) = serde_json::to_string(&other) {
                let _ = notif_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: notif_exec_id.to_owned(),
                    stream: "update".to_owned(),
                    content: raw,
                    is_final: false,
                }));
            }
        }
    }
}

async fn await_cancelled_prompt_usage<F>(
    prompt_fut: F,
    grace: Duration,
    inner_slot: &Arc<Mutex<RunResultSlot>>,
) where
    F: std::future::Future<
        Output = Result<
            agent_client_protocol::v1::schema::PromptResponse,
            agent_client_protocol::Error,
        >,
    >,
{
    if let Ok(Ok(prompt_resp)) = tokio::time::timeout(grace, prompt_fut).await
        && let Some(prompt_usage) = parse_prompt_response_usage(&prompt_resp)
        && let Ok(mut guard) = inner_slot.lock()
    {
        guard.prompt_usage = Some(prompt_usage);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_prompt_turn(
    cx: &ConnectionTo<Agent>,
    acp_session_id: &AcpSessionId,
    prompt_text: String,
    inner_token: &CancellationToken,
    mut budget_rx: watch::Receiver<Option<String>>,
    mut supervisor_rx: watch::Receiver<Option<AcpSupervisorAction>>,
    inner_slot: &Arc<Mutex<RunResultSlot>>,
    wall_deadline: Option<tokio::time::Instant>,
    grace_ms: u64,
    wall_grace_ms: u64,
) {
    let prompt_req = PromptRequest::new(
        acp_session_id.clone(),
        vec![ContentBlock::Text(TextContent::new(prompt_text))],
    );
    let mut prompt_fut = std::pin::pin!(cx.send_request(prompt_req).block_task());
    tokio::select! {
        biased;
        _ = inner_token.cancelled() => {
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
            await_cancelled_prompt_usage(&mut prompt_fut, Duration::from_millis(grace_ms), inner_slot).await;
            if let Ok(mut guard) = inner_slot.lock() {
                guard.cancelled = true;
            }
        }
        _ = async {
            match wall_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        } => {
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
            await_cancelled_prompt_usage(&mut prompt_fut, Duration::from_millis(wall_grace_ms), inner_slot).await;
            if let Ok(mut guard) = inner_slot.lock() {
                guard.wall_timed_out = true;
            }
        }
        _ = async {
            loop {
                if budget_rx.borrow().is_some() {
                    break;
                }
                if budget_rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            let reason = budget_rx.borrow().clone();
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
            await_cancelled_prompt_usage(&mut prompt_fut, Duration::from_millis(grace_ms), inner_slot).await;
            if let Ok(mut guard) = inner_slot.lock() {
                guard.token_budget_reason = reason;
            }
        }
        _ = async {
            loop {
                if supervisor_rx.borrow().is_some() {
                    break;
                }
                if supervisor_rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            let action = supervisor_rx.borrow().clone();
            let _ = cx.send_notification_to(Agent, CancelNotification::new(acp_session_id.clone()));
            // Give the ACP agent enough time to emit its `PromptResponse(Cancelled)` and finish
            // tearing down its aborted stream before a follow-up steering prompt is sent on the
            // same session (CodeBuddy 2.192.0 needs ~200-500ms after cancel to clear abort state).
            let cancel_wait = Duration::from_millis(grace_ms.max(2_500));
            await_cancelled_prompt_usage(&mut prompt_fut, cancel_wait, inner_slot).await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            if let Ok(mut guard) = inner_slot.lock() {
                guard.supervisor_action = action;
            }
        }
        res = &mut prompt_fut => {
            match res {
                Ok(prompt_resp) => {
                    let prompt_usage = parse_prompt_response_usage(&prompt_resp);
                    if let Ok(mut guard) = inner_slot.lock() {
                        guard.stop_reason = Some(prompt_resp.stop_reason);
                        guard.prompt_usage = prompt_usage;
                    }
                }
                Err(err) => {
                    if let Ok(mut guard) = inner_slot.lock() {
                        let stderr_tail = guard.stderr_tail.clone();
                        guard.error = Some(format_acp_error_with_stderr(
                            "ACP prompt failed",
                            &err,
                            &stderr_tail,
                        ));
                    }
                }
            }
        }
    }
}

impl AcpAgentAdapter {
    /// Phase 2+3: build the ACP client connection future (notification/request
    /// handlers and the initialize/new-session/prompt exchange). Returned future is
    /// raced against cancellation/wall/budget deadlines by the caller.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) fn exec_phase_connect(
        &self,
        task: &AgentTask,
        abs_cwd: PathBuf,
        mcp_servers: Vec<McpServer>,
        merged_env: BTreeMap<String, String>,
        stream_tx: mpsc::UnboundedSender<StreamItem>,
        executor_id: String,
        task_token: &CancellationToken,
        budget_rx: watch::Receiver<Option<String>>,
        supervisor_rx: watch::Receiver<Option<AcpSupervisorAction>>,
        result_slot: Arc<Mutex<RunResultSlot>>,
        wall_deadline: Option<tokio::time::Instant>,
    ) -> impl Future<Output = Result<(), agent_client_protocol::Error>> {
        let stderr_tx = stream_tx.clone();
        let stderr_exec_id = executor_id.clone();
        let stderr_slot = Arc::clone(&result_slot);
        let explicit_context_window = merged_env
            .get("QIOQIO_ACP_CONTEXT_WINDOW")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_CONTEXT_WINDOW").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let explicit_multitask = merged_env
            .get("QIOQIO_ACP_MULTITASK")
            .cloned()
            .or_else(|| std::env::var("QIOQIO_ACP_MULTITASK").ok())
            .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" => Some(false),
                _ => None,
            });
        let agent = AcpAgent::new(self.build_agent_spawn_config(&abs_cwd, merged_env))
        .with_debug(move |line, dir| {
            if matches!(dir, LineDirection::Stderr) {
                if let Ok(mut guard) = stderr_slot.lock() {
                    guard.push_stderr_line(line);
                }
                let _ = stderr_tx.send(StreamItem::Event(EventPayload::ExternalAgentOutput {
                    executor_id: stderr_exec_id.clone(),
                    stream: "stderr".to_owned(),
                    content: line.to_owned(),
                    is_final: false,
                }));
            }
        });

        let notif_tx = stream_tx.clone();
        let notif_exec_id = executor_id.clone();
        let active_tools: ActiveToolMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let notif_active_tools = Arc::clone(&active_tools);

        let perm_policy = self.config.permission_policy.clone();
        let perm_tx = stream_tx.clone();

        let full_prompt = if task.static_system_prefix.is_empty() {
            task.prompt.clone()
        } else {
            format!("{}\n\n{}", task.static_system_prefix, task.prompt)
        };
        let explicit_model = extract_explicit_model(task);
        let explicit_effort = extract_explicit_effort(task);

        let inner_slot = Arc::clone(&result_slot);
        let inner_token = task_token.clone();
        let inner_budget_rx = budget_rx.clone();
        let grace_ms = self.config.cancel_grace_ms;
        let (wall_inner_grace, _) = wall_cancel_grace_windows(task.budget.max_wall_secs, grace_ms);
        let wall_grace_ms = u64::try_from(wall_inner_grace.as_millis()).unwrap_or(grace_ms);

        Client
            .v1()
            .name("qioqio-harness")
            .on_receive_notification(
                async move |notif: SessionNotification, _cx: ConnectionTo<Agent>| {
                    dispatch_session_notification(notif, &notif_tx, &notif_exec_id, &notif_active_tools);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: RequestPermissionRequest, responder, cx: ConnectionTo<Agent>| {
                    let view = to_permission_view(&req);
                    match &perm_policy {
                        AcpPermissionPolicy::AsyncCustom(cb) => {
                            let cb = Arc::clone(cb);
                            let perm_tx = perm_tx.clone();
                            let title = view.title.clone();
                            let handle = tokio::spawn(async move { cb(view).await });
                            struct AbortHandleOnDrop(Option<tokio::task::AbortHandle>);
                            impl Drop for AbortHandleOnDrop {
                                fn drop(&mut self) {
                                    if let Some(abort_handle) = self.0.take() {
                                        abort_handle.abort();
                                    }
                                }
                            }
                            cx.spawn(async move {
                                let mut abort_guard = AbortHandleOnDrop(Some(handle.abort_handle()));
                                let join_res = handle.await;
                                abort_guard.0 = None;
                                let decision = match join_res {
                                    Ok(decision) => decision,
                                    Err(join_err) => {
                                        tracing::warn!(
                                            error = %join_err,
                                            title = %title,
                                            "ACP AsyncCustom permission callback panicked/aborted; failing closed"
                                        );
                                        AcpPermissionDecision::Deny {
                                            reason: format!(
                                                "fail-closed: async permission callback failed ({join_err})"
                                            ),
                                        }
                                    }
                                };
                                let (outcome, decision_str, reason) =
                                    resolve_permission_outcome(&req, &decision);
                                let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                    stage: HookStage::WrapToolCall,
                                    plugin_id: "acp_permission".to_owned(),
                                    decision: decision_str.to_owned(),
                                    reason: reason.or(Some(title)),
                                }));
                                responder.respond(RequestPermissionResponse::new(outcome))
                            })?;
                            Ok(())
                        }
                        sync_policy => {
                            let decision = evaluate_sync_policy(sync_policy, &view);
                            let (outcome, decision_str, reason) =
                                resolve_permission_outcome(&req, &decision);
                            let _ = perm_tx.send(StreamItem::Event(EventPayload::HookDecision {
                                stage: HookStage::WrapToolCall,
                                plugin_id: "acp_permission".to_owned(),
                                decision: decision_str.to_owned(),
                                reason: reason.or(Some(view.title)),
                            }));
                            responder.respond(RequestPermissionResponse::new(outcome))
                        }
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
                let cap_tx = stream_tx.clone();
                let cap_exec_id = executor_id.clone();
                let init_fut = cx
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task();
                let init_resp = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = init_fut => res?,
                };

                let new_sess_fut = cx
                    .send_request(NewSessionRequest::new(abs_cwd).mcp_servers(mcp_servers))
                    .block_task();
                let new_sess = tokio::select! {
                    biased;
                    _ = inner_token.cancelled() => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.cancelled = true;
                        }
                        return Ok(());
                    }
                    _ = async {
                        match wall_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if let Ok(mut guard) = inner_slot.lock() {
                            guard.wall_timed_out = true;
                        }
                        return Ok(());
                    }
                    res = new_sess_fut => res?,
                };

                let acp_session_id = new_sess.session_id.clone();
                emit_capability_event(
                    &cap_tx,
                    &cap_exec_id,
                    capability_snapshot(&init_resp, new_sess.config_options.as_deref()),
                );
                let resolved_cfg = resolve_session_config_updates(
                    new_sess.config_options.as_deref(),
                    explicit_model.as_deref(),
                    explicit_effort.as_deref(),
                );
                if let Some((config_id, model)) = resolved_cfg.model {
                    let applied = apply_session_config_option_best_effort(
                        &cx,
                        &acp_session_id,
                        config_id,
                        &model,
                    )
                    .await;
                    emit_capability_event(
                        &cap_tx,
                        &cap_exec_id,
                        json!({ "type": "set_model", "model": model, "applied": applied }),
                    );
                }
                if let Some((config_id, requested_effort, value)) = resolved_cfg.thought_level {
                    let config_label = config_id.0.to_string();
                    let applied = apply_session_config_option_best_effort(
                        &cx,
                        &acp_session_id,
                        config_id,
                        &value,
                    )
                    .await;
                    emit_capability_event(
                        &cap_tx,
                        &cap_exec_id,
                        json!({
                            "type": "set_thought_level",
                            "config_id": config_label,
                            "effort": requested_effort,
                            "value": value,
                            "applied": applied,
                        }),
                    );
                }
                if let Some(ref cw_val) = explicit_context_window {
                    let applied = apply_session_config_option_best_effort(
                        &cx,
                        &acp_session_id,
                        SessionConfigId::new("context_window"),
                        cw_val,
                    )
                    .await;
                    emit_capability_event(
                        &cap_tx,
                        &cap_exec_id,
                        json!({
                            "type": "set_context_window",
                            "config_id": "context_window",
                            "value": cw_val,
                            "applied": applied,
                        }),
                    );
                }
                if let Some(mt_val) = explicit_multitask {
                    let applied = apply_session_config_bool_best_effort(
                        &cx,
                        &acp_session_id,
                        SessionConfigId::new("multitask"),
                        mt_val,
                    )
                    .await;
                    emit_capability_event(
                        &cap_tx,
                        &cap_exec_id,
                        json!({
                            "type": "set_multitask",
                            "config_id": "multitask",
                            "value": mt_val,
                            "applied": applied,
                        }),
                    );
                }
                run_prompt_turn(
                    &cx,
                    &acp_session_id,
                    full_prompt,
                    &inner_token,
                    inner_budget_rx,
                    supervisor_rx,
                    &inner_slot,
                    wall_deadline,
                    grace_ms,
                    wall_grace_ms,
                )
                .await;

                Ok(())
            })
    }
}

fn build_acp_tool_arguments(
    raw_input: Option<&serde_json::Value>,
    title: Option<&str>,
    kind: Option<ToolKind>,
    locations: Option<&[ToolCallLocation]>,
) -> serde_json::Value {
    let mut map = match raw_input {
        Some(serde_json::Value::Object(obj)) => obj.clone(),
        Some(other) if !other.is_null() => {
            let mut m = serde_json::Map::new();
            m.insert("input".to_owned(), other.clone());
            m
        }
        _ => serde_json::Map::new(),
    };
    if let Some(t) = sanitize_acp_title(title) {
        map.entry("_acp_title".to_owned())
            .or_insert_with(|| serde_json::Value::String(t.to_owned()));
    }
    if let Some(k) = kind {
        map.insert(
            "_acp_kind".to_owned(),
            serde_json::Value::String(tool_kind_to_str(k)),
        );
    }
    if let Some(locs) = locations
        && !locs.is_empty()
    {
        let arr: Vec<serde_json::Value> = locs
            .iter()
            .map(|l| serde_json::Value::String(l.path.display().to_string()))
            .collect();
        map.insert("_acp_locations".to_owned(), serde_json::Value::Array(arr));
    }
    serde_json::Value::Object(map)
}

fn extract_acp_meta_tool_output(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    let map = meta?;
    // Codex ACP streams terminal chunks in `_meta.terminal_output_delta.data`
    if let Some(delta) = map
        .get("terminal_output_delta")
        .and_then(|v| v.get("data"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(delta.to_owned());
    }
    // Claude Code ACP emits structured `{ stdout, stderr }` under `_meta.claudeCode.toolResponse`
    if let Some(resp) = map
        .get("claudeCode")
        .and_then(|v| v.get("toolResponse"))
        .and_then(serde_json::Value::as_object)
    {
        let stdout = resp.get("stdout").and_then(serde_json::Value::as_str);
        let stderr = resp.get("stderr").and_then(serde_json::Value::as_str);
        let mut parts = Vec::new();
        if let Some(out) = stdout.filter(|s| !s.trim().is_empty()) {
            parts.push(out.to_owned());
        }
        if let Some(err) = stderr.filter(|s| !s.trim().is_empty()) {
            parts.push(err.to_owned());
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn is_exit_code_only_raw_output(val: &serde_json::Value) -> Option<i64> {
    let obj = val.as_object()?;
    let exit_code = obj.get("exit_code").and_then(serde_json::Value::as_i64)?;
    let has_text = obj.keys().any(|k| {
        matches!(
            k.as_str(),
            "stdout" | "stderr" | "output" | "text" | "content" | "result" | "message"
        )
    });
    (!has_text).then_some(exit_code)
}

fn extract_acp_tool_result_text_with_buffered(
    raw_output: Option<&serde_json::Value>,
    content: Option<&[ToolCallContent]>,
    buffered_meta_output: &str,
) -> String {
    let exit_only = raw_output.and_then(is_exit_code_only_raw_output);
    if exit_only.is_none() {
        let primary = extract_acp_tool_result_text(raw_output, content);
        if !primary.trim().is_empty() {
            return primary;
        }
    } else if let Some(items) = content {
        let from_content = extract_acp_tool_result_text(None, Some(items));
        if !from_content.trim().is_empty() {
            return from_content;
        }
    }
    if !buffered_meta_output.trim().is_empty() {
        if let Some(code) = exit_only
            && code != 0
        {
            return format!("{}\n(exit code {code})", buffered_meta_output.trim_end());
        }
        return buffered_meta_output.to_owned();
    }
    extract_acp_tool_result_text(raw_output, content)
}

fn extract_acp_tool_result_text(
    raw_output: Option<&serde_json::Value>,
    content: Option<&[ToolCallContent]>,
) -> String {
    if let Some(val) = raw_output {
        let extracted = format_raw_output_value(val);
        if !extracted.trim().is_empty() {
            return extracted;
        }
    }
    if let Some(items) = content {
        let mut parts = Vec::new();
        for item in items {
            match item {
                ToolCallContent::Content(c) => {
                    let txt = extract_content_text(&c.content);
                    if !txt.trim().is_empty() {
                        parts.push(txt);
                    }
                }
                ToolCallContent::Diff(diff) => {
                    let old_lines = diff
                        .old_text
                        .as_deref()
                        .map_or(0, |s| s.lines().count());
                    let new_lines = diff.new_text.lines().count();
                    parts.push(format!(
                        "{} (+{new_lines} -{old_lines})",
                        diff.path.display()
                    ));
                }
                ToolCallContent::Terminal(_) | ToolCallContent::Session(_) => {}
                _ => {}
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    String::new()
}

fn format_raw_output_value(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => {
            let stdout = map.get("stdout").and_then(serde_json::Value::as_str);
            let stderr = map.get("stderr").and_then(serde_json::Value::as_str);
            if stdout.is_some() || stderr.is_some() {
                let mut joined = Vec::new();
                if let Some(out) = stdout.filter(|s| !s.trim().is_empty()) {
                    joined.push(out.to_owned());
                }
                if let Some(err) = stderr.filter(|s| !s.trim().is_empty()) {
                    joined.push(err.to_owned());
                }
                return joined.join("\n");
            }
            for key in ["output", "text", "content", "result", "message"] {
                if let Some(s) = map
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return s.to_owned();
                }
            }
            serde_json::to_string_pretty(val).unwrap_or_default()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod auth_error_tests {
    use agent_client_protocol::ErrorCode;
    use serde_json::json;

    use super::{
        build_acp_tool_arguments, extract_acp_meta_tool_output, extract_acp_tool_result_text,
        extract_acp_tool_result_text_with_buffered, format_acp_error, format_acp_error_with_stderr,
    };

    fn pi_style_auth_required() -> agent_client_protocol::Error {
        let mut err = agent_client_protocol::Error::auth_required();
        err.message = "Configure an API key or log in with an OAuth provider.".to_owned();
        err.data = Some(json!({
            "authMethods": [{
                "id": "pi_terminal_login",
                "name": "Launch pi in the terminal",
                "description": "Start pi in an interactive terminal to configure API keys or login",
                "type": "terminal",
                "args": ["--terminal-login"],
                "env": {},
                "_meta": {
                    "terminal-auth": {
                        "command": "/usr/bin/node",
                        "args": ["/path/to/pi-acp/dist/index.js", "--terminal-login"]
                    }
                }
            }]
        }));
        err
    }

    #[test]
    fn auth_required_translates_to_actionable_login_notice() {
        let err = pi_style_auth_required();
        let out = format_acp_error("ACP connection failed", &err);
        assert!(out.contains("requires login"), "out={out}");
        assert!(out.contains("Configure an API key"), "out={out}");
        assert!(!out.contains(".."), "out={out}");
        // The concrete terminal command is surfaced…
        assert!(
            out.contains("/usr/bin/node /path/to/pi-acp/dist/index.js --terminal-login"),
            "out={out}"
        );
        // …and the raw authMethods JSON blob is NOT dumped.
        assert!(!out.contains("authMethods"), "out={out}");
        assert!(!out.contains("Launch pi in the terminal"), "out={out}");
        assert!(!out.contains("\"type\""), "out={out}");
    }

    #[test]
    fn auth_required_without_terminal_meta_still_actionable() {
        let mut err = agent_client_protocol::Error::auth_required();
        err.message = "auth needed".to_owned();
        err.data = Some(json!({ "authMethods": [{ "type": "oauth", "id": "x" }] }));
        let out = format_acp_error("ACP prompt failed", &err);
        assert!(out.contains("requires login"), "out={out}");
        assert!(out.contains("login/API-key setup"), "out={out}");
    }

    #[test]
    fn non_auth_errors_keep_their_raw_format() {
        let mut err = agent_client_protocol::Error::internal_error();
        err.message = "boom".to_owned();
        assert_eq!(
            format_acp_error("ACP connection failed", &err),
            "ACP connection failed: boom"
        );
        assert_eq!(ErrorCode::AUTH_REQUIRED.value(), -32000);
    }

    #[test]
    fn format_acp_error_with_stderr_appends_diagnostic_excerpt_for_opaque_errors() {
        let mut err = agent_client_protocol::Error::internal_error();
        err.message = "Internal error: {\"details\":\"backend generation changed during create\"}"
            .to_owned();

        // Empty stderr preserves exact base message
        assert_eq!(
            format_acp_error_with_stderr("ACP prompt failed", &err, &[]),
            format_acp_error("ACP prompt failed", &err)
        );

        // Diagnostic stderr lines are surfaced
        let stderr = vec![
            "[zcode-acp] backend: stderr| Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite".to_owned(),
            "[zcode-acp] backend: stderr|     at Module._load (node:internal/modules/cjs/loader:978:13)".to_owned(),
            "[zcode-acp] backend: zcode exited code=1 signal=null".to_owned(),
        ];
        let enriched = format_acp_error_with_stderr("ACP prompt failed", &err, &stderr);
        assert!(enriched.contains("node:sqlite"), "enriched={enriched}");
        assert!(enriched.contains("zcode exited code=1"), "enriched={enriched}");
        assert!(enriched.contains("(stderr: "), "enriched={enriched}");

        // AUTH_REQUIRED stays clean and does not dump raw stderr
        let auth_err = pi_style_auth_required();
        assert_eq!(
            format_acp_error_with_stderr("ACP prompt failed", &auth_err, &stderr),
            format_acp_error("ACP prompt failed", &auth_err)
        );
    }

    #[test]
    fn format_acp_error_with_stderr_prioritizes_root_cause_over_throw_code_frame() {
        let mut err = agent_client_protocol::Error::internal_error();
        err.message = "Internal error: {\"details\":\"backend generation changed during create\"}"
            .to_owned();
        let stderr = vec![
            "[zcode-acp] backend: stderr| node:internal/modules/cjs/loader:978".to_owned(),
            "[zcode-acp] backend: stderr|       throw new ERR_UNKNOWN_BUILTIN_MODULE(request);"
                .to_owned(),
            "[zcode-acp] backend: stderr|       ^".to_owned(),
            "[zcode-acp] backend: stderr| Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite"
                .to_owned(),
            "[zcode-acp] backend: stderr|     at Module._load (node:internal/modules/cjs/loader:978:13)".to_owned(),
            "[zcode-acp] backend: stderr|     at Module.require (node:internal/modules/cjs/loader:1235:19)".to_owned(),
            "[zcode-acp] backend: stderr|     at require (node:internal/modules/helpers:176:18)".to_owned(),
            "[zcode-acp] backend: stderr|     at Object.<anonymous> (/data/git/zcode-acp/dist/cli.js:1:1)".to_owned(),
            "[zcode-acp] backend: stderr|     at Module._compile (node:internal/modules/cjs/loader:1376:14)".to_owned(),
            "[zcode-acp] backend: stderr|     at Module._extensions..js (node:internal/modules/cjs/loader:1435:10)".to_owned(),
            "[zcode-acp] backend: stderr|     at Module.load (node:internal/modules/cjs/loader:1207:32)".to_owned(),
            "[zcode-acp] backend: stderr|     at Module._load (node:internal/modules/cjs/loader:1023:12)".to_owned(),
            "[zcode-acp] backend: stderr|     at Function.Module._load (node:internal/modules/cjs/loader:1023:12)".to_owned(),
            "[zcode-acp] backend: stderr|     at Function.executeUserEntryPoint [as runMain] (node:internal/modules/run_main:135:12)".to_owned(),
            "[zcode-acp] backend: stderr| Node.js v20.11.0".to_owned(),
            "[zcode-acp] backend: zcode exited code=1 signal=null (self-exit (no bridge-initiated close in flight))"
                .to_owned(),
        ];

        let enriched = format_acp_error_with_stderr("ACP prompt failed", &err, &stderr);
        assert!(
            enriched.contains("No such built-in module: node:sqlite"),
            "enriched={enriched}"
        );
        assert!(
            !enriched.contains("throw new ERR_UNKNOWN_BUILTIN_MODULE(request);"),
            "code frame should not crowd out root cause: enriched={enriched}"
        );
        assert!(enriched.contains("zcode exited code=1"), "enriched={enriched}");
    }

    #[test]
    fn acp_tool_arguments_and_result_extract_metadata_and_standard_content() {
        use agent_client_protocol::v1::schema::{
            Content, ContentBlock, Diff, ToolCallContent, ToolCallLocation, ToolKind,
        };

        let args = build_acp_tool_arguments(
            Some(&json!({"command": "date"})),
            Some("Run date"),
            Some(ToolKind::Execute),
            Some(&[ToolCallLocation::new("/tmp/test.txt")]),
        );
        assert_eq!(args["command"], "date");
        assert_eq!(args["_acp_title"], "Run date");
        assert_eq!(args["_acp_kind"], "execute");
        assert_eq!(args["_acp_locations"][0], "/tmp/test.txt");

        assert_eq!(
            extract_acp_tool_result_text(Some(&json!("Tue Dec 8 18:31:18 CST 2026\n")), None),
            "Tue Dec 8 18:31:18 CST 2026\n"
        );
        assert_eq!(
            extract_acp_tool_result_text(Some(&json!({"stdout": "ok\n", "stderr": ""})), None),
            "ok\n"
        );
        let content_items = vec![
            ToolCallContent::Content(Content::new(ContentBlock::from("38 passed"))),
            ToolCallContent::Diff(Diff::new("/repo/src/lib.rs", "fn a() {}\nfn b() {}\n")),
        ];
        let text = extract_acp_tool_result_text(None, Some(&content_items));
        assert!(text.contains("38 passed"), "text={text}");
        assert!(text.contains("/repo/src/lib.rs (+2 -0)"), "text={text}");
        assert_eq!(extract_acp_tool_result_text(None, None), "");

        // Codex `_meta.terminal_output_delta` + exit-code-only `raw_output`
        let codex_meta = json!({
            "terminal_output_delta": { "data": "Cargo.toml\nsrc/\n" }
        });
        let codex_chunk = extract_acp_meta_tool_output(codex_meta.as_object()).unwrap();
        assert_eq!(codex_chunk, "Cargo.toml\nsrc/\n");
        assert_eq!(
            extract_acp_tool_result_text_with_buffered(
                Some(&json!({"exit_code": 0})),
                None,
                &codex_chunk,
            ),
            "Cargo.toml\nsrc/\n"
        );
        assert_eq!(
            extract_acp_tool_result_text_with_buffered(
                Some(&json!({"exit_code": 2})),
                None,
                "permission denied\n",
            ),
            "permission denied\n(exit code 2)"
        );

        // Claude Code `_meta.claudeCode.toolResponse`
        let claude_meta = json!({
            "claudeCode": {
                "toolResponse": { "stdout": "755 .agents/\n755 .git/", "stderr": "" }
            }
        });
        assert_eq!(
            extract_acp_meta_tool_output(claude_meta.as_object()).as_deref(),
            Some("755 .agents/\n755 .git/")
        );
    }

    #[test]
    fn resolve_session_config_updates_maps_model_and_thought_level_and_combined_id() {
        use agent_client_protocol::v1::schema::SessionConfigOption;

        let options: Vec<SessionConfigOption> = serde_json::from_value(json!([
            {
                "type": "select",
                "id": "model",
                "name": "Model",
                "category": "model",
                "currentValue": "gemini-4-neon",
                "options": [
                    { "value": "gemini-4-neon", "name": "Gemini Neon" },
                    { "value": "gemini-4-carbon", "name": "Gemini Carbon" }
                ]
            },
            {
                "type": "select",
                "id": "thought_level",
                "name": "Thinking",
                "category": "thought_level",
                "currentValue": "high",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" },
                    { "value": "xhigh", "name": "Extra High" }
                ]
            }
        ]))
        .expect("parse config options");

        // Direct model + `max` -> `xhigh`
        let res = super::resolve_session_config_updates(
            Some(&options),
            Some("gemini-4-neon"),
            Some("max"),
        );
        assert_eq!(
            res.model.as_ref().map(|(id, v)| (id.0.as_ref(), v.as_str())),
            Some(("model", "gemini-4-neon"))
        );
        assert_eq!(
            res.thought_level
                .as_ref()
                .map(|(id, req, val)| (id.0.as_ref(), req.as_str(), val.as_str())),
            Some(("thought_level", "max", "xhigh"))
        );

        // `high` must match `high`, never `xhigh`
        let res_high = super::resolve_session_config_updates(Some(&options), None, Some("high"));
        assert_eq!(
            res_high
                .thought_level
                .as_ref()
                .map(|(_, _, val)| val.as_str()),
            Some("high")
        );

        // Combined model ID `gemini-4-neon-xhigh` splits cleanly into base model + xhigh
        let res_combined = super::resolve_session_config_updates(
            Some(&options),
            Some("gemini-4-neon-xhigh"),
            None,
        );
        assert_eq!(
            res_combined.model.as_ref().map(|(_, v)| v.as_str()),
            Some("gemini-4-neon")
        );
        assert_eq!(
            res_combined
                .thought_level
                .as_ref()
                .map(|(_, _, val)| val.as_str()),
            Some("xhigh")
        );

        // Agent without thought_level option skips thought_level negotiation
        let model_only = &options[..1];
        let res_no_thought = super::resolve_session_config_updates(
            Some(model_only),
            Some("gemini-4-carbon"),
            Some("max"),
        );
        assert_eq!(
            res_no_thought.model.as_ref().map(|(_, v)| v.as_str()),
            Some("gemini-4-carbon")
        );
        assert!(res_no_thought.thought_level.is_none());
    }

    #[test]
    fn dispatch_session_notification_deduplicates_redundant_tool_call_updates() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        use agent_client_protocol::v1::schema::SessionNotification;
        use qioqio_core::EventPayload;
        use tokio::sync::mpsc;

        use super::super::adapter::StreamItem;
        use super::{ActiveToolMap, dispatch_session_notification};

        let (tx, mut rx) = mpsc::unbounded_channel();
        let active: ActiveToolMap = Arc::new(Mutex::new(HashMap::new()));

        let initial: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-1",
                "title": "Run ls",
                "kind": "execute",
                "rawInput": { "command": "ls" }
            }
        }))
        .unwrap();
        let in_progress_same: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "title": "Run ls",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": { "command": "ls" }
            }
        }))
        .unwrap();
        let completed_same: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "title": "Run ls",
                "kind": "execute",
                "status": "completed",
                "rawInput": { "command": "ls" },
                "rawOutput": { "stdout": "README.md\n" }
            }
        }))
        .unwrap();

        dispatch_session_notification(initial, &tx, "acp-worker", &active);
        dispatch_session_notification(in_progress_same, &tx, "acp-worker", &active);
        dispatch_session_notification(completed_same, &tx, "acp-worker", &active);

        let mut tool_calls = 0usize;
        let mut tool_results = 0usize;
        while let Ok(item) = rx.try_recv() {
            if let StreamItem::Event(payload) = item {
                match payload {
                    EventPayload::ToolCall { .. } => tool_calls += 1,
                    EventPayload::ToolResult { .. } => tool_results += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(tool_calls, 1, "redundant ToolCallUpdate must not duplicate ToolCall");
        assert_eq!(tool_results, 1, "completed ToolCallUpdate must emit one ToolResult");
    }

    #[test]
    fn dispatch_session_notification_preserves_codebuddy_tool_name_and_suppresses_partial_arg_stream() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        use agent_client_protocol::v1::schema::SessionNotification;
        use qioqio_core::EventPayload;
        use tokio::sync::mpsc;

        use super::super::adapter::StreamItem;
        use super::{ActiveToolMap, dispatch_session_notification};

        let (tx, mut rx) = mpsc::unbounded_channel();
        let active: ActiveToolMap = Arc::new(Mutex::new(HashMap::new()));

        // 1. Initial CodeBuddy ToolCall for WebSearch (mode=deep, no query param -> later title becomes "\"undefined\"")
        let init_deep: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-deep",
                "title": "WebSearch",
                "kind": "fetch",
                "status": "pending",
                "_meta": { "codebuddy.ai/toolName": "WebSearch" }
            }
        }))
        .unwrap();
        // 2. Partial streamed rawInput update (CodeBuddy sends rawInput-only deltas with no
        //    status/kind/title while tokens stream, as well as toolArgumentsComplete=false)
        let partial_raw_only: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-deep",
                "rawInput": { "mode": "deep", "task": "Curve StableSwap precision" }
            }
        }))
        .unwrap();
        let partial_deep: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-deep",
                "title": "\"undefined\"",
                "kind": "fetch",
                "status": "in_progress",
                "rawInput": { "mode": "deep", "task": "Curve StableSwap precision loss remove_" },
                "_meta": {
                    "codebuddy.ai/toolName": "WebSearch",
                    "codebuddy.ai/toolArgumentsComplete": false
                }
            }
        }))
        .unwrap();
        // 3. Complete args update with toolArgumentsComplete=true and quoted title="\"undefined\""
        let ready_deep: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-deep",
                "title": "\"undefined\"",
                "kind": "fetch",
                "status": "pending",
                "rawInput": {
                    "mode": "deep",
                    "task": "Curve StableSwap precision loss remove_liquidity_imbalance"
                },
                "_meta": {
                    "codebuddy.ai/toolName": "WebSearch",
                    "codebuddy.ai/toolArgumentsComplete": true
                }
            }
        }))
        .unwrap();
        // 4. Completed result with mutated title="\"undefined\""
        let done_deep: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-deep",
                "title": "\"undefined\"",
                "status": "completed",
                "rawOutput": "search results ok",
                "_meta": { "codebuddy.ai/toolName": "WebSearch" }
            }
        }))
        .unwrap();

        // 5. Quoted query title update without _meta must still keep tracked canonical name `WebSearch`
        let init_query: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-q",
                "title": "WebSearch",
                "kind": "search",
                "status": "pending"
            }
        }))
        .unwrap();
        let ready_query: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-q",
                "title": "\"Swerve.fi swUSD pool drained 2026\"",
                "kind": "search",
                "status": "pending",
                "rawInput": { "query": "Swerve.fi swUSD pool drained 2026" }
            }
        }))
        .unwrap();

        for notif in [
            init_deep,
            partial_raw_only,
            partial_deep,
            ready_deep,
            done_deep,
            init_query,
            ready_query,
        ] {
            dispatch_session_notification(notif, &tx, "acp-worker", &active);
        }

        let mut deep_calls = Vec::new();
        let mut deep_results = Vec::new();
        let mut query_calls = Vec::new();
        while let Ok(item) = rx.try_recv() {
            if let StreamItem::Event(payload) = item {
                match payload {
                    EventPayload::ToolCall {
                        call_id,
                        tool_name,
                        arguments,
                    } if call_id.as_str() == "call-deep" => {
                        deep_calls.push((tool_name, arguments));
                    }
                    EventPayload::ToolResult {
                        call_id,
                        tool_name,
                        ..
                    } if call_id.as_str() == "call-deep" => {
                        deep_results.push(tool_name);
                    }
                    EventPayload::ToolCall {
                        call_id,
                        tool_name,
                        arguments,
                    } if call_id.as_str() == "call-q" => {
                        query_calls.push((tool_name, arguments));
                    }
                    _ => {}
                }
            }
        }

        // Initial ToolCall + completed-args ToolCall only (partial stream frame suppressed!)
        assert_eq!(deep_calls.len(), 2, "partial arg stream must be suppressed: {deep_calls:?}");
        assert_eq!(deep_calls[0].0, "WebSearch");
        assert_eq!(deep_calls[1].0, "WebSearch");
        assert_eq!(
            deep_calls[1].1["task"],
            "Curve StableSwap precision loss remove_liquidity_imbalance"
        );
        assert!(
            deep_calls[1].1.get("_acp_title").is_none(),
            "\"undefined\" placeholder title must be stripped from _acp_title: {:?}",
            deep_calls[1].1
        );
        assert_eq!(deep_results, vec!["WebSearch".to_owned()]);

        // Tracked canonical tool_name preserved over quoted query title
        assert_eq!(query_calls.len(), 2);
        assert_eq!(query_calls[1].0, "WebSearch");
    }

    #[test]
    fn dispatch_session_notification_forwards_codebuddy_usage_categories_and_isolates_team_members() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        use agent_client_protocol::v1::schema::SessionNotification;
        use qioqio_core::EventPayload;
        use tokio::sync::mpsc;

        use super::super::adapter::StreamItem;
        use super::{ActiveToolMap, dispatch_session_notification};

        let (tx, mut rx) = mpsc::unbounded_channel();
        let active: ActiveToolMap = Arc::new(Mutex::new(HashMap::new()));

        let usage_notif: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "usage_update",
                "used": 58472,
                "size": 300000,
                "_meta": {
                    "codebuddy.ai/usageByCategory": {
                        "systemPrompt": 12000,
                        "conversation": 34000,
                        "tools": 9000,
                        "mcp": 2472,
                        "skills": 1000,
                        "version": 1
                    }
                }
            }
        }))
        .unwrap();

        let member_msg: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Worker-A internal finding" },
                "_meta": {
                    "codebuddy.ai/memberEvent": {
                        "teamName": "audit-team",
                        "memberName": "worker-a",
                        "agentId": "ag-1"
                    }
                }
            }
        }))
        .unwrap();

        let lead_msg: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Lead summary" }
            }
        }))
        .unwrap();

        let team_info: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "session_info_update",
                "_meta": {
                    "codebuddy.ai/teamUpdate": {
                        "type": "team_created",
                        "teamName": "audit-team"
                    }
                }
            }
        }))
        .unwrap();

        let cmds_notif: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "compact", "description": "Compact conversation history" }
                ]
            }
        }))
        .unwrap();

        for notif in [usage_notif, member_msg, lead_msg, team_info, cmds_notif] {
            dispatch_session_notification(notif, &tx, "codebuddy", &active);
        }

        let mut stdout_chunks = Vec::new();
        let mut usage_json: Option<serde_json::Value> = None;
        let mut member_events = Vec::new();
        let mut team_updates = Vec::new();
        let mut avail_cmds = Vec::new();
        while let Ok(item) = rx.try_recv() {
            match item {
                StreamItem::TextChunk(t) => stdout_chunks.push(t),
                StreamItem::Event(EventPayload::ExternalAgentOutput { stream, content, .. }) => {
                    match stream.as_str() {
                        "usage" => usage_json = serde_json::from_str(&content).ok(),
                        "team_member_event" => member_events.push(content),
                        "team_update" => team_updates.push(content),
                        "available_commands" => avail_cmds.push(content),
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        assert_eq!(stdout_chunks, vec!["Lead summary".to_owned()]);
        assert_eq!(member_events.len(), 1);
        assert!(member_events[0].contains("Worker-A internal finding"));
        assert_eq!(team_updates.len(), 1);
        assert_eq!(avail_cmds.len(), 1);
        let usage_val = usage_json.expect("usage event");
        assert_eq!(usage_val["used"], 58472);
        assert_eq!(usage_val["size"], 300000);
        assert_eq!(usage_val["usage_by_category"]["systemPrompt"], 12000);
        assert_eq!(usage_val["usage_by_category"]["skills"], 1000);
    }

    #[test]
    fn in_progress_tool_call_updates_with_raw_output_do_not_emit_premature_tool_results() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use agent_client_protocol::v1::schema::SessionNotification;
        use qioqio_core::EventPayload;
        use tokio::sync::mpsc;
        use super::{ActiveToolMap, StreamItem, dispatch_session_notification};

        let (tx, mut rx) = mpsc::unbounded_channel();
        let active: ActiveToolMap = Arc::new(Mutex::new(HashMap::new()));

        let start: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call_z1",
                "title": "Bash: sleep 4 && echo done",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": { "command": "sleep 4 && echo done" }
            }
        }))
        .unwrap();
        let hb1: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_z1",
                "status": "in_progress",
                "rawOutput": ""
            }
        }))
        .unwrap();
        let hb2: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_z1",
                "status": "in_progress",
                "rawOutput": {}
            }
        }))
        .unwrap();
        let done: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_z1",
                "status": "completed",
                "rawOutput": "done\n"
            }
        }))
        .unwrap();

        for notif in [start, hb1, hb2, done] {
            dispatch_session_notification(notif, &tx, "zcode-acp", &active);
        }

        let mut tool_calls = 0usize;
        let mut tool_results: Vec<(String, String)> = Vec::new();
        while let Ok(item) = rx.try_recv() {
            match item {
                StreamItem::Event(EventPayload::ToolCall { .. }) => tool_calls += 1,
                StreamItem::Event(EventPayload::ToolResult {
                    tool_name, output, ..
                }) => tool_results.push((tool_name, output.content)),
                _ => {}
            }
        }

        assert_eq!(tool_calls, 1);
        assert_eq!(
            tool_results.len(),
            1,
            "in_progress heartbeats with rawOutput must not emit duplicate ToolResult events"
        );
        assert_eq!(tool_results[0].0, "Bash: sleep 4 && echo done");
        assert_eq!(tool_results[0].1.trim(), "done");
    }

    #[test]
    fn resolve_session_config_updates_matches_provider_qualified_model_name_and_suffix() {
        use agent_client_protocol::v1::schema::{SessionConfigId, SessionConfigOption};
        use super::resolve_session_config_updates;

        let model_opt: SessionConfigOption = serde_json::from_value(json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "account:bigmodel-individual-coding-plan\\GLM-5.4",
            "options": [
                {
                    "value": "account:bigmodel-individual-coding-plan\\GLM-5.4",
                    "name": "GLM-5.4"
                },
                {
                    "value": "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash",
                    "name": "GLM-5.3-Flash"
                }
            ]
        }))
        .unwrap();
        let resolved = resolve_session_config_updates(
            Some(&[model_opt]),
            Some("glm-5.3-flash"),
            None,
        );
        assert_eq!(
            resolved.model,
            Some((
                SessionConfigId::new("model"),
                "account:bigmodel-individual-coding-plan\\GLM-5.3-Flash".to_owned(),
            ))
        );
    }

    #[test]
    fn parse_node_major_minor_handles_v_prefix() {
        use super::super::adapter::parse_node_major_minor;

        assert_eq!(parse_node_major_minor("v24.22.2\n"), Some((24, 22)));
        assert_eq!(parse_node_major_minor("v20.11.0"), Some((20, 11)));
        assert_eq!(parse_node_major_minor("22.16.0"), Some((22, 16)));
        assert_eq!(parse_node_major_minor("invalid"), None);
    }
}
