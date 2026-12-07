use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::{Future, poll_fn};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::error::{CoreError, CoreResult};
use crate::model::{ToolCallSpec, ToolSpec, canonicalize_json_value};
use crate::sandbox::{SandboxHandle, SandboxProvider};
use crate::types::{AgentId, SessionId, ToolCallId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolConcurrency {
    ReadShared,
    WriteBarrier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offloaded_path: Option<PathBuf>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            metadata: BTreeMap::new(),
            offloaded_path: None,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            metadata: BTreeMap::new(),
            offloaded_path: None,
        }
    }

    pub fn with_metadata(mut self, key: impl Into<String>, value: Value) -> Self {
        self.metadata.insert(key.into(), value);
        self
    }

    pub fn with_offloaded_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.offloaded_path = Some(path.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: ToolCallId,
    pub tool_name: String,
    pub output: ToolOutput,
    pub duration_ms: u64,
}

pub type DispatchedToolResult = ToolResult;

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: SessionId,
    pub agent_id: AgentId,
    pub workspace_root: PathBuf,
    pub work_dir: PathBuf,
    pub read_only: bool,
    pub env: BTreeMap<String, String>,
    pub sandbox: Option<Arc<dyn SandboxProvider>>,
    pub sandbox_handle: Option<SandboxHandle>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub tool_runner: Option<Arc<dyn ToolRunner>>,
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolContext")
            .field("session_id", &self.session_id)
            .field("agent_id", &self.agent_id)
            .field("workspace_root", &self.workspace_root)
            .field("work_dir", &self.work_dir)
            .field("read_only", &self.read_only)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("has_sandbox", &self.sandbox.is_some())
            .field("sandbox_handle", &self.sandbox_handle)
            .field("has_cancel", &self.cancel.is_some())
            .field("has_tool_runner", &self.tool_runner.is_some())
            .finish()
    }
}

impl ToolContext {
    pub fn new(session_id: SessionId, agent_id: AgentId, workspace_root: PathBuf) -> Self {
        Self {
            session_id,
            agent_id,
            work_dir: workspace_root.clone(),
            workspace_root,
            read_only: false,
            env: BTreeMap::new(),
            sandbox: None,
            sandbox_handle: None,
            cancel: None,
            tool_runner: None,
        }
    }

    pub fn with_tool_runner(mut self, runner: Arc<dyn ToolRunner>) -> Self {
        self.tool_runner = Some(runner);
        self
    }

    pub fn with_work_dir(mut self, work_dir: PathBuf) -> Self {
        self.work_dir = work_dir;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn with_sandbox(mut self, sandbox: Arc<dyn SandboxProvider>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    pub fn with_sandbox_handle(mut self, handle: SandboxHandle) -> Self {
        self.sandbox_handle = Some(handle);
        self
    }

    pub fn with_cancel(mut self, cancel: watch::Receiver<bool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|rx| *rx.borrow())
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput>;
}

#[derive(Clone)]
pub struct RegisteredTool {
    pub spec: ToolSpec,
    pub tool: Arc<dyn Tool>,
    pub owner_plugin: Option<String>,
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, RegisteredTool>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) -> CoreResult<()> {
        self.insert_tool(None, tool)
    }

    pub fn register_builtin(&mut self, tool: Arc<dyn Tool>) -> CoreResult<()> {
        self.register(tool)
    }

    pub fn register_for_plugin(
        &mut self,
        plugin_id: impl Into<String>,
        tool: Arc<dyn Tool>,
    ) -> CoreResult<()> {
        self.insert_tool(Some(plugin_id.into()), tool)
    }

    fn insert_tool(&mut self, owner_plugin: Option<String>, tool: Arc<dyn Tool>) -> CoreResult<()> {
        let mut spec = tool.spec();
        spec.parameters_schema = spec
            .parameters_schema
            .into_iter()
            .map(|(k, v)| (k, canonicalize_json_value(&v)))
            .collect();
        if self.tools.contains_key(&spec.name) {
            return Err(CoreError::Conflict(format!(
                "tool '{}' is already registered",
                spec.name
            )));
        }
        let name = spec.name.clone();
        self.tools.insert(
            name,
            RegisteredTool {
                spec,
                tool,
                owner_plugin,
            },
        );
        Ok(())
    }

    pub fn unregister(&mut self, name: &str) -> bool {
        self.tools.remove(name).is_some()
    }

    pub fn unregister_plugin_tools(&mut self, plugin_id: &str) -> Vec<String> {
        let removed: Vec<String> = self
            .tools
            .iter()
            .filter(|(_, entry)| entry.owner_plugin.as_deref() == Some(plugin_id))
            .map(|(name, _)| name.clone())
            .collect();
        for name in &removed {
            self.tools.remove(name);
        }
        removed
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).map(|entry| Arc::clone(&entry.tool))
    }

