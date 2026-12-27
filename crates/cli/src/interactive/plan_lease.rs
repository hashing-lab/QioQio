use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, BlackboardEntry, BlackboardEntryKind,
    BlackboardLayer, BlackboardOp, BlackboardStore, ChatMessage, CoreError, CoreResult, Durability,
    EventEnvelope, EventPayload, ExecutorKind, HarnessPlugin, HookDecision, HookStage, LlmRequest,
    LlmResponse, ModelCallNext, ModelHookContext, PluginContext, PluginMetadata, Role, SessionId,
    SessionState, StopContext, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use serde_json::{Value, json};
use tokio::sync::RwLock;

pub const CORE_PLAN_BLACKBOARD_KEY: &str = "core:plan";

pub const PLAN_MODE_EXCLUDED_TOOLS: &[&str] = &[
    "write",
    "edit",
    "apply_patch",
    "bash_pty",
    "mux_session",
    "code_mode",
    "bb_delete",
];

pub fn is_plan_excluded_tool(name: &str) -> bool {
    PLAN_MODE_EXCLUDED_TOOLS.contains(&name)
}

/// Hook-only plugin enforcing read-only Plan Mode without mutating `ToolRegistry` or
/// `static_system_prefix`, keeping `PrefixStabilityGuard` invariant across mode switches.
pub struct PlanModePlugin {
    meta: PluginMetadata,
    active: AtomicBool,
    /// When `true`, enforces read-only tool masking & blocking without prompting the agent to
    /// produce a `/approve` plan or auto-persisting every reply into `core:plan`.
    read_only_only: AtomicBool,
    turn_plan_written: StdMutex<HashSet<(SessionId, String)>>,
}

impl Default for PlanModePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PlanModePlugin {
    pub fn new() -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_plan_mode".to_owned(),
                name: "plan_mode".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces read-only Plan Mode tool masking, fail-closed write blocking, and core:plan blackboard persistence.".to_owned(),
            },
            active: AtomicBool::new(false),
            read_only_only: AtomicBool::new(false),
            turn_plan_written: StdMutex::new(HashSet::new()),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Release);
    }

    pub fn is_read_only_only(&self) -> bool {
        self.read_only_only.load(Ordering::Acquire)
    }

    pub fn set_read_only_only(&self, read_only_only: bool) {
        self.read_only_only.store(read_only_only, Ordering::Release);
    }

    fn mark_turn_plan_written(&self, session_id: &SessionId, agent_id: &AgentId) {
        if let Ok(mut guard) = self.turn_plan_written.lock() {
            guard.insert((session_id.clone(), agent_id.as_str().to_owned()));
        }
    }

    fn clear_turn_plan_written(&self, session_id: &SessionId, agent_id: &AgentId) {
        if let Ok(mut guard) = self.turn_plan_written.lock() {
            guard.remove(&(session_id.clone(), agent_id.as_str().to_owned()));
        }
    }

    fn was_turn_plan_written(&self, session_id: &SessionId, agent_id: &AgentId) -> bool {
        self.turn_plan_written
            .lock()
            .map(|guard| guard.contains(&(session_id.clone(), agent_id.as_str().to_owned())))
            .unwrap_or(false)
    }
}

