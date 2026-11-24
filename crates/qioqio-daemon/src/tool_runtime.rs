//! Tool Runtime：统一工具注册、Schema 校验、超时取消执行、输出截断与实时策略拦截。
//!
//! 职责与安全边界：
//! - 严禁没有真实注册 `ToolHandler` 的条目暴露为可执行工具；
//! - 每次执行前向 `CapabilityStore::check_tool_callable` 做最新有效权限与范围策略检查；
//! - 纯 Rust JSON Schema 校验参数（type/required/properties/enum/min/max/items/additionalProperties）；
//! - 每次调用均绑定可取消的 `watch` 通道与有界超时，输出结果截断至 64 KiB 上限；
//! - 执行结果与耗时记录到内存审计环形队列并发布到 `EventBus`。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use qioqio_contract::{DryRunInput, IngressMode, RuntimeEventScope, RuntimeEventSource};
use qioqio_gateway::PolicyPlane;
use qioqio_platform::process::ProcessInfo;
use qioqio_policy::PolicyEvaluator;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::agents::AgentRegistry;
use crate::capabilities::CapabilityStore;
use crate::events::{EventBus, now_unix_ms};
use crate::requests::RequestStore;
use crate::skill_runtime::SkillRuntime;

pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
pub const DEFAULT_TOOL_TIMEOUT_MS: u64 = 30_000;
const MAX_RECENT_EXECUTIONS: usize = 100;

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

