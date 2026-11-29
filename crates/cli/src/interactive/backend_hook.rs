use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, ExecutionContext, SessionId, SessionState, SteeringMessage,
};
use qioqio_plugins::m04_state_blackboard::StateBlackboardPlugin;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorPlugin, TeamRosterPreset,
};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::i18n::Locale;

/// Multi-agent team presets switchable via `/team <preset>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TeamPreset {
    DevSquad,
    AuditWolfpack,
    CtfStrike,
}

impl TeamPreset {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dev-squad" | "dev_squad" => Some(Self::DevSquad),
            "audit-wolfpack" | "audit_wolfpack" => Some(Self::AuditWolfpack),
            "ctf-strike" | "ctf_strike" => Some(Self::CtfStrike),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DevSquad => "dev-squad",
            Self::AuditWolfpack => "audit-wolfpack",
            Self::CtfStrike => "ctf-strike",
        }
    }

    pub const fn scenario_id(self) -> &'static str {
        match self {
            Self::DevSquad => "software-dev",
            Self::AuditWolfpack => "code-audit",
            Self::CtfStrike => "pentest-ctf",
        }
    }

    pub const fn default_roles(self) -> &'static [&'static str] {
        match self {
            Self::DevSquad => &["architect", "worker", "reviewer"],
            Self::AuditWolfpack => &["coordinator", "auditor", "verifier"],
            Self::CtfStrike => &["recon", "exploiter", "reporter"],
        }
    }
}

/// Runtime context passed to `ControllerBackendHook` actions.
#[derive(Clone)]
pub struct BackendHookContext {
    pub workdir: PathBuf,
    pub session_dir: PathBuf,
    pub session_id: SessionId,
    pub scenario_id: String,
    pub active_role: String,
    pub locale: Locale,
    pub untrusted_repo: bool,
    pub active_agents: Vec<String>,
    pub blackboard: Arc<dyn BlackboardStore>,
    pub session: Arc<dyn SessionState>,
}

impl fmt::Debug for BackendHookContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendHookContext")
            .field("workdir", &self.workdir)
            .field("session_dir", &self.session_dir)
            .field("session_id", &self.session_id)
            .field("scenario_id", &self.scenario_id)
            .field("active_role", &self.active_role)
            .field("locale", &self.locale)
            .field("untrusted_repo", &self.untrusted_repo)
            .field("active_agents", &self.active_agents)
            .finish_non_exhaustive()
    }
}

/// Outcome returned by single-action backend hook methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendActionResult {
    pub accepted: bool,
    pub message: String,
    pub target_id: Option<String>,
}

/// Outcome returned by `ControllerBackendHook::switch_team`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamSwitchOutcome {
    pub preset: TeamPreset,
    pub scenario_id: String,
    pub roles: Vec<String>,
    pub message: String,
}

/// Live engine handles bound into `ControllerBackendHook` once runtime assembly finishes.
#[derive(Clone)]
pub struct LiveBackendBinding {
    pub orchestrator: Option<Arc<MultiAgentOrchestratorPlugin>>,
    pub blackboard_plugin: Option<Arc<StateBlackboardPlugin>>,
    pub base_ctx: ExecutionContext,
    pub detach_tx: Option<mpsc::UnboundedSender<()>>,
}

/// Trait decoupling multi-agent & session orchestration commands from backend runtime details.
#[async_trait]
pub trait ControllerBackendHook: Send + Sync {
    fn bind_live_runtime(&self, _binding: LiveBackendBinding) {}

    fn active_roster(&self) -> Option<TeamRosterPreset> {
        None
    }

    fn register_subagent_channel(
        &self,
        _agent_id: &str,
        _cancel: CancellationToken,
        _steering_tx: mpsc::UnboundedSender<SteeringMessage>,
    ) {
    }

