mod adapter;
mod candidates;
mod executor;
mod executor_connect;
mod executor_phases;
mod paths;
mod persistent;
mod policy;
mod safety;
mod types;

pub use adapter::AcpAgentAdapter;
pub use executor::{ENV_DISABLE_MCP_INJECTION, ENV_PERSISTENT_SESSION};
pub use safety::is_safe_permission_request;

/// Test-only exposure of the capability snapshot helper for integration
/// tests in `crates/adapters/tests/` (sanitization regression).
#[doc(hidden)]
pub mod test_support {
    pub fn capability_snapshot_for_test(
        init_resp: &agent_client_protocol::v1::schema::InitializeResponse,
        config_options: Option<&[agent_client_protocol::v1::schema::SessionConfigOption]>,
    ) -> serde_json::Value {
        super::executor_connect::capability_snapshot(init_resp, config_options)
    }
}

pub use types::{
    AcpAgentAdapterConfig, AcpAsyncPermissionCallback, AcpEventObserver, AcpEventObserverHandle,
    AcpMcpInjectionMode, AcpMcpServerSpec, AcpMcpTransport, AcpObservedEvent, AcpPermissionCallback,
    AcpPermissionDecision, AcpPermissionOption, AcpPermissionOptionKind, AcpPermissionPolicy,
    AcpPermissionRequest, AcpSupervisorAction, AcpWorkspacePolicyConfig,
};
