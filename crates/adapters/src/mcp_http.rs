//! Streamable HTTP and Legacy SSE MCP JSON-RPC 2.0 client transports + unified probe helper.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt as _;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use url::Url;

use crate::error::{AdapterError, AdapterResult};

use super::mcp_client::{McpClientManager, McpServerConfig, McpTransport};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 30;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Summary of one discovered tool returned by [`probe_mcp_server`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProbedTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Summary of one discovered resource or prompt returned by [`probe_mcp_server`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProbedItem {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// Structured result returned by [`probe_mcp_server`] after live initialize + discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpProbeResult {
    pub server_name: String,
    #[serde(default)]
    pub server_version: String,
    #[serde(default)]
    pub protocol_version: String,
    pub transport: String,
    pub latency_ms: u64,
    #[serde(default)]
    pub tools: Vec<McpProbedTool>,
    #[serde(default)]
    pub resources: Vec<McpProbedItem>,
    #[serde(default)]
    pub prompts: Vec<McpProbedItem>,
}

/// Active HTTP (`streamable_http` or legacy `sse`) JSON-RPC MCP client session.
pub(crate) struct HttpMcpSession {
    transport: HttpTransportInner,
}

enum HttpTransportInner {
    Streamable(Arc<StreamableHttpClient>),
    LegacySse(Arc<LegacySseClient>),
}

struct StreamableHttpClient {
    client: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
}

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

struct LegacySseClient {
    client: reqwest::Client,
    post_url: String,
    headers: BTreeMap<String, String>,
    pending: PendingRpcMap,
    next_id: AtomicU64,
    reader_task: Mutex<Option<JoinHandle<()>>>,
}

fn build_http_client() -> AdapterResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS))
        .user_agent("qioqio-mcp-client")
        .build()
        .map_err(|e| AdapterError::Mcp(format!("failed building HTTP MCP client: {e}")))
}

fn build_sse_client() -> AdapterResult<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .user_agent("qioqio-mcp-client")
        .build()
        .map_err(|e| AdapterError::Mcp(format!("failed building SSE MCP client: {e}")))
}

impl StreamableHttpClient {
    fn new(url: String, headers: BTreeMap<String, String>) -> AdapterResult<Arc<Self>> {
        Ok(Arc::new(Self {
            client: build_http_client()?,
            url,
            headers,
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }))
    }

    async fn send_rpc(
        &self,
        method: &str,
        params: Option<Value>,
        is_notification: bool,
    ) -> AdapterResult<Value> {
        let id = if is_notification {
            None
        } else {
            Some(self.next_id.fetch_add(1, Ordering::Relaxed))
        };
        let mut body = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(id_val) = id {
            body["id"] = json!(id_val);
        }
        if let Some(p) = params {
            body["params"] = p;
        }

        let mut req = self
            .client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&body);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.lock().await.clone() {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| AdapterError::Mcp(format!("HTTP MCP POST '{}' failed: {e}", self.url)))?;
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.trim().is_empty())
        {
            *self.session_id.lock().await = Some(sid.to_owned());
        }
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| AdapterError::Mcp(format!("failed reading HTTP MCP body: {e}")))?;
        if bytes.len() > MAX_HTTP_BODY_BYTES {
            return Err(AdapterError::Mcp("HTTP MCP response exceeded 4MB limit".into()));
        }
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes);
            return Err(AdapterError::Mcp(format!(
                "HTTP MCP returned status {}: {}",
                status.as_u16(),
                text.trim()
            )));
        }
        if is_notification || bytes.is_empty() {
            return Ok(Value::Null);
        }
        let text = String::from_utf8_lossy(&bytes);
        if content_type.contains("text/event-stream") {
            return parse_sse_rpc_response(&text, id);
        }
        let msg: Value = serde_json::from_str(text.trim())
            .map_err(|e| AdapterError::Mcp(format!("invalid JSON-RPC response: {e}")))?;
        extract_jsonrpc_result(msg)
    }

    async fn shutdown(&self) {
        if let Some(sid) = self.session_id.lock().await.take() {
            let mut req = self.client.delete(&self.url).header("Mcp-Session-Id", sid);
            for (k, v) in &self.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let _ = req.send().await;
        }
    }
}

