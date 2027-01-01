//! 真实 MCP Client Manager：支持 `stdio`、`streamable_http` 与兼容 `sse` 传输。
//!
//! 安全边界：
//! - 扫描外部 Agent 配置时**绝不**自动连接或派生任何 MCP 子进程；
//! - 连接前必须验证 `authorized == true` 且治理策略允许；
//! - 私有环境变量、Header 凭据与 URL 覆盖保存在 `<home>/config/mcp-secrets.json` (0600)，
//!   **绝不**写入 `CapabilitySnapshot`、日志或事件；
//! - 所有 JSON-RPC 调用均支持超时、取消以及 `notifications/tools/list_changed` 动态刷新。

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

use crate::capabilities::{
    CapabilityStore, DiscoveredMcpRecord, LiveMcpRuntimeState, McpDeclaredItem,
    mcp_tool_id_for_item, sanitize_mcp_args, sanitize_mcp_command_or_url,
};
use crate::events::now_unix_ms;
use crate::paths::write_private_atomic;
use crate::tool_runtime::{ToolContext, ToolFuture, ToolHandler, ToolRuntime};

const MCP_REQUEST_TIMEOUT_MS: u64 = 25_000;
const MAX_LIST_PAGES: usize = 20;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDERR_LINES: usize = 20;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerSecretsEntry {
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_override: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct McpSecretsDoc {
    version: u32,
    servers: BTreeMap<String, McpServerSecretsEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSecretsSummary {
    pub server_id: String,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
    pub has_url_override: bool,
    pub has_args_override: bool,
}

enum TransportClient {
    Stdio(Arc<StdioTransport>),
    StreamableHttp(Arc<StreamableHttpTransport>),
    LegacySse(Arc<LegacySseTransport>),
}

impl TransportClient {
    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(t) => t.request(method, params, timeout_ms, None).await,
            Self::StreamableHttp(t) => t.request(method, params, timeout_ms, None).await,
            Self::LegacySse(t) => t.request(method, params, timeout_ms, None).await,
        }
    }

    async fn request_cancellable(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(t) => t.request(method, params, timeout_ms, Some(cancel_rx)).await,
            Self::StreamableHttp(t) => t.request(method, params, timeout_ms, Some(cancel_rx)).await,
            Self::LegacySse(t) => t.request(method, params, timeout_ms, Some(cancel_rx)).await,
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        match self {
            Self::Stdio(t) => t.notify(method, params).await,
            Self::StreamableHttp(t) => t.notify(method, params).await,
            Self::LegacySse(t) => t.notify(method, params).await,
        }
    }

    async fn shutdown(&self) {
        match self {
            Self::Stdio(t) => t.shutdown().await,
            Self::StreamableHttp(t) => t.shutdown().await,
            Self::LegacySse(t) => t.shutdown().await,
        }
    }
}

struct ActiveMcpConnection {
    _server: DiscoveredMcpRecord,
    transport: TransportClient,
    watcher_task: Option<tokio::task::JoinHandle<()>>,
}

/// 真实 MCP Client Manager（连接生命周期、工具拉取、动态注/销与私有 Secrets 管理）。
pub struct McpClientManager {
    secrets_path: PathBuf,
    secrets_lock: StdMutex<BTreeMap<String, McpServerSecretsEntry>>,
    capabilities: Arc<CapabilityStore>,
    tool_runtime: Arc<ToolRuntime>,
    http_client: wreq::Client,
    sse_http_client: wreq::Client,
    connections: AsyncMutex<BTreeMap<String, Arc<ActiveMcpConnection>>>,
}

