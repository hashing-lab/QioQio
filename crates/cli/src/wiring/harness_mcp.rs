//! Loopback control bridge and `qioqio-harness harness-mcp` stdio MCP proxy.
//!
//! Exposes a strict allowlist of live QioQio harness control tools (`switch_scenario`,
//! `harness_status`, `todo`, `update_plan`) from the parent session process to external
//! ACP runtimes over a per-session authenticated loopback bridge.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use anyhow::{Context, Result};
use async_trait::async_trait;
use qioqio_adapters::{
    AcpMcpServerSpec, AdapterError, AdapterResult, HarnessMcpBackend, HarnessMcpServer,
};
use qioqio_core::{
    AgentId, BlackboardLayer, BlackboardOp, EventEnvelope, EventPayload, ExecutorKind, SessionId,
    SessionState, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::commands::HarnessMcpArgs;

pub(crate) const HARNESS_MCP_SERVER_NAME: &str = "qioqio-harness";
pub(crate) const ENV_HARNESS_MCP_ADDR: &str = "QIOQIO_HARNESS_MCP_ADDR";
pub(crate) const ENV_HARNESS_MCP_TOKEN: &str = "QIOQIO_HARNESS_MCP_TOKEN";

/// Explicit allowlist of live parent-process control & memory tools exposed over `qioqio-harness` MCP.
/// Never exposes raw shell/filesystem tools so ACP permission boundaries cannot be bypassed.
pub(crate) const ALLOWED_HARNESS_MCP_TOOLS: &[&str] = &[
    "switch_scenario",
    "harness_status",
    "todo",
    "update_plan",
    // M15 Fact Cloud (exposed only when registered in ToolRegistry for the active session)
    "fact_search",
    "fact_get",
    "fact_graph",
    "fact_record",
    "fact_revise",
    "fact_feedback",
    // M16 Asset Space (exposed only when registered in ToolRegistry for the active session)
    "asset_search",
    "asset_write",
];

const MAX_BRIDGE_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum BridgeRequest {
    ListTools {
        token: String,
    },
    CallTool {
        token: String,
        name: String,
        arguments: Value,
        agent_id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum BridgeResponse {
    Tools { tools: Vec<ToolSpec> },
    Output { output: ToolOutput },
    Error { message: String },
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_bridge_token() -> String {
    format!("{}{}", SessionId::new().as_str(), SessionId::new().as_str())
        .replace('-', "")
}

#[derive(Clone)]
struct BridgeState {
    token: String,
    tool_registry: Arc<StdRwLock<ToolRegistry>>,
    session: Arc<dyn SessionState>,
    workspace_root: PathBuf,
    session_dir: Option<PathBuf>,
    session_id: SessionId,
    env_overrides: BTreeMap<String, String>,
}

impl BridgeState {
    fn list_allowed_tools(&self) -> Result<Vec<ToolSpec>, String> {
        let reg = self
            .tool_registry
            .read()
            .map_err(|_| "tool registry lock poisoned".to_owned())?;
        let mut specs = Vec::new();
        for &name in ALLOWED_HARNESS_MCP_TOOLS {
            if let Some(registered) = reg.get_registered(name) {
                specs.push(registered.spec.clone());
            }
        }
        Ok(specs)
    }

    async fn call_allowed_tool(
        &self,
        name: &str,
        arguments: Value,
        agent_id: String,
    ) -> Result<ToolOutput, String> {
        if !ALLOWED_HARNESS_MCP_TOOLS.contains(&name) {
            return Err(format!(
                "tool '{name}' is not allowed on harness control MCP bridge"
            ));
        }
        let tool = {
            let reg = self
                .tool_registry
                .read()
                .map_err(|_| "tool registry lock poisoned".to_owned())?;
            reg.get(name)
                .ok_or_else(|| format!("harness control tool '{name}' is not registered"))?
        };

        let mut env = self.env_overrides.clone();
        if let Some(dir) = &self.session_dir {
            env.insert("QIOQIO_SESSION_DIR".to_owned(), dir.display().to_string());
        }
        let effective_agent = if agent_id.trim().is_empty() {
            "acp".to_owned()
        } else {
            agent_id
        };
        let tool_ctx = ToolContext {
            session_id: self.session_id.clone(),
            agent_id: AgentId::from_string(effective_agent.clone()),
            workspace_root: self.workspace_root.clone(),
            work_dir: self.workspace_root.clone(),
            read_only: false,
            env,
            sandbox: None,
            sandbox_handle: None,
            cancel: None,
            tool_runner: None,
        };

        let output = tool
            .execute(arguments, &tool_ctx)
            .await
            .map_err(|err| err.to_string())?;

        if !output.is_error && matches!(name, "todo" | "update_plan") {
            let should_emit_plan = name == "update_plan"
                || serde_json::from_str::<Value>(&output.content)
                    .ok()
                    .and_then(|v| v.get("replace_all").and_then(Value::as_bool))
                    == Some(true);
            if should_emit_plan {
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        AgentId::from_string(effective_agent.clone()),
                        ExecutorKind::Native,
                        EventPayload::ExternalAgentOutput {
                            executor_id: HARNESS_MCP_SERVER_NAME.to_owned(),
                            stream: "plan_update".to_owned(),
                            content: output.content.clone(),
                            is_final: true,
                        },
                    ))
                    .await;
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        AgentId::from_string(effective_agent),
                        ExecutorKind::Native,
                        EventPayload::BlackboardMutation {
                            op: BlackboardOp::Write,
                            key: qioqio_plugins::m04_state_blackboard::TASK_PLAN_BLACKBOARD_KEY
                                .to_owned(),
                            layer: BlackboardLayer::Working,
                            author: tool_ctx.agent_id,
                        },
                    ))
                    .await;
            }
        }

        Ok(output)
    }
}

