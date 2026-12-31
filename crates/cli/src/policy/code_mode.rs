use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, RwLock, Weak};
use std::time::Instant;

use async_trait::async_trait;
use qioqio_core::{
    BlackboardStore, CoreError, CoreResult, EventEnvelope, EventPayload, ExecutorKind, HookStage,
    PluginContext, PluginManager, SessionState, Tool, ToolCallId, ToolCallSpec, ToolContext,
    ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_tools::CodeModeConfig;
use serde_json::{Value, json};

use super::code_mode_interp::{
    CodeModeOnStepError, PolicyCodeModeArgs, PolicyStepResultRecord, PreparedPolicyStep,
    StepDispatchOutcome, cm_join_all_borrowed, cm_resolve_interpolation, cm_value_has_dependency,
    parse_codemode_script,
};
use super::runtime_policy::ActivePluginContexts;

tokio::task_local! {
    static POLICY_CODEMODE_DEPTH: usize;
}

/// Replaces `CodeModeTool` in `crates/cli` so BOTH `steps` and `script` pipelines dispatch every
/// sub-call through the full `PluginManager::dispatch_tool_call` chain (`M10 SafetyGuardPlugin`,
/// `RuntimePolicyPlugin` `visible_tools` / `visible_tool_mask`, `M07`, `M12`, etc.) and record
/// `HookDecision` blocks via `session`.
pub struct PolicyGuardedCodeModeTool {
    spec_template: ToolSpec,
    plugin_manager: Weak<PluginManager>,
    registry: Arc<RwLock<ToolRegistry>>,
    session: Arc<dyn SessionState>,
    blackboard: Arc<dyn BlackboardStore>,
    active_contexts: ActivePluginContexts,
    default_role: String,
    config: CodeModeConfig,
}

impl PolicyGuardedCodeModeTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        plugin_manager: Weak<PluginManager>,
        registry: Arc<RwLock<ToolRegistry>>,
        session: Arc<dyn SessionState>,
        blackboard: Arc<dyn BlackboardStore>,
        active_contexts: ActivePluginContexts,
        default_role: String,
        config: CodeModeConfig,
    ) -> Self {
        let spec_template =
            qioqio_tools::CodeModeTool::with_config(Arc::clone(&registry), config).spec();
        Self {
            spec_template,
            plugin_manager,
            registry,
            session,
            blackboard,
            active_contexts,
            default_role,
            config,
        }
    }

    pub(in crate::policy) fn resolve_plugin_context(&self, tool_ctx: &ToolContext) -> PluginContext {
        let cached = self
            .active_contexts
            .read()
            .ok()
            .and_then(|guard| {
                let key = (
                    tool_ctx.session_id.clone(),
                    tool_ctx.agent_id.as_str().to_owned(),
                );
                guard.get(&key).cloned()
            });

        match cached {
            Some(mut ctx) => {
                ctx.work_dir = tool_ctx.work_dir.clone();
                ctx.sandbox_handle = tool_ctx.sandbox_handle.clone();
                if ctx.sandbox.is_none() {
                    ctx.sandbox = tool_ctx.sandbox.clone();
                }
                ctx
            }
            None => {
                let mut metadata = BTreeMap::new();
                metadata.insert("role".to_owned(), json!(self.default_role));
                PluginContext {
                    session_id: tool_ctx.session_id.clone(),
                    agent_id: tool_ctx.agent_id.clone(),
                    executor_kind: ExecutorKind::Native,
                    workspace_root: tool_ctx.workspace_root.clone(),
                    work_dir: tool_ctx.work_dir.clone(),
                    session: Arc::clone(&self.session),
                    event_log: self.session.event_log(),
                    blackboard: Arc::clone(&self.blackboard),
                    sandbox: tool_ctx.sandbox.clone(),
                    sandbox_handle: tool_ctx.sandbox_handle.clone(),
                    metadata,
                }
            }
        }
    }

    async fn run_guarded_step(
        &self,
        id: String,
        tool_name: String,
        args: Value,
        tool_ctx: &ToolContext,
        plugin_ctx: &PluginContext,
    ) -> StepDispatchOutcome {
        let start = Instant::now();
        let elapsed_ms = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        let Some(pm) = self.plugin_manager.upgrade() else {
            return StepDispatchOutcome::Fatal(CoreError::InvalidState(
                "plugin manager dropped during code_mode execution".to_owned(),
            ));
        };

        let sub_call = ToolCallSpec::new(ToolCallId::new(), tool_name.clone(), args);
        let registry = Arc::clone(&self.registry);
        let res = pm
            .dispatch_tool_call(plugin_ctx, tool_ctx, sub_call, move |c| {
                let reg = Arc::clone(&registry);
                Box::pin(async move {
                    let tool_opt = {
                        let guard = reg.read().map_err(|_| {
                            CoreError::InvalidState("tool registry lock poisoned".to_owned())
                        })?;
                        guard.get(&c.name)
                    };
                    match tool_opt {
                        Some(tool) => tool.execute(c.arguments, tool_ctx).await,
                        None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
                    }
                })
            })
            .await;

        match res {
            Ok(output) => {
                let rec = PolicyStepResultRecord {
                    id,
                    tool: tool_name,
                    is_error: output.is_error,
                    duration_ms: elapsed_ms(),
                    content: output.content,
                };
                if rec.is_error
                    && output
                        .metadata
                        .get("policy_blocked")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    StepDispatchOutcome::PolicyBlocked(rec)
                } else {
                    StepDispatchOutcome::Completed(rec)
                }
            }
            Err(err @ CoreError::Cancelled) | Err(err @ CoreError::BudgetExceeded(_)) => {
                StepDispatchOutcome::Fatal(err)
            }
            Err(err @ CoreError::SafetyViolation(_)) => {
                let reason = err.to_string();
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage: HookStage::WrapToolCall,
                            plugin_id: "m10_safety_guard".to_owned(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                StepDispatchOutcome::PolicyBlocked(PolicyStepResultRecord {
                    id,
                    tool: tool_name,
                    is_error: true,
                    duration_ms: elapsed_ms(),
                    content: reason,
                })
            }
            Err(CoreError::HookBlocked {
                stage,
                plugin_id,
                reason,
            }) => {
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        tool_ctx.agent_id.clone(),
                        ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage,
                            plugin_id: plugin_id.clone(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await;
                StepDispatchOutcome::PolicyBlocked(PolicyStepResultRecord {
                    id,
                    tool: tool_name,
                    is_error: true,
                    duration_ms: elapsed_ms(),
                    content: format!("blocked at {stage:?} by '{plugin_id}': {reason}"),
                })
            }
            Err(err) => StepDispatchOutcome::Completed(PolicyStepResultRecord {
                id,
                tool: tool_name,
                is_error: true,
                duration_ms: elapsed_ms(),
                content: err.to_string(),
            }),
        }
    }

    async fn execute_inner(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let parsed: PolicyCodeModeArgs = serde_json::from_value(args)
            .map_err(|e| CoreError::tool("code_mode", e.to_string()))?;

        let raw_steps = match (parsed.steps, parsed.script) {
            (Some(s), None) => s,
            (None, Some(script)) => parse_codemode_script(&script)?,
            (Some(_), Some(_)) => {
                return Err(CoreError::tool(
                    "code_mode",
                    "provide either 'steps' or 'script', not both",
                ));
            }
            (None, None) => {
                return Err(CoreError::tool(
                    "code_mode",
                    "one of 'steps' or 'script' is required",
                ));
            }
        };

        if raw_steps.is_empty() {
            return Err(CoreError::tool(
                "code_mode",
                "pipeline must contain at least one step",
            ));
        }

        if parsed.max_steps == Some(0) {
            return Err(CoreError::tool("code_mode", "max_steps must be >= 1"));
        }

        let effective_max = parsed
            .max_steps
            .unwrap_or(self.config.default_max_steps)
            .min(self.config.hard_max_steps);
        if raw_steps.len() > effective_max {
            return Err(CoreError::tool(
                "code_mode",
                format!(
                    "step limit exceeded: requested {} steps, max {}",
                    raw_steps.len(),
                    effective_max
                ),
            ));
        }

        // Pre-flight validation and tool metadata snapshot (drop RwLock before awaiting).
        let mut prepared = Vec::with_capacity(raw_steps.len());
        {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            for (idx, step) in raw_steps.into_iter().enumerate() {
                if step.tool == "code_mode" || step.tool == "code_mode_batch" {
                    return Err(CoreError::tool(
                        "code_mode",
                        format!(
                            "nested '{}' recursion is forbidden (max_depth={})",
                            step.tool, self.config.max_recursion_depth
                        ),
                    ));
                }
                let reg_tool = guard
                    .get_registered(&step.tool)
                    .ok_or_else(|| CoreError::NotFound(format!("code_mode: {}", step.tool)))?;

                if !reg_tool.spec.read_only {
                    if ctx.read_only {
                        return Err(CoreError::SafetyViolation(format!(
                            "tool 'code_mode' attempted 'execute write tool \"{}\"' in read-only context",
                            step.tool
                        )));
                    }
                    if parsed.read_only {
                        return Err(CoreError::tool(
                            "code_mode",
                            format!(
                                "step '{}' invokes non-read-only tool '{}' while read_only=true",
                                idx + 1,
                                step.tool
                            ),
                        ));
                    }
                }

                let normalized_args = if step.args.is_null() {
                    json!({})
                } else {
                    step.args
                };
                let has_dependency = cm_value_has_dependency(&normalized_args);
                let id = step.id.unwrap_or_else(|| format!("step_{}", idx + 1));

                prepared.push(PreparedPolicyStep {
                    id,
                    tool_name: step.tool,
                    is_concurrency_safe: reg_tool.tool.is_concurrency_safe(),
                    args: normalized_args,
                    on_error: step.on_error,
                    has_dependency,
                });
            }
        }

        let plugin_ctx = self.resolve_plugin_context(ctx);
        let mut results: Vec<PolicyStepResultRecord> = Vec::with_capacity(prepared.len());
        let mut by_id: BTreeMap<String, PolicyStepResultRecord> = BTreeMap::new();
        let mut prev: Option<PolicyStepResultRecord> = None;
        let mut aborted = false;

        let mut iter = prepared.into_iter().peekable();
        while let Some(peeked) = iter.peek() {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            let is_wave_eligible = peeked.is_concurrency_safe && !peeked.has_dependency;
            if !is_wave_eligible {
                let step = iter.next().expect("peeked step exists");
                let resolved_args = if step.has_dependency {
                    cm_resolve_interpolation(&step.args, prev.as_ref(), &by_id)?
                } else {
                    step.args
                };
                match self
                    .run_guarded_step(step.id, step.tool_name, resolved_args, ctx, &plugin_ctx)
                    .await
                {
                    StepDispatchOutcome::Fatal(err) => return Err(err),
                    StepDispatchOutcome::PolicyBlocked(rec) => {
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        aborted = true;
                        break;
                    }
                    StepDispatchOutcome::Completed(rec) => {
                        let failed_abort =
                            rec.is_error && step.on_error == CodeModeOnStepError::Abort;
                        prev = Some(rec.clone());
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        if failed_abort {
                            aborted = true;
                            break;
                        }
                    }
                }
                continue;
            }

            let mut wave = Vec::new();
            while let Some(next) = iter.peek() {
                if next.is_concurrency_safe && !next.has_dependency {
                    wave.push(iter.next().expect("peeked step exists"));
                } else {
                    break;
                }
            }

            if wave.len() == 1 {
                let step = wave.pop().expect("wave len == 1");
                match self
                    .run_guarded_step(step.id, step.tool_name, step.args, ctx, &plugin_ctx)
                    .await
                {
                    StepDispatchOutcome::Fatal(err) => return Err(err),
                    StepDispatchOutcome::PolicyBlocked(rec) => {
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        aborted = true;
                        break;
                    }
                    StepDispatchOutcome::Completed(rec) => {
                        let failed_abort =
                            rec.is_error && step.on_error == CodeModeOnStepError::Abort;
                        prev = Some(rec.clone());
                        by_id.insert(rec.id.clone(), rec.clone());
                        results.push(rec);
                        if failed_abort {
                            aborted = true;
                            break;
                        }
                    }
                }
            } else {
                let on_errors: Vec<CodeModeOnStepError> = wave.iter().map(|s| s.on_error).collect();
                let futs: Vec<Pin<Box<dyn Future<Output = StepDispatchOutcome> + Send + '_>>> =
                    wave.into_iter()
                        .map(|step| {
                            Box::pin(self.run_guarded_step(
                                step.id,
                                step.tool_name,
                                step.args,
                                ctx,
                                &plugin_ctx,
                            ))
                                as Pin<Box<dyn Future<Output = StepDispatchOutcome> + Send + '_>>
                        })
                        .collect();
                let wave_res = cm_join_all_borrowed(futs).await;
                let mut should_abort = false;
                for (outcome, on_err) in wave_res.into_iter().zip(on_errors) {
                    match outcome {
                        StepDispatchOutcome::Fatal(err) => return Err(err),
                        StepDispatchOutcome::PolicyBlocked(rec) => {
                            should_abort = true;
                            prev = Some(rec.clone());
                            by_id.insert(rec.id.clone(), rec.clone());
                            results.push(rec);
                        }
                        StepDispatchOutcome::Completed(rec) => {
                            if rec.is_error && on_err == CodeModeOnStepError::Abort {
                                should_abort = true;
                            }
                            prev = Some(rec.clone());
                            by_id.insert(rec.id.clone(), rec.clone());
                            results.push(rec);
                        }
                    }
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
impl Tool for PolicyGuardedCodeModeTool {
    fn spec(&self) -> ToolSpec {
        self.spec_template.clone()
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let depth = POLICY_CODEMODE_DEPTH.try_with(|d| *d).unwrap_or(0);
        if depth >= self.config.max_recursion_depth {
            return Err(CoreError::tool(
                "code_mode",
                format!(
                    "recursion limit exceeded: depth {depth} >= max {}",
                    self.config.max_recursion_depth
                ),
            ));
        }
        POLICY_CODEMODE_DEPTH
            .scope(depth + 1, self.execute_inner(args, ctx))
            .await
    }
}
