use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_adapters::AcpSupervisorAction;
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, EventEnvelope, EventPayload,
    ExecutionContext, ExecutorKind, HookStage, RunTermination, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SessionState, WorktreeMergeQueue,
};
use serde_json::json;
use qioqio_plugins::m07_deterministic_verifier::{
    DeterministicVerifierConfig, DeterministicVerifierPlugin,
};
use qioqio_profiles::{AcpPermissionPolicyConfig, ProfileConfig};

use crate::policy::resolve_git_target_branch;
use super::acp_harness_bridge::AcpOuterLoopBridge;
use super::plugin_configs::build_m07_stop_checklist;

pub(super) fn normalize_external_rule_path(raw: &str, base: &Path) -> PathBuf {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Prefix(pref) => lexical.push(pref.as_os_str()),
            std::path::Component::RootDir => {
                lexical.push(std::path::Component::RootDir.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                lexical.pop();
            }
            std::path::Component::Normal(seg) => lexical.push(seg),
        }
    }
    std::fs::canonicalize(&lexical).unwrap_or(lexical)
}

pub(crate) fn external_writable_paths_cover_workspace(profile: &ProfileConfig, workspace_root: &Path) -> bool {
    let canon_ws =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    profile.sandbox.writable_paths.iter().any(|raw| {
        if raw == "." {
            return true;
        }
        let norm = normalize_external_rule_path(raw, &canon_ws);
        norm == canon_ws
    })
}

pub(super) async fn record_external_hook_block(
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
    executor_kind: ExecutorKind,
    plugin_id: &str,
    reason: &str,
) {
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            agent_id.clone(),
            executor_kind,
            EventPayload::HookDecision {
                stage: HookStage::BeforeAgent,
                plugin_id: plugin_id.to_owned(),
                decision: "block".to_owned(),
                reason: Some(reason.to_owned()),
            },
        ))
        .await;
}

pub(super) async fn validate_external_sandbox_policy(
    profile: &ProfileConfig,
    workspace_root: &Path,
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
    role_name: &str,
    executor_kind: &ExecutorKind,
) -> Result<()> {
    let covers_ws = external_writable_paths_cover_workspace(profile, workspace_root);
    let resolved_acp_policy = if matches!(executor_kind, ExecutorKind::Acp { .. }) {
        profile
            .roles
            .get(role_name)
            .cloned()
            .unwrap_or_default()
            .resolve_acp(&profile.acp_templates)?
            .acp_permission_policy
    } else {
        None
    };
    let is_ro_audit_acp = matches!(executor_kind, ExecutorKind::Acp { .. })
        && profile.sandbox.writable_paths.is_empty()
        && matches!(
            resolved_acp_policy,
            Some(
                AcpPermissionPolicyConfig::ApproveSafeOnly
                    | AcpPermissionPolicyConfig::ApproveSafeAndBlackboard
                    | AcpPermissionPolicyConfig::DenyAll
            )
        );
    match profile.sandbox.kind {
        SandboxKind::Docker => {
            let reason = format!(
                "fail-closed: cannot confine external executor ({executor_kind:?}) inside Docker sandbox (read_only_rootfs={}, writable_paths={:?})",
                profile.sandbox.read_only_rootfs, profile.sandbox.writable_paths
            );
            record_external_hook_block(
                session,
                agent_id,
                executor_kind.clone(),
                "m06_sandbox_isolation",
                &reason,
            )
            .await;
            bail!("{reason}");
        }
        SandboxKind::Local => {
            if !covers_ws && !is_ro_audit_acp {
                let reason = format!(
                    "fail-closed: cannot confine external executor ({executor_kind:?}) in Local sandbox when writable_paths={:?} (read_only_rootfs={})",
                    profile.sandbox.writable_paths, profile.sandbox.read_only_rootfs
                );
                record_external_hook_block(
                    session,
                    agent_id,
                    executor_kind.clone(),
                    "m06_sandbox_isolation",
                    &reason,
                )
                .await;
                bail!("{reason}");
            }
        }
        SandboxKind::GitWorktree => {
            let worktree_rw_ok = covers_ws
                && !(profile.sandbox.read_only_rootfs && profile.sandbox.writable_paths.is_empty());
            if !worktree_rw_ok && !is_ro_audit_acp {
                let reason = format!(
                    "fail-closed: cannot confine external executor ({executor_kind:?}) in GitWorktree sandbox when writable_paths={:?} (read_only_rootfs={})",
                    profile.sandbox.writable_paths, profile.sandbox.read_only_rootfs
                );
                record_external_hook_block(
                    session,
                    agent_id,
                    executor_kind.clone(),
                    "m06_sandbox_isolation",
                    &reason,
                )
                .await;
                bail!("{reason}");
            }
        }
    }
    Ok(())
}

