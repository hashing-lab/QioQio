use std::collections::BTreeMap;
use std::io::BufRead;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    BudgetLimits, BudgetUsage, CoreError, CoreResult, EventEnvelope, EventId, EventLog,
    EventPayload, FollowUpTask, HookStage, ReasoningEffort, SessionId, SessionState, SessionStatus,
    SteeringMessage, TokenUsage, ToolCallSpec, ToolContext, ToolDispatcher, ToolOutput, ToolResult,
    ToolRunner,
};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
};
use qioqio_profiles::{ProfileConfig, ReasoningSandwichConfig};
use tokio::sync::mpsc;

use crate::progress::ProgressReporter;
use super::redactor::SecretRedactor;

/// Interactive stdin HITL approver for `ask_user` and `request_approval` (fail-closed on EOF).
pub struct StdinHitlApprover;

#[async_trait]
impl HitlApprover for StdinHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        let prompt_line = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim().to_owned()),
            }
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("stdin approval task failed: {e}")))?;

        match prompt_line {
            Some(ans) if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes" | "approve") => {
                Ok(ApprovalResponse {
                    approved: true,
                    note: Some(ans),
                })
            }
            Some(ans) => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!("denied by operator response '{ans}' for '{}'", req.tool_name)),
            }),
            None => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: EOF waiting for approval of '{}'",
                    req.tool_name
                )),
            }),
        }
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        let line_opt = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_owned()),
            }
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("stdin ask_user task failed: {e}")))?;

        match line_opt {
            Some(ans) if !ans.trim().is_empty() => Ok(AskUserResponse {
                answered: true,
                answer: ans,
            }),
            _ => {
                if let Some(default_opt) = req.default_option {
                    Ok(AskUserResponse {
                        answered: true,
                        answer: default_opt,
                    })
                } else {
                    Ok(AskUserResponse {
                        answered: false,
                        answer: "fail-closed: no user response provided on stdin".to_owned(),
                    })
                }
            }
        }
    }
}

/// Non-interactive fail-closed HITL approver for headless `--json` / `--stream-json` runs
/// when stdin is an interactive TTY (never blocks waiting for human input on `/dev/tty` or `/dev/pts/*`).
pub struct NonInteractiveDenyHitlApprover;

#[async_trait]
impl HitlApprover for NonInteractiveDenyHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        Ok(ApprovalResponse {
            approved: false,
            note: Some(format!(
                "non-interactive --json mode cannot prompt for HITL approval of '{}'",
                req.tool_name
            )),
        })
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        if let Some(default_opt) = req.default_option {
            Ok(AskUserResponse {
                answered: true,
                answer: default_opt,
            })
        } else {
            Ok(AskUserResponse {
                answered: false,
                answer: "non-interactive --json mode cannot prompt for user input".to_owned(),
            })
        }
    }
}

/// Stdin HITL approver with bounded wait (`read_timeout` and/or `wall_deadline`) so scripted
/// piped approvals (`y\n`) and immediate EOF work as expected while an open idle stdin pipe or
/// expired `--max-wall-secs` budget fails closed promptly instead of deadlocking forever.
pub struct BoundedStdinHitlApprover {
    read_timeout: Option<Duration>,
    wall_deadline: Option<Instant>,
    headless_mode: bool,
}

impl BoundedStdinHitlApprover {
    pub fn headless(read_timeout: Duration, wall_deadline: Option<Instant>) -> Self {
        Self {
            read_timeout: Some(read_timeout),
            wall_deadline,
            headless_mode: true,
        }
    }

    pub fn with_deadline(wall_deadline: Option<Instant>) -> Self {
        Self {
            read_timeout: None,
            wall_deadline,
            headless_mode: false,
        }
    }

