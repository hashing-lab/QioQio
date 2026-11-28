use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Instant;

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreError, CoreResult, Durability, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionId, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec, canonicalize_json_value,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;

pub const PLUGIN_ID: &str = "m03_deferred_tools";

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredToolsConfig {
    pub default_search_limit: usize,
    pub max_search_limit: usize,
    pub max_batch_steps: usize,
    pub default_step_output_chars: usize,
    #[serde(default = "default_true")]
    pub enable_codemode: bool,
}

impl Default for DeferredToolsConfig {
    fn default() -> Self {
        Self {
            default_search_limit: 8,
            max_search_limit: 32,
            max_batch_steps: 16,
            default_step_output_chars: 2_000,
            enable_codemode: true,
        }
    }
}

#[derive(Default)]
struct DeferredToolState {
    catalog: Vec<ToolSpec>,
    activated_by_session: BTreeMap<SessionId, BTreeSet<String>>,
}

pub struct DeferredToolsPlugin {
    meta: PluginMetadata,
    config: DeferredToolsConfig,
    state: Arc<RwLock<DeferredToolState>>,
    fallback_registry: Option<Arc<StdRwLock<ToolRegistry>>>,
}

impl DeferredToolsPlugin {
    pub fn new(config: DeferredToolsConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "deferred_tools".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Deferred tool catalog indexing, visible_tool_mask expansion via tool_search, and CodeMode batch aggregation.".to_owned(),
            },
            config,
            state: Arc::new(RwLock::new(DeferredToolState::default())),
            fallback_registry: None,
        }
    }

    pub fn with_tool_registry(mut self, registry: Arc<StdRwLock<ToolRegistry>>) -> Self {
        self.fallback_registry = Some(registry);
        self
    }

    pub async fn seed_catalog(&self, specs: Vec<ToolSpec>) {
        self.state.write().await.catalog = specs;
    }

    pub fn config(&self) -> &DeferredToolsConfig {
        &self.config
    }
}

impl Default for DeferredToolsPlugin {
    fn default() -> Self {
        Self::new(DeferredToolsConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for DeferredToolsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(ToolSearchTool {
            config: self.config.clone(),
            state: Arc::clone(&self.state),
        })];
        if self.config.enable_codemode {
            tools.push(Arc::new(CodeModeBatchTool {
                config: self.config.clone(),
                fallback_registry: self.fallback_registry.clone(),
            }));
        }
        tools
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let mut guard = self.state.write().await;
        guard
            .activated_by_session
            .entry(ctx.session_id.clone())
            .or_default();
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mut guard = self.state.write().await;
        guard.catalog = model_ctx.tools.to_vec();

        let activated = guard.activated_by_session.get(&ctx.session_id).cloned();
        let has_deferred = model_ctx.tools.iter().any(|t| t.deferred);
        let has_activated = activated.as_ref().is_some_and(|s| !s.is_empty());

        if has_deferred || has_activated {
            let available_names: BTreeSet<String> =
                model_ctx.tools.iter().map(|t| t.name.clone()).collect();
            match model_ctx.visible_tool_mask {
                None => {
                    let mut mask: BTreeSet<String> = model_ctx
                        .tools
                        .iter()
                        .filter(|t| !t.deferred)
                        .map(|t| t.name.clone())
                        .collect();
                    if let Some(act) = activated {
                        for name in act {
                            if available_names.contains(&name) {
                                mask.insert(name);
                            }
                        }
                    }
                    *model_ctx.visible_tool_mask = Some(mask);
                }
                Some(mask) => {
                    if let Some(act) = activated {
                        for name in act {
                            if available_names.contains(&name) {
                                mask.insert(name);
                            }
                        }
                    }
                }
            }
        }

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name != "code_mode_batch" {
            return next.call(call).await;
        }
        if let Some(runner) = tool_ctx.tool_runner.clone() {
            let ctx_owned = tool_ctx.clone();
            execute_code_mode_batch(&call.arguments, &self.config, move |sub_call| {
                let runner = Arc::clone(&runner);
                let ctx_c = ctx_owned.clone();
                Box::pin(async move { runner.run_tool(sub_call, &ctx_c).await })
            })
            .await
        } else {
            execute_code_mode_batch(&call.arguments, &self.config, |sub_call| {
                let next_clone = next.clone();
                Box::pin(async move { next_clone.call(sub_call).await })
            })
            .await
        }
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let mut guard = self.state.write().await;
        guard.activated_by_session.remove(&ctx.session_id);
        Ok(())
    }
}

