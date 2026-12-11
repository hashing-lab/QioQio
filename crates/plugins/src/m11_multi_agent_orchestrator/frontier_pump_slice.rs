//! Stateless `<frontier_probe_slice>` prompt rendering, verdict parsing, and
//! evidence resolution helpers for `M11::FrontierPump` backed by `M14`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, Durability, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    HarnessPlugin, HookDecision, ModelHookContext, PluginContext, PluginMetadata, SessionState,
    StopContext, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m14_frontier_ledger::governance::AssetLeaseRecord;
use crate::m14_frontier_ledger::ledger::{EvidenceKind, ProtocolInvariant, ReopenScope};
use crate::m14_frontier_ledger::matrix::{FrontierCell, FrontierCellState, FrontierUpdateKind};
use crate::m14_frontier_ledger::policy::{
    FrontierWavePhase, ProbeDisposition, ScopeDescriptor, cell_tried_scope_keys,
};

pub const MAX_PROBE_SLICE_CHARS: usize = 3_600;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_path: Option<String>,
    #[serde(default)]
    pub reopen_scope: ReopenScope,
    #[serde(default)]
    pub is_credential_or_pivot: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeInvariantInput {
    pub key: String,
    pub rule: String,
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
    pub differential_signal: bool,
    #[serde(default)]
    pub discovered_new_surfaces: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expandable: Option<bool>,
    #[serde(default)]
    pub summary: String,
}

/// Renders the stateless ~1k-token `<frontier_probe_slice>` dynamic work order for a single
/// `(surface_key, dimension)` probe without leaking global history or parent turns.
pub fn render_probe_slice_prompt(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_facts(cell, active_assets, &[], iron_rules, max_steps)
}

pub fn render_probe_slice_prompt_with_facts(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_budget(
        cell,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        MAX_PROBE_SLICE_CHARS,
    )
}

