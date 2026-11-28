use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, BlackboardStore, CoreError, CoreResult, DefaultSessionState, EventLog,
    ExecutionContext, ExecutorKind, ExecutorRegistry, InMemoryEventLog, SessionState, Tool,
    ToolContext, ToolOutput, ToolSpec,
};
use qioqio_llm::RateLimitTracker;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::delegate::ConcurrencyGate;
use super::runtime::RuntimeExecutor;
use super::types::{MultiAgentOrchestratorConfig, OrchestrationRequest};

pub(crate) struct OrchestrateTeamTool {
    pub(crate) config: MultiAgentOrchestratorConfig,
    pub(crate) executor_registry: Arc<ExecutorRegistry>,
    pub(crate) fallback_blackboard: Arc<dyn BlackboardStore>,
    pub(crate) rate_limit_tracker: Arc<RateLimitTracker>,
    pub(crate) rate_limit_threshold: u32,
    pub(crate) max_concurrent_workers: usize,
}

#[async_trait]
impl Tool for OrchestrateTeamTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "goal": {"type": "string"},
                "topology": {},
                "subtasks": {"type": "array"},
                "verifiability": {"type": "number"},
                "parallelizability": {"type": "number"},
                "write_coupling": {"type": "number"},
                "side_effect_risk": {"type": "number"},
                "needs_debate": {"type": "boolean"}
            }),
        );
        s.insert("required".to_owned(), json!(["goal"]));
        ToolSpec::new(
            "orchestrate_team",
            "Adaptively selects topology and schedules heterogeneous Native/ACP/CLI executors over shared blackboard.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["orchestrator".to_owned(), "multi_agent".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req: OrchestrationRequest = serde_json::from_value(args).map_err(|e| {
            CoreError::tool(
                "orchestrate_team",
                format!("invalid OrchestrationRequest arguments: {e}"),
            )
        })?;
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            ctx.session_id.clone(),
            Arc::clone(&log),
            self.config.default_budget,
            Vec::new(),
        ));
        let exec_ctx = ExecutionContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session,
            event_log: log,
            blackboard: Arc::clone(&self.fallback_blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: ctx.env.clone(),
            cancel_rx: ctx.cancel.clone(),
        };
        let event_emit_lock = Arc::new(AsyncMutex::new(()));
        let gate = ConcurrencyGate::new(
            Arc::clone(&self.rate_limit_tracker),
            self.rate_limit_threshold,
            self.max_concurrent_workers,
        );
        let rt = RuntimeExecutor {
            config: &self.config,
            executor_registry: &self.executor_registry,
            event_emit_lock: &event_emit_lock,
            gate: &gate,
        };
        let res = rt.orchestrate(req, &exec_ctx).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }
}

pub(crate) struct ListAvailableExecutorsTool {
    pub(crate) executor_registry: Arc<ExecutorRegistry>,
}

#[derive(Serialize)]
struct ExecutorSummary<'a> {
    id: &'a str,
    kind: ExecutorKind,
    capabilities: &'a AgentCapabilities,
}

#[async_trait]
impl Tool for ListAvailableExecutorsTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({}));
        ToolSpec::new(
            "list_available_executors",
            "Lists all registered Native, ACP, and GenericCli AgentExecutors and their capabilities.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["orchestrator".to_owned(), "executors".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let executors = self.executor_registry.list();
        let summaries: Vec<ExecutorSummary<'_>> = executors
            .iter()
            .map(|e| ExecutorSummary {
                id: e.id(),
                kind: e.kind(),
                capabilities: e.capabilities(),
            })
            .collect();
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&summaries)?))
    }
}