pub trait ToolHandler: Send + Sync {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_>;
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub execution_id: String,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub site_domain: Option<String>,
    pub cancel_rx: watch::Receiver<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionResult {
    pub execution_id: String,
    pub tool_id: String,
    pub tool_name: String,
    pub ok: bool,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub truncated: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionRecord {
    pub execution_id: String,
    pub tool_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_mcp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_domain: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub truncated: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub started_at: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveToolSummary {
    pub execution_id: String,
    pub tool_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_mcp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub started_at: u64,
}

struct ActiveExecution {
    summary: ActiveToolSummary,
    cancel_tx: watch::Sender<bool>,
}

pub struct ToolRuntimeDeps {
    pub capabilities: Arc<CapabilityStore>,
    pub skills: Arc<SkillRuntime>,
    pub plane: Arc<PolicyPlane>,
    pub agents: Arc<AgentRegistry>,
    pub requests: Arc<RequestStore>,
    pub process: Arc<dyn ProcessInfo>,
    pub bus: Arc<EventBus>,
}

/// 统一动态 Tool Registry & Executor。
pub struct ToolRuntime {
    capabilities: Arc<CapabilityStore>,
    bus: Arc<EventBus>,
    handlers: RwLock<BTreeMap<String, Arc<dyn ToolHandler>>>,
    active: Mutex<BTreeMap<String, ActiveExecution>>,
    recent: Mutex<VecDeque<ToolExecutionRecord>>,
    seq: AtomicU64,
}

impl ToolRuntime {
    #[must_use]
    pub fn new(deps: ToolRuntimeDeps) -> Arc<Self> {
        let rt = Arc::new(Self {
            capabilities: Arc::clone(&deps.capabilities),
            bus: Arc::clone(&deps.bus),
            handlers: RwLock::new(BTreeMap::new()),
            active: Mutex::new(BTreeMap::new()),
            recent: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
        });

        let weak = Arc::downgrade(&rt);
        {
            let mut handlers = rt
                .handlers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            handlers.insert(
                "qioqio.capabilities.list".into(),
                Arc::new(CapabilitiesListHandler {
                    capabilities: Arc::clone(&deps.capabilities),
                }),
            );
            handlers.insert(
                "qioqio.skills.search".into(),
                Arc::new(SkillsSearchHandler {
                    skills: Arc::clone(&deps.skills),
                }),
            );
            handlers.insert(
                "qioqio.skills.describe".into(),
                Arc::new(SkillsDescribeHandler {
                    skills: Arc::clone(&deps.skills),
                }),
            );
            handlers.insert(
                "qioqio.skills.load".into(),
                Arc::new(SkillsLoadHandler {
                    skills: Arc::clone(&deps.skills),
                }),
            );
            handlers.insert(
                "qioqio.tools.search".into(),
                Arc::new(ToolsSearchHandler {
                    capabilities: Arc::clone(&deps.capabilities),
                }),
            );
            handlers.insert(
                "qioqio.tools.schema".into(),
                Arc::new(ToolsSchemaHandler {
                    capabilities: Arc::clone(&deps.capabilities),
                }),
            );
            handlers.insert(
                "qioqio.runtime.status".into(),
                Arc::new(RuntimeStatusHandler {
                    capabilities: Arc::clone(&deps.capabilities),
                    plane: Arc::clone(&deps.plane),
                    tool_runtime: weak,
                }),
            );
            handlers.insert(
                "qioqio.agents.list".into(),
                Arc::new(AgentsListHandler {
                    agents: Arc::clone(&deps.agents),
                    plane: Arc::clone(&deps.plane),
                    process: Arc::clone(&deps.process),
                }),
            );
            handlers.insert(
                "qioqio.requests.recent".into(),
                Arc::new(RequestsRecentHandler {
                    requests: Arc::clone(&deps.requests),
                }),
            );
            handlers.insert(
                "qioqio.policy.dry_run".into(),
                Arc::new(PolicyDryRunHandler {
                    plane: Arc::clone(&deps.plane),
                }),
            );
        }

        rt.capabilities
            .sync_registered_handlers(rt.registered_ids(), now_unix_ms());
        rt
    }

    pub fn register_dynamic_handler(&self, tool_id: String, handler: Arc<dyn ToolHandler>) {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tool_id, handler);
        self.capabilities
            .sync_registered_handlers(self.registered_ids(), now_unix_ms());
    }

    pub fn unregister_handler(&self, tool_id: &str) {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(tool_id);
        let _ = self.cancel_for_capability(tool_id);
        self.capabilities
            .sync_registered_handlers(self.registered_ids(), now_unix_ms());
    }

    pub fn unregister_handlers_by_mcp_server(&self, server_id: &str) {
        let prefix = format!("tool-mcp-{server_id}-");
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|k, _| !k.starts_with(&prefix));
        let _ = self.cancel_for_capability(server_id);
        self.capabilities
            .sync_registered_handlers(self.registered_ids(), now_unix_ms());
    }

    #[must_use]
    pub fn registered_ids(&self) -> BTreeSet<String> {
        self.handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    pub fn cancel_execution(&self, execution_id: &str) -> bool {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = active.get(execution_id) {
            let _ = entry.cancel_tx.send(true);
            return true;
        }
        false
    }

    pub fn cancel_for_capability(&self, target_id: &str) -> usize {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut count = 0usize;
        for entry in active.values() {
            if entry.summary.tool_id == target_id
                || entry.summary.tool_name == target_id
                || entry.summary.parent_mcp_id.as_deref() == Some(target_id)
            {
                let _ = entry.cancel_tx.send(true);
                count += 1;
            }
        }
        count
    }

    #[must_use]
    pub fn active_executions(&self) -> Vec<ActiveToolSummary> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(|e| e.summary.clone())
            .collect()
    }

    #[must_use]
    pub fn recent_executions(&self, limit: usize) -> Vec<ToolExecutionRecord> {
        let cap = limit.clamp(1, MAX_RECENT_EXECUTIONS);
        self.recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .take(cap)
            .cloned()
            .collect()
    }

    /// 完整执行一次 Tool 调用：实时准入检查 -> Schema 校验 -> 有界超时/取消执行 -> 64KiB 截断 -> 审计。
    pub async fn execute_tool(
        &self,
        tool_id_or_name: &str,
        args: Value,
        session_id: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> ToolExecutionResult {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let execution_id = format!("exec-{seq}");
        let started_at = now_unix_ms();
        let started = Instant::now();

        let tool =
            match self
                .capabilities
                .check_tool_callable(tool_id_or_name, agent_id, site_domain)
            {
                Ok(t) => t,
                Err(err) => {
                    let res = ToolExecutionResult {
                        execution_id: execution_id.clone(),
                        tool_id: tool_id_or_name.to_string(),
                        tool_name: tool_id_or_name.to_string(),
                        ok: false,
                        output: Value::Null,
                        error: Some(err),
                        truncated: false,
                        cancelled: false,
                        timed_out: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                    self.record_finish(&res, None, session_id, agent_id, site_domain, started_at);
                    return res;
                }
            };

        let handler = {
            let map = self
                .handlers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(&tool.id).or_else(|| map.get(&tool.name)).cloned()
        };
        let Some(handler) = handler else {
            let res = ToolExecutionResult {
                execution_id: execution_id.clone(),
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                output: Value::Null,
                error: Some("no registered handler".into()),
                truncated: false,
                cancelled: false,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
            };
            self.record_finish(
                &res,
                tool.parent_mcp_id.as_deref(),
                session_id,
                agent_id,
                site_domain,
                started_at,
            );
            return res;
        };

        let normalized_args = if args.is_null() { json!({}) } else { args };
        if let Err(schema_err) = validate_json_schema(&tool.schema, &normalized_args) {
            let res = ToolExecutionResult {
                execution_id: execution_id.clone(),
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                output: Value::Null,
                error: Some(format!("argument validation failed: {schema_err}")),
                truncated: false,
                cancelled: false,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
            };
            self.record_finish(
                &res,
                tool.parent_mcp_id.as_deref(),
                session_id,
                agent_id,
                site_domain,
                started_at,
            );
            return res;
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.insert(
                execution_id.clone(),
                ActiveExecution {
                    summary: ActiveToolSummary {
                        execution_id: execution_id.clone(),
                        tool_id: tool.id.clone(),
                        tool_name: tool.name.clone(),
                        parent_mcp_id: tool.parent_mcp_id.clone(),
                        session_id: session_id.map(str::to_string),
                        started_at,
                    },
                    cancel_tx,
                },
            );
        }

        let ctx = ToolContext {
            execution_id: execution_id.clone(),
            session_id: session_id.map(str::to_string),
            agent_id: agent_id.map(str::to_string),
            site_domain: site_domain.map(str::to_string),
            cancel_rx: cancel_rx.clone(),
        };
        let timeout_dur =
            Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TOOL_TIMEOUT_MS).max(1));

        let mut cancelled = false;
        let mut timed_out = false;
        let outcome = tokio::select! {
            res = handler.call(normalized_args, ctx) => res,
            () = tokio::time::sleep(timeout_dur) => {
                timed_out = true;
                Err(format!("tool execution timed out after {} ms", timeout_dur.as_millis()))
            }
            _ = async {
                loop {
                    if *cancel_rx.borrow() {
                        break;
                    }
                    if cancel_rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            } => {
                cancelled = true;
                Err("tool execution cancelled".into())
            }
        };

        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&execution_id);

        let duration_ms = started.elapsed().as_millis() as u64;
        let res = match outcome {
            Ok(raw_val) => {
                let (output, truncated) = bound_output_value(raw_val, MAX_TOOL_OUTPUT_BYTES);
                ToolExecutionResult {
                    execution_id,
                    tool_id: tool.id.clone(),
                    tool_name: tool.name.clone(),
                    ok: true,
                    output,
                    error: None,
                    truncated,
                    cancelled: false,
                    timed_out: false,
                    duration_ms,
                }
            }
            Err(err) => ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                output: Value::Null,
                error: Some(err),
                truncated: false,
                cancelled,
                timed_out,
                duration_ms,
            },
        };

        self.record_finish(
            &res,
            tool.parent_mcp_id.as_deref(),
            session_id,
            agent_id,
            site_domain,
            started_at,
        );
        res
    }

