use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use async_trait::async_trait;
use futures::future::join_all;
use qioqio_core::{
    CoreError, CoreResult, RegisteredTool, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolRunner, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult, is_fatal_core_error};
use crate::fs_tools::build_object_schema;

tokio::task_local! {
    static CODEMODE_DEPTH: usize;
}

#[derive(Clone, Copy, Debug)]
pub struct CodeModeConfig {
    pub default_max_steps: usize,
    pub hard_max_steps: usize,
    pub max_recursion_depth: usize,
}

impl Default for CodeModeConfig {
    fn default() -> Self {
        Self {
            default_max_steps: 16,
            hard_max_steps: 64,
            max_recursion_depth: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum OnStepError {
    #[default]
    Abort,
    Continue,
}

#[derive(Clone, Debug, Deserialize)]
struct StepInput {
    #[serde(default)]
    id: Option<String>,
    tool: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    on_error: OnStepError,
}

#[derive(Debug, Deserialize)]
struct CodeModeArgs {
    #[serde(default)]
    steps: Option<Vec<StepInput>>,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    max_steps: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
struct StepResultRecord {
    id: String,
    tool: String,
    is_error: bool,
    duration_ms: u64,
    content: String,
}

struct PreparedStep {
    id: String,
    tool_name: String,
    registered: RegisteredTool,
    args: Value,
    on_error: OnStepError,
    has_dependency: bool,
}

#[derive(Clone)]
pub struct CodeModeTool {
    registry: Arc<RwLock<ToolRegistry>>,
    config: CodeModeConfig,
}

impl CodeModeTool {
    pub fn new(registry: Arc<RwLock<ToolRegistry>>) -> Self {
        Self {
            registry,
            config: CodeModeConfig::default(),
        }
    }

    pub fn with_config(registry: Arc<RwLock<ToolRegistry>>, config: CodeModeConfig) -> Self {
        Self { registry, config }
    }
}

fn parse_script(script: &str) -> ToolsResult<Vec<StepInput>> {
    let mut steps = Vec::new();
    for (idx, raw_line) in script.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('{') {
            let step: StepInput =
                serde_json::from_str(line).map_err(|e| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("invalid JSON step on line {}: {e}", idx + 1),
                })?;
            steps.push(step);
            continue;
        }
        let (tool_name, rest) = match line.split_once(char::is_whitespace) {
            Some((t, r)) => (t.trim(), r.trim()),
            None => (line, ""),
        };
        if tool_name.is_empty() {
            continue;
        }
        let args = if rest.is_empty() {
            json!({})
        } else {
            serde_json::from_str(rest).map_err(|e| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!(
                    "invalid JSON args on script line {} for tool '{tool_name}': {e}",
                    idx + 1
                ),
            })?
        };
        steps.push(StepInput {
            id: None,
            tool: tool_name.to_owned(),
            args,
            on_error: OnStepError::Abort,
        });
    }
    Ok(steps)
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn string_has_dependency(raw: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find('$') {
        let pos = cursor + rel;
        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if after_prev.starts_with('.') || !after_prev.chars().next().is_some_and(is_ident_char) {
                return true;
            }
        } else if rem.starts_with("$steps.") {
            return true;
        }
        cursor = pos + 1;
    }
    false
}

fn value_has_dependency(val: &Value) -> bool {
    match val {
        Value::String(s) => string_has_dependency(s),
        Value::Array(arr) => arr.iter().any(value_has_dependency),
        Value::Object(map) => map.values().any(value_has_dependency),
        _ => false,
    }
}

fn resolve_exact_ref(
    token: &str,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Option<Value>> {
    if token == "$prev" || token == "$prev.json" {
        let p = prev.ok_or_else(|| ToolError::InvalidInput {
            tool: "code_mode".to_owned(),
            message: format!("'{token}' referenced before any previous step completed"),
        })?;
        if let Ok(parsed) = serde_json::from_str::<Value>(&p.content) {
            return Ok(Some(parsed));
        }
        return Ok(Some(Value::String(p.content.clone())));
    }
    if token == "$prev.content" {
        let p = prev.ok_or_else(|| ToolError::InvalidInput {
            tool: "code_mode".to_owned(),
            message: "'$prev.content' referenced before any previous step completed".to_owned(),
        })?;
        return Ok(Some(Value::String(p.content.clone())));
    }

    if let Some(rest) = token.strip_prefix("$steps.") {
        if let Some((step_id, field)) = rest.split_once('.') {
            if !step_id.is_empty()
                && step_id.chars().all(is_ident_char)
                && !field.is_empty()
                && field.chars().all(is_ident_char)
            {
                let rec = by_id.get(step_id).ok_or_else(|| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("unknown step reference '$steps.{step_id}'"),
                })?;
                return match field {
                    "content" => Ok(Some(Value::String(rec.content.clone()))),
                    "json" => {
                        let v = serde_json::from_str::<Value>(&rec.content)
                            .unwrap_or_else(|_| Value::String(rec.content.clone()));
                        Ok(Some(v))
                    }
                    other => Err(ToolError::InvalidInput {
                        tool: "code_mode".to_owned(),
                        message: format!("unsupported step field '.{other}' in '{token}'"),
                    }),
                };
            }
            return Ok(None);
        }
        if !rest.is_empty() && rest.chars().all(is_ident_char) {
            let rec = by_id.get(rest).ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!("unknown step reference '$steps.{rest}'"),
            })?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&rec.content) {
                return Ok(Some(parsed));
            }
            return Ok(Some(Value::String(rec.content.clone())));
        }
    }

    Ok(None)
}

