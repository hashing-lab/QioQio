//! Local stdio MCP server bridging live QioQio harness control-plane tools
//! (`switch_scenario`, `harness_status`, `todo`, `update_plan`) to external ACP agents.
//!
//! All `rmcp` protocol types stay private to this module so the public API of
//! `qioqio-adapters` remains free of third-party SDK types.

use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{ToolOutput, ToolSpec};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt as _,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::error::{AdapterError, AdapterResult};

/// Backend callback implemented by the CLI/control bridge to serve live harness tools.
#[async_trait]
pub trait HarnessMcpBackend: Send + Sync + 'static {
    async fn list_tools(&self) -> AdapterResult<Vec<ToolSpec>>;
    async fn call_tool(&self, name: &str, arguments: Value) -> AdapterResult<ToolOutput>;
}

/// Stdio MCP server exposing live QioQio harness control tools to ACP runtimes.
#[derive(Clone)]
pub struct HarnessMcpServer {
    backend: Arc<dyn HarnessMcpBackend>,
}

impl HarnessMcpServer {
    pub fn new(backend: Arc<dyn HarnessMcpBackend>) -> Self {
        Self { backend }
    }

    pub async fn serve_stdio(self, cancel: CancellationToken) -> AdapterResult<()> {
        let handler = HarnessMcpHandler {
            backend: self.backend,
        };
        let running = handler
            .serve_with_ct(rmcp::transport::stdio_pipes(), cancel)
            .await
            .map_err(|err| {
                AdapterError::Mcp(format!("failed to start harness MCP stdio server: {err}"))
            })?;
        running.waiting().await.map_err(|err| {
            AdapterError::Mcp(format!("harness MCP stdio server task failed: {err}"))
        })?;
        Ok(())
    }

    pub async fn serve_stream<R, W>(
        self,
        read: R,
        write: W,
        cancel: CancellationToken,
    ) -> AdapterResult<()>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let handler = HarnessMcpHandler {
            backend: self.backend,
        };
        let running = handler
            .serve_with_ct((read, write), cancel)
            .await
            .map_err(|err| {
                AdapterError::Mcp(format!("failed to start harness MCP stream server: {err}"))
            })?;
        running.waiting().await.map_err(|err| {
            AdapterError::Mcp(format!("harness MCP stream server task failed: {err}"))
        })?;
        Ok(())
    }
}

#[derive(Clone)]
struct HarnessMcpHandler {
    backend: Arc<dyn HarnessMcpBackend>,
}

fn tool_spec_to_rmcp(spec: ToolSpec) -> Tool {
    let mut schema: Map<String, Value> = spec.parameters_schema.into_iter().collect();
    if !schema.contains_key("type") {
        schema.insert("type".to_owned(), Value::String("object".to_owned()));
    }
    let mut annotations = ToolAnnotations::default();
    annotations.read_only_hint = Some(spec.read_only);
    annotations.destructive_hint = Some(false);
    annotations.open_world_hint = Some(false);
    Tool::new(spec.name, spec.description, Arc::new(schema)).with_annotations(annotations)
}

fn tool_output_to_rmcp(output: ToolOutput) -> CallToolResult {
    if output.is_error {
        return CallToolResult::error(vec![ContentBlock::text(output.content)]);
    }
    if let Ok(val) = serde_json::from_str::<Value>(&output.content)
        && val.is_object()
    {
        return CallToolResult::structured(val);
    }
    CallToolResult::success(vec![ContentBlock::text(output.content)])
}

impl ServerHandler for HarnessMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "QioQio harness control-plane MCP server exposing switch_scenario, harness_status, todo, and update_plan.",
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let specs = self
            .backend
            .list_tools()
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
        let tools = specs.into_iter().map(tool_spec_to_rmcp).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let output = self
            .backend
            .call_tool(request.name.as_ref(), arguments)
            .await
            .map_err(|err| ErrorData::internal_error(err.to_string(), None))?;
        Ok(CallToolResponse::Complete(tool_output_to_rmcp(output)))
    }
}