impl McpClientManager {
    #[must_use]
    pub fn new(
        secrets_path: PathBuf,
        capabilities: Arc<CapabilityStore>,
        tool_runtime: Arc<ToolRuntime>,
    ) -> Arc<Self> {
        let loaded = fs::read_to_string(&secrets_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<McpSecretsDoc>(&raw).ok())
            .map(|d| d.servers)
            .unwrap_or_default();
        let http_client = wreq::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| wreq::Client::new());
        // Legacy SSE 长连接不可设置整体 `.timeout()`，否则空闲 60s 后流会被强制截断。
        let sse_http_client = wreq::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| wreq::Client::new());
        Arc::new(Self {
            secrets_path,
            secrets_lock: StdMutex::new(loaded),
            capabilities,
            tool_runtime,
            http_client,
            sse_http_client,
            connections: AsyncMutex::new(BTreeMap::new()),
        })
    }

    /// 原子写入某个 MCP Server 的私有环境变量 / HTTP Header 凭据（0600，不返回明文）。
    ///
    /// # Errors
    /// 参数非法或写盘失败时返回错误。
    pub fn set_server_secrets(
        &self,
        server_id: &str,
        entry: McpServerSecretsEntry,
    ) -> Result<McpSecretsSummary, String> {
        if server_id.trim().is_empty() {
            return Err("serverId cannot be empty".into());
        }
        let mut guard = self
            .secrets_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(server_id.to_string(), entry.clone());
        let doc = McpSecretsDoc {
            version: 1,
            servers: guard.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&doc)
            .map_err(|e| format!("serialize mcp secrets failed: {e}"))?;
        write_private_atomic(&self.secrets_path, &bytes)
            .map_err(|e| format!("persist mcp secrets failed: {e}"))?;
        Ok(summarize_secrets(server_id, Some(&entry)))
    }

    #[must_use]
    pub fn server_secrets_summary(&self, server_id: &str) -> McpSecretsSummary {
        let guard = self
            .secrets_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        summarize_secrets(server_id, guard.get(server_id))
    }

    /// 显式连接已授权并被策略允许的 MCP Server，执行 initialize + tools/resources/prompts 拉取并注册真实 Handler。
    ///
    /// # Errors
    /// 未授权、策略禁止、秘密凭据缺失、传输失败或握手失败时返回明确错误并清理状态。
    pub async fn connect(self: &Arc<Self>, server_id: &str) -> Result<DiscoveredMcpRecord, String> {
        let srv = self.capabilities.ensure_mcp_connect_allowed(server_id)?;

        // 先断开旧连接，避免重复进程或旧工具残留。
        self.disconnect(server_id).await;

        let secrets = self
            .secrets_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(server_id)
            .cloned()
            .unwrap_or_default();
        let resolved = resolve_connect_target(&srv, &secrets)?;

        let (list_changed_tx, mut list_changed_rx) = tokio::sync::mpsc::channel::<()>(8);

        let transport = match resolved.transport.as_str() {
            "stdio" => {
                let t = StdioTransport::spawn(
                    &resolved.command_or_url,
                    &resolved.args,
                    &resolved.env,
                    list_changed_tx,
                )
                .await?;
                TransportClient::Stdio(t)
            }
            "streamable_http" => {
                let t = StreamableHttpTransport::new(
                    self.http_client.clone(),
                    resolved.command_or_url,
                    resolved.headers,
                    list_changed_tx,
                );
                TransportClient::StreamableHttp(t)
            }
            "sse" => {
                let t = LegacySseTransport::connect(
                    &self.sse_http_client,
                    self.http_client.clone(),
                    resolved.command_or_url,
                    resolved.headers,
                    list_changed_tx,
                )
                .await?;
                TransportClient::LegacySse(t)
            }
            other => {
                let msg = format!("unsupported MCP transport '{other}'");
                self.record_connect_error(server_id, &msg);
                return Err(msg);
            }
        };

        let init_res = transport
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "qioqio-mcp-client",
                        "version": crate::VERSION,
                    }
                })),
                MCP_REQUEST_TIMEOUT_MS,
            )
            .await;

        let init_val = match init_res {
            Ok(v) => v,
            Err(err) => {
                transport.shutdown().await;
                self.record_connect_error(server_id, &err);
                return Err(err);
            }
        };
        let _ = transport.notify("notifications/initialized", None).await;

        let fetch_res = fetch_server_inventory(&transport, &init_val).await;
        let (declared_tools, declared_resources, declared_prompts) = match fetch_res {
            Ok(tuple) => tuple,
            Err(err) => {
                transport.shutdown().await;
                self.record_connect_error(server_id, &err);
                return Err(err);
            }
        };

        let mgr_weak = Arc::downgrade(self);
        let sid_owned = server_id.to_string();
        let watcher_task = tokio::spawn(async move {
            while list_changed_rx.recv().await.is_some() {
                let Some(mgr) = mgr_weak.upgrade() else {
                    break;
                };
                if let Err(err) = mgr.refresh_server(&sid_owned).await {
                    if mgr
                        .capabilities
                        .ensure_mcp_connect_allowed(&sid_owned)
                        .is_err()
                    {
                        break;
                    }
                    mgr.record_connect_error(&sid_owned, &err);
                }
            }
        });

        let conn = Arc::new(ActiveMcpConnection {
            _server: srv.clone(),
            transport,
            watcher_task: Some(watcher_task),
        });
        // Re-check authorization/policy right before inserting live connection to close spawn/handshake TOCTOU.
        if let Err(err) = self.capabilities.ensure_mcp_connect_allowed(server_id) {
            if let Some(handle) = &conn.watcher_task {
                handle.abort();
            }
            conn.transport.shutdown().await;
            self.record_connect_error(server_id, &err);
            return Err(err);
        }
        {
            let mut conns = self.connections.lock().await;
            conns.insert(server_id.to_string(), Arc::clone(&conn));
        }

        self.apply_connected_inventory(
            server_id,
            declared_tools,
            declared_resources,
            declared_prompts,
        );

        let updated = self
            .capabilities
            .snapshot()
            .mcp_servers
            .into_iter()
            .find(|m| m.id == server_id)
            .ok_or_else(|| format!("MCP server '{server_id}' missing after connect"))?;
        Ok(updated)
    }

    /// 刷新已连接 MCP Server 的 tools/resources/prompts 列表并热同步到 `ToolRuntime`。
    ///
    /// # Errors
    /// Server 未连接或刷新请求失败。
    pub async fn refresh_server(
        self: &Arc<Self>,
        server_id: &str,
    ) -> Result<DiscoveredMcpRecord, String> {
        self.capabilities.ensure_mcp_connect_allowed(server_id)?;
        let conn = {
            let conns = self.connections.lock().await;
            conns
                .get(server_id)
                .cloned()
                .ok_or_else(|| format!("MCP server '{server_id}' is not connected"))?
        };
        let (tools, resources, prompts) = fetch_server_inventory(
            &conn.transport,
            &json!({ "capabilities": { "tools": {}, "resources": {}, "prompts": {} } }),
        )
        .await?;
        self.capabilities.ensure_mcp_connect_allowed(server_id)?;
        self.apply_connected_inventory(server_id, tools, resources, prompts);
        self.capabilities
            .snapshot()
            .mcp_servers
            .into_iter()
            .find(|m| m.id == server_id)
            .ok_or_else(|| format!("MCP server '{server_id}' not found"))
    }

    /// 断开指定 MCP Server：撤销动态注册的 ToolHandler、取消相关执行、关闭传输与子进程。
    pub async fn disconnect(&self, server_id: &str) {
        let existing = {
            let mut conns = self.connections.lock().await;
            conns.remove(server_id)
        };
        self.tool_runtime
            .unregister_handlers_by_mcp_server(server_id);
        self.capabilities
            .clear_live_mcp_state(server_id, now_unix_ms());
        if let Some(conn) = existing {
            if let Some(handle) = &conn.watcher_task {
                handle.abort();
            }
            conn.transport.shutdown().await;
        }
    }

    /// 断开不再被授权或已被策略禁用的所有活跃 MCP Server。
    pub async fn disconnect_blocked_servers(&self) {
        let active_ids: Vec<String> = {
            let conns = self.connections.lock().await;
            conns.keys().cloned().collect()
        };
        for id in active_ids {
            if self.capabilities.ensure_mcp_connect_allowed(&id).is_err() {
                self.disconnect(&id).await;
            }
        }
    }

    /// 停机全量清理所有 MCP 子进程与 HTTP 会话。
    pub async fn disconnect_all(&self) {
        let ids: Vec<String> = {
            let conns = self.connections.lock().await;
            conns.keys().cloned().collect()
        };
        for id in ids {
            self.disconnect(&id).await;
        }
    }

    async fn call_tool(
        &self,
        server_id: &str,
        tool_name: &str,
        args: Value,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<Value, String> {
        self.capabilities.ensure_mcp_connect_allowed(server_id)?;
        let conn = {
            let conns = self.connections.lock().await;
            conns
                .get(server_id)
                .cloned()
                .ok_or_else(|| format!("MCP server '{server_id}' is not connected"))?
        };
        conn.transport
            .request_cancellable(
                "tools/call",
                Some(json!({
                    "name": tool_name,
                    "arguments": args,
                })),
                MCP_REQUEST_TIMEOUT_MS,
                &mut cancel_rx,
            )
            .await
    }

    fn apply_connected_inventory(
        self: &Arc<Self>,
        server_id: &str,
        declared_tools: Vec<McpDeclaredItem>,
        declared_resources: Vec<McpDeclaredItem>,
        declared_prompts: Vec<McpDeclaredItem>,
    ) {
        let entries: Vec<(String, Arc<dyn ToolHandler>)> = declared_tools
            .iter()
            .map(|item| {
                let tool_id = mcp_tool_id_for_item(server_id, &item.name, &declared_tools);
                let handler: Arc<dyn ToolHandler> = Arc::new(McpToolHandler {
                    manager: Arc::clone(self),
                    server_id: server_id.to_string(),
                    tool_name: item.name.clone(),
                });
                (tool_id, handler)
            })
            .collect();
        self.tool_runtime
            .replace_mcp_handlers_batch(server_id, entries);
        self.capabilities.set_live_mcp_state(
            server_id,
            LiveMcpRuntimeState {
                connection_status: "connected".into(),
                declared_tools,
                declared_resources,
                declared_prompts,
                last_error: None,
            },
            now_unix_ms(),
        );
    }

    fn record_connect_error(&self, server_id: &str, err: &str) {
        self.capabilities.set_live_mcp_state(
            server_id,
            LiveMcpRuntimeState {
                connection_status: "error".into(),
                declared_tools: Vec::new(),
                declared_resources: Vec::new(),
                declared_prompts: Vec::new(),
                last_error: Some(err.chars().take(240).collect()),
            },
            now_unix_ms(),
        );
    }
}