#[async_trait]
impl HarnessPlugin for PlanModePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.clear_turn_plan_written(&ctx.session_id, &ctx.agent_id);
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if !self.is_active() {
            return Ok(HookDecision::Continue);
        }

        match model_ctx.visible_tool_mask.as_mut() {
            Some(mask) => {
                mask.retain(|name| !is_plan_excluded_tool(name));
            }
            None => {
                // Preserve deferred-tool hiding semantics from LlmRequest::effective_tools().
                let allowed: BTreeSet<String> = model_ctx
                    .tools
                    .iter()
                    .filter(|t| !t.deferred && !is_plan_excluded_tool(&t.name))
                    .map(|t| t.name.clone())
                    .collect();
                *model_ctx.visible_tool_mask = Some(allowed);
            }
        }

        let has_ask_user = model_ctx.tools.iter().any(|t| t.name == "ask_user")
            && model_ctx
                .visible_tool_mask
                .as_ref()
                .is_none_or(|mask| mask.contains("ask_user"));
        let insert_idx = model_ctx
            .messages
            .iter()
            .position(|m| m.role != Role::System)
            .unwrap_or(model_ctx.messages.len());
        let prompt = if self.is_read_only_only() {
            "[Read-Only Mode] Mutating and execution tools (write, edit, apply_patch, bash_pty, mux_session, code_mode, bb_delete) are masked and blocked. Perform read-only inspection and analysis only."
        } else if has_ask_user {
            "[Plan Mode (Read-Only)] Mutating and execution tools (write, edit, apply_patch, bash_pty, mux_session, code_mode, bb_delete) are masked and blocked. Inspect the workspace read-only first; when key goals, scope boundaries, design trade-offs, or verification/monitoring preferences are ambiguous, use `ask_user` with ONE focused question per call (concrete options, a recommended default first, and `multi_select: true` when multiple choices can apply together) to align before finalizing. Once aligned (or if unambiguous), respond with a concrete step-by-step plan (persisted to core:plan pending /approve)."
        } else {
            "[Plan Mode (Read-Only)] Mutating and execution tools (write, edit, apply_patch, bash_pty, mux_session, code_mode, bb_delete) are masked and blocked. Perform read-only inspection only and respond with a concrete step-by-step plan (persisted to core:plan pending /approve)."
        };
        model_ctx.messages.insert(insert_idx, ChatMessage::system(prompt));

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let blocks_schedule_write = call.name == "schedule"
            && !matches!(
                call.arguments
                    .get("action")
                    .and_then(Value::as_str)
                    .map(str::trim),
                Some("list" | "history")
            );
        if self.is_active() && (is_plan_excluded_tool(&call.name) || blocks_schedule_write) {
            let reason = format!(
                "tool '{}' is blocked in Plan Mode (read-only) until /approve",
                call.name
            );
            let _ = ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::HookDecision {
                        stage: HookStage::WrapToolCall,
                        plugin_id: self.meta.id.clone(),
                        decision: "block".to_owned(),
                        reason: Some(reason),
                    },
                ))
                .await;
            return Ok(ToolOutput::err(if self.is_read_only_only() {
                format!(
                    "Tool '{}' is blocked because this member is running in read-only mode.",
                    call.name
                )
            } else {
                format!(
                    "Tool '{}' is blocked in Plan Mode (read-only). Output your plan and wait for /approve before executing writes.",
                    call.name
                )
            }));
        }

        if self.is_active()
            && call.name == "bb_write"
            && call.arguments.get("key").and_then(Value::as_str) == Some(CORE_PLAN_BLACKBOARD_KEY)
        {
            self.mark_turn_plan_written(&ctx.session_id, &ctx.agent_id);
        }

        next.call(call).await
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        if !self.is_active() || self.is_read_only_only() {
            return Ok(HookDecision::Continue);
        }

        if !self.was_turn_plan_written(&ctx.session_id, &ctx.agent_id)
            && let Some(plan_text) = stop_ctx
                .last_response
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let entry = BlackboardEntry::new(
                CORE_PLAN_BLACKBOARD_KEY,
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!({
                    "status": "pending_approval",
                    "approved": false,
                    "plan": plan_text,
                }),
                ctx.agent_id.clone(),
            );
            ctx.blackboard.write(entry).await?;
            let _ = ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ctx.executor_kind.clone(),
                    EventPayload::BlackboardMutation {
                        op: BlackboardOp::Write,
                        key: CORE_PLAN_BLACKBOARD_KEY.to_owned(),
                        layer: BlackboardLayer::Core,
                        author: ctx.agent_id.clone(),
                    },
                ))
                .await;
        }

        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.clear_turn_plan_written(&ctx.session_id, &ctx.agent_id);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanApproveOutcome {
    Approved { version: u64 },
    AlreadyApproved { version: u64 },
    NoPlanFound,
}

