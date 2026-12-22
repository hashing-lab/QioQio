use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, ChatMessage, CoreError,
    CoreResult, DefaultToolDispatcher, EngineConfig, ExecutionContext, ExecutorKind, HarnessEngine,
    LlmProvider, PluginManager, SessionStatus, TaskId, ToolDispatcher, ToolRegistry,
};

/// Task metadata key carrying prior conversation history (`Vec<ChatMessage>`) so
/// `NativeExecutor` passes it directly into `HarnessEngine::run_with_initial_messages`.
pub const INITIAL_MESSAGES_METADATA_KEY: &str = "qioqio.initial_messages";
/// Marker stamped into `AgentTask::metadata` once `NativeExecutor` extracts non-empty
/// initial messages so history-splicing plugins avoid duplicating them in `before_model`.
pub const INITIAL_MESSAGES_SEEDED_KEY: &str = "qioqio.initial_messages_seeded";
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct NativeExecutorConfig {
    pub id: String,
    pub supported_roles: Vec<String>,
    pub declared_tools: Vec<String>,
    pub engine_config: EngineConfig,
    pub supports_mcp: bool,
    pub supports_streaming: bool,
    pub supports_blackboard: bool,
}

impl NativeExecutorConfig {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            supported_roles: vec![
                "planner".to_owned(),
                "worker".to_owned(),
                "reviewer".to_owned(),
            ],
            declared_tools: Vec::new(),
            engine_config: EngineConfig::default(),
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
        }
    }

    pub fn with_supported_roles(mut self, roles: Vec<String>) -> Self {
        self.supported_roles = roles;
        self
    }

    pub fn with_declared_tools(mut self, tools: Vec<String>) -> Self {
        self.declared_tools = tools;
        self
    }

    pub fn with_engine_config(mut self, engine_config: EngineConfig) -> Self {
        self.engine_config = engine_config;
        self
    }
}

struct ActiveCancel {
    token: CancellationToken,
    watch_tx: watch::Sender<bool>,
}

struct CancelGuard {
    task_id: TaskId,
    active: Arc<Mutex<HashMap<TaskId, ActiveCancel>>>,
    bridge_handle: Option<JoinHandle<()>>,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.bridge_handle.take() {
            handle.abort();
        }
        let mut guard = match self.active.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(&self.task_id);
    }
}

pub struct NativeExecutor {
    id: String,
    engine: Arc<HarnessEngine>,
    capabilities: AgentCapabilities,
    active_cancels: Arc<Mutex<HashMap<TaskId, ActiveCancel>>>,
}

impl NativeExecutor {
    pub fn new(
        id: impl Into<String>,
        llm: Arc<dyn LlmProvider>,
        plugins: Arc<PluginManager>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
    ) -> Self {
        Self::with_dispatcher(
            NativeExecutorConfig::new(id),
            llm,
            plugins,
            tool_registry,
            None,
        )
    }

    pub fn with_dispatcher(
        mut config: NativeExecutorConfig,
        llm: Arc<dyn LlmProvider>,
        plugins: Arc<PluginManager>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
        tool_dispatcher: Option<Arc<dyn ToolDispatcher>>,
    ) -> Self {
        if config.declared_tools.is_empty()
            && let Ok(guard) = tool_registry.read()
        {
            config.declared_tools = guard.all_specs().into_iter().map(|s| s.name).collect();
        }

        let dispatcher = tool_dispatcher.unwrap_or_else(|| Arc::new(DefaultToolDispatcher));
        let engine = Arc::new(
            HarnessEngine::new(llm, plugins, tool_registry, dispatcher)
                .with_config(config.engine_config.clone()),
        );
        let capabilities = AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: config.supports_mcp,
            supports_streaming: config.supports_streaming,
            supports_blackboard: config.supports_blackboard,
            supports_cancel: true,
            declared_tools: config.declared_tools,
            supported_roles: config.supported_roles,
        };

        Self {
            id: config.id,
            engine,
            capabilities,
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn from_engine(
        id: impl Into<String>,
        engine: Arc<HarnessEngine>,
        capabilities: AgentCapabilities,
    ) -> Self {
        Self {
            id: id.into(),
            engine,
            capabilities,
            active_cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn engine(&self) -> &Arc<HarnessEngine> {
        &self.engine
    }
}

#[async_trait]
impl AgentExecutor for NativeExecutor {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.capabilities
    }

    async fn execute(&self, mut task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let initial_messages: Vec<ChatMessage> = task
            .metadata
            .remove(INITIAL_MESSAGES_METADATA_KEY)
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        if !initial_messages.is_empty() {
            task.metadata.insert(
                INITIAL_MESSAGES_SEEDED_KEY.to_owned(),
                serde_json::Value::Bool(true),
            );
        }
        if ctx.is_cancelled() {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        let token = CancellationToken::new();
        let (watch_tx, watch_rx) = watch::channel(false);

        {
            let mut guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.insert(
                task.task_id.clone(),
                ActiveCancel {
                    token: token.clone(),
                    watch_tx: watch_tx.clone(),
                },
            );
        }

        let bridge_handle = if let Some(mut caller_rx) = ctx.cancel_rx.clone() {
            let bridge_token = token.clone();
            let bridge_tx = watch_tx.clone();
            Some(tokio::spawn(async move {
                loop {
                    if *caller_rx.borrow() {
                        bridge_token.cancel();
                        let _ = bridge_tx.send(true);
                        break;
                    }
                    tokio::select! {
                        changed = caller_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            if *caller_rx.borrow() {
                                bridge_token.cancel();
                                let _ = bridge_tx.send(true);
                                break;
                            }
                        }
                        _ = bridge_token.cancelled() => {
                            let _ = bridge_tx.send(true);
                            break;
                        }
                    }
                }
            }))
        } else {
            let bridge_token = token.clone();
            let bridge_tx = watch_tx.clone();
            Some(tokio::spawn(async move {
                bridge_token.cancelled().await;
                let _ = bridge_tx.send(true);
            }))
        };

        let _guard = CancelGuard {
            task_id: task.task_id.clone(),
            active: Arc::clone(&self.active_cancels),
            bridge_handle,
        };

        let mut effective_ctx = ctx.clone();
        effective_ctx.cancel_rx = Some(watch_rx);

        tokio::select! {
            biased;
            _ = token.cancelled() => {
                let _ = effective_ctx.session.set_status(SessionStatus::Cancelled).await;
                Err(CoreError::Cancelled)
            }
            outcome = self.engine.run_with_initial_messages(task, initial_messages, &effective_ctx) => outcome,
        }
    }

    async fn cancel(&self, task_id: &TaskId) -> CoreResult<()> {
        let entry = {
            let guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.get(task_id).map(|e| (e.token.clone(), e.watch_tx.clone()))
        };

        if let Some((token, watch_tx)) = entry {
            token.cancel();
            let _ = watch_tx.send(true);
        }
        Ok(())
    }
}