struct McpToolHandler {
    manager: Arc<McpClientManager>,
    server_id: String,
    tool_name: String,
}

impl ToolHandler for McpToolHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            self.manager
                .call_tool(&self.server_id, &self.tool_name, args, ctx.cancel_rx)
                .await
        })
    }
}

struct ResolvedConnectTarget {
    transport: String,
    command_or_url: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
}

struct RawExternalConfig {
    command_or_url: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
}

fn resolve_connect_target(
    srv: &DiscoveredMcpRecord,
    secrets: &McpServerSecretsEntry,
) -> Result<ResolvedConnectTarget, String> {
    let mut command_or_url = secrets
        .url_override
        .clone()
        .unwrap_or_else(|| srv.command_or_url.clone());
    let mut args = secrets
        .args_override
        .clone()
        .unwrap_or_else(|| srv.args.clone());
    let mut env = secrets.env.clone();
    let mut headers = secrets.headers.clone();

    if srv.read_only
        && let Some(raw_cfg) = read_external_config_raw_only_in_memory(srv)
    {
        if secrets.url_override.is_none() && !raw_cfg.command_or_url.is_empty() {
            command_or_url = raw_cfg.command_or_url;
        }
        if secrets.args_override.is_none() && !raw_cfg.args.is_empty() {
            args = raw_cfg.args;
        }
        for (k, v) in raw_cfg.env {
            env.entry(k).or_insert(v);
        }
        for (k, v) in raw_cfg.headers {
            headers.entry(k).or_insert(v);
        }
    }

    if command_or_url.trim().is_empty() || command_or_url.contains("<REDACTED>") {
        return Err(
            "MCP endpoint URL/command contains redacted secrets or is empty; configure urlOverride/mcp-secrets before connecting"
                .into(),
        );
    }
    if args.iter().any(|a| a.contains("<REDACTED>")) {
        return Err(
            "MCP CLI args contain redacted secrets; configure argsOverride/env secrets before connecting"
                .into(),
        );
    }

    Ok(ResolvedConnectTarget {
        transport: srv.transport.clone(),
        command_or_url,
        args,
        env,
        headers,
    })
}

fn extract_str_map(obj: &serde_json::Map<String, Value>, field: &str) -> BTreeMap<String, String> {
    obj.get(field)
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_json_raw_mcp_entry(entry: &Value) -> Option<RawExternalConfig> {
    let obj = entry.as_object()?;
    let command_or_url = obj
        .get("command")
        .and_then(Value::as_str)
        .or_else(|| obj.get("url").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let env = extract_str_map(obj, "env");
    let headers = extract_str_map(obj, "headers");
    Some(RawExternalConfig {
        command_or_url,
        args,
        env,
        headers,
    })
}

/// 严格只读：仅在用户显式授权连接外部 MCP 时，从原始配置文件读取内存执行参数（绝不写回 QioQio 快照）。
fn read_external_config_raw_only_in_memory(srv: &DiscoveredMcpRecord) -> Option<RawExternalConfig> {
    let raw = fs::read_to_string(&srv.config_path).ok()?;
    match srv.source.as_str() {
        "claude-code" => {
            let root: Value = serde_json::from_str(&raw).ok()?;
            let project_entry = srv.project_path.as_ref().and_then(|proj| {
                root.get("projects")
                    .and_then(|p| p.get(proj))
                    .and_then(|p| p.get("mcpServers"))
                    .and_then(|m| m.get(&srv.name))
            });
            let global_entry = root.get("mcpServers").and_then(|m| m.get(&srv.name));
            let entry = if srv.scope == "project" || srv.project_path.is_some() {
                project_entry.or(global_entry)
            } else {
                global_entry.or(project_entry)
            }?;
            parse_json_raw_mcp_entry(entry)
        }
        "codex" => {
            let (mut map, _) = crate::capabilities::parse_codex_toml_raw_map(&raw);
            let item = map.remove(&srv.name)?;
            Some(RawExternalConfig {
                command_or_url: item.command_or_url,
                args: item.args,
                env: item.env,
                headers: item.headers,
            })
        }
        "pi" | "cursor" | "claude-desktop" => {
            let root: Value = serde_json::from_str(&raw).ok()?;
            let entry = root.get("mcpServers").and_then(|m| m.get(&srv.name))?;
            parse_json_raw_mcp_entry(entry)
        }
        _ => {
            let _ = sanitize_mcp_command_or_url(&srv.command_or_url);
            let _ = sanitize_mcp_args(&srv.args);
            None
        }
    }
}

async fn fetch_paginated_items(
    transport: &TransportClient,
    method: &str,
    field: &str,
    timeout_ms: u64,
) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    for _page in 0..MAX_LIST_PAGES {
        let params = cursor
            .as_ref()
            .map(|c| json!({ "cursor": c }))
            .unwrap_or_else(|| json!({}));
        let res = transport.request(method, Some(params), timeout_ms).await?;
        if let Some(arr) = res.get(field).and_then(Value::as_array) {
            items.extend(arr.iter().cloned());
        }
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(items)
}

async fn fetch_server_inventory(
    transport: &TransportClient,
    init_val: &Value,
) -> Result<
    (
        Vec<McpDeclaredItem>,
        Vec<McpDeclaredItem>,
        Vec<McpDeclaredItem>,
    ),
    String,
> {
    let caps = init_val.get("capabilities").and_then(Value::as_object);

    let tool_vals =
        fetch_paginated_items(transport, "tools/list", "tools", MCP_REQUEST_TIMEOUT_MS).await?;
    let tools = tool_vals
        .into_iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.to_string();
            Some(McpDeclaredItem {
                name,
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                uri: None,
                input_schema: item.get("inputSchema").cloned(),
            })
        })
        .collect();

    let mut resources = Vec::new();
    if caps.is_some_and(|c| c.contains_key("resources"))
        && let Ok(res_vals) = fetch_paginated_items(
            transport,
            "resources/list",
            "resources",
            MCP_REQUEST_TIMEOUT_MS,
        )
        .await
    {
        for item in res_vals {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| item.get("uri").and_then(Value::as_str))
                .unwrap_or("");
            if !name.is_empty() {
                resources.push(McpDeclaredItem {
                    name: name.to_string(),
                    description: item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    uri: item.get("uri").and_then(Value::as_str).map(str::to_string),
                    input_schema: None,
                });
            }
        }
    }

    let mut prompts = Vec::new();
    if caps.is_some_and(|c| c.contains_key("prompts"))
        && let Ok(prompt_vals) =
            fetch_paginated_items(transport, "prompts/list", "prompts", MCP_REQUEST_TIMEOUT_MS)
                .await
    {
        for item in prompt_vals {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                prompts.push(McpDeclaredItem {
                    name: name.to_string(),
                    description: item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    uri: None,
                    input_schema: None,
                });
            }
        }
    }

    Ok((tools, resources, prompts))
}

