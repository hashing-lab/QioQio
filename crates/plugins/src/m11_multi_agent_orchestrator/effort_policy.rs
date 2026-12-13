//! Per-role reasoning effort policy, stagnation escalation with hysteresis, and malformed
//! tool-name self-healing (PR-2).
//!
//! Guarantees:
//! - **D9 Default Compatibility**: [`EffortPolicyConfig::default()`] keeps escalation,
//!   malformed-tool retries, explicit role overrides, and `thinking_budget_tokens` disabled
//!   unless explicitly configured.
//! - **Zero KV-Cache Prefix Drift (`PrefixStabilityGuard` epoch 0)**: Never mutates
//!   `static_system_prefix` or `tools`. Malformed-tool recovery appends a concise ephemeral
//!   tail onto the retry request only.
//! - **100% Domain-Agnostic**: Zero domain keywords or hardcoded external tool names; valid
//!   tool names are drawn strictly from the live request's `effective_tools()`.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

use qioqio_core::{
    CoreResult, LlmRequest, LlmResponse, ModelCallNext, ReasoningEffort,
};
use qioqio_llm::{
    ReasoningCallHook, ReasoningGuardTier, RoleBudgetTokens, scope_reasoning_call_hook,
    scope_reasoning_guard_tier, scope_suppress_reasoning_salvage, scope_thinking_budget_tokens,
};
use serde::{Deserialize, Serialize};

use crate::m02_progressive_skills::append_ephemeral_tail;

use super::frontier_pump_gear::{FrontierInferenceProfiles, InferenceRole};

/// Default consecutive distinct Focus steps without ledger delta before escalating (`0` = disabled, D9).
pub const DEFAULT_FOCUS_ESCALATE_AFTER_DISTINCT_STEPS: usize = 0;

/// Default minimum hold duration (turns) after Focus stagnation escalation (hysteresis for KV cache).
pub const DEFAULT_ESCALATION_MIN_HOLD_TURNS: u32 = 3;

/// Default per-call malformed tool-name retry cap (`0` = disabled, D9).
pub const DEFAULT_MALFORMED_TOOL_RETRY_CAP: u32 = 0;

/// Default sticky elevated-effort duration (turns) after a malformed tool-name recovery.
pub const DEFAULT_MALFORMED_TOOL_STICKY_TURNS: u32 = 2;

/// Ephemeral tail prefix emitted on malformed tool-name self-healing retries.
pub const TOOL_NAME_RECOVERY_TAG: &str = "[TOOL NAME RECOVERY]";

tokio::task_local! {
    static SUPPRESS_DOUBLE_SALVAGE: bool;
}

/// Returns `true` when the active task is executing a post-salvage malformed-tool retry and
/// MUST NOT stack a second salvage recovery action (§2.4 interaction matrix).
pub fn is_double_salvage_suppressed() -> bool {
    SUPPRESS_DOUBLE_SALVAGE.try_with(|v| *v).unwrap_or(false)
}

/// Maps a worker [`InferenceRole`] onto its explicit [`ReasoningGuardTier`] (D1 tier decoupling).
pub fn role_to_guard_tier(role: InferenceRole) -> ReasoningGuardTier {
    match role {
        InferenceRole::Probe => ReasoningGuardTier::Probe,
        InferenceRole::Focus => ReasoningGuardTier::Focus,
        InferenceRole::WrapUp => ReasoningGuardTier::WrapUp,
    }
}

/// Monotonically raises `eff` by one effort tier, skipping the salvage-reserved `Minimal` tier
/// when stepping up from `Zero` and saturating at `Max`.
///
/// Mapping: `Zero -> Low`, `Minimal -> Low`, `Low -> Medium`, `Medium -> High`, `High -> Max`,
/// `Max -> Max`.
pub fn step_up_effort(eff: ReasoningEffort) -> ReasoningEffort {
    match eff {
        ReasoningEffort::Zero | ReasoningEffort::Minimal => ReasoningEffort::Low,
        ReasoningEffort::Low => ReasoningEffort::Medium,
        ReasoningEffort::Medium => ReasoningEffort::High,
        ReasoningEffort::High | ReasoningEffort::Max => ReasoningEffort::Max,
    }
}

