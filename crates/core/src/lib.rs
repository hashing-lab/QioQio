pub mod blackboard;
pub mod engine;
pub mod error;
pub mod event;
pub mod executor;
pub mod model;
pub mod plugin;
pub mod sandbox;
pub mod session;
pub mod session_lock;
pub mod tool;
pub mod types;

pub use blackboard::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, InMemoryBlackboardStore, IntentClaim,
};
pub use engine::{EngineConfig, HarnessEngine, estimate_input_tokens};
pub use error::{CoreError, CoreResult};
pub use event::{
    EventEnvelope, EventLog, EventPayload, InMemoryEventLog, JsonlTreeEventLog,
};
pub use executor::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, CapabilityFilter,
    ExecutionContext, ExecutorRegistry, RunTermination,
};
pub use model::{
    CacheHint, CacheMode, ChatMessage, FinishReason, LlmProvider, LlmRequest, LlmResponse,
    LlmStream, LlmStreamChunk, ModelStreamUpdate, PLUGIN_CONTEXT_SOURCE_PREFIX, Role,
    ToolCallSpec, ToolSpec, canonical_json_string, canonicalize_json_value, hash_static_prefix,
    is_plugin_context_source,
};
pub use plugin::{
    AgentStartContext, BoxFuture, CompactContext, HarnessPlugin, HookDecision, ModelCallNext,
    ModelHookContext, PluginContext, PluginManager, StopContext, StopVerdict, ToolCallNext,
};
pub use sandbox::{
    ConflictReport, ExecOutput, ExecRequest, MergeOutcome, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SnapshotCapable, SnapshotId, SnapshotInfo, WorktreeMergeQueue,
};
pub use session::{
    DefaultSessionState, FollowUpTask, SessionState, SessionStatus, SteeringMessage,
};
pub use session_lock::{
    SessionLockConflict, SessionOwnerInfo, SessionWriteLock, canonical_event_log_path,
    canonical_lock_path, probe_active_session_owner,
};
pub use tool::{
    DefaultToolDispatcher, DispatchedToolResult, RegisteredTool, RegistryToolRunner,
    SequentialToolDispatcher, Tool, ToolConcurrency, ToolContext, ToolDispatcher, ToolOutput,
    ToolRegistry, ToolResult, ToolRunner,
};
pub use types::{
    AgentId, BudgetLimits, BudgetUsage, Durability, EventId, ExecutorKind, ExecutorKindTag,
    HookStage, PluginMetadata, ReasoningEffort, SessionId, TaskId, TokenUsage, ToolCallId,
    fnv1a_hex,
};