    fn record_finish(
        &self,
        res: &ToolExecutionResult,
        parent_mcp_id: Option<&str>,
        session_id: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        started_at: u64,
    ) {
        let rec = ToolExecutionRecord {
            execution_id: res.execution_id.clone(),
            tool_id: res.tool_id.clone(),
            tool_name: res.tool_name.clone(),
            parent_mcp_id: parent_mcp_id.map(str::to_string),
            session_id: session_id.map(str::to_string),
            agent_id: agent_id.map(str::to_string),
            site_domain: site_domain.map(str::to_string),
            ok: res.ok,
            error: res.error.clone(),
            truncated: res.truncated,
            cancelled: res.cancelled,
            timed_out: res.timed_out,
            started_at,
            duration_ms: res.duration_ms,
        };
        {
            let mut recent = self
                .recent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            recent.push_front(rec);
            while recent.len() > MAX_RECENT_EXECUTIONS {
                recent.pop_back();
            }
        }
        self.bus.publish(
            "capability.tool_executed",
            RuntimeEventSource::Control,
            RuntimeEventScope::System,
            json!({
                "executionId": res.execution_id,
                "toolId": res.tool_id,
                "toolName": res.tool_name,
                "ok": res.ok,
                "truncated": res.truncated,
                "cancelled": res.cancelled,
                "timedOut": res.timed_out,
                "durationMs": res.duration_ms,
                "error": res.error,
            }),
        );
    }
}