    fn effective_timeout(&self) -> Option<Duration> {
        let wall_rem = self
            .wall_deadline
            .map(|d| d.saturating_duration_since(Instant::now()));
        match (self.read_timeout, wall_rem) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn timeout_note(&self, tool_name: &str) -> String {
        if self.headless_mode {
            format!(
                "non-interactive --json mode cannot prompt for HITL approval of '{tool_name}' (no scripted approval arrived on stdin)"
            )
        } else {
            format!(
                "fail-closed: wall-clock deadline expired waiting for HITL approval of '{tool_name}'"
            )
        }
    }
}

#[async_trait]
impl HitlApprover for BoundedStdinHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        let timeout = self.effective_timeout();
        if timeout == Some(Duration::ZERO) {
            return Ok(ApprovalResponse {
                approved: false,
                note: Some(self.timeout_note(&req.tool_name)),
            });
        }

        let read_fut = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim().to_owned()),
            }
        });

        let prompt_line = match timeout {
            Some(dur) => match tokio::time::timeout(dur, read_fut).await {
                Ok(joined) => joined.map_err(|e| {
                    CoreError::InvalidState(format!("stdin approval task failed: {e}"))
                })?,
                Err(_) => {
                    return Ok(ApprovalResponse {
                        approved: false,
                        note: Some(self.timeout_note(&req.tool_name)),
                    });
                }
            },
            None => read_fut
                .await
                .map_err(|e| CoreError::InvalidState(format!("stdin approval task failed: {e}")))?,
        };

        match prompt_line {
            Some(ans) if matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes" | "approve") => {
                Ok(ApprovalResponse {
                    approved: true,
                    note: Some(ans),
                })
            }
            Some(ans) => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "denied by operator response '{ans}' for '{}'",
                    req.tool_name
                )),
            }),
            None => Ok(ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: EOF waiting for approval of '{}'",
                    req.tool_name
                )),
            }),
        }
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        let timeout = self.effective_timeout();
        if timeout == Some(Duration::ZERO) {
            return if let Some(default_opt) = req.default_option {
                Ok(AskUserResponse {
                    answered: true,
                    answer: default_opt,
                })
            } else {
                Ok(AskUserResponse {
                    answered: false,
                    answer: self.timeout_note("ask_user"),
                })
            };
        }

        let read_fut = tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            let mut locked = stdin.lock();
            match locked.read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_owned()),
            }
        });

        let line_opt = match timeout {
            Some(dur) => match tokio::time::timeout(dur, read_fut).await {
                Ok(joined) => joined.map_err(|e| {
                    CoreError::InvalidState(format!("stdin ask_user task failed: {e}"))
                })?,
                Err(_) => None,
            },
            None => read_fut
                .await
                .map_err(|e| CoreError::InvalidState(format!("stdin ask_user task failed: {e}")))?,
        };

        match line_opt {
            Some(ans) if !ans.trim().is_empty() => Ok(AskUserResponse {
                answered: true,
                answer: ans,
            }),
            _ => {
                if let Some(default_opt) = req.default_option {
                    Ok(AskUserResponse {
                        answered: true,
                        answer: default_opt,
                    })
                } else {
                    Ok(AskUserResponse {
                        answered: false,
                        answer: "fail-closed: no user response provided on stdin".to_owned(),
                    })
                }
            }
        }
    }
}

/// Non-interactive auto-approver used when `--work-mode auto` is explicitly selected
/// (hard denylist and OS sandbox guards in `m10_safety_guard` / `m06_sandbox` still apply).
pub struct AutoApproveHitlApprover;

#[async_trait]
impl HitlApprover for AutoApproveHitlApprover {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        Ok(ApprovalResponse {
            approved: true,
            note: Some(format!("auto-approved (--work-mode auto) for '{}'", req.tool_name)),
        })
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        if let Some(default_opt) = req.default_option {
            Ok(AskUserResponse {
                answered: true,
                answer: default_opt,
            })
        } else {
            Ok(AskUserResponse {
                answered: false,
                answer: "non-interactive --work-mode auto: no user input available".to_owned(),
            })
        }
    }
}

#[derive(Clone)]
struct EffortRoutingConfig {
    sandwich: ReasoningSandwichConfig,
    role_efforts: BTreeMap<String, ReasoningEffort>,
    default_effort: Option<ReasoningEffort>,
}

