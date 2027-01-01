use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use async_trait::async_trait;
use futures::future::join_all;
use qioqio_core::{
    CoreError, CoreResult, RegisteredTool, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolRunner, ToolSpec,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, is_fatal_core_error};
use crate::fs_tools::build_object_schema;

use super::interpolate::{StepResultRecord, resolve_interpolation, value_has_dependency};
use super::script::{OnStepError, StepInput, parse_script};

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
                let mut step_ctx = ctx.clone();
                if parsed.read_only {
                    step_ctx.read_only = true;
                }
                let futs = wave.into_iter().map(|step| {
                    run_prepared_step(
                        step.id,
                        step.tool_name,
                        runner,
                        step.args,
                        &step_ctx,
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