/// 纯 Rust JSON Schema 参数校验（支持 type/required/properties/additionalProperties/enum/min/max/minLength/maxLength/items）。
///
/// # Errors
/// 任何违反 Schema 约束的值返回可读路径错误。
pub fn validate_json_schema(schema: &Value, value: &Value) -> Result<(), String> {
    validate_at(schema, value, "$")
}

fn validate_at(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(obj) = schema.as_object() else {
        return Ok(());
    };

    if let Some(expected_type) = obj.get("type").and_then(Value::as_str) {
        let matches = match expected_type {
            "object" => value.is_object(),
            "string" => value.is_string(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "number" => value.is_number(),
            "boolean" => value.is_boolean(),
            "array" => value.is_array(),
            "null" => value.is_null(),
            _ => true,
        };
        if !matches {
            return Err(format!("{path} expected type '{expected_type}'"));
        }
    }

    if let Some(enum_vals) = obj.get("enum").and_then(Value::as_array)
        && !enum_vals.iter().any(|allowed| allowed == value)
    {
        return Err(format!("{path} must match one of the allowed enum values"));
    }

    if let Some(s) = value.as_str() {
        let len = s.chars().count();
        if let Some(min_len) = obj.get("minLength").and_then(Value::as_u64)
            && (len as u64) < min_len
        {
            return Err(format!("{path} length {len} < minLength {min_len}"));
        }
        if let Some(max_len) = obj.get("maxLength").and_then(Value::as_u64)
            && (len as u64) > max_len
        {
            return Err(format!("{path} length {len} > maxLength {max_len}"));
        }
    }

    if let Some(num) = value.as_f64() {
        if let Some(min_v) = obj.get("minimum").and_then(Value::as_f64)
            && num < min_v
        {
            return Err(format!("{path} value {num} < minimum {min_v}"));
        }
        if let Some(max_v) = obj.get("maximum").and_then(Value::as_f64)
            && num > max_v
        {
            return Err(format!("{path} value {num} > maximum {max_v}"));
        }
    }

    if let Some(arr) = value.as_array()
        && let Some(item_schema) = obj.get("items")
    {
        for (idx, item) in arr.iter().enumerate() {
            validate_at(item_schema, item, &format!("{path}[{idx}]"))?;
        }
    }

    if let Some(map) = value.as_object() {
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            for r in req {
                if let Some(field) = r.as_str()
                    && !map.contains_key(field)
                {
                    return Err(format!("{path}.{field} is required"));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        let disallow_additional =
            obj.get("additionalProperties").and_then(Value::as_bool) == Some(false);
        for (k, v) in map {
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_at(prop_schema, v, &format!("{path}.{k}"))?;
            } else if disallow_additional {
                return Err(format!("{path}.{k} is not allowed by schema"));
            }
        }
    }

    Ok(())
}

fn bound_output_value(val: Value, max_bytes: usize) -> (Value, bool) {
    let serialized = serde_json::to_string(&val).unwrap_or_default();
    if serialized.len() <= max_bytes {
        return (val, false);
    }
    let preview_cap = max_bytes.saturating_sub(256).max(64);
    let preview = utf8_truncate(&serialized, preview_cap);
    (
        json!({
            "truncated": true,
            "originalBytes": serialized.len(),
            "maxBytes": max_bytes,
            "preview": preview,
        }),
        true,
    )
}

fn utf8_truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---------------------------------------------------------------------------
// 内置 Discovery 与 Native 只读 Tool Handlers
// ---------------------------------------------------------------------------

struct CapabilitiesListHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for CapabilitiesListHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("all");
            let callable_only = args
                .get("callableOnly")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let snap = self.capabilities.snapshot();

            let mut out = serde_json::Map::new();
            out.insert("capabilityRevision".into(), json!(snap.capability_revision));
            out.insert(
                "effectiveCatalogHash".into(),
                json!(snap.effective_catalog_hash),
            );
            if matches!(kind, "all" | "skills") {
                let skills: Vec<Value> = snap
                    .skills
                    .iter()
                    .filter(|s| !callable_only || s.callable)
                    .map(|s| {
                        json!({
                            "id": s.id,
                            "name": s.name,
                            "description": s.description,
                            "source": s.source,
                            "stage": s.stage,
                            "callable": s.callable,
                            "hasScripts": s.has_scripts,
                        })
                    })
                    .collect();
                out.insert("skills".into(), Value::Array(skills));
            }
            if matches!(kind, "all" | "tools") {
                let tools: Vec<Value> = snap
                    .tools
                    .iter()
                    .filter(|t| !callable_only || t.callable)
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "name": t.name,
                            "description": t.description,
                            "origin": t.origin,
                            "source": t.source,
                            "stage": t.stage,
                            "callable": t.callable,
                        })
                    })
                    .collect();
                out.insert("tools".into(), Value::Array(tools));
            }
            if matches!(kind, "all" | "mcp") {
                let mcps: Vec<Value> = snap
                    .mcp_servers
                    .iter()
                    .filter(|m| !callable_only || m.connection_status == "connected")
                    .map(|m| {
                        json!({
                            "id": m.id,
                            "name": m.name,
                            "source": m.source,
                            "transport": m.transport,
                            "connectionStatus": m.connection_status,
                            "authorized": m.authorized,
                            "stage": m.stage,
                            "toolCount": m.declared_tools.len(),
                        })
                    })
                    .collect();
                out.insert("mcpServers".into(), Value::Array(mcps));
            }
            Ok(Value::Object(out))
        })
    }
}

