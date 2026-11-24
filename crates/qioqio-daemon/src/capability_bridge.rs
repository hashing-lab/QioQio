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
use crate::capabilities::CapabilityStore;
use crate::capability_sync::CapabilitySyncService;
use crate::tool_runtime::ToolRuntime;

pub struct DaemonCapabilityBridge {
    capabilities: Arc<CapabilityStore>,
    tool_runtime: Arc<ToolRuntime>,
    sync: Arc<CapabilitySyncService>,
    agents: Arc<AgentRegistry>,
}

impl DaemonCapabilityBridge {
    #[must_use]
    pub fn new(
        capabilities: Arc<CapabilityStore>,
        tool_runtime: Arc<ToolRuntime>,
        sync: Arc<CapabilitySyncService>,
        agents: Arc<AgentRegistry>,
    ) -> Arc<Self> {
        Arc::new(Self {
            capabilities,
            tool_runtime,
            sync,
            agents,
        })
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

        // 检查站点头策略与客户端策略是否禁止工具
        if let Some(ref dom) = site_domain {
            let d_l = dom.to_ascii_lowercase();
            if snap
                .governance
                .policies
                .websites
                .iter()
                .any(|w| w.enabled && domain_eq(&d_l, &w.domain) && w.tool_policy == "deny")
            {
                return CapabilityBridgeDecision::Passthrough;
            }
        }
        if let Some(ref aid) = agent_id
            && snap
                .governance
                .policies
                .agent_clients
                .iter()
                .any(|a| a.enabled && &a.agent_id == aid && a.tool_policy == "deny")
        {
            return CapabilityBridgeDecision::Passthrough;
        }

        let callable_tools: Vec<_> = snap
            .tools
            .iter()
            .filter(|t| {
                t.callable
                    && t.has_handler
                    && self
                        .capabilities
                        .check_tool_callable(&t.id, agent_id.as_deref(), site_domain.as_deref())
                        .is_ok()
            })
            .collect();
        if callable_tools.is_empty() {
            return CapabilityBridgeDecision::Passthrough;
        }

        let callable_skills: Vec<_> = snap
            .skills
            .iter()
            .filter(|s| {
                s.callable
                    && self
                        .capabilities
                        .check_skill_callable(&s.id, agent_id.as_deref(), site_domain.as_deref())
                        .is_ok()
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
            .map(|t| format!("- {} ({}) : {}", t.name, t.origin, t.description))
            .collect();
        let skill_hints: Vec<String> = callable_skills
            .iter()
            .take(12)
            .map(|s| format!("{} [{}]", s.name, s.id))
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

    fn execute_tool<'a>(
        &'a self,
        session_id: &'a str,
        agent_id: Option<&'a str>,
        site_domain: Option<&'a str>,
        tool_name: &'a str,
        arguments: Value,
    ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
        Box::pin(async move {
            let res = self
                .tool_runtime
                .execute_tool(
                    tool_name,
                    arguments,
                    Some(session_id),
                    agent_id,
                    site_domain,
                    None,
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
        })
    }
}

fn domain_eq(host: &str, domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
}