pub(crate) fn build_external_sandbox_spec(profile: &ProfileConfig, workspace_root: &Path) -> SandboxSpec {
    let writable_paths = profile
        .sandbox
        .writable_paths
        .iter()
        .map(|p| {
            if p == "." {
                workspace_root.to_path_buf()
            } else {
                PathBuf::from(p)
            }
        })
        .collect();
    let denied_paths = profile
        .sandbox
        .denied_paths
        .iter()
        .map(PathBuf::from)
        .collect();
    SandboxSpec {
        kind: profile.sandbox.kind,
        workspace_root: workspace_root.to_path_buf(),
        writable_paths,
        denied_paths,
        network_allowed: profile.sandbox.network_allowed,
        docker_image: profile.sandbox.docker_image.clone(),
        env: BTreeMap::new(),
        env_allowlist: profile.sandbox.env_allowlist.clone(),
        read_only_rootfs: profile.sandbox.read_only_rootfs
            || profile.sandbox.writable_paths.is_empty(),
        cpu_limit: profile.sandbox.cpu_limit,
        memory_limit_mb: profile.sandbox.memory_limit_mb,
    }
}

pub(super) async fn provision_external_sandbox(
    profile: &ProfileConfig,
    base_ctx: &ExecutionContext,
    agent_id: &AgentId,
    executor_kind: &ExecutorKind,
) -> Result<Option<(Arc<dyn SandboxProvider>, SandboxHandle)>> {
    let m06_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m06_sandbox_isolation");
    if profile.sandbox.kind != SandboxKind::GitWorktree && !m06_enabled {
        return Ok(None);
    }
    let Some(provider) = base_ctx.sandbox.as_ref() else {
        let reason = "fail-closed: SandboxProvider required for external execution but none bound";
        record_external_hook_block(
            &base_ctx.session,
            agent_id,
            executor_kind.clone(),
            "m06_sandbox_isolation",
            reason,
        )
        .await;
        bail!("{reason}");
    };
    let spec = build_external_sandbox_spec(profile, &base_ctx.workspace_root);
    match provider.provision(&spec).await {
        Ok(handle) => Ok(Some((Arc::clone(provider), handle))),
        Err(err) => {
            let reason = format!("fail-closed: external sandbox provision failed: {err}");
            record_external_hook_block(
                &base_ctx.session,
                agent_id,
                executor_kind.clone(),
                "m06_sandbox_isolation",
                &reason,
            )
            .await;
            bail!("{reason}");
        }
    }
}

pub(super) async fn run_m07_for_external(
    profile: &ProfileConfig,
    ctx: &ExecutionContext,
    outcome: &mut AgentRunOutcome,
) -> Result<()> {
    let m07_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m07_deterministic_verifier");
    if !m07_enabled {
        return Ok(());
    }
    let m07 = &profile.plugins.config.m07_deterministic_verifier;
    let stop_checklist = build_m07_stop_checklist(m07);
    if stop_checklist.is_empty() {
        return Ok(());
    }

    let verifier = DeterministicVerifierPlugin::new(DeterministicVerifierConfig {
        stop_checklist,
        require_all_stop_checks_pass: true,
        run_stop_without_writes: true,
        fail_on_missing_verifier: m07.fail_on_missing_verifier,
        ..DeterministicVerifierConfig::default()
    });
    let report = verifier
        .run_checklist(
            &ctx.work_dir,
            ctx.sandbox.as_ref(),
            ctx.sandbox_handle.as_ref(),
        )
        .await;

    ctx.session
        .append_event(EventEnvelope::new(
            None,
            outcome.agent_id.clone(),
            outcome.executor_kind.clone(),
            EventPayload::VerificationResult {
                verifier: "m07_deterministic_verifier".to_owned(),
                passed: report.passed,
                summary: report.summary.clone(),
                diagnostics: report.diagnostics.clone(),
            },
        ))
        .await?;

    if !report.passed {
        outcome.verified = false;
        outcome.termination = RunTermination::Blocked {
            reason: format!(
                "[DeterministicVerifier] {}:\n{}",
                report.summary,
                report.diagnostics.join("\n\n")
            ),
        };
    }

    Ok(())
}