/// Wraps `DefaultSessionState` (or any `SessionState`) to populate `EventPayload::ModelRequest::reasoning_effort`
/// according to Reasoning Sandwich / profile role / model configuration and redact secrets in persisted events
/// when `m10_safety_guard.redact_secrets_in_output` is active.
pub struct EventEnrichingSession {
    inner: Arc<dyn SessionState>,
    effort_cfg: RwLock<EffortRoutingConfig>,
    current_role: RwLock<String>,
    turn_started_at: RwLock<Option<Instant>>,
    redactor: SecretRedactor,
    progress: Option<Arc<ProgressReporter>>,
    event_observer: Option<mpsc::UnboundedSender<EventEnvelope>>,
}

impl EventEnrichingSession {
    pub fn new(
        inner: Arc<dyn SessionState>,
        profile: &ProfileConfig,
        initial_role: &str,
        secret_literals: Vec<String>,
    ) -> Self {
        let mut role_efforts = BTreeMap::new();
        for (role, binding) in &profile.roles {
            if let Some(effort) = binding.reasoning_effort {
                role_efforts.insert(role.to_ascii_lowercase(), effort);
            }
        }
        let redactor = SecretRedactor::from_profile(profile, secret_literals);
        Self {
            inner,
            effort_cfg: RwLock::new(EffortRoutingConfig {
                sandwich: profile.model.reasoning_sandwich,
                role_efforts,
                default_effort: profile.model.reasoning_effort,
            }),
            current_role: RwLock::new(initial_role.to_owned()),
            turn_started_at: RwLock::new(None),
            redactor,
            progress: None,
            event_observer: None,
        }
    }

    pub fn sync_from_profile(&self, profile: &ProfileConfig) {
        let mut role_efforts = BTreeMap::new();
        for (role, binding) in &profile.roles {
            if let Some(effort) = binding.reasoning_effort {
                role_efforts.insert(role.to_ascii_lowercase(), effort);
            }
        }
        if let Ok(mut guard) = self.effort_cfg.write() {
            guard.sandwich = profile.model.reasoning_sandwich;
            guard.role_efforts = role_efforts;
            guard.default_effort = profile.model.reasoning_effort;
        }
    }

    pub fn with_progress(mut self, reporter: Arc<ProgressReporter>) -> Self {
        self.progress = Some(reporter);
        self
    }

    pub fn with_event_observer(mut self, tx: mpsc::UnboundedSender<EventEnvelope>) -> Self {
        self.event_observer = Some(tx);
        self
    }

    pub fn set_current_role(&self, role: &str) {
        if let Ok(mut guard) = self.current_role.write() {
            *guard = role.to_owned();
        }
    }

    /// Sets (or clears) the per-turn wall-clock anchor used by `budget_usage().elapsed_secs`.
    /// Interactive sessions reset this at the start of each turn so idle time between turns
    /// does not exhaust `safety.budget.max_wall_secs`.
    pub fn set_turn_clock(&self, started_at: Option<Instant>) {
        if let Ok(mut guard) = self.turn_started_at.write() {
            *guard = started_at;
        }
    }

    pub fn redactor(&self) -> &SecretRedactor {
        &self.redactor
    }

    pub fn add_secret_literals(&self, vals: impl IntoIterator<Item = String>) {
        self.redactor.add_literals(vals);
    }

    pub fn register_explicit_secrets(&self, vals: impl IntoIterator<Item = String>) {
        self.redactor.register_explicit_secrets(vals);
    }

    async fn resolve_effort(&self, visible_tools: &[String], message_count: usize) -> ReasoningEffort {
        let role = self
            .current_role
            .read()
            .map(|g| g.to_ascii_lowercase())
            .unwrap_or_else(|_| "worker".to_owned());

        let cfg = self
            .effort_cfg
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| EffortRoutingConfig {
                sandwich: ReasoningSandwichConfig::default(),
                role_efforts: BTreeMap::new(),
                default_effort: Some(ReasoningEffort::Medium),
            });

        if let Some(&role_eff) = cfg.role_efforts.get(&role) {
            return role_eff;
        }