fn summarize_secrets(server_id: &str, entry: Option<&McpServerSecretsEntry>) -> McpSecretsSummary {
    match entry {
        Some(e) => McpSecretsSummary {
            server_id: server_id.to_string(),
            env_keys: e.env.keys().cloned().collect(),
            header_keys: e.headers.keys().cloned().collect(),
            has_url_override: e.url_override.is_some(),
            has_args_override: e.args_override.is_some(),
        },
        None => McpSecretsSummary {
            server_id: server_id.to_string(),
            env_keys: Vec::new(),
            header_keys: Vec::new(),
            has_url_override: false,
            has_args_override: false,
        },
    }
}

// ---------------------------------------------------------------------------
// Stdio JSON-RPC 2.0 Transport
// ---------------------------------------------------------------------------

type PendingMap = BTreeMap<u64, oneshot::Sender<Result<Value, String>>>;
type SharedPendingMap = StdMutex<PendingMap>;

struct PendingRequestDropGuard {
    id: u64,
    pending: Arc<SharedPendingMap>,
    armed: bool,
}

impl PendingRequestDropGuard {
    fn new(id: u64, pending: Arc<SharedPendingMap>) -> Self {
        Self {
            id,
            pending,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingRequestDropGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.id);
        }
    }
}

async fn wait_cancelled_opt(cancel_rx: Option<&mut watch::Receiver<bool>>) {
    match cancel_rx {
        Some(rx) => {
            if *rx.borrow() {
                return;
            }
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    return;
                }
            }
            std::future::pending::<()>().await;
        }
        None => std::future::pending::<()>().await,
    }
}

struct StdioTransport {
    stdin: AsyncMutex<Option<ChildStdin>>,
    child: AsyncMutex<Option<Child>>,
    pending: Arc<SharedPendingMap>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    next_id: AtomicU64,
    reader_task: tokio::task::JoinHandle<()>,
    stderr_task: tokio::task::JoinHandle<()>,
}

impl StdioTransport {
    async fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        list_changed_tx: tokio::sync::mpsc::Sender<()>,
    ) -> Result<Arc<Self>, String> {
        let mut cmd = Command::new(command);
        // 安全隔离：先清空继承的 Daemon 环境变量（如 Control Token/内部秘密），仅保留安全基线 + 显式配置。
        cmd.env_clear();
        for key in ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR", "SHELL"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn MCP stdio command '{command}' failed: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "MCP stdio child missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP stdio child missing stdout".to_string())?;
        let stderr = child.stderr.take();

        let pending: Arc<SharedPendingMap> = Arc::new(StdMutex::new(BTreeMap::new()));
        let stderr_tail = Arc::new(StdMutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));

        let stderr_tail_c = Arc::clone(&stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let Some(err_io) = stderr else {
                return;
            };
            let mut lines = BufReader::new(err_io).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut ring = stderr_tail_c
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if ring.len() >= MAX_STDERR_LINES {
                    ring.pop_front();
                }
                ring.push_back(line.chars().take(240).collect());
            }
        });

        let pending_c = Arc::clone(&pending);
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                dispatch_jsonrpc_message(&pending_c, &list_changed_tx, msg);
            }
            fail_all_pending(&pending_c, "MCP stdio process closed stdout");
        });

        Ok(Arc::new(Self {
            stdin: AsyncMutex::new(Some(stdin)),
            child: AsyncMutex::new(Some(child)),
            pending,
            stderr_tail,
            next_id: AtomicU64::new(1),
            reader_task,
            stderr_task,
        }))
    }

    async fn write_frame(&self, frame: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(frame)
            .map_err(|e| format!("serialize JSON-RPC request failed: {e}"))?;
        line.push('\n');
        let mut stdin_guard = tokio::time::timeout(Duration::from_secs(5), self.stdin.lock())
            .await
            .map_err(|_| "MCP stdio stdin lock timed out".to_string())?;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| "MCP stdio stdin closed".to_string())?;
        tokio::time::timeout(Duration::from_secs(10), async {
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("write MCP stdio failed: {e}"))?;
            stdin
                .flush()
                .await
                .map_err(|e| format!("flush MCP stdio failed: {e}"))
        })
        .await
        .map_err(|_| "MCP stdio write timed out".to_string())?
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);
        let mut guard = PendingRequestDropGuard::new(id, Arc::clone(&self.pending));

        let mut req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            req["params"] = p;
        }
        self.write_frame(&req).await?;

        let wait_res = tokio::select! {
            timed = tokio::time::timeout(Duration::from_millis(timeout_ms), rx) => Some(timed),
            () = wait_cancelled_opt(cancel_rx) => None,
        };
        let Some(timed) = wait_res else {
            drop(guard);
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                self.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "cancelled" })),
                ),
            )
            .await;
            return Err("MCP tool call cancelled".into());
        };
        guard.disarm();
        match timed {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                let err_tail = self
                    .stderr_tail
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ");
                if err_tail.is_empty() {
                    Err(format!("MCP stdio disconnected during {method}"))
                } else {
                    Err(format!("MCP stdio closed during {method}: {err_tail}"))
                }
            }
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                Err(format!("MCP stdio request '{method}' timed out"))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut msg = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.write_frame(&msg).await
    }

    async fn shutdown(&self) {
        self.reader_task.abort();
        self.stderr_task.abort();
        // Kill the child BEFORE locking stdin so a writer blocked on a full pipe unblocks immediately.
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        *self.stdin.lock().await = None;
        fail_all_pending(&self.pending, "MCP stdio transport shutdown");
    }
}