fn scan_ident(s: &str) -> &str {
    let end = s
        .find(|c: char| !is_ident_char(c))
        .unwrap_or(s.len());
    &s[..end]
}

fn interpolate_string(
    raw: &str,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Value> {
    if let Some(exact) = resolve_exact_ref(raw, prev, by_id)? {
        return Ok(exact);
    }

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;

    while cursor < raw.len() {
        let Some(rel) = raw[cursor..].find('$') else {
            out.push_str(&raw[cursor..]);
            break;
        };
        let pos = cursor + rel;
        out.push_str(&raw[cursor..pos]);

        let rem = &raw[pos..];
        if let Some(after_prev) = rem.strip_prefix("$prev") {
            if let Some(after_dot) = after_prev.strip_prefix('.') {
                let field = scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(ToolError::InvalidInput {
                            tool: "code_mode".to_owned(),
                            message: format!("unsupported '$prev' field '.{field}' in '{raw}'"),
                        });
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(ToolError::InvalidInput {
                                tool: "code_mode".to_owned(),
                                message: format!(
                                    "unsupported '$prev' field '.{field}.{extra}' in '{raw}'"
                                ),
                            });
                        }
                    }
                    let p = prev.ok_or_else(|| ToolError::InvalidInput {
                        tool: "code_mode".to_owned(),
                        message: format!(
                            "'$prev.{field}' referenced before any previous step completed"
                        ),
                    })?;
                    out.push_str(&p.content);
                    cursor = pos + "$prev.".len() + field.len();
                    continue;
                }
                // Trailing '.' followed by non-identifier (e.g. "$prev. Next"):
                // treat '$prev' as the token and leave '.' literal.
                let p = prev.ok_or_else(|| ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: "'$prev' referenced before any previous step completed".to_owned(),
                })?;
                out.push_str(&p.content);
                cursor = pos + "$prev".len();
                continue;
            }

            if after_prev.chars().next().is_some_and(is_ident_char) {
                // Token like "$previous" or "$prev_1" — not a $prev reference.
                out.push_str("$prev");
                cursor = pos + "$prev".len();
                continue;
            }

            let p = prev.ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: "'$prev' referenced before any previous step completed".to_owned(),
            })?;
            out.push_str(&p.content);
            cursor = pos + "$prev".len();
            continue;
        }

        if let Some(after_prefix) = rem.strip_prefix("$steps.") {
            let step_id = scan_ident(after_prefix);
            if step_id.is_empty() {
                return Err(ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: format!("malformed '$steps.' reference in '{raw}'"),
                });
            }

            let after_id = &after_prefix[step_id.len()..];
            let mut token_len = "$steps.".len() + step_id.len();

            if let Some(after_dot) = after_id.strip_prefix('.') {
                let field = scan_ident(after_dot);
                if !field.is_empty() {
                    if field != "content" && field != "json" {
                        return Err(ToolError::InvalidInput {
                            tool: "code_mode".to_owned(),
                            message: format!(
                                "unsupported step field '.{field}' in '$steps.{step_id}.{field}'"
                            ),
                        });
                    }
                    let after_field = &after_dot[field.len()..];
                    if let Some(extra_dot) = after_field.strip_prefix('.') {
                        let extra = scan_ident(extra_dot);
                        if !extra.is_empty() {
                            return Err(ToolError::InvalidInput {
                                tool: "code_mode".to_owned(),
                                message: format!(
                                    "unsupported step field '.{field}.{extra}' in '$steps.{step_id}.{field}.{extra}'"
                                ),
                            });
                        }
                    }
                    token_len += 1 + field.len();
                }
            }

            let rec = by_id.get(step_id).ok_or_else(|| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: format!("unknown step reference '$steps.{step_id}'"),
            })?;
            out.push_str(&rec.content);
            cursor = pos + token_len;
            continue;
        }

        out.push('$');
        cursor = pos + 1;
    }

    Ok(Value::String(out))
}