struct SkillsSearchHandler {
    skills: Arc<SkillRuntime>,
}

impl ToolHandler for SkillsSearchHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize);
            let items = self.skills.search_skills(query, limit, true);
            Ok(json!({ "skills": items }))
        })
    }
}

struct SkillsDescribeHandler {
    skills: Arc<SkillRuntime>,
}

impl ToolHandler for SkillsDescribeHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let skill_id = args
                .get("skillId")
                .and_then(Value::as_str)
                .ok_or_else(|| "skillId is required".to_string())?;
            let desc = self.skills.describe_skill(skill_id)?;
            serde_json::to_value(desc).map_err(|e| format!("serialize skill desc failed: {e}"))
        })
    }
}

struct SkillsLoadHandler {
    skills: Arc<SkillRuntime>,
}

impl ToolHandler for SkillsLoadHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let skill_id = args
                .get("skillId")
                .and_then(Value::as_str)
                .ok_or_else(|| "skillId is required".to_string())?;
            let reference_path = args.get("referencePath").and_then(Value::as_str);
            let loaded = self.skills.load_skill(
                skill_id,
                reference_path,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
            )?;
            serde_json::to_value(loaded).map_err(|e| format!("serialize loaded skill failed: {e}"))
        })
    }
}

struct ToolsSearchHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for ToolsSearchHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let q = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize)
                .clamp(1, 50);
            let snap = self.capabilities.snapshot();
            let tools: Vec<Value> = snap
                .tools
                .into_iter()
                .filter(|t| t.callable)
                .filter(|t| {
                    q.is_empty()
                        || t.name.to_ascii_lowercase().contains(&q)
                        || t.description.to_ascii_lowercase().contains(&q)
                        || t.source.to_ascii_lowercase().contains(&q)
                })
                .take(limit)
                .map(|t| {
                    json!({
                        "id": t.id,
                        "name": t.name,
                        "description": t.description,
                        "origin": t.origin,
                        "source": t.source,
                        "stage": t.stage,
                        "callable": t.callable,
                    })
                })
                .collect();
            Ok(json!({
                "capabilityRevision": snap.capability_revision,
                "tools": tools,
            }))
        })
    }
}

struct ToolsSchemaHandler {
    capabilities: Arc<CapabilityStore>,
}

