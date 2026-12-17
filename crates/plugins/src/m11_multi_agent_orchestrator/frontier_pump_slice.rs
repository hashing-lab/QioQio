//! Stateless `<frontier_probe_slice>` prompt rendering, verdict parsing, and
//! evidence resolution helpers for `M11::FrontierPump` backed by `M14`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentStartContext, CoreResult, Durability, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    HarnessPlugin, HookDecision, LlmRequest, LlmResponse, ModelCallNext, ModelHookContext,
    PluginContext, PluginMetadata, ReasoningEffort, SessionState, StopContext, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m02_progressive_skills::{
    CompiledImprintRule, StaticSkillCommandGuardPlugin, append_ephemeral_tail,
    effective_visible_tool_names,
};

use crate::m14_frontier_ledger::artifacts::ArtifactKind;
use crate::m14_frontier_ledger::brief::CarrierBriefDelta;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceProgressState, InvariantPriority, InvariantScope, ReopenScope,
    emit_m14_ledger_log,
};
use crate::m14_frontier_ledger::matrix::FrontierUpdateKind;
use crate::m14_frontier_ledger::policy::{ClosureProofKind, ProbeDisposition, ScopeDescriptor};
use crate::m14_frontier_ledger::scheduler::count_active_carriers;
use crate::m14_frontier_ledger::sink::{
    FRONTIER_SINK_ENV_VAR, SinkIngestContext, ingest_frontier_sink_delta_extended,
};

use super::effort_policy::{EffortPolicyConfig, WorkerEffortController, role_to_guard_tier};
use super::frontier_pump_gear::{
    ActiveLlmCallGuard, FrontierInferenceProfiles, InferenceRole, SlotGearController,
    StepBudgetDecision,
};
use super::reasoning_imprint::{
    ProbeImprintBridge, ReasoningImprintTracker, format_slice_budget_clock_with_think,
};
use super::reasoning_pacing::{CampaignPacingBoard, ReasoningPacingConfig};
use super::steering::SteeringReason;
use super::step_activity::ToolStepObservation;
use super::slice_projection::{
    DEFAULT_MAX_PROBE_SLICE_BYTES, ProbeExtensionState, ProbeLiveSinkHook,
};
pub use super::slice_projection::{
    render_probe_slice_prompt, render_probe_slice_prompt_for_phase,
    render_probe_slice_prompt_with_budget, render_probe_slice_prompt_with_facts,
    render_probe_slice_prompt_with_invariants, render_probe_slice_prompt_with_workdir,
};

pub const MAX_PROBE_SLICE_CHARS: usize = DEFAULT_MAX_PROBE_SLICE_BYTES;
pub const SOFT_WRAP_HEADROOM_DIVISOR: u64 = 4;
pub const MIN_WRAP_HEADROOM_SECS: u64 = 45;
pub const MAX_WRAP_HEADROOM_SECS: u64 = 90;
pub const MIN_SOFT_WRAP_AFTER_SECS: u64 = 30;

/// Computes the wall-clock soft wrap-up offset for a bounded cold probe, reserving enough
/// headroom before `max_wall_secs` for the final structured JSON wrap-up turn.
pub fn compute_soft_wrap_after_secs(max_wall_secs: u64) -> u64 {
    let headroom =
        (max_wall_secs / SOFT_WRAP_HEADROOM_DIVISOR).clamp(MIN_WRAP_HEADROOM_SECS, MAX_WRAP_HEADROOM_SECS);
    max_wall_secs
        .saturating_sub(headroom)
        .max(MIN_SOFT_WRAP_AFTER_SECS)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFactInput {
    pub key: String,
    #[serde(default)]
    pub kind: EvidenceKind,
    #[serde(default, alias = "target_surface", skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_path: Option<String>,
    #[serde(default, alias = "progress")]
    pub progress_state: EvidenceProgressState,
    #[serde(default)]
    pub reopen_scope: ReopenScope,
    #[serde(default)]
    pub is_credential_or_pivot: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeInvariantInput {
    pub key: String,
    pub rule: String,
    #[serde(default)]
    pub scope: InvariantScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default)]
    pub priority: InvariantPriority,
}

