//! Targeted integration tests for the decentralized `cyber` frontier-control architecture.

mod backoff_continuation_tests;
mod frontier_m04_m13;
mod pump_m11_m07_m02;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardStore, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    InMemoryEventLog, PluginContext, SessionId, SessionState, ToolCallId, ToolContext, ToolOutput,
};
use qioqio_plugins::m14_frontier_ledger::{AssetLeaseRecord, AssetStatus};
use serde_json::json;

pub(crate) fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

pub(crate) fn make_asset(
    id: &str,
    kind: &str,
    handle: &str,
    target: &str,
    status: AssetStatus,
    ev: Option<String>,
) -> AssetLeaseRecord {
    AssetLeaseRecord {
        id: id.to_owned(),
        kind: kind.to_owned(),
        lease_kind: None,
        handle: handle.to_owned(),
        target: Some(target.to_owned()),
        status,
        pid: None,
        local_listen_addr: None,
        evidence_event_id: ev,
        superseded_by: None,
        invalidated_reason: None,
        expires_at: None,
        refresh_artifact_id: None,
        verify_cmd: None,
        last_verified_at: None,
        notes: None,
        ledger_version: 0,
        updated_at: Utc::now(),
    }
}

pub(crate) fn make_plugin_ctx(
    ws: &Path,
    session_id: SessionId,
    session: Arc<dyn SessionState>,
    event_log: Arc<dyn EventLog>,
    blackboard: Arc<dyn BlackboardStore>,
    scenario: &str,
) -> PluginContext {
    let mut metadata = BTreeMap::new();
    metadata.insert("scenario_id".to_owned(), json!(scenario));
    PluginContext {
        session_id,
        agent_id: AgentId::from_string("main"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log,
        blackboard,
        sandbox: None,
        sandbox_handle: None,
        metadata,
    }
}

pub(crate) fn make_tool_ctx(ws: &Path, session_id: SessionId) -> ToolContext {
    ToolContext::new(session_id, AgentId::from_string("main"), ws.to_path_buf())
}

pub(crate) async fn append_tool_result_event(
    log: &InMemoryEventLog,
    tool_name: &str,
    content: &str,
    is_error: bool,
) -> String {
    let head = log.head().await.unwrap();
    let env = EventEnvelope::new(
        head,
        AgentId::from_string("main"),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from_string(format!("call-{}", uuid::Uuid::new_v4())),
            tool_name: tool_name.to_owned(),
            output: ToolOutput {
                content: content.to_owned(),
                is_error,
                metadata: BTreeMap::new(),
                offloaded_path: None,
            },
            duration_ms: 12,
        },
    );
    let id = env.id.to_string();
    log.append(env).await.unwrap();
    id
}