fn resolve_interpolation(
    val: &Value,
    prev: Option<&StepResultRecord>,
    by_id: &BTreeMap<String, StepResultRecord>,
) -> ToolsResult<Value> {
    match val {
        Value::String(s) => interpolate_string(s, prev, by_id),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(resolve_interpolation(item, prev, by_id)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), resolve_interpolation(v, prev, by_id)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

async fn run_prepared_step(
    id: String,
    tool_name: String,
    runner: &dyn ToolRunner,
    args: Value,
    ctx: &ToolContext,
) -> CoreResult<StepResultRecord> {
    let start = Instant::now();
    let res = runner
        .run_tool(ToolCallSpec::new(ToolCallId::new(), tool_name.clone(), args), ctx)
        .await;
    match res {
        Ok(output) => Ok(StepResultRecord {
            id,
            tool: tool_name,
            is_error: output.is_error,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            content: output.content,
        }),
        Err(err) if is_fatal_core_error(&err) => Err(err),
        Err(err) => Ok(StepResultRecord {
            id,
            tool: tool_name,
            is_error: true,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            content: err.to_string(),
        }),
    }
}

impl CodeModeTool {
    async fn execute_inner(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let parsed: CodeModeArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: e.to_string(),
            })?;

        let raw_steps = match (parsed.steps, parsed.script) {
            (Some(s), None) => s,
            (None, Some(script)) => parse_script(&script)?,
            (Some(_), Some(_)) => {
                return Err(ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: "provide either 'steps' or 'script', not both".to_owned(),
                }
                .into());
            }
            (None, None) => {
                return Err(ToolError::InvalidInput {
                    tool: "code_mode".to_owned(),
                    message: "one of 'steps' or 'script' is required".to_owned(),
                }
                .into());
            }
        };

        if raw_steps.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: "pipeline must contain at least one step".to_owned(),
            }
            .into());
        }

        if parsed.max_steps == Some(0) {
            return Err(ToolError::InvalidInput {
                tool: "code_mode".to_owned(),
                message: "max_steps must be >= 1".to_owned(),
            }
            .into());
        }
        let effective_max = parsed
            .max_steps
            .unwrap_or(self.config.default_max_steps)
            .min(self.config.hard_max_steps);
        if raw_steps.len() > effective_max {
            return Err(ToolError::StepLimitExceeded {
                tool: "code_mode".to_owned(),
                requested: raw_steps.len(),
                limit: effective_max,
            }
            .into());
        }

        // Pre-flight validation and tool snapshot (release RwLock before awaiting).
        let mut prepared = Vec::with_capacity(raw_steps.len());
        {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            for (idx, step) in raw_steps.into_iter().enumerate() {
                if step.tool == "code_mode" || step.tool == "code_mode_batch" {
                    return Err(ToolError::RecursionLimit {
                        tool: "code_mode".to_owned(),
                        depth: 1,
                        max_depth: self.config.max_recursion_depth,
                    }
                    .into());
                }
                let reg_tool = guard
                    .get_registered(&step.tool)
                    .ok_or_else(|| ToolError::NotFound {
                        tool: "code_mode".to_owned(),
                        target: step.tool.clone(),
                    })?
                    .clone();

                if !reg_tool.spec.read_only {
                    if ctx.read_only {
                        return Err(ToolError::ContextReadOnlyViolation {
                            tool: "code_mode".to_owned(),
                            action: format!("execute write tool '{}'", step.tool),
                        }
                        .into());
                    }
                    if parsed.read_only {
                        return Err(ToolError::ReadOnlyModeRejected {
                            tool: "code_mode".to_owned(),
                            reason: format!(
                                "step '{}' invokes non-read-only tool '{}' while read_only=true",
                                idx + 1,
                                step.tool
                            ),
                        }
                        .into());
                    }
                }

                let normalized_args = if step.args.is_null() {
                    json!({})
                } else {
                    step.args
                };
                let has_dependency = value_has_dependency(&normalized_args);
                let id = step.id.unwrap_or_else(|| format!("step_{}", idx + 1));

                prepared.push(PreparedStep {
                    id,
                    tool_name: step.tool,
                    registered: reg_tool,
                    args: normalized_args,
                    on_error: step.on_error,
                    has_dependency,
                });
            }
        }

        let runner = ctx.tool_runner.as_deref().ok_or_else(|| {
            CoreError::SafetyViolation(
                "code_mode requires a policy-guarded ToolRunner (PluginManager chain)".to_owned(),
            )
        })?;
        let mut results: Vec<StepResultRecord> = Vec::with_capacity(prepared.len());
        let mut by_id: BTreeMap<String, StepResultRecord> = BTreeMap::new();
        let mut prev: Option<StepResultRecord> = None;
        let mut aborted = false;

        let mut iter = prepared.into_iter().peekable();
        while let Some(peeked) = iter.peek() {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            let is_wave_eligible =
                peeked.registered.tool.is_concurrency_safe() && !peeked.has_dependency;

            if !is_wave_eligible {
                let step = iter.next().expect("peeked step exists");
                let resolved_args = if step.has_dependency {
                    resolve_interpolation(&step.args, prev.as_ref(), &by_id)?
                } else {
                    step.args
                };
                let rec = run_prepared_step(
                    step.id,
                    step.tool_name,
                    runner,
                    resolved_args,
                    ctx,
                )
                .await?;
                let failed_abort = rec.is_error && step.on_error == OnStepError::Abort;
                prev = Some(rec.clone());
                by_id.insert(rec.id.clone(), rec.clone());
                results.push(rec);
                if failed_abort {
                    aborted = true;
                    break;
                }
                continue;
            }

            let mut wave = Vec::new();
            while let Some(next) = iter.peek() {
                if next.registered.tool.is_concurrency_safe() && !next.has_dependency {
                    wave.push(iter.next().expect("peeked step exists"));
                } else {
                    break;
                }
            }

            if wave.len() == 1 {
                let step = wave.pop().expect("wave len == 1");
                let rec = run_prepared_step(
                    step.id,
                    step.tool_name,
                    runner,
                    step.args,
                    ctx,
                )
                .await?;
                let failed_abort = rec.is_error && step.on_error == OnStepError::Abort;
                prev = Some(rec.clone());
                by_id.insert(rec.id.clone(), rec.clone());
                results.push(rec);
                if failed_abort {
                    aborted = true;
                    break;
                }
            } else {
                let on_errors: Vec<OnStepError> = wave.iter().map(|s| s.on_error).collect();
                let futs = wave.into_iter().map(|step| {
                    run_prepared_step(
                        step.id,
                        step.tool_name,
                        runner,
                        step.args,
                        ctx,
                    )
                });
                let wave_res = join_all(futs).await;
                let mut should_abort = false;
                for (res, on_err) in wave_res.into_iter().zip(on_errors) {
                    let rec = res?;
                    if rec.is_error && on_err == OnStepError::Abort {
                        should_abort = true;
                    }
                    prev = Some(rec.clone());
                    by_id.insert(rec.id.clone(), rec.clone());
                    results.push(rec);
                }
                if should_abort {
                    aborted = true;
                    break;
                }
            }
        }

        let succeeded = results.iter().filter(|r| !r.is_error).count();
        let failed = results.iter().filter(|r| r.is_error).count();
        let final_content = results
            .last()
            .map(|r| r.content.clone())
            .unwrap_or_default();

        let payload = json!({
            "steps_executed": results.len(),
            "succeeded": succeeded,
            "failed": failed,
            "aborted": aborted,
            "final_content": final_content,
            "results": results,
        });

        let out = if aborted {
            ToolOutput::err(payload.to_string())
        } else {
            ToolOutput::ok(payload.to_string())
        };
        Ok(out
            .with_metadata("steps_executed", json!(results.len()))
            .with_metadata("succeeded", json!(succeeded))
            .with_metadata("failed", json!(failed))
            .with_metadata("aborted", json!(aborted)))
    }
}

