//! External & ACP subagent runner with persistent-session hard steering (zero MCP).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorKind, InMemoryEventLog,
    RunTermination, SessionId, SessionState, SessionStatus, TaskId, ToolContext,
};
use qioqio_tools::{SubagentOutcome, SubagentRequest};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::m08_clean_critic::CitationVerifier;

use super::super::comm::{AcpSubagentSessionBridge, LiveSubagentTransport};
use super::runner::{
    OrchestratorSubagentDelegate, collect_evidence_ids, format_salvaged_summary,
    resolve_subagent_work_dir, salvage_subagent_log, spawn_cancel_bridge,
};

const ACP_HARD_STEER_CANCEL_GRACE: Duration = Duration::from_secs(5);
const MAX_ACP_HARD_STEER_ROUNDS: usize = 16;

impl OrchestratorSubagentDelegate {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_registered_executor(
        &self,
        subagent_id: &str,
        executor: Arc<dyn AgentExecutor>,
        ctx: &ToolContext,
        req: &SubagentRequest,
        sub_budget: BudgetLimits,
    ) -> CoreResult<SubagentOutcome> {
        let is_acp = matches!(executor.kind(), ExecutorKind::Acp { .. })
            || req.executor.trim().starts_with("acp:");
        let allow_message_leader = self.comm_hub.is_subagent_to_leader_enabled();
        let role = req
            .roster_role
            .clone()
            .unwrap_or_else(|| executor.id().to_owned());

        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session_id = SessionId::new();
        let raw_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            session_id.clone(),
            Arc::clone(&log),
            sub_budget,
            Vec::new(),
        ));
        let sub_session: Arc<dyn SessionState> = if is_acp {
            Arc::new(AcpSubagentSessionBridge::new(
                raw_session,
                Arc::clone(&self.comm_hub),
                subagent_id.to_owned(),
                role.clone(),
            ))
        } else {
            raw_session
        };

        let (hard_kill_tx, mut hard_kill_rx) = watch::channel(ctx.is_cancelled());
        let _cancel_bridge = spawn_cancel_bridge(ctx.cancel.clone(), hard_kill_tx.clone());
        let (steer_tx, mut steer_rx) = mpsc::unbounded_channel::<String>();
        let task_preview: String = req.task.chars().take(120).collect();
        self.comm_hub
            .attach_transport(
                subagent_id.to_owned(),
                role.clone(),
                req.executor.clone(),
                task_preview,
                LiveSubagentTransport::AcpHardSteer {
                    steer_tx,
                    cancel_tx: hard_kill_tx,
                },
            )
            .await;

        let (sub_workspace_root, sub_work_dir) = resolve_subagent_work_dir(ctx, req)?;
        let mut env = ctx.env.clone();
        for (k, v) in &req.env {
            env.insert(k.clone(), v.clone());
        }
        if is_acp {
            // Hard steering uses persistent ACP sessions and strictly disables MCP injection.
            env.insert("QIOQIO_ACP_PERSISTENT_SESSION".to_owned(), "1".to_owned());
            env.insert("QIOQIO_ACP_DISABLE_MCP".to_owned(), "1".to_owned());
        }

        let agent_id = AgentId::from_string(format!("subagent-{role}"));
        let initial_prompt = Self::build_scoped_prompt(req, is_acp, allow_message_leader);
        let deadline = (sub_budget.max_wall_secs > 0)
            .then(|| Instant::now() + Duration::from_secs(sub_budget.max_wall_secs));

        let mut current_prompt = initial_prompt;
        let mut is_steering_turn = false;
        let mut total_steps: usize = 0;
        let mut total_tokens: u64 = 0;
        let mut last_head: Option<String> = None;
        let mut final_output = String::new();
        let mut aborted = false;

        for round in 0..=MAX_ACP_HARD_STEER_ROUNDS {
            if *hard_kill_rx.borrow() {
                aborted = true;
                final_output = "Subagent cancelled.".to_owned();
                break;
            }
            let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|r| r.is_zero()) {
                aborted = true;
                final_output = format!(
                    "Subagent executor '{}' timed out after {}s.",
                    executor.id(),
                    sub_budget.max_wall_secs
                );
                break;
            }

            let _ = sub_session.set_status(SessionStatus::Active).await;
            let (turn_cancel_tx, turn_cancel_rx) = watch::channel(false);
            let turn_ctx = ExecutionContext {
                session_id: session_id.clone(),
                agent_id: agent_id.clone(),
                workspace_root: sub_workspace_root.clone(),
                work_dir: sub_work_dir.clone(),
                session: Arc::clone(&sub_session),
                event_log: Arc::clone(&log),
                blackboard: Arc::clone(&self.fallback_blackboard),
                sandbox: ctx.sandbox.clone(),
                sandbox_handle: ctx.sandbox_handle.clone(),
                plugin_manager: None,
                tool_registry: None,
                blackboard_path: None,
                env: env.clone(),
                cancel_rx: Some(turn_cancel_rx),
            };

            let mut metadata = BTreeMap::new();
            if is_acp {
                metadata.insert("persistent_session".to_owned(), json!(true));
                metadata.insert("disable_mcp_injection".to_owned(), json!(true));
            }
            if is_steering_turn {
                metadata.insert("raw_user_prompt".to_owned(), json!(current_prompt.clone()));
                metadata.insert("hard_steer_round".to_owned(), json!(round));
            }

            let task_id = TaskId::new();
            let task = AgentTask {
                task_id: task_id.clone(),
                prompt: current_prompt.clone(),
                role: req
                    .roster_role
                    .clone()
                    .unwrap_or_else(|| "subagent".to_owned()),
                static_system_prefix: self.config.default_static_prefix.clone(),
                model: self.config.default_model.clone(),
                budget: sub_budget,
                metadata,
            };

            let mut exec_fut = std::pin::pin!(executor.execute(task, &turn_ctx));
            let hard_steer_allowed = self.comm_hub.is_leader_to_subagent_enabled();

            enum TurnSelect {
                HardKilled,
                TimedOut,
                Steered(String),
                Finished(CoreResult<qioqio_core::AgentRunOutcome>),
            }

            let selected = tokio::select! {
                biased;
                _ = async {
                    if *hard_kill_rx.borrow() {
                        return;
                    }
                    let _ = hard_kill_rx.changed().await;
                } => TurnSelect::HardKilled,
                _ = async {
                    match remaining {
                        Some(rem) => tokio::time::sleep(rem).await,
                        None => std::future::pending::<()>().await,
                    }
                } => TurnSelect::TimedOut,
                maybe_steer = steer_rx.recv(), if hard_steer_allowed => {
                    match maybe_steer {
                        Some(msg) => TurnSelect::Steered(msg),
                        None => TurnSelect::Finished(exec_fut.as_mut().await),
                    }
                }
                res = &mut exec_fut => TurnSelect::Finished(res),
            };

            match selected {
                TurnSelect::HardKilled => {
                    let _ = turn_cancel_tx.send(true);
                    let _ = executor.cancel(&task_id).await;
                    let _ = tokio::time::timeout(Duration::from_millis(500), &mut exec_fut).await;
                    aborted = true;
                    final_output = "Subagent cancelled.".to_owned();
                    break;
                }
                TurnSelect::TimedOut => {
                    let _ = turn_cancel_tx.send(true);
                    let _ = executor.cancel(&task_id).await;
                    let _ = tokio::time::timeout(Duration::from_millis(500), &mut exec_fut).await;
                    aborted = true;
                    final_output = format!(
                        "Subagent executor '{}' timed out after {}s.",
                        executor.id(),
                        sub_budget.max_wall_secs
                    );
                    break;
                }
                TurnSelect::Steered(first_msg) => {
                    // Hard steering: interrupt the in-flight ACP prompt via cancel, let the
                    // persistent ACP session settle cleanly, then re-prompt on the SAME session.
                    let _ = turn_cancel_tx.send(true);
                    let _ = executor.cancel(&task_id).await;
                    if let Ok(Ok(partial)) =
                        tokio::time::timeout(ACP_HARD_STEER_CANCEL_GRACE, &mut exec_fut).await
                    {
                        total_steps = total_steps.saturating_add(partial.steps);
                        total_tokens = total_tokens.saturating_add(partial.usage.total_tokens());
                    }

                    let mut directives = vec![first_msg];
                    while let Ok(extra) = steer_rx.try_recv() {
                        if !extra.trim().is_empty() {
                            directives.push(extra);
                        }
                    }
                    let combined = directives.join("\n");
                    let _ = sub_session
                        .append_event(EventEnvelope::new(
                            None,
                            agent_id.clone(),
                            executor.kind(),
                            EventPayload::SteeringInject {
                                content: combined.clone(),
                                source: format!("leader->{subagent_id} (hard_steer)"),
                            },
                        ))
                        .await;
                    current_prompt = format!(
                        "[Leader Hard-Steering Directive]\n{combined}\n\nAdjust your current work immediately according to this directive and continue."
                    );
                    is_steering_turn = true;
                    if round == MAX_ACP_HARD_STEER_ROUNDS {
                        aborted = true;
                        final_output = "Subagent exceeded maximum hard-steering rounds.".to_owned();
                        break;
                    }
                }
                TurnSelect::Finished(res) => match res {
                    Ok(out) => {
                        total_steps = total_steps.saturating_add(out.steps);
                        total_tokens = total_tokens.saturating_add(out.usage.total_tokens());
                        if let Some(head) = out.head_event_id {
                            last_head = Some(head.to_string());
                        }
                        final_output = out.final_output;
                        aborted = matches!(
                            out.termination,
                            RunTermination::Cancelled | RunTermination::BudgetExceeded { .. }
                        );

                        // If a steering directive arrived just as this turn completed, run a
                        // follow-up turn on the same persistent session before returning.
                        if !aborted && hard_steer_allowed && let Ok(next_msg) = steer_rx.try_recv()
                        {
                            let mut directives = vec![next_msg];
                            while let Ok(extra) = steer_rx.try_recv() {
                                if !extra.trim().is_empty() {
                                    directives.push(extra);
                                }
                            }
                            let combined = directives.join("\n");
                            current_prompt = format!(
                                "[Leader Hard-Steering Directive]\n{combined}\n\nContinue from your previous state according to this directive."
                            );
                            is_steering_turn = true;
                            continue;
                        }
                        break;
                    }
                    Err(CoreError::BudgetExceeded(reason)) => {
                        aborted = true;
                        let salvaged = salvage_subagent_log(&log).await;
                        total_steps = total_steps
                            .max(usize::try_from(salvaged.used_steps).unwrap_or(usize::MAX));
                        total_tokens = total_tokens.max(salvaged.used_tokens);
                        final_output = format_salvaged_summary(
                            format!("Subagent stopped on budget limit ({reason})."),
                            &salvaged,
                        );
                        break;
                    }
                    Err(CoreError::Cancelled) => {
                        if hard_steer_allowed && let Ok(next_msg) = steer_rx.try_recv() {
                            current_prompt = format!(
                                "[Leader Hard-Steering Directive]\n{next_msg}\n\nAdjust your work according to this directive and continue."
                            );
                            is_steering_turn = true;
                            continue;
                        }
                        aborted = true;
                        final_output = "Subagent cancelled.".to_owned();
                        break;
                    }
                    Err(err) => return Err(err),
                },
            }
        }

        let mut evidence_event_ids = collect_evidence_ids(&log).await;
        if let Some(head) = last_head
            && !evidence_event_ids.contains(&head)
        {
            evidence_event_ids.push(head);
        }
        let file_line_refs = CitationVerifier::extract_citations(&final_output)
            .into_iter()
            .map(|c| c.raw)
            .collect();
        Ok(SubagentOutcome {
            summary: final_output,
            evidence_event_ids,
            file_line_refs,
            used_steps: u32::try_from(total_steps).unwrap_or(u32::MAX),
            used_tokens: total_tokens,
            serialized_due_to_429: false,
            aborted,
            subagent_id: Some(subagent_id.to_owned()),
            effective_model_tier: Some(req.model_tier.unwrap_or_default()),
            frontier_slot_busy: false,
            branch_group_id: req.branch_group_id.clone(),
        })
    }
}
