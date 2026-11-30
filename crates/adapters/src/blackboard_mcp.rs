use std::sync::Arc;

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp,
    BlackboardQuery, BlackboardStore, EventEnvelope, EventPayload, ExecutorKind, IntentClaim,
    SessionState,
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt as _,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{AdapterError, AdapterResult};

/// Upper bound for an intent-lock lease taken from MCP arguments or server config. The core
/// expiry check panics on leases above ~9.2e15 s (frozen crate, RT-CORE-01). Keep in sync with
/// `qioqio_plugins::m04_state_blackboard::MAX_INTENT_LEASE_SECS`.
const MAX_INTENT_LEASE_SECS: u64 = 365 * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum McpBlackboardLayer {
    Core,
    Working,
    Archive,
}

impl From<McpBlackboardLayer> for BlackboardLayer {
    fn from(layer: McpBlackboardLayer) -> Self {
        match layer {
            McpBlackboardLayer::Core => BlackboardLayer::Core,
            McpBlackboardLayer::Working => BlackboardLayer::Working,
            McpBlackboardLayer::Archive => BlackboardLayer::Archive,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum McpBlackboardEntryKind {
    Fact,
    Intent,
    Hint,
    Finding,
}

impl From<McpBlackboardEntryKind> for BlackboardEntryKind {
    fn from(kind: McpBlackboardEntryKind) -> Self {
        match kind {
            McpBlackboardEntryKind::Fact => BlackboardEntryKind::Fact,
            McpBlackboardEntryKind::Intent => BlackboardEntryKind::Intent,
            McpBlackboardEntryKind::Hint => BlackboardEntryKind::Hint,
            McpBlackboardEntryKind::Finding => BlackboardEntryKind::Finding,
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BbReadArgs {
    /// Blackboard entry key to read.
    key: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BbWriteArgs {
    /// Blackboard entry key to write or update.
    key: String,
    /// Blackboard storage tier: "core", "working", or "archive".
    layer: McpBlackboardLayer,
    /// Semantic kind: "fact", "intent", "hint", or "finding".
    kind: McpBlackboardEntryKind,
    /// Arbitrary JSON payload stored under this key.
    value: Value,
    /// Optional author agent ID (defaults to the server's configured agent ID).
    author: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BbClaimIntentArgs {
    /// Target resource/intent lock key (e.g. file path or subtask ID).
    key: String,
    /// Optional claiming owner agent ID (defaults to the server's configured agent ID).
    owner: Option<String>,
    /// Lock lease duration in seconds (defaults to 120 unless overridden by server config).
    lease_secs: Option<u64>,
    /// Optional human-readable note explaining the claimed intent.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BbReleaseIntentArgs {
    /// Target resource/intent lock key to release.
    key: String,
    /// Optional owner agent ID (defaults to the server's configured agent ID).
    owner: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BbListArgs {
    /// Optional layer filter: "core", "working", or "archive".
    layer: Option<McpBlackboardLayer>,
    /// Optional kind filter: "fact", "intent", "hint", or "finding".
    kind: Option<McpBlackboardEntryKind>,
    /// Optional key prefix filter.
    prefix: Option<String>,
    /// Maximum number of entries to return (defaults to 32).
    top_k: Option<usize>,
    /// When true, also include active intent locks in the response.
    include_intents: Option<bool>,
}

#[derive(Clone)]
pub struct BlackboardMcpServer {
    store: Arc<dyn BlackboardStore>,
    default_agent_id: AgentId,
    default_lease_secs: u64,
    session: Option<Arc<dyn SessionState>>,
}

struct WatchBridgeGuard {
    cancel: CancellationToken,
    handle: Option<JoinHandle<()>>,
}

impl Drop for WatchBridgeGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

fn bridge_watch_to_ct(mut cancel_rx: watch::Receiver<bool>) -> WatchBridgeGuard {
    let ct = CancellationToken::new();
    let child_ct = ct.clone();
    let handle = tokio::spawn(async move {
        loop {
            if *cancel_rx.borrow() {
                child_ct.cancel();
                break;
            }
            tokio::select! {
                changed = cancel_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    if *cancel_rx.borrow() {
                        child_ct.cancel();
                        break;
                    }
                }
                _ = child_ct.cancelled() => break,
            }
        }
    });
    WatchBridgeGuard {
        cancel: ct,
        handle: Some(handle),
    }
}

impl BlackboardMcpServer {
    pub fn new(store: Arc<dyn BlackboardStore>, default_agent_id: AgentId) -> Self {
        Self {
            store,
            default_agent_id,
            default_lease_secs: 120,
            session: None,
        }
    }

    pub fn with_default_lease_secs(mut self, lease_secs: u64) -> Self {
        self.default_lease_secs = lease_secs;
        self
    }

    pub fn with_session(mut self, session: Arc<dyn SessionState>) -> Self {
        self.session = Some(session);
        self
    }

    pub async fn serve_stdio(self, cancel: CancellationToken) -> AdapterResult<()> {
        let handler = BlackboardMcpHandler::from_server(self);
        let running = handler
            .serve_with_ct(rmcp::transport::stdio_pipes(), cancel)
            .await
            .map_err(|err| {
                AdapterError::Mcp(format!("failed to start blackboard MCP stdio server: {err}"))
            })?;
        running
            .waiting()
            .await
            .map_err(|err| AdapterError::Mcp(format!("blackboard MCP stdio server task failed: {err}")))?;
        Ok(())
    }

    pub async fn serve_stdio_watch(self, cancel_rx: watch::Receiver<bool>) -> AdapterResult<()> {
        let guard = bridge_watch_to_ct(cancel_rx);
        self.serve_stdio(guard.cancel.clone()).await
    }

    pub async fn serve_stream<S>(self, stream: S, cancel: CancellationToken) -> AdapterResult<()>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let handler = BlackboardMcpHandler::from_server(self);
        let running = handler
            .serve_with_ct(stream, cancel)
            .await
            .map_err(|err| {
                AdapterError::Mcp(format!("failed to start blackboard MCP stream server: {err}"))
            })?;
        running
            .waiting()
            .await
            .map_err(|err| AdapterError::Mcp(format!("blackboard MCP stream server task failed: {err}")))?;
        Ok(())
    }

    pub async fn serve_stream_watch<S>(
        self,
        stream: S,
        cancel_rx: watch::Receiver<bool>,
    ) -> AdapterResult<()>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let guard = bridge_watch_to_ct(cancel_rx);
        self.serve_stream(stream, guard.cancel.clone()).await
    }
}

#[derive(Clone)]
struct BlackboardMcpHandler {
    store: Arc<dyn BlackboardStore>,
    default_agent_id: AgentId,
    default_lease_secs: u64,
    session: Option<Arc<dyn SessionState>>,
    tool_router: ToolRouter<Self>,
}

impl BlackboardMcpHandler {
    fn from_server(server: BlackboardMcpServer) -> Self {
        Self {
            store: server.store,
            default_agent_id: server.default_agent_id,
            default_lease_secs: server.default_lease_secs,
            session: server.session,
            tool_router: Self::tool_router(),
        }
    }

    async fn record_mutation(
        &self,
        op: BlackboardOp,
        key: &str,
        layer: BlackboardLayer,
        author: &AgentId,
    ) {
        if let Some(session) = &self.session {
            let env = EventEnvelope::new(
                None,
                author.clone(),
                ExecutorKind::Native,
                EventPayload::BlackboardMutation {
                    op,
                    key: key.to_owned(),
                    layer,
                    author: author.clone(),
                },
            );
            if let Err(err) = session.append_event(env).await {
                tracing::warn!(error = %err, key, "failed to log blackboard MCP mutation");
            }
        }
    }
}

#[tool_router]
impl BlackboardMcpHandler {
    #[tool(name = "bb_read", description = "Read a shared blackboard entry by key")]
    async fn bb_read(
        &self,
        Parameters(args): Parameters<BbReadArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if args.key.trim().is_empty() {
            return Err(ErrorData::invalid_params("key must not be empty", None));
        }

        let entry = self
            .store
            .read(&args.key)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        match entry {
            Some(entry) => Ok(CallToolResult::structured(json!({
                "found": true,
                "entry": entry,
            }))),
            None => Ok(CallToolResult::structured(json!({
                "found": false,
                "key": args.key,
                "entry": Value::Null,
            }))),
        }
    }

    #[tool(
        name = "bb_write",
        description = "Write or update an entry in the shared blackboard"
    )]
    async fn bb_write(
        &self,
        Parameters(args): Parameters<BbWriteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if args.key.trim().is_empty() {
            return Err(ErrorData::invalid_params("key must not be empty", None));
        }

        let layer: BlackboardLayer = args.layer.into();
        let kind: BlackboardEntryKind = args.kind.into();
        let author = args
            .author
            .filter(|a| !a.trim().is_empty())
            .map(AgentId::from_string)
            .unwrap_or_else(|| self.default_agent_id.clone());

        let entry = BlackboardEntry::new(args.key.clone(), layer, kind, args.value, author.clone());
        let version = self
            .store
            .write(entry)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        self.record_mutation(BlackboardOp::Write, &args.key, layer, &author)
            .await;

        Ok(CallToolResult::structured(json!({
            "key": args.key,
            "layer": layer,
            "kind": kind,
            "author": author.as_str(),
            "version": version,
        })))
    }

    #[tool(
        name = "bb_claim_intent",
        description = "Atomically claim an intent lock on a shared blackboard key"
    )]
    async fn bb_claim_intent(
        &self,
        Parameters(args): Parameters<BbClaimIntentArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if args.key.trim().is_empty() {
            return Err(ErrorData::invalid_params("key must not be empty", None));
        }

        let owner = args
            .owner
            .filter(|o| !o.trim().is_empty())
            .map(AgentId::from_string)
            .unwrap_or_else(|| self.default_agent_id.clone());
        let lease_secs = args
            .lease_secs
            .unwrap_or(self.default_lease_secs)
            .min(MAX_INTENT_LEASE_SECS);

        let claim = IntentClaim::new(args.key.clone(), owner.clone(), lease_secs, args.note);
        let claimed = self
            .store
            .claim_intent(claim)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        if claimed {
            self.record_mutation(
                BlackboardOp::ClaimIntent,
                &args.key,
                BlackboardLayer::Working,
                &owner,
            )
            .await;
        }

        Ok(CallToolResult::structured(json!({
            "claimed": claimed,
            "key": args.key,
            "owner": owner.as_str(),
            "lease_secs": lease_secs,
        })))
    }

    #[tool(
        name = "bb_release_intent",
        description = "Release an intent lock previously claimed on a shared blackboard key"
    )]
    async fn bb_release_intent(
        &self,
        Parameters(args): Parameters<BbReleaseIntentArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if args.key.trim().is_empty() {
            return Err(ErrorData::invalid_params("key must not be empty", None));
        }

        let owner = args
            .owner
            .filter(|o| !o.trim().is_empty())
            .map(AgentId::from_string)
            .unwrap_or_else(|| self.default_agent_id.clone());

        let released = self
            .store
            .release_intent(&args.key, &owner)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        if released {
            self.record_mutation(
                BlackboardOp::ReleaseIntent,
                &args.key,
                BlackboardLayer::Working,
                &owner,
            )
            .await;
        }

        Ok(CallToolResult::structured(json!({
            "released": released,
            "key": args.key,
            "owner": owner.as_str(),
        })))
    }

    #[tool(
        name = "bb_list",
        description = "List shared blackboard entries filtered by layer, kind, prefix, and top_k"
    )]
    async fn bb_list(
        &self,
        Parameters(args): Parameters<BbListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let query = BlackboardQuery {
            layer: args.layer.map(Into::into),
            kind: args.kind.map(Into::into),
            prefix: args.prefix,
            top_k: args.top_k.unwrap_or(32),
        };
        let entries = self
            .store
            .list(query)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;

        if args.include_intents.unwrap_or(false) {
            let intents = self
                .store
                .list_intents()
                .await
                .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
            Ok(CallToolResult::structured(json!({
                "entries": entries,
                "intents": intents,
            })))
        } else {
            Ok(CallToolResult::structured(json!({
                "entries": entries,
            })))
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BlackboardMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Shared blackboard MCP server exposing bb_read, bb_write, bb_claim_intent, bb_release_intent, and bb_list.",
        )
    }
}