pub struct ToolSearchTool {
    config: DeferredToolsConfig,
    state: Arc<RwLock<DeferredToolState>>,
}

fn tool_search_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "query": { "type": "string", "description": "Keyword search query across deferred tool names, descriptions, and tags" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 32 },
            "activate": { "type": "boolean", "description": "Whether to activate matched deferred tools in visible_tool_mask (default: true)" }
        }),
    );
    map.insert("required".to_owned(), json!(["query"]));
    map
}

#[async_trait]
impl Tool for ToolSearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "tool_search",
            "Searches deferred tools by keyword and activates matched tools in visible_tool_mask without mutating static_system_prefix.",
            tool_search_schema(),
        )
        .with_read_only(true)
        .with_tags(vec![
            "tools".to_owned(),
            "search".to_owned(),
            "deferred".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("tool_search", "missing required string 'query'"))?;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.config.default_search_limit)
            .clamp(1, self.config.max_search_limit.max(1));
        let activate = args
            .get("activate")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty())
            .collect();

        let mut guard = self.state.write().await;
        let matches: Vec<ToolSpec> = guard
            .catalog
            .iter()
            .filter(|spec| spec.deferred)
            .filter(|spec| {
                if tokens.is_empty() {
                    return true;
                }
                let name_l = spec.name.to_lowercase();
                let desc_l = spec.description.to_lowercase();
                let tags_l: Vec<String> = spec.tags.iter().map(|t| t.to_lowercase()).collect();
                tokens.iter().all(|tok| {
                    name_l.contains(tok)
                        || desc_l.contains(tok)
                        || tags_l.iter().any(|tg| tg.contains(tok))
                })
            })
            .take(limit)
            .cloned()
            .collect();

        let mut activated = Vec::new();
        if activate {
            let session_set = guard
                .activated_by_session
                .entry(ctx.session_id.clone())
                .or_default();
            for spec in &matches {
                session_set.insert(spec.name.clone());
                activated.push(spec.name.clone());
            }
        }

        let summary_items: Vec<Value> = matches
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "read_only": s.read_only,
                    "tags": s.tags,
                    "parameters_schema": canonicalize_json_value(&json!(s.parameters_schema)),
                })
            })
            .collect();

        let payload = json!({
            "query": query,
            "count": summary_items.len(),
            "activated": activated,
            "tools": summary_items,
        });

        Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
            .with_metadata("activated_count", json!(activated.len()))
            .with_metadata("activated", json!(activated)))
    }
}

pub struct CodeModeBatchTool {
    config: DeferredToolsConfig,
    fallback_registry: Option<Arc<StdRwLock<ToolRegistry>>>,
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

async fn execute_code_mode_batch<'a, F>(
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

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use qioqio_core::{
        AgentId, AgentTask, BudgetLimits, DefaultSessionState, EventLog, ExecutionContext,
        FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
        LlmRequest, LlmResponse, PluginManager, SessionId, SessionState, TokenUsage, ToolCallId,
    };
    use std::sync::Mutex;

    struct DummyTool {
        spec: ToolSpec,
        fail: bool,
    }

    #[async_trait]
    impl Tool for DummyTool {
        fn spec(&self) -> ToolSpec {
            self.spec.clone()
        }

        fn is_concurrency_safe(&self) -> bool {
            true
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            if self.fail {
                return Ok(ToolOutput::err("boom"));
            }
            let input = args.get("input").and_then(Value::as_str).unwrap_or("");
            Ok(ToolOutput::ok(format!("{}:{input}", self.spec.name)))
        }
    }

    struct DeferredFlowLlm {
        requests: Mutex<Vec<LlmRequest>>,
    }

