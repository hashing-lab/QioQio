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
    CapabilitySnapshot, CapabilityStore, DiscoveredMcpRecord, LiveMcpRuntimeState, McpDeclaredItem,
    normalize_skill_name, sanitize_mcp_args, sanitize_mcp_command_or_url,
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
            Self::Stdio(t) => t.request(method, params, timeout_ms).await,
            Self::StreamableHttp(t) => t.request(method, params, timeout_ms).await,
            Self::LegacySse(t) => t.request(method, params, timeout_ms).await,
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
    server: DiscoveredMcpRecord,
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
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| wreq::Client::new());
        Arc::new(Self {
            secrets_path,
            secrets_lock: StdMutex::new(loaded),
            capabilities,
            tool_runtime,
            http_client,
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
        let snap = self.capabilities.snapshot();
        let srv = snap
            .mcp_servers
            .iter()
            .find(|m| m.id == server_id)
            .cloned()
            .ok_or_else(|| format!("MCP server '{server_id}' not found"))?;
        ensure_mcp_allowed(&srv, &snap)?;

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
                );
                TransportClient::StreamableHttp(t)
            }
            "sse" => {
                let t = LegacySseTransport::connect(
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
                let _ = mgr.refresh_server(&sid_owned).await;
            }
        });

        let conn = Arc::new(ActiveMcpConnection {
            server: srv.clone(),
            transport,
            watcher_task: Some(watcher_task),
        });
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
        let snap = self.capabilities.snapshot();
        let active_ids: Vec<String> = {
            let conns = self.connections.lock().await;
            conns.keys().cloned().collect()
        };
        for id in active_ids {
            let allowed = snap
                .mcp_servers
                .iter()
                .find(|m| m.id == id)
                .is_some_and(|m| ensure_mcp_allowed(m, &snap).is_ok());
            if !allowed {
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
        let conn = {
            let conns = self.connections.lock().await;
            conns
                .get(server_id)
                .cloned()
                .ok_or_else(|| format!("MCP server '{}' is not connected", server_id))?
        };
        let _ = &conn.server.id;
        let fut = conn.transport.request(
            "tools/call",
            Some(json!({
                "name": tool_name,
                "arguments": args,
            })),
            MCP_REQUEST_TIMEOUT_MS,
        );
        tokio::select! {
            res = fut => res,
            _ = async {
                loop {
                    if *cancel_rx.borrow() {
                        break;
                    }
                    if cancel_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => Err("MCP tool call cancelled".into()),
        }
    }

    fn apply_connected_inventory(
        self: &Arc<Self>,
        server_id: &str,
        declared_tools: Vec<McpDeclaredItem>,
        declared_resources: Vec<McpDeclaredItem>,
        declared_prompts: Vec<McpDeclaredItem>,
    ) {
        self.tool_runtime
            .unregister_handlers_by_mcp_server(server_id);
        for item in &declared_tools {
            let tool_id = format!(
                "tool-mcp-{}-{}",
                server_id,
                normalize_skill_name(&item.name)
            );
            self.tool_runtime.register_dynamic_handler(
                tool_id,
                Arc::new(McpToolHandler {
                    manager: Arc::clone(self),
                    server_id: server_id.to_string(),
                    tool_name: item.name.clone(),
                }),
            );
        }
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

fn ensure_mcp_allowed(srv: &DiscoveredMcpRecord, snap: &CapabilitySnapshot) -> Result<(), String> {
    let gov = &snap.governance;
    if !gov.policies.global.mcp_enabled {
        return Err("global MCP policy is disabled".into());
    }
    if !gov.policies.global.external_discovery_enabled && srv.source != "qioqio" {
        return Err("external agent MCP reuse is disabled".into());
    }
    let authorized = !srv.read_only || gov.mcp_authorized.get(&srv.id).copied() == Some(true);
    if !authorized {
        return Err(format!(
            "external MCP server '{}' is not authorized; authorize explicitly before connecting",
            srv.name
        ));
    }
    if gov.mcp_server_enabled.get(&srv.id).copied() == Some(false) {
        return Err(format!("MCP server '{}' is disabled", srv.name));
    }
    if gov
        .policies
        .mcp_servers
        .iter()
        .any(|p| p.server_id == srv.id && p.mode == "deny")
    {
        return Err(format!("MCP server '{}' is denied by policy", srv.name));
    }
    if gov.policies.global.default_mcp_policy == "deny"
        && gov.mcp_server_enabled.get(&srv.id).copied() != Some(true)
        && !gov
            .policies
            .mcp_servers
            .iter()
            .any(|p| p.server_id == srv.id && p.mode != "deny")
    {
        return Err("default MCP policy is deny".into());
    }
    if !gov.mcp_server_enabled.contains_key(&srv.id) && !srv.config_enabled {
        return Err(format!(
            "MCP server '{}' is disabled in source config",
            srv.name
        ));
    }
    Ok(())
}

struct ResolvedConnectTarget {
    transport: String,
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

    if srv.read_only
        && let Some((raw_cmd_or_url, raw_args, raw_env)) =
            read_external_config_raw_only_in_memory(srv)
    {
        if secrets.url_override.is_none() && !raw_cmd_or_url.is_empty() {
            command_or_url = raw_cmd_or_url;
        }
        if secrets.args_override.is_none() && !raw_args.is_empty() {
            args = raw_args;
        }
        for (k, v) in raw_env {
            env.entry(k).or_insert(v);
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
        headers: secrets.headers.clone(),
    })
}

/// 严格只读：仅在用户显式授权连接外部 MCP 时，从原始配置文件读取内存执行参数（绝不写回 QioQio 快照）。
fn read_external_config_raw_only_in_memory(
    srv: &DiscoveredMcpRecord,
) -> Option<(String, Vec<String>, BTreeMap<String, String>)> {
    let raw = fs::read_to_string(&srv.config_path).ok()?;
    if srv.source == "claude-code" {
        let root: Value = serde_json::from_str(&raw).ok()?;
        let entry = root
            .get("mcpServers")
            .and_then(|m| m.get(&srv.name))
            .or_else(|| {
                srv.project_path.as_ref().and_then(|proj| {
                    root.get("projects")
                        .and_then(|p| p.get(proj))
                        .and_then(|p| p.get("mcpServers"))
                        .and_then(|m| m.get(&srv.name))
                })
            })?;
        let obj = entry.as_object()?;
        let cmd_or_url = obj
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
        let env = obj
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        return Some((cmd_or_url, args, env));
    }
    let _ = sanitize_mcp_command_or_url(&srv.command_or_url);
    let _ = sanitize_mcp_args(&srv.args);
    None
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
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _page in 0..MAX_LIST_PAGES {
        let params = cursor
            .as_ref()
            .map(|c| json!({ "cursor": c }))
            .unwrap_or_else(|| json!({}));
        let res = transport
            .request("tools/list", Some(params), MCP_REQUEST_TIMEOUT_MS)
            .await?;
        if let Some(arr) = res.get("tools").and_then(Value::as_array) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    tools.push(McpDeclaredItem {
                        name: name.to_string(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        uri: None,
                        input_schema: item.get("inputSchema").cloned(),
                    });
                }
            }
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

    let mut resources = Vec::new();
    if caps.is_some_and(|c| c.contains_key("resources"))
        && let Ok(res) = transport
            .request("resources/list", Some(json!({})), MCP_REQUEST_TIMEOUT_MS)
            .await
        && let Some(arr) = res.get("resources").and_then(Value::as_array)
    {
        for item in arr {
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
        && let Ok(res) = transport
            .request("prompts/list", Some(json!({})), MCP_REQUEST_TIMEOUT_MS)
            .await
        && let Some(arr) = res.get("prompts").and_then(Value::as_array)
    {
        for item in arr {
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

type PendingMap = StdMutex<BTreeMap<u64, oneshot::Sender<Result<Value, String>>>>;

struct StdioTransport {
    stdin: AsyncMutex<Option<ChildStdin>>,
    child: AsyncMutex<Option<Child>>,
    pending: Arc<PendingMap>,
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

        let pending: Arc<PendingMap> = Arc::new(StdMutex::new(BTreeMap::new()));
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
        let mut stdin_guard = self.stdin.lock().await;
        let stdin = stdin_guard
            .as_mut()
            .ok_or_else(|| "MCP stdio stdin closed".to_string())?;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("write MCP stdio failed: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("flush MCP stdio failed: {e}"))
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);
        let mut req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(p) = params {
            req["params"] = p;
        }
        if let Err(err) = self.write_frame(&req).await {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(err);
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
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
        *self.stdin.lock().await = None;
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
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
    next_id: AtomicU64,
}

impl StreamableHttpTransport {
    fn new(
        client: wreq::Client,
        endpoint_url: String,
        headers: BTreeMap<String, String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            endpoint_url,
            headers,
            session_id: AsyncMutex::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_ms: u64,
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
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = self.session_id.lock().await.as_deref() {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp =
            tokio::time::timeout(Duration::from_millis(timeout_ms), req.body(raw_body).send())
                .await
                .map_err(|_| format!("MCP HTTP request '{method}' timed out"))?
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
        if !status.is_success() {
            let preview = String::from_utf8_lossy(&bytes)
                .chars()
                .take(240)
                .collect::<String>();
            return Err(format!("MCP HTTP {status}: {preview}"));
        }

        if content_type.contains("text/event-stream") {
            let txt = String::from_utf8_lossy(&bytes);
            let msg = extract_sse_jsonrpc_response(&txt, id).ok_or_else(|| {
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
            .header("Accept", "application/json, text/event-stream");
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
    client: wreq::Client,
    post_endpoint_url: String,
    headers: BTreeMap<String, String>,
    pending: Arc<PendingMap>,
    next_id: AtomicU64,
    stream_task: tokio::task::JoinHandle<()>,
}

impl LegacySseTransport {
    async fn connect(
        client: wreq::Client,
        sse_url: String,
        headers: BTreeMap<String, String>,
        list_changed_tx: tokio::sync::mpsc::Sender<()>,
    ) -> Result<Arc<Self>, String> {
        let mut req = client.get(&sse_url).header("Accept", "text/event-stream");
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
        let pending: Arc<PendingMap> = Arc::new(StdMutex::new(BTreeMap::new()));
        let pending_c = Arc::clone(&pending);
        let base_url = sse_url.clone();

        let stream_task = tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut current_event = String::new();
            let mut data_lines: Vec<String> = Vec::new();
            while let Some(chunk_res) = stream.next().await {
                let Ok(chunk) = chunk_res else {
                    break;
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let raw_line = buf[..pos].trim_end_matches('\r').to_string();
                    buf.drain(..=pos);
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
                        data_lines.push(d.trim_start().to_string());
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
            client,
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
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);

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
            .client
            .post(&self.post_endpoint_url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Err(e) = req.body(body).send().await {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(format!("legacy SSE POST failed: {e}"));
        }

        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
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
            .client
            .post(&self.post_endpoint_url)
            .header("Content-Type", "application/json");
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        req.body(body)
            .send()
            .await
            .map(|_| ())
            .map_err(|e| format!("legacy SSE notify failed: {e}"))
    }

    async fn shutdown(&self) {
        self.stream_task.abort();
        fail_all_pending(&self.pending, "legacy MCP SSE shutdown");
    }
}

fn dispatch_jsonrpc_message(
    pending: &PendingMap,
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

fn fail_all_pending(pending: &PendingMap, reason: &str) {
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

fn extract_sse_jsonrpc_response(raw_sse: &str, request_id: u64) -> Option<Value> {
    let mut last_candidate = None;
    for line in raw_sse.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if v.get("id").and_then(Value::as_u64) == Some(request_id) {
                return Some(v);
            }
            if v.get("result").is_some() || v.get("error").is_some() {
                last_candidate = Some(v);
            }
        }
    }
    last_candidate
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

        // Execute paginated MCP tool through ToolRuntime!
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
}