impl ProbeInvariantInput {
    pub fn effective_scope(&self) -> InvariantScope {
        if let Some(h) = self.host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            InvariantScope::service_host(h)
        } else {
            self.scope.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeArtifactInput {
    #[serde(alias = "artifact_kind")]
    pub kind: ArtifactKind,
    #[serde(alias = "path")]
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeVerdict {
    pub outcome: FrontierUpdateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_descriptor: Option<ScopeDescriptor>,
    #[serde(default)]
    pub disposition: ProbeDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub new_facts: Vec<ProbeFactInput>,
    #[serde(default)]
    pub new_invariants: Vec<ProbeInvariantInput>,
    #[serde(default)]
    pub new_artifacts: Vec<ProbeArtifactInput>,
    #[serde(default)]
    pub differential_signal: bool,
    #[serde(default)]
    pub discovered_new_surfaces: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expandable: Option<bool>,
    #[serde(default)]
    pub closure_proof: ClosureProofKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untested_gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief_delta: Option<CarrierBriefDelta>,
    #[serde(default)]
    pub summary: String,
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let after = &trimmed[start + 7..];
        if let Some(end) = after.find("```") {
            let inner = after[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end).then_some(&trimmed[start..=end])
}

/// Single source of truth for the compact `ProbeVerdict` JSON schema projected into
/// `<frontier_probe_slice>` footers, `[FINAL WRAP-UP STEP]` prompts, and `[FORMAT RECOVERY]`.
pub fn probe_verdict_schema_compact() -> String {
    let k_verified = FrontierUpdateKind::Verified.as_str();
    let k_hard = FrontierUpdateKind::HardClosed.as_str();
    let k_scoped = FrontierUpdateKind::ScopedTried.as_str();
    let k_env = FrontierUpdateKind::EnvError.as_str();
    let d_eval = ProbeDisposition::TargetEvaluated.as_str();
    let d_auth = ProbeDisposition::AuthRequired.as_str();
    let d_unreach = ProbeDisposition::Unreachable.as_str();
    let d_gw = ProbeDisposition::RejectedByGateway.as_str();
    let e_fact = EvidenceKind::VerifiedFact.as_str();
    let e_prim = EvidenceKind::InterestingPrimitive.as_str();
    let e_deliv = EvidenceKind::Deliverable.as_str();
    let r_none = ReopenScope::None.as_str();
    let r_target = ReopenScope::Target.as_str();
    let r_cross = ReopenScope::CrossSurface.as_str();
    let a_kinds = format!(
        "{}|{}|{}|{}|{}",
        ArtifactKind::SourceDump.as_str(),
        ArtifactKind::RawSpill.as_str(),
        ArtifactKind::VerifiedScript.as_str(),
        ArtifactKind::BinarySample.as_str(),
        ArtifactKind::StructuredData.as_str()
    );
    let p_bounded = ClosureProofKind::BoundedSample.as_str();
    let p_struct = ClosureProofKind::StructuralAbsence.as_str();
    let p_exhaust = ClosureProofKind::ExhaustiveDomain.as_str();
    let p_inv = ClosureProofKind::ContradictedByInvariant.as_str();
    format!(
        "{{\"outcome\":\"{k_verified}|{k_hard}|{k_scoped}|{k_env}\",\"disposition\":\"{d_eval}|{d_auth}|{d_unreach}|{d_gw}\",\"closure_proof\":\"{p_bounded}|{p_struct}|{p_exhaust}|{p_inv}\",\"scope\":\"<concrete_scope_key>\",\"untested_gap\":\"<optional_untested_complement>\",\"deviation\":\"<optional>\",\"expandable\":true,\"differential_signal\":false,\"discovered_new_surfaces\":false,\"evidence_event_id\":\"<optional>\",\"new_facts\":[{{\"key\":\"...\",\"kind\":\"{e_fact}|{e_prim}|{e_deliv}\",\"target\":\"<optional>\",\"value\":...,\"spill_path\":\"<optional>\",\"reopen_scope\":\"{r_none}|{r_target}|{r_cross}\"}}],\"new_invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\",\"host\":\"<optional>\",\"priority\":\"normal|high|critical\"}}],\"new_artifacts\":[{{\"kind\":\"{a_kinds}\",\"source_path\":\"...\",\"target_host\":\"<optional>\",\"supersedes\":\"<optional_old_ref>\"}}],\"brief_delta\":{{\"objective_state\":\"<optional>\",\"add_verified_premises\":[],\"add_disproved_boundaries\":[],\"set_next_entry_hypothesis\":[]}},\"summary\":\"<concise>\"}}"
    )
}

fn parse_probe_verdict_tolerant(slice: &str) -> Option<ProbeVerdict> {
    let map = serde_json::from_str::<serde_json::Map<String, Value>>(slice).ok()?;
    let outcome: FrontierUpdateKind = map
        .get("outcome")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())?;
    let disposition: ProbeDisposition = map
        .get("disposition")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let parse_vec = |field: &str| -> Vec<Value> {
        map.get(field)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let new_facts = parse_vec("new_facts")
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ProbeFactInput>(v).ok())
        .collect();
    let new_invariants = parse_vec("new_invariants")
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ProbeInvariantInput>(v).ok())
        .collect();
    let new_artifacts = parse_vec("new_artifacts")
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ProbeArtifactInput>(v).ok())
        .collect();
    Some(ProbeVerdict {
        outcome,
        scope: map.get("scope").and_then(Value::as_str).map(str::to_owned),
        scope_descriptor: map
            .get("scope_descriptor")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        disposition,
        evidence_event_id: map
            .get("evidence_event_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        new_facts,
        new_invariants,
        new_artifacts,
        differential_signal: map
            .get("differential_signal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        discovered_new_surfaces: map
            .get("discovered_new_surfaces")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        expandable: map.get("expandable").and_then(Value::as_bool),
        closure_proof: map
            .get("closure_proof")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        untested_gap: map
            .get("untested_gap")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        deviation: map
            .get("deviation")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        brief_delta: map
            .get("brief_delta")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok()),
        summary: map
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

/// Returns `true` iff `raw` contains a valid JSON object deserializing into [`ProbeVerdict`].
pub fn has_valid_probe_verdict_json(raw: &str) -> bool {
    extract_json_object(raw)
        .and_then(|slice| {
            serde_json::from_str::<ProbeVerdict>(slice)
                .ok()
                .or_else(|| parse_probe_verdict_tolerant(slice))
        })
        .is_some()
}

/// Returns `true` iff `raw` contains any syntactically valid JSON object (`{...}`).
pub fn has_valid_json_object(raw: &str) -> bool {
    extract_json_object(raw)
        .and_then(|slice| serde_json::from_str::<serde_json::Map<String, Value>>(slice).ok())
        .is_some()
}

/// Returns `true` when an execution error indicates upstream LLM unavailability / exhaustion.
pub fn is_llm_outage_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("[transient:exhausted]")
        || lower.contains("[transient:cooldown]")
        || lower.contains("[tier:401]")
        || lower.contains("[tier:402]")
        || lower.contains("[tier:403]")
        || lower.contains("insufficient_quota")
        || lower.contains("insufficient balance")
        || lower.contains("quota exceeded")
        || lower.contains("billing_error")
        || lower.contains("credit balance is too low")
}

/// Emits a structured `llm_outage` `VerificationResult` event on `parent_session` when a worker
/// fails due to upstream LLM provider exhaustion so stream consumers can pause cleanly.
pub async fn emit_llm_outage_if_matched(
    parent_session: Option<&Arc<dyn SessionState>>,
    agent_id: &qioqio_core::AgentId,
    err_text: &str,
) {
    if !is_llm_outage_error(err_text) {
        return;
    }
    if let Some(parent) = parent_session {
        let _ = parent
            .append_event(EventEnvelope::new(
                None,
                agent_id.clone(),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "llm_outage".to_owned(),
                    passed: false,
                    summary: err_text.trim().to_owned(),
                    diagnostics: Vec::new(),
                },
            ))
            .await;
    }
}

/// Parses a structured `ProbeVerdict` from a stateless probe's final text output.
pub fn parse_probe_verdict(raw: &str) -> ProbeVerdict {
    if let Some(slice) = extract_json_object(raw) {
        if let Ok(parsed) = serde_json::from_str::<ProbeVerdict>(slice) {
            return parsed;
        }
        if let Some(recovered) = parse_probe_verdict_tolerant(slice) {
            return recovered;
        }
    }
    let lower = raw.to_ascii_lowercase();
    let outcome = if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnrefused")
        || lower.contains("connection reset")
        || lower.contains("probe execution error:")
        || lower.contains("[transient:")
        || lower.contains("[tier:")
    {
        FrontierUpdateKind::EnvError
    } else if lower.contains("verified") {
        FrontierUpdateKind::Verified
    } else if lower.contains("hard_closed") {
        FrontierUpdateKind::HardClosed
    } else {
        FrontierUpdateKind::ScopedTried
    };
    ProbeVerdict {
        outcome,
        scope: None,
        scope_descriptor: None,
        disposition: ProbeDisposition::TargetEvaluated,
        evidence_event_id: None,
        new_facts: Vec::new(),
        new_invariants: Vec::new(),
        new_artifacts: Vec::new(),
        differential_signal: false,
        discovered_new_surfaces: false,
        expandable: None,
        closure_proof: ClosureProofKind::BoundedSample,
        untested_gap: None,
        deviation: None,
        brief_delta: None,
        summary: raw.trim().to_owned(),
    }
}

pub(super) async fn resolve_probe_evidence_id(
    probe_log: &Arc<dyn EventLog>,
    preferred: Option<&str>,
    head_fallback: Option<&str>,
) -> String {
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && probe_log
            .get(&qioqio_core::EventId::from_string(id))
            .await
            .ok()
            .flatten()
            .is_some()
    {
        return id.to_owned();
    }
    if let Ok(events) = probe_log.all_events().await {
        for ev in events.iter().rev() {
            if matches!(
                ev.payload,
                EventPayload::ToolResult { .. } | EventPayload::VerificationResult { .. }
            ) {
                return ev.id.to_string();
            }
        }
    }
    if let Some(id) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return id.to_owned();
    }
    head_fallback.unwrap_or("probe-no-event").to_owned()
}

/// Expected structured output contract enforced once on early non-JSON stop inside
/// [`ProbeRuntimeGuardPlugin::on_stop`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProbeExpectedJson {
    #[default]
    None,
    ProbeVerdict,
    AnyJsonObject,
}

/// Ephemeral cold-probe guard mounted inside `FrontierDriver` (Wave 0) and `FrontierPump` workers:
/// 1. Enforces a guaranteed final structured-JSON wrap-up turn (without altering `static_system_prefix`
///    or wire `tools`, preserving ~90% KV-cache hits and Anthropic protocol validity).
/// 2. Recovers from early prose-only stops with a single warm-cache `on_stop` JSON retry.
/// 3. Forwards compact `ToolCall` / `ToolResult` telemetry to the owning `parent_session` so
///    `--stream-json` and UI renderers observe live progress across cold waves.
pub struct ProbeRuntimeGuardPlugin {
    meta: PluginMetadata,
    tool_step_budget: AtomicUsize,
    wrap_up_prompt: String,
    parent_session: Option<Arc<dyn SessionState>>,
    current_step: AtomicUsize,
    started_at: Instant,
    soft_wrap_after_secs: AtomicU64,
    expected_json: ProbeExpectedJson,
    live_sink: Option<ProbeLiveSinkHook>,
    extension: Option<Arc<ProbeExtensionState>>,
    gear_controller: Option<Arc<SlotGearController>>,
    inference_profiles: Option<FrontierInferenceProfiles>,
    reasoning_effort_override: Option<ReasoningEffort>,
    effort_controller: Option<WorkerEffortController>,
    liveness: Option<Arc<crate::state_bridge::LivenessTracker>>,
    reasoning_imprint: ReasoningImprintTracker,
    imprint_bridge: ProbeImprintBridge,
    is_resumed_session: bool,
    external_wrapup_logged: AtomicBool,
}

impl ProbeRuntimeGuardPlugin {
    /// Creates a wrap-up & telemetry guard. `tool_step_budget == 0` disables step-count cutoff
    /// (unlimited steps, bounded only by `with_soft_wrap_after` and outer session budgets).
    pub fn new(
        tool_step_budget: usize,
        wrap_up_prompt: impl Into<String>,
        parent_session: Option<Arc<dyn SessionState>>,
    ) -> Self {
        Self {
            meta: PluginMetadata {
                id: "m11_probe_runtime_guard".to_owned(),
                name: "M11 Cold Probe Wrap-Up & Telemetry Guard".to_owned(),
                version: "0.2.0".to_owned(),
                durability: Durability::Substrate,
                description: "Guarantees structured JSON wrap-up, real-time per-step sink ingestion, progress-driven budget auto-extension, and compact tool telemetry.".to_owned(),
            },
            tool_step_budget: AtomicUsize::new(tool_step_budget),
            wrap_up_prompt: wrap_up_prompt.into(),
            parent_session,
            current_step: AtomicUsize::new(0),
            started_at: Instant::now(),
            soft_wrap_after_secs: AtomicU64::new(0),
            expected_json: ProbeExpectedJson::None,
            live_sink: None,
            extension: None,
            gear_controller: None,
            inference_profiles: None,
            reasoning_effort_override: None,
            effort_controller: None,
            liveness: None,
            reasoning_imprint: ReasoningImprintTracker::default(),
            imprint_bridge: ProbeImprintBridge::default(),
            is_resumed_session: false,
            external_wrapup_logged: AtomicBool::new(false),
        }
    }

