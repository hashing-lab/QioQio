use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Mutex as StdMutex, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, SteeringMessage,
};
use qioqio_plugins::m04_state_blackboard::{
    ATTEMPT_KEY_PREFIX, DELIVERABLE_KEY_PREFIX, build_blackboard_snapshot, export_dag_html,
};
use qioqio_plugins::m11_multi_agent_orchestrator::TeamRosterPreset;
use qioqio_tools::{SubagentRequest, SubagentStrategy};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::backend_hook::{
    BackendActionResult, BackendHookContext, ControllerBackendHook, LiveBackendBinding, TeamPreset,
    TeamSwitchOutcome,
};
use crate::interactive::hud::lane_base_role;

#[derive(Clone)]
struct SubagentChannel {
    cancel: CancellationToken,
    steering_tx: mpsc::UnboundedSender<SteeringMessage>,
}

/// Live `ControllerBackendHook` wiring `/graph`, `/team`, `/retest`, `@agent`, `/kill`, and `/detach`
/// to real `M04`, `M11`, `spawn_subagent`, and daemon detach signals.
#[derive(Default)]
pub struct LiveEngineBackendHook {
    binding: StdRwLock<Option<LiveBackendBinding>>,
    active_roster: StdRwLock<Option<TeamRosterPreset>>,
    subagents: StdMutex<BTreeMap<String, SubagentChannel>>,
}

impl LiveEngineBackendHook {
    pub fn new() -> Self {
        Self::default()
    }

    fn map_team_roster(preset: TeamPreset) -> TeamRosterPreset {
        match preset {
            TeamPreset::DevSquad => TeamRosterPreset::DevSquad,
            TeamPreset::AuditWolfpack => TeamRosterPreset::AuditWolfpack,
            TeamPreset::CtfStrike => TeamRosterPreset::CtfStrike,
        }
    }

    fn current_binding(&self) -> Option<LiveBackendBinding> {
        self.binding.read().ok().and_then(|g| g.clone())
    }
}

async fn write_working_fact(
    blackboard: &dyn BlackboardStore,
    key: String,
    value: serde_json::Value,
) -> Result<(), String> {
    let entry = BlackboardEntry::new(
        key,
        BlackboardLayer::Working,
        BlackboardEntryKind::Fact,
        value,
        AgentId::from_string("user"),
    );
    blackboard
        .write(entry)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

async fn find_retest_context(
    blackboard: &dyn BlackboardStore,
    target_id: Option<&str>,
) -> String {
    let entries = blackboard
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: None,
            top_k: 64,
        })
        .await
        .unwrap_or_default();

    let mut matched = Vec::new();
    for entry in &entries {
        let is_verification_entry = entry.key.starts_with(DELIVERABLE_KEY_PREFIX)
            || entry.key.starts_with(ATTEMPT_KEY_PREFIX)
            || entry.kind == BlackboardEntryKind::Finding;
        if !is_verification_entry {
            continue;
        }
        if let Some(target) = target_id {
            let needle = target.to_ascii_lowercase();
            let hay = format!("{} {}", entry.key, entry.value).to_ascii_lowercase();
            if !hay.contains(&needle) {
                continue;
            }
        }
        matched.push(format!("- {}: {}", entry.key, entry.value));
        if matched.len() >= 6 {
            break;
        }
    }
    if matched.is_empty() {
        "No matching historical blackboard deliverable/attempt found; run clean verification check."
            .to_owned()
    } else {
        matched.join("\n")
    }
}

#[async_trait]
impl ControllerBackendHook for LiveEngineBackendHook {
    fn bind_live_runtime(&self, binding: LiveBackendBinding) {
        if let Ok(mut guard) = self.binding.write() {
            *guard = Some(binding);
        }
    }

    fn active_roster(&self) -> Option<TeamRosterPreset> {
        self.active_roster.read().ok().and_then(|g| *g)
    }

    fn register_subagent_channel(
        &self,
        agent_id: &str,
        cancel: CancellationToken,
        steering_tx: mpsc::UnboundedSender<SteeringMessage>,
    ) {
        let key = lane_base_role(agent_id);
        if key.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.subagents.lock() {
            guard.insert(key, SubagentChannel { cancel, steering_tx });
        }
    }