    async fn steer_agent(
        &self,
        agent_id: &str,
        msg: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String>;

    async fn kill_agent(
        &self,
        agent_id: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String>;

    async fn switch_team(
        &self,
        preset: TeamPreset,
        ctx: &BackendHookContext,
    ) -> Result<TeamSwitchOutcome, String>;

    async fn retest(
        &self,
        target_id: Option<&str>,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String>;

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String>;

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String>;
}

/// Deterministic offline implementation recording control-plane actions onto `SessionState` & `BlackboardStore`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OfflineDefaultBackendHook;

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

#[async_trait]
impl ControllerBackendHook for OfflineDefaultBackendHook {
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
        let formatted = format!("@{target} {body}");
        ctx.session
            .push_steering(SteeringMessage::new(formatted.clone(), format!("user->{target}")))
            .await
            .map_err(|e| e.to_string())?;
        write_working_fact(
            ctx.blackboard.as_ref(),
            format!("swarm:steering:{target}"),
            json!({
                "target": target,
                "message": body,
                "session_id": ctx.session_id.as_str(),
            }),
        )
        .await?;
        let message = match ctx.locale {
            Locale::EnUs => format!("Queued steering directive for @{target}: {body}"),
            Locale::ZhCn => format!("已向 @{target} 发送定向纠偏指令: {body}"),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: Some(target.to_owned()),
        })
    }

    async fn kill_agent(
        &self,
        agent_id: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        let target = agent_id.trim();
        if target.is_empty() {
            return Err(crate::i18n::tr(ctx.locale, crate::i18n::TextKey::KillUsage).to_owned());
        }
        if target.eq_ignore_ascii_case("main") {
            return Err(
                crate::i18n::tr(ctx.locale, crate::i18n::TextKey::KillMainRejectedErr).to_owned(),
            );
        }
        write_working_fact(
            ctx.blackboard.as_ref(),
            format!("swarm:killed:{target}"),
            json!({
                "agent_id": target,
                "status": "aborted",
                "session_id": ctx.session_id.as_str(),
            }),
        )
        .await?;
        let message = match ctx.locale {
            Locale::EnUs => format!("Aborted subagent branch '{target}' (recorded in swarm:killed:{target})."),
            Locale::ZhCn => format!("已中止子代理分支 '{target}'（已记录至 swarm:killed:{target}）。"),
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
                "scenario_id": scenario_id,
                "roles": roles,
            }),
        )
        .await?;
        let message = match ctx.locale {
            Locale::EnUs => format!(
                "Switched team preset to '{}' (scenario={}, roles={}).",
                preset.as_str(),
                scenario_id,
                roles.join(", ")
            ),
            Locale::ZhCn => format!(
                "已切换编队预设为 '{}'（场景={}, 角色={}）。",
                preset.as_str(),
                scenario_id,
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
        write_working_fact(
            ctx.blackboard.as_ref(),
            "swarm:retest".to_owned(),
            json!({
                "target": target,
                "scenario_id": ctx.scenario_id,
                "session_id": ctx.session_id.as_str(),
            }),
        )
        .await?;
        let message = match (ctx.locale, target) {
            (Locale::EnUs, Some(t)) => format!("Triggered targeted retest for '{t}' (swarm:retest)."),
            (Locale::EnUs, None) => "Triggered verification retest (swarm:retest).".to_owned(),
            (Locale::ZhCn, Some(t)) => format!("已触发目标 '{t}' 的复测验证（swarm:retest）。"),
            (Locale::ZhCn, None) => "已触发全量复测验证（swarm:retest）。".to_owned(),
        };
        Ok(BackendActionResult {
            accepted: true,
            message,
            target_id: target.map(str::to_owned),
        })
    }

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String> {
        let entries = ctx
            .blackboard
            .list(BlackboardQuery {
                layer: None,
                kind: None,
                prefix: None,
                top_k: 64,
            })
            .await
            .map_err(|e| e.to_string())?;
        let findings = entries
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
                let _ = write!(
                    out,
                    "  blackboard: {} entry/entries ({} finding(s))",
                    entries.len(),
                    findings
                );
            }
            Locale::ZhCn => {
                let _ = writeln!(
                    out,
                    "Swarm 执行拓扑图 [场景={}, 主控={}, 不可信模式={}]:",
                    ctx.scenario_id, ctx.active_role, ctx.untrusted_repo
                );
                let _ = writeln!(out, "  main -> [{}]", nodes.join(" | "));
                let _ = write!(
                    out,
                    "  黑板状态: {} 条目（{} 条发现）",
                    entries.len(),
                    findings
                );
            }
        }
        Ok(out)
    }

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String> {
        write_working_fact(
            ctx.blackboard.as_ref(),
            "swarm:detached".to_owned(),
            json!({
                "session_id": ctx.session_id.as_str(),
                "workdir": ctx.workdir.display().to_string(),
                "mux_fallback": true,
            }),
        )
        .await?;
        let message = match ctx.locale {
            Locale::EnUs => format!(
                "Session '{}' marked for background mux detach (swarm:detached).",
                ctx.session_id
            ),
            Locale::ZhCn => format!(
                "会话 '{}' 已标记为后台复用器分离运行（swarm:detached）。",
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