    pub fn get_registered(&self, name: &str) -> Option<&RegisteredTool> {
        self.tools.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn all_specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|entry| entry.spec.clone())
            .collect()
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.all_specs()
    }

    pub fn visible_specs(&self, mask: Option<&BTreeSet<String>>) -> Vec<ToolSpec> {
        match mask {
            Some(allowed) => self
                .tools
                .values()
                .filter(|entry| allowed.contains(&entry.spec.name))
                .map(|entry| entry.spec.clone())
                .collect(),
            None => self
                .tools
                .values()
                .filter(|entry| !entry.spec.deferred)
                .map(|entry| entry.spec.clone())
                .collect(),
        }
    }

    pub fn search_deferred(&self, query: &str, limit: usize) -> Vec<ToolSpec> {
        if limit == 0 {
            return Vec::new();
        }
        let needle = query.to_lowercase();
        self.tools
            .values()
            .filter(|entry| entry.spec.deferred)
            .filter(|entry| {
                if needle.is_empty() {
                    return true;
                }
                entry.spec.name.to_lowercase().contains(&needle)
                    || entry.spec.description.to_lowercase().contains(&needle)
                    || entry
                        .spec
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&needle))
            })
            .take(limit)
            .map(|entry| entry.spec.clone())
            .collect()
    }

    pub fn is_concurrency_safe(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .is_some_and(|entry| entry.tool.is_concurrency_safe())
    }
}

#[async_trait]
pub trait ToolRunner: Send + Sync {
    fn is_concurrency_safe(&self, _tool_name: &str) -> bool {
        false
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput>;
}

pub struct RegistryToolRunner<'a>(pub &'a ToolRegistry);

#[async_trait]
impl ToolRunner for RegistryToolRunner<'_> {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        self.0.is_concurrency_safe(tool_name)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        match self.0.get(&call.name) {
            Some(tool) => tool.execute(call.arguments, ctx).await,
            None => Ok(ToolOutput::err(format!("unknown tool: {}", call.name))),
        }
    }
}

#[async_trait]
pub trait ToolDispatcher: Send + Sync {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>>;
}

fn is_fatal_tool_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Cancelled
            | CoreError::SafetyViolation(_)
            | CoreError::BudgetExceeded(_)
            | CoreError::HookBlocked { .. }
    )
}

async fn execute_single_call(
    call: ToolCallSpec,
    ctx: &ToolContext,
    runner: &dyn ToolRunner,
) -> CoreResult<ToolResult> {
    let call_id = call.call_id.clone();
    let tool_name = call.name.clone();
    let start = Instant::now();
    match runner.run_tool(call, ctx).await {
        Ok(output) => Ok(ToolResult {
            call_id,
            tool_name,
            output,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        }),
        Err(err) if is_fatal_tool_error(&err) => Err(err),
        Err(err) => Ok(ToolResult {
            call_id,
            tool_name,
            output: ToolOutput::err(err.to_string()),
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        }),
    }
}

async fn join_all_borrowed<'a, T>(
    mut futs: Vec<Pin<Box<dyn Future<Output = T> + Send + 'a>>>,
) -> Vec<T> {
    let mut results: Vec<Option<T>> = (0..futs.len()).map(|_| None).collect();
    poll_fn(|cx| {
        let mut all_done = true;
        for (idx, fut) in futs.iter_mut().enumerate() {
            if results[idx].is_none() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(val) => {
                        results[idx] = Some(val);
                    }
                    Poll::Pending => {
                        all_done = false;
                    }
                }
            }
        }
        if all_done {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;

    results
        .into_iter()
        .map(|item| item.expect("all futures completed"))
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SequentialToolDispatcher;

#[async_trait]
impl ToolDispatcher for SequentialToolDispatcher {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let mut out = Vec::with_capacity(calls.len());
        for call in calls {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            out.push(execute_single_call(call, ctx, runner).await?);
        }
        Ok(out)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultToolDispatcher;

#[async_trait]
impl ToolDispatcher for DefaultToolDispatcher {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let mut out = Vec::with_capacity(calls.len());
        let mut iter = calls.into_iter().peekable();

        while iter.peek().is_some() {
            if ctx.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            let first_safe = iter
                .peek()
                .is_some_and(|c| runner.is_concurrency_safe(&c.name));

            if !first_safe {
                let call = iter.next().expect("peeked");
                out.push(execute_single_call(call, ctx, runner).await?);
                continue;
            }

            let mut wave = Vec::new();
            while let Some(next) = iter.peek() {
                if runner.is_concurrency_safe(&next.name) {
                    wave.push(iter.next().expect("peeked"));
                } else {
                    break;
                }
            }

            if wave.len() == 1 {
                let call = wave.pop().expect("len == 1");
                out.push(execute_single_call(call, ctx, runner).await?);
            } else {
                let futs: Vec<Pin<Box<dyn Future<Output = CoreResult<ToolResult>> + Send + '_>>> =
                    wave.into_iter()
                        .map(|call| {
                            Box::pin(execute_single_call(call, ctx, runner))
                                as Pin<Box<dyn Future<Output = CoreResult<ToolResult>> + Send + '_>>
                        })
                        .collect();
                let wave_results = join_all_borrowed(futs).await;
                for res in wave_results {
                    out.push(res?);
                }
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests;