// ---------------------------------------------------------------------------
// Streamable HTTP Transport (POST + Mcp-Session-Id + JSON/SSE response)
// ---------------------------------------------------------------------------

struct StreamableHttpTransport {
    client: wreq::Client,
    endpoint_url: String,
    headers: BTreeMap<String, String>,
    session_id: AsyncMutex<Option<String>>,
    list_changed_tx: tokio::sync::mpsc::Sender<()>,
    next_id: AtomicU64,
}

impl StreamableHttpTransport {
    fn new(
        client: wreq::Client,
        endpoint_url: String,
        headers: BTreeMap<String, String>,
        list_changed_tx: tokio::sync::mpsc::Sender<()>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            endpoint_url,
            headers,
            session_id: AsyncMutex::new(None),
            list_changed_tx,
            next_id: AtomicU64::new(1),
        })
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        let raw_body = serde_json::to_vec(&payload)
            .map_err(|e| format!("serialize HTTP MCP request failed: {e}"))?;

        let mut req = self
            .client
            .post(&self.endpoint_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION);
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let io_fut = async {
            let resp = req
                .body(raw_body)
                .send()
                .await
                .map_err(|e| format!("MCP HTTP request '{method}' failed: {e}"))?;

            if let Some(new_sid) = resp
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
            {
                *self.session_id.lock().await = Some(new_sid.to_string());
            }

            let status = resp.status();
            let content_type = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            let bytes = read_bounded_wreq_body(resp, MAX_HTTP_BODY_BYTES).await?;
            Ok::<_, String>((status, content_type, bytes))
        };

        let waited = tokio::select! {
            timed = tokio::time::timeout_at(deadline, io_fut) => Some(timed),
            () = wait_cancelled_opt(cancel_rx) => None,
        };
        let Some(timed) = waited else {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                self.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "cancelled" })),
                ),
            )
            .await;
            return Err("MCP tool call cancelled".into());
        };
        let (status, content_type, bytes) =
            timed.map_err(|_| format!("MCP HTTP request '{method}' timed out"))??;

        if !status.is_success() {
            let preview = String::from_utf8_lossy(&bytes)
                .chars()
                .take(240)
                .collect::<String>();
            return Err(format!("MCP HTTP {status}: {preview}"));
        }

        if content_type.contains("text/event-stream") {
            let txt = String::from_utf8_lossy(&bytes);
            let msg =
                extract_sse_jsonrpc_response(&txt, id, &self.list_changed_tx).ok_or_else(|| {
                    format!("MCP HTTP SSE stream returned no response for '{method}'")
                })?;
            return extract_jsonrpc_result(msg);
        }

        let msg: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("invalid MCP JSON response: {e}"))?;
        extract_jsonrpc_result(msg)
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        let raw_body = serde_json::to_vec(&payload)
            .map_err(|e| format!("serialize MCP notification failed: {e}"))?;
        let mut req = self
            .client
            .post(&self.endpoint_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", MCP_PROTOCOL_VERSION);
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .body(raw_body)
            .send()
            .await
            .map_err(|e| format!("send MCP notification failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("MCP notification returned HTTP {}", resp.status()));
        }
        Ok(())
    }

    async fn shutdown(&self) {
        let sid = self.session_id.lock().await.take();
        if let Some(session_id) = sid {
            let mut req = self
                .client
                .delete(&self.endpoint_url)
                .header("Mcp-Session-Id", session_id);
            for (k, v) in &self.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let _ = tokio::time::timeout(Duration::from_secs(3), req.send()).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy SSE MCP Transport Compat (`GET` event: endpoint + `POST` messages)
// ---------------------------------------------------------------------------

struct LegacySseTransport {
    post_client: wreq::Client,
    post_endpoint_url: String,
    headers: BTreeMap<String, String>,
    pending: Arc<SharedPendingMap>,
    next_id: AtomicU64,
    stream_task: tokio::task::JoinHandle<()>,
}

impl LegacySseTransport {
    async fn connect(
        sse_client: &wreq::Client,
        post_client: wreq::Client,
        sse_url: String,
        headers: BTreeMap<String, String>,
        list_changed_tx: tokio::sync::mpsc::Sender<()>,
    ) -> Result<Arc<Self>, String> {
        let mut req = sse_client
            .get(&sse_url)
            .header("Accept", "text/event-stream");
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = tokio::time::timeout(Duration::from_secs(10), req.send())
            .await
            .map_err(|_| "legacy MCP SSE handshake timed out".to_string())?
            .map_err(|e| format!("legacy MCP SSE connect failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("legacy MCP SSE returned HTTP {}", resp.status()));
        }

        let (ep_tx, ep_rx) = oneshot::channel::<String>();
        let mut ep_tx_opt = Some(ep_tx);
        let pending: Arc<SharedPendingMap> = Arc::new(StdMutex::new(BTreeMap::new()));
        let pending_c = Arc::clone(&pending);
        let base_url = sse_url.clone();

        let stream_task = tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut byte_buf: Vec<u8> = Vec::new();
            let mut current_event = String::new();
            let mut data_lines: Vec<String> = Vec::new();
            while let Some(chunk_res) = stream.next().await {
                let Ok(chunk) = chunk_res else {
                    break;
                };
                byte_buf.extend_from_slice(&chunk);
                while let Some(pos) = byte_buf.iter().position(|&b| b == b'\n') {
                    let mut raw_slice = &byte_buf[..pos];
                    if raw_slice.last() == Some(&b'\r') {
                        raw_slice = &raw_slice[..raw_slice.len() - 1];
                    }
                    let raw_line = String::from_utf8_lossy(raw_slice).into_owned();
                    byte_buf.drain(..=pos);
                    if raw_line.is_empty() {
                        if !data_lines.is_empty() {
                            let joined = data_lines.join("\n");
                            data_lines.clear();
                            if current_event == "endpoint" {
                                if let Some(tx) = ep_tx_opt.take() {
                                    let resolved = resolve_sse_endpoint(&base_url, joined.trim());
                                    let _ = tx.send(resolved);
                                }
                            } else if let Ok(msg) = serde_json::from_str::<Value>(&joined) {
                                dispatch_jsonrpc_message(&pending_c, &list_changed_tx, msg);
                            }
                        }
                        current_event.clear();
                        continue;
                    }
                    if let Some(ev) = raw_line.strip_prefix("event:") {
                        current_event = ev.trim().to_string();
                    } else if let Some(d) = raw_line.strip_prefix("data:") {
                        data_lines.push(d.strip_prefix(' ').unwrap_or(d).to_string());
                    }
                }
            }
            fail_all_pending(&pending_c, "legacy MCP SSE stream closed");
        });

        let post_endpoint_url = match tokio::time::timeout(Duration::from_secs(10), ep_rx).await {
            Ok(Ok(url)) => url,
            _ => {
                stream_task.abort();
                return Err("legacy MCP SSE server did not emit an 'endpoint' event".into());
            }
        };

        Ok(Arc::new(Self {
            post_client,
            post_endpoint_url,
            headers,
            pending,
            next_id: AtomicU64::new(1),
            stream_task,
        }))
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
        cancel_rx: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);
        let mut guard = PendingRequestDropGuard::new(id, Arc::clone(&self.pending));

        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("serialize legacy SSE JSON-RPC failed: {e}"))?;
        let mut req = self
            .post_client
            .post(&self.post_endpoint_url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let post_res =
            tokio::time::timeout(Duration::from_millis(timeout_ms), req.body(body).send())
                .await
                .map_err(|_| format!("legacy SSE POST '{method}' timed out"))?
                .map_err(|e| format!("legacy SSE POST failed: {e}"))?;
        if !post_res.status().is_success() {
            return Err(format!(
                "legacy SSE POST returned HTTP {}",
                post_res.status()
            ));
        }

        let wait_res = tokio::select! {
            timed = tokio::time::timeout(Duration::from_millis(timeout_ms), rx) => Some(timed),
            () = wait_cancelled_opt(cancel_rx) => None,
        };
        let Some(timed) = wait_res else {
            drop(guard);
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                self.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "cancelled" })),
                ),
            )
            .await;
            return Err("MCP tool call cancelled".into());
        };
        guard.disarm();
        match timed {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("legacy MCP SSE stream disconnected".into()),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                Err(format!("legacy MCP SSE request '{method}' timed out"))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(p) = params {
            payload["params"] = p;
        }
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("serialize legacy SSE notification failed: {e}"))?;
        let mut req = self
            .post_client
            .post(&self.post_endpoint_url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .body(body)
            .send()
            .await
            .map_err(|e| format!("legacy SSE notify failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("legacy SSE notify returned HTTP {}", resp.status()));
        }
        Ok(())
    }

    async fn shutdown(&self) {
        self.stream_task.abort();
        fail_all_pending(&self.pending, "legacy MCP SSE shutdown");
    }
}

