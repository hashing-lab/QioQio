use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use rmcp::{
    RoleClient, ServiceExt as _,
    model::{CallToolRequestParams, CallToolResult},
    service::{Peer, RunningService},
    transport::TokioChildProcess,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{AdapterError, AdapterResult};
use crate::mcp_http::{
    HttpMcpSession, HttpMcpToolAdapter, McpProbeResult, McpProbedItem, McpProbedTool,
};

const STDIO_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const STDIO_LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(30);
const STDIO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    Stdio,
    StreamableHttp,
    Sse,
}

impl McpTransport {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::StreamableHttp => "streamable_http",
            Self::Sse => "sse",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default)]
    pub transport: McpTransport,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    pub tool_prefix: Option<String>,
    pub deferred_tools: bool,
    pub tags: Vec<String>,
}

impl McpServerConfig {
    pub fn new(name: impl Into<String>, command: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            transport: McpTransport::Stdio,
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            tool_prefix: None,
            deferred_tools: false,
            tags: Vec::new(),
        }
    }

    pub fn new_http(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            transport: McpTransport::StreamableHttp,
            command: PathBuf::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: Some(url.into()),
            headers: BTreeMap::new(),
            tool_prefix: None,
            deferred_tools: false,
            tags: Vec::new(),
        }
    }

    pub fn new_sse(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            transport: McpTransport::Sse,
            command: PathBuf::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            url: Some(url.into()),
            headers: BTreeMap::new(),
            tool_prefix: None,
            deferred_tools: false,
            tags: Vec::new(),
        }
    }

    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(key.into(), value.into());
        self
    }

    pub fn with_headers<I, K, V>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.headers
            .extend(headers.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn with_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn with_envs<I, K, V>(mut self, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.env
            .extend(env.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_tool_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.tool_prefix = Some(prefix.into());
        self
    }

    pub fn with_deferred_tools(mut self, deferred: bool) -> Self {
        self.deferred_tools = deferred;
        self
    }

    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }
}

pub struct McpToolAdapter {
    server_name: String,
    remote_name: String,
    spec: ToolSpec,
    read_only: bool,
    peer: Peer<RoleClient>,
}

