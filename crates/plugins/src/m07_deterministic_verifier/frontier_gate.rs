//! Universal-coverage ($\forall$) stop gate and breakthrough ground-truth audit for `M07`.
//!
//! 1. **Frontier Completeness / Multi-Flag Anti-Early-Stop**:
//!    In `cyber` and `code-audit` scenarios (or whenever `enforce_frontier_completeness` is
//!    enabled), refuses early stop while high-priority (non-decoy, non-circuit-broken)
//!    `Uncovered + ReopenCandidate + InProgress + EnvError > 0`, or while `target_flags > 0`
//!    have not all been verified on the blackboard — provided session budget has not hit its limit.
//! 2. **Pivot & Evidence Ground-Truth Verification**:
//!    When the assistant claims a breakthrough, exploit, pivot, or flag capture, verifies:
//!    - Any referenced `mux_session` is still genuinely alive (not killed/exited).
//!    - Persisted `bb_write` / deliverable / fact evidence exists on the blackboard.
//!    - The latest execution `ToolResult` had real `exit_code == 0` (not errored/timed out).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use qioqio_core::{
    BlackboardLayer, BlackboardQuery, CoreResult, EventPayload, PluginContext, StopContext,
    ToolCallId,
};
use qioqio_tools::MuxSessionManager;
use serde_json::Value;

use crate::m04_state_blackboard::deliverables::load_deliverables;
use crate::m04_state_blackboard::types::DeliverableStatus;
use crate::m14_frontier_ledger::ledger::count_verified_deliverables;
use crate::m14_frontier_ledger::matrix::FrontierMatrix;

use super::types::DeterministicVerifierOptions;

pub type MuxLivenessChecker = Arc<dyn Fn(&str) -> bool + Send + Sync>;

