//! Unified external agent (ACP 5.6.1) and MCP (rmcp 3.12.0) adapters.
//!
//! All third-party SDK types (`agent-client-protocol`, `rmcp`) are strictly
//! isolated inside private submodules so zero external types leak across the
//! `qioqio-adapters` public API boundary.

mod acp;
mod blackboard_mcp;
mod error;
mod fact_mcp;
mod generic_cli;
mod harness_mcp;
mod mcp_client;
mod mcp_http;
mod native;

pub use qioqio_core::{AgentExecutor, BlackboardStore};

pub use acp::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpAsyncPermissionCallback, AcpEventObserver,
    AcpEventObserverHandle, AcpMcpInjectionMode, AcpMcpServerSpec, AcpMcpTransport,
    AcpObservedEvent, AcpPermissionCallback, AcpPermissionDecision, AcpPermissionOption,
    AcpPermissionOptionKind, AcpPermissionPolicy, AcpPermissionRequest, AcpSupervisorAction,
    AcpWorkspacePolicyConfig, ENV_DISABLE_MCP_INJECTION, ENV_PERSISTENT_SESSION,
    is_safe_permission_request,
};
pub use blackboard_mcp::BlackboardMcpServer;
pub use fact_mcp::{FactMcpConfig, FactMcpServer};
pub use harness_mcp::{HarnessMcpBackend, HarnessMcpServer};
#[doc(hidden)]
pub use acp::test_support;
pub use error::{AdapterError, AdapterResult};
pub use generic_cli::{GenericCliAdapter, GenericCliConfig};
pub use mcp_client::{McpClientManager, McpServerConfig, McpToolAdapter, McpTransport};
pub use mcp_http::{McpProbeResult, McpProbedItem, McpProbedTool, probe_mcp_server};
pub use native::{
    INITIAL_MESSAGES_METADATA_KEY, INITIAL_MESSAGES_SEEDED_KEY, NativeExecutor,
    NativeExecutorConfig,
};