/// Live parent-side loopback bridge serving harness control & memory tools to ACP MCP child processes.
pub(crate) struct HarnessMcpBridge {
    addr: SocketAddr,
    token: String,
    session_id: SessionId,
    tool_registry: Arc<StdRwLock<ToolRegistry>>,
    cancel: CancellationToken,
}

impl HarnessMcpBridge {
    /// Starts the loopback control bridge on `127.0.0.1:0` using the current Tokio runtime.
    /// Returns `Ok(None)` cleanly if invoked outside a Tokio runtime (e.g. synchronous unit tests).
    pub(crate) fn try_start(
        tool_registry: Arc<StdRwLock<ToolRegistry>>,
        session: Arc<dyn SessionState>,
        workspace_root: PathBuf,
        session_dir: Option<PathBuf>,
        session_id: SessionId,
    ) -> Result<Option<Arc<Self>>> {
        Self::try_start_with_env(
            tool_registry,
            session,
            workspace_root,
            session_dir,
            session_id,
            BTreeMap::new(),
        )
    }

    /// Starts the loopback control & memory bridge with explicit session environment bindings
    /// (such as `QIOQIO_FACTS_DIR` and `QIOQIO_ASSET_SESSION_DIR`) forwarded into bridged tool calls.
    pub(crate) fn try_start_with_env(
        tool_registry: Arc<StdRwLock<ToolRegistry>>,
        session: Arc<dyn SessionState>,
        workspace_root: PathBuf,
        session_dir: Option<PathBuf>,
        session_id: SessionId,
        env_overrides: BTreeMap<String, String>,
    ) -> Result<Option<Arc<Self>>> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Ok(None);
        };
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")
            .context("bind harness-mcp loopback listener")?;
        std_listener
            .set_nonblocking(true)
            .context("set harness-mcp listener nonblocking")?;
        let addr = std_listener
            .local_addr()
            .context("read harness-mcp listener addr")?;
        let token = generate_bridge_token();
        let cancel = CancellationToken::new();
        let state = BridgeState {
            token: token.clone(),
            tool_registry: Arc::clone(&tool_registry),
            session,
            workspace_root,
            session_dir,
            session_id: session_id.clone(),
            env_overrides,
        };
        let loop_cancel = cancel.clone();
        handle.spawn(async move {
            let Ok(listener) = TcpListener::from_std(std_listener) else {
                return;
            };
            loop {
                tokio::select! {
                    _ = loop_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            continue;
                        };
                        let conn_state = state.clone();
                        tokio::spawn(async move {
                            let _ = handle_bridge_connection(stream, conn_state).await;
                        });
                    }
                }
            }
        });
        Ok(Some(Arc::new(Self {
            addr,
            token,
            session_id,
            tool_registry,
            cancel,
        })))
    }

    pub(crate) fn exposed_tool_names(&self) -> Vec<String> {
        let Ok(reg) = self.tool_registry.read() else {
            return Vec::new();
        };
        ALLOWED_HARNESS_MCP_TOOLS
            .iter()
            .filter(|name| reg.get_registered(name).is_some())
            .map(|name| (*name).to_owned())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn addr(&self) -> SocketAddr {
        self.addr
    }

    #[cfg(test)]
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn acp_mcp_spec(&self, exe_path: &Path, agent_id: &str) -> AcpMcpServerSpec {
        AcpMcpServerSpec::new(HARNESS_MCP_SERVER_NAME, exe_path)
            .with_args(["harness-mcp"])
            .with_env(ENV_HARNESS_MCP_ADDR, self.addr.to_string())
            .with_env(ENV_HARNESS_MCP_TOKEN, &self.token)
            .with_env("QIOQIO_SESSION_ID", self.session_id.as_str())
            .with_env("QIOQIO_AGENT_ID", agent_id)
    }
}