/// Optional explicit per-role `ReasoningEffort` overrides (`probe`, `focus`, `wrapup`, `synthesizer`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleEffortPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapup: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesizer: Option<ReasoningEffort>,
}

impl RoleEffortPolicy {
    pub fn for_role(self, role: InferenceRole) -> Option<ReasoningEffort> {
        match role {
            InferenceRole::Probe => self.probe,
            InferenceRole::Focus => self.focus,
            InferenceRole::WrapUp => self.wrapup,
        }
    }

    pub fn for_tier(self, tier: ReasoningGuardTier) -> Option<ReasoningEffort> {
        match tier {
            ReasoningGuardTier::Probe => self.probe,
            ReasoningGuardTier::Focus => self.focus,
            ReasoningGuardTier::WrapUp => self.wrapup,
            ReasoningGuardTier::Synthesizer => self.synthesizer,
        }
    }

    pub fn is_empty(self) -> bool {
        self.probe.is_none()
            && self.focus.is_none()
            && self.wrapup.is_none()
            && self.synthesizer.is_none()
    }
}

fn default_focus_escalate_to() -> ReasoningEffort {
    ReasoningEffort::High
}

fn default_escalation_min_hold_turns() -> u32 {
    DEFAULT_ESCALATION_MIN_HOLD_TURNS
}

fn default_malformed_tool_sticky_turns() -> u32 {
    DEFAULT_MALFORMED_TOOL_STICKY_TURNS
}

/// Declarative per-worker reasoning effort, stagnation escalation, and malformed-tool recovery
/// policy. Defaults keep every new mechanism disabled (D9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EffortPolicyConfig {
    /// Optional explicit per-role efforts (`probe`, `focus`, `wrapup`, `synthesizer`).
    pub role_efforts: RoleEffortPolicy,
    /// Consecutive distinct Focus steps without ledger delta before temporary escalation (`0` = disabled).
    pub focus_escalate_after_distinct_steps: usize,
    /// Target `ReasoningEffort` during Focus stagnation escalation (default: `High`).
    #[serde(default = "default_focus_escalate_to")]
    pub focus_escalate_to: ReasoningEffort,
    /// Minimum turns to hold an escalated effort tier even if a ledger delta arrives (hysteresis).
    #[serde(default = "default_escalation_min_hold_turns")]
    pub escalation_min_hold_turns: u32,
    /// Maximum single-call retries with elevated effort upon unregistered tool names (`0` = disabled).
    pub malformed_tool_retry: u32,
    /// Number of subsequent non-WrapUp turns to retain a +1 sticky effort boost after recovery.
    #[serde(default = "default_malformed_tool_sticky_turns")]
    pub malformed_tool_sticky_turns: u32,
    /// Optional per-role native `thinking.budget_tokens` hints (auto-degraded if gateway rejects).
    pub thinking_budget_tokens: RoleBudgetTokens,
}

impl Default for EffortPolicyConfig {
    fn default() -> Self {
        Self {
            role_efforts: RoleEffortPolicy::default(),
            focus_escalate_after_distinct_steps: DEFAULT_FOCUS_ESCALATE_AFTER_DISTINCT_STEPS,
            focus_escalate_to: ReasoningEffort::High,
            escalation_min_hold_turns: DEFAULT_ESCALATION_MIN_HOLD_TURNS,
            malformed_tool_retry: DEFAULT_MALFORMED_TOOL_RETRY_CAP,
            malformed_tool_sticky_turns: DEFAULT_MALFORMED_TOOL_STICKY_TURNS,
            thinking_budget_tokens: RoleBudgetTokens::default(),
        }
    }
}

