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
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use qioqio_contract::{DryRunInput, IngressMode, RuntimeEventScope, RuntimeEventSource};
use qioqio_gateway::PolicyPlane;
use qioqio_platform::process::ProcessInfo;
use qioqio_policy::PolicyEvaluator;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use crate::agents::AgentRegistry;
use crate::approvals::{
    ApprovalDecisionKind, ApprovalManager, ApprovalMode, ApprovalOutcome, ApprovalRequest,
    ApprovalStatus, side_effects_hint_for_tool,
};
use crate::capabilities::{
    CapabilityDecision, CapabilityStage, CapabilityStore, DiscoveredToolRecord,
};
use crate::events::{EventBus, now_unix_ms};
use crate::requests::RequestStore;
use crate::skill_runtime::SkillRuntime;

pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
pub const OUTPUT_SPILL_THRESHOLD_CHARS: usize = 12_000;
const MAX_SPILLED_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SPILLED_OUTPUT_ENTRIES: usize = 40;
const SPILLED_OUTPUT_TTL_MS: u64 = 30 * 60 * 1000;
pub const DEFAULT_TOOL_TIMEOUT_MS: u64 = 30_000;
const MAX_RECENT_EXECUTIONS: usize = 100;

/// 明确区分的工具执行终态（防止取消/阻断/远端未知状态被混淆为已完成）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutcomeStatus {
    Completed,
    #[default]
    Failed,
    Blocked,
    TimedOut,
    CancelRequested,
    CancelledConfirmed,
    RemoteOutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionProbeStage {
    AfterInitialPolicy,
    AfterHandlerLookup,
    DuringParamValidation,
    BeforeActiveRegistration,
}

/// 测试同步探针：确定性挂起 `execute_tool_with_options` 在精确准入边界上（无需 random sleep）。
pub struct AdmissionProbe {
    pub stage: AdmissionProbeStage,
    pub entered: Arc<Notify>,
    pub proceed: Arc<Notify>,
}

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
    pub default_workspace: Option<String>,
    pub extra_workspace_roots: Vec<String>,
    pub cancel_rx: watch::Receiver<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionResult {
    pub execution_id: String,
    pub tool_id: String,
    pub tool_name: String,
    pub ok: bool,
    #[serde(default)]
    pub status: ExecutionOutcomeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_chars: Option<usize>,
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
    #[serde(default)]
    pub status: ExecutionOutcomeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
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
    pub parent_plugin_id: Option<String>,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_domain: Option<String>,
    #[serde(default)]
    pub capability_version: String,
    #[serde(default)]
    pub is_remote_mcp: bool,
    pub started_at: u64,
}

struct ActiveExecution {
    summary: ActiveToolSummary,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct AdmissionState {
    revocation_epoch: u64,
    capability_epochs: BTreeMap<String, u64>,
    active: BTreeMap<String, ActiveExecution>,
}

impl AdmissionState {
    fn epoch_for(&self, id: &str) -> u64 {
        self.capability_epochs.get(id).copied().unwrap_or(0)
    }

    fn bump_epoch(&mut self, id: &str) {
        let entry = self.capability_epochs.entry(id.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

#[derive(Clone)]
struct RegisteredHandler {
    handler: Arc<dyn ToolHandler>,
    generation: u64,
}

#[derive(Default)]
struct HandlerRegistry {
    map: BTreeMap<String, RegisteredHandler>,
    next_generation: u64,
}

impl HandlerRegistry {
    fn insert(&mut self, key: String, handler: Arc<dyn ToolHandler>) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        let generation = self.next_generation;
        self.map.insert(
            key,
            RegisteredHandler {
                handler,
                generation,
            },
        );
        generation
    }
}

struct ActiveExecutionDropGuard<'a> {
    runtime: &'a ToolRuntime,
    execution_id: String,
}

impl Drop for ActiveExecutionDropGuard<'_> {
    fn drop(&mut self) {
        let mut adm = self
            .runtime
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.active.remove(&self.execution_id);
    }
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
    agents: Arc<AgentRegistry>,
    approvals: Arc<ApprovalManager>,
    bus: Arc<EventBus>,
    handlers: RwLock<HandlerRegistry>,
    admission: Mutex<AdmissionState>,
    session_tool_grants: Mutex<BTreeMap<String, BTreeSet<String>>>,
    session_workspace_grants: Mutex<BTreeMap<String, Vec<String>>>,
    session_default_workspaces: Mutex<BTreeMap<String, String>>,
    spilled_outputs: Arc<SpilledOutputStore>,
    recent: Mutex<VecDeque<ToolExecutionRecord>>,
    seq: AtomicU64,
    blocked_control_port: Arc<AtomicU16>,
    probe: RwLock<Option<Arc<AdmissionProbe>>>,
}

impl ToolRuntime {
    #[must_use]
    pub fn new(deps: ToolRuntimeDeps) -> Arc<Self> {
        let approvals = ApprovalManager::new(Arc::clone(&deps.capabilities), Arc::clone(&deps.bus));
        deps.skills
            .attach_runtime_deps(Arc::clone(&approvals), Arc::clone(&deps.agents));

        let spilled_outputs = Arc::new(SpilledOutputStore::default());
        let rt = Arc::new(Self {
            capabilities: Arc::clone(&deps.capabilities),
            agents: Arc::clone(&deps.agents),
            approvals,
            bus: Arc::clone(&deps.bus),
            handlers: RwLock::new(HandlerRegistry::default()),
            admission: Mutex::new(AdmissionState::default()),
            session_tool_grants: Mutex::new(BTreeMap::new()),
            session_workspace_grants: Mutex::new(BTreeMap::new()),
            session_default_workspaces: Mutex::new(BTreeMap::new()),
            spilled_outputs: Arc::clone(&spilled_outputs),
            recent: Mutex::new(VecDeque::new()),
            seq: AtomicU64::new(1),
            blocked_control_port: Arc::new(AtomicU16::new(18082)),
            probe: RwLock::new(None),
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
                    agents: Arc::clone(&deps.agents),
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
                    agents: Arc::clone(&deps.agents),
                }),
            );
            handlers.insert(
                "qioqio.tools.schema".into(),
                Arc::new(ToolsSchemaHandler {
                    capabilities: Arc::clone(&deps.capabilities),
                    agents: Arc::clone(&deps.agents),
                }),
            );
            handlers.insert(
                "qioqio.tools.read_output".into(),
                Arc::new(ToolsReadOutputHandler {
                    spilled_outputs: Arc::clone(&spilled_outputs),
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
            crate::local_tools::register_local_tool_handlers(
                |name, handler| {
                    handlers.insert(name, handler);
                },
                Arc::clone(&deps.capabilities),
                Arc::clone(&rt.blocked_control_port),
            );
            handlers.insert(
                "qioqio.schedule.manage".into(),
                Arc::new(crate::schedules::ScheduleManageToolHandler::new(
                    Arc::new(crate::schedules::ScheduleStore::in_memory()),
                    Arc::clone(&deps.bus),
                )),
            );
        }

        rt.capabilities
            .sync_registered_handlers(rt.registered_ids(), now_unix_ms());
        rt
    }

    pub fn set_blocked_control_port(&self, port: u16) {
        self.blocked_control_port.store(port, Ordering::Relaxed);
    }

    #[must_use]
    pub fn approvals(&self) -> &Arc<ApprovalManager> {
        &self.approvals
    }

    pub fn set_admission_probe(&self, probe: Option<Arc<AdmissionProbe>>) {
        *self
            .probe
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = probe;
    }

    async fn hit_probe(&self, stage: AdmissionProbeStage) {
        let maybe_probe = {
            let guard = self
                .probe
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.as_ref().filter(|p| p.stage == stage).cloned()
        };
        if let Some(probe) = maybe_probe {
            probe.entered.notify_one();
            probe.proceed.notified().await;
        }
    }

    pub fn register_dynamic_handler(&self, tool_id: String, handler: Arc<dyn ToolHandler>) {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tool_id, handler);
        self.capabilities
            .sync_registered_handlers(self.registered_ids(), now_unix_ms());
    }

    /// 原子替换单个 MCP Server 的所有 Handler 并取消旧执行，避免 N 次中间 Revision 窗口。
    pub fn replace_mcp_handlers_batch(
        &self,
        server_id: &str,
        entries: Vec<(String, Arc<dyn ToolHandler>)>,
    ) {
        let prefix = format!("tool-mcp-{server_id}-");
        let _ = self.cancel_for_capability(server_id);
        {
            let mut reg = self
                .handlers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.map.retain(|k, _| !k.starts_with(&prefix));
            for (tool_id, handler) in entries {
                reg.insert(tool_id, handler);
            }
        }
        self.capabilities
            .sync_registered_handlers(self.registered_ids(), now_unix_ms());
    }

    pub fn unregister_handler(&self, tool_id: &str) {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map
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
            .map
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
            .map
            .keys()
            .cloned()
            .collect()
    }

    pub fn cancel_execution(&self, execution_id: &str) -> bool {
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        if let Some(entry) = adm.active.get(execution_id) {
            let _ = entry.cancel_tx.send(true);
            return true;
        }
        false
    }

    pub fn bump_capability_epoch(&self, target_id: &str) {
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        adm.bump_epoch(target_id);
    }