pub(super) async fn finalize_external_sandbox(
    profile: &ProfileConfig,
    workspace_root: &Path,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    provisioned: Option<(Arc<dyn SandboxProvider>, SandboxHandle)>,
    outcome: &mut AgentRunOutcome,
) -> Result<()> {
    let Some((provider, handle)) = provisioned else {
        return Ok(());
    };

    let mut merge_err: Option<anyhow::Error> = None;
    if handle.kind == SandboxKind::GitWorktree
        && profile.sandbox.worktree_auto_merge
        && outcome.verified
        && let Some(mq) = merge_queue
    {
        let target_branch = resolve_git_target_branch(
            workspace_root,
            &profile.plugins.config.m06_sandbox_isolation.worktree_base_branch,
        );
        match mq.detect_conflicts(&handle, &target_branch).await {
            Ok(report) if report.has_conflicts => {
                outcome.verified = false;
                outcome.termination = RunTermination::Blocked {
                    reason: format!(
                        "worktree merge conflict on {target_branch}: {:?}",
                        report.conflicting_files
                    ),
                };
            }
            Ok(_) => match mq.enqueue_rebase_merge(&handle, &target_branch).await {
                Ok(merge) if !merge.merged => {
                    outcome.verified = false;
                    outcome.termination = RunTermination::Blocked {
                        reason: merge.message,
                    };
                }
                Ok(_) => {}
                Err(err) => {
                    outcome.verified = false;
                    outcome.termination = RunTermination::Blocked {
                        reason: err.to_string(),
                    };
                    merge_err = Some(err.into());
                }
            },
            Err(err) => {
                outcome.verified = false;
                outcome.termination = RunTermination::Blocked {
                    reason: err.to_string(),
                };
                merge_err = Some(err.into());
            }
        }
    }

    let teardown_res = provider.teardown(&handle).await;
    if let Some(err) = merge_err {
        return Err(err);
    }
    teardown_res?;
    Ok(())
}