/// Approves `core:plan` idempotently on the session blackboard (`Core`/`Fact`) and appends a
/// `BlackboardMutation` event when transitioning to approved.
pub async fn approve_core_plan(
    blackboard: &dyn BlackboardStore,
    session: &dyn SessionState,
) -> Result<PlanApproveOutcome> {
    let Some(existing) = blackboard.read(CORE_PLAN_BLACKBOARD_KEY).await? else {
        return Ok(PlanApproveOutcome::NoPlanFound);
    };

    if existing.value.get("approved").and_then(Value::as_bool) == Some(true) {
        return Ok(PlanApproveOutcome::AlreadyApproved {
            version: existing.version,
        });
    }

    let updated_value = match existing.value {
        Value::Object(mut obj) => {
            obj.insert("status".to_owned(), json!("approved"));
            obj.insert("approved".to_owned(), json!(true));
            obj.insert("approved_by".to_owned(), json!("user"));
            Value::Object(obj)
        }
        other => json!({
            "status": "approved",
            "approved": true,
            "approved_by": "user",
            "plan": other,
        }),
    };

    let author = AgentId::from_string("user");
    let entry = BlackboardEntry::new(
        CORE_PLAN_BLACKBOARD_KEY,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        updated_value,
        author.clone(),
    );
    let version = blackboard.write(entry).await?;
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::BlackboardMutation {
                op: BlackboardOp::Write,
                key: CORE_PLAN_BLACKBOARD_KEY.to_owned(),
                layer: BlackboardLayer::Core,
                author,
            },
        ))
        .await;

    Ok(PlanApproveOutcome::Approved { version })
}

pub async fn inspect_core_plan_status(blackboard: &dyn BlackboardStore) -> &'static str {
    match blackboard.read(CORE_PLAN_BLACKBOARD_KEY).await {
        Ok(Some(entry)) => {
            if entry.value.get("approved").and_then(Value::as_bool) == Some(true) {
                "approved"
            } else {
                "pending_approval"
            }
        }
        Ok(None) | Err(_) => "none",
    }
}

#[derive(Clone)]
pub struct TaskLease {
    pub lease_id: String,
    pub label: String,
    pub turn_index: usize,
    pub plugin: Arc<dyn HarnessPlugin>,
}

/// Hook-only tail manager mounted LAST in `PluginManager` to host single-turn `TaskLease`
/// plugins without altering `ToolRegistry` or `PrefixStabilityGuard`.
pub struct TaskScopedLeaseManager {
    meta: PluginMetadata,
    leases: RwLock<Vec<TaskLease>>,
    seq: AtomicU64,
}