    pub fn cancel_for_capability(&self, target_id: &str) -> usize {
        let mut count = self.approvals.invalidate_or_cancel_matching(
            target_id,
            ApprovalStatus::Invalidated,
            &format!("capability '{target_id}' revoked or disabled"),
        );
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        adm.bump_epoch(target_id);
        let mut matched_ids = Vec::new();
        for entry in adm.active.values() {
            if entry.summary.tool_id == target_id
                || entry.summary.tool_name == target_id
                || entry.summary.parent_mcp_id.as_deref() == Some(target_id)
                || entry.summary.parent_plugin_id.as_deref() == Some(target_id)
            {
                let _ = entry.cancel_tx.send(true);
                matched_ids.push(entry.summary.tool_id.clone());
                count += 1;
            }
        }
        for tid in matched_ids {
            adm.bump_epoch(&tid);
        }
        count
    }

    pub fn set_session_workspace(&self, session_id: &str, dir: Option<&str>) {
        let mut map = self
            .session_default_workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match dir.map(str::trim).filter(|s| !s.is_empty()) {
            Some(path) => {
                map.insert(session_id.to_string(), path.to_string());
            }
            None => {
                map.remove(session_id);
            }
        }
    }

    #[must_use]
    pub fn get_session_workspace(&self, session_id: &str) -> Option<String> {
        self.session_default_workspaces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    /// 策略变动后对全部活跃执行与等待审批做重新评估：任何不再被 `Allow` 放行的运行中调用立即触发取消！
    pub fn cancel_disallowed_by_current_policy(&self) -> usize {
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        let mut cancelled = 0usize;
        let mut bumped_ids = Vec::new();
        for entry in adm.active.values() {
            let agent_pol = self.agent_registry_policy_for(entry.summary.agent_id.as_deref());
            let eval = self.capabilities.evaluate_tool_policy(
                &entry.summary.tool_id,
                entry.summary.agent_id.as_deref(),
                entry.summary.site_domain.as_deref(),
                agent_pol.as_deref(),
            );
            if eval.decision == CapabilityDecision::Deny
                || eval.capability_version != entry.summary.capability_version
            {
                let _ = entry.cancel_tx.send(true);
                bumped_ids.push(entry.summary.tool_id.clone());
                cancelled += 1;
            }
        }
        for tid in bumped_ids {
            adm.bump_epoch(&tid);
        }
        drop(adm);

        let capabilities = Arc::clone(&self.capabilities);
        let agents = Arc::clone(&self.agents);
        cancelled += self.approvals.cancel_where(
            ApprovalStatus::Invalidated,
            "capability policy changed while awaiting approval",
            |rec| {
                if rec.capability_kind == "workspace_root" {
                    return !capabilities.snapshot().governance.policies.global.tools_enabled;
                }
                let agent_pol = rec
                    .agent_id
                    .as_deref()
                    .and_then(|aid| agents.get_stored_agent_policy(aid))
                    .and_then(|(_, _, _, pol)| pol);
                if rec.capability_kind == "skill" {
                    let ev = capabilities.evaluate_skill_policy(
                        &rec.capability_id,
                        rec.agent_id.as_deref(),
                        rec.site_domain.as_deref(),
                        agent_pol.as_deref(),
                    );
                    ev.decision == CapabilityDecision::Deny
                        || ev.capability_version != rec.capability_version
                } else {
                    let ev = capabilities.evaluate_tool_policy(
                        &rec.capability_id,
                        rec.agent_id.as_deref(),
                        rec.site_domain.as_deref(),
                        agent_pol.as_deref(),
                    );
                    ev.decision == CapabilityDecision::Deny
                        || ev.capability_version != rec.capability_version
                }
            },
        );
        cancelled
    }

    pub fn cancel_all_active(&self, reason: &str) -> usize {
        let mut count = self.approvals.cancel_all(reason);
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        for entry in adm.active.values() {
            let _ = entry.cancel_tx.send(true);
            count += 1;
        }
        count
    }

    pub fn cancel_for_session(&self, session_id: &str, reason: &str) -> usize {
        let mut count = self.approvals.cancel_for_session(session_id, reason);
        let mut adm = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        adm.revocation_epoch = adm.revocation_epoch.saturating_add(1);
        for entry in adm.active.values() {
            if entry.summary.session_id.as_deref() == Some(session_id) {
                let _ = entry.cancel_tx.send(true);
                count += 1;
            }
        }
        count
    }

    #[must_use]
    pub fn active_executions(&self) -> Vec<ActiveToolSummary> {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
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

    #[must_use]
    pub fn agent_registry_policy_for(&self, agent_id: Option<&str>) -> Option<String> {
        let aid = agent_id?;
        self.agents
            .get_stored_agent_policy(aid)
            .and_then(|(_, _, _, pol)| pol)
    }

    fn lookup_handler_for_tool(&self, tool: &DiscoveredToolRecord) -> Option<RegisteredHandler> {
        let reg = self
            .handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tool.parent_mcp_id.is_some() || tool.parent_plugin_id.is_some() {
            reg.map.get(&tool.id).cloned()
        } else {
            reg.map
                .get(&tool.id)
                .or_else(|| reg.map.get(&tool.name))
                .cloned()
        }
    }

    /// 完整执行一次 Tool 调用（默认 `ApprovalMode::Auto`：有在线审批端时提示 `Ask`，离线安全拒绝）。
    pub async fn execute_tool(
        &self,
        tool_id_or_name: &str,
        args: Value,
        session_id: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> ToolExecutionResult {
        self.execute_tool_with_options(
            tool_id_or_name,
            args,
            session_id,
            agent_id,
            site_domain,
            timeout_ms,
            None,
            ApprovalMode::default(),
        )
        .await
    }

    /// 完整执行一次 Tool 调用：权威权限检查 -> `Ask` 交互/安全拒绝 -> 严格 Handler 查找 ->
    /// Schema 校验 -> 原子准入锁二次核验 -> RAII 受控超时/取消执行 -> 64KiB 截断 -> 审计。
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_tool_with_options(
        &self,
        tool_id_or_name: &str,
        args: Value,
        session_id: Option<&str>,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        timeout_ms: Option<u64>,
        mut external_cancel: Option<watch::Receiver<bool>>,
        approval_mode: ApprovalMode,
    ) -> ToolExecutionResult {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let execution_id = format!("exec-{seq}");
        let started_at = now_unix_ms();
        let started = Instant::now();

        if external_cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool_id_or_name.to_string(),
                tool_name: tool_id_or_name.to_string(),
                ok: false,
                status: ExecutionOutcomeStatus::CancelledConfirmed,
                approval_id: None,
                output: Value::Null,
                output_id: None,
                total_chars: None,
                error: Some("tool execution cancelled before start".into()),
                truncated: false,
                cancelled: true,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
            };
            self.record_finish(&res, None, session_id, agent_id, site_domain, started_at);
            return res;
        }

        let agent_reg_pol = self.agent_registry_policy_for(agent_id);
        let eval = self.capabilities.evaluate_tool_policy(
            tool_id_or_name,
            agent_id,
            site_domain,
            agent_reg_pol.as_deref(),
        );
        if eval.decision == CapabilityDecision::Deny {
            let (tid, tname, parent_mcp) = eval.record.as_ref().map_or_else(
                || {
                    (
                        tool_id_or_name.to_string(),
                        tool_id_or_name.to_string(),
                        None,
                    )
                },
                |t| (t.id.clone(), t.name.clone(), t.parent_mcp_id.clone()),
            );
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tid,
                tool_name: tname,
                ok: false,
                status: ExecutionOutcomeStatus::Blocked,
                approval_id: None,
                output: Value::Null,
                output_id: None,
                total_chars: None,
                error: Some(eval.reason),
                truncated: false,
                cancelled: false,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
            };
            self.record_finish(
                &res,
                parent_mcp.as_deref(),
                session_id,
                agent_id,
                site_domain,
                started_at,
            );
            return res;
        }

        let tool = eval
            .record
            .clone()
            .expect("Allow or Ask evaluation always has record");
        let (init_id_epoch, init_name_epoch, init_mcp_epoch, init_plugin_epoch) = {
            let adm = self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                adm.epoch_for(&tool.id),
                adm.epoch_for(&tool.name),
                tool.parent_mcp_id
                    .as_deref()
                    .map_or(0, |id| adm.epoch_for(id)),
                tool.parent_plugin_id
                    .as_deref()
                    .map_or(0, |id| adm.epoch_for(id)),
            )
        };
        self.hit_probe(AdmissionProbeStage::AfterInitialPolicy)
            .await;