pub fn render_probe_slice_prompt_with_budget(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_for_phase(
        cell,
        FrontierWavePhase::BreadthFirst,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_for_phase(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_with_invariants(
        cell,
        phase,
        &[],
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
    )
}

/// Renders the zero-free-text `<frontier_probe_slice>` injecting verified global
/// [`ProtocolInvariant`] rules, `already_tried_scopes`, active assets, and objective evidence.
#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_with_invariants(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    invariants: &[ProtocolInvariant],
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_with_workdir(
        cell,
        phase,
        invariants,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
        None,
    )
}

/// Same as [`render_probe_slice_prompt_with_invariants`] while optionally injecting the exact
/// execution `work_dir` so cold workers never guess non-existent directories or waste step 1.
#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_with_workdir(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    invariants: &[ProtocolInvariant],
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
    work_dir: Option<&std::path::Path>,
) -> String {
    let mut lines = Vec::new();
    lines.push("<frontier_probe_slice>".to_owned());
    lines.push(format!("surface_key: {}", cell.surface_key));
    lines.push(format!("dimension: {}", cell.dimension));
    lines.push(format!("wave_phase: {}", phase.as_str()));
    if max_steps == 0 {
        lines.push("max_steps: unlimited (bounded by wall-clock soft wrap-up)".to_owned());
    } else {
        lines.push(format!("max_steps: {max_steps}"));
    }
    if let Some(dir) = work_dir {
        lines.push(format!(
            "work_dir: {} (use this exact cwd for bash_pty/mux_session; do not invent /workspace)",
            dir.display()
        ));
    }

    let reopen_reason = match &cell.state {
        FrontierCellState::ReopenCandidate { reason, .. } => Some(reason.as_str()),
        _ => cell.reopen_reason.as_deref(),
    };
    if let Some(reason) = reopen_reason {
        lines.push(format!("reopen_reason: {reason}"));
    }

    if !invariants.is_empty() {
        lines.push("protocol_invariants (verified target constraints):".to_owned());
        for inv in invariants.iter().take(10) {
            lines.push(format!("  - {}: {}", inv.key, inv.rule));
        }
    }

    if !cell.tried_scopes.is_empty() {
        lines.push("already_tried_scopes (NEVER repeat any listed scope_key):".to_owned());
        for rec in cell.tried_scopes.iter().take(8) {
            lines.push(format!(
                "  - {} (evidence_event_id={})",
                rec.scope_key, rec.evidence_event_id
            ));
        }
    } else {
        let fallback_scopes = cell_tried_scope_keys(cell);
        if !fallback_scopes.is_empty() {
            lines.push(format!(
                "prior_scopes_tested: {}",
                fallback_scopes.join(", ")
            ));
        }
    }

    if !active_assets.is_empty() {
        lines.push("active_assets:".to_owned());
        for asset in active_assets.iter().take(8) {
            lines.push(format!(
                "  - [{}] {} ({})",
                asset.kind, asset.id, asset.handle
            ));
        }
    } else {
        lines.push("active_assets: none".to_owned());
    }
    if !core_facts.is_empty() {
        lines.push("verified_evidence:".to_owned());
        for fact in core_facts.iter().take(6) {
            lines.push(format!("  - {fact}"));
        }
    }
    if !iron_rules.is_empty() {
        lines.push("iron_rules:".to_owned());
        for rule in iron_rules.iter().take(6) {
            lines.push(format!("  - {rule}"));
        }
    }

    let scope_rule = if phase == FrontierWavePhase::DeepeningRecall {
        "Phase 2 deepening: select a strictly distinct non-overlapping scope from already_tried_scopes. "
    } else {
        ""
    };
    lines.push(format!(
        "instructions: {scope_rule}Apply every protocol_invariant. Test ONLY this single (surface_key, dimension) slice within budget. Append newly discovered surfaces to $QIOQIO_FRONTIER_SINK as JSONL if available. NEVER return hard_closed when only a bounded subset was sampled or when a shallow format/gateway error occurred; return scoped_tried with a concrete scope_key. Use kind=\"verified_fact\" for observations/artifacts, \"interesting_primitive\" for actionable leads, and \"deliverable\" ONLY when outcome=\"verified\" and a final mission deliverable is proven. Record ONLY observed technical target mechanics in new_invariants (NEVER restate scope or safety policies). Set \"reopen_scope\":\"cross_surface\" ONLY if a new fact unlocks sibling surfaces; leave omitted/\"none\" for ordinary observations. Return ONLY a JSON object: {{\"outcome\":\"verified|hard_closed|scoped_tried|env_error\",\"scope\":\"<concrete_scope_key>\",\"differential_signal\":false,\"discovered_new_surfaces\":false,\"evidence_event_id\":\"<optional>\",\"new_facts\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"value\":...,\"spill_path\":\"<optional>\",\"reopen_scope\":\"none|target|cross_surface\"}}],\"new_invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\"}}],\"summary\":\"<concise>\"}}."
    ));
    lines.push("</frontier_probe_slice>".to_owned());

    let joined = lines.join("\n");
    let slice_cap = max_slice_chars.max(256);
    if joined.len() <= slice_cap {
        joined
    } else {
        let mut end = slice_cap;
        while end > 0 && !joined.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n</frontier_probe_slice>", &joined[..end])
    }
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

/// Returns `true` iff `raw` contains a valid JSON object deserializing into [`ProbeVerdict`].
pub fn has_valid_probe_verdict_json(raw: &str) -> bool {
    extract_json_object(raw)
        .and_then(|slice| serde_json::from_str::<ProbeVerdict>(slice).ok())
        .is_some()
}

/// Returns `true` iff `raw` contains any syntactically valid JSON object (`{...}`).
pub fn has_valid_json_object(raw: &str) -> bool {
    extract_json_object(raw)
        .and_then(|slice| serde_json::from_str::<serde_json::Map<String, Value>>(slice).ok())
        .is_some()
}

/// Parses a structured `ProbeVerdict` from a stateless probe's final text output.
pub fn parse_probe_verdict(raw: &str) -> ProbeVerdict {
    if let Some(slice) = extract_json_object(raw)
        && let Ok(parsed) = serde_json::from_str::<ProbeVerdict>(slice)
    {
        return parsed;
    }
    let lower = raw.to_ascii_lowercase();
    let outcome = if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("econnrefused")
        || lower.contains("connection reset")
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
        differential_signal: false,
        discovered_new_surfaces: false,
        expandable: None,
        summary: raw.trim().chars().take(240).collect(),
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
    tool_step_budget: Option<usize>,
    wrap_up_prompt: String,
    parent_session: Option<Arc<dyn SessionState>>,
    current_step: AtomicUsize,
    started_at: Instant,
    soft_wrap_after: Option<Duration>,
    expected_json: ProbeExpectedJson,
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
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Guarantees structured JSON wrap-up before step or wall-clock budget cutoff and streams compact tool progress to the parent session.".to_owned(),
            },
            tool_step_budget: (tool_step_budget > 0).then_some(tool_step_budget),
            wrap_up_prompt: wrap_up_prompt.into(),
            parent_session,
            current_step: AtomicUsize::new(0),
            started_at: Instant::now(),
            soft_wrap_after: None,
            expected_json: ProbeExpectedJson::None,
        }
    }

    /// Triggers wrap-up gracefully once wall-clock elapsed time reaches `after`, leaving
    /// headroom for the model to emit its structured JSON summary before the hard timeout.
    pub fn with_soft_wrap_after(mut self, after: Duration) -> Self {
        self.soft_wrap_after = Some(after);
        self
    }

    /// Enforces a single warm-cache `on_stop` JSON recovery retry if the worker exits early
    /// with prose instead of the required structured JSON payload.
    pub fn with_expected_json(mut self, expected: ProbeExpectedJson) -> Self {
        self.expected_json = expected;
        self
    }

    fn should_wrap_up(&self, step: usize) -> bool {
        self.tool_step_budget.is_some_and(|cap| step >= cap)
            || self
                .soft_wrap_after
                .is_some_and(|limit| self.started_at.elapsed() >= limit)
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

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.current_step.store(model_ctx.step, Ordering::SeqCst);
        if self.should_wrap_up(model_ctx.step) {
            model_ctx
                .messages
                .push(ChatMessage::user(self.wrap_up_prompt.clone()));
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if self.should_wrap_up(self.current_step.load(Ordering::SeqCst)) {
            return Ok(ToolOutput::err(
                "[FINAL WRAP-UP STEP] Tool execution is closed for this probe slice. Do NOT call any more tools; reply immediately with ONLY the required JSON object summarizing all findings above.",
            ));
        }
        let call_id = call.call_id.clone();
        let tool_name = call.name.clone();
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
        let out = next.call(call).await?;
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
mod tests {
    use std::path::PathBuf;
    use qioqio_core::{
        AgentId, BudgetLimits, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog,
        SessionId,
    };
    use super::*;

    fn test_plugin_ctx() -> PluginContext {
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::new();
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        PluginContext {
            session_id: sid,
            agent_id: AgentId::from_string("probe"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("/tmp"),
            work_dir: PathBuf::from("/tmp"),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: Default::default(),
        }
    }

    #[tokio::test]
    async fn probe_guard_on_stop_retries_once_on_early_prose_only() {
        let guard = ProbeRuntimeGuardPlugin::new(12, "wrap-json", None)
            .with_expected_json(ProbeExpectedJson::ProbeVerdict);
        let ctx = test_plugin_ctx();

        let prose_stop = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 1,
            last_response: Some("Slice complete — all findings saved to file.".to_owned()),
            last_head_event_id: None,
            work_dir: PathBuf::from("/tmp"),
            diagnostics: Vec::new(),
        };
        assert!(matches!(
            guard.on_stop(&ctx, &prose_stop).await.unwrap(),
            HookDecision::Retry { .. }
        ));

        let second_stop = StopContext {
            stop_retry_count: 1,
            ..prose_stop.clone()
        };
        assert!(matches!(
            guard.on_stop(&ctx, &second_stop).await.unwrap(),
            HookDecision::Continue
        ));

        let json_stop = StopContext {
            last_response: Some(r#"{"outcome":"verified","summary":"ok"}"#.to_owned()),
            ..prose_stop
        };
        assert!(matches!(
            guard.on_stop(&ctx, &json_stop).await.unwrap(),
            HookDecision::Continue
        ));
    }
}