        if cfg.sandwich.enabled {
            if matches!(role.as_str(), "planner" | "architect" | "plan" | "strategist") {
                return cfg.sandwich.planning;
            }
            if matches!(role.as_str(), "reviewer" | "critic" | "verifier" | "auditor" | "verify") {
                return cfg.sandwich.verification;
            }
            if matches!(role.as_str(), "worker" | "coder" | "executor" | "execute") {
                return cfg.sandwich.execution;
            }
            let steps = self.inner.budget_usage().await.steps;
            if steps == 0 && message_count <= 2 {
                return cfg.sandwich.planning;
            }
            let _ = visible_tools;
            return cfg.sandwich.execution;
        }

        cfg.role_efforts
            .get(&role)
            .copied()
            .or(cfg.default_effort)
            .unwrap_or(ReasoningEffort::Medium)
    }
}

#[async_trait]
impl SessionState for EventEnrichingSession {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: qioqio_core::ModelStreamUpdate) {
        self.inner.observe_model_stream(request_id, update);
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn append_event(&self, mut event: EventEnvelope) -> CoreResult<EventId> {
        if let EventPayload::ModelRequest {
            visible_tools,
            message_count,
            reasoning_effort,
            ..
        } = &mut event.payload
            && reasoning_effort.is_none()
        {
            let resolved = self.resolve_effort(visible_tools, *message_count).await;
            *reasoning_effort = Some(resolved);
        }
        if self.redactor.is_enabled() {
            match &mut event.payload {
                EventPayload::ModelResponse {
                    content,
                    reasoning_content,
                    tool_calls,
                    ..
                } => {
                    *content = self.redactor.redact_str(content);
                    if let Some(rc) = reasoning_content.as_mut() {
                        *rc = self.redactor.redact_str(rc);
                    }
                    for tc in tool_calls {
                        let args = std::mem::take(&mut tc.arguments);
                        tc.arguments = self.redactor.redact_value(args);
                    }
                }
                EventPayload::ToolCall { arguments, .. } => {
                    let args = std::mem::take(arguments);
                    *arguments = self.redactor.redact_value(args);
                }
                EventPayload::ToolResult { output, .. } => {
                    output.content = self.redactor.redact_str(&output.content);
                    for val in output.metadata.values_mut() {
                        let taken = std::mem::take(val);
                        *val = self.redactor.redact_value(taken);
                    }
                }
                EventPayload::ExternalAgentOutput { content, .. } => {
                    *content = self.redactor.redact_str(content);
                }
                EventPayload::HookDecision { reason, .. } => {
                    if let Some(r) = reason.as_mut() {
                        *r = self.redactor.redact_str(r);
                    }
                }
                EventPayload::VerificationResult {
                    summary,
                    diagnostics,
                    ..
                } => {
                    *summary = self.redactor.redact_str(summary);
                    for d in diagnostics {
                        *d = self.redactor.redact_str(d);
                    }
                }
                EventPayload::CompactionCheckpoint {
                    summary,
                    kept_messages,
                    ..
                } => {
                    *summary = self.redactor.redact_str(summary);
                    for msg in kept_messages {
                        msg.content = self.redactor.redact_str(&msg.content);
                        if let Some(rc) = msg.reasoning_content.as_mut() {
                            *rc = self.redactor.redact_str(rc);
                        }
                        for tc in &mut msg.tool_calls {
                            let args = std::mem::take(&mut tc.arguments);
                            tc.arguments = self.redactor.redact_value(args);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(reporter) = &self.progress {
            reporter.on_event(&event);
        }
        let fallback = self.event_observer.as_ref().map(|_| event.clone());
        let event_id = self.inner.append_event(event).await?;
        if let Some(tx) = &self.event_observer {
            let observed = match self.inner.event_log().get(&event_id).await {
                Ok(Some(persisted)) => persisted,
                _ => fallback.expect("fallback cloned when observer is present"),
            };
            let _ = tx.send(observed);
        }
        Ok(event_id)
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        self.inner.rollback_to(event_id).await
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.push_steering(msg).await
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        self.inner.drain_steering().await
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.budget_limits().await
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.set_budget_limits(limits).await
    }

    async fn budget_usage(&self) -> BudgetUsage {
        let mut usage = self.inner.budget_usage().await;
        if let Ok(guard) = self.turn_started_at.read()
            && let Some(started_at) = *guard
        {
            usage.elapsed_secs = started_at.elapsed().as_secs();
        }
        usage
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        self.inner.record_usage(usage).await
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        self.inner.increment_step().await
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.pinned_constraints().await
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        self.inner.pin_constraint(rule).await
    }
}

/// Wraps `ToolDispatcher` so that if `M10`/`M06` aborts a tool call with `CoreError::SafetyViolation`
/// or `CoreError::HookBlocked`, a `HookDecision` event is persisted to the session `EventLog` before
/// the fatal error stops `HarnessEngine`.
pub struct SafetyObservingDispatcher {
    inner: Arc<dyn ToolDispatcher>,
    session: Arc<dyn SessionState>,
}

impl SafetyObservingDispatcher {
    pub fn new(inner: Arc<dyn ToolDispatcher>, session: Arc<dyn SessionState>) -> Self {
        Self { inner, session }
    }
}

struct SafetyObservingRunner<'a> {
    inner: &'a dyn ToolRunner,
    session: &'a dyn SessionState,
}

#[async_trait]
impl ToolRunner for SafetyObservingRunner<'_> {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        self.inner.is_concurrency_safe(tool_name)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let result = if call.name == "spawn_subagent" {
            let call_id = call.call_id.to_string();
            let result = super::hosted_tools::DELEGATION_CALL_ID
                .scope(call_id.clone(), self.inner.run_tool(call, ctx)).await;
            if !ctx.is_cancelled() {
                let failed = !result.as_ref().is_ok_and(|output| {
                    !output.is_error && output.metadata.get("aborted").and_then(serde_json::Value::as_bool) != Some(true)
                });
                self.session.append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    qioqio_core::ExecutorKind::Native,
                    EventPayload::ExternalAgentOutput {
                        executor_id: call_id,
                        stream: "subagent_settled".to_owned(),
                        content: if failed { "failed" } else { "completed" }.to_owned(),
                        is_final: false,
                    },
                )).await?;
            }
            result
        } else {
            self.inner.run_tool(call, ctx).await
        };
        match result {
            Ok(out) => Ok(out),
            Err(err @ CoreError::SafetyViolation(_)) => {
                let reason_str = err.to_string();
                let _ = self
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        qioqio_core::ExecutorKind::Native,
                        EventPayload::HookDecision {
                            stage: HookStage::WrapToolCall,
                            plugin_id: "m10_safety_guard".to_owned(),
                            decision: "block".to_owned(),
                            reason: Some(reason_str.clone()),
                        },
                    ))
                    .await;
                if reason_str.contains("escapes allowed scope") {
                    Ok(ToolOutput::err(reason_str))
                } else {
                    Err(err)
                }
            }
            Err(err @ CoreError::HookBlocked { .. }) => {
                if let CoreError::HookBlocked {
                    stage,
                    ref plugin_id,
                    ref reason,
                } = err
                {
                    let _ = self
                        .session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            qioqio_core::ExecutorKind::Native,
                            EventPayload::HookDecision {
                                stage,
                                plugin_id: plugin_id.clone(),
                                decision: "block".to_owned(),
                                reason: Some(reason.clone()),
                            },
                        ))
                        .await;
                    if *plugin_id == "m06_sandbox_isolation"
                        && reason.contains("sandbox guard denied")
                    {
                        return Ok(ToolOutput::err(reason.clone()));
                    }
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl ToolDispatcher for SafetyObservingDispatcher {
    async fn dispatch_batch(
        &self,
        calls: Vec<ToolCallSpec>,
        ctx: &ToolContext,
        runner: &dyn ToolRunner,
    ) -> CoreResult<Vec<ToolResult>> {
        let observing = SafetyObservingRunner {
            inner: runner,
            session: self.session.as_ref(),
        };
        self.inner.dispatch_batch(calls, ctx, &observing).await
    }
}