impl ToolHandler for ToolsSchemaHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let key = args
                .get("toolIdOrName")
                .and_then(Value::as_str)
                .ok_or_else(|| "toolIdOrName is required".to_string())?;
            let snap = self.capabilities.snapshot();
            let tool = snap
                .tools
                .into_iter()
                .find(|t| t.id == key || t.name == key)
                .ok_or_else(|| format!("tool '{key}' not found"))?;
            Ok(json!({
                "id": tool.id,
                "name": tool.name,
                "description": tool.description,
                "origin": tool.origin,
                "source": tool.source,
                "version": tool.version,
                "stage": tool.stage,
                "callable": tool.callable,
                "hasHandler": tool.has_handler,
                "blockedReason": tool.blocked_reason,
                "schema": tool.schema,
            }))
        })
    }
}

struct RuntimeStatusHandler {
    capabilities: Arc<CapabilityStore>,
    plane: Arc<PolicyPlane>,
    tool_runtime: std::sync::Weak<ToolRuntime>,
}

impl ToolHandler for RuntimeStatusHandler {
    fn call(&self, _args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let snap = self.capabilities.snapshot();
            let active_count = self
                .tool_runtime
                .upgrade()
                .map_or(0, |rt| rt.active_executions().len());
            Ok(json!({
                "globalTrafficMode": self.plane.traffic_mode(),
                "httpsInspection": self.plane.https_inspection(),
                "capabilityRevision": snap.capability_revision,
                "effectiveCatalogHash": snap.effective_catalog_hash,
                "governanceRevision": snap.governance.revision,
                "skillCount": snap.skills.len(),
                "callableSkillCount": snap.skills.iter().filter(|s| s.callable).count(),
                "toolCount": snap.tools.len(),
                "callableToolCount": snap.tools.iter().filter(|t| t.callable).count(),
                "mcpCount": snap.mcp_servers.len(),
                "connectedMcpCount": snap.mcp_servers.iter().filter(|m| m.connection_status == "connected").count(),
                "activeToolExecutions": active_count,
            }))
        })
    }
}

struct AgentsListHandler {
    agents: Arc<AgentRegistry>,
    plane: Arc<PolicyPlane>,
    process: Arc<dyn ProcessInfo>,
}

impl ToolHandler for AgentsListHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let kind_filter = args.get("kind").and_then(Value::as_str);
            let rules = self.plane.rules();
            let items: Vec<Value> = self
                .agents
                .list_agents(&rules, self.process.as_ref())
                .into_iter()
                .filter(|a| {
                    let kind_str = serde_json::to_value(a.kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    kind_filter.is_none_or(|k| k == kind_str)
                })
                .map(|a| {
                    json!({
                        "id": a.id,
                        "name": a.name,
                        "kind": a.kind,
                        "installState": a.install_state,
                        "running": a.running,
                        "mitmAuthorized": a.mitm_authorized,
                        "siteUrl": a.site_url,
                        "siteDomains": a.site_domains,
                        "capabilityPolicy": a.capability_policy,
                    })
                })
                .collect();
            Ok(json!({ "agents": items }))
        })
    }
}

struct RequestsRecentHandler {
    requests: Arc<RequestStore>,
}

impl ToolHandler for RequestsRecentHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as u32)
                .clamp(1, 50);
            let (rows, _) = self
                .requests
                .query(limit, None, None, None, None, false, false, None);
            let sanitized: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "id": r.id,
                        "ts": r.ts,
                        "agentId": r.agent_id,
                        "agentLabel": r.agent_label,
                        "host": r.host,
                        "method": r.method,
                        "path": r.path,
                        "originalModel": r.original_model,
                        "actualModel": r.actual_model,
                        "strategy": r.strategy,
                        "status": r.status,
                        "code": r.code,
                        "latency": r.latency,
                    })
                })
                .collect();
            Ok(json!({ "requests": sanitized }))
        })
    }
}

struct PolicyDryRunHandler {
    plane: Arc<PolicyPlane>,
}