        let normalized_args = if args.is_null() { json!({}) } else { args };
        if let Err(schema_err) = validate_json_schema(&tool.schema, &normalized_args) {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                status: ExecutionOutcomeStatus::Failed,
                approval_id: None,
                output: Value::Null,
                output_id: None,
                total_chars: None,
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

        let session_default_workspace = session_id.and_then(|sid| self.get_session_workspace(sid));
        let mut extra_workspace_roots: Vec<String> = Vec::new();
        if let Some(ref ws) = session_default_workspace {
            extra_workspace_roots.push(ws.clone());
        }
        if let Some(sid) = session_id {
            let grants = self
                .session_workspace_grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(sid)
                .cloned()
                .unwrap_or_default();
            for g in grants {
                if !extra_workspace_roots.contains(&g) {
                    extra_workspace_roots.push(g);
                }
            }
        }

        let mut combined_roots = extra_workspace_roots.clone();
        for r in self.capabilities.workspace_roots() {
            if !combined_roots.contains(&r) {
                combined_roots.push(r);
            }
        }

        match crate::local_tools::detect_missing_workspace_grant(
            &tool.name,
            &normalized_args,
            &combined_roots,
        ) {
            Ok(None) => {}
            Ok(Some(grant)) => {
                let grant_root_str = grant.grant_root.to_string_lossy().to_string();
                let ws_req = ApprovalRequest {
                    capability_kind: "workspace_root".into(),
                    capability_id: grant_root_str.clone(),
                    capability_name: format!("目录访问 · {}", grant.display_name),
                    source: "qioqio".into(),
                    parent_mcp_id: None,
                    capability_version: grant_root_str.clone(),
                    revision_at_request: eval.revision,
                    agent_id: agent_id.map(str::to_string),
                    site_domain: site_domain.map(str::to_string),
                    session_id: session_id.map(str::to_string),
                    arguments_summary: format!(
                        "授权目录：{}\n目标路径：{}\n调用工具：{}",
                        grant.grant_root.display(),
                        grant.target_path.display(),
                        tool.name
                    ),
                    side_effects_hint:
                        "允许访问此本地目录；选择「允许并加入白名单」后下次自动放行".into(),
                };
                match self
                    .approvals
                    .request_approval(ws_req, external_cancel.clone(), approval_mode)
                    .await
                {
                    Ok(out) => {
                        if !extra_workspace_roots.contains(&grant_root_str) {
                            extra_workspace_roots.push(grant_root_str.clone());
                        }
                        if out.decision == ApprovalDecisionKind::AllowSession
                            && let Some(sid) = session_id
                        {
                            let mut map = self
                                .session_workspace_grants
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let entry = map.entry(sid.to_string()).or_default();
                            if !entry.contains(&grant_root_str) {
                                entry.push(grant_root_str);
                            }
                        }
                    }
                    Err(rej) => {
                        let (status, cancelled, timed_out) = match rej.status {
                            ApprovalStatus::TimedOut => (ExecutionOutcomeStatus::TimedOut, false, true),
                            ApprovalStatus::Cancelled | ApprovalStatus::Invalidated => {
                                (ExecutionOutcomeStatus::CancelledConfirmed, true, false)
                            }
                            _ => (ExecutionOutcomeStatus::Blocked, false, false),
                        };
                        let res = ToolExecutionResult {
                            execution_id,
                            tool_id: tool.id.clone(),
                            tool_name: tool.name.clone(),
                            ok: false,
                            status,
                            approval_id: rej.approval_id,
                            output: Value::Null,
                            output_id: None,
                            total_chars: None,
                            error: Some(rej.message),
                            truncated: false,
                            cancelled,
                            timed_out,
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
                }
            }
            Err(ws_err) => {
                let res = ToolExecutionResult {
                    execution_id,
                    tool_id: tool.id.clone(),
                    tool_name: tool.name.clone(),
                    ok: false,
                    status: ExecutionOutcomeStatus::Blocked,
                    approval_id: None,
                    output: Value::Null,
                    output_id: None,
                    total_chars: None,
                    error: Some(ws_err),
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
        }

        let mut approval_id: Option<String> = None;
        let mut approved_outcome: Option<ApprovalOutcome> = None;
        let mut session_tool_approved = session_id.is_some_and(|sid| {
            self.session_tool_grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(sid)
                .is_some_and(|set| set.contains(&tool.id))
        });

        let elevated_schedule_approval = tool.name == "qioqio.schedule.manage"
            && matches!(
                normalized_args.get("action").and_then(Value::as_str),
                Some("create" | "update")
            )
            && (normalized_args
                .get("workMode")
                .and_then(Value::as_str)
                .and_then(qioqio_contract::ScheduleWorkMode::parse_loose)
                .is_some_and(|m| {
                    matches!(
                        m,
                        qioqio_contract::ScheduleWorkMode::Auto
                            | qioqio_contract::ScheduleWorkMode::FullAccess
                    )
                })
                || normalized_args
                    .get("webhookUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|u| !u.trim().is_empty()));

        if (eval.decision == CapabilityDecision::Ask && !session_tool_approved)
            || elevated_schedule_approval
        {
            let req = ApprovalRequest {
                capability_kind: "tool".into(),
                capability_id: tool.id.clone(),
                capability_name: tool.name.clone(),
                source: tool.source.clone(),
                parent_mcp_id: tool.parent_mcp_id.clone(),
                capability_version: eval.capability_version.clone(),
                revision_at_request: eval.revision,
                agent_id: agent_id.map(str::to_string),
                site_domain: site_domain.map(str::to_string),
                session_id: session_id.map(str::to_string),
                arguments_summary: crate::local_tools::format_approval_summary(
                    &tool.name,
                    &normalized_args,
                    &combined_roots,
                ),
                side_effects_hint: side_effects_hint_for_tool(
                    &tool.origin,
                    tool.read_only,
                    &tool.name,
                ),
            };
            match self
                .approvals
                .request_approval(req, external_cancel.clone(), approval_mode)
                .await
            {
                Ok(out) => {
                    approval_id = Some(out.approval_id.clone());
                    if out.decision == ApprovalDecisionKind::AllowSession {
                        session_tool_approved = true;
                        if let Some(sid) = session_id {
                            self.session_tool_grants
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .entry(sid.to_string())
                                .or_default()
                                .insert(tool.id.clone());
                        }
                    }
                    approved_outcome = Some(out);
                }
                Err(rej) => {
                    let (status, cancelled, timed_out) = match rej.status {
                        ApprovalStatus::TimedOut => (ExecutionOutcomeStatus::TimedOut, false, true),
                        ApprovalStatus::Cancelled | ApprovalStatus::Invalidated => {
                            (ExecutionOutcomeStatus::CancelledConfirmed, true, false)
                        }
                        _ => (ExecutionOutcomeStatus::Blocked, false, false),
                    };
                    let res = ToolExecutionResult {
                        execution_id,
                        tool_id: tool.id.clone(),
                        tool_name: tool.name.clone(),
                        ok: false,
                        status,
                        approval_id: rej.approval_id,
                        output: Value::Null,
                        output_id: None,
                        total_chars: None,
                        error: Some(rej.message),
                        truncated: false,
                        cancelled,
                        timed_out,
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
            }
        }

        let Some(initial_handler) = self.lookup_handler_for_tool(&tool) else {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                status: ExecutionOutcomeStatus::Blocked,
                approval_id,
                output: Value::Null,
                output_id: None,
                total_chars: None,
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
        self.hit_probe(AdmissionProbeStage::AfterHandlerLookup)
            .await;

        self.hit_probe(AdmissionProbeStage::DuringParamValidation)
            .await;
        if let Err(schema_err) = validate_json_schema(&tool.schema, &normalized_args) {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                status: ExecutionOutcomeStatus::Failed,
                approval_id,
                output: Value::Null,
                output_id: None,
                total_chars: None,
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

        self.hit_probe(AdmissionProbeStage::BeforeActiveRegistration)
            .await;

        if external_cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                status: ExecutionOutcomeStatus::CancelledConfirmed,
                approval_id,
                output: Value::Null,
                output_id: None,
                total_chars: None,
                error: Some("tool execution cancelled before admission".into()),
                truncated: false,
                cancelled: true,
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
        let is_remote_mcp = tool.parent_mcp_id.is_some();

        // 原子准入锁内二次核验策略/版本/Handler 并登记 `active`，消除 TOCTOU 竞争窗口。
        let admission_err: Option<(ExecutionOutcomeStatus, String)> = {
            let mut adm = self
                .admission
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let live_eval = self.capabilities.evaluate_tool_policy(
                &tool.id,
                agent_id,
                site_domain,
                agent_reg_pol.as_deref(),
            );
            let live_handler = self.lookup_handler_for_tool(&tool);
            let epoch_changed = adm.epoch_for(&tool.id) != init_id_epoch
                || adm.epoch_for(&tool.name) != init_name_epoch
                || tool
                    .parent_mcp_id
                    .as_deref()
                    .is_some_and(|id| adm.epoch_for(id) != init_mcp_epoch)
                || tool
                    .parent_plugin_id
                    .as_deref()
                    .is_some_and(|id| adm.epoch_for(id) != init_plugin_epoch);

            if live_eval.decision == CapabilityDecision::Deny {
                if let Some(ref apr) = approved_outcome {
                    self.approvals
                        .mark_post_approval_invalidated(&apr.approval_id, &live_eval.reason);
                }
                Some((ExecutionOutcomeStatus::Blocked, live_eval.reason))
            } else if epoch_changed {
                if let Some(ref apr) = approved_outcome {
                    self.approvals.mark_post_approval_invalidated(
                        &apr.approval_id,
                        "capability was revoked or toggled during admission",
                    );
                }
                Some((
                    ExecutionOutcomeStatus::CancelledConfirmed,
                    "capability was revoked or toggled during admission".into(),
                ))
            } else if live_eval.capability_version != eval.capability_version {
                if let Some(ref apr) = approved_outcome {
                    self.approvals.mark_post_approval_invalidated(
                        &apr.approval_id,
                        "tool schema or version changed before execution admission",
                    );
                }
                Some((
                    ExecutionOutcomeStatus::Blocked,
                    "tool schema or capability version changed before execution".into(),
                ))
            } else if live_eval.decision == CapabilityDecision::Ask
                && approved_outcome.is_none()
                && !session_tool_approved
            {
                Some((
                    ExecutionOutcomeStatus::Blocked,
                    format!("approval_required: {}", live_eval.reason),
                ))
            } else if let Some(ref out_apr) = approved_outcome
                && out_apr.decision == ApprovalDecisionKind::AllowOnce
                && out_apr.requested_version != live_eval.capability_version
            {
                self.approvals.mark_post_approval_invalidated(
                    &out_apr.approval_id,
                    "approved version no longer matches current capability",
                );
                Some((
                    ExecutionOutcomeStatus::Blocked,
                    "approval invalidated: version mismatch".into(),
                ))
            } else if !live_handler
                .as_ref()
                .is_some_and(|lh| lh.generation == initial_handler.generation)
            {
                Some((
                    ExecutionOutcomeStatus::Blocked,
                    "tool handler was replaced or unregistered during admission".into(),
                ))
            } else {
                adm.active.insert(
                    execution_id.clone(),
                    ActiveExecution {
                        summary: ActiveToolSummary {
                            execution_id: execution_id.clone(),
                            tool_id: tool.id.clone(),
                            tool_name: tool.name.clone(),
                            parent_mcp_id: tool.parent_mcp_id.clone(),
                            parent_plugin_id: tool.parent_plugin_id.clone(),
                            source: tool.source.clone(),
                            session_id: session_id.map(str::to_string),
                            agent_id: agent_id.map(str::to_string),
                            site_domain: site_domain.map(str::to_string),
                            capability_version: live_eval.capability_version,
                            is_remote_mcp,
                            started_at,
                        },
                        cancel_tx: cancel_tx.clone(),
                    },
                );
                None
            }
        };

        if let Some((status, err_msg)) = admission_err {
            let res = ToolExecutionResult {
                execution_id,
                tool_id: tool.id.clone(),
                tool_name: tool.name.clone(),
                ok: false,
                status,
                approval_id,
                output: Value::Null,
                output_id: None,
                total_chars: None,
                error: Some(err_msg),
                truncated: false,
                cancelled: matches!(status, ExecutionOutcomeStatus::CancelledConfirmed),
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

        let _active_guard = ActiveExecutionDropGuard {
            runtime: self,
            execution_id: execution_id.clone(),
        };

        let ctx = ToolContext {
            execution_id: execution_id.clone(),
            session_id: session_id.map(str::to_string),
            agent_id: agent_id.map(str::to_string),
            site_domain: site_domain.map(str::to_string),
            default_workspace: session_default_workspace,
            extra_workspace_roots,
            cancel_rx: cancel_rx.clone(),
        };
        let timeout_dur =
            Duration::from_millis(timeout_ms.unwrap_or(DEFAULT_TOOL_TIMEOUT_MS).max(1));

        let mut cancelled = false;
        let mut timed_out = false;
        let outcome = tokio::select! {
            res = initial_handler.handler.call(normalized_args, ctx) => res,
            () = tokio::time::sleep(timeout_dur) => {
                timed_out = true;
                let _ = cancel_tx.send(true);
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
                Err(if is_remote_mcp {
                    "remote MCP execution cancel_requested; remote outcome unknown (side effects may have occurred)".into()
                } else {
                    "tool execution cancelled".into()
                })
            }
            _ = async {
                match &mut external_cancel {
                    Some(ext) => loop {
                        if *ext.borrow() {
                            break;
                        }
                        if ext.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    },
                    None => std::future::pending::<()>().await,
                }
            } => {
                cancelled = true;
                let _ = cancel_tx.send(true);
                Err(if is_remote_mcp {
                    "remote MCP execution cancel_requested; remote outcome unknown (side effects may have occurred)".into()
                } else {
                    "tool execution cancelled by caller".into()
                })
            }
        };

        drop(_active_guard);

        let duration_ms = started.elapsed().as_millis() as u64;
        let res = match outcome {
            Ok(raw_val) => {
                let spill_raw = value_for_spill(&raw_val);
                let spill_chars = spill_raw.chars().count();
                let (output, truncated) = bound_output_value(raw_val, MAX_TOOL_OUTPUT_BYTES);
                let (output_id, total_chars) = if tool.name != "qioqio.tools.read_output"
                    && (truncated || spill_chars > OUTPUT_SPILL_THRESHOLD_CHARS)
                {
                    let (id, stored_chars) =
                        self.spilled_outputs
                            .store(session_id, &tool.name, spill_raw);
                    (Some(id), Some(stored_chars))
                } else {
                    (None, None)
                };
                ToolExecutionResult {
                    execution_id,
                    tool_id: tool.id.clone(),
                    tool_name: tool.name.clone(),
                    ok: true,
                    status: ExecutionOutcomeStatus::Completed,
                    approval_id,
                    output,
                    output_id,
                    total_chars,
                    error: None,
                    truncated,
                    cancelled: false,
                    timed_out: false,
                    duration_ms,
                }
            }
            Err(err) => {
                let status = if timed_out {
                    ExecutionOutcomeStatus::TimedOut
                } else if cancelled {
                    if is_remote_mcp {
                        ExecutionOutcomeStatus::RemoteOutcomeUnknown
                    } else {
                        ExecutionOutcomeStatus::CancelledConfirmed
                    }
                } else {
                    ExecutionOutcomeStatus::Failed
                };
                ToolExecutionResult {
                    execution_id,
                    tool_id: tool.id.clone(),
                    tool_name: tool.name.clone(),
                    ok: false,
                    status,
                    approval_id,
                    output: Value::Null,
                    output_id: None,
                    total_chars: None,
                    error: Some(err),
                    truncated: false,
                    cancelled,
                    timed_out,
                    duration_ms,
                }
            }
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
            status: res.status,
            approval_id: res.approval_id.clone(),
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
                "status": res.status,
                "approvalId": res.approval_id,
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

fn value_for_spill(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string(val).unwrap_or_default(),
    }
}

#[derive(Debug, Clone)]
struct SpilledOutputEntry {
    output_id: String,
    session_id: Option<String>,
    tool_name: String,
    content: String,
    total_chars: usize,
    created_at_ms: u64,
}

#[derive(Default)]
struct SpilledOutputState {
    seq: u64,
    entries: VecDeque<SpilledOutputEntry>,
}

#[derive(Default)]
struct SpilledOutputStore {
    inner: Mutex<SpilledOutputState>,
}

impl SpilledOutputStore {
    fn purge_expired(entries: &mut VecDeque<SpilledOutputEntry>, now_ms: u64) {
        entries.retain(|e| now_ms.saturating_sub(e.created_at_ms) <= SPILLED_OUTPUT_TTL_MS);
    }

    fn store(&self, session_id: Option<&str>, tool_name: &str, raw: String) -> (String, usize) {
        let now_ms = now_unix_ms();
        let bounded = utf8_truncate(&raw, MAX_SPILLED_OUTPUT_BYTES).to_string();
        let total_chars = bounded.chars().count();

        let mut st = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::purge_expired(&mut st.entries, now_ms);
        st.seq = st.seq.saturating_add(1);
        let output_id = format!("out-{}", st.seq);
        while st.entries.len() >= MAX_SPILLED_OUTPUT_ENTRIES {
            let _ = st.entries.pop_front();
        }
        st.entries.push_back(SpilledOutputEntry {
            output_id: output_id.clone(),
            session_id: session_id.map(str::to_string),
            tool_name: tool_name.to_string(),
            content: bounded,
            total_chars,
            created_at_ms: now_ms,
        });
        (output_id, total_chars)
    }

    fn read(
        &self,
        output_id: &str,
        session_id: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let now_ms = now_unix_ms();
        let mut st = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::purge_expired(&mut st.entries, now_ms);
        let Some(entry) = st.entries.iter().find(|e| e.output_id == output_id) else {
            return Err(format!(
                "outputId '{output_id}' not found or expired; re-run the tool if still needed"
            ));
        };
        if entry.session_id.is_some() && entry.session_id.as_deref() != session_id {
            return Err(format!(
                "outputId '{output_id}' does not belong to the current session"
            ));
        }

        let start = offset.min(entry.total_chars);
        let slice: String = entry.content.chars().skip(start).take(limit).collect();
        let returned_chars = slice.chars().count();
        let next_offset = start.saturating_add(returned_chars);
        let has_more = next_offset < entry.total_chars;

        Ok(json!({
            "outputId": entry.output_id,
            "toolName": entry.tool_name,
            "offset": start,
            "returnedChars": returned_chars,
            "totalChars": entry.total_chars,
            "hasMore": has_more,
            "nextOffset": next_offset,
            "content": slice,
        }))
    }
}

// ---------------------------------------------------------------------------
// 内置 Discovery 与 Native 只读 Tool Handlers
// ---------------------------------------------------------------------------

fn agent_policy_for(agents: &AgentRegistry, agent_id: Option<&str>) -> Option<String> {
    let aid = agent_id?;
    agents
        .get_stored_agent_policy(aid)
        .and_then(|(_, _, _, pol)| pol)
}

struct CapabilitiesListHandler {
    capabilities: Arc<CapabilityStore>,
    agents: Arc<AgentRegistry>,
}

impl ToolHandler for CapabilitiesListHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("all");
            let callable_only = args
                .get("callableOnly")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let snap = self.capabilities.snapshot();
            let agent_pol = agent_policy_for(&self.agents, ctx.agent_id.as_deref());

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
                    .filter_map(|s| {
                        let eval = self.capabilities.evaluate_skill_policy(
                            &s.id,
                            ctx.agent_id.as_deref(),
                            ctx.site_domain.as_deref(),
                            agent_pol.as_deref(),
                        );
                        let callable = eval.decision != CapabilityDecision::Deny && s.callable;
                        if callable_only && !callable {
                            return None;
                        }
                        let stage = if eval.decision == CapabilityDecision::Deny {
                            if matches!(
                                s.stage,
                                CapabilityStage::Allowed | CapabilityStage::Callable
                            ) {
                                CapabilityStage::Parsed
                            } else {
                                s.stage
                            }
                        } else if callable && eval.decision == CapabilityDecision::Allow {
                            CapabilityStage::Callable
                        } else {
                            CapabilityStage::Allowed
                        };
                        Some(json!({
                            "id": s.id,
                            "name": s.name,
                            "description": s.description,
                            "source": s.source,
                            "stage": stage,
                            "callable": callable,
                            "effectivePolicy": eval.decision.as_str(),
                            "requiresApproval": eval.decision == CapabilityDecision::Ask,
                            "hasScripts": s.has_scripts,
                        }))
                    })
                    .collect();
                out.insert("skills".into(), Value::Array(skills));
            }
            if matches!(kind, "all" | "tools") {
                let tools: Vec<Value> = snap
                    .tools
                    .iter()
                    .filter_map(|t| {
                        let eval = self.capabilities.evaluate_tool_policy(
                            &t.id,
                            ctx.agent_id.as_deref(),
                            ctx.site_domain.as_deref(),
                            agent_pol.as_deref(),
                        );
                        let callable = eval.decision != CapabilityDecision::Deny && t.has_handler;
                        if callable_only && !callable {
                            return None;
                        }
                        let stage = if eval.decision == CapabilityDecision::Deny {
                            if matches!(
                                t.stage,
                                CapabilityStage::Allowed | CapabilityStage::Callable
                            ) {
                                CapabilityStage::Registered
                            } else {
                                t.stage
                            }
                        } else if callable && eval.decision == CapabilityDecision::Allow {
                            CapabilityStage::Callable
                        } else {
                            CapabilityStage::Allowed
                        };
                        Some(json!({
                            "id": t.id,
                            "name": t.name,
                            "description": t.description,
                            "origin": t.origin,
                            "source": t.source,
                            "stage": stage,
                            "callable": callable,
                            "effectivePolicy": eval.decision.as_str(),
                            "requiresApproval": eval.decision == CapabilityDecision::Ask,
                        }))
                    })
                    .collect();
                out.insert("tools".into(), Value::Array(tools));
            }
            if matches!(kind, "all" | "mcp") {
                let mcps: Vec<Value> = snap
                    .mcp_servers
                    .iter()
                    .filter_map(|m| {
                        let eval = self.capabilities.evaluate_mcp_policy(
                            &m.id,
                            ctx.agent_id.as_deref(),
                            ctx.site_domain.as_deref(),
                            agent_pol.as_deref(),
                        );
                        let callable = eval.decision != CapabilityDecision::Deny
                            && m.connection_status == "connected";
                        if callable_only && !callable {
                            return None;
                        }
                        let stage = if eval.decision == CapabilityDecision::Deny {
                            if matches!(
                                m.stage,
                                CapabilityStage::Allowed | CapabilityStage::Callable
                            ) {
                                CapabilityStage::Registered
                            } else {
                                m.stage
                            }
                        } else if callable && eval.decision == CapabilityDecision::Allow {
                            CapabilityStage::Callable
                        } else {
                            CapabilityStage::Allowed
                        };
                        Some(json!({
                            "id": m.id,
                            "name": m.name,
                            "source": m.source,
                            "transport": m.transport,
                            "connectionStatus": m.connection_status,
                            "authorized": m.authorized,
                            "stage": stage,
                            "effectivePolicy": eval.decision.as_str(),
                            "requiresApproval": eval.decision == CapabilityDecision::Ask,
                            "toolCount": m.declared_tools.len(),
                        }))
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
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize);
            let items = self.skills.search_skills_scoped(
                query,
                limit,
                true,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
            );
            Ok(json!({ "skills": items }))
        })
    }
}

struct SkillsDescribeHandler {
    skills: Arc<SkillRuntime>,
}

impl ToolHandler for SkillsDescribeHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let skill_id = args
                .get("skillId")
                .and_then(Value::as_str)
                .ok_or_else(|| "skillId is required".to_string())?;
            let desc = self.skills.describe_skill_scoped(
                skill_id,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
            )?;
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
            let loaded = self
                .skills
                .load_skill_checked(
                    skill_id,
                    reference_path,
                    ctx.agent_id.as_deref(),
                    ctx.site_domain.as_deref(),
                    ctx.session_id.as_deref(),
                    ApprovalMode::default(),
                )
                .await?;
            serde_json::to_value(loaded).map_err(|e| format!("serialize loaded skill failed: {e}"))
        })
    }
}

struct ToolsSearchHandler {
    capabilities: Arc<CapabilityStore>,
    agents: Arc<AgentRegistry>,
}

impl ToolHandler for ToolsSearchHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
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
            let agent_pol = agent_policy_for(&self.agents, ctx.agent_id.as_deref());
            let tools: Vec<Value> = snap
                .tools
                .into_iter()
                .filter(|t| t.has_handler)
                .filter(|t| {
                    q.is_empty()
                        || t.name.to_ascii_lowercase().contains(&q)
                        || t.description.to_ascii_lowercase().contains(&q)
                        || t.source.to_ascii_lowercase().contains(&q)
                })
                .filter_map(|t| {
                    let eval = self.capabilities.evaluate_tool_policy(
                        &t.id,
                        ctx.agent_id.as_deref(),
                        ctx.site_domain.as_deref(),
                        agent_pol.as_deref(),
                    );
                    if eval.decision == CapabilityDecision::Deny {
                        return None;
                    }
                    Some(json!({
                        "id": t.id,
                        "name": t.name,
                        "description": t.description,
                        "origin": t.origin,
                        "source": t.source,
                        "stage": CapabilityStage::Allowed,
                        "callable": true,
                        "effectivePolicy": eval.decision.as_str(),
                        "requiresApproval": eval.decision == CapabilityDecision::Ask,
                    }))
                })
                .take(limit)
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
    agents: Arc<AgentRegistry>,
}

impl ToolHandler for ToolsSchemaHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let key = args
                .get("toolIdOrName")
                .and_then(Value::as_str)
                .ok_or_else(|| "toolIdOrName is required".to_string())?;
            let agent_pol = agent_policy_for(&self.agents, ctx.agent_id.as_deref());
            let eval = self.capabilities.evaluate_tool_policy(
                key,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
                agent_pol.as_deref(),
            );
            if eval.decision == CapabilityDecision::Deny {
                return Err(eval.reason);
            }
            let tool = eval
                .record
                .ok_or_else(|| format!("tool '{key}' not found"))?;
            Ok(json!({
                "id": tool.id,
                "name": tool.name,
                "description": tool.description,
                "origin": tool.origin,
                "source": tool.source,
                "version": tool.version,
                "stage": CapabilityStage::Allowed,
                "callable": tool.has_handler,
                "hasHandler": tool.has_handler,
                "effectivePolicy": eval.decision.as_str(),
                "requiresApproval": eval.decision == CapabilityDecision::Ask,
                "blockedReason": tool.blocked_reason,
                "schema": tool.schema,
            }))
        })
    }
}

struct ToolsReadOutputHandler {
    spilled_outputs: Arc<SpilledOutputStore>,
}

impl ToolHandler for ToolsReadOutputHandler {
    fn call(&self, args: Value, ctx: ToolContext) -> ToolFuture<'_> {
        Box::pin(async move {
            let output_id = args
                .get("outputId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "outputId is required".to_string())?;
            let offset = usize::try_from(args.get("offset").and_then(Value::as_u64).unwrap_or(0))
                .unwrap_or(usize::MAX);
            let limit = usize::try_from(
                args.get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20_000),
            )
            .unwrap_or(20_000)
            .clamp(256, 26_000);
            self.spilled_outputs
                .read(output_id, ctx.session_id.as_deref(), offset, limit)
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

    type TestRuntimeHarness = (
        PathBuf,
        Arc<CapabilityStore>,
        Arc<SkillRuntime>,
        Arc<ToolRuntime>,
        Arc<AgentRegistry>,
        Arc<PolicyPlane>,
        Arc<EventBus>,
    );

    fn test_runtime_with_deps(suffix: &str) -> TestRuntimeHarness {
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
            plane: Arc::clone(&plane),
            agents: Arc::clone(&agents),
            requests,
            process,
            bus: Arc::clone(&bus),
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
        (tmp, caps, skill_rt, tool_rt, agents, plane, bus)
    }

    fn allow_all_tools_globally(caps: &CapabilityStore, _now_ms: u64) {
        let mut gov = caps.snapshot().governance;
        gov.policies.global.default_tool_policy = "allow".into();
        gov.policies.global.default_skill_policy = "allow".into();
        gov.policies.global.default_mcp_policy = "allow".into();
        caps.update_governance(gov, None).unwrap();
    }

    #[tokio::test]
    async fn executes_discovery_and_native_tools_and_enforces_schema_and_revocation() {
        let (tmp, caps, _skill_rt, tool_rt) = test_runtime("exec");

        // Default "auto" policy allows read-only tools immediately; explicit Ask fails closed offline.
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

        let status_auto = tool_rt
            .execute_tool("qioqio.runtime.status", json!({}), None, None, None, None)
            .await;
        assert!(status_auto.ok, "{status_auto:?}");

        caps.set_policy_decision("tool", "tool-native-runtime-status", "ask", 1_400)
            .unwrap();
        let offline_ask = tool_rt
            .execute_tool("qioqio.runtime.status", json!({}), None, None, None, None)
            .await;
        assert!(!offline_ask.ok);
        assert_eq!(offline_ask.status, ExecutionOutcomeStatus::Blocked);
        assert!(
            offline_ask
                .error
                .as_deref()
                .unwrap_or("")
                .contains("approval_required")
        );

        // Explicitly allow global tools to verify schema validation, execution, and revocation.
        caps.set_policy_decision("tool", "tool-native-runtime-status", "allow", 1_450)
            .unwrap();
        allow_all_tools_globally(&caps, 1_500);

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
        assert_eq!(
            status.output["callableToolCount"],
            crate::capabilities::default_builtin_handler_ids().len()
        );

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

    struct CountingGateHandler {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        started: Option<Arc<Notify>>,
        release: Option<Arc<Notify>>,
    }

    impl ToolHandler for CountingGateHandler {
        fn call(&self, _args: Value, _ctx: ToolContext) -> ToolFuture<'_> {
            Box::pin(async move {
                let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if let Some(ref st) = self.started {
                    st.notify_one();
                }
                if let Some(ref rel) = self.release {
                    rel.notified().await;
                }
                Ok(json!({ "count": n }))
            })
        }
    }

    fn setup_mock_mcp(caps: &CapabilityStore, tool_rt: &Arc<ToolRuntime>, schema: Value) -> String {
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
                    input_schema: Some(schema),
                }],
                declared_resources: vec![],
                declared_prompts: vec![],
                last_error: None,
            },
            2_000,
        );
        let _ = tool_rt.registered_ids();
        "tool-mcp-mcp-test-heavy".to_string()
    }