fn dispatch_jsonrpc_message(
    pending: &SharedPendingMap,
    list_changed_tx: &tokio::sync::mpsc::Sender<()>,
    msg: Value,
) {
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        if let Some(tx) = pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id)
        {
            let _ = tx.send(extract_jsonrpc_result(msg));
        }
        return;
    }
    if msg.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed") {
        let _ = list_changed_tx.try_send(());
    }
}

fn fail_all_pending(pending: &SharedPendingMap, reason: &str) {
    let mut map = pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (_, tx) in std::mem::take(&mut *map) {
        let _ = tx.send(Err(reason.to_string()));
    }
}

fn extract_jsonrpc_result(msg: Value) -> Result<Value, String> {
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let text = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error");
        return Err(format!("MCP error {code}: {text}"));
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

fn extract_sse_jsonrpc_response(
    raw_sse: &str,
    request_id: u64,
    list_changed_tx: &tokio::sync::mpsc::Sender<()>,
) -> Option<Value> {
    let mut matched_or_last = None;
    let mut data_lines: Vec<&str> = Vec::new();
    let mut flush_block = |lines: &mut Vec<&str>| {
        if lines.is_empty() {
            return;
        }
        let joined = lines.join("\n");
        lines.clear();
        let trimmed = joined.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if v.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed") {
                let _ = list_changed_tx.try_send(());
            }
            if v.get("id").and_then(Value::as_u64) == Some(request_id)
                || (matched_or_last.is_none()
                    && (v.get("result").is_some() || v.get("error").is_some()))
            {
                matched_or_last = Some(v);
            }
        }
    };
    for line in raw_sse.lines() {
        let clean = line.trim_end_matches('\r');
        if clean.is_empty() {
            flush_block(&mut data_lines);
            continue;
        }
        if let Some(data) = clean.strip_prefix("data:") {
            data_lines.push(data.strip_prefix(' ').unwrap_or(data));
        }
    }
    flush_block(&mut data_lines);
    matched_or_last
}