impl Default for TaskScopedLeaseManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskScopedLeaseManager {
    pub fn new() -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_task_scoped_lease_manager".to_owned(),
                name: "task_scoped_lease_manager".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Delegates hook-only single-turn TaskLease tail plugins and revokes them on turn completion or cancellation.".to_owned(),
            },
            leases: RwLock::new(Vec::new()),
            seq: AtomicU64::new(0),
        }
    }

    pub async fn attach_lease(
        &self,
        label: impl Into<String>,
        turn_index: usize,
        plugin: Arc<dyn HarnessPlugin>,
    ) -> CoreResult<String> {
        if !plugin.tools().is_empty() {
            return Err(CoreError::InvalidState(format!(
                "task-scoped lease plugin '{}' must not register tools (tools() must be empty)",
                plugin.metadata().id
            )));
        }
        let next_seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let lease_id = format!("lease-{turn_index}-{next_seq}");
        let mut guard = self.leases.write().await;
        guard.push(TaskLease {
            lease_id: lease_id.clone(),
            label: label.into(),
            turn_index,
            plugin,
        });
        Ok(lease_id)
    }

    pub async fn revoke_lease(&self, lease_id: &str) -> bool {
        let mut guard = self.leases.write().await;
        let before = guard.len();
        guard.retain(|l| l.lease_id != lease_id);
        guard.len() < before
    }

    pub async fn revoke_for_turn(&self, turn_index: usize) -> Vec<String> {
        let mut guard = self.leases.write().await;
        let mut removed = Vec::new();
        guard.retain(|l| {
            if l.turn_index == turn_index {
                removed.push(l.lease_id.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    pub async fn revoke_all(&self) -> Vec<String> {
        let mut guard = self.leases.write().await;
        guard.drain(..).map(|l| l.lease_id).collect()
    }

    pub async fn active_lease_ids(&self) -> Vec<String> {
        let guard = self.leases.read().await;
        guard.iter().map(|l| l.lease_id.clone()).collect()
    }

    async fn snapshot_plugins(&self) -> Vec<Arc<dyn HarnessPlugin>> {
        let guard = self.leases.read().await;
        guard.iter().map(|l| Arc::clone(&l.plugin)).collect()
    }
}

#[async_trait]
impl HarnessPlugin for TaskScopedLeaseManager {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        for plugin in self.snapshot_plugins().await {
            let decision = plugin.before_agent(ctx, start).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok(decision);
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        for plugin in self.snapshot_plugins().await {
            let decision = plugin.before_model(ctx, model_ctx).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok(decision);
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        let plugins = self.snapshot_plugins().await;
        let mut chain = next;
        for plugin in plugins.into_iter().rev() {
            let prev = chain;
            let ctx_owned = ctx.clone();
            chain = ModelCallNext::new(move |r: LlmRequest| {
                let p = Arc::clone(&plugin);
                let prev_next = prev.clone();
                let c = ctx_owned.clone();
                Box::pin(async move { p.wrap_model_call(&c, r, prev_next).await })
            });
        }
        chain.call(req).await
    }

    async fn after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        for plugin in self.snapshot_plugins().await {
            let decision = plugin.after_model(ctx, resp).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok(decision);
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let plugins = self.snapshot_plugins().await;
        let mut chain = next;
        for plugin in plugins.into_iter().rev() {
            let prev = chain;
            let ctx_owned = ctx.clone();
            let tool_ctx_owned = tool_ctx.clone();
            chain = ToolCallNext::new(move |c: ToolCallSpec| {
                let p = Arc::clone(&plugin);
                let prev_next = prev.clone();
                let cx = ctx_owned.clone();
                let tcx = tool_ctx_owned.clone();
                Box::pin(async move { p.wrap_tool_call(&cx, &tcx, c, prev_next).await })
            });
        }
        chain.call(call).await
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        for plugin in self.snapshot_plugins().await {
            let decision = plugin.on_stop(ctx, stop_ctx).await?;
            if !matches!(decision, HookDecision::Continue) {
                return Ok(decision);
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        for plugin in self.snapshot_plugins().await {
            plugin.after_agent(ctx, outcome).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        BudgetLimits, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog, ToolSpec,
    };
    use std::collections::BTreeMap;

    fn make_ctx() -> PluginContext {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("plan-test"),
            executor_kind: ExecutorKind::Native,
            workspace_root: std::path::PathBuf::from("."),
            work_dir: std::path::PathBuf::from("."),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn plan_mode_guides_ask_user_alignment_only_when_ask_user_is_visible() {
        let plugin = PlanModePlugin::new();
        plugin.set_active(true);
        let ctx = make_ctx();

        let tools_with_ask = vec![
            ToolSpec::new("read", "read", BTreeMap::new()),
            ToolSpec::new("write", "write", BTreeMap::new()),
            ToolSpec::new("ask_user", "ask_user", BTreeMap::new()),
        ];
        let mut msgs_with = vec![ChatMessage::user("build a monitor")];
        let mut mask_with = None;
        let mut mctx_with = ModelHookContext {
            step: 1,
            static_system_prefix: "SYS",
            messages: &mut msgs_with,
            tools: &tools_with_ask,
            visible_tool_mask: &mut mask_with,
            pinned_constraints: &[],
            role: "planner",
        };
        plugin.before_model(&ctx, &mut mctx_with).await.unwrap();
        assert!(msgs_with[0].content.contains("ask_user"));
        assert!(!mask_with.as_ref().unwrap().contains("write"));
        assert!(mask_with.as_ref().unwrap().contains("ask_user"));

        let tools_without_ask = vec![
            ToolSpec::new("read", "read", BTreeMap::new()),
            ToolSpec::new("write", "write", BTreeMap::new()),
        ];
        let mut msgs_without = vec![ChatMessage::user("build a monitor")];
        let mut mask_without = None;
        let mut mctx_without = ModelHookContext {
            step: 1,
            static_system_prefix: "SYS",
            messages: &mut msgs_without,
            tools: &tools_without_ask,
            visible_tool_mask: &mut mask_without,
            pinned_constraints: &[],
            role: "planner",
        };
        plugin.before_model(&ctx, &mut mctx_without).await.unwrap();
        assert!(!msgs_without[0].content.contains("ask_user"));
        assert!(msgs_without[0].content.contains("[Plan Mode (Read-Only)]"));
    }
}