    #[async_trait]
    impl LlmProvider for DeferredFlowLlm {
        fn provider_id(&self) -> &str {
            "deferred-mock"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let turn = {
                let mut g = self.requests.lock().unwrap();
                g.push(request.clone());
                g.len()
            };
            match turn {
                1 => Ok(LlmResponse {
                    model: request.model,
                    content: "searching tools".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("t1"),
                        "tool_search",
                        json!({"query": "nmap"}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                }),
                2 => Ok(LlmResponse {
                    model: request.model,
                    content: "running batch".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("t2"),
                        "code_mode_batch",
                        json!({
                            "steps": [
                                {"id": "s1", "tool": "echo_tool", "args": {"input": "alpha"}},
                                {"id": "s2", "tool": "mcp_scan", "args": {"input": "${steps.s1.content}"}}
                            ]
                        }),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                }),
                _ => Ok(LlmResponse {
                    model: request.model,
                    content: "complete".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                }),
            }
        }
    }

    #[tokio::test]
    async fn m03_tool_search_mask_expansion_preserves_prefix_hash_and_codemode_batch() {
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(DummyTool {
            spec: ToolSpec::new("echo_tool", "Echoes input", BTreeMap::new()).with_read_only(true),
            fail: false,
        }))
        .unwrap();
        reg.register_builtin(Arc::new(DummyTool {
            spec: ToolSpec::new("mcp_scan", "Network scanner", BTreeMap::new())
                .with_deferred(true)
                .with_tags(vec!["nmap".to_owned(), "pentest".to_owned()]),
            fail: false,
        }))
        .unwrap();
        reg.register_builtin(Arc::new(DummyTool {
            spec: ToolSpec::new("fail_tool", "Fails", BTreeMap::new()),
            fail: true,
        }))
        .unwrap();

        let plugin = Arc::new(DeferredToolsPlugin::default());
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin, &mut reg).unwrap();

        let llm = Arc::new(DeferredFlowLlm {
            requests: Mutex::new(Vec::new()),
        });
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: std::path::PathBuf::from("."),
            work_dir: std::path::PathBuf::from("."),
            session,
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };

        let task = AgentTask {
            task_id: qioqio_core::TaskId::new(),
            prompt: "Scan".to_owned(),
            role: "dev".to_owned(),
            static_system_prefix: "STATIC".to_owned(),
            model: "mock".to_owned(),
            budget: BudgetLimits::default(),
            metadata: BTreeMap::new(),
        };

        let outcome = engine.run(task, &ctx).await.unwrap();
        assert!(outcome.verified);

        let reqs = llm.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 3);
        // Turn 0 hides deferred mcp_scan
        let turn0_tools: Vec<&str> = reqs[0]
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert!(!turn0_tools.contains(&"mcp_scan"));
        assert!(turn0_tools.contains(&"tool_search"));
        assert!(turn0_tools.contains(&"code_mode_batch"));

        // Turn 1 reveals mcp_scan with identical prefix_hash!
        let turn1_tools: Vec<&str> = reqs[1]
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert!(turn1_tools.contains(&"mcp_scan"));
        assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());

        // Verify batch interpolation output in EventLog ToolResult
        let events = log.all_events().await.unwrap();
        let batch_res = events
            .iter()
            .find_map(|e| match &e.payload {
                qioqio_core::EventPayload::ToolResult {
                    tool_name, output, ..
                } if tool_name == "code_mode_batch" => Some(output.clone()),
                _ => None,
            })
            .unwrap();
        assert!(!batch_res.is_error);
        assert!(batch_res.content.contains("mcp_scan:echo_tool:alpha"));

        // Verify recursion rejection & stop_on_error directly
        let cfg = DeferredToolsConfig::default();
        let rec_out = execute_code_mode_batch(
            &json!({"steps": [{"tool": "code_mode_batch", "args": {}}]}),
            &cfg,
            |_| Box::pin(async { Ok(ToolOutput::ok("unused")) }),
        )
        .await
        .unwrap();
        assert!(rec_out.is_error);
        assert!(rec_out.content.contains("self-recursion"));
    }
}