    pub fn with_session_resume(mut self, resumed: bool) -> Self {
        self.is_resumed_session = resumed;
        self
    }

    pub fn with_reasoning_prohibitions(mut self, prohibitions: Vec<String>) -> Self {
        self.reasoning_imprint = self.reasoning_imprint.with_prohibitions(prohibitions);
        self
    }

    pub fn with_static_skill_guard(mut self, guard: Arc<StaticSkillCommandGuardPlugin>) -> Self {
        self.imprint_bridge.set_shared(guard);
        self
    }

    pub fn with_skill_imprints(mut self, rules: Vec<CompiledImprintRule>) -> Self {
        self.imprint_bridge.set_local(rules);
        self
    }

    pub fn with_initial_imprint_context(self, context: impl Into<String>) -> Self {
        self.imprint_bridge.set_initial_context(context.into());
        self
    }

    pub fn with_initial_imprint_history(self, history: impl Into<String>) -> Self {
        self.imprint_bridge.set_initial_history(history.into());
        self
    }

    pub fn with_liveness_tracker(
        mut self,
        tracker: Arc<crate::state_bridge::LivenessTracker>,
    ) -> Self {
        self.liveness = Some(tracker);
        self
    }

    /// Triggers wrap-up gracefully once wall-clock elapsed time reaches `after`, leaving
    /// headroom for the model to emit its structured JSON summary before the hard timeout.
    pub fn with_soft_wrap_after(self, after: Duration) -> Self {
        self.soft_wrap_after_secs
            .store(after.as_secs().max(1), Ordering::SeqCst);
        self
    }