impl ToolHandler for PolicyDryRunHandler {
    fn call(&self, args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let host = args
                .get("host")
                .and_then(Value::as_str)
                .ok_or_else(|| "host is required".to_string())?;
            let port = args
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .ok_or_else(|| "valid integer port (1..=65535) is required".to_string())?;
            let agent_id = args
                .get("agentId")
                .and_then(Value::as_str)
                .map(str::to_string);

            let snap = self.plane.snapshot();
            let evaluator =
                PolicyEvaluator::new(&snap.bypass, &snap.rules, snap.providers.as_deref())
                    .with_traffic_mode(self.plane.traffic_mode());
            let input = DryRunInput {
                app_stable_key: agent_id,
                host: host.to_string(),
                port,
                path: None,
                method: None,
                ingress_mode: IngressMode::SystemProxy,
            };
            let result = evaluator.dry_run(&snap.endpoints, &input, "", false);
            serde_json::to_value(result).map_err(|e| format!("serialize dry_run failed: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tokio::sync::Notify;

    fn test_runtime(
        suffix: &str,
    ) -> (
        PathBuf,
        Arc<CapabilityStore>,
        Arc<SkillRuntime>,
        Arc<ToolRuntime>,
    ) {
        let tmp =
            std::env::temp_dir().join(format!("qioqio-tool-rt-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let fake_home = tmp.join("home");
        fs::create_dir_all(fake_home.join(".claude/skills/deploy")).unwrap();
        fs::write(
            fake_home.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Deploy services safely\nversion: 1.0.0\n---\nCheck staging first.\n",
        )
        .unwrap();

        let caps = Arc::new(CapabilityStore::load_or_init(tmp.join("capabilities.json")));
        let skills_dir = tmp.join("skills");
        let skill_rt = Arc::new(SkillRuntime::new(Arc::clone(&caps), skills_dir.clone()));
        let plane = Arc::new(PolicyPlane::new(
            qioqio_policy::BypassConfig::empty(),
            qioqio_policy::OrderedRuleStore::new(),
            qioqio_policy::EndpointRegistry::from_document(
                &qioqio_policy::EndpointDocument::builtin(),
            )
            .unwrap(),
        ));
        let agents = Arc::new(AgentRegistry::load_or_init(
            tmp.join("agents.json"),
            tmp.join("profiles.json"),
        ));
        let requests = Arc::new(RequestStore::new());
        let process: Arc<dyn ProcessInfo> =
            Arc::new(qioqio_platform::process::FakeProcessInfo::new());
        let bus = Arc::new(EventBus::new(128));

        let tool_rt = ToolRuntime::new(ToolRuntimeDeps {
            capabilities: Arc::clone(&caps),
            skills: Arc::clone(&skill_rt),
            plane,
            agents,
            requests,
            process,
            bus,
        });
        caps.scan_with_dirs(
            Some(&fake_home),
            &[],
            None,
            &[],
            &[],
            Some(&skills_dir),
            1_000,
        );
        (tmp, caps, skill_rt, tool_rt)
    }

    #[tokio::test]
    async fn executes_discovery_and_native_tools_and_enforces_schema_and_revocation() {
        let (tmp, caps, _skill_rt, tool_rt) = test_runtime("exec");

        // Schema validation failure (missing required host)
        let bad = tool_rt
            .execute_tool(
                "qioqio.policy.dry_run",
                json!({ "port": 443 }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(!bad.ok);
        assert!(bad.error.as_deref().unwrap_or("").contains("validation"));

        // Real execution: runtime status
        let status = tool_rt
            .execute_tool("qioqio.runtime.status", json!({}), None, None, None, None)
            .await;
        assert!(status.ok, "{status:?}");
        assert_eq!(status.output["callableToolCount"], 10);

        // Real execution: skills.search -> skills.load
        let found = tool_rt
            .execute_tool(
                "qioqio.skills.search",
                json!({ "query": "deploy" }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(found.ok, "{found:?}");
        let sid = found.output["skills"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let loaded = tool_rt
            .execute_tool(
                "qioqio.skills.load",
                json!({ "skillId": sid }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(loaded.ok, "{loaded:?}");
        assert!(
            loaded.output["content"]
                .as_str()
                .unwrap()
                .contains("Check staging")
        );
        assert_eq!(loaded.output["scriptsExecutable"], false);

        // Even after a skill was loaded, revoking a tool immediately blocks next invocation
        caps.set_item_enabled("tool", "tool-native-policy-dry-run", false, 2_000)
            .unwrap();
        let blocked = tool_rt
            .execute_tool(
                "qioqio.policy.dry_run",
                json!({ "host": "api.openai.com", "port": 443 }),
                None,
                None,
                None,
                None,
            )
            .await;
        assert!(!blocked.ok);
        assert_eq!(blocked.error.as_deref(), Some("tool_disabled"));

        let _ = fs::remove_dir_all(&tmp);
    }

    struct SlowHugeHandler {
        started_notify: Arc<Notify>,
        delay_ms: u64,
        huge_len: usize,
    }

    impl ToolHandler for SlowHugeHandler {
        fn call(&self, _args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
            Box::pin(async move {
                self.started_notify.notify_one();
                if self.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
                }
                Ok(json!({ "blob": "A".repeat(self.huge_len) }))
            })
        }
    }

    #[tokio::test]
    async fn enforces_output_truncation_timeout_and_cancellation() {
        let (tmp, caps, _skill_rt, tool_rt) = test_runtime("limits");

        // Use an authorized/connected mock MCP state to host dynamic handler cleanly
        let own_mcp = vec![qioqio_contract::ExternalMcpServerConfig {
            id: "mcp-test".into(),
            name: "test".into(),
            transport: "stdio".into(),
            command_or_url: "cat".into(),
            args: vec![],
            env_keys: vec![],
            target_agents: vec![],
            enabled: true,
            note: None,
            updated_at: None,
        }];
        caps.scan_with_dirs(None, &[], None, &[], &own_mcp, None, 1_000);
        caps.set_live_mcp_state(
            "mcp-test",
            crate::capabilities::LiveMcpRuntimeState {
                connection_status: "connected".into(),
                declared_tools: vec![crate::capabilities::McpDeclaredItem {
                    name: "heavy".into(),
                    description: "heavy test".into(),
                    uri: None,
                    input_schema: Some(json!({ "type": "object" })),
                }],
                declared_resources: vec![],
                declared_prompts: vec![],
                last_error: None,
            },
            2_000,
        );

        let notify = Arc::new(Notify::new());
        tool_rt.register_dynamic_handler(
            "tool-mcp-mcp-test-heavy".into(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&notify),
                delay_ms: 0,
                huge_len: 120 * 1024,
            }),
        );
        let truncated = tool_rt
            .execute_tool("tool-mcp-mcp-test-heavy", json!({}), None, None, None, None)
            .await;
        assert!(truncated.ok, "{truncated:?}");
        assert!(truncated.truncated);
        assert!(truncated.output["originalBytes"].as_u64().unwrap() > MAX_TOOL_OUTPUT_BYTES as u64);

        // Timeout
        tool_rt.register_dynamic_handler(
            "tool-mcp-mcp-test-heavy".into(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&notify),
                delay_ms: 500,
                huge_len: 10,
            }),
        );
        let timed = tool_rt
            .execute_tool(
                "tool-mcp-mcp-test-heavy",
                json!({}),
                None,
                None,
                None,
                Some(25),
            )
            .await;
        assert!(!timed.ok);
        assert!(timed.timed_out);

        // Cancellation via cancel_for_capability (use fresh Notify so prior permits never leak)
        let cancel_notify = Arc::new(Notify::new());
        tool_rt.register_dynamic_handler(
            "tool-mcp-mcp-test-heavy".into(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&cancel_notify),
                delay_ms: 5_000,
                huge_len: 10,
            }),
        );
        let rt_clone = Arc::clone(&tool_rt);
        let notify_wait = Arc::clone(&cancel_notify);
        let fut = tokio::spawn(async move {
            rt_clone
                .execute_tool(
                    "tool-mcp-mcp-test-heavy",
                    json!({}),
                    None,
                    None,
                    None,
                    Some(5_000),
                )
                .await
        });
        notify_wait.notified().await;
        let cancelled_count = tool_rt.cancel_for_capability("mcp-test");
        assert_eq!(cancelled_count, 1);
        let cancelled = fut.await.unwrap();
        assert!(!cancelled.ok);
        assert!(cancelled.cancelled);

        let _ = fs::remove_dir_all(&tmp);
    }
}