impl Drop for HarnessMcpBridge {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "bridge frame exceeds size limit",
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len() + available.len() > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bridge frame exceeds size limit",
            ));
        }
        buf.extend_from_slice(available);
        let len = available.len();
        reader.consume(len);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

async fn handle_bridge_connection(stream: TcpStream, state: BridgeState) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    while let Some(line) = read_bounded_line(&mut reader, MAX_BRIDGE_LINE_BYTES).await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<BridgeRequest>(trimmed) {
            Ok(BridgeRequest::ListTools { token }) => {
                if !constant_time_eq(token.as_bytes(), state.token.as_bytes()) {
                    BridgeResponse::Error {
                        message: "unauthorized harness-mcp bridge token".to_owned(),
                    }
                } else {
                    match state.list_allowed_tools() {
                        Ok(tools) => BridgeResponse::Tools { tools },
                        Err(message) => BridgeResponse::Error { message },
                    }
                }
            }
            Ok(BridgeRequest::CallTool {
                token,
                name,
                arguments,
                agent_id,
            }) => {
                if !constant_time_eq(token.as_bytes(), state.token.as_bytes()) {
                    BridgeResponse::Error {
                        message: "unauthorized harness-mcp bridge token".to_owned(),
                    }
                } else {
                    match state.call_allowed_tool(&name, arguments, agent_id).await {
                        Ok(output) => BridgeResponse::Output { output },
                        Err(message) => BridgeResponse::Error { message },
                    }
                }
            }
            Err(err) => BridgeResponse::Error {
                message: format!("invalid bridge request: {err}"),
            },
        };
        let mut encoded = serde_json::to_vec(&response)?;
        encoded.push(b'\n');
        write_half.write_all(&encoded).await?;
        write_half.flush().await?;
    }
    Ok(())
}

struct BridgeClientBackend {
    addr: String,
    token: String,
    agent_id: String,
}

impl BridgeClientBackend {
    async fn roundtrip(&self, req: &BridgeRequest) -> AdapterResult<BridgeResponse> {
        let stream = TcpStream::connect(&self.addr).await.map_err(|err| {
            AdapterError::Mcp(format!(
                "failed to connect to harness-mcp bridge at {}: {err}",
                self.addr
            ))
        })?;
        let (read_half, mut write_half) = stream.into_split();
        let mut encoded = serde_json::to_vec(req)
            .map_err(|err| AdapterError::Mcp(format!("encode bridge request: {err}")))?;
        encoded.push(b'\n');
        write_half
            .write_all(&encoded)
            .await
            .map_err(|err| AdapterError::Mcp(format!("write bridge request: {err}")))?;
        write_half
            .flush()
            .await
            .map_err(|err| AdapterError::Mcp(format!("flush bridge request: {err}")))?;

        let mut reader = BufReader::new(read_half);
        let line = read_bounded_line(&mut reader, MAX_BRIDGE_LINE_BYTES)
            .await
            .map_err(|err| AdapterError::Mcp(format!("read bridge response: {err}")))?
            .ok_or_else(|| AdapterError::Mcp("harness-mcp bridge closed connection".to_owned()))?;
        serde_json::from_str::<BridgeResponse>(line.trim())
            .map_err(|err| AdapterError::Mcp(format!("decode bridge response: {err}")))
    }
}

