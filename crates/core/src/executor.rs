use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::blackboard::BlackboardStore;
use crate::error::{CoreError, CoreResult};
use crate::event::EventLog;
use crate::model::ModelStreamUpdate;
use crate::plugin::PluginManager;
use crate::sandbox::{SandboxHandle, SandboxProvider};
use crate::session::SessionState;
use crate::tool::ToolRegistry;
use crate::types::{
    AgentId, BudgetLimits, EventId, ExecutorKind, ExecutorKindTag, SessionId, TaskId, TokenUsage,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    pub executor_kind: ExecutorKind,
    pub supports_mcp: bool,
    pub supports_streaming: bool,
    pub supports_blackboard: bool,
    pub supports_cancel: bool,
    pub declared_tools: Vec<String>,
    pub supported_roles: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CapabilityFilter {
    pub requires_mcp: Option<bool>,
    pub requires_streaming: Option<bool>,
    pub requires_blackboard: Option<bool>,
    pub required_role: Option<String>,
    pub required_tool: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTask {
    pub task_id: TaskId,
    pub prompt: String,
    pub role: String,
    pub static_system_prefix: String,
    pub model: String,
    pub budget: BudgetLimits,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunTermination {
    Completed,
    MaxStopRetriesExceeded {
        retries: usize,
        last_feedback: String,
    },
    BudgetExceeded {
        reason: String,
    },
    Cancelled,
    Blocked {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRunOutcome {
    pub task_id: TaskId,
    pub agent_id: AgentId,
    pub executor_kind: ExecutorKind,
    pub final_output: String,
    pub steps: usize,
    pub usage: TokenUsage,
    pub head_event_id: Option<EventId>,
    pub verified: bool,
    pub termination: RunTermination,
}

#[derive(Clone)]
pub struct ExecutionContext {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub workspace_root: PathBuf,
    pub work_dir: PathBuf,
    pub session: Arc<dyn SessionState>,
    pub event_log: Arc<dyn EventLog>,
    pub blackboard: Arc<dyn BlackboardStore>,
    pub sandbox: Option<Arc<dyn SandboxProvider>>,
    pub sandbox_handle: Option<SandboxHandle>,
    pub plugin_manager: Option<Arc<PluginManager>>,
    pub tool_registry: Option<Arc<RwLock<ToolRegistry>>>,
    pub blackboard_path: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub cancel_rx: Option<watch::Receiver<bool>>,
}

impl ExecutionContext {
    pub fn is_cancelled(&self) -> bool {
        self.cancel_rx.as_ref().is_some_and(|rx| *rx.borrow())
    }

    /// Sends a transient model update through the optional session observer.
    pub fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        self.session.observe_model_stream(request_id, update);
    }

    pub(crate) async fn cancelled(&self) {
        if let Some(mut cancel) = self.cancel_rx.clone()
            && cancel.wait_for(|cancelled| *cancelled).await.is_ok()
        {
            return;
        }
        std::future::pending().await
    }
}

#[async_trait]
pub trait AgentExecutor: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> ExecutorKind;
    fn capabilities(&self) -> &AgentCapabilities;
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome>;
    async fn cancel(&self, task_id: &TaskId) -> CoreResult<()>;
}

#[derive(Default)]
pub struct ExecutorRegistry {
    executors: RwLock<BTreeMap<String, Arc<dyn AgentExecutor>>>,
}

impl ExecutorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, executor: Arc<dyn AgentExecutor>) -> CoreResult<()> {
        let mut guard = self
            .executors
            .write()
            .map_err(|_| CoreError::InvalidState("executor registry lock poisoned".to_owned()))?;
        let id = executor.id().to_owned();
        if guard.contains_key(&id) {
            return Err(CoreError::Conflict(format!(
                "executor '{}' is already registered",
                id
            )));
        }
        guard.insert(id, executor);
        Ok(())
    }

    pub fn unregister(&self, id: &str) -> bool {
        let mut guard = match self.executors.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(id).is_some()
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentExecutor>> {
        let guard = match self.executors.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(id).cloned()
    }

    pub fn list(&self) -> Vec<Arc<dyn AgentExecutor>> {
        let guard = match self.executors.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.values().cloned().collect()
    }

    pub fn list_by_kind(&self, tag: ExecutorKindTag) -> Vec<Arc<dyn AgentExecutor>> {
        self.list()
            .into_iter()
            .filter(|e| e.kind().tag() == tag)
            .collect()
    }

    pub fn list_by_capability(&self, filter: &CapabilityFilter) -> Vec<Arc<dyn AgentExecutor>> {
        self.list()
            .into_iter()
            .filter(|e| {
                let caps = e.capabilities();
                if let Some(req_mcp) = filter.requires_mcp
                    && caps.supports_mcp != req_mcp
                {
                    return false;
                }
                if let Some(req_stream) = filter.requires_streaming
                    && caps.supports_streaming != req_stream
                {
                    return false;
                }
                if let Some(req_bb) = filter.requires_blackboard
                    && caps.supports_blackboard != req_bb
                {
                    return false;
                }
                if let Some(role) = &filter.required_role
                    && !caps.supported_roles.iter().any(|r| r == role)
                {
                    return false;
                }
                if let Some(tool) = &filter.required_tool
                    && !caps.declared_tools.iter().any(|t| t == tool)
                {
                    return false;
                }
                true
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyExecutor {
        id: String,
        kind: ExecutorKind,
        caps: AgentCapabilities,
    }

    #[async_trait]
    impl AgentExecutor for DummyExecutor {
        fn id(&self) -> &str {
            &self.id
        }

        fn kind(&self) -> ExecutorKind {
            self.kind.clone()
        }

        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }

        async fn execute(
            &self,
            task: AgentTask,
            ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind: self.kind.clone(),
                final_output: "ok".to_owned(),
                steps: 1,
                usage: TokenUsage::default(),
                head_event_id: None,
                verified: true,
                termination: RunTermination::Completed,
            })
        }

        async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    #[test]
    fn executor_registry_filter_and_lookup() {
        let reg = ExecutorRegistry::new();
        reg.register(Arc::new(DummyExecutor {
            id: "native-1".to_owned(),
            kind: ExecutorKind::Native,
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Native,
                supports_mcp: true,
                supports_streaming: true,
                supports_blackboard: true,
                supports_cancel: true,
                declared_tools: vec!["read".to_owned(), "hashline_edit".to_owned()],
                supported_roles: vec!["planner".to_owned(), "reviewer".to_owned()],
            },
        }))
        .unwrap();
        reg.register(Arc::new(DummyExecutor {
            id: "acp-pi".to_owned(),
            kind: ExecutorKind::Acp {
                adapter: "pi-acp".to_owned(),
            },
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Acp {
                    adapter: "pi-acp".to_owned(),
                },
                supports_mcp: true,
                supports_streaming: true,
                supports_blackboard: true,
                supports_cancel: true,
                declared_tools: vec![],
                supported_roles: vec!["worker".to_owned()],
            },
        }))
        .unwrap();
        reg.register(Arc::new(DummyExecutor {
            id: "cli-fallback".to_owned(),
            kind: ExecutorKind::GenericCli {
                command: "sh".to_owned(),
            },
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::GenericCli {
                    command: "sh".to_owned(),
                },
                supports_mcp: false,
                supports_streaming: false,
                supports_blackboard: false,
                supports_cancel: false,
                declared_tools: vec![],
                supported_roles: vec!["worker".to_owned()],
            },
        }))
        .unwrap();

        assert_eq!(reg.list_by_kind(ExecutorKindTag::Native).len(), 1);
        assert_eq!(reg.list_by_kind(ExecutorKindTag::Acp).len(), 1);
        assert_eq!(reg.list_by_kind(ExecutorKindTag::GenericCli).len(), 1);

        let workers_with_bb = reg.list_by_capability(&CapabilityFilter {
            requires_blackboard: Some(true),
            required_role: Some("worker".to_owned()),
            ..Default::default()
        });
        assert_eq!(workers_with_bb.len(), 1);
        assert_eq!(workers_with_bb[0].id(), "acp-pi");

        let reviewers = reg.list_by_capability(&CapabilityFilter {
            required_role: Some("reviewer".to_owned()),
            required_tool: Some("hashline_edit".to_owned()),
            ..Default::default()
        });
        assert_eq!(reviewers.len(), 1);
        assert_eq!(reviewers[0].id(), "native-1");

        assert!(reg.unregister("cli-fallback"));
        assert!(reg.get("cli-fallback").is_none());
    }
}