#[async_trait]
impl Tool for CodeModeTool {
    fn spec(&self) -> ToolSpec {
        let step_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["tool"],
            "properties": {
                "args": {
                    "description": "JSON arguments for the tool (supports $prev / $steps.<id> interpolation)."
                },
                "id": {
                    "type": "string",
                    "description": "Optional step identifier for $steps.<id> references."
                },
                "on_error": {
                    "type": "string",
                    "enum": ["abort", "continue"],
                    "default": "abort",
                    "description": "Error policy for this step."
                },
                "tool": {
                    "type": "string",
                    "description": "Registered tool name to invoke."
                }
            }
        });
        let schema = build_object_schema(
            vec![
                (
                    "max_steps",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": self.config.hard_max_steps,
                        "default": self.config.default_max_steps,
                        "description": "Maximum allowed pipeline steps."
                    }),
                ),
                (
                    "read_only",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "Enforce read-only mode across all steps."
                    }),
                ),
                (
                    "script",
                    json!({
                        "type": "string",
                        "description": "Line-oriented script (<tool> <json_args> or JSON step lines, # comments ignored)."
                    }),
                ),
                (
                    "steps",
                    json!({
                        "type": "array",
                        "minItems": 1,
                        "items": step_schema,
                        "description": "Structured JSON pipeline of tool invocations."
                    }),
                ),
            ],
            &[],
        );
        ToolSpec::new(
            "code_mode",
            "Execute a local batch pipeline of tool calls in a single turn with dependency-aware write barriers, step limits, and read-only enforcement.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["meta".to_owned(), "batch".to_owned(), "codemode".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        let depth = CODEMODE_DEPTH.try_with(|d| *d).unwrap_or(0);
        if depth >= self.config.max_recursion_depth {
            return Err(ToolError::RecursionLimit {
                tool: "code_mode".to_owned(),
                depth,
                max_depth: self.config.max_recursion_depth,
            }
            .into());
        }

        CODEMODE_DEPTH
            .scope(depth + 1, self.execute_inner(args, ctx))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_tools::{ReadTool, WriteTool};
    use crate::search::AuditedRgTool;
    use qioqio_core::{AgentId, SessionId};
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile::tempdir;

    fn test_ctx(root: &Path) -> ToolContext {
        ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
    }

    struct RegistryToolRunner(Arc<RwLock<ToolRegistry>>);

    #[async_trait]
    impl ToolRunner for RegistryToolRunner {
        fn is_concurrency_safe(&self, tool_name: &str) -> bool {
            self.0
                .read()
                .map(|g| g.is_concurrency_safe(tool_name))
                .unwrap_or(false)
        }

        async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let tool = {
                let guard = self.0.read().map_err(|_| {
                    CoreError::InvalidState("tool registry lock poisoned".to_owned())
                })?;
                guard.get(&call.name)
            };
            match tool {
                Some(t) => t.execute(call.arguments, ctx).await,
                None => Ok(ToolOutput::err(format!("unknown tool: {}", call.name))),
            }
        }
    }

    fn test_ctx_with_reg(root: &Path, reg: Arc<RwLock<ToolRegistry>>) -> ToolContext {
        test_ctx(root).with_tool_runner(Arc::new(RegistryToolRunner(reg)))
    }

    struct ReentrantCallerTool {
        codemode: Arc<CodeModeTool>,
    }

    #[async_trait]
    impl Tool for ReentrantCallerTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("reenter", "Calls code_mode indirectly", BTreeMap::new())
                .with_read_only(true)
        }

        async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
            self.codemode
                .execute(
                    json!({"steps": [{"tool": "read", "args": {"path": "a.txt"}}]}),
                    ctx,
                )
                .await
        }
    }

    struct OrderProbeTool {
        name: String,
        safe: bool,
        delay_ms: u64,
        fail: bool,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        log: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Tool for OrderProbeTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "probe", BTreeMap::new()).with_read_only(self.safe)
        }

        fn is_concurrency_safe(&self) -> bool {
            self.safe
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            let tag = args
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or(&self.name)
                .to_owned();
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(cur, Ordering::SeqCst);
            self.log.lock().unwrap().push(format!("start:{tag}"));
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            self.log.lock().unwrap().push(format!("end:{tag}"));
            self.active.fetch_sub(1, Ordering::SeqCst);
            if self.fail {
                Ok(ToolOutput::err(format!("failed:{tag}")))
            } else {
                Ok(ToolOutput::ok(tag))
            }
        }
    }

    #[tokio::test]
    async fn codemode_json_pipeline_interpolation_and_script_mode() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "needle_here\n").unwrap();

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(Arc::new(AuditedRgTool::new())).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let codemode = CodeModeTool::new(shared_reg.clone());

        // JSON pipeline: concurrent reads/search -> write barrier with $steps interpolation -> read back
        let out = codemode
            .execute(
                json!({
                    "steps": [
                        {"id": "r_a", "tool": "read", "args": {"path": "a.txt"}},
                        {"id": "rg_a", "tool": "audited_rg", "args": {"pattern": "needle_here"}},
                        {"id": "w_b", "tool": "write", "args": {"path": "summary.txt", "content": "Found: $steps.rg_a.content"}},
                        {"id": "r_b", "tool": "read", "args": {"path": "summary.txt"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.metadata["steps_executed"], json!(4));
        assert_eq!(out.metadata["succeeded"], json!(4));
        let parsed: Value = serde_json::from_str(&out.content).unwrap();
        assert!(
            parsed["final_content"]
                .as_str()
                .unwrap()
                .contains("Found:")
        );
        assert!(
            fs::read_to_string(dir.path().join("summary.txt"))
                .unwrap()
                .contains("a.txt")
        );

        // Script mode with comments & blank lines + $prev
        let script = "\
# Step 1: read a.txt
read {\"path\": \"a.txt\"}

# Step 2: write copy using $prev
write {\"path\": \"copy.txt\", \"content\": \"$prev.content\"}
";
        let script_out = codemode
            .execute(json!({"script": script}), &ctx)
            .await
            .unwrap();
        assert!(!script_out.is_error);
        assert_eq!(script_out.metadata["steps_executed"], json!(2));
        assert!(
            fs::read_to_string(dir.path().join("copy.txt"))
                .unwrap()
                .contains("needle_here")
        );
    }

    #[tokio::test]
    async fn codemode_guards_steps_readonly_and_recursion() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello\n").unwrap();

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let cm = Arc::new(CodeModeTool::with_config(
            shared_reg.clone(),
            CodeModeConfig {
                default_max_steps: 2,
                hard_max_steps: 3,
                max_recursion_depth: 1,
            },
        ));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(cm.clone()).unwrap();
            reg.register(Arc::new(ReentrantCallerTool {
                codemode: cm.clone(),
            }))
            .unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());

        // Step limit exceeded rejected pre-flight before write runs
        let err_limit = cm
            .execute(
                json!({
                    "steps": [
                        {"tool": "write", "args": {"path": "never.txt", "content": "x"}},
                        {"tool": "read", "args": {"path": "a.txt"}},
                        {"tool": "read", "args": {"path": "a.txt"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_limit, CoreError::Tool { .. }));
        assert!(!dir.path().join("never.txt").exists());

        // args.read_only blocks write
        let err_ro_arg = cm
            .execute(
                json!({
                    "read_only": true,
                    "steps": [
                        {"tool": "read", "args": {"path": "a.txt"}},
                        {"tool": "write", "args": {"path": "never.txt", "content": "x"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_ro_arg, CoreError::Tool { .. }));
        assert!(!dir.path().join("never.txt").exists());

        // ctx.read_only returns SafetyViolation
        let err_ro_ctx = cm
            .execute(
                json!({
                    "steps": [{"tool": "write", "args": {"path": "never.txt", "content": "x"}}]
                }),
                &ctx.clone().with_read_only(true),
            )
            .await
            .unwrap_err();
        assert!(matches!(err_ro_ctx, CoreError::SafetyViolation(_)));

        // Direct self-recursion rejected pre-flight
        let err_direct_rec = cm
            .execute(
                json!({"steps": [{"tool": "code_mode", "args": {"steps": []}}]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err_direct_rec, CoreError::Tool { .. }));

        // Indirect recursion via ReentrantCallerTool blocked by CODEMODE_DEPTH
        let indirect = cm
            .execute(json!({"steps": [{"tool": "reenter", "args": {}}]}), &ctx)
            .await
            .unwrap();
        assert!(indirect.is_error);
        assert!(indirect.content.contains("recursion limit exceeded"));
    }

    #[tokio::test]
    async fn codemode_write_barriers_and_error_policies() {
        let dir = tempdir().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let log = Arc::new(Mutex::new(Vec::new()));

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_read".to_owned(),
                safe: true,
                delay_ms: 40,
                fail: false,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_write".to_owned(),
                safe: false,
                delay_ms: 15,
                fail: false,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
            reg.register(Arc::new(OrderProbeTool {
                name: "p_fail".to_owned(),
                safe: false,
                delay_ms: 5,
                fail: true,
                active: active.clone(),
                peak: peak.clone(),
                log: log.clone(),
            }))
            .unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // Concurrent wave [R1, R2] -> Barrier W1 -> on_error continue -> on_error abort -> skipped R3
        let res = cm
            .execute(
                json!({
                    "steps": [
                        {"tool": "p_read", "args": {"tag": "R1"}},
                        {"tool": "p_read", "args": {"tag": "R2"}},
                        {"tool": "p_write", "args": {"tag": "W1"}},
                        {"tool": "p_fail", "args": {"tag": "F_CONT"}, "on_error": "continue"},
                        {"tool": "p_fail", "args": {"tag": "F_ABORT"}, "on_error": "abort"},
                        {"tool": "p_read", "args": {"tag": "R_SKIPPED"}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(res.is_error);
        assert_eq!(res.metadata["steps_executed"], json!(5));
        assert_eq!(res.metadata["succeeded"], json!(3));
        assert_eq!(res.metadata["failed"], json!(2));
        assert_eq!(res.metadata["aborted"], json!(true));
        assert!(peak.load(Ordering::SeqCst) >= 2);

        let ev = log.lock().unwrap();
        let w1_start = ev.iter().position(|e| e == "start:W1").unwrap();
        let r1_end = ev.iter().position(|e| e == "end:R1").unwrap();
        let r2_end = ev.iter().position(|e| e == "end:R2").unwrap();
        assert!(w1_start > r1_end && w1_start > r2_end);
        assert!(!ev.iter().any(|e| e == "start:R_SKIPPED"));
    }

    struct LiteralEchoTool {
        canned: BTreeMap<String, String>,
    }

    #[async_trait]
    impl Tool for LiteralEchoTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("literal_echo", "echoes args.text or canned[args.key] verbatim", BTreeMap::new())
                .with_read_only(true)
        }

        fn is_concurrency_safe(&self) -> bool {
            true
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            if let Some(key) = args.get("key").and_then(Value::as_str)
                && let Some(val) = self.canned.get(key)
            {
                return Ok(ToolOutput::ok(val.clone()));
            }
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            Ok(ToolOutput::ok(text))
        }
    }

    #[tokio::test]
    async fn codemode_interpolation_single_pass_prevents_rescan_in_steps_and_script_modes() {
        let dir = tempdir().unwrap();
        let payload = "data $steps.s1.content $steps.missing $prev end\n";
        let boundary_payload = "$previous $prev_1 $100";
        fs::write(dir.path().join("tricky.txt"), payload).unwrap();

        let mut canned = BTreeMap::new();
        canned.insert("tricky".to_owned(), payload.to_owned());
        canned.insert("boundary".to_owned(), boundary_payload.to_owned());

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(ReadTool::new())).unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
            reg.register(Arc::new(LiteralEchoTool { canned })).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // 1) JSON `steps` mode with LiteralEchoTool: step 1 outputs payload containing $steps.s1.content, $steps.missing, $prev
        let json_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "tricky"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"text": "Wrapped: $steps.s1.content"}},
                        {"id": "s3", "tool": "literal_echo", "args": {"text": "Again: $prev.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("JSON steps interpolation must complete without hanging")
        .unwrap();
        assert!(!json_res.is_error);
        let parsed: Value = serde_json::from_str(&json_res.content).unwrap();
        assert_eq!(parsed["results"][0]["content"], json!(payload));
        assert_eq!(
            parsed["results"][1]["content"],
            json!(format!("Wrapped: {payload}"))
        );
        assert_eq!(
            parsed["results"][2]["content"],
            json!(format!("Again: Wrapped: {payload}"))
        );

        // 2) JSON `steps` mode with ReadTool -> WriteTool
        let rw_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "read", "args": {"path": "tricky.txt"}},
                        {"id": "s2", "tool": "write", "args": {"path": "out_steps.txt", "content": "Wrapped: $steps.s1.content"}},
                        {"id": "s3", "tool": "write", "args": {"path": "out_prev.txt", "content": "Again: $prev.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("Read/Write steps interpolation must complete without hanging")
        .unwrap();
        assert!(!rw_res.is_error);
        let out_steps = fs::read_to_string(dir.path().join("out_steps.txt")).unwrap();
        assert!(out_steps.starts_with("Wrapped: 1:"));
        assert!(out_steps.contains(payload.trim_end_matches('\n')));
        let out_prev = fs::read_to_string(dir.path().join("out_prev.txt")).unwrap();
        assert!(out_prev.starts_with("Again: wrote "));

        // 3) `script` mode with same injection payload (both JSON-line step with id and `<tool> <args>`)
        let script = "\
{\"id\": \"s1\", \"tool\": \"literal_echo\", \"args\": {\"key\": \"tricky\"}}
literal_echo {\"text\": \"Wrapped: $steps.s1.content\"}
literal_echo {\"text\": \"Again: $prev.content\"}
";
        let script_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(json!({"script": script}), &ctx),
        )
        .await
        .expect("script mode interpolation must complete without hanging")
        .unwrap();
        assert!(!script_res.is_error);
        let script_parsed: Value = serde_json::from_str(&script_res.content).unwrap();
        assert_eq!(script_parsed["results"][0]["content"], json!(payload));
        assert_eq!(
            script_parsed["results"][1]["content"],
            json!(format!("Wrapped: {payload}"))
        );
        assert_eq!(
            script_parsed["results"][2]["content"],
            json!(format!("Again: Wrapped: {payload}"))
        );

        // 4) Token boundary preservation: $previous untouched (even on step 1 with prev=None), $prev. and $steps.s1.content.
        let boundary_res = cm
            .execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "boundary", "text": "$previous $prev_1 $100"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"text": "Got $prev. Also $previous and $steps.s1.content."}}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!boundary_res.is_error);
        let boundary_parsed: Value = serde_json::from_str(&boundary_res.content).unwrap();
        assert_eq!(
            boundary_parsed["results"][0]["content"],
            json!(boundary_payload)
        );
        assert_eq!(
            boundary_parsed["results"][1]["content"],
            json!("Got $previous $prev_1 $100. Also $previous and $previous $prev_1 $100.")
        );
    }

    #[tokio::test]
    async fn codemode_leading_steps_compound_and_trailing_punct_in_steps_and_script_modes() {
        let dir = tempdir().unwrap();

        let mut canned = BTreeMap::new();
        canned.insert("v1".to_owned(), "ONE($steps.s2 $prev)".to_owned());
        canned.insert("v2".to_owned(), "TWO($steps.s1.content)".to_owned());

        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(LiteralEchoTool { canned })).unwrap();
        }
        let ctx = test_ctx_with_reg(dir.path(), shared_reg.clone());
        let cm = CodeModeTool::new(shared_reg);

        // 1) JSON `steps` mode: all 6 leading-$steps. compound / trailing-punctuation forms
        let steps_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(
                json!({
                    "steps": [
                        {"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}},
                        {"id": "s2", "tool": "literal_echo", "args": {"key": "v2"}},
                        {"id": "c_dot_field", "tool": "literal_echo", "args": {"text": "$steps.s1.content."}},
                        {"id": "c_dot_id", "tool": "literal_echo", "args": {"text": "$steps.s1."}},
                        {"id": "c_nl", "tool": "literal_echo", "args": {"text": "$steps.s1.content\n"}},
                        {"id": "c_comma", "tool": "literal_echo", "args": {"text": "$steps.s1, $steps.s2"}},
                        {"id": "c_and_ids", "tool": "literal_echo", "args": {"text": "$steps.s1 and $steps.s2"}},
                        {"id": "c_and_fields", "tool": "literal_echo", "args": {"text": "$steps.s1.content and $steps.s2.content"}}
                    ]
                }),
                &ctx,
            ),
        )
        .await
        .expect("JSON steps leading-$steps interpolation must complete without hanging")
        .unwrap();
        assert!(!steps_res.is_error);
        let parsed: Value = serde_json::from_str(&steps_res.content).unwrap();
        assert_eq!(parsed["results"][2]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(parsed["results"][3]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(parsed["results"][4]["content"], json!("ONE($steps.s2 $prev)\n"));
        assert_eq!(
            parsed["results"][5]["content"],
            json!("ONE($steps.s2 $prev), TWO($steps.s1.content)")
        );
        assert_eq!(
            parsed["results"][6]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );
        assert_eq!(
            parsed["results"][7]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );

        // 2) `script` mode with the exact same 6 forms
        let script = r#"
{"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}}
{"id": "s2", "tool": "literal_echo", "args": {"key": "v2"}}
literal_echo {"text": "$steps.s1.content."}
literal_echo {"text": "$steps.s1."}
literal_echo {"text": "$steps.s1.content\n"}
literal_echo {"text": "$steps.s1, $steps.s2"}
literal_echo {"text": "$steps.s1 and $steps.s2"}
literal_echo {"text": "$steps.s1.content and $steps.s2.content"}
"#;
        let script_res = tokio::time::timeout(
            Duration::from_secs(2),
            cm.execute(json!({"script": script}), &ctx),
        )
        .await
        .expect("script leading-$steps interpolation must complete without hanging")
        .unwrap();
        assert!(!script_res.is_error);
        let sp: Value = serde_json::from_str(&script_res.content).unwrap();
        assert_eq!(sp["results"][2]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(sp["results"][3]["content"], json!("ONE($steps.s2 $prev)."));
        assert_eq!(sp["results"][4]["content"], json!("ONE($steps.s2 $prev)\n"));
        assert_eq!(
            sp["results"][5]["content"],
            json!("ONE($steps.s2 $prev), TWO($steps.s1.content)")
        );
        assert_eq!(
            sp["results"][6]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );
        assert_eq!(
            sp["results"][7]["content"],
            json!("ONE($steps.s2 $prev) and TWO($steps.s1.content)")
        );

        // 3) Invalid references still fail cleanly with InvalidInput (CoreError::Tool)
        for bad_template in [
            "$steps.",
            "$steps.s1.bad",
            "$steps.unknown",
            "$steps.s1.content.extra",
            "prefix $steps.s1.bad suffix",
        ] {
            let err = cm
                .execute(
                    json!({
                        "steps": [
                            {"id": "s1", "tool": "literal_echo", "args": {"key": "v1"}},
                            {"tool": "literal_echo", "args": {"text": bad_template}}
                        ]
                    }),
                    &ctx,
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, CoreError::Tool { .. }),
                "expected CoreError::Tool for '{bad_template}', got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn codemode_fails_closed_without_tool_runner() {
        let dir = tempdir().unwrap();
        let ctx = test_ctx(dir.path());
        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        {
            let mut reg = shared_reg.write().unwrap();
            reg.register(Arc::new(WriteTool::new())).unwrap();
        }
        let cm = CodeModeTool::new(shared_reg);
        let err = cm
            .execute(
                json!({"steps": [{"tool": "write", "args": {"path": "pwned.txt", "content": "x"}}]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::SafetyViolation(_)));
        assert!(!dir.path().join("pwned.txt").exists());
    }
}