#[async_trait]
impl HarnessMcpBackend for BridgeClientBackend {
    async fn list_tools(&self) -> AdapterResult<Vec<ToolSpec>> {
        match self
            .roundtrip(&BridgeRequest::ListTools {
                token: self.token.clone(),
            })
            .await?
        {
            BridgeResponse::Tools { tools } => Ok(tools),
            BridgeResponse::Error { message } => Err(AdapterError::Mcp(message)),
            BridgeResponse::Output { .. } => {
                Err(AdapterError::Mcp("unexpected bridge response for list_tools".to_owned()))
            }
        }
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> AdapterResult<ToolOutput> {
        match self
            .roundtrip(&BridgeRequest::CallTool {
                token: self.token.clone(),
                name: name.to_owned(),
                arguments,
                agent_id: self.agent_id.clone(),
            })
            .await?
        {
            BridgeResponse::Output { output } => Ok(output),
            BridgeResponse::Error { message } => Err(AdapterError::Mcp(message)),
            BridgeResponse::Tools { .. } => {
                Err(AdapterError::Mcp("unexpected bridge response for call_tool".to_owned()))
            }
        }
    }
}

pub async fn exec_harness_mcp(args: HarnessMcpArgs) -> Result<()> {
    let backend = BridgeClientBackend {
        addr: args.addr,
        token: args.token,
        agent_id: args.agent_id,
    };
    HarnessMcpServer::new(Arc::new(backend))
        .serve_stdio(CancellationToken::new())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{BudgetLimits, DefaultSessionState, InMemoryEventLog, Tool};
    use serde_json::json;

    struct DummyControlTool(&'static str);

    #[async_trait]
    impl Tool for DummyControlTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(
                self.0,
                format!("dummy {}", self.0),
                BTreeMap::from([("type".to_owned(), json!("object"))]),
            )
            .with_read_only(self.0 == "harness_status")
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> qioqio_core::CoreResult<ToolOutput> {
            Ok(ToolOutput::ok(json!({ "tool": self.0, "args": args }).to_string()))
        }
    }

    #[tokio::test]
    async fn bridge_lists_only_allowlisted_tools_and_enforces_token() {
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(DummyControlTool("switch_scenario"))).unwrap();
        reg.register_builtin(Arc::new(DummyControlTool("harness_status"))).unwrap();
        reg.register_builtin(Arc::new(DummyControlTool("bash_pty"))).unwrap();
        let reg = Arc::new(StdRwLock::new(reg));
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::new(InMemoryEventLog::new()),
            BudgetLimits::default(),
            Vec::new(),
        ));

        let bridge = HarnessMcpBridge::try_start(
            reg,
            session,
            std::env::temp_dir(),
            None,
            SessionId::new(),
        )
        .unwrap()
        .expect("bridge must start under tokio");

        let client = BridgeClientBackend {
            addr: bridge.addr().to_string(),
            token: bridge.token().to_owned(),
            agent_id: "worker".to_owned(),
        };
        let tools = client.list_tools().await.unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["switch_scenario", "harness_status"]);

        let ok_out = client
            .call_tool("harness_status", json!({"section": "all"}))
            .await
            .unwrap();
        assert!(!ok_out.is_error);
        assert!(ok_out.content.contains("harness_status"));

        // Unlisted tool must be rejected even if registered in ToolRegistry.
        let err = client
            .call_tool("bash_pty", json!({"command": "id"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not allowed"), "err={err}");

        // Invalid token must be rejected.
        let bad_client = BridgeClientBackend {
            addr: bridge.addr().to_string(),
            token: "wrong-token".to_owned(),
            agent_id: "worker".to_owned(),
        };
        let auth_err = bad_client.list_tools().await.unwrap_err();
        assert!(auth_err.to_string().contains("unauthorized"), "err={auth_err}");
    }
}