impl EffortPolicyConfig {
    pub fn is_escalation_enabled(&self) -> bool {
        self.focus_escalate_after_distinct_steps > 0
    }

    pub fn is_malformed_retry_enabled(&self) -> bool {
        self.malformed_tool_retry > 0
    }

    pub fn synthesizer_effort(&self, fallback: ReasoningEffort) -> ReasoningEffort {
        self.role_efforts.synthesizer.unwrap_or(fallback)
    }

    pub fn synthesizer_budget_tokens(&self) -> Option<u32> {
        self.thinking_budget_tokens.synthesizer.filter(|&b| b > 0)
    }
}

/// Per-turn effort, guard-tier, and budget decision produced by [`WorkerEffortController`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerEffortDecision {
    pub guard_tier: ReasoningGuardTier,
    pub effort: ReasoningEffort,
    pub budget_tokens: Option<u32>,
    /// `true` whenever Focus stagnation escalation or malformed-tool sticky boost is active.
    /// Coordinators keep L1 soft pacing active alongside escalation (§2.4).
    pub escalated_active: bool,
}

/// Resolves the explicit tier, effort, and optional thinking budget for a Synthesizer call.
/// Synthesizer calls never participate in worker stagnation escalation or sticky boosts (§2.4).
pub fn resolve_synthesizer_decision(
    config: &EffortPolicyConfig,
    fallback_effort: ReasoningEffort,
) -> WorkerEffortDecision {
    WorkerEffortDecision {
        guard_tier: ReasoningGuardTier::Synthesizer,
        effort: config.synthesizer_effort(fallback_effort),
        budget_tokens: config.synthesizer_budget_tokens(),
        escalated_active: false,
    }
}

/// Recovery plan authorized for a malformed tool-name self-healing retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MalformedRetryPlan {
    pub retry_effort: ReasoningEffort,
    /// `true` when the primary call already underwent a `ReasoningPhaseGuard` salvage;
    /// callers MUST NOT stack another salvage onto this retry (§2.4).
    pub suppress_salvage: bool,
}

/// Read-only diagnostics snapshot of a [`WorkerEffortController`]'s mutable state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerEffortSnapshot {
    pub already_escalated_this_worker: bool,
    pub escalation_hold_left: u32,
    pub malformed_sticky_left: u32,
    pub ledger_deltas_recorded: u64,
    pub malformed_retries_this_call: u32,
    pub total_malformed_retries: u64,
    pub suppress_double_salvage_this_call: bool,
}

#[derive(Clone, Debug)]
struct WorkerEffortState {
    already_escalated_this_worker: bool,
    escalation_hold_left: u32,
    malformed_sticky_left: u32,
    ledger_deltas_recorded: u64,
    last_role: InferenceRole,
    last_effort: ReasoningEffort,
    malformed_retries_this_call: u32,
    total_malformed_retries: u64,
    suppress_double_salvage_this_call: bool,
}

/// Returns unregistered tool call names from `resp` in first-seen deduplicated order.
///
/// When `visible_tools` is empty (tool-less turn), returns an empty list so tool-less
/// structured turns never trigger spurious tool-name recovery retries.
pub fn find_unregistered_tool_names(resp: &LlmResponse, visible_tools: &[String]) -> Vec<String> {
    if resp.tool_calls.is_empty() || visible_tools.is_empty() {
        return Vec::new();
    }
    let allowed: BTreeSet<&str> = visible_tools.iter().map(String::as_str).collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut invalid = Vec::new();
    for call in &resp.tool_calls {
        let name = call.name.as_str();
        if !allowed.contains(name) && seen.insert(name) {
            invalid.push(call.name.clone());
        }
    }
    invalid
}