    async fn steer_agent(
        &self,
        agent_id: &str,
        msg: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        let target = agent_id.trim();
        let body = msg.trim();
        if target.is_empty() || body.is_empty() {
            return Err(match ctx.locale {
                Locale::EnUs => "steering target and message must not be empty".to_owned(),
                Locale::ZhCn => "定向纠偏目标与指令内容不能为空".to_owned(),
            });
        }
        let norm = lane_base_role(target);
        let steering_msg =
            SteeringMessage::new(format!("@{target} {body}"), format!("user->{target}"));

        let mut delivered_live_channel = false;
        let mut delivery_mode: Option<String> = None;
        let mut resolved_target = target.to_owned();

        if let Some(binding) = self.current_binding()
            && let Some(m11) = binding.orchestrator
        {
            match m11.comm_hub().steer_subagent(target, body, "user").await {
                Ok(res) => {
                    delivered_live_channel = true;
                    delivery_mode = Some(res.mode);
                    resolved_target = res.subagent_id;
                }
                Err(CoreError::SafetyViolation(reason)) => {
                    return Err(reason);
                }
                Err(CoreError::NotFound(_)) => {}
                Err(err) => return Err(err.to_string()),
            }
        }

        if !delivered_live_channel {
            if let Ok(guard) = self.subagents.lock()
                && let Some(ch) = guard.get(&norm)
            {
                delivered_live_channel = ch.steering_tx.send(steering_msg.clone()).is_ok();
                if delivered_live_channel {
                    delivery_mode = Some("registered_channel".to_owned());
                }
            }
            ctx.session
                .push_steering(steering_msg)
                .await
                .map_err(|e| e.to_string())?;
        }

        write_working_fact(
            ctx.blackboard.as_ref(),
            format!("swarm:steering:{target}"),
            json!({
                "target": resolved_target,
                "message": body,
                "session_id": ctx.session_id.as_str(),
                "live_subagent_channel": delivered_live_channel,
                "delivery_mode": delivery_mode,
            }),
        )
        .await?;

        let message = match (ctx.locale, delivery_mode.as_deref()) {
            (Locale::EnUs, Some(mode)) => {
                format!("Delivered live steering ({mode}) to @{resolved_target}: {body}")
            }
            (Locale::ZhCn, Some(mode)) => {
                format!("已向 @{resolved_target} 实时发送纠偏指令（{mode}）: {body}")
            }
            (Locale::EnUs, None) => format!("Queued steering directive for @{target}: {body}"),
            (Locale::ZhCn, None) => format!("已向 @{target} 发送定向纠偏指令: {body}"),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: Some(resolved_target),
        })
    }

    async fn kill_agent(
        &self,
        agent_id: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        let target = agent_id.trim();
        if target.is_empty() {
            return Err(tr(ctx.locale, TextKey::KillUsage).to_owned());
        }
        if target.eq_ignore_ascii_case("main") {
            return Err(tr(ctx.locale, TextKey::KillMainRejectedErr).to_owned());
        }
        let norm = lane_base_role(target);
        let mut cancelled_live = false;
        if let Some(binding) = self.current_binding()
            && let Some(m11) = binding.orchestrator
            && m11.comm_hub().cancel_subagent(target).is_some()
        {
            cancelled_live = true;
        }
        if !cancelled_live
            && let Ok(mut guard) = self.subagents.lock()
            && let Some(ch) = guard.remove(&norm)
        {
            ch.cancel.cancel();
            cancelled_live = true;
        }

        write_working_fact(
            ctx.blackboard.as_ref(),
            format!("swarm:killed:{target}"),
            json!({
                "agent_id": target,
                "status": "aborted",
                "cancelled_token": cancelled_live,
                "session_id": ctx.session_id.as_str(),
            }),
        )
        .await?;

        let message = match ctx.locale {
            Locale::EnUs => format!(
                "Aborted subagent branch '{target}' (recorded in swarm:killed:{target})."
            ),
            Locale::ZhCn => format!(
                "已中止子代理分支 '{target}'（已记录至 swarm:killed:{target}）。"
            ),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: Some(target.to_owned()),
        })
    }

    async fn switch_team(
        &self,
        preset: TeamPreset,
        ctx: &BackendHookContext,
    ) -> Result<TeamSwitchOutcome, String> {
        let roster = Self::map_team_roster(preset);
        if let Ok(mut guard) = self.active_roster.write() {
            *guard = Some(roster);
        }
        let scenario_id = preset.scenario_id().to_owned();
        let roles: Vec<String> = preset
            .default_roles()
            .iter()
            .map(|r| (*r).to_owned())
            .collect();
        write_working_fact(
            ctx.blackboard.as_ref(),
            "swarm:team_preset".to_owned(),
            json!({
                "preset": preset.as_str(),
                "m11_roster": roster.as_str(),
                "scenario_id": scenario_id,
                "roles": roles,
            }),
        )
        .await?;
        let message = match ctx.locale {
            Locale::EnUs => format!(
                "Switched team preset to '{}' (scenario={}, roster={}, roles={}).",
                preset.as_str(),
                scenario_id,
                roster.as_str(),
                roles.join(", ")
            ),
            Locale::ZhCn => format!(
                "已切换编队预设为 '{}'（场景={}, 编队={}, 角色={}）。",
                preset.as_str(),
                scenario_id,
                roster.as_str(),
                roles.join(", ")
            ),
        };
        Ok(TeamSwitchOutcome {
            preset,
            scenario_id,
            roles,
            message,
        })
    }

    async fn retest(
        &self,
        target_id: Option<&str>,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        let target = target_id.map(str::trim).filter(|s| !s.is_empty());
        let evidence_ctx = find_retest_context(ctx.blackboard.as_ref(), target).await;

        let mut subagent_summary: Option<String> = None;
        let mut executed_subagent = false;

        if let Some(binding) = self.current_binding()
            && let Some(m11) = binding.orchestrator
            && m11.runtime_options().native_runtime.is_some()
        {
            let delegate = m11.subagent_delegate();
            let tctx = qioqio_core::ToolContext {
                session_id: ctx.session_id.clone(),
                agent_id: AgentId::from_string(format!(
                    "retest-{}",
                    target.unwrap_or("all")
                )),
                workspace_root: binding.base_ctx.workspace_root.clone(),
                work_dir: ctx.workdir.clone(),
                read_only: false,
                env: binding.base_ctx.env.clone(),
                sandbox: binding.base_ctx.sandbox.clone(),
                sandbox_handle: binding.base_ctx.sandbox_handle.clone(),
                cancel: binding.base_ctx.cancel_rx.clone(),
                tool_runner: None,
            };
            let prompt = format!(
                "Clean verification replay for target '{}'.\nContext:\n{}\nRe-run deterministic verification and report concise PASS/FAIL findings.",
                target.unwrap_or("latest"),
                evidence_ctx
            );
            let req = SubagentRequest {
                task: prompt,
                executor: "native".to_owned(),
                strategy: SubagentStrategy::CompileExec,
                max_steps: Some(8),
                max_tokens: None,
                token_budget_pct: Some(25),
                compaction_max_tokens: None,
                target_files: Vec::new(),
                roster_role: Some("verifier".to_owned()),
                context_notes: Some(evidence_ctx.clone()),
                work_dir: None,
                max_wall_secs: None,
                env: Default::default(),
                model_tier: None,
                resume_subagent_id: None,
                branch_group_id: None,
                cancel_siblings_on_success: false,
                isolation: Default::default(),
            };
            match delegate.spawn(&tctx, req).await {
                Ok(outcome) => {
                    executed_subagent = true;
                    subagent_summary = Some(outcome.summary);
                }
                Err(CoreError::BudgetExceeded(_)) => {
                    return Err("retest subagent failed: budget exceeded".to_owned());
                }
                Err(_) => {}
            }
        }

        write_working_fact(
            ctx.blackboard.as_ref(),
            "swarm:retest".to_owned(),
            json!({
                "target": target,
                "scenario_id": ctx.scenario_id,
                "session_id": ctx.session_id.as_str(),
                "executed_subagent": executed_subagent,
                "summary": subagent_summary,
            }),
        )
        .await?;

        let message = match (ctx.locale, target, subagent_summary) {
            (Locale::EnUs, Some(t), Some(sum)) => {
                format!("Retest for '{t}' completed via clean subagent (swarm:retest): {sum}")
            }
            (Locale::EnUs, None, Some(sum)) => {
                format!("Verification retest completed via clean subagent (swarm:retest): {sum}")
            }
            (Locale::ZhCn, Some(t), Some(sum)) => {
                format!("已完成目标 '{t}' 的干净子代理复测（swarm:retest）: {sum}")
            }
            (Locale::ZhCn, None, Some(sum)) => {
                format!("已完成干净子代理复测验证（swarm:retest）: {sum}")
            }
            (Locale::EnUs, Some(t), None) => {
                format!("Triggered targeted retest for '{t}' (swarm:retest).")
            }
            (Locale::EnUs, None, None) => {
                "Triggered verification retest (swarm:retest).".to_owned()
            }
            (Locale::ZhCn, Some(t), None) => {
                format!("已触发目标 '{t}' 的复测验证（swarm:retest）。")
            }
            (Locale::ZhCn, None, None) => "已触发全量复测验证（swarm:retest）。".to_owned(),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: target.map(str::to_owned),
        })
    }

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String> {
        let board = build_blackboard_snapshot(ctx.blackboard.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        let html = export_dag_html(&board);
        let qioqio_dir = ctx.workdir.join(".qioqio");
        std::fs::create_dir_all(&qioqio_dir)
            .map_err(|e| format!("failed to create '{}': {e}", qioqio_dir.display()))?;
        crate::policy::ensure_qioqio_git_excluded(&ctx.workdir);
        let html_path = qioqio_dir.join("dag-graph.html");
        std::fs::write(&html_path, html.as_bytes())
            .map_err(|e| format!("failed to write '{}': {e}", html_path.display()))?;

        let findings = board
            .entries
            .iter()
            .filter(|e| e.kind == BlackboardEntryKind::Finding)
            .count();

        let mut agents = BTreeSet::new();
        agents.insert(ctx.active_role.clone());
        for a in &ctx.active_agents {
            if !a.trim().is_empty() {
                agents.insert(a.clone());
            }
        }
        let nodes: Vec<String> = agents.into_iter().collect();

        let mut out = String::new();
        match ctx.locale {
            Locale::EnUs => {
                let _ = writeln!(
                    out,
                    "Swarm Graph [scenario={}, lead={}, untrusted={}]:",
                    ctx.scenario_id, ctx.active_role, ctx.untrusted_repo
                );
                let _ = writeln!(out, "  main -> [{}]", nodes.join(" | "));
                let _ = writeln!(
                    out,
                    "  blackboard: {} entry/entries ({} finding(s)), DAG: {} node(s), {} edge(s), {} attempt(s)",
                    board.entries.len(),
                    findings,
                    board.nodes.len(),
                    board.edges.len(),
                    board.attempts.len()
                );
                let _ = write!(out, "  DAG HTML exported: {}", html_path.display());
            }
            Locale::ZhCn => {
                let _ = writeln!(
                    out,
                    "Swarm 执行拓扑图 [场景={}, 主控={}, 不可信模式={}]:",
                    ctx.scenario_id, ctx.active_role, ctx.untrusted_repo
                );
                let _ = writeln!(out, "  main -> [{}]", nodes.join(" | "));
                let _ = writeln!(
                    out,
                    "  黑板状态: {} 条目（{} 条发现），DAG: {} 节点 / {} 边 / {} 尝试",
                    board.entries.len(),
                    findings,
                    board.nodes.len(),
                    board.edges.len(),
                    board.attempts.len()
                );
                let _ = write!(out, "  已导出交互式 DAG HTML: {}", html_path.display());
            }
        }
        Ok(out)
    }

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String> {
        let daemon_attached = self
            .current_binding()
            .and_then(|b| b.detach_tx.as_ref().map(|_| true))
            .unwrap_or(false);
        write_working_fact(
            ctx.blackboard.as_ref(),
            "swarm:detached".to_owned(),
            json!({
                "session_id": ctx.session_id.as_str(),
                "workdir": ctx.workdir.display().to_string(),
                "daemon_attached": daemon_attached,
                "mux_fallback": !daemon_attached,
            }),
        )
        .await?;

        if let Some(binding) = self.current_binding()
            && let Some(tx) = binding.detach_tx
        {
            let _ = tx.send(());
        }

        let message = match ctx.locale {
            Locale::EnUs => format!(
                "Session '{}' detached to background daemon/mux runner (swarm:detached).",
                ctx.session_id
            ),
            Locale::ZhCn => format!(
                "会话 '{}' 已分离至后台守护/复用器运行（swarm:detached）。",
                ctx.session_id
            ),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: Some(ctx.session_id.as_str().to_owned()),
        })
    }
}
