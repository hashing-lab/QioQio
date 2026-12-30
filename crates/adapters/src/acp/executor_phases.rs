use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::v1::schema::{McpServer, StopReason};
use qioqio_core::{
    AgentExecutor, AgentRunOutcome, AgentTask, CoreError, CoreResult, EventEnvelope, EventPayload,
    ExecutionContext, ExecutorKind, FinishReason, RunTermination, SessionStatus, TokenUsage,
};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::adapter::{
    AcpAgentAdapter, AcpCancelGuard, PiIsolatedAgentDir, RunResultSlot, StreamItem,
    ZcodeIsolatedHomeDir, merge_usage_max, resolve_compatible_zcode_node, spec_to_acp_mcp,
    usage_delta,
};
use super::types::{AcpMcpInjectionMode, AcpObservedEvent, AcpSupervisorAction};

/// Cross-phase shared state for one `AgentExecutor::execute` run. Field order matters:
/// `_cancel_guard` is declared before `_pi_dir_guard` so their drop order matches the
/// original single-function locals (declared later -> dropped earlier).
pub(super) struct ExecPhaseState {
    pub(super) _cancel_guard: AcpCancelGuard,
    pub(super) _pi_dir_guard: Option<PiIsolatedAgentDir>,
    pub(super) _zcode_dir_guard: Option<ZcodeIsolatedHomeDir>,
    pub(super) task_token: CancellationToken,
    pub(super) stream_tx: mpsc::UnboundedSender<StreamItem>,
    pub(super) drain_stop_tx: watch::Sender<bool>,
    pub(super) budget_rx: watch::Receiver<Option<String>>,
    pub(super) supervisor_rx: watch::Receiver<Option<AcpSupervisorAction>>,
    pub(super) drainer_handle: JoinHandle<(String, TokenUsage, TokenUsage, bool, usize, Option<String>)>,
    pub(super) result_slot: Arc<Mutex<RunResultSlot>>,
    pub(super) executor_kind: ExecutorKind,
    pub(super) executor_id: String,
    pub(super) max_wall_secs: u64,
}

pub(super) enum OuterConnectOutcome {
    Finished(Result<(), agent_client_protocol::Error>),
    Cancelled,
    WallTimedOut,
    TokenBudgetExceeded,
    SupervisorInterrupted,
}

async fn find_current_turn_acp_permission_deny(
    ctx: &ExecutionContext,
) -> Option<String> {
    let log = ctx.session.event_log();
    let events = match ctx.session.head_event().await.ok().flatten() {
        Some(head) => log.lineage(&head).await.unwrap_or_default(),
        None => log.all_events().await.unwrap_or_default(),
    };
    for ev in events.iter().rev() {
        if ev.agent_id != ctx.agent_id {
            continue;
        }
        match &ev.payload {
            EventPayload::HookDecision {
                plugin_id,
                decision,
                reason,
                ..
            } if plugin_id == "acp_permission"
                && matches!(decision.as_str(), "deny" | "block") =>
            {
                return Some(
                    reason
                        .clone()
                        .filter(|r| !r.trim().is_empty())
                        .unwrap_or_else(|| "ACP permission policy denied tool action".to_owned()),
                );
            }
            EventPayload::UserInput { .. } | EventPayload::ModelResponse { .. } => break,
            _ => {}
        }
    }
    None
}

