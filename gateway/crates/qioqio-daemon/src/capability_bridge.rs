//! Daemon 侧 Capability Loop Bridge：将 Gateway `tool_loop` 与 `CapabilityStore` / `SkillRuntime` /
//! `ToolRuntime` / `CapabilitySyncService` 无缝连接，实现 Web Agent 与增强通道的动态能力执行闭环。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use qioqio_gateway::capability_bridge::{
    CapabilityBridgeDecision, CapabilityLoopBridge, CapabilityRequestMeta, CapabilityToolExecution,
};
use serde_json::Value;

use crate::agents::AgentRegistry;
use crate::capabilities::{CapabilityDecision, CapabilityStore, is_builtin_discovery_tool};
use crate::capability_sync::CapabilitySyncService;
use crate::tool_runtime::ToolRuntime;

pub struct DaemonCapabilityBridge {
    capabilities: Arc<CapabilityStore>,
    tool_runtime: Arc<ToolRuntime>,
    sync: Arc<CapabilitySyncService>,
    agents: Arc<AgentRegistry>,
    plane: Arc<qioqio_gateway::PolicyPlane>,
}

impl DaemonCapabilityBridge {
    #[must_use]
    pub fn new(
        capabilities: Arc<CapabilityStore>,
        tool_runtime: Arc<ToolRuntime>,
        sync: Arc<CapabilitySyncService>,
        agents: Arc<AgentRegistry>,
        plane: Arc<qioqio_gateway::PolicyPlane>,
    ) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            tool_runtime,
            sync,
            agents,
            plane,
        })
    }

    async fn execute_tool_inner(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        site_domain: Option<&str>,
        tool_name: &str,
        arguments: Value,
        cancel_rx: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> CapabilityToolExecution {
        let res = self
            .tool_runtime
            .execute_tool_with_options(
                tool_name,
                arguments,
                Some(session_id),
                agent_id,
                site_domain,
                None,
                cancel_rx,
                crate::approvals::ApprovalMode::default(),
            )
            .await;
        if res.ok
            && res.tool_name == "qioqio.skills.load"
            && let Some(sid) = res.output.get("skillId").and_then(Value::as_str)
        {
            self.sync.record_loaded_skill(session_id, sid);
        }
        CapabilityToolExecution {
            ok: res.ok,
            tool_name: res.tool_name,
            output: res.output,
            error: res.error,
            truncated: res.truncated,
            duration_ms: res.duration_ms,
        }
    }
}

