use std::collections::BTreeMap;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Instant;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Tool, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use serde_json::{Value, json};

use super::plugin::DeferredToolsConfig;

pub struct CodeModeBatchTool {
    pub(super) config: DeferredToolsConfig,
    pub(super) fallback_registry: Option<Arc<StdRwLock<ToolRegistry>>>,
}

fn code_mode_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "steps": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "tool": { "type": "string" },
                        "args": { "type": "object" }
                    },
                    "required": ["tool", "args"]
                }
            },
            "stop_on_error": { "type": "boolean" },
            "max_step_output_chars": { "type": "integer", "minimum": 64 }
        }),
    );
    map.insert("required".to_owned(), json!(["steps"]));
    map
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...[truncated]")
    } else {
        collected
    }
}

fn interpolate_value(
    val: &Value,
    prev_content: &str,
    step_outputs: &BTreeMap<String, String>,
) -> Value {
    match val {
        Value::String(s) => {
            let mut out = s.replace("${prev.content}", prev_content);
            for (id, content) in step_outputs {
                let placeholder = format!("${{steps.{id}.content}}");
                if out.contains(&placeholder) {
                    out = out.replace(&placeholder, content);
                }
            }
            Value::String(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| interpolate_value(v, prev_content, step_outputs))
                .collect(),
        ),
        Value::Object(map) => {
            let mut new_map = serde_json::Map::new();
            for (k, v) in map {
                new_map.insert(k.clone(), interpolate_value(v, prev_content, step_outputs));
            }
            Value::Object(new_map)
        }
        other => other.clone(),
    }
}

pub(super) async fn execute_code_mode_batch<'a, F>(
    args: &Value,
    config: &DeferredToolsConfig,
    invoke: F,
) -> CoreResult<ToolOutput>
where
    F: Fn(ToolCallSpec) -> qioqio_core::BoxFuture<'a, CoreResult<ToolOutput>>,
{
    let steps = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| CoreError::tool("code_mode_batch", "missing required array 'steps'"))?;

    if steps.is_empty() {
        return Ok(ToolOutput::err("'steps' must contain at least 1 step"));
    }
    if steps.len() > config.max_batch_steps {
        return Ok(ToolOutput::err(format!(
            "batch step count {} exceeds max_batch_steps ({})",
            steps.len(),
            config.max_batch_steps
        )));
    }

    let stop_on_error = args
        .get("stop_on_error")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let max_step_output_chars = args
        .get("max_step_output_chars")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(config.default_step_output_chars)
        .max(64);

    let mut step_outputs: BTreeMap<String, String> = BTreeMap::new();
    let mut prev_content = String::new();
    let mut records = Vec::with_capacity(steps.len());
    let mut any_error = false;

    for (idx, step) in steps.iter().enumerate() {
        let step_id = step
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step_{idx}"));
        let tool_name = step
            .get("tool")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::tool("code_mode_batch", format!("step '{step_id}' missing 'tool'"))
            })?;

        if tool_name == "code_mode_batch" || tool_name == "code_mode" {
            return Ok(ToolOutput::err(
                "nested 'code_mode_batch' / 'code_mode' self-recursion is forbidden",
            ));
        }

        let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
        let interpolated = interpolate_value(&raw_args, &prev_content, &step_outputs);

        let sub_call = ToolCallSpec::new(
            qioqio_core::ToolCallId::new(),
            tool_name.to_owned(),
            interpolated,
        );
        let started = Instant::now();
        let output = match invoke(sub_call).await {
            Ok(out) => out,
            Err(err)
                if matches!(
                    err,
                    CoreError::Cancelled
                        | CoreError::SafetyViolation(_)
                        | CoreError::BudgetExceeded(_)
                        | CoreError::HookBlocked { .. }
                ) =>
            {
                return Err(err);
            }
            Err(err) => ToolOutput::err(err.to_string()),
        };
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        prev_content = output.content.clone();
        step_outputs.insert(step_id.clone(), output.content.clone());

        if output.is_error {
            any_error = true;
        }

        records.push(json!({
            "step_id": step_id,
            "tool": tool_name,
            "is_error": output.is_error,
            "duration_ms": duration_ms,
            "output_preview": truncate_chars(&output.content, max_step_output_chars),
            "offloaded_path": output.offloaded_path,
        }));

        if output.is_error && stop_on_error {
            break;
        }
    }

    let summary = json!({
        "executed_steps": records.len(),
        "total_steps": steps.len(),
        "any_error": any_error,
        "results": records,
    });
    let text = serde_json::to_string_pretty(&summary)?;
    let out = if any_error {
        ToolOutput::err(text)
    } else {
        ToolOutput::ok(text)
    };
    Ok(out
        .with_metadata("executed_steps", json!(records.len()))
        .with_metadata("any_error", json!(any_error)))
}

#[async_trait]
impl Tool for CodeModeBatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "code_mode_batch",
            "Executes a sequential local batch pipeline of tool calls with ${prev.content}/${steps.<id>.content} interpolation.",
            code_mode_schema(),
        )
        .with_read_only(false)
        .with_tags(vec!["batch".to_owned(), "codemode".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(runner) = ctx.tool_runner.clone() else {
            let _ = &self.fallback_registry;
            return Err(CoreError::SafetyViolation(
                "code_mode_batch requires a policy-guarded ToolRunner (PluginManager chain)"
                    .to_owned(),
            ));
        };
        execute_code_mode_batch(&args, &self.config, move |sub_call| {
            let runner = Arc::clone(&runner);
            let ctx_clone = ctx.clone();
            Box::pin(async move { runner.run_tool(sub_call, &ctx_clone).await })
        })
        .await
    }
}