fn parse_sse_rpc_response(text: &str, expected_id: Option<u64>) -> AdapterResult<Value> {
    let mut last_result: Option<Value> = None;
    let mut data_buf = String::new();

    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if !data_buf.trim().is_empty() {
                if let Ok(msg) = serde_json::from_str::<Value>(data_buf.trim()) {
                    let id_matches = match expected_id {
                        Some(want) => msg.get("id").and_then(Value::as_u64) == Some(want),
                        None => msg.get("result").is_some() || msg.get("error").is_some(),
                    };
                    if id_matches {
                        return extract_jsonrpc_result(msg);
                    }
                    if msg.get("result").is_some() || msg.get("error").is_some() {
                        last_result = Some(msg);
                    }
                }
                data_buf.clear();
            }
        } else if let Some(d) = line.strip_prefix("data:") {
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(d.trim_start());
        }
    }

    if let Some(msg) = last_result {
        extract_jsonrpc_result(msg)
    } else {
        Err(AdapterError::Mcp(
            "SSE response did not contain a JSON-RPC result".into(),
        ))
    }
}

fn extract_jsonrpc_result(msg: Value) -> AdapterResult<Value> {
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let text = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error");
        return Err(AdapterError::Mcp(format!("MCP RPC error ({code}): {text}")));
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

impl Drop for LegacySseClient {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.reader_task.try_lock()
            && let Some(task) = guard.take()
        {
            task.abort();
        }
    }
}

impl LegacySseClient {
    async fn connect(sse_url: String, headers: BTreeMap<String, String>) -> AdapterResult<Arc<Self>> {
        let sse_client = build_sse_client()?;
        let post_client = build_http_client()?;
        let base_url = Url::parse(&sse_url)
            .map_err(|e| AdapterError::Mcp(format!("invalid SSE URL '{sse_url}': {e}")))?;

        let mut req = sse_client
            .get(&sse_url)
            .header("Accept", "text/event-stream");
        for (k, v) in &headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| AdapterError::Mcp(format!("SSE GET '{sse_url}' failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(AdapterError::Mcp(format!(
                "SSE GET '{sse_url}' returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let pending: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let (ep_tx, ep_rx) = oneshot::channel::<Result<String, String>>();
        let pending_bg = Arc::clone(&pending);

        let reader_task = tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut event_name = String::new();
            let mut data_lines: Vec<String> = Vec::new();
            let mut ep_tx = Some(ep_tx);

            while let Some(chunk_res) = stream.next().await {
                let Ok(chunk) = chunk_res else {
                    break;
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));
                if buf.len() > 8 * 1024 * 1024 {
                    break;
                }
                while let Some(pos) = buf.find('\n') {
                    let mut line = buf[..pos].to_owned();
                    buf.drain(..=pos);
                    if line.ends_with('\r') {
                        line.pop();
                    }
                    if line.is_empty() {
                        if !data_lines.is_empty() {
                            let data = data_lines.join("\n");
                            let ev = if event_name.is_empty() {
                                "message"
                            } else {
                                event_name.as_str()
                            };
                            if ev == "endpoint" {
                                if let Some(tx) = ep_tx.take() {
                                    let resolved_url = base_url.join(data.trim());
                                    let msg = match resolved_url {
                                        Ok(u) if u.origin() == base_url.origin() => Ok(u.to_string()),
                                        Ok(u) => Err(format!(
                                            "SSE endpoint origin '{}' does not match base origin '{}'",
                                            u.origin().ascii_serialization(),
                                            base_url.origin().ascii_serialization()
                                        )),
                                        Err(e) => Err(format!("invalid SSE endpoint URL: {e}")),
                                    };
                                    let _ = tx.send(msg);
                                }
                            } else if let Ok(msg) = serde_json::from_str::<Value>(data.trim())
                                && let Some(id) = msg.get("id").and_then(Value::as_u64)
                            {
                                let sender = pending_bg.lock().await.remove(&id);
                                if let Some(tx) = sender {
                                    let res = extract_jsonrpc_result(msg).map_err(|e| e.to_string());
                                    let _ = tx.send(res);
                                }
                            }
                            data_lines.clear();
                        }
                        event_name.clear();
                    } else if let Some(rest) = line.strip_prefix("event:") {
                        event_name = rest.trim().to_owned();
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        data_lines.push(rest.trim_start().to_owned());
                    }
                }
            }
            if let Some(tx) = ep_tx.take() {
                let _ = tx.send(Err("SSE stream closed before endpoint event".into()));
            }
            let mut guard = pending_bg.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err("SSE stream closed".into()));
            }
        });

        let post_url = match tokio::time::timeout(Duration::from_secs(10), ep_rx).await {
            Ok(Ok(Ok(u))) => u,
            Ok(Ok(Err(e))) => {
                reader_task.abort();
                return Err(AdapterError::Mcp(e));
            }
            Ok(Err(_)) => {
                reader_task.abort();
                return Err(AdapterError::Mcp("SSE endpoint channel closed".into()));
            }
            Err(_) => {
                reader_task.abort();
                return Err(AdapterError::Mcp("timed out waiting for SSE endpoint event".into()));
            }
        };

        Ok(Arc::new(Self {
            client: post_client,
            post_url,
            headers,
            pending,
            next_id: AtomicU64::new(1),
            reader_task: Mutex::new(Some(reader_task)),
        }))
    }

    async fn send_rpc(
        &self,
        method: &str,
        params: Option<Value>,
        is_notification: bool,
    ) -> AdapterResult<Value> {
        let mut body = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        let rx_opt = if is_notification {
            None
        } else {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            body["id"] = json!(id);
            let (tx, rx) = oneshot::channel();
            self.pending.lock().await.insert(id, tx);
            Some((id, rx))
        };
        if let Some(p) = params {
            body["params"] = p;
        }

        let mut req = self
            .client
            .post(&self.post_url)
            .header("Content-Type", "application/json")
            .json(&body);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if let Some((id, _)) = rx_opt {
                    self.pending.lock().await.remove(&id);
                }
                return Err(AdapterError::Mcp(format!("SSE POST '{}' failed: {e}", self.post_url)));
            }
        };
        if !resp.status().is_success() {
            if let Some((id, _)) = rx_opt {
                self.pending.lock().await.remove(&id);
            }
            return Err(AdapterError::Mcp(format!(
                "SSE POST returned HTTP {}",
                resp.status().as_u16()
            )));
        }

        let Some((id, rx)) = rx_opt else {
            return Ok(Value::Null);
        };
        match tokio::time::timeout(Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS), rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(msg))) => Err(AdapterError::Mcp(msg)),
            Ok(Err(_)) => Err(AdapterError::Mcp("SSE response channel closed".into())),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(AdapterError::Mcp(format!("SSE RPC '{method}' timed out")))
            }
        }
    }

    async fn shutdown(&self) {
        if let Some(task) = self.reader_task.lock().await.take() {
            task.abort();
        }
    }
}