    /// Enforces a single warm-cache `on_stop` JSON recovery retry if the worker exits early
    /// with prose instead of the required structured JSON payload.
    pub fn with_expected_json(mut self, expected: ProbeExpectedJson) -> Self {
        self.expected_json = expected;
        self
    }

    /// Enables real-time per-step `$QIOQIO_FRONTIER_SINK` ingestion after every tool call so
    /// mid-probe timeouts never discard discoveries from earlier steps.
    pub fn with_live_sink(mut self, hook: ProbeLiveSinkHook) -> Self {
        self.live_sink = Some(hook);
        self
    }

    /// Enables progress-driven automatic step & wall-clock budget extension on verified `M14` gains.
    pub fn with_extension_state(mut self, state: Arc<ProbeExtensionState>) -> Self {
        self.extension = Some(state);
        self
    }

    /// Attaches the step-boundary gear controller (`Probe` -> `Focus` escalation, wrap-up immunity,
    /// and stream/tool liveness flags).
    pub fn with_gear_controller(mut self, controller: Arc<SlotGearController>) -> Self {
        self.gear_controller = Some(controller);
        self
    }

    /// Attaches decoupled per-role `InferenceProfile`s applied inside `wrap_model_call` without
    /// modifying `static_system_prefix` or `tools`.
    pub fn with_inference_profiles(
        mut self,
        profiles: FrontierInferenceProfiles,
        reasoning_effort_override: Option<ReasoningEffort>,
    ) -> Self {
        self.inference_profiles = Some(profiles);
        self.reasoning_effort_override = reasoning_effort_override;
        self
    }