impl CapabilityLoopBridge for DaemonCapabilityBridge {
    fn should_enhance(&self, meta: &CapabilityRequestMeta) -> CapabilityBridgeDecision {
        let snap = self.capabilities.snapshot();
        if !snap.governance.policies.global.tools_enabled {
            return CapabilityBridgeDecision::Passthrough;
        }

        // 1. 解析是否匹配已注册且授权的 Web Agent，或显式开启增强头的本地/兼容客户端。
        let web_targets = self.agents.registered_web_targets();
        let site_domain = [
            (!meta.web_domain.is_empty()).then_some(meta.web_domain.as_str()),
            meta.origin_host.as_deref(),
            meta.referer_host.as_deref(),
            (!meta.host.is_empty()).then_some(meta.host.as_str()),
        ]
        .into_iter()
        .flatten()
        .find_map(|cand| {
            let norm = cand.trim().to_ascii_lowercase();
            web_targets
                .iter()
                .find(|t| {
                    t.mitm_authorized
                        && (domain_eq(&norm, &t.canonical_host)
                            || t.domains.iter().any(|d| domain_eq(&norm, d)))
                })
                .map(|t| t.canonical_host.clone())
        });

        let agent_rec = self.agents.get_stored_agent_policy(&meta.agent_stable_key);
        let agent_id = agent_rec.as_ref().map(|(id, _, _, _)| id.clone());

        if let Some((_, kind, mitm_authorized, ref capability_policy)) = agent_rec {
            if capability_policy.as_deref() == Some("disabled")
                || capability_policy.as_deref() == Some("deny")
            {
                return CapabilityBridgeDecision::Passthrough;
            }
            if kind == qioqio_contract::AgentKind::Web && mitm_authorized != Some(true) {
                return CapabilityBridgeDecision::Passthrough;
            }
        }

        let eligible = meta.enhance_header || site_domain.is_some();
        if !eligible {
            return CapabilityBridgeDecision::Passthrough;
        }

        let agent_reg_pol = agent_rec.as_ref().and_then(|(_, _, _, pol)| pol.clone());

        let mut callable_tools: Vec<_> = snap
            .tools
            .iter()
            .filter_map(|t| {
                if !t.has_handler {
                    return None;
                }
                let eval = self.capabilities.evaluate_tool_policy(
                    &t.id,
                    agent_id.as_deref(),
                    site_domain.as_deref(),
                    agent_reg_pol.as_deref(),
                );
                if eval.decision == CapabilityDecision::Deny {
                    None
                } else {
                    Some((t, eval.decision == CapabilityDecision::Ask))
                }
            })
            .collect();
        if callable_tools.is_empty() {
            return CapabilityBridgeDecision::Passthrough;
        }
        // Pin built-in discovery tools first so large MCP catalogs never crowd out skills/tools discovery.
        callable_tools.sort_by_key(|(t, _)| !is_builtin_discovery_tool(t));

        let callable_skills: Vec<_> = snap
            .skills
            .iter()
            .filter_map(|s| {
                let eval = self.capabilities.evaluate_skill_policy(
                    &s.id,
                    agent_id.as_deref(),
                    site_domain.as_deref(),
                    agent_reg_pol.as_deref(),
                );
                if eval.decision == CapabilityDecision::Deny {
                    None
                } else {
                    Some((s, eval.decision == CapabilityDecision::Ask))
                }
            })
            .collect();

        let _ = self.sync.register_or_touch_session(
            &meta.session_id,
            agent_id.as_deref(),
            site_domain.as_deref(),
        );

        let tool_lines: Vec<String> = callable_tools
            .iter()
            .take(24)
            .map(|(t, req_approval)| {
                let suffix = if *req_approval {
                    " [requires approval]"
                } else {
                    ""
                };
                format!("- {} ({}){} : {}", t.name, t.origin, suffix, t.description)
            })
            .collect();
        let skill_hints: Vec<String> = callable_skills
            .iter()
            .take(12)
            .map(|(s, req_approval)| {
                if *req_approval {
                    format!("{} [{} | requires approval]", s.name, s.id)
                } else {
                    format!("{} [{}]", s.name, s.id)
                }
            })
            .collect();

        let preamble = format!(
            "[QioQio Dynamic Capabilities v1 (rev {})]\n\
When you need real runtime tools or on-demand Skills, emit ONLY this protocol block:\n\
<<<QIOQIO_TOOL_CALL>>>\n\
{{\"protocol\":\"qioqio.tool.v1\",\"id\":\"call_1\",\"name\":\"TOOL_NAME\",\"arguments\":{{}}}}\n\
<<<END_QIOQIO_TOOL_CALL>>>\n\
Wait for <<<QIOQIO_TOOL_RESULT>>> before answering the user. Never fabricate tool outputs.\n\
Callable Tools ({}):\n{}\n\
On-Demand Skills ({}): use `qioqio.skills.search` / `qioqio.skills.load` when relevant ({}).",
            snap.capability_revision,
            callable_tools.len(),
            tool_lines.join("\n"),
            callable_skills.len(),
            if skill_hints.is_empty() {
                "none".to_string()
            } else {
                skill_hints.join(", ")
            },
        );

        CapabilityBridgeDecision::Enhance {
            session_id: meta.session_id.clone(),
            agent_id,
            site_domain,
            preamble,
        }
    }

    fn current_revision(&self) -> u64 {
        self.capabilities.snapshot().capability_revision
    }

    fn session_delta_notice(&self, session_id: &str) -> Option<String> {
        self.sync
            .sync_delta_for_session(session_id)
            .map(|d| d.compact_notice)
    }

    fn is_traffic_normal(&self) -> bool {
        self.plane.traffic_mode() == qioqio_contract::GlobalTrafficMode::NormalRouting
    }

    fn execute_tool<'a>(
        &'a self,
        session_id: &'a str,
        agent_id: Option<&'a str>,
        site_domain: Option<&'a str>,
        tool_name: &'a str,
        arguments: Value,
    ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
        Box::pin(async move {
            self.execute_tool_inner(
                session_id,
                agent_id,
                site_domain,
                tool_name,
                arguments,
                None,
            )
            .await
        })
    }

    fn execute_tool_cancellable<'a>(
        &'a self,
        session_id: &'a str,
        agent_id: Option<&'a str>,
        site_domain: Option<&'a str>,
        tool_name: &'a str,
        arguments: Value,
        cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
        Box::pin(async move {
            self.execute_tool_inner(
                session_id,
                agent_id,
                site_domain,
                tool_name,
                arguments,
                Some(cancel_rx),
            )
            .await
        })
    }
}

fn domain_eq(host: &str, domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
}