/// Formats a concise, domain-agnostic ephemeral recovery tail listing exact `visible_tools`.
pub fn format_malformed_tool_retry_tail(
    invalid_names: &[String],
    visible_tools: &[String],
) -> String {
    let invalid = if invalid_names.is_empty() {
        "<unknown>".to_owned()
    } else {
        invalid_names
            .iter()
            .map(|name| {
                if name.trim().is_empty() {
                    "<empty>"
                } else {
                    name.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let valid = visible_tools.join(", ");
    format!(
        "{TOOL_NAME_RECOVERY_TAG} Unregistered tool name(s): {invalid}. \
         Re-emit your next call using ONLY exact registered tool names from visible_tools: [{valid}]."
    )
}

/// Thread-safe per-worker controller managing role effort resolution, one-shot Focus stagnation
/// escalation with hysteresis, and malformed tool-name self-healing with sticky elevation.
#[derive(Debug)]
pub struct WorkerEffortController {
    config: EffortPolicyConfig,
    base_profiles: FrontierInferenceProfiles,
    annealing_override: Option<ReasoningEffort>,
    state: Mutex<WorkerEffortState>,
}

impl WorkerEffortController {
    pub fn new(
        config: EffortPolicyConfig,
        base_profiles: FrontierInferenceProfiles,
        annealing_override: Option<ReasoningEffort>,
    ) -> Self {
        let initial_effort = annealing_override
            .or(config.role_efforts.probe)
            .unwrap_or(base_profiles.probe.reasoning_effort);
        Self {
            config,
            base_profiles,
            annealing_override,
            state: Mutex::new(WorkerEffortState {
                already_escalated_this_worker: false,
                escalation_hold_left: 0,
                malformed_sticky_left: 0,
                ledger_deltas_recorded: 0,
                last_role: InferenceRole::Probe,
                last_effort: initial_effort,
                malformed_retries_this_call: 0,
                total_malformed_retries: 0,
                suppress_double_salvage_this_call: false,
            }),
        }
    }

    pub fn config(&self) -> &EffortPolicyConfig {
        &self.config
    }

    pub fn base_profiles(&self) -> &FrontierInferenceProfiles {
        &self.base_profiles
    }

    pub fn annealing_override(&self) -> Option<ReasoningEffort> {
        self.annealing_override
    }

    pub fn snapshot(&self) -> WorkerEffortSnapshot {
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        WorkerEffortSnapshot {
            already_escalated_this_worker: st.already_escalated_this_worker,
            escalation_hold_left: st.escalation_hold_left,
            malformed_sticky_left: st.malformed_sticky_left,
            ledger_deltas_recorded: st.ledger_deltas_recorded,
            malformed_retries_this_call: st.malformed_retries_this_call,
            total_malformed_retries: st.total_malformed_retries,
            suppress_double_salvage_this_call: st.suppress_double_salvage_this_call,
        }
    }

    /// Returns `true` when the active call already underwent salvage and an authorized
    /// malformed-tool retry must not stack a second salvage (§2.4).
    pub fn should_suppress_double_salvage(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .suppress_double_salvage_this_call
    }

    /// Read-only preview of whether effort escalation (Focus stagnation hold/trigger or
    /// malformed-tool sticky boost) applies to an upcoming non-WrapUp turn without mutating
    /// hold counters. Used by `before_model` to inform dual-watermark pacing (§2.4).
    pub fn is_escalation_active_for(
        &self,
        role: InferenceRole,
        distinct_steps_since_delta: usize,
    ) -> bool {
        if role == InferenceRole::WrapUp || self.annealing_override.is_some() {
            return false;
        }
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let focus_esc = role == InferenceRole::Focus
            && self.config.focus_escalate_after_distinct_steps > 0
            && (st.escalation_hold_left > 0
                || (!st.already_escalated_this_worker
                    && distinct_steps_since_delta
                        >= self.config.focus_escalate_after_distinct_steps));
        focus_esc || st.malformed_sticky_left > 0
    }

    /// Resolves the active turn's [`WorkerEffortDecision`] according to §2.4 precedence:
    /// 1. `WrapUp` always uses `role_efforts.wrapup` (fallback `base_profiles.wrapup`) and
    ///    `thinking_budget_tokens.wrapup`; never escalated and never drains hold/sticky windows.
    /// 2. `annealing_override` takes highest precedence for `Probe`/`Focus`, overriding D4.
    /// 3. Otherwise starts from `role_efforts` (fallback `base_profiles.for_role(role)`).
    /// 4. For `Focus`, applies one-shot stagnation escalation with `escalation_min_hold_turns`
    ///    hysteresis once `distinct_steps_since_delta >= focus_escalate_after_distinct_steps`.
    /// 5. For non-`WrapUp` turns, applies +1 sticky boost while `malformed_sticky_left > 0`.
    pub fn resolve_turn(
        &self,
        role: InferenceRole,
        distinct_steps_since_delta: usize,
    ) -> WorkerEffortDecision {
        let guard_tier = role_to_guard_tier(role);
        let budget_tokens = self
            .config
            .thinking_budget_tokens
            .for_tier(guard_tier)
            .filter(|&tokens| tokens > 0);

        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.malformed_retries_this_call = 0;
        st.suppress_double_salvage_this_call = false;
        st.last_role = role;

        if role == InferenceRole::WrapUp {
            let effort = self
                .config
                .role_efforts
                .wrapup
                .unwrap_or(self.base_profiles.wrapup.reasoning_effort);
            st.last_effort = effort;
            return WorkerEffortDecision {
                guard_tier,
                effort,
                budget_tokens,
                escalated_active: false,
            };
        }

        if let Some(override_eff) = self.annealing_override {
            st.last_effort = override_eff;
            return WorkerEffortDecision {
                guard_tier,
                effort: override_eff,
                budget_tokens,
                escalated_active: false,
            };
        }

        let mut effort = self
            .config
            .role_efforts
            .for_role(role)
            .unwrap_or(self.base_profiles.for_role(role).reasoning_effort);
        let mut escalated_active = false;

        if role == InferenceRole::Focus && self.config.focus_escalate_after_distinct_steps > 0 {
            if st.escalation_hold_left > 0 {
                st.escalation_hold_left -= 1;
                effort = effort.max(self.config.focus_escalate_to);
                escalated_active = true;
            } else if !st.already_escalated_this_worker
                && distinct_steps_since_delta >= self.config.focus_escalate_after_distinct_steps
            {
                st.already_escalated_this_worker = true;
                st.escalation_hold_left = self.config.escalation_min_hold_turns.saturating_sub(1);
                effort = effort.max(self.config.focus_escalate_to);
                escalated_active = true;
            }
        }

        if st.malformed_sticky_left > 0 {
            st.malformed_sticky_left -= 1;
            effort = step_up_effort(effort);
            escalated_active = true;
        }

        st.last_effort = effort;
        WorkerEffortDecision {
            guard_tier,
            effort,
            budget_tokens,
            escalated_active,
        }
    }

    /// Records a positive ledger delta without prematurely breaking an active
    /// `escalation_hold_left` window (hysteresis §4.4) or allowing worker-level re-escalation.
    pub fn record_ledger_delta(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.ledger_deltas_recorded = st.ledger_deltas_recorded.saturating_add(1);
    }

    /// Evaluates whether a malformed tool-name retry is permitted for the active model call.
    ///
    /// Enforces:
    /// - `malformed_tool_retry == 0` disables retries (D9).
    /// - `WrapUp` never triggers tool-name retries.
    /// - When `already_salvaged_this_call` is `true`, permits at most 1 retry (if configured)
    ///   and signals `suppress_salvage = true` so callers do not stack double-salvage (§2.4).
    /// - Activates `malformed_tool_sticky_turns` on the worker for subsequent non-WrapUp turns.
    pub fn try_plan_malformed_retry(
        &self,
        already_salvaged_this_call: bool,
    ) -> Option<MalformedRetryPlan> {
        if self.config.malformed_tool_retry == 0 {
            return None;
        }
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.last_role == InferenceRole::WrapUp {
            return None;
        }
        let per_call_cap = if already_salvaged_this_call {
            self.config.malformed_tool_retry.min(1)
        } else {
            self.config.malformed_tool_retry
        };
        if st.malformed_retries_this_call >= per_call_cap {
            return None;
        }
        st.malformed_retries_this_call += 1;
        st.total_malformed_retries = st.total_malformed_retries.saturating_add(1);
        let retry_effort = step_up_effort(st.last_effort);
        st.last_effort = retry_effort;
        st.malformed_sticky_left = st
            .malformed_sticky_left
            .max(self.config.malformed_tool_sticky_turns);
        if already_salvaged_this_call {
            st.suppress_double_salvage_this_call = true;
        }
        Some(MalformedRetryPlan {
            retry_effort,
            suppress_salvage: already_salvaged_this_call,
        })
    }

    /// Evaluates whether a malformed tool-name retry is permitted and returns the stepped-up
    /// `ReasoningEffort` to use on the retry request (see [`Self::try_plan_malformed_retry`]).
    pub fn can_retry_malformed(
        &self,
        already_salvaged_this_call: bool,
    ) -> Option<ReasoningEffort> {
        self.try_plan_malformed_retry(already_salvaged_this_call)
            .map(|plan| plan.retry_effort)
    }

    /// Executes a model call under this worker's effort policy, scoping explicit
    /// `ReasoningGuardTier`, optional `thinking_budget_tokens`, and `ReasoningCallHook`, and
    /// performing bounded malformed tool-name self-healing without mutating
    /// `static_system_prefix` or `tools` (`PrefixStabilityGuard` epoch 0).
    pub async fn wrap_model_call_with_policy<F, Fut>(
        &self,
        mut req: LlmRequest,
        role: InferenceRole,
        distinct_steps_since_delta: usize,
        call_hook: Option<&Arc<ReasoningCallHook>>,
        mut next: F,
    ) -> CoreResult<LlmResponse>
    where
        F: FnMut(LlmRequest) -> Fut,
        Fut: Future<Output = CoreResult<LlmResponse>>,
    {
        let decision = self.resolve_turn(role, distinct_steps_since_delta);
        let prof = self.base_profiles.for_role(role);
        req.reasoning_effort = Some(decision.effort);
        if let Some(mt) = prof.max_tokens {
            req.max_tokens = Some(mt);
        }
        if let Some(temp) = prof.temperature {
            req.temperature = Some(temp);
        }

        let visible_tools: Vec<String> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.clone())
            .collect();
        let retry_template = (self.config.malformed_tool_retry > 0
            && role != InferenceRole::WrapUp
            && !visible_tools.is_empty())
        .then(|| req.clone());

        let mut salvages_before = call_hook.map_or(0, |h| h.snapshot().0);
        let mut resp = invoke_scoped(
            decision.guard_tier,
            decision.budget_tokens,
            call_hook.cloned(),
            false,
            next(req),
        )
        .await?;

        let Some(base_req) = retry_template else {
            return Ok(resp);
        };

        let mut already_salvaged_this_call = false;
        loop {
            let salvages_after = call_hook.map_or(0, |h| h.snapshot().0);
            if salvages_after > salvages_before {
                already_salvaged_this_call = true;
                salvages_before = salvages_after;
            }

            let invalid_names = find_unregistered_tool_names(&resp, &visible_tools);
            if invalid_names.is_empty() {
                return Ok(resp);
            }

            let Some(plan) = self.try_plan_malformed_retry(already_salvaged_this_call) else {
                tracing::warn!(
                    tier = decision.guard_tier.as_str(),
                    invalid_tools = ?invalid_names,
                    already_salvaged = already_salvaged_this_call,
                    "malformed tool-name retry cap reached; returning response unchanged"
                );
                return Ok(resp);
            };

            tracing::warn!(
                tier = decision.guard_tier.as_str(),
                invalid_tools = ?invalid_names,
                retry_effort = ?plan.retry_effort,
                suppress_salvage = plan.suppress_salvage,
                "unregistered tool call detected; issuing elevated-effort self-healing retry"
            );

            let mut retry_req = base_req.clone();
            retry_req.reasoning_effort = Some(plan.retry_effort);
            let tail = format_malformed_tool_retry_tail(&invalid_names, &visible_tools);
            append_ephemeral_tail(&mut retry_req.messages, &[tail]);

            // When the primary call already underwent salvage, shadow any worker call hook with
            // an isolated hook and signal `SUPPRESS_DOUBLE_SALVAGE` so recovery never stacks
            // double-salvage onto the worker's hook or pacing state (§2.4).
            let retry_hook = if plan.suppress_salvage {
                Some(Arc::new(ReasoningCallHook::default()))
            } else {
                call_hook.cloned()
            };

            resp = invoke_scoped(
                decision.guard_tier,
                decision.budget_tokens,
                retry_hook,
                plan.suppress_salvage,
                next(retry_req),
            )
            .await?;

            if plan.suppress_salvage {
                return Ok(resp);
            }
        }
    }

    /// Convenience adapter delegating [`ModelCallNext`] directly to
    /// [`Self::wrap_model_call_with_policy`].
    pub async fn wrap_model_call_next<'a>(
        &self,
        req: LlmRequest,
        role: InferenceRole,
        distinct_steps_since_delta: usize,
        call_hook: Option<&Arc<ReasoningCallHook>>,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        self.wrap_model_call_with_policy(
            req,
            role,
            distinct_steps_since_delta,
            call_hook,
            |r| next.call(r),
        )
        .await
    }
}

async fn invoke_with_budget<Fut>(
    budget_tokens: Option<u32>,
    fut: Fut,
) -> CoreResult<LlmResponse>
where
    Fut: Future<Output = CoreResult<LlmResponse>>,
{
    match budget_tokens.filter(|&b| b > 0) {
        Some(budget) => scope_thinking_budget_tokens(budget, fut).await,
        None => fut.await,
    }
}

async fn invoke_with_hook<Fut>(
    budget_tokens: Option<u32>,
    call_hook: Option<Arc<ReasoningCallHook>>,
    fut: Fut,
) -> CoreResult<LlmResponse>
where
    Fut: Future<Output = CoreResult<LlmResponse>>,
{
    match call_hook {
        Some(hook) => {
            scope_reasoning_call_hook(hook, invoke_with_budget(budget_tokens, fut)).await
        }
        None => invoke_with_budget(budget_tokens, fut).await,
    }
}

async fn invoke_scoped<Fut>(
    guard_tier: ReasoningGuardTier,
    budget_tokens: Option<u32>,
    call_hook: Option<Arc<ReasoningCallHook>>,
    suppress_double_salvage: bool,
    fut: Fut,
) -> CoreResult<LlmResponse>
where
    Fut: Future<Output = CoreResult<LlmResponse>>,
{
    if suppress_double_salvage {
        SUPPRESS_DOUBLE_SALVAGE
            .scope(
                true,
                scope_suppress_reasoning_salvage(
                    true,
                    scope_reasoning_guard_tier(
                        guard_tier,
                        invoke_with_hook(budget_tokens, call_hook, fut),
                    ),
                ),
            )
            .await
    } else {
        scope_reasoning_guard_tier(
            guard_tier,
            invoke_with_hook(budget_tokens, call_hook, fut),
        )
        .await
    }
}

#[cfg(test)]
#[path = "effort_policy_tests.rs"]
mod tests;