impl McpToolAdapter {
    fn from_rmcp_tool(
        server_name: &str,
        tool: rmcp::model::Tool,
        tool_prefix: Option<&str>,
        deferred: bool,
        tags: &[String],
        peer: Peer<RoleClient>,
    ) -> Self {
        let remote_name = tool.name.to_string();
        let local_name = match tool_prefix {
            Some(prefix) => format!("{prefix}{remote_name}"),
            None => remote_name.clone(),
        };
        let description = tool
            .description
            .as_deref()
            .unwrap_or("")
            .to_owned();
        let schema_map: BTreeMap<String, Value> = tool
            .input_schema
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let read_only = tool
            .annotations
            .as_ref()
            .and_then(|a| a.read_only_hint)
            .unwrap_or(false);

        let mut merged_tags = vec![format!("mcp:{server_name}")];
        merged_tags.extend(tags.iter().cloned());

        let spec = ToolSpec::new(local_name, description, schema_map)
            .with_read_only(read_only)
            .with_deferred(deferred)
            .with_tags(merged_tags);

        Self {
            server_name: server_name.to_owned(),
            remote_name,
            spec,
            read_only,
            peer,
        }
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn remote_name(&self) -> &str {
        &self.remote_name
    }
}

fn call_tool_result_to_output(server_name: &str, result: CallToolResult) -> ToolOutput {
    let mut parts = Vec::new();
    for block in &result.content {
        if let Some(text) = block.as_text() {
            parts.push(text.text.clone());
        } else if let Ok(json_str) = serde_json::to_string(block) {
            parts.push(json_str);
        }
    }

    let content = if !parts.is_empty() {
        parts.join("\n")
    } else if let Some(structured) = &result.structured_content {
        structured.to_string()
    } else {
        String::new()
    };

    let mut output = if result.is_error.unwrap_or(false) {
        ToolOutput::err(content)
    } else {
        ToolOutput::ok(content)
    };

    output = output.with_metadata("mcp_server", Value::String(server_name.to_owned()));
    if let Some(structured) = result.structured_content {
        output = output.with_metadata("structured_content", structured);
    }
    output
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.read_only
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let arguments: Option<Map<String, Value>> = match args {
            Value::Object(map) => Some(map),
            Value::Null => None,
            other => {
                return Ok(ToolOutput::err(format!(
                    "MCP tool '{}' requires JSON object arguments, got {}",
                    self.spec.name, other
                )));
            }
        };

        let mut params = CallToolRequestParams::new(self.remote_name.clone());
        if let Some(map) = arguments {
            params = params.with_arguments(map);
        }

        let call_fut = self.peer.call_tool(params);
        let result = if let Some(mut cancel_rx) = ctx.cancel.clone() {
            tokio::select! {
                biased;
                _ = async {
                    loop {
                        if *cancel_rx.borrow() {
                            break;
                        }
                        if cancel_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => return Err(CoreError::Cancelled),
                res = call_fut => res,
            }
        } else {
            call_fut.await
        };

        match result {
            Ok(tool_res) => Ok(call_tool_result_to_output(&self.server_name, tool_res)),
            Err(err) => Err(CoreError::tool(&self.spec.name, err.to_string())),
        }
    }
}

enum ConnectedMcpTransport {
    Rmcp {
        running: RunningService<RoleClient, ()>,
        cancel: CancellationToken,
        stderr_task: Option<JoinHandle<()>>,
    },
    Http {
        session: Arc<HttpMcpSession>,
    },
}

struct ConnectedMcpServer {
    transport: ConnectedMcpTransport,
    tool_names: Vec<String>,
}

#[derive(Default)]
pub struct McpClientManager {
    servers: Mutex<HashMap<String, ConnectedMcpServer>>,
}

impl McpClientManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Connects an MCP server over whichever transport (`stdio`, `streamable_http`, or `sse`)
    /// is configured in `config` and returns its adapted [`Tool`]s.
    pub async fn connect(&self, config: McpServerConfig) -> AdapterResult<Vec<Arc<dyn Tool>>> {
        match config.transport {
            McpTransport::Stdio => self.connect_stdio(config).await,
            McpTransport::StreamableHttp | McpTransport::Sse => self.connect_http(config).await,
        }
    }

    /// Connects a remote `streamable_http` or legacy `sse` MCP server and adapts its tools.
    pub async fn connect_http(&self, config: McpServerConfig) -> AdapterResult<Vec<Arc<dyn Tool>>> {
        self.ensure_not_connected(&config.name).await?;
        let url = config.url.clone().ok_or_else(|| {
            AdapterError::InvalidConfig(format!(
                "MCP server '{}' missing URL for {} transport",
                config.name,
                config.transport.as_str()
            ))
        })?;
        let (session, _init) =
            HttpMcpSession::connect(config.transport, url, config.headers.clone()).await?;
        let remote_tools = match session.list_tools().await {
            Ok(tools) => tools,
            Err(err) => {
                session.shutdown().await;
                return Err(err);
            }
        };

        let mut adapted: Vec<Arc<dyn Tool>> = Vec::with_capacity(remote_tools.len());
        let mut tool_names = Vec::with_capacity(remote_tools.len());
        for raw_tool in &remote_tools {
            if let Some(adapter) = HttpMcpToolAdapter::from_json_tool(
                &config.name,
                raw_tool,
                config.tool_prefix.as_deref(),
                config.deferred_tools,
                &config.tags,
                Arc::clone(&session),
            ) {
                tool_names.push(adapter.spec().name);
                adapted.push(Arc::new(adapter));
            }
        }

        let mut guard = self.servers.lock().await;
        if guard.contains_key(&config.name) {
            session.shutdown().await;
            return Err(AdapterError::InvalidConfig(format!(
                "MCP server '{}' was connected concurrently",
                config.name
            )));
        }
        guard.insert(
            config.name,
            ConnectedMcpServer {
                transport: ConnectedMcpTransport::Http { session },
                tool_names,
            },
        );
        Ok(adapted)
    }

    pub(crate) async fn probe_stdio(&self, config: McpServerConfig) -> AdapterResult<McpProbeResult> {
        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .envs(&config.env)
            .kill_on_drop(true);
        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }
        let (transport, stderr_opt) = TokioChildProcess::builder(cmd)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                AdapterError::Mcp(format!(
                    "failed to spawn MCP server '{}' ({}): {err}",
                    config.name,
                    config.command.display()
                ))
            })?;
        let stderr_task = stderr_opt.map(|stderr| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(_)) = lines.next_line().await {}
            })
        });
        let cancel = CancellationToken::new();
        let running = match tokio::time::timeout(
            Duration::from_secs(20),
            ().serve_with_ct(transport, cancel.clone()),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                if let Some(h) = stderr_task {
                    h.abort();
                }
                return Err(AdapterError::Mcp(format!(
                    "MCP handshake failed for server '{}': {err}",
                    config.name
                )));
            }
            Err(_) => {
                cancel.cancel();
                if let Some(h) = stderr_task {
                    h.abort();
                }
                return Err(AdapterError::Mcp(format!(
                    "MCP handshake timed out for server '{}'",
                    config.name
                )));
            }
        };

        let server_info = running.peer_info();
        let server_name = server_info
            .as_deref()
            .and_then(|i| i.server_info.as_ref())
            .map(|s| s.name.clone())
            .unwrap_or_else(|| config.name.clone());
        let server_version = server_info
            .as_deref()
            .and_then(|i| i.server_info.as_ref())
            .map(|s| s.version.clone())
            .unwrap_or_default();
        let protocol_version = server_info
            .as_deref()
            .map(|i| i.protocol_version.to_string())
            .unwrap_or_default();

        let rpc_timeout = Duration::from_secs(15);
        let tools_res = tokio::time::timeout(rpc_timeout, running.list_all_tools())
            .await
            .map_err(|_| AdapterError::Mcp("tools/list timed out".into()))?;
        let resources_res = tokio::time::timeout(rpc_timeout, running.list_all_resources())
            .await
            .unwrap_or_else(|_| Ok(Vec::new()));
        let prompts_res = tokio::time::timeout(rpc_timeout, running.list_all_prompts())
            .await
            .unwrap_or_else(|_| Ok(Vec::new()));

        cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), running.cancel()).await;
        if let Some(h) = stderr_task {
            h.abort();
        }

        let tools = tools_res
            .map_err(|e| AdapterError::Mcp(format!("tools/list failed: {e}")))?
            .into_iter()
            .map(|t| McpProbedTool {
                name: t.name.to_string(),
                description: t.description.as_deref().unwrap_or("").to_owned(),
                read_only: t
                    .annotations
                    .as_ref()
                    .and_then(|a| a.read_only_hint)
                    .unwrap_or(false),
            })
            .collect();
        let resources = resources_res
            .unwrap_or_default()
            .into_iter()
            .map(|r| McpProbedItem {
                name: r.name.clone(),
                description: r.description.clone().unwrap_or_default(),
                uri: Some(r.uri.clone()),
            })
            .collect();
        let prompts = prompts_res
            .unwrap_or_default()
            .into_iter()
            .map(|p| McpProbedItem {
                name: p.name,
                description: p.description.unwrap_or_default(),
                uri: None,
            })
            .collect();

        Ok(McpProbeResult {
            server_name,
            server_version,
            protocol_version,
            transport: "stdio".into(),
            latency_ms: 0,
            tools,
            resources,
            prompts,
        })
    }

    pub async fn connect_stdio(&self, config: McpServerConfig) -> AdapterResult<Vec<Arc<dyn Tool>>> {
        self.ensure_not_connected(&config.name).await?;

        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .envs(&config.env)
            .kill_on_drop(true);
        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        }

        let (transport, stderr_opt) = TokioChildProcess::builder(cmd)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| {
                AdapterError::Mcp(format!(
                    "failed to spawn MCP server '{}' ({}): {err}",
                    config.name,
                    config.command.display()
                ))
            })?;

        let stderr_task = stderr_opt.map(|stderr| {
            let server_name = config.name.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                loop {
                    match lines.next_line().await {
                        Ok(Some(line)) => {
                            tracing::debug!(mcp_server = %server_name, stream = "stderr", "{line}");
                        }
                        Ok(None) => break,
                        Err(err) => {
                            tracing::warn!(mcp_server = %server_name, error = %err, "MCP stderr reader error");
                            break;
                        }
                    }
                }
            })
        });

        let cancel = CancellationToken::new();
        let running = match tokio::time::timeout(
            STDIO_HANDSHAKE_TIMEOUT,
            ().serve_with_ct(transport, cancel.clone()),
        )
        .await
        {
            Ok(Ok(running)) => running,
            Ok(Err(err)) => {
                cancel.cancel();
                if let Some(handle) = stderr_task {
                    handle.abort();
                }
                return Err(AdapterError::Mcp(format!(
                    "MCP handshake failed for server '{}': {err}",
                    config.name
                )));
            }
            Err(_) => {
                cancel.cancel();
                if let Some(handle) = stderr_task {
                    handle.abort();
                }
                return Err(AdapterError::Mcp(format!(
                    "MCP handshake timed out after {}s for server '{}'",
                    STDIO_HANDSHAKE_TIMEOUT.as_secs(),
                    config.name
                )));
            }
        };

        self.finalize_connection(
            config.name,
            running,
            cancel,
            config.tool_prefix.as_deref(),
            config.deferred_tools,
            &config.tags,
            stderr_task,
        )
        .await
    }

    pub async fn connect_stream<S>(
        &self,
        server_name: impl Into<String>,
        stream: S,
        tool_prefix: Option<String>,
        deferred_tools: bool,
        tags: Vec<String>,
    ) -> AdapterResult<Vec<Arc<dyn Tool>>>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let server_name = server_name.into();
        self.ensure_not_connected(&server_name).await?;

        let cancel = CancellationToken::new();
        let running = ()
            .serve_with_ct(stream, cancel.clone())
            .await
            .map_err(|err| {
                AdapterError::Mcp(format!(
                    "MCP stream handshake failed for server '{server_name}': {err}"
                ))
            })?;

        self.finalize_connection(
            server_name,
            running,
            cancel,
            tool_prefix.as_deref(),
            deferred_tools,
            &tags,
            None,
        )
        .await
    }

    async fn ensure_not_connected(&self, server_name: &str) -> AdapterResult<()> {
        let guard = self.servers.lock().await;
        if guard.contains_key(server_name) {
            return Err(AdapterError::InvalidConfig(format!(
                "MCP server '{server_name}' is already connected"
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_connection(
        &self,
        server_name: String,
        running: RunningService<RoleClient, ()>,
        cancel: CancellationToken,
        tool_prefix: Option<&str>,
        deferred_tools: bool,
        tags: &[String],
        stderr_task: Option<JoinHandle<()>>,
    ) -> AdapterResult<Vec<Arc<dyn Tool>>> {
        let remote_tools =
            match tokio::time::timeout(STDIO_LIST_TOOLS_TIMEOUT, running.list_all_tools()).await {
                Ok(Ok(tools)) => tools,
                Ok(Err(err)) => {
                    cancel.cancel();
                    let _ = tokio::time::timeout(STDIO_CLOSE_TIMEOUT, running.cancel()).await;
                    if let Some(handle) = stderr_task {
                        handle.abort();
                    }
                    return Err(AdapterError::Mcp(format!(
                        "failed to list tools from MCP server '{server_name}': {err}"
                    )));
                }
                Err(_) => {
                    cancel.cancel();
                    let _ = tokio::time::timeout(STDIO_CLOSE_TIMEOUT, running.cancel()).await;
                    if let Some(handle) = stderr_task {
                        handle.abort();
                    }
                    return Err(AdapterError::Mcp(format!(
                        "timed out after {}s listing tools from MCP server '{server_name}'",
                        STDIO_LIST_TOOLS_TIMEOUT.as_secs()
                    )));
                }
            };

        let peer = running.peer().clone();
        let mut adapted: Vec<Arc<dyn Tool>> = Vec::with_capacity(remote_tools.len());
        let mut tool_names = Vec::with_capacity(remote_tools.len());

        for rmcp_tool in remote_tools {
            let adapter = McpToolAdapter::from_rmcp_tool(
                &server_name,
                rmcp_tool,
                tool_prefix,
                deferred_tools,
                tags,
                peer.clone(),
            );
            tool_names.push(adapter.spec().name);
            adapted.push(Arc::new(adapter));
        }

        let mut guard = self.servers.lock().await;
        if guard.contains_key(&server_name) {
            cancel.cancel();
            let _ = running.cancel().await;
            if let Some(handle) = stderr_task {
                handle.abort();
            }
            return Err(AdapterError::InvalidConfig(format!(
                "MCP server '{server_name}' was connected concurrently"
            )));
        }
        guard.insert(
            server_name,
            ConnectedMcpServer {
                transport: ConnectedMcpTransport::Rmcp {
                    running,
                    cancel,
                    stderr_task,
                },
                tool_names,
            },
        );

        Ok(adapted)
    }

    async fn register_tools_atomically(
        &self,
        server_name: &str,
        tools: Vec<Arc<dyn Tool>>,
        registry: &mut ToolRegistry,
    ) -> AdapterResult<Vec<String>> {
        let mut seen = HashSet::with_capacity(tools.len());
        for tool in &tools {
            let name = tool.spec().name;
            if !seen.insert(name.clone()) || registry.contains(&name) {
                let _ = self.disconnect(server_name).await;
                return Err(AdapterError::Core(CoreError::Conflict(format!(
                    "tool '{name}' is already registered"
                ))));
            }
        }

        let mut registered: Vec<String> = Vec::with_capacity(tools.len());
        for tool in tools {
            let name = tool.spec().name;
            if let Err(err) = registry.register(tool) {
                for rollback_name in &registered {
                    registry.unregister(rollback_name);
                }
                let _ = self.disconnect(server_name).await;
                return Err(AdapterError::Core(err));
            }
            registered.push(name);
        }
        Ok(registered)
    }

    pub async fn register_into(
        &self,
        config: McpServerConfig,
        registry: &mut ToolRegistry,
    ) -> AdapterResult<Vec<String>> {
        let server_name = config.name.clone();
        let tools = self.connect(config).await?;
        self.register_tools_atomically(&server_name, tools, registry)
            .await
    }

    pub async fn register_stream_into<S>(
        &self,
        server_name: impl Into<String>,
        stream: S,
        tool_prefix: Option<String>,
        deferred_tools: bool,
        tags: Vec<String>,
        registry: &mut ToolRegistry,
    ) -> AdapterResult<Vec<String>>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let server_name = server_name.into();
        let tools = self
            .connect_stream(
                server_name.clone(),
                stream,
                tool_prefix,
                deferred_tools,
                tags,
            )
            .await?;
        self.register_tools_atomically(&server_name, tools, registry)
            .await
    }

    pub async fn list_servers(&self) -> Vec<String> {
        let guard = self.servers.lock().await;
        guard.keys().cloned().collect()
    }

    pub async fn server_tools(&self, server_name: &str) -> Option<Vec<String>> {
        let guard = self.servers.lock().await;
        guard.get(server_name).map(|s| s.tool_names.clone())
    }

    pub async fn disconnect(&self, server_name: &str) -> AdapterResult<bool> {
        let removed = {
            let mut guard = self.servers.lock().await;
            guard.remove(server_name)
        };
        if let Some(conn) = removed {
            match conn.transport {
                ConnectedMcpTransport::Rmcp {
                    mut running,
                    cancel,
                    stderr_task,
                } => {
                    cancel.cancel();
                    let close_res = match tokio::time::timeout(STDIO_CLOSE_TIMEOUT, running.close())
                        .await
                    {
                        Ok(Ok(_)) => Ok(()),
                        Ok(Err(err)) => Err(AdapterError::Mcp(format!(
                            "failed to close MCP server '{server_name}': {err}"
                        ))),
                        Err(_) => {
                            tracing::warn!(
                                mcp_server = %server_name,
                                timeout_secs = STDIO_CLOSE_TIMEOUT.as_secs(),
                                "timed out closing MCP server; dropping child handle"
                            );
                            Ok(())
                        }
                    };
                    if let Some(mut handle) = stderr_task
                        && tokio::time::timeout(Duration::from_millis(100), &mut handle)
                            .await
                            .is_err()
                    {
                        handle.abort();
                    }
                    close_res?;
                }
                ConnectedMcpTransport::Http { session } => {
                    session.shutdown().await;
                }
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn shutdown_all(&self) -> AdapterResult<()> {
        let drained: Vec<(String, ConnectedMcpServer)> = {
            let mut guard = self.servers.lock().await;
            guard.drain().collect()
        };
        let mut first_err: Option<AdapterError> = None;
        for (name, conn) in drained {
            match conn.transport {
                ConnectedMcpTransport::Rmcp {
                    mut running,
                    cancel,
                    stderr_task,
                } => {
                    cancel.cancel();
                    match tokio::time::timeout(STDIO_CLOSE_TIMEOUT, running.close()).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) if first_err.is_none() => {
                            first_err = Some(AdapterError::Mcp(format!(
                                "failed to close MCP server '{name}': {err}"
                            )));
                        }
                        Ok(Err(_)) => {}
                        Err(_) => {
                            tracing::warn!(
                                mcp_server = %name,
                                timeout_secs = STDIO_CLOSE_TIMEOUT.as_secs(),
                                "timed out closing MCP server during shutdown; dropping child handle"
                            );
                        }
                    }
                    if let Some(mut handle) = stderr_task
                        && tokio::time::timeout(Duration::from_millis(100), &mut handle)
                            .await
                            .is_err()
                    {
                        handle.abort();
                    }
                }
                ConnectedMcpTransport::Http { session } => {
                    session.shutdown().await;
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}