    pub fn with_effort_policy(
        mut self,
        policy: EffortPolicyConfig,
        profiles: FrontierInferenceProfiles,
        reasoning_effort_override: Option<ReasoningEffort>,
    ) -> Self {
        self.effort_controller = Some(WorkerEffortController::new(
            policy,
            profiles.clone(),
            reasoning_effort_override,
        ));
        self.inference_profiles = Some(profiles);
        self.reasoning_effort_override = reasoning_effort_override;
        self
    }

    pub fn with_reasoning_pacing(
        mut self,
        config: ReasoningPacingConfig,
        model: impl Into<String>,
        tier: qioqio_llm::ReasoningGuardTier,
        board: Option<Arc<CampaignPacingBoard>>,
    ) -> Self {
        self.reasoning_imprint = self.reasoning_imprint.with_pacing(config, model, tier, board);
        self
    }

    fn should_wrap_up(&self, step: usize) -> bool {
        if let Some(ctrl) = &self.gear_controller {
            return ctrl.evaluate_step_boundary(step) == StepBudgetDecision::EnterWrapUp;
        }
        let cap = self.tool_step_budget.load(Ordering::SeqCst);
        let soft_secs = self.soft_wrap_after_secs.load(Ordering::SeqCst);
        let step_hit = cap > 0 && step >= cap;
        let time_hit = soft_secs > 0 && self.started_at.elapsed().as_secs() >= soft_secs;
        if !(step_hit || time_hit) {
            return false;
        }
        if let Some(ext) = &self.extension
            && let Some((add_steps, new_wall_secs)) = ext.try_extend()
        {
            if cap > 0 {
                self.tool_step_budget.fetch_add(add_steps, Ordering::SeqCst);
            }
            if soft_secs > 0 {
                let next_soft = compute_soft_wrap_after_secs(new_wall_secs);
                self.soft_wrap_after_secs.store(next_soft, Ordering::SeqCst);
            }
            let updated_cap = self.tool_step_budget.load(Ordering::SeqCst);
            let updated_soft = self.soft_wrap_after_secs.load(Ordering::SeqCst);
            return (updated_cap > 0 && step >= updated_cap)
                || (updated_soft > 0 && self.started_at.elapsed().as_secs() >= updated_soft);
        }
        true
    }
}

fn clip_probe_output(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes)", &raw[..end], raw.len())
}

