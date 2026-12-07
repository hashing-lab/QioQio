use super::*;
use crate::blackboard::InMemoryBlackboardStore;
use crate::event::{EventLog, InMemoryEventLog};
use crate::model::{FinishReason, LlmResponse};
use crate::plugin::{HarnessPlugin, ModelCallNext, PluginContext, ToolCallNext};
use crate::session::{DefaultSessionState, FollowUpTask, SteeringMessage};
use crate::tool::Tool;
use crate::types::{AgentId, BudgetLimits, Durability, PluginMetadata, SessionId, TaskId};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

struct ScriptedMockLlm {
    responses: Mutex<VecDeque<LlmResponse>>,
    recorded_requests: Mutex<Vec<LlmRequest>>,
}

impl ScriptedMockLlm {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            recorded_requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.recorded_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedMockLlm {
    fn provider_id(&self) -> &str {
        "scripted-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.recorded_requests.lock().unwrap().push(request);
        let mut guard = self.responses.lock().unwrap();
        if let Some(resp) = guard.pop_front() {
            Ok(resp)
        } else {
            Ok(LlmResponse {
                model: "mock".to_owned(),
                content: "done".to_owned(),
                reasoning_content: None,
                tool_calls: vec![],
                usage: TokenUsage {
                    input_tokens: 5,
                    output_tokens: 5,
                    ..Default::default()
                },
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }
}

fn text_resp(text: &str) -> LlmResponse {
    LlmResponse {
        model: "mock".to_owned(),
        content: text.to_owned(),
        reasoning_content: None,
        tool_calls: vec![],
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        },
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

fn tool_resp(calls: Vec<ToolCallSpec>) -> LlmResponse {
    LlmResponse {
        model: "mock".to_owned(),
        content: String::new(),
        reasoning_content: None,
        tool_calls: calls,
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        },
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }
}

fn make_ctx(session: Arc<dyn SessionState>) -> ExecutionContext {
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("agent-1"),
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        event_log: session.event_log(),
        session,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    }
}

fn make_task(prompt: &str, budget: BudgetLimits) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt: prompt.to_owned(),
        role: "developer".to_owned(),
        static_system_prefix: "FROZEN_PREFIX".to_owned(),
        model: "mock".to_owned(),
        budget,
        metadata: BTreeMap::new(),
    }
}

struct SimpleTool {
    name: String,
    safe: bool,
}

#[async_trait]
impl Tool for SimpleTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(&self.name, "simple", BTreeMap::new())
    }

    fn is_concurrency_safe(&self) -> bool {
        self.safe
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::ok(format!("ran:{}", self.name)))
    }
}

mod compaction;
mod hooks_and_steering;
mod streaming_and_budgets;