fn scenario_from_ctx(ctx: &PluginContext) -> Option<String> {
    ctx.metadata
        .get("scenario")
        .or_else(|| ctx.metadata.get("scenario_id"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
}

fn is_frontier_gated_scenario(scenario: Option<&str>) -> bool {
    matches!(
        scenario,
        Some("cyber" | "code-audit" | "pentest-ctf" | "ctf" | "pentest")
    )
}

pub(crate) fn budget_reached_salvage_or_limit(
    limits: &qioqio_core::BudgetLimits,
    usage: &qioqio_core::BudgetUsage,
    wall_yield_pct: u8,
    token_yield_pct: u8,
) -> bool {
    let wall_pct = u64::from(wall_yield_pct.clamp(1, 100));
    let token_pct = u64::from(token_yield_pct.clamp(1, 100));
    let steps_hit = limits.max_steps > 0 && usage.steps >= limits.max_steps;
    let tokens_hit = limits.max_tokens > 0
        && usage.total_tokens.saturating_mul(100) >= limits.max_tokens.saturating_mul(token_pct);
    let wall_hit = limits.max_wall_secs > 0
        && usage.elapsed_secs.saturating_mul(100) >= limits.max_wall_secs.saturating_mul(wall_pct);
    steps_hit || tokens_hit || wall_hit
}

pub(crate) async fn is_session_budget_exhausted(ctx: &PluginContext) -> bool {
    is_session_budget_exhausted_with_options(ctx, &DeterministicVerifierOptions::default()).await
}

pub(crate) async fn is_session_budget_exhausted_with_options(
    ctx: &PluginContext,
    options: &DeterministicVerifierOptions,
) -> bool {
    let limits = ctx.session.budget_limits().await;
    let usage = ctx.session.budget_usage().await;
    budget_reached_salvage_or_limit(
        &limits,
        &usage,
        options.wall_budget_yield_pct,
        options.token_budget_yield_pct,
    )
}

pub(crate) async fn is_target_flags_satisfied(
    ctx: &PluginContext,
    options: &DeterministicVerifierOptions,
) -> CoreResult<bool> {
    let target_flags = options.target_flags.max(
        ctx.metadata
            .get("target_flags")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
    );
    if target_flags == 0 {
        return Ok(false);
    }
    let deliverables = load_deliverables(ctx.blackboard.as_ref()).await?;
    let m04_count = deliverables
        .iter()
        .filter(|d| {
            d.status == DeliverableStatus::Verified
                && (d.kind.eq_ignore_ascii_case("flag")
                    || d.name.to_ascii_lowercase().contains("flag"))
        })
        .count();
    let m14_count = count_verified_deliverables(ctx.blackboard.as_ref()).await?;
    Ok(m04_count.max(m14_count) >= target_flags)
}

/// Evaluates $\forall$-coverage frontier completeness and multi-stage flag goals.
/// Returns `Ok(Some(feedback))` when stop MUST be blocked, `Ok(None)` when stop may proceed.
pub async fn evaluate_frontier_completeness(
    ctx: &PluginContext,
    options: &DeterministicVerifierOptions,
) -> CoreResult<Option<String>> {
    let scenario = scenario_from_ctx(ctx);
    let active = options.enforce_frontier_completeness
        || is_frontier_gated_scenario(scenario.as_deref());
    if !active {
        return Ok(None);
    }

    if is_session_budget_exhausted_with_options(ctx, options).await {
        return Ok(None);
    }

    let target_flags = options.target_flags.max(
        ctx.metadata
            .get("target_flags")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
    );
    let verified_flags = if target_flags > 0 {
        let deliverables = load_deliverables(ctx.blackboard.as_ref()).await?;
        let count = deliverables
            .iter()
            .filter(|d| {
                d.status == DeliverableStatus::Verified
                    && (d.kind.eq_ignore_ascii_case("flag")
                        || d.name.to_ascii_lowercase().contains("flag"))
            })
            .count()
            .max(count_verified_deliverables(ctx.blackboard.as_ref()).await?);
        // Once all required flags are verified on the blackboard, short-circuit stop
        // instead of forcing exhaustive sweeps of remaining FrontierMatrix cells.
        if count >= target_flags {
            return Ok(None);
        }
        count
    } else {
        0
    };

    let remaining = FrontierMatrix::high_priority_remaining(ctx.blackboard.as_ref()).await?;
    if !remaining.is_empty() {
        let preview: Vec<String> = remaining
            .iter()
            .take(5)
            .map(|c| format!("({}, {}) [{:?}]", c.surface_key, c.dimension, c.state))
            .collect();
        return Ok(Some(format!(
            "FrontierMatrix still has {} high-priority uncovered/reopenable cell(s) (non-decoy, non-circuit-broken): {}. Continue driving `pump_frontier_wave` before stopping.",
            remaining.len(),
            preview.join("; ")
        )));
    }

    let summary = FrontierMatrix::summary(ctx.blackboard.as_ref()).await?;
    let expandable = FrontierMatrix::expandable_scoped_remaining(ctx.blackboard.as_ref()).await?;
    let goal_reached = if target_flags > 0 {
        verified_flags >= target_flags
    } else {
        summary.verified > 0
    };

    if !goal_reached && !expandable.is_empty() {
        let preview: Vec<String> = expandable
            .iter()
            .take(5)
            .map(|c| {
                format!(
                    "({}, {}) [streak={}]",
                    c.surface_key, c.dimension, c.zero_gain_streak
                )
            })
            .collect();
        if target_flags > 0 {
            return Ok(Some(format!(
                "Multi-stage flag goal incomplete: {verified_flags}/{target_flags} verified flags recorded on blackboard. Phase 1 breadth is cleared and {} expandable ScopedTried cell(s) remain for Phase 2 deepening ({}). Continue `pump_frontier_wave` with non-overlapping scopes before stopping.",
                expandable.len(),
                preview.join("; ")
            )));
        }
        return Ok(Some(format!(
            "Phase 1 breadth is cleared without a verified breakthrough, and {} expandable ScopedTried cell(s) remain for Phase 2 deepening ({}). Continue `pump_frontier_wave` with non-overlapping scopes before stopping.",
            expandable.len(),
            preview.join("; ")
        )));
    }

    if summary.waiting_prerequisite > 0
        && (!expandable.is_empty() || summary.uncovered > 0 || summary.reopen_candidates > 0)
    {
        return Ok(Some(format!(
            "FrontierMatrix still has {} cell(s) waiting on prerequisites while upstream dispatchable/expandable cells remain. Continue probing upstream surfaces to unlock waiting cells before stopping.",
            summary.waiting_prerequisite
        )));
    }

    // Phase 2 convergence: once all expandable ScopedTried cells exhaust their expansion cap
    // with zero new clues and no uncovered/reopenable cells remain, allow clean stop instead
    // of spinning indefinitely.
    if summary.scoped_tried > 0 && summary.circuit_broken > 0 && expandable.is_empty() {
        return Ok(None);
    }

    if target_flags > 0 && verified_flags < target_flags {
        return Ok(Some(format!(
            "Multi-stage flag goal incomplete: {verified_flags}/{target_flags} verified flags recorded on blackboard. Continue `pump_frontier_wave` and verify remaining flags before stopping."
        )));
    }

    Ok(None)
}

/// Detects generic execution-success / completion claims that should be audited against ground-truth
/// session liveness, blackboard persistence, and the latest execution step's exit code.
/// Uses domain-agnostic outcome verbs only (zero CTF/security-specific wordlists).
pub fn claims_breakthrough_complete(text: &str) -> bool {
    const CLAIM_PHRASES: &[&str] = &[
        "breakthrough complete",
        "succeeded",
        "captured",
        "established",
        "active in",
        "session active",
        "突破完成",
        "执行成功",
        "已建立",
    ];
    const NEGATIONS: &[&str] = &[
        "not yet",
        "failed",
        "unable to",
        "could not",
        "did not",
        "未获取",
        "失败",
        "尚未",
    ];

    let lower = text.to_ascii_lowercase();
    for clause in lower.split(['.', '!', '?', '\n', ';', '。', '！', '？', '；']) {
        let trimmed = clause.trim();
        if trimmed.is_empty() {
            continue;
        }
        if CLAIM_PHRASES.iter().any(|p| trimmed.contains(p))
            && !NEGATIONS.iter().any(|n| trimmed.contains(n))
        {
            return true;
        }
    }
    false
}

/// Audits breakthrough/pivot completion claims against ground-truth `mux_session` liveness,
/// persisted `bb_write` records, and the real `exit_code` of the latest execution step.
pub async fn audit_breakthrough_claims(
    ctx: &PluginContext,
    stop_ctx: &StopContext,
    mux_liveness: Option<&MuxLivenessChecker>,
) -> CoreResult<Option<String>> {
    audit_breakthrough_claims_with_mux(ctx, stop_ctx, mux_liveness, None).await
}

/// Same as [`audit_breakthrough_claims`], additionally checking live `MuxSessionManager`
/// session liveness asynchronously when available.
pub async fn audit_breakthrough_claims_with_mux(
    ctx: &PluginContext,
    stop_ctx: &StopContext,
    mux_liveness: Option<&MuxLivenessChecker>,
    mux_manager: Option<&Arc<MuxSessionManager>>,
) -> CoreResult<Option<String>> {
    let Some(last_resp) = &stop_ctx.last_response else {
        return Ok(None);
    };
    if !claims_breakthrough_complete(last_resp) {
        return Ok(None);
    }

    let head_id = match &stop_ctx.last_head_event_id {
        Some(id) => Some(id.clone()),
        None => ctx.event_log.head().await?,
    };
    let lineage = match head_id {
        Some(id) => ctx.event_log.lineage(&id).await?,
        None => Vec::new(),
    };

    const BLACKBOARD_EVIDENCE_TOOLS: &[&str] = &[
        "bb_write",
        "bb_record_fact",
        "bb_record_deliverable",
        "frontier_record_evidence",
        "frontier_record_result",
        "frontier_upsert",
    ];

    let mut tool_calls: BTreeMap<ToolCallId, (String, Value)> = BTreeMap::new();
    let mut alive_mux_sessions: BTreeSet<String> = BTreeSet::new();
    let mut killed_mux_sessions: BTreeSet<String> = BTreeSet::new();
    let mut saw_model_request = false;
    let mut saw_bb_evidence_tool_mounted = false;
    let mut saw_bb_write = false;
    let mut last_exec_outcome: Option<(String, bool, Option<i32>, bool)> = None;

    for env in &lineage {
        match &env.payload {
            EventPayload::ModelRequest { visible_tools, .. } => {
                saw_model_request = true;
                if visible_tools
                    .iter()
                    .any(|t| BLACKBOARD_EVIDENCE_TOOLS.contains(&t.as_str()))
                {
                    saw_bb_evidence_tool_mounted = true;
                }
            }
            EventPayload::BlackboardMutation { .. } => {
                saw_bb_write = true;
            }
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                tool_calls.insert(call_id.clone(), (tool_name.clone(), arguments.clone()));
            }
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                if BLACKBOARD_EVIDENCE_TOOLS.contains(&tool_name.as_str()) && !output.is_error {
                    saw_bb_write = true;
                }

                if tool_name == "mux_session"
                    && let Some((_, args)) = tool_calls.get(call_id)
                {
                    let action = args
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let sid = args
                        .get("session_id")
                        .or_else(|| args.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(session_name) = sid {
                        match action {
                            "new-session" | "new_session" | "create" if !output.is_error => {
                                killed_mux_sessions.remove(session_name);
                                alive_mux_sessions.insert(session_name.to_owned());
                            }
                            "kill-session" | "kill_session" | "kill" => {
                                alive_mux_sessions.remove(session_name);
                                killed_mux_sessions.insert(session_name.to_owned());
                            }
                            _ => {}
                        }
                    }
                }

                if matches!(
                    tool_name.as_str(),
                    "bash_pty" | "mux_session" | "deterministic_verify"
                ) {
                    let exit_code = output
                        .metadata
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok());
                    let timed_out = output
                        .metadata
                        .get("timed_out")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    last_exec_outcome =
                        Some((tool_name.clone(), output.is_error, exit_code, timed_out));
                }
            }
            _ => {}
        }
    }

    // 1. Check referenced named mux_session liveness.
    for killed in &killed_mux_sessions {
        if last_resp.contains(killed) {
            return Ok(Some(format!(
                "Breakthrough claim references mux_session '{killed}', but event lineage shows it was already killed/terminated."
            )));
        }
    }
    if let Some(checker) = mux_liveness {
        for sid in &alive_mux_sessions {
            if last_resp.contains(sid) && !checker(sid) {
                return Ok(Some(format!(
                    "Breakthrough claim references mux_session '{sid}', but live liveness check reports the session is no longer alive."
                )));
            }
        }
    }
    if let Some(mgr) = mux_manager {
        let referenced: Vec<&String> = alive_mux_sessions
            .iter()
            .filter(|sid| last_resp.contains(sid.as_str()))
            .collect();
        if !referenced.is_empty()
            && let Ok(sessions) = mgr.list_sessions().await
        {
            for sid in referenced {
                let is_alive = sessions.iter().any(|s| s.id == *sid && s.alive);
                if !is_alive {
                    return Ok(Some(format!(
                        "Breakthrough claim references mux_session '{sid}', but live MuxSessionManager reports the session is no longer alive."
                    )));
                }
            }
        }
    }

    // 2. Check persisted blackboard record (`bb_write` / `Core` or `Working` facts/deliverables),
    //    but ONLY when the session actually has blackboard/frontier write tools mounted (or no
    //    `ModelRequest` visibility snapshot exists in synthetic lineages). Sessions without any
    //    blackboard write tools (e.g. orchestrator profiles using external MCP control planes)
    //    must not be deadlocked on a tool they cannot call.
    let require_bb_persistence = !saw_model_request || saw_bb_evidence_tool_mounted;
    if require_bb_persistence && !saw_bb_write {
        let persisted = ctx
            .blackboard
            .list(BlackboardQuery {
                layer: Some(BlackboardLayer::Core),
                kind: None,
                prefix: None,
                top_k: 4,
            })
            .await?;
        if persisted.is_empty() {
            return Ok(Some(
                "Breakthrough claim cannot be accepted without persisted blackboard evidence (`bb_write` / `bb_record_deliverable` / `bb_record_fact`)."
                    .to_owned(),
            ));
        }
    }

    // 3. Check latest execution step's real `exit_code`.
    if let Some((tool_name, is_err, exit_code, timed_out)) = last_exec_outcome {
        if timed_out {
            return Ok(Some(format!(
                "Breakthrough claim rejected: latest execution step '{tool_name}' timed out."
            )));
        }
        if is_err || exit_code.is_some_and(|c| c != 0) {
            return Ok(Some(format!(
                "Breakthrough claim rejected: latest execution step '{tool_name}' failed (exit_code={exit_code:?}, is_error={is_err})."
            )));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use chrono::Utc;
    use qioqio_core::{
        AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardStore, BudgetLimits,
        DefaultSessionState, EventLog, ExecutorKind, InMemoryBlackboardStore, InMemoryEventLog,
        SessionId, SessionState,
    };
    use serde_json::json;

    use crate::m04_state_blackboard::types::{DELIVERABLE_KEY_PREFIX, DeliverableRecord};

    #[tokio::test]
    async fn target_flags_short_circuits_before_remaining_frontier_cells() {
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let author = AgentId::from_string("worker");
        FrontierMatrix::register_surface(bb.as_ref(), "/admin", &["auth:admin"], 1.0, false, &author)
            .await
            .unwrap();

        let mut metadata = BTreeMap::new();
        metadata.insert("scenario_id".to_owned(), json!("cyber"));
        let ctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: author.clone(),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session,
            event_log: log,
            blackboard: Arc::clone(&bb),
            sandbox: None,
            sandbox_handle: None,
            metadata,
        };
        let opts = DeterministicVerifierOptions::default()
            .with_enforce_frontier_completeness(true)
            .with_target_flags(2);

        let write_flag = |idx: usize| {
            let rec = DeliverableRecord {
                id: format!("flag-{idx}"),
                name: format!("flag_{idx}"),
                kind: "flag".to_owned(),
                value: format!("flag{{verified_{idx}}}"),
                value_hash: format!("h{idx}"),
                evidence_event_id: None,
                from_facts: Vec::new(),
                status: DeliverableStatus::Verified,
                verifier: Some("test".to_owned()),
                verification_detail: None,
                author: author.clone(),
                recorded_at: Utc::now(),
                verified_at: Some(Utc::now()),
            };
            BlackboardEntry::new(
                format!("{DELIVERABLE_KEY_PREFIX}flag-{idx}"),
                BlackboardLayer::Core,
                BlackboardEntryKind::Finding,
                serde_json::to_value(rec).unwrap(),
                author.clone(),
            )
        };

        // Only 1/2 flags verified while frontier still has uncovered cells -> blocked.
        bb.write(write_flag(1)).await.unwrap();
        let blocked = evaluate_frontier_completeness(&ctx, &opts).await.unwrap();
        assert!(
            blocked.as_deref().is_some_and(|m| m.contains("pump_frontier_wave")),
            "expected frontier block with 1/2 flags, got {blocked:?}"
        );

        // 2/2 flags verified -> short-circuit allow stop despite uncovered frontier cells.
        bb.write(write_flag(2)).await.unwrap();
        let allowed = evaluate_frontier_completeness(&ctx, &opts).await.unwrap();
        assert!(
            allowed.is_none(),
            "expected early-stop pass once 2/2 flags verified, got {allowed:?}"
        );
    }

    #[test]
    fn wall_budget_yields_using_configurable_scenario_factors() {
        let limits = qioqio_core::BudgetLimits {
            max_steps: 128,
            max_tokens: 5_000_000,
            max_wall_secs: 1200,
        };
        let active = qioqio_core::BudgetUsage {
            steps: 12,
            total_tokens: 500_000,
            elapsed_secs: 959, // 79.9%
        };
        assert!(!budget_reached_salvage_or_limit(&limits, &active, 80, 95));

        let salvage = qioqio_core::BudgetUsage {
            steps: 13,
            total_tokens: 600_000,
            elapsed_secs: 960, // 80.0%
        };
        assert!(budget_reached_salvage_or_limit(&limits, &salvage, 80, 95));
        // Custom factor: e.g. 90% wall yield keeps exploring at 80%.
        assert!(!budget_reached_salvage_or_limit(&limits, &salvage, 90, 95));
        // Custom token yield factor: e.g. 10% yields at 600k/5M (12%).
        assert!(budget_reached_salvage_or_limit(&limits, &salvage, 95, 10));
    }

    #[tokio::test]
    async fn breakthrough_audit_skips_blackboard_gate_when_no_bb_write_tool_mounted() {
        let make_ctx = |visible_tools: Vec<String>| async move {
            let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
            let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
            let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                Arc::clone(&log),
                BudgetLimits::default(),
                Vec::new(),
            ));
            let agent = AgentId::from_string("commander");
            let env = qioqio_core::EventEnvelope::new(
                None,
                agent.clone(),
                ExecutorKind::Native,
                EventPayload::ModelRequest {
                    model: "test-model".to_owned(),
                    static_prefix_hash: "h".to_owned(),
                    message_count: 1,
                    visible_tools,
                    reasoning_effort: None,
                },
            );
            let head_id = env.id.clone();
            log.append(env).await.unwrap();
            let ctx = PluginContext {
                session_id: session.session_id().clone(),
                agent_id: agent,
                executor_kind: ExecutorKind::Native,
                workspace_root: PathBuf::from("."),
                work_dir: PathBuf::from("."),
                session,
                event_log: log,
                blackboard: bb,
                sandbox: None,
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            };
            let stop_ctx = StopContext {
                stop_retry_count: 0,
                max_stop_retries: 3,
                last_response: Some("Summary: 4/6 items captured and closed cleanly.".to_owned()),
                last_head_event_id: Some(head_id),
                work_dir: PathBuf::from("."),
                diagnostics: Vec::new(),
            };
            (ctx, stop_ctx)
        };

        // No blackboard/frontier write tools mounted -> do not reject stop on missing bb_write.
        let (ctx_no_bb, stop_no_bb) = make_ctx(vec![
            "campaign_status".to_owned(),
            "wait_subagent".to_owned(),
            "bash_pty".to_owned(),
        ])
        .await;
        let res_no_bb = audit_breakthrough_claims(&ctx_no_bb, &stop_no_bb, None)
            .await
            .unwrap();
        assert!(
            res_no_bb.is_none(),
            "must allow clean stop when no blackboard write tool is mounted, got {res_no_bb:?}"
        );

        // Blackboard write tool IS mounted but never written -> still enforce persistence gate.
        let (ctx_with_bb, stop_with_bb) =
            make_ctx(vec!["bb_write".to_owned(), "bash_pty".to_owned()]).await;
        let res_with_bb = audit_breakthrough_claims(&ctx_with_bb, &stop_with_bb, None)
            .await
            .unwrap();
        assert!(
            res_with_bb
                .as_deref()
                .is_some_and(|m| m.contains("persisted blackboard evidence")),
            "must still require blackboard persistence when bb_write is mounted, got {res_with_bb:?}"
        );
    }
}