impl AcpAgentAdapter {
    /// Phase 1: env/MCP setup, cancel registration, stream channel + event drainer.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn exec_phase_setup(
        &self,
        task: &AgentTask,
        ctx: &ExecutionContext,
    ) -> CoreResult<(ExecPhaseState, PathBuf, Vec<McpServer>, BTreeMap<String, String>)> {
        if ctx.is_cancelled() {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        ctx.session.set_status(SessionStatus::Active).await?;
        ctx.session.set_budget_limits(task.budget).await?;

        let abs_cwd = Self::resolve_abs_cwd(&ctx.work_dir)?;
        let mut merged_env = self.build_env(ctx);
        let disable_mcp = task
            .metadata
            .get("disable_mcp_injection")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            || super::executor::env_flag_truthy(
                ctx.env.get(super::executor::ENV_DISABLE_MCP_INJECTION),
            )
            || super::executor::env_flag_truthy(
                self.config.env.get(super::executor::ENV_DISABLE_MCP_INJECTION),
            );
        let mcp_specs = if disable_mcp {
            Vec::new()
        } else {
            self.build_mcp_server_specs(ctx)
        };
        let mcp_servers: Vec<McpServer> = match self.config.mcp_injection_mode {
            AcpMcpInjectionMode::AcpNative | AcpMcpInjectionMode::Both => {
                mcp_specs.iter().map(spec_to_acp_mcp).collect()
            }
            AcpMcpInjectionMode::PiMcpJson => Vec::new(),
        };
        let has_gateway_model_override = merged_env.contains_key("QIOQIO_ACP_GATEWAY_BASE_URL")
            || std::env::var_os("QIOQIO_ACP_GATEWAY_BASE_URL").is_some_and(|v| !v.is_empty());
        let _pi_dir_guard = if matches!(
            self.config.mcp_injection_mode,
            AcpMcpInjectionMode::PiMcpJson | AcpMcpInjectionMode::Both
        ) && (!mcp_specs.is_empty() || has_gateway_model_override)
        {
            let pi_dir = PiIsolatedAgentDir::create(&mcp_specs, &merged_env)?;
            merged_env.insert(
                "PI_CODING_AGENT_DIR".to_owned(),
                pi_dir.path().display().to_string(),
            );
            Some(pi_dir)
        } else {
            None
        };
        if self.config.adapter_name.eq_ignore_ascii_case("zcode-acp")
            && let Some(node_bin) = resolve_compatible_zcode_node(&merged_env)
        {
            merged_env.insert("ZCODE_NODE".to_owned(), node_bin.display().to_string());
            if let Some(bin_dir) = node_bin.parent() {
                let current_path = merged_env
                    .get("PATH")
                    .cloned()
                    .or_else(|| std::env::var("PATH").ok())
                    .unwrap_or_default();
                let bin_str = bin_dir.display().to_string();
                if !current_path.split(':').any(|p| p == bin_str) {
                    let next_path = if current_path.is_empty() {
                        bin_str
                    } else {
                        format!("{bin_str}:{current_path}")
                    };
                    merged_env.insert("PATH".to_owned(), next_path);
                }
            }
        }
        let _zcode_dir_guard = if self.config.adapter_name.eq_ignore_ascii_case("zcode-acp")
            && has_gateway_model_override
        {
            let zdir = ZcodeIsolatedHomeDir::create(&merged_env)?;
            merged_env.insert("ZCODE_HOME".to_owned(), zdir.path().display().to_string());
            Some(zdir)
        } else {
            None
        };
        let executor_kind = self.kind();
        let executor_id = self.config.id.clone();

        let task_token = CancellationToken::new();
        {
            let mut guard = self
                .active_cancels
                .lock()
                .map_err(|_| CoreError::InvalidState("cancel registry lock poisoned".to_owned()))?;
            guard.insert(task.task_id.clone(), task_token.clone());
        }

        let bridge_handle = ctx.cancel_rx.clone().map(|mut caller_rx| {
            let bridge_token = task_token.clone();
            tokio::spawn(async move {
                loop {
                    if *caller_rx.borrow() {
                        bridge_token.cancel();
                        break;
                    }
                    tokio::select! {
                        changed = caller_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            if *caller_rx.borrow() {
                                bridge_token.cancel();
                                break;
                            }
                        }
                        _ = bridge_token.cancelled() => break,
                    }
                }
            })
        });

        let _cancel_guard = AcpCancelGuard {
            task_id: task.task_id.clone(),
            active: Arc::clone(&self.active_cancels),
            bridge_handle,
        };

        let (stream_tx, mut stream_rx) = mpsc::unbounded_channel::<StreamItem>();
        let (drain_stop_tx, mut drain_stop_rx) = watch::channel(false);
        let (budget_tx, budget_rx) = watch::channel::<Option<String>>(None);
        let (supervisor_tx, supervisor_rx) = watch::channel::<Option<AcpSupervisorAction>>(None);

        let drain_session = Arc::clone(&ctx.session);
        let drain_agent_id = ctx.agent_id.clone();
        let drain_kind = executor_kind.clone();
        let max_tokens = task.budget.max_tokens;
        let max_steps = task.budget.max_steps;
        let event_observer = self
            .config
            .event_observer
            .as_ref()
            .map(|h| Arc::clone(&h.0));

        let drainer_handle: JoinHandle<(String, TokenUsage, TokenUsage, bool, usize, Option<String>)> =
            tokio::spawn(async move {
                let mut accumulated = String::new();
                let mut total_usage = TokenUsage::default();
                let mut fallback_context_usage = TokenUsage::default();
                let mut saw_provider_usage = false;
                let mut last_cumulative = TokenUsage::default();
                let mut last_non_cum: Option<(TokenUsage, std::time::Instant)> = None;
                let mut tool_steps: usize = 0;
                let mut last_permission_denial: Option<String> = None;
                let mut supervisor_triggered = false;

                let mut dispatch_observer = async |obs_event: AcpObservedEvent| {
                    if supervisor_triggered {
                        return;
                    }
                    let Some(obs) = event_observer.as_ref() else {
                        return;
                    };
                    let action = obs.on_event(obs_event).await;
                    if !matches!(action, AcpSupervisorAction::Continue) {
                        supervisor_triggered = true;
                        let _ = supervisor_tx.send(Some(action));
                    }
                };

                let mut handle_item = async |item: StreamItem| match item {
                    StreamItem::Event(payload) => {
                        let observed = match &payload {
                            EventPayload::ToolCall {
                                call_id,
                                tool_name,
                                arguments,
                            } => Some(AcpObservedEvent::ToolCall {
                                call_id: call_id.as_str().to_owned(),
                                tool_name: tool_name.clone(),
                                arguments: arguments.clone(),
                            }),
                            EventPayload::ToolResult {
                                call_id,
                                tool_name,
                                output,
                                duration_ms,
                            } => {
                                tool_steps = tool_steps.saturating_add(1);
                                if max_steps > 0 && tool_steps >= max_steps {
                                    let _ = budget_tx.send(Some(format!(
                                        "max_steps ({max_steps}) exceeded"
                                    )));
                                }
                                Some(AcpObservedEvent::ToolResult {
                                    call_id: call_id.as_str().to_owned(),
                                    tool_name: tool_name.clone(),
                                    output: output.clone(),
                                    duration_ms: *duration_ms,
                                })
                            }
                            _ => None,
                        };
                        if let EventPayload::HookDecision {
                            plugin_id,
                            decision,
                            reason,
                            ..
                        } = &payload
                            && plugin_id == "acp_permission"
                            && decision == "deny"
                        {
                            last_permission_denial = Some(
                                reason
                                    .clone()
                                    .unwrap_or_else(|| "permission denied".to_owned()),
                            );
                        }
                        if let Err(err) = drain_session
                            .append_event(EventEnvelope::new(
                                None,
                                drain_agent_id.clone(),
                                drain_kind.clone(),
                                payload,
                            ))
                            .await
                        {
                            tracing::warn!(error = %err, "failed to append ACP event");
                        }
                        if let Some(obs_ev) = observed {
                            dispatch_observer(obs_ev).await;
                        }
                    }
                    StreamItem::TextChunk(text) => {
                        accumulated.push_str(&text);
                        dispatch_observer(AcpObservedEvent::MessageChunk { text }).await;
                    }
                    StreamItem::ThoughtChunk(text) => {
                        dispatch_observer(AcpObservedEvent::ThoughtChunk { text }).await;
                    }
                    StreamItem::Usage {
                        usage,
                        cumulative,
                        context_used,
                        context_size,
                        is_provider_usage,
                    } => {
                        if is_provider_usage {
                            saw_provider_usage = true;
                            let now = std::time::Instant::now();
                            let delta = if cumulative {
                                let d = usage_delta(&usage, &last_cumulative);
                                merge_usage_max(&mut last_cumulative, &usage);
                                d
                            } else if let Some((prev, prev_at)) = last_non_cum
                                && now.duration_since(prev_at) <= std::time::Duration::from_secs(3)
                                && usage.input_tokens == prev.input_tokens
                                && usage.output_tokens == prev.output_tokens
                                && (usage == prev
                                    || usage.cached_tokens > prev.cached_tokens
                                    || usage.reasoning_tokens > prev.reasoning_tokens
                                    || usage.cache_creation_tokens > prev.cache_creation_tokens)
                            {
                                // Many ACP adapters emit an immediate per-step `UsageUpdate` with
                                // `cached_tokens=0` followed shortly by an enriched revision for the
                                // exact same model call. Merge only the newly reported cache/reasoning
                                // breakdown instead of double-counting `input_tokens`/`output_tokens`.
                                let enriched = TokenUsage {
                                    input_tokens: 0,
                                    output_tokens: 0,
                                    cached_tokens: usage.cached_tokens.saturating_sub(prev.cached_tokens),
                                    cache_creation_tokens: usage
                                        .cache_creation_tokens
                                        .saturating_sub(prev.cache_creation_tokens),
                                    reasoning_tokens: usage
                                        .reasoning_tokens
                                        .saturating_sub(prev.reasoning_tokens),
                                };
                                last_non_cum = Some((usage, now));
                                enriched
                            } else {
                                if usage != TokenUsage::default() {
                                    last_non_cum = Some((usage, now));
                                }
                                usage
                            };
                            if delta != TokenUsage::default() {
                                total_usage.accumulate(&delta);
                                let _ = drain_session.record_usage(&delta).await;
                            }
                        } else {
                            // Context-window snapshots (`is_provider_usage == false`, e.g. ZCode
                            // `UsageUpdate { used }`) drive M05 rollover without double-counting
                            // window occupancy as billed provider tokens across multi-turn runs.
                            merge_usage_max(&mut fallback_context_usage, &usage);
                        }
                        dispatch_observer(AcpObservedEvent::Usage {
                            used: context_used,
                            size: context_size,
                            usage,
                            is_provider_usage,
                        })
                        .await;
                        // Align with Native `DefaultSessionState::record_usage`: count
                        // cache-discounted effective budget tokens so high-cache multi-step ACP
                        // turns are not killed prematurely by raw repeated prompt tokens.
                        let used = if saw_provider_usage {
                            total_usage.effective_budget_tokens()
                        } else {
                            fallback_context_usage.effective_budget_tokens()
                        };
                        if max_tokens > 0 && used >= max_tokens {
                            let _ = budget_tx.send(Some(format!(
                                "max_tokens ({max_tokens}) exceeded: {used} effective tokens used"
                            )));
                        }
                    }
                };

                loop {
                    tokio::select! {
                        biased;
                        maybe_item = stream_rx.recv() => {
                            match maybe_item {
                                Some(item) => handle_item(item).await,
                                None => break,
                            }
                        }
                        changed = drain_stop_rx.changed() => {
                            if changed.is_err() || *drain_stop_rx.borrow() {
                                while let Ok(item) = stream_rx.try_recv() {
                                    handle_item(item).await;
                                }
                                break;
                            }
                        }
                    }
                }
                (
                    accumulated,
                    total_usage,
                    fallback_context_usage,
                    saw_provider_usage,
                    tool_steps,
                    last_permission_denial,
                )
            });

        Ok((
            ExecPhaseState {
                _cancel_guard,
                _pi_dir_guard,
                _zcode_dir_guard,
                task_token,
                stream_tx,
                drain_stop_tx,
                budget_rx,
                supervisor_rx,
                drainer_handle,
                executor_kind,
                executor_id,
                result_slot: Arc::new(Mutex::new(RunResultSlot::default())),
                max_wall_secs: task.budget.max_wall_secs,
            },
            abs_cwd,
            mcp_servers,
            merged_env,
        ))
    }

    /// Phase 4: stop drainer, collect results, map to the final `AgentRunOutcome`.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn exec_phase_finalize(
        &self,
        task: &AgentTask,
        ctx: &ExecutionContext,
        st: ExecPhaseState,
        outer_outcome: OuterConnectOutcome,
    ) -> CoreResult<AgentRunOutcome> {
        let executor_kind = st.executor_kind;
        let executor_id = st.executor_id;
        let budget_rx = st.budget_rx;
        let supervisor_rx = st.supervisor_rx;
        let max_wall_secs = st.max_wall_secs;
        let max_tokens = task.budget.max_tokens;
        let _ = st.drain_stop_tx.send(true);
        drop(st.stream_tx);
        let (
            final_output,
            mut used_tokens,
            fallback_context_usage,
            saw_provider_usage,
            tool_steps,
            last_permission_denial,
        ) = st
            .drainer_handle
            .await
            .map_err(|err| CoreError::InvalidState(format!("ACP event drainer failed: {err}")))?;

        let slot = st.result_slot
            .lock()
            .map(|g| RunResultSlot {
                stop_reason: g.stop_reason,
                wall_timed_out: g.wall_timed_out,
                token_budget_reason: g.token_budget_reason.clone(),
                supervisor_action: g.supervisor_action.clone(),
                cancelled: g.cancelled,
                error: g.error.clone(),
                prompt_usage: g.prompt_usage,
                stderr_tail: g.stderr_tail.clone(),
            })
            .map_err(|_| CoreError::InvalidState("ACP result slot lock poisoned".to_owned()))?;

        let is_same_session_steer = matches!(
            slot.supervisor_action.as_ref(),
            Some(AcpSupervisorAction::CancelForSteering { .. })
        ) || matches!(
            supervisor_rx.borrow().as_ref(),
            Some(AcpSupervisorAction::CancelForSteering { .. })
        );
        let is_aborted_turn = is_same_session_steer
            || slot.wall_timed_out
            || slot.cancelled
            || matches!(
                outer_outcome,
                OuterConnectOutcome::WallTimedOut | OuterConnectOutcome::Cancelled
            );
        if let Some(pu) = slot.prompt_usage {
            let delta = usage_delta(&pu, &used_tokens);
            if delta != TokenUsage::default() {
                used_tokens.accumulate(&delta);
                let _ = ctx.session.record_usage(&delta).await;
                let _ = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::ExternalAgentOutput {
                            executor_id: executor_id.clone(),
                            stream: "usage".to_owned(),
                            content: json!({
                                "is_provider_usage": true,
                                "input_tokens": used_tokens.input_tokens,
                                "output_tokens": used_tokens.output_tokens,
                                "cached_tokens": used_tokens.cached_tokens,
                                "reasoning_tokens": used_tokens.reasoning_tokens,
                            })
                            .to_string(),
                            is_final: true,
                        },
                    ))
                    .await;
            }
        } else if !is_aborted_turn
            && !saw_provider_usage
            && fallback_context_usage != TokenUsage::default()
        {
            // Fall back to context-window usage only on non-aborted turns when neither streamed
            // provider usage nor `PromptResponse.usage` was supplied; never report an unverified
            // context-window snapshot (`is_provider_usage == false`, `output=0, cached=0`) as
            // billed `input_tokens` when a wall-timeout/cancel aborted the turn before billing.
            let delta = usage_delta(&fallback_context_usage, &used_tokens);
            if delta != TokenUsage::default() {
                used_tokens.accumulate(&delta);
                let _ = ctx.session.record_usage(&delta).await;
            }
        }

        let supervisor_interrupted = slot.supervisor_action.is_some()
            || supervisor_rx.borrow().is_some()
            || matches!(outer_outcome, OuterConnectOutcome::SupervisorInterrupted);

        if !supervisor_interrupted
            && (slot.cancelled
                || matches!(outer_outcome, OuterConnectOutcome::Cancelled)
                || st.task_token.is_cancelled())
        {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        if supervisor_interrupted {
            let _ = ctx.session.increment_step().await?;
            let steps = tool_steps.max(1);
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id.clone(),
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: used_tokens,
                head_event_id,
                verified: true,
                termination: RunTermination::Completed,
            });
        }

        if slot.wall_timed_out || matches!(outer_outcome, OuterConnectOutcome::WallTimedOut) {
            let reason = format!("max_wall_secs ({max_wall_secs}) exceeded");
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream: "stdout".to_owned(),
                        content: String::new(),
                        is_final: true,
                    },
                ))
                .await?;
            ctx.session.set_status(SessionStatus::Failed).await?;
            let _ = ctx.session.increment_step().await?;
            let steps = tool_steps.max(1);
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id.clone(),
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: used_tokens,
                head_event_id,
                verified: false,
                termination: RunTermination::BudgetExceeded { reason },
            });
        }

        let used_total = used_tokens.effective_budget_tokens();
        let token_budget_reason = slot
            .token_budget_reason
            .or_else(|| budget_rx.borrow().clone())
            .or_else(|| {
                if max_tokens > 0 && used_total >= max_tokens {
                    Some(format!(
                        "max_tokens ({max_tokens}) exceeded: {used_total} effective tokens used"
                    ))
                } else {
                    None
                }
            });

        if let Some(reason) = token_budget_reason {
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ExternalAgentOutput {
                        executor_id,
                        stream: "stdout".to_owned(),
                        content: String::new(),
                        is_final: true,
                    },
                ))
                .await?;
            ctx.session.set_status(SessionStatus::Failed).await?;
            let _ = ctx.session.increment_step().await?;
            let steps = tool_steps.max(1);
            let head_event_id = ctx.session.head_event().await?;
            return Ok(AgentRunOutcome {
                task_id: task.task_id.clone(),
                agent_id: ctx.agent_id.clone(),
                executor_kind,
                final_output,
                steps,
                usage: used_tokens,
                head_event_id,
                verified: false,
                termination: RunTermination::BudgetExceeded { reason },
            });
        }

        if let OuterConnectOutcome::Finished(Err(err)) = outer_outcome {
            let _ = ctx.session.set_status(SessionStatus::Failed).await;
            return Err(CoreError::InvalidState(
                super::executor_connect::format_acp_error_with_stderr(
                    "ACP connection failed",
                    &err,
                    &slot.stderr_tail,
                ),
            ));
        }

        if let Some(err_msg) = slot.error {
            let _ = ctx.session.set_status(SessionStatus::Failed).await;
            return Err(CoreError::InvalidState(err_msg));
        }

        let stop_reason = slot.stop_reason.unwrap_or(StopReason::EndTurn);
        if matches!(stop_reason, StopReason::Cancelled) && last_permission_denial.is_none() {
            let _ = ctx.session.set_status(SessionStatus::Cancelled).await;
            return Err(CoreError::Cancelled);
        }

        let (mut verified, mut termination) = match stop_reason {
            StopReason::EndTurn => {
                if final_output.trim().is_empty()
                    && let Some(deny_reason) = last_permission_denial
                {
                    (
                        false,
                        RunTermination::Blocked {
                            reason: format!(
                                "ACP agent ended without output after permission denial: {deny_reason}"
                            ),
                        },
                    )
                } else {
                    (true, RunTermination::Completed)
                }
            }
            StopReason::MaxTokens => (
                false,
                RunTermination::BudgetExceeded {
                    reason: "ACP agent hit max_tokens".to_owned(),
                },
            ),
            StopReason::MaxTurnRequests => (
                false,
                RunTermination::BudgetExceeded {
                    reason: "ACP agent hit max_turn_requests".to_owned(),
                },
            ),
            StopReason::Refusal => (
                false,
                RunTermination::Blocked {
                    reason: "ACP agent refused task".to_owned(),
                },
            ),
            StopReason::Cancelled => {
                if let Some(deny_reason) = last_permission_denial {
                    (
                        false,
                        RunTermination::Blocked {
                            reason: format!(
                                "ACP agent cancelled turn after permission denial: {deny_reason}"
                            ),
                        },
                    )
                } else {
                    (false, RunTermination::Cancelled)
                }
            }
            other => (
                false,
                RunTermination::Blocked {
                    reason: format!("ACP agent stopped with reason: {other:?}"),
                },
            ),
        };

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                executor_kind.clone(),
                EventPayload::ExternalAgentOutput {
                    executor_id,
                    stream: "stdout".to_owned(),
                    content: String::new(),
                    is_final: true,
                },
            ))
            .await?;

        if verified && final_output.trim().is_empty() {
            let deny_reason = find_current_turn_acp_permission_deny(ctx).await;
            let reason = match deny_reason {
                Some(deny) => format!(
                    "external ACP executor returned empty final output after permission denial: {deny}"
                ),
                None => "external ACP executor returned empty final output (no deliverable emitted)"
                    .to_owned(),
            };
            verified = false;
            termination = RunTermination::Blocked {
                reason: reason.clone(),
            };
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "acp_output_guard".to_owned(),
                        passed: false,
                        summary: reason.clone(),
                        diagnostics: vec![reason],
                    },
                ))
                .await?;
        }

        if verified && !final_output.trim().is_empty() {
            let resolved_model = if task.model.trim().is_empty()
                || task.model.eq_ignore_ascii_case("default")
            {
                self.config.adapter_name.clone()
            } else {
                task.model.clone()
            };
            ctx.session
                .append_event(EventEnvelope::new(
                    None,
                    ctx.agent_id.clone(),
                    executor_kind.clone(),
                    EventPayload::ModelResponse {
                        model: resolved_model,
                        content: final_output.clone(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: used_tokens,
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    },
                ))
                .await?;
        }

        ctx.session
            .set_status(if verified {
                SessionStatus::Completed
            } else {
                SessionStatus::Failed
            })
            .await?;
        let _ = ctx.session.increment_step().await?;
        let steps = tool_steps.max(1);
        let head_event_id = ctx.session.head_event().await?;

        Ok(AgentRunOutcome {
            task_id: task.task_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind,
            final_output,
            steps,
            usage: used_tokens,
            head_event_id,
            verified,
            termination,
        })
    }
}