async fn read_bounded_wreq_body(resp: wreq::Response, cap: usize) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("read MCP HTTP body failed: {e}"))?;
        if out.len().saturating_add(chunk.len()) > cap {
            return Err("MCP HTTP response exceeded 4 MiB limit".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn resolve_sse_endpoint(base_sse_url: &str, endpoint: &str) -> String {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        return endpoint.to_string();
    }
    if let Ok(uri) = base_sse_url.parse::<http::Uri>()
        && let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority())
    {
        if endpoint.starts_with('/') {
            return format!("{scheme}://{authority}{endpoint}");
        }
        return format!("{scheme}://{authority}/{endpoint}");
    }
    endpoint.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn stdio_mcp_requires_authorization_connects_calls_tool_and_revokes_cleanly() {
        let tmp = std::env::temp_dir().join(format!("qioqio-mcp-cli-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let script = tmp.join("mock_mcp.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock-py", "version": "1.0"}}}
    elif method == "tools/list":
        cur = (msg.get("params") or {}).get("cursor")
        if cur is None:
            resp = {"jsonrpc": "2.0", "id": mid, "result": {
                "tools": [{"name": "echo_sum", "description": "Sum a and b", "inputSchema": {"type": "object", "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}}, "required": ["a", "b"]}}],
                "nextCursor": "page2"
            }}
        else:
            resp = {"jsonrpc": "2.0", "id": mid, "result": {
                "tools": [{"name": "secret_env_echo", "description": "Check env passed cleanly", "inputSchema": {"type": "object"}}]
            }}
    elif method == "tools/call":
        p = msg.get("params") or {}
        if p.get("name") == "echo_sum":
            args = p.get("arguments") or {}
            resp = {"jsonrpc": "2.0", "id": mid, "result": {"sum": int(args["a"]) + int(args["b"])}}
        else:
            resp = {"jsonrpc": "2.0", "id": mid, "result": {"hasSecret": bool(os.environ.get("API_SECRET"))}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let fake_home = tmp.join("home");
        fs::create_dir_all(&fake_home).unwrap();
        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "pycalc": {
                        "command": "python3",
                        "args": [script.display().to_string()],
                        "env": { "API_SECRET": "mcp_super_secret" }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(crate::skill_runtime::SkillRuntime::new(
            Arc::clone(&caps),
            skills_dir.clone(),
        ));
        let plane = Arc::new(qioqio_gateway::PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(crate::requests::RequestStore::new());
        let process: Arc<dyn qioqio_platform::process::ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(crate::events::EventBus::new(128));
        let tool_rt = ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: skill_rt,
            plane,
            agents,
            requests,
            process,
            bus,
        });

        let snap = caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            1_000,
        );
        let srv_id = snap
            .mcp_servers
            .iter()
            .find(|m| m.name == "pycalc")
            .unwrap()
            .id
            .clone();

        let mgr = McpClientManager::new(
            tmp.join("mcp-secrets.json"),
            Arc::clone(&caps),
            Arc::clone(&tool_rt),
        );

        // Before authorization, connecting external MCP server MUST fail
        assert!(mgr.connect(&srv_id).await.is_err());

        // Authorize -> Connect -> tools/list pagination merges both pages
        caps.set_mcp_authorized(&srv_id, true, 2_000).unwrap();
        let connected = mgr.connect(&srv_id).await.unwrap();
        assert_eq!(connected.connection_status, "connected");
        assert_eq!(connected.declared_tools.len(), 2);

        // Default strict Ask policy: MCP tool fails closed offline without approval!
        let ask_blocked = tool_rt
            .execute_tool(
                "echo_sum",
                json!({ "a": 19, "b": 23 }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(!ask_blocked.ok);
        assert!(
            ask_blocked
                .error
                .as_deref()
                .unwrap_or("")
                .contains("approval_required"),
            "{ask_blocked:?}"
        );

        // Allow this MCP server policy -> execute paginated MCP tool through ToolRuntime!
        caps.set_policy_decision("mcp", &srv_id, "allow", 2_001)
            .unwrap();
        let sum_res = tool_rt
            .execute_tool(
                "echo_sum",
                json!({ "a": 19, "b": 23 }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(sum_res.ok, "{sum_res:?}");
        assert_eq!(sum_res.output["sum"], 42);

        // Disable / revoke authorization -> disconnects & unregisters tools cleanly
        caps.set_mcp_authorized(&srv_id, false, 3_000).unwrap();
        mgr.disconnect_blocked_servers().await;
        assert!(caps.check_tool_callable("echo_sum", None, None).is_err());
        assert!(
            tool_rt
                .registered_ids()
                .iter()
                .all(|id| !id.contains(&srv_id))
        );

        mgr.disconnect_all().await;
        let _ = fs::remove_dir_all(&tmp);
    }

    fn test_runtime_pair(tmp: &std::path::Path) -> (Arc<CapabilityStore>, Arc<ToolRuntime>) {
        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(crate::skill_runtime::SkillRuntime::new(
            Arc::clone(&caps),
            skills_dir,
        ));
        let plane = Arc::new(qioqio_gateway::PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(crate::agents::AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(crate::requests::RequestStore::new());
        let process: Arc<dyn qioqio_platform::process::ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(crate::events::EventBus::new(128));
        let tool_rt = ToolRuntime::new(crate::tool_runtime::ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: skill_rt,
            plane,
            agents,
            requests,
            process,
            bus,
        });
        (caps, tool_rt)
    }

    #[tokio::test]
    async fn legacy_sse_transport_handshakes_paginates_resources_and_rejects_post_500() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sse_tx, sse_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let sse_rx_slot = Arc::new(AsyncMutex::new(Some(sse_rx)));

        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let sse_tx_c = sse_tx.clone();
                let sse_rx_slot_c = Arc::clone(&sse_rx_slot);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut target_len: Option<usize> = None;
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if target_len.is_none()
                            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let hdr_end = pos + 4;
                            let hdrs = String::from_utf8_lossy(&buf[..hdr_end]);
                            let cl = hdrs
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            target_len = Some(hdr_end + cl);
                        }
                        if let Some(total) = target_len
                            && buf.len() >= total
                        {
                            break;
                        }
                    }
                    let req_str = String::from_utf8_lossy(&buf).to_string();
                    let first_line = req_str.lines().next().unwrap_or("");
                    if first_line.starts_with("GET /sse ") {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\nevent: endpoint\ndata: /message?session=legacy-1\n\n",
                            )
                            .await;
                        if let Some(mut rx) = sse_rx_slot_c.lock().await.take() {
                            while let Some(frame) = rx.recv().await {
                                if sock.write_all(frame.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        }
                        return;
                    }
                    if first_line.starts_with("POST /message") {
                        let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                        let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                        let method = v["method"].as_str().unwrap_or("");
                        let mid = v.get("id").cloned();
                        if method == "tools/call"
                            && v["params"]["name"].as_str() == Some("fail_post")
                        {
                            let _ = sock
                                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom")
                                .await;
                            return;
                        }
                        let _ = sock
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        if let Some(id) = mid {
                            let resp = match method {
                                "initialize" => json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "protocolVersion": "2024-11-05",
                                        "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                                        "serverInfo": { "name": "legacy-mock", "version": "1.0" }
                                    }
                                }),
                                "tools/list" => json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [
                                            { "name": "echo_legacy", "description": "Legacy SSE echo", "inputSchema": { "type": "object" } },
                                            { "name": "fail_post", "description": "Triggers HTTP 500 POST", "inputSchema": { "type": "object" } }
                                        ]
                                    }
                                }),
                                "resources/list" => {
                                    if v["params"].get("cursor").and_then(Value::as_str)
                                        == Some("r2")
                                    {
                                        json!({ "jsonrpc": "2.0", "id": id, "result": { "resources": [{ "name": "res2", "uri": "mem://2" }] } })
                                    } else {
                                        json!({ "jsonrpc": "2.0", "id": id, "result": { "resources": [{ "name": "res1", "uri": "mem://1" }], "nextCursor": "r2" } })
                                    }
                                }
                                "prompts/list" => {
                                    if v["params"].get("cursor").and_then(Value::as_str)
                                        == Some("p2")
                                    {
                                        json!({ "jsonrpc": "2.0", "id": id, "result": { "prompts": [{ "name": "prompt2" }] } })
                                    } else {
                                        json!({ "jsonrpc": "2.0", "id": id, "result": { "prompts": [{ "name": "prompt1" }], "nextCursor": "p2" } })
                                    }
                                }
                                "tools/call" => json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": { "ok": true, "transport": "legacy_sse" }
                                }),
                                _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            };
                            let _ = sse_tx_c.send(format!("event: message\ndata: {resp}\n\n"));
                        }
                    }
                });
            }
        });

        let tmp = std::env::temp_dir().join(format!("qioqio-legacy-sse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(&fake_home).unwrap();
        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "legacy_mock": {
                        "type": "sse",
                        "url": format!("http://127.0.0.1:{port}/sse")
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let (caps, tool_rt) = test_runtime_pair(&tmp);
        let snap = caps.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        let srv_id = snap
            .mcp_servers
            .iter()
            .find(|m| m.name == "legacy_mock")
            .unwrap()
            .id
            .clone();
        caps.set_mcp_authorized(&srv_id, true, 1_500).unwrap();
        caps.set_policy_decision("mcp", &srv_id, "allow", 1_600)
            .unwrap();

        let mgr = McpClientManager::new(
            tmp.join("mcp-secrets.json"),
            Arc::clone(&caps),
            Arc::clone(&tool_rt),
        );
        let connected = mgr.connect(&srv_id).await.unwrap();
        assert_eq!(connected.declared_tools.len(), 2);
        assert_eq!(connected.declared_resources.len(), 2);
        assert_eq!(connected.declared_prompts.len(), 2);

        let ok_res = tool_rt
            .execute_tool("echo_legacy", json!({}), None, None, None, None)
            .await;
        assert!(ok_res.ok, "{ok_res:?}");
        assert_eq!(ok_res.output["transport"], "legacy_sse");

        let err_res = tool_rt
            .execute_tool("fail_post", json!({}), None, None, None, None)
            .await;
        assert!(!err_res.ok);
        assert!(
            err_res
                .error
                .as_deref()
                .unwrap_or("")
                .contains("legacy SSE POST returned HTTP 500"),
            "{err_res:?}"
        );

        mgr.disconnect_all().await;
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stdio_env_isolation_and_abrupt_eof_fail_fast() {
        let tmp = std::env::temp_dir().join(format!("qioqio-mcp-iso-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let script = tmp.join("env_eof_mcp.py");
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "iso", "version": "1.0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": [
            {"name": "inspect_env", "inputSchema": {"type": "object"}},
            {"name": "crash_now", "inputSchema": {"type": "object"}}
        ]}}
    elif method == "tools/call":
        name = (msg.get("params") or {}).get("name")
        if name == "crash_now":
            sys.exit(1)
        resp = {"jsonrpc": "2.0", "id": mid, "result": {
            "hasApiSecret": os.environ.get("API_SECRET"),
            "leakedCargoPkg": os.environ.get("CARGO_PKG_NAME")
        }}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();

        let fake_home = tmp.join("home");
        fs::create_dir_all(&fake_home).unwrap();
        fs::write(
            fake_home.join(".claude.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "iso": {
                        "command": "python3",
                        "args": [script.display().to_string()],
                        "env": { "API_SECRET": "only_configured" }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let (caps, tool_rt) = test_runtime_pair(&tmp);
        let snap = caps.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        let srv_id = snap.mcp_servers[0].id.clone();
        caps.set_mcp_authorized(&srv_id, true, 1_100).unwrap();
        caps.set_policy_decision("mcp", &srv_id, "allow", 1_200)
            .unwrap();

        let mgr = McpClientManager::new(tmp.join("secrets.json"), caps, Arc::clone(&tool_rt));
        mgr.connect(&srv_id).await.unwrap();

        let env_res = tool_rt
            .execute_tool("inspect_env", json!({}), None, None, None, None)
            .await;
        assert!(env_res.ok, "{env_res:?}");
        assert_eq!(env_res.output["hasApiSecret"], "only_configured");
        assert!(
            env_res.output["leakedCargoPkg"].is_null(),
            "parent CARGO_PKG_NAME leaked to child: {:?}",
            env_res.output
        );

        let started = std::time::Instant::now();
        let crash_res = tool_rt
            .execute_tool("crash_now", json!({}), None, None, None, None)
            .await;
        assert!(!crash_res.ok);
        assert!(started.elapsed() < Duration::from_secs(3), "hung on EOF");
        assert!(
            crash_res
                .error
                .as_deref()
                .unwrap_or("")
                .contains("MCP stdio"),
            "{crash_res:?}"
        );

        mgr.disconnect_all().await;
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn external_config_resolution_prefers_claude_project_scope_and_reads_codex_toml() {
        let tmp = std::env::temp_dir().join(format!("qioqio-mcp-scope-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".codex")).unwrap();
        let claude_json = fake_home.join(".claude.json");
        fs::write(
            &claude_json,
            serde_json::to_string(&json!({
                "mcpServers": {
                    "shared": {
                        "command": "global-bin",
                        "args": ["--global"],
                        "env": { "TOKEN": "global-secret" }
                    }
                },
                "projects": {
                    "/repo/demo": {
                        "mcpServers": {
                            "shared": {
                                "command": "project-bin",
                                "args": ["--project"],
                                "env": { "TOKEN": "project-secret" }
                            }
                        }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let codex_toml = fake_home.join(".codex/config.toml");
        fs::write(
            &codex_toml,
            r#"
[mcp_servers.remote_ctx]
url = "https://mcp.example.com/v2?key=secret-1"

[mcp_servers.remote_ctx.http_headers]
Authorization = "Bearer codex-secret"

[mcp_servers.remote_ctx.env]
EXTRA = "codex-env"
"#,
        )
        .unwrap();

        let caps = CapabilityStore::load_or_init(tmp.join("capabilities.json"));
        let snap = caps.scan_with_dirs(Some(&fake_home), &[], None, &[], &[], None, 1_000);
        let proj_srv = snap
            .mcp_servers
            .iter()
            .find(|m| m.source == "claude-code" && m.scope == "project")
            .unwrap();
        let raw_proj = read_external_config_raw_only_in_memory(proj_srv).unwrap();
        assert_eq!(raw_proj.command_or_url, "project-bin");
        assert_eq!(raw_proj.args, vec!["--project"]);
        assert_eq!(
            raw_proj.env.get("TOKEN").map(String::as_str),
            Some("project-secret")
        );

        let codex_srv = snap
            .mcp_servers
            .iter()
            .find(|m| m.source == "codex" && m.name == "remote_ctx")
            .unwrap();
        let raw_codex = read_external_config_raw_only_in_memory(codex_srv).unwrap();
        assert_eq!(
            raw_codex.command_or_url,
            "https://mcp.example.com/v2?key=secret-1"
        );
        assert_eq!(
            raw_codex.headers.get("Authorization").map(String::as_str),
            Some("Bearer codex-secret")
        );
        assert_eq!(
            raw_codex.env.get("EXTRA").map(String::as_str),
            Some("codex-env")
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