async fn find_recent_external_permission_deny(
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
) -> Option<String> {
    let log = session.event_log();
    let events = match session.head_event().await.ok().flatten() {
        Some(head) => log.lineage(&head).await.unwrap_or_default(),
        None => log.all_events().await.unwrap_or_default(),
    };
    for ev in events.iter().rev() {
        if &ev.agent_id != agent_id {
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

pub(crate) async fn execute_external_with_guards(
    profile: &ProfileConfig,
    exec: &dyn AgentExecutor,
    task: AgentTask,
    base_ctx: &ExecutionContext,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    run_m07: bool,
) -> Result<AgentRunOutcome> {
    execute_external_with_guards_and_bridge(
        profile, exec, task, base_ctx, merge_queue, run_m07, None,
    )
    .await
}

pub(crate) async fn execute_external_with_guards_and_bridge(
    profile: &ProfileConfig,
    exec: &dyn AgentExecutor,
    task: AgentTask,
    base_ctx: &ExecutionContext,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    run_m07: bool,
    outer_bridge: Option<&Arc<AcpOuterLoopBridge>>,
) -> Result<AgentRunOutcome> {
    let exec_kind = exec.kind();
    let is_acp = matches!(exec_kind, ExecutorKind::Acp { .. });
    validate_external_sandbox_policy(
        profile,
        &base_ctx.workspace_root,
        &base_ctx.session,
        &base_ctx.agent_id,
        &task.role,
        &exec_kind,
    )
    .await?;

    let provisioned =
        provision_external_sandbox(profile, base_ctx, &base_ctx.agent_id, &exec_kind).await?;
    let mut exec_ctx = base_ctx.clone();
    if let Some((_, handle)) = &provisioned {
        exec_ctx.work_dir = handle.work_dir.clone();
        exec_ctx.sandbox_handle = Some(handle.clone());
    }

    let max_stop_retries = if run_m07
        && profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m07_deterministic_verifier")
    {
        profile
            .plugins
            .config
            .m07_deterministic_verifier
            .max_stop_retries
            .min(profile.plugins.max_stop_retries)
    } else {
        0
    };
    let stop_cmds = &profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands;

    let base_prompt = task.prompt.clone();
    let mut current_task = task;
    if is_acp
        && let Some(bridge) = outer_bridge
    {
        bridge.prepare_initial_task(&mut current_task, &exec_ctx).await;
    }

    let mut total_steps = 0usize;
    let mut total_usage = qioqio_core::TokenUsage::default();
    let mut attempt = 0usize;
    let mut m17_stop_retries = 0usize;
    let mut outer_interventions = 0usize;
    let mut perm_deny_retries = 0usize;
    let run_started = std::time::Instant::now();
    let initial_max_wall_secs = current_task.budget.max_wall_secs;
    let initial_max_steps = current_task.budget.max_steps;

    let mut outcome = loop {
        if initial_max_wall_secs > 0 {
            let elapsed = run_started.elapsed().as_secs();
            if elapsed >= initial_max_wall_secs {
                let reason = format!("max_wall_secs ({initial_max_wall_secs}) exceeded");
                let _ = exec_ctx
                    .session
                    .set_status(qioqio_core::SessionStatus::Failed)
                    .await;
                break AgentRunOutcome {
                    task_id: current_task.task_id.clone(),
                    agent_id: exec_ctx.agent_id.clone(),
                    executor_kind: exec_kind.clone(),
                    final_output: String::new(),
                    steps: total_steps,
                    usage: total_usage,
                    head_event_id: exec_ctx.session.head_event().await.ok().flatten(),
                    verified: false,
                    termination: RunTermination::BudgetExceeded { reason },
                };
            }
            current_task.budget.max_wall_secs = initial_max_wall_secs.saturating_sub(elapsed).max(1);
        }
        if initial_max_steps > 0 {
            if total_steps >= initial_max_steps {
                let reason = format!("max_steps ({initial_max_steps}) exceeded");
                let _ = exec_ctx
                    .session
                    .set_status(qioqio_core::SessionStatus::Failed)
                    .await;
                break AgentRunOutcome {
                    task_id: current_task.task_id.clone(),
                    agent_id: exec_ctx.agent_id.clone(),
                    executor_kind: exec_kind.clone(),
                    final_output: String::new(),
                    steps: total_steps,
                    usage: total_usage,
                    head_event_id: exec_ctx.session.head_event().await.ok().flatten(),
                    verified: false,
                    termination: RunTermination::BudgetExceeded { reason },
                };
            }
            current_task.budget.max_steps = initial_max_steps.saturating_sub(total_steps).max(1);
        }

        let exec_res = exec.execute(current_task.clone(), &exec_ctx).await;
        let mut attempt_outcome = match exec_res {
            Ok(out) => out,
            Err(err) => {
                if let Some((provider, handle)) = provisioned {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err.into());
            }
        };

        total_steps = total_steps.saturating_add(attempt_outcome.steps);
        total_usage.accumulate(&attempt_outcome.usage);
        attempt_outcome.steps = total_steps;
        attempt_outcome.usage = total_usage;
        if let RunTermination::BudgetExceeded { ref mut reason } = attempt_outcome.termination {
            if initial_max_wall_secs > 0 && reason.starts_with("max_wall_secs (") {
                *reason = format!(
                    "max_wall_secs ({initial_max_wall_secs}) exceeded (elapsed {}s)",
                    run_started.elapsed().as_secs()
                );
            } else if initial_max_steps > 0 && reason.starts_with("max_steps (") {
                *reason = format!(
                    "max_steps ({initial_max_steps}) exceeded (total_steps={total_steps})"
                );
            }
        }

        if is_acp
            && let Some(bridge) = outer_bridge
            && let Some(action) = bridge.take_pending_action()
            && outer_interventions < bridge.max_interventions()
        {
            match action {
                AcpSupervisorAction::Continue => {}
                AcpSupervisorAction::CancelForSteering { reason, prompt } => {
                    outer_interventions = outer_interventions.saturating_add(1);
                    let _ = exec_ctx
                        .session
                        .append_event(EventEnvelope::new(
                            None,
                            attempt_outcome.agent_id.clone(),
                            attempt_outcome.executor_kind.clone(),
                            EventPayload::HookDecision {
                                stage: HookStage::BeforeModel,
                                plugin_id: "acp_outer_loop".to_owned(),
                                decision: "steer".to_owned(),
                                reason: Some(reason),
                            },
                        ))
                        .await;
                    bridge.begin_next_turn(&exec_ctx, false);
                    current_task
                        .metadata
                        .insert("persistent_session".to_owned(), json!(true));
                    current_task.metadata.remove("acp_force_new_session");
                    current_task.prompt = prompt.clone();
                    current_task
                        .metadata
                        .insert("raw_user_prompt".to_owned(), json!(prompt));
                    continue;
                }
                AcpSupervisorAction::CancelForRollover { reason } => {
                    outer_interventions = outer_interventions.saturating_add(1);
                    let handoff = bridge
                        .build_m05_rollover_handoff(&base_prompt, &exec_ctx, &reason)
                        .await;
                    let _ = exec_ctx
                        .session
                        .append_event(EventEnvelope::new(
                            None,
                            attempt_outcome.agent_id.clone(),
                            attempt_outcome.executor_kind.clone(),
                            EventPayload::HookDecision {
                                stage: HookStage::BeforeModel,
                                plugin_id: "acp_outer_loop".to_owned(),
                                decision: "rollover".to_owned(),
                                reason: Some(reason),
                            },
                        ))
                        .await;
                    bridge.begin_next_turn(&exec_ctx, true);
                    current_task
                        .metadata
                        .insert("persistent_session".to_owned(), json!(true));
                    current_task
                        .metadata
                        .insert("acp_force_new_session".to_owned(), json!(true));
                    current_task.prompt = handoff.clone();
                    current_task
                        .metadata
                        .insert("raw_user_prompt".to_owned(), json!(handoff));
                    continue;
                }
            }
        }

        let strict_untrusted_task = current_task
            .metadata
            .get("explicit_untrusted_repo")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            || matches!(
                super::plugin_configs::resolve_sandbox_mode(profile),
                qioqio_sandbox::SandboxMode::StrictUntrusted
            );
        let user_cancelled = exec_ctx.cancel_rx.as_ref().is_some_and(|rx| *rx.borrow());
        if is_acp
            && !attempt_outcome.verified
            && !strict_untrusted_task
            && !user_cancelled
            && perm_deny_retries < 2
            && let RunTermination::Blocked { ref reason } = attempt_outcome.termination
            && reason.contains("cancelled turn after permission denial")
        {
            perm_deny_retries = perm_deny_retries.saturating_add(1);
            let _ = exec_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    attempt_outcome.agent_id.clone(),
                    attempt_outcome.executor_kind.clone(),
                    EventPayload::HookDecision {
                        stage: HookStage::BeforeModel,
                        plugin_id: "acp_outer_loop".to_owned(),
                        decision: "recover_permission_deny".to_owned(),
                        reason: Some(reason.clone()),
                    },
                ))
                .await;
            if let Some(bridge) = outer_bridge {
                bridge.begin_next_turn(&exec_ctx, false);
            }
            let original_goal: String = base_prompt.chars().take(12_000).collect();
            let recovery_prompt = format!(
                "[Policy Recovery {perm_deny_retries}/2]\n\
                 Your previous tool call was blocked by QioQio sandbox/permission policy ({reason}), which caused the turn to cancel.\n\
                 Do NOT repeat that blocked call. Continue completing the original user request below using allowed tools, or synthesize your verified findings so far.\n\n\
                 Original user request:\n{original_goal}"
            );
            current_task
                .metadata
                .insert("persistent_session".to_owned(), json!(true));
            current_task.metadata.remove("acp_force_new_session");
            current_task.prompt = recovery_prompt.clone();
            current_task
                .metadata
                .insert("raw_user_prompt".to_owned(), json!(recovery_prompt));
            continue;
        }

        if attempt_outcome.verified && attempt_outcome.final_output.trim().is_empty() {
            let deny_reason =
                find_recent_external_permission_deny(&exec_ctx.session, &attempt_outcome.agent_id)
                    .await;
            let reason = match deny_reason {
                Some(deny) => format!(
                    "external executor returned empty final output after permission denial: {deny}"
                ),
                None => "external executor returned empty final output (no deliverable emitted)"
                    .to_owned(),
            };
            attempt_outcome.verified = false;
            attempt_outcome.termination = RunTermination::Blocked {
                reason: reason.clone(),
            };
            let _ = exec_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    attempt_outcome.agent_id.clone(),
                    attempt_outcome.executor_kind.clone(),
                    EventPayload::VerificationResult {
                        verifier: "external_output_guard".to_owned(),
                        passed: false,
                        summary: reason.clone(),
                        diagnostics: vec![reason],
                    },
                ))
                .await;
            let _ = exec_ctx
                .session
                .set_status(qioqio_core::SessionStatus::Failed)
                .await;
        }

        if is_acp
            && attempt_outcome.verified
            && !user_cancelled
            && let Some(bridge) = outer_bridge
            && let Some(feedback) = bridge
                .evaluate_on_stop(&exec_ctx, &attempt_outcome, m17_stop_retries, 3)
                .await
        {
            m17_stop_retries = m17_stop_retries.saturating_add(1);
            let _ = exec_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    attempt_outcome.agent_id.clone(),
                    attempt_outcome.executor_kind.clone(),
                    EventPayload::HookDecision {
                        stage: HookStage::OnStop,
                        plugin_id: "m17_radix_control".to_owned(),
                        decision: "retry".to_owned(),
                        reason: Some(feedback.chars().take(160).collect()),
                    },
                ))
                .await;
            bridge.begin_next_turn(&exec_ctx, false);
            current_task
                .metadata
                .insert("persistent_session".to_owned(), json!(true));
            current_task.metadata.remove("acp_force_new_session");
            current_task.prompt = feedback.clone();
            current_task
                .metadata
                .insert("raw_user_prompt".to_owned(), json!(feedback));
            continue;
        }

        if run_m07 && attempt_outcome.verified {
            if let Err(err) = run_m07_for_external(profile, &exec_ctx, &mut attempt_outcome).await {
                if let Some((provider, handle)) = provisioned {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err);
            }
            if !attempt_outcome.verified && attempt < max_stop_retries {
                attempt += 1;
                let failure_detail = match &attempt_outcome.termination {
                    RunTermination::Blocked { reason } => reason.clone(),
                    other => format!("{other:?}"),
                };
                let checks_summary = if stop_cmds.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\nRequired stop verification commands (indexed stop_check_0..):\n{}",
                        stop_cmds
                            .iter()
                            .enumerate()
                            .map(|(i, cmd)| format!("- stop_check_{i}: {cmd}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                };
                current_task.prompt = format!(
                    "{base_prompt}\n\n[Stop Verification Retry {attempt}/{max_stop_retries}]\n\
                     Your previous attempt failed deterministic verification:\n{failure_detail}{checks_summary}\n\
                     Inspect the current workspace, fix the failing check(s), and ensure all stop verification commands pass."
                );
                continue;
            }
        }

        break attempt_outcome;
    };

    if is_acp
        && let Some(bridge) = outer_bridge
    {
        bridge.finalize_run(&exec_ctx, &mut outcome).await;
    }

    finalize_external_sandbox(
        profile,
        &base_ctx.workspace_root,
        merge_queue,
        provisioned,
        &mut outcome,
    )
    .await?;

    outcome.head_event_id = base_ctx.session.head_event().await?;
    Ok(outcome)
}
