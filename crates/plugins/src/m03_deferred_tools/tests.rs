use super::*;
use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BudgetLimits, CoreResult, DefaultSessionState, EventLog, ExecutionContext,
    FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginManager, SessionId, SessionState, TokenUsage, Tool,
    ToolCallId, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock as StdRwLock};

use super::code_mode::execute_code_mode_batch;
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