#[async_trait]
impl HarnessPlugin for ProbeRuntimeGuardPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.imprint_bridge.on_before_agent(&ctx.session_id);
        if self.is_resumed_session {
            self.imprint_bridge.on_session_resume(&ctx.session_id);
        }
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.current_step.store(model_ctx.step, Ordering::SeqCst);
        if let (Some(ctrl), Some(hook)) = (&self.gear_controller, &self.live_sink)
            && let Ok(carriers) = count_active_carriers(hook.blackboard.as_ref(), hook.wave_phase).await
        {
            ctrl.set_active_carriers(carriers.max(1));
        }
        let wrapping = self.should_wrap_up(model_ctx.step);
        if wrapping
            && self
                .gear_controller
                .as_ref()
                .is_some_and(|c| c.external_wrapup_requested())
            && !self.external_wrapup_logged.swap(true, Ordering::SeqCst)
            && let Some(parent) = &self.parent_session
        {
            let obs_s = self
                .gear_controller
                .as_ref()
                .and_then(|c| c.observed_step_secs())
                .unwrap_or(0.0);
            emit_m14_ledger_log(
                parent.as_ref(),
                &ctx.agent_id,
                "m14_graceful_wrapup",
                format!(
                    "external graceful wrap-up signal acknowledged at step {} (step_p80={obs_s:.1}s); committing final JSON handoff",
                    model_ctx.step
                ),
                Vec::new(),
            )
            .await;
        }
        let mut injected_parts: Vec<String> = Vec::new();
        let mut active_gear = None;
        let mut loop_stall_steps = 0usize;
        let mut zero_variance_streak = 0usize;
        let mut distinct_since_delta = 0usize;
        let snap = self.gear_controller.as_ref().map(|ctrl| {
            let s = ctrl.snapshot(model_ctx.step);
            active_gear = Some(s.gear);
            loop_stall_steps = s.loop_stall_steps;
            zero_variance_streak = ctrl.activity_snapshot().homogeneous_non_delta_streak;
            distinct_since_delta = s.distinct_since_delta;
            s
        });
        let role = if wrapping {
            InferenceRole::WrapUp
        } else {
            self.gear_controller
                .as_ref()
                .map_or(InferenceRole::Probe, |c| c.active_role())
        };
        self.reasoning_imprint.set_tier(role_to_guard_tier(role));
        let escalated = self
            .effort_controller
            .as_ref()
            .is_some_and(|ec| ec.is_escalation_active_for(role, distinct_since_delta));
        let pacing_directive = self
            .reasoning_imprint
            .next_turn_directive_for_step(model_ctx.step, wrapping, escalated);
        if let Some(s) = snap {
            injected_parts.push(format_slice_budget_clock_with_think(
                s,
                self.reasoning_imprint.last_think_telemetry(),
            ));
        }
        if let Some(imprint) = pacing_directive {
            injected_parts.push(imprint);
        }
        let visible_tools =
            effective_visible_tool_names(model_ctx.tools, model_ctx.visible_tool_mask.as_ref());
        injected_parts.extend(self.imprint_bridge.render_before_model(
            &ctx.session_id,
            model_ctx.step,
            active_gear,
            loop_stall_steps,
            zero_variance_streak,
            model_ctx.messages,
            wrapping,
            visible_tools.as_ref(),
        ));
        if wrapping {
            injected_parts.push(self.wrap_up_prompt.clone());
        }
        append_ephemeral_tail(model_ctx.messages, &injected_parts);
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        mut req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        let _active_llm = self
            .gear_controller
            .as_ref()
            .map(|c| ActiveLlmCallGuard::enter(c.llm_call_active_flag()));
        let role = self
            .gear_controller
            .as_ref()
            .map_or(InferenceRole::Probe, |c| c.active_role());
        let llm_started = Instant::now();
        if let Some(ec) = &self.effort_controller {
            let distinct = self
                .gear_controller
                .as_ref()
                .map_or(0, |c| c.activity_snapshot().distinct_since_delta);
            let hook = self.reasoning_imprint.hook();
            let res = ec
                .wrap_model_call_next(req, role, distinct, Some(&hook), next)
                .await;
            if let Some(ctrl) = &self.gear_controller {
                ctrl.record_llm_call_duration(llm_started.elapsed());
            }
            return res;
        }
        if let Some(profiles) = &self.inference_profiles {
            let prof = profiles.for_role(role);
            let eff = match role {
                InferenceRole::WrapUp => prof.reasoning_effort,
                InferenceRole::Probe | InferenceRole::Focus => self
                    .reasoning_effort_override
                    .unwrap_or(prof.reasoning_effort),
            };
            req.reasoning_effort = Some(eff);
            if let Some(mt) = prof.max_tokens {
                req.max_tokens = Some(mt);
            }
            if let Some(temp) = prof.temperature {
                req.temperature = Some(temp);
            }
        }
        let res = qioqio_llm::scope_reasoning_guard_tier(
            role_to_guard_tier(role),
            qioqio_llm::scope_reasoning_call_hook(self.reasoning_imprint.hook(), next.call(req)),
        )
        .await;
        if let Some(ctrl) = &self.gear_controller {
            ctrl.record_llm_call_duration(llm_started.elapsed());
        }
        res
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let step_now = self.current_step.load(Ordering::SeqCst);
        let wrapping = if let Some(ctrl) = &self.gear_controller {
            ctrl.in_wrapup() || ctrl.evaluate_step_boundary(step_now) == StepBudgetDecision::EnterWrapUp
        } else {
            self.should_wrap_up(step_now)
        };
        if wrapping {
            return Ok(ToolOutput::err(
                "[FINAL WRAP-UP STEP] Tool execution is closed for this probe slice. Do NOT call any more tools; reply immediately with ONLY the required JSON object summarizing all findings above.",
            ));
        }
        let call_id = call.call_id.clone();
        let tool_name = call.name.clone();
        let args_for_activity = call.arguments.clone();
        let args_for_log = call.arguments.clone();
        if let Some(parent) = &self.parent_session {
            let _ = parent
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ExecutorKind::Native,
                    EventPayload::ToolCall {
                        call_id: call_id.clone(),
                        tool_name: tool_name.clone(),
                        arguments: args_for_log,
                    },
                ))
                .await;
        }
        let started = Instant::now();
        let _active_tool = self
            .gear_controller
            .as_ref()
            .map(|c| ActiveLlmCallGuard::enter(c.tool_call_active_flag()));
        let _liveness_tool = self
            .liveness
            .as_ref()
            .map(crate::state_bridge::LivenessTracker::enter_tool_exec);
        let tool_timeout_secs = self
            .gear_controller
            .as_ref()
            .map_or(0, |c| c.tool_exec_timeout_secs());
        let mut out = if tool_timeout_secs > 0 {
            match tokio::time::timeout(Duration::from_secs(tool_timeout_secs), next.call(call)).await
            {
                Ok(res) => res?,
                Err(_) => ToolOutput::err(format!(
                    "tool '{tool_name}' timed out after {tool_timeout_secs}s (independent tool_exec_timeout_secs); move long-running work to background mux_session or narrow scope."
                )),
            }
        } else {
            next.call(call).await?
        };
        drop(_active_tool);
        if let Some(hook) = &self.live_sink
            && let Some(slot_start) = hook.started_at
        {
            out.metadata.insert(
                "elapsed_wall_secs".to_owned(),
                serde_json::json!(slot_start.elapsed().as_secs()),
            );
            out.metadata.insert(
                "utc_clock".to_owned(),
                serde_json::json!(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()),
            );
        }
        let exit_code = out
            .metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .or_else(|| (!out.is_error).then_some(0));
        let mut step_ledger_delta = false;
        // Per-step real-time sink ingestion so discoveries/evidence/artifacts/leases are
        // persisted immediately into M14 and never lost if a later step times out.
        if let Some(hook) = &self.live_sink
            && let Some(sink_path) = _tool_ctx.env.get(FRONTIER_SINK_ENV_VAR)
        {
            let dim_refs: Vec<&str> = hook
                .default_sink_dims
                .iter()
                .map(String::as_str)
                .collect();
            if let Ok(rep) = ingest_frontier_sink_delta_extended(
                hook.blackboard.as_ref(),
                Path::new(sink_path),
                &hook.sink_cursors,
                &dim_refs,
                Some(call_id.as_str()),
                &ctx.agent_id,
                SinkIngestContext {
                    event_log: Some(ctx.event_log.as_ref()),
                    artifacts_dir: hook.artifacts_dir.as_deref(),
                    work_dir: Some(&_tool_ctx.work_dir),
                    tool_exit_code: exit_code,
                    lease_manager: hook.lease_manager.as_deref(),
                    converge_dimensions: hook.converge_dimensions,
                    default_target_host: hook.default_target_host.as_deref(),
                },
            )
            .await
            {
                let gains = rep.objective_gains();
                let breakthroughs = rep.breakthrough_signals();
                if breakthroughs > 0 {
                    hook.progress.record_breakthrough(breakthroughs);
                }
                if !rep.recorded_evidence_logs.is_empty()
                    && let Some(parent) = &self.parent_session
                {
                    for ev_line in &rep.recorded_evidence_logs {
                        emit_m14_ledger_log(
                            parent.as_ref(),
                            &ctx.agent_id,
                            "m14_evidence",
                            ev_line.clone(),
                            Vec::new(),
                        )
                        .await;
                    }
                }
                if gains > 0 {
                    step_ledger_delta = true;
                    hook.progress.record_gains(gains, rep.cells_created);
                    hook.progress.record_gain_call_id(call_id.as_str());
                    if let Some(ec) = &self.effort_controller {
                        ec.record_ledger_delta();
                    }
                }
                if let Some(reg) = &hook.steering_registry {
                    let host_ref = hook.default_target_host.as_deref();
                    let self_slot = hook.slot_id.as_deref();
                    if rep.leases_registered > 0 {
                        let dedup = format!(
                            "lease:{}:{}:{}",
                            host_ref.unwrap_or("global"),
                            step_now,
                            rep.leases_registered
                        );
                        let body = format!(
                            "A sibling worker registered {} new active channel/lease(s) (host={}); prefer the verified channel over slower paths if relevant.",
                            rep.leases_registered,
                            host_ref.unwrap_or("shared")
                        );
                        let _ = reg
                            .steer_matching_hosts(
                                host_ref,
                                self_slot,
                                SteeringReason::ChannelUpgrade,
                                &dedup,
                                &body,
                            )
                            .await;
                    } else if rep.services_rebound > 0 || breakthroughs > 0 {
                        let dedup = format!(
                            "delta:{}:{}:{}:{}",
                            host_ref.unwrap_or("global"),
                            rep.services_rebound,
                            rep.cross_surface_primitives_recorded,
                            rep.deliverables_recorded
                        );
                        let body = format!(
                            "Sibling worker committed ledger updates (host={}, deliverables={}, cross_surface_primitives={}, services_rebound={}); avoid duplicating solved steps.",
                            host_ref.unwrap_or("shared"),
                            rep.deliverables_recorded,
                            rep.cross_surface_primitives_recorded,
                            rep.services_rebound
                        );
                        let _ = reg
                            .steer_matching_hosts(
                                host_ref,
                                self_slot,
                                SteeringReason::CrossSliceEvidence,
                                &dedup,
                                &body,
                            )
                            .await;
                    }
                }
            }
        }
        let mut loop_stall_steps = 0usize;
        let mut zero_variance_streak = 0usize;
        if let Some(ctrl) = &self.gear_controller {
            if let Some(bt) = ctrl.apply_breakthrough_if_observed(step_now)
                && let Some(parent) = &self.parent_session
            {
                let diag = serde_json::json!({
                    "step": bt.step,
                    "previous_gear": bt.previous_gear.as_str(),
                    "new_gear": bt.new_gear.as_str(),
                    "added_steps": bt.added_steps,
                    "added_wall_secs": bt.added_wall_secs,
                    "new_step_budget": bt.new_step_budget,
                    "new_wall_budget_secs": bt.new_wall_budget_secs,
                    "total_breakthrough_extensions": bt.total_breakthrough_extensions,
                })
                .to_string();
                emit_m14_ledger_log(
                    parent.as_ref(),
                    &ctx.agent_id,
                    "m14_breakthrough_focus",
                    format!(
                        "breakthrough continuation at step {}: {} -> {} (step_budget={} [+{}], wall={}s [+{}s], ext=#{})",
                        bt.step,
                        bt.previous_gear.as_str(),
                        bt.new_gear.as_str(),
                        bt.new_step_budget,
                        bt.added_steps,
                        bt.new_wall_budget_secs,
                        bt.added_wall_secs,
                        bt.total_breakthrough_extensions,
                    ),
                    vec![diag],
                )
                .await;
            }
            let obs = ToolStepObservation::from_call_and_output(
                step_now,
                &tool_name,
                &args_for_activity,
                exit_code,
                out.is_error,
                &out.content,
                step_ledger_delta,
            );
            let _ = ctrl.record_tool_activity(obs);
            let act_snap = ctrl.activity_snapshot();
            loop_stall_steps = act_snap.loop_stall_steps;
            zero_variance_streak = act_snap.homogeneous_non_delta_streak;
            if (loop_stall_steps >= 2 || zero_variance_streak >= 3)
                && let Some(hook) = &self.live_sink
                && let (Some(reg), Some(sid)) = (&hook.steering_registry, hook.slot_id.as_deref())
            {
                let dedup = format!("spin:{sid}");
                let body = format!(
                    "Repeated low-variance actions detected (loop_stall={loop_stall_steps}, zero_variance_streak={zero_variance_streak}). Pivot strategy, test an orthogonal hypothesis, or wrap up cleanly with verified findings."
                );
                let _ = reg
                    .steer_slot(sid, SteeringReason::LocalSpinWarning, &dedup, &body)
                    .await;
            }
        }
        self.imprint_bridge.on_tool_completed(
            &ctx.session_id,
            call_id.as_str(),
            &tool_name,
            &args_for_activity,
            &out,
            step_ledger_delta,
            loop_stall_steps,
            zero_variance_streak,
        );
        if let Some(parent) = &self.parent_session {
            let mut summary_out = out.clone();
            summary_out.content = clip_probe_output(&out.content, 2_048);
            let _ = parent
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    ExecutorKind::Native,
                    EventPayload::ToolResult {
                        call_id,
                        tool_name,
                        output: summary_out,
                        duration_ms: started.elapsed().as_millis() as u64,
                    },
                ))
                .await;
        }
        Ok(out)
    }

    async fn on_stop(
        &self,
        _ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if stop_ctx.stop_retry_count > 0 || self.expected_json == ProbeExpectedJson::None {
            return Ok(HookDecision::Continue);
        }
        let raw = stop_ctx.last_response.as_deref().unwrap_or("");
        let valid = match self.expected_json {
            ProbeExpectedJson::None => true,
            ProbeExpectedJson::ProbeVerdict => has_valid_probe_verdict_json(raw),
            ProbeExpectedJson::AnyJsonObject => has_valid_json_object(raw),
        };
        if valid {
            return Ok(HookDecision::Continue);
        }
        Ok(HookDecision::Retry {
            feedback: format!(
                "[FORMAT RECOVERY] Your previous reply did not contain a valid structured JSON object. Do NOT call any tools; reply immediately with ONLY the required JSON object summarizing your findings.\n{}",
                self.wrap_up_prompt
            ),
        })
    }
}

#[cfg(test)]
#[path = "frontier_pump_slice_tests.rs"]
mod tests;