    #[tokio::test]
    async fn enforces_output_truncation_timeout_and_cancellation() {
        let (tmp, caps, _skill_rt, tool_rt) = test_runtime("limits");
        allow_all_tools_globally(&caps, 1_500);
        let tid = setup_mock_mcp(&caps, &tool_rt, json!({ "type": "object" }));

        let notify = Arc::new(Notify::new());
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&notify),
                delay_ms: 0,
                huge_len: 120 * 1024,
            }),
        );
        let truncated = tool_rt
            .execute_tool(&tid, json!({}), Some("sess-limits"), None, None, None)
            .await;
        assert!(truncated.ok, "{truncated:?}");
        assert!(truncated.truncated);
        assert!(truncated.output["originalBytes"].as_u64().unwrap() > MAX_TOOL_OUTPUT_BYTES as u64);
        let oid = truncated
            .output_id
            .clone()
            .expect("truncated huge output must spill to output_id");
        assert!(truncated.total_chars.unwrap_or(0) > 120 * 1024);

        // Paging via qioqio.tools.read_output works without triggering approval & stays session-scoped
        let page1 = tool_rt
            .execute_tool(
                "qioqio.tools.read_output",
                json!({ "outputId": oid, "offset": 0, "limit": 20_000 }),
                Some("sess-limits"),
                None,
                Some("chat.deepseek.com"),
                None,
            )
            .await;
        assert!(page1.ok, "{page1:?}");
        assert_eq!(page1.output["returnedChars"], 20_000);
        assert_eq!(page1.output["hasMore"], true);
        assert_eq!(page1.output["nextOffset"], 20_000);

        let wrong_sess = tool_rt
            .execute_tool(
                "qioqio.tools.read_output",
                json!({ "outputId": truncated.output_id.as_deref().unwrap(), "offset": 0, "limit": 1000 }),
                Some("other-sess"),
                None,
                None,
                None,
            )
            .await;
        assert!(!wrong_sess.ok);
        assert!(
            wrong_sess
                .error
                .as_deref()
                .unwrap_or("")
                .contains("does not belong")
        );

        // Timeout
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&notify),
                delay_ms: 500,
                huge_len: 10,
            }),
        );
        let timed = tool_rt
            .execute_tool(&tid, json!({}), None, None, None, Some(25))
            .await;
        assert!(!timed.ok);
        assert!(timed.timed_out);
        assert_eq!(timed.status, ExecutionOutcomeStatus::TimedOut);

        // Remote MCP Cancellation -> RemoteOutcomeUnknown
        let cancel_notify = Arc::new(Notify::new());
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(SlowHugeHandler {
                started_notify: Arc::clone(&cancel_notify),
                delay_ms: 5_000,
                huge_len: 10,
            }),
        );
        let rt_clone = Arc::clone(&tool_rt);
        let notify_wait = Arc::clone(&cancel_notify);
        let tid_spawn = tid.clone();
        let fut = tokio::spawn(async move {
            rt_clone
                .execute_tool(&tid_spawn, json!({}), None, None, None, Some(5_000))
                .await
        });
        notify_wait.notified().await;
        let cancelled_count = tool_rt.cancel_for_capability("mcp-test");
        assert_eq!(cancelled_count, 1);
        let cancelled = fut.await.unwrap();
        assert!(!cancelled.ok);
        assert!(cancelled.cancelled);
        assert_eq!(
            cancelled.status,
            ExecutionOutcomeStatus::RemoteOutcomeUnknown
        );

        // Local native cancellation -> CancelledConfirmed
        let local_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let local_started = Arc::new(Notify::new());
        let local_release = Arc::new(Notify::new());
        // Native operational handler qioqio.runtime.status swap in test for local cancel check:
        tool_rt.register_dynamic_handler(
            "qioqio.runtime.status".into(),
            Arc::new(CountingGateHandler {
                calls: Arc::clone(&local_calls),
                started: Some(Arc::clone(&local_started)),
                release: Some(Arc::clone(&local_release)),
            }),
        );
        let rt_local = Arc::clone(&tool_rt);
        let st_wait = Arc::clone(&local_started);
        let h_local = tokio::spawn(async move {
            rt_local
                .execute_tool("qioqio.runtime.status", json!({}), None, None, None, None)
                .await
        });
        st_wait.notified().await;
        assert_eq!(
            tool_rt.cancel_for_capability("tool-native-runtime-status"),
            1
        );
        let local_res = h_local.await.unwrap();
        assert!(!local_res.ok);
        assert!(local_res.cancelled);
        assert_eq!(local_res.status, ExecutionOutcomeStatus::CancelledConfirmed);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn deterministic_admission_races_revocation_and_ask_approvals() {
        let (tmp, caps, _skill_rt, tool_rt, agents, plane, bus) = test_runtime_with_deps("races");
        let tid = setup_mock_mcp(&caps, &tool_rt, json!({ "type": "object" }));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(CountingGateHandler {
                calls: Arc::clone(&calls),
                started: None,
                release: None,
            }),
        );

        // 1) Strict Ask Ask->ApproveOnce->OfflineBlocked & Ask->ApprovePersist->OfflineAllowed
        {
            let _sub = bus.subscribe();
            let rt1 = Arc::clone(&tool_rt);
            let t1 = tid.clone();
            let h1 = tokio::spawn(async move {
                rt1.execute_tool(&t1, json!({}), Some("s1"), None, None, None)
                    .await
            });
            let aid = loop {
                if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                    break p.approval_id.clone();
                }
                tokio::task::yield_now().await;
            };
            tool_rt
                .approvals()
                .decide(&aid, ApprovalDecisionKind::AllowOnce, None)
                .unwrap();
            let r1 = h1.await.unwrap();
            assert!(r1.ok, "{r1:?}");
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
        // Offline again -> AllowOnce did NOT persist!
        let r_off = tool_rt
            .execute_tool(&tid, json!({}), Some("s1"), None, None, None)
            .await;
        assert!(!r_off.ok);
        assert_eq!(r_off.status, ExecutionOutcomeStatus::Blocked);
        assert!(
            r_off
                .error
                .as_deref()
                .unwrap_or("")
                .contains("approval_required")
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // AllowPersist -> persists policy = allow
        {
            let _sub = bus.subscribe();
            let rt2 = Arc::clone(&tool_rt);
            let t2 = tid.clone();
            let h2 = tokio::spawn(async move {
                rt2.execute_tool(&t2, json!({}), Some("s2"), None, None, None)
                    .await
            });
            let aid = loop {
                if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                    break p.approval_id.clone();
                }
                tokio::task::yield_now().await;
            };
            tool_rt
                .approvals()
                .decide(&aid, ApprovalDecisionKind::AllowPersist, None)
                .unwrap();
            assert!(h2.await.unwrap().ok);
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        }
        // Now offline succeeds without prompt!
        assert!(
            tool_rt
                .execute_tool(&tid, json!({}), Some("s2"), None, None, None)
                .await
                .ok
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        // 2) Revoke during AfterInitialPolicy probe -> Blocked, handler NEVER invoked
        let entered1 = Arc::new(Notify::new());
        let proceed1 = Arc::new(Notify::new());
        tool_rt.set_admission_probe(Some(Arc::new(AdmissionProbe {
            stage: AdmissionProbeStage::AfterInitialPolicy,
            entered: Arc::clone(&entered1),
            proceed: Arc::clone(&proceed1),
        })));
        let rt3 = Arc::clone(&tool_rt);
        let t3 = tid.clone();
        let h3 = tokio::spawn(async move {
            rt3.execute_tool(&t3, json!({}), None, None, None, None)
                .await
        });
        entered1.notified().await;
        caps.set_policy_decision("tool", &tid, "deny", 3_000)
            .unwrap();
        proceed1.notify_one();
        let r3 = h3.await.unwrap();
        assert!(!r3.ok);
        assert_eq!(r3.status, ExecutionOutcomeStatus::Blocked);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Re-allow for next test
        caps.set_policy_decision("tool", &tid, "allow", 3_100)
            .unwrap();

        // 3) Disable -> cancel_for_capability -> Immediate re-enable race during AfterInitialPolicy!
        let entered2 = Arc::new(Notify::new());
        let proceed2 = Arc::new(Notify::new());
        tool_rt.set_admission_probe(Some(Arc::new(AdmissionProbe {
            stage: AdmissionProbeStage::AfterInitialPolicy,
            entered: Arc::clone(&entered2),
            proceed: Arc::clone(&proceed2),
        })));
        let rt4 = Arc::clone(&tool_rt);
        let t4 = tid.clone();
        let h4 = tokio::spawn(async move {
            rt4.execute_tool(&t4, json!({}), None, None, None, None)
                .await
        });
        entered2.notified().await;
        caps.set_item_enabled("tool", &tid, false, 3_200).unwrap();
        tool_rt.cancel_for_capability(&tid);
        caps.set_item_enabled("tool", &tid, true, 3_201).unwrap();
        proceed2.notify_one();
        let r4 = h4.await.unwrap();
        assert!(!r4.ok);
        assert!(r4.cancelled);
        assert_eq!(r4.status, ExecutionOutcomeStatus::CancelledConfirmed);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        // 4) Handler replaced during AfterHandlerLookup -> generation mismatch blocks!
        let entered3 = Arc::new(Notify::new());
        let proceed3 = Arc::new(Notify::new());
        tool_rt.set_admission_probe(Some(Arc::new(AdmissionProbe {
            stage: AdmissionProbeStage::AfterHandlerLookup,
            entered: Arc::clone(&entered3),
            proceed: Arc::clone(&proceed3),
        })));
        let rt5 = Arc::clone(&tool_rt);
        let t5 = tid.clone();
        let h5 = tokio::spawn(async move {
            rt5.execute_tool(&t5, json!({}), None, None, None, None)
                .await
        });
        entered3.notified().await;
        let new_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(CountingGateHandler {
                calls: Arc::clone(&new_calls),
                started: None,
                release: None,
            }),
        );
        proceed3.notify_one();
        let r5 = h5.await.unwrap();
        assert!(!r5.ok);
        assert_eq!(r5.status, ExecutionOutcomeStatus::Blocked);
        assert!(
            r5.error
                .as_deref()
                .unwrap_or("")
                .contains("replaced or unregistered")
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(new_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // 5) Schema/version changed during AfterHandlerLookup -> version mismatch blocks!
        let entered4 = Arc::new(Notify::new());
        let proceed4 = Arc::new(Notify::new());
        tool_rt.set_admission_probe(Some(Arc::new(AdmissionProbe {
            stage: AdmissionProbeStage::AfterHandlerLookup,
            entered: Arc::clone(&entered4),
            proceed: Arc::clone(&proceed4),
        })));
        let rt6 = Arc::clone(&tool_rt);
        let t6 = tid.clone();
        let h6 = tokio::spawn(async move {
            rt6.execute_tool(&t6, json!({}), None, None, None, None)
                .await
        });
        entered4.notified().await;
        caps.set_live_mcp_state(
            "mcp-test",
            crate::capabilities::LiveMcpRuntimeState {
                connection_status: "connected".into(),
                declared_tools: vec![crate::capabilities::McpDeclaredItem {
                    name: "heavy".into(),
                    description: "heavy test v2".into(),
                    uri: None,
                    input_schema: Some(json!({
                        "type": "object",
                        "properties": { "flag": { "type": "boolean" } }
                    })),
                }],
                declared_resources: vec![],
                declared_prompts: vec![],
                last_error: None,
            },
            3_300,
        );
        proceed4.notify_one();
        let r6 = h6.await.unwrap();
        assert!(!r6.ok);
        assert_eq!(r6.status, ExecutionOutcomeStatus::Blocked);
        assert!(
            r6.error
                .as_deref()
                .unwrap_or("")
                .contains("version changed")
        );
        assert_eq!(new_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // 6) Ask post-approval invalidation (approve -> disable before admission lock)
        caps.set_policy_decision("tool", &tid, "ask", 3_400)
            .unwrap();
        let entered5 = Arc::new(Notify::new());
        let proceed5 = Arc::new(Notify::new());
        tool_rt.set_admission_probe(Some(Arc::new(AdmissionProbe {
            stage: AdmissionProbeStage::AfterHandlerLookup,
            entered: Arc::clone(&entered5),
            proceed: Arc::clone(&proceed5),
        })));
        let rt7 = Arc::clone(&tool_rt);
        let t7 = tid.clone();
        let h7 = tokio::spawn(async move {
            rt7.execute_tool_with_options(
                &t7,
                json!({}),
                Some("s7"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        let aid7 = loop {
            if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                break p.approval_id.clone();
            }
            tokio::task::yield_now().await;
        };
        tool_rt
            .approvals()
            .decide(&aid7, ApprovalDecisionKind::AllowOnce, None)
            .unwrap();
        entered5.notified().await;
        caps.set_policy_decision("tool", &tid, "deny", 3_500)
            .unwrap();
        proceed5.notify_one();
        let r7 = h7.await.unwrap();
        assert!(!r7.ok);
        assert_eq!(r7.status, ExecutionOutcomeStatus::Blocked);
        assert_eq!(new_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let rec7 = tool_rt
            .approvals()
            .snapshot()
            .recent
            .into_iter()
            .find(|r| r.approval_id == aid7)
            .unwrap();
        assert_eq!(rec7.status, ApprovalStatus::Invalidated);

        tool_rt.set_admission_probe(None);

        // 7) External cancel & Timeout while awaiting Ask approval
        caps.set_policy_decision("tool", &tid, "ask", 3_600)
            .unwrap();
        let (ext_tx, ext_rx) = watch::channel(false);
        let rt8 = Arc::clone(&tool_rt);
        let t8 = tid.clone();
        let h8 = tokio::spawn(async move {
            rt8.execute_tool_with_options(
                &t8,
                json!({}),
                Some("s8"),
                None,
                None,
                None,
                Some(ext_rx),
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        while tool_rt.approvals().snapshot().pending.is_empty() {
            tokio::task::yield_now().await;
        }
        let _ = ext_tx.send(true);
        let r8 = h8.await.unwrap();
        assert!(!r8.ok);
        assert!(r8.cancelled);
        assert_eq!(r8.status, ExecutionOutcomeStatus::CancelledConfirmed);

        let r9 = tool_rt
            .execute_tool_with_options(
                &tid,
                json!({}),
                Some("s9"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_millis(25),
                },
            )
            .await;
        assert!(!r9.ok);
        assert!(r9.timed_out);
        assert_eq!(r9.status, ExecutionOutcomeStatus::TimedOut);

        // 8) ActiveExecutionDropGuard cleans up active entry if future is aborted mid-flight
        caps.set_policy_decision("tool", &tid, "allow", 3_700)
            .unwrap();
        let gate_started = Arc::new(Notify::new());
        let gate_release = Arc::new(Notify::new());
        tool_rt.register_dynamic_handler(
            tid.clone(),
            Arc::new(CountingGateHandler {
                calls: Arc::clone(&new_calls),
                started: Some(Arc::clone(&gate_started)),
                release: Some(Arc::clone(&gate_release)),
            }),
        );
        let rt10 = Arc::clone(&tool_rt);
        let t10 = tid.clone();
        let h10 = tokio::spawn(async move {
            rt10.execute_tool(&t10, json!({}), Some("s10"), None, None, None)
                .await
        });
        gate_started.notified().await;
        assert_eq!(tool_rt.active_executions().len(), 1);
        h10.abort();
        let _ = h10.await;
        assert!(tool_rt.active_executions().is_empty());

        // 9) AgentRegistry.capability_policy + AgentClientCapabilityPolicy + wildcard `*.openai.com` scoping
        let fake_proc = qioqio_platform::process::FakeProcessInfo::new();
        let rules = plane.rules();
        let created_agent = agents
            .create_manual_agent_ext(
                crate::agents::ManualAgentInput {
                    name: "Denied Web Agent".into(),
                    kind: qioqio_contract::AgentKind::Web,
                    path: "https://chat.openai.com".into(),
                    bundle_id: None,
                    endpoint: None,
                    site_url: Some("https://chat.openai.com".into()),
                    site_domains: vec!["chat.openai.com".into()],
                    favicon_url: None,
                    site_adapter_id: None,
                    protocol_capability: None,
                    mitm_authorized: true,
                    capability_policy: Some("deny".into()),
                    template_id: None,
                },
                &rules,
                &fake_proc,
                4_000.0,
            )
            .unwrap();

        let agent_disabled_exec = tool_rt
            .execute_tool(
                "qioqio.tools.search",
                json!({ "query": "heavy" }),
                None,
                Some(&created_agent.id),
                Some("chat.openai.com"),
                None,
            )
            .await;
        assert!(!agent_disabled_exec.ok);
        assert_eq!(agent_disabled_exec.status, ExecutionOutcomeStatus::Blocked);
        assert_eq!(
            agent_disabled_exec.error.as_deref(),
            Some("agent_capability_policy_disabled")
        );

        let allowed_agent = agents
            .create_manual_agent_ext(
                crate::agents::ManualAgentInput {
                    name: "Scoped CLI Agent".into(),
                    kind: qioqio_contract::AgentKind::Cli,
                    path: "claude".into(),
                    bundle_id: None,
                    endpoint: None,
                    site_url: None,
                    site_domains: vec![],
                    favicon_url: None,
                    site_adapter_id: None,
                    protocol_capability: None,
                    mitm_authorized: false,
                    capability_policy: Some("allow".into()),
                    template_id: None,
                },
                &rules,
                &fake_proc,
                4_050.0,
            )
            .unwrap();
        let mut gov_agent = caps.snapshot().governance;
        gov_agent.policies.agent_clients = vec![crate::capabilities::AgentClientCapabilityPolicy {
            agent_id: allowed_agent.id.clone(),
            agent_name: allowed_agent.name.clone(),
            skill_policy: "allow".into(),
            tool_policy: "allow".into(),
            mcp_policy: "deny".into(),
            allowed_sources: vec![],
            enabled: true,
        }];
        caps.update_governance(gov_agent, None).unwrap();
        let scoped_exec = tool_rt
            .execute_tool(
                "qioqio.tools.search",
                json!({ "query": "heavy" }),
                None,
                Some(&allowed_agent.id),
                None,
                None,
            )
            .await;
        assert!(scoped_exec.ok, "{scoped_exec:?}");
        assert!(scoped_exec.output["tools"].as_array().unwrap().is_empty());

        let mut gov_site = caps.snapshot().governance;
        gov_site.policies.websites = vec![crate::capabilities::WebsiteCapabilityPolicy {
            id: "site-openai".into(),
            domain: "*.openai.com".into(),
            skill_policy: "deny".into(),
            tool_policy: "deny".into(),
            mcp_policy: "deny".into(),
            enabled: true,
            note: None,
        }];
        caps.update_governance(gov_site, None).unwrap();
        let site_denied = tool_rt
            .execute_tool(&tid, json!({}), None, None, Some("sub.openai.com"), None)
            .await;
        assert!(!site_denied.ok);
        assert_eq!(site_denied.status, ExecutionOutcomeStatus::Blocked);
        assert!(
            site_denied
                .error
                .as_deref()
                .unwrap_or("")
                .contains("website policy")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn jit_workspace_grant_session_grant_and_session_cancel_work() {
        let (tmp, caps, _skill_rt, tool_rt, _agents, _plane, bus) = test_runtime_with_deps("jit");
        let proj = tmp.join("my-project");
        let sub = proj.join("src");
        fs::create_dir_all(proj.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("hello.txt");
        fs::write(&file, "world\n").unwrap();
        let env_file = proj.join(".env");
        fs::write(&env_file, "TOKEN=123\n").unwrap();

        // 0) Sensitive path is rejected immediately without any approval prompt
        let sens = tool_rt
            .execute_tool_with_options(
                "qioqio.fs.read_file",
                json!({ "path": env_file.to_string_lossy() }),
                Some("s-jit"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(2),
                },
            )
            .await;
        assert!(!sens.ok);
        assert!(tool_rt.approvals().snapshot().pending.is_empty());

        // 1) AllowOnce on missing workspace_root executes without persisting globally
        let rt1 = Arc::clone(&tool_rt);
        let file_str = file.to_string_lossy().to_string();
        let h1 = tokio::spawn(async move {
            rt1.execute_tool_with_options(
                "qioqio.fs.read_file",
                json!({ "path": file_str }),
                Some("s-once"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        let aid1 = loop {
            if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                assert_eq!(p.capability_kind, "workspace_root");
                break p.approval_id.clone();
            }
            tokio::task::yield_now().await;
        };
        tool_rt
            .approvals()
            .decide(&aid1, ApprovalDecisionKind::AllowOnce, None)
            .unwrap();
        let r1 = h1.await.unwrap();
        assert!(r1.ok, "{r1:?}");
        assert!(caps.workspace_roots().is_empty());

        // 2) AllowPersist on workspace_root adds git root to persistent whitelist
        let rt2 = Arc::clone(&tool_rt);
        let file_str2 = file.to_string_lossy().to_string();
        let h2 = tokio::spawn(async move {
            rt2.execute_tool_with_options(
                "qioqio.fs.read_file",
                json!({ "path": file_str2 }),
                Some("s-persist"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        let aid2 = loop {
            if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                break p.approval_id.clone();
            }
            tokio::task::yield_now().await;
        };
        tool_rt
            .approvals()
            .decide(&aid2, ApprovalDecisionKind::AllowPersist, None)
            .unwrap();
        let r2 = h2.await.unwrap();
        assert!(r2.ok, "{r2:?}");
        assert!(!caps.workspace_roots().is_empty());

        // Subsequent call in workspace needs no prompt
        let r2_again = tool_rt
            .execute_tool(
                "qioqio.fs.read_file",
                json!({ "path": file.to_string_lossy() }),
                Some("s-other"),
                None,
                None,
                None,
            )
            .await;
        assert!(r2_again.ok, "{r2_again:?}");

        // 3) AllowSession caches tool approval only for matching session_id
        let _sub_ev = bus.subscribe();
        caps.set_policy_decision("tool", "tool-native-runtime-status", "ask", 5_000)
            .unwrap();
        let rt3 = Arc::clone(&tool_rt);
        let h3 = tokio::spawn(async move {
            rt3.execute_tool_with_options(
                "qioqio.runtime.status",
                json!({}),
                Some("s-sess"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        let aid3 = loop {
            if let Some(p) = tool_rt.approvals().snapshot().pending.first() {
                break p.approval_id.clone();
            }
            tokio::task::yield_now().await;
        };
        tool_rt
            .approvals()
            .decide(&aid3, ApprovalDecisionKind::AllowSession, None)
            .unwrap();
        assert!(h3.await.unwrap().ok);
        // Same session executes immediately without prompt
        let r3_same = tool_rt
            .execute_tool(
                "qioqio.runtime.status",
                json!({}),
                Some("s-sess"),
                None,
                None,
                None,
            )
            .await;
        assert!(r3_same.ok, "{r3_same:?}");
        // Different session still requires approval
        let r3_diff = tool_rt
            .execute_tool_with_options(
                "qioqio.runtime.status",
                json!({}),
                Some("s-diff"),
                None,
                None,
                None,
                None,
                ApprovalMode::FailClosed,
            )
            .await;
        assert!(!r3_diff.ok);

        // 4) cancel_for_session cancels pending approval for that session
        let rt4 = Arc::clone(&tool_rt);
        let h4 = tokio::spawn(async move {
            rt4.execute_tool_with_options(
                "qioqio.runtime.status",
                json!({}),
                Some("s-cancel-me"),
                None,
                None,
                None,
                None,
                ApprovalMode::WaitForDecision {
                    timeout: Duration::from_secs(5),
                },
            )
            .await
        });
        loop {
            if tool_rt
                .approvals()
                .snapshot()
                .pending
                .iter()
                .any(|p| p.session_id.as_deref() == Some("s-cancel-me"))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        let cancelled = tool_rt.cancel_for_session("s-cancel-me", "stopped_by_user");
        assert!(cancelled >= 1);
        let r4 = h4.await.unwrap();
        assert!(r4.cancelled);

        // 5) Session default workspace picks that folder cleanly when path is omitted (even with multiple roots)
        let ws_a = tmp.join("ws-a");
        let ws_b = tmp.join("ws-b");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();
        fs::write(ws_b.join("only-in-b.txt"), "hi").unwrap();
        caps.add_workspace_root(&ws_a.to_string_lossy(), 6_000).unwrap();
        caps.add_workspace_root(&ws_b.to_string_lossy(), 6_001).unwrap();
        tool_rt.set_session_workspace("s-ws-b", Some(&ws_b.to_string_lossy()));
        let list_b = tool_rt
            .execute_tool("qioqio.fs.list_dir", json!({}), Some("s-ws-b"), None, None, None)
            .await;
        assert!(list_b.ok, "{list_b:?}");
        assert!(
            list_b.output["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == "only-in-b.txt"),
            "{}",
            list_b.output
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