impl HttpMcpSession {
    pub(crate) async fn connect(
        transport: McpTransport,
        url: String,
        headers: BTreeMap<String, String>,
    ) -> AdapterResult<(Arc<Self>, Value)> {
        let inner = match transport {
            McpTransport::StreamableHttp => {
                HttpTransportInner::Streamable(StreamableHttpClient::new(url, headers)?)
            }
            McpTransport::Sse => {
                HttpTransportInner::LegacySse(LegacySseClient::connect(url, headers).await?)
            }
            McpTransport::Stdio => {
                return Err(AdapterError::InvalidConfig(
                    "HttpMcpSession does not handle stdio transport".into(),
                ));
            }
        };
        let session = Arc::new(Self { transport: inner });
        let init_val = session
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "qioqio-harness",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                })),
            )
            .await?;
        let _ = session.notify("notifications/initialized", None).await;
        Ok((session, init_val))
    }

    pub(crate) async fn request(&self, method: &str, params: Option<Value>) -> AdapterResult<Value> {
        match &self.transport {
            HttpTransportInner::Streamable(c) => c.send_rpc(method, params, false).await,
            HttpTransportInner::LegacySse(c) => c.send_rpc(method, params, false).await,
        }
    }

    pub(crate) async fn notify(&self, method: &str, params: Option<Value>) -> AdapterResult<()> {
        let _ = match &self.transport {
            HttpTransportInner::Streamable(c) => c.send_rpc(method, params, true).await?,
            HttpTransportInner::LegacySse(c) => c.send_rpc(method, params, true).await?,
        };
        Ok(())
    }

    pub(crate) async fn list_tools(&self) -> AdapterResult<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..16 {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let val = self.request("tools/list", params).await?;
            if let Some(arr) = val.get("tools").and_then(Value::as_array) {
                out.extend(arr.iter().cloned());
            }
            cursor = val
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(out)
    }

    pub(crate) async fn list_resources(&self) -> Vec<McpProbedItem> {
        let Ok(val) = self.request("resources/list", None).await else {
            return Vec::new();
        };
        val.get("resources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let name = item
                            .get("name")
                            .or_else(|| item.get("uri"))
                            .and_then(Value::as_str)?
                            .to_owned();
                        Some(McpProbedItem {
                            name,
                            description: item
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            uri: item.get("uri").and_then(Value::as_str).map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn list_prompts(&self) -> Vec<McpProbedItem> {
        let Ok(val) = self.request("prompts/list", None).await else {
            return Vec::new();
        };
        val.get("prompts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let name = item.get("name").and_then(Value::as_str)?.to_owned();
                        Some(McpProbedItem {
                            name,
                            description: item
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            uri: None,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn shutdown(&self) {
        match &self.transport {
            HttpTransportInner::Streamable(c) => c.shutdown().await,
            HttpTransportInner::LegacySse(c) => c.shutdown().await,
        }
    }
}

/// Adapts a remote Streamable HTTP / SSE MCP tool into a native [`qioqio_core::Tool`].
pub(crate) struct HttpMcpToolAdapter {
    server_name: String,
    remote_name: String,
    spec: ToolSpec,
    read_only: bool,
    session: Arc<HttpMcpSession>,
}

impl HttpMcpToolAdapter {
    pub(crate) fn from_json_tool(
        server_name: &str,
        raw: &Value,
        tool_prefix: Option<&str>,
        deferred: bool,
        tags: &[String],
        session: Arc<HttpMcpSession>,
    ) -> Option<Self> {
        let remote_name = raw.get("name").and_then(Value::as_str)?.to_owned();
        let local_name = match tool_prefix {
            Some(prefix) => format!("{prefix}{remote_name}"),
            None => remote_name.clone(),
        };
        let description = raw
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let schema_map: BTreeMap<String, Value> = raw
            .get("inputSchema")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let read_only = raw
            .get("annotations")
            .and_then(|a| a.get("readOnlyHint"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut merged_tags = vec![format!("mcp:{server_name}")];
        merged_tags.extend(tags.iter().cloned());

        let spec = ToolSpec::new(local_name, description, schema_map)
            .with_read_only(read_only)
            .with_deferred(deferred)
            .with_tags(merged_tags);

        Some(Self {
            server_name: server_name.to_owned(),
            remote_name,
            spec,
            read_only,
            session,
        })
    }
}

#[async_trait]
impl Tool for HttpMcpToolAdapter {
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
        let arguments = match args {
            Value::Object(map) => Value::Object(map),
            Value::Null => json!({}),
            other => {
                return Ok(ToolOutput::err(format!(
                    "MCP tool '{}' requires JSON object arguments, got {}",
                    self.spec.name, other
                )));
            }
        };
        let call_fut = self.session.request(
            "tools/call",
            Some(json!({
                "name": self.remote_name,
                "arguments": arguments,
            })),
        );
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
            Ok(val) => {
                let mut parts = Vec::new();
                if let Some(arr) = val.get("content").and_then(Value::as_array) {
                    for block in arr {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            parts.push(text.to_owned());
                        } else if let Ok(s) = serde_json::to_string(block) {
                            parts.push(s);
                        }
                    }
                }
                let is_err = val.get("isError").and_then(Value::as_bool).unwrap_or(false);
                let content = if !parts.is_empty() {
                    parts.join("\n")
                } else if let Some(sc) = val.get("structuredContent") {
                    sc.to_string()
                } else {
                    String::new()
                };
                let mut out = if is_err {
                    ToolOutput::err(content)
                } else {
                    ToolOutput::ok(content)
                };
                out = out.with_metadata("mcp_server", Value::String(self.server_name.clone()));
                Ok(out)
            }
            Err(err) => Err(CoreError::tool(&self.spec.name, err.to_string())),
        }
    }
}

/// Connects to an MCP server (`stdio`, `streamable_http`, or `sse`), lists tools, resources, and
/// prompts, measures connection latency, and shuts down cleanly.
pub async fn probe_mcp_server(config: McpServerConfig) -> AdapterResult<McpProbeResult> {
    let started = Instant::now();
    let transport_label = config.transport.as_str().to_owned();
    match config.transport {
        McpTransport::Stdio => {
            let mgr = McpClientManager::new();
            let result = mgr.probe_stdio(config).await;
            let _ = mgr.shutdown_all().await;
            let mut probe = result?;
            probe.latency_ms = started.elapsed().as_millis() as u64;
            Ok(probe)
        }
        McpTransport::StreamableHttp | McpTransport::Sse => {
            let url = config.url.clone().ok_or_else(|| {
                AdapterError::InvalidConfig(format!(
                    "MCP server '{}' requires a URL for {} transport",
                    config.name, transport_label
                ))
            })?;
            let (session, init_val) =
                HttpMcpSession::connect(config.transport, url, config.headers.clone()).await?;
            let raw_tools = session.list_tools().await;
            let resources = session.list_resources().await;
            let prompts = session.list_prompts().await;
            session.shutdown().await;
            let tools = raw_tools?
                .into_iter()
                .filter_map(|t| {
                    let name = t.get("name").and_then(Value::as_str)?.to_owned();
                    Some(McpProbedTool {
                        name,
                        description: t
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        read_only: t
                            .get("annotations")
                            .and_then(|a| a.get("readOnlyHint"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
            let server_info = init_val.get("serverInfo");
            Ok(McpProbeResult {
                server_name: server_info
                    .and_then(|s| s.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&config.name)
                    .to_owned(),
                server_version: server_info
                    .and_then(|s| s.get("version"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                protocol_version: init_val
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                transport: transport_label,
                latency_ms: started.elapsed().as_millis() as u64,
                tools,
                resources,
                prompts,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn streamable_http_mcp_connect_probe_and_tool_call_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            for _ in 0..16 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("DELETE ") {
                        let _ = sock
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let msg: Value = serde_json::from_str(body_str.trim()).unwrap_or(Value::Null);
                    let id = msg.get("id").cloned();
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    if id.is_none() {
                        let _ = sock
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let res = match method {
                        "initialize" => json!({
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "http-echo", "version": "1.2.3" }
                        }),
                        "tools/list" => json!({
                            "tools": [{
                                "name": "http_ping",
                                "description": "Echo over HTTP",
                                "inputSchema": { "type": "object", "properties": { "q": { "type": "string" } } }
                            }]
                        }),
                        "resources/list" => json!({ "resources": [] }),
                        "prompts/list" => json!({ "prompts": [] }),
                        "tools/call" => {
                            let q = msg["params"]["arguments"]["q"].as_str().unwrap_or("");
                            json!({ "content": [{ "type": "text", "text": format!("pong:{q}") }], "isError": false })
                        }
                        _ => json!({}),
                    };
                    let payload = serde_json::to_string(&json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": res
                    }))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let url = format!("http://{addr}/mcp");
        let cfg = McpServerConfig::new_http("http-echo", &url).with_header("X-Test", "ok");
        let probe = probe_mcp_server(cfg.clone()).await.expect("probe http mcp");
        assert_eq!(probe.server_name, "http-echo");
        assert_eq!(probe.server_version, "1.2.3");
        assert_eq!(probe.tools.len(), 1);
        assert_eq!(probe.tools[0].name, "http_ping");

        let mgr = McpClientManager::new();
        let tools = mgr.connect(cfg).await.expect("connect http mcp");
        assert_eq!(tools.len(), 1);
        let tctx = qioqio_core::ToolContext::new(
            qioqio_core::SessionId::new(),
            qioqio_core::AgentId::from_string("leader"),
            std::env::temp_dir(),
        );
        let out = tools[0]
            .execute(json!({ "q": "hello" }), &tctx)
            .await
            .expect("call http_ping");
        assert!(!out.is_error);
        assert_eq!(out.content, "pong:hello");

        mgr.shutdown_all().await.unwrap();
        server_task.abort();
    }
}
