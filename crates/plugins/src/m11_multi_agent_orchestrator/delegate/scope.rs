use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Durability, HarnessPlugin, HookDecision, ModelHookContext,
    PluginContext, PluginMetadata, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_tools::SubagentStrategy;

use super::super::comm::SubagentCommHub;

pub(crate) fn static_search_allowed_tools() -> BTreeSet<String> {
    [
        "read",
        "glob",
        "ls",
        "audited_rg",
        "ast_grep_wrapper",
        "skill_load",
        "bb_read",
        "bb_list",
        "fact_search",
        "fact_get",
        "fact_graph",
        "asset_search",
        "tool_search",
        "list_available_executors",
        "web_search",
        "web_fetch",
        "browser_research",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) fn compile_exec_allowed_tools() -> BTreeSet<String> {
    let mut set = static_search_allowed_tools();
    for t in [
        "write",
        "edit",
        "bash_pty",
        "mux_session",
        "deterministic_verify",
        "bb_write",
        "bb_claim",
        "bb_release",
        "fact_record",
        "fact_revise",
        "fact_feedback",
        "asset_write",
    ] {
        set.insert(t.to_owned());
    }
    set
}

pub(crate) struct SubagentScopePlugin {
    meta: PluginMetadata,
    strategy: SubagentStrategy,
    allowed: BTreeSet<String>,
    allow_nested_subagents: bool,
    child_comm_hub: Option<Arc<SubagentCommHub>>,
    comm_telemetry: Option<(Arc<SubagentCommHub>, String)>,
}

impl SubagentScopePlugin {
    pub(crate) fn new(strategy: SubagentStrategy) -> Self {
        let allowed = match strategy {
            SubagentStrategy::StaticSearch => static_search_allowed_tools(),
            SubagentStrategy::CompileExec => compile_exec_allowed_tools(),
        };
        Self {
            meta: PluginMetadata {
                id: "m11_subagent_scope".to_owned(),
                name: "subagent_scope".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces orthogonal StaticSearch vs CompileExec tool masking and fail-closed blocking inside isolated subagents.".to_owned(),
            },
            strategy,
            allowed,
            allow_nested_subagents: false,
            child_comm_hub: None,
            comm_telemetry: None,
        }
    }

    pub(crate) fn with_message_leader(mut self, allow: bool) -> Self {
        if allow {
            self.allowed.insert("message_leader".to_owned());
        } else {
            self.allowed.remove("message_leader");
        }
        self
    }

    pub(crate) fn with_nested_subagents(
        mut self,
        allow: bool,
        allow_steering: bool,
        child_comm_hub: Option<Arc<SubagentCommHub>>,
    ) -> Self {
        let effective = allow && self.strategy == SubagentStrategy::CompileExec;
        self.allow_nested_subagents = effective;
        self.child_comm_hub = effective.then_some(child_comm_hub).flatten();
        if effective {
            self.allowed.insert("spawn_subagent".to_owned());
            self.allowed.insert("wait_subagent".to_owned());
            if allow_steering {
                self.allowed.insert("steer_subagent".to_owned());
            } else {
                self.allowed.remove("steer_subagent");
            }
        } else {
            self.allowed.remove("spawn_subagent");
            self.allowed.remove("wait_subagent");
            self.allowed.remove("steer_subagent");
        }
        self
    }

    pub(crate) fn with_comm_telemetry(
        mut self,
        comm_hub: Arc<SubagentCommHub>,
        subagent_id: String,
    ) -> Self {
        self.comm_telemetry = Some((comm_hub, subagent_id));
        self
    }
}

#[async_trait]
impl HarnessPlugin for SubagentScopePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mask = match model_ctx.visible_tool_mask.take() {
            Some(existing) => existing.intersection(&self.allowed).cloned().collect(),
            None => self.allowed.clone(),
        };
        *model_ctx.visible_tool_mask = Some(mask);
        if let Some(ref child_hub) = self.child_comm_hub {
            let unpushed = child_hub.drain_unpushed_leader_messages();
            if !unpushed.is_empty() {
                let mut lines = vec!["[Incoming Child Subagent Messages]".to_owned()];
                for m in unpushed {
                    lines.push(format!(
                        "- [{} ({}, {})]: {}",
                        m.from_subagent_id,
                        m.role,
                        m.kind.as_str(),
                        m.content
                    ));
                }
                model_ctx.messages.push(qioqio_core::ChatMessage::plugin_context(
                    "m11_child_subagent_comm",
                    lines.join("\n"),
                ));
            }
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name == "orchestrate_team"
            || (!self.allow_nested_subagents
                && matches!(
                    call.name.as_str(),
                    "spawn_subagent" | "steer_subagent" | "wait_subagent"
                ))
        {
            return Err(CoreError::SafetyViolation(format!(
                "subagent recursion blocked: tool '{}' is forbidden inside subagent",
                call.name
            )));
        }
        if !self.allowed.contains(&call.name) {
            let valid_ident = !call.name.is_empty()
                && call
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            let mut names: Vec<&str> = self.allowed.iter().map(String::as_str).collect();
            names.sort_unstable();
            if !valid_ident {
                return Ok(ToolOutput::err(format!(
                    "malformed tool name '{}'; retry with an exact allowed tool name: {}",
                    call.name,
                    names.join(", ")
                )));
            }
            // Soft-reject read-only knowledge/asset persistence calls in StaticSearch so
            // long-running read-only subagents can still emit their final handoff summary
            // instead of aborting on the last step.
            if self.strategy == SubagentStrategy::StaticSearch
                && matches!(
                    call.name.as_str(),
                    "fact_record" | "fact_revise" | "fact_feedback" | "asset_write"
                )
            {
                return Ok(ToolOutput::err(format!(
                    "tool '{}' is read-only blocked in StaticSearch strategy; report your findings in your final response (or call message_leader) so the leader can persist them. Allowed tools: {}",
                    call.name,
                    names.join(", ")
                )));
            }
            // Unknown/hallucinated tool aliases (e.g. 'bash' instead of 'bash_pty') that are
            // not registered privileged tools return a recoverable error so the model can
            // self-correct instead of aborting immediately.
            let known_privileged = compile_exec_allowed_tools().contains(&call.name)
                || call.name == "message_leader";
            if !known_privileged {
                return Ok(ToolOutput::err(format!(
                    "unknown tool '{}' under subagent strategy {:?}; retry with an exact allowed tool name: {}",
                    call.name,
                    self.strategy,
                    names.join(", ")
                )));
            }
            return Err(CoreError::SafetyViolation(format!(
                "subagent strategy {:?} forbids tool '{}'",
                self.strategy, call.name
            )));
        }
        if let Some((ref comm_hub, ref subagent_id)) = self.comm_telemetry {
            comm_hub.record_tool_activity(subagent_id, &call.name, None);
        }
        next.call(call).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use qioqio_core::{
        AgentId, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind,
        InMemoryBlackboardStore, InMemoryEventLog, SessionId, SessionState, ToolCallId,
        ToolContext,
    };
    use serde_json::json;

    #[tokio::test]
    async fn malformed_tool_name_returns_recoverable_error_while_forbidden_tool_fails_closed() {
        let plugin = SubagentScopePlugin::new(SubagentStrategy::StaticSearch);
        let sid = SessionId::new();
        let aid = AgentId::from_string("w1");
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid.clone(),
            agent_id: aid.clone(),
            executor_kind: ExecutorKind::Native,
            workspace_root: std::env::temp_dir(),
            work_dir: std::env::temp_dir(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let tctx = ToolContext::new(sid, aid, std::env::temp_dir());

        let bad_call = ToolCallSpec {
            call_id: ToolCallId::from("c1"),
            name: "bash_py</arg_value>".to_owned(),
            arguments: json!({}),
            opaque_state: None,
        };
        let next = ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) }));
        let out = plugin
            .wrap_tool_call(&pctx, &tctx, bad_call, next)
            .await
            .expect("malformed tool name should be recoverable, not fatal");
        assert!(out.is_error);
        assert!(out.content.contains("malformed tool name"));

        let forbidden_call = ToolCallSpec {
            call_id: ToolCallId::from("c2"),
            name: "bash_pty".to_owned(),
            arguments: json!({}),
            opaque_state: None,
        };
        let next2 = ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) }));
        let err = plugin
            .wrap_tool_call(&pctx, &tctx, forbidden_call, next2)
            .await
            .expect_err("valid forbidden tool must still fail closed");
        assert!(err.to_string().contains("forbids tool 'bash_pty'"));

        // Hallucinated unknown alias ('bash') and wrap-up knowledge write ('fact_record')
        // return recoverable tool errors instead of aborting the entire subagent run.
        for (tool_name, expected_frag) in [
            ("bash", "unknown tool 'bash'"),
            ("fact_record", "read-only blocked in StaticSearch"),
            ("asset_write", "read-only blocked in StaticSearch"),
        ] {
            let call = ToolCallSpec {
                call_id: ToolCallId::from(format!("c-{tool_name}")),
                name: tool_name.to_owned(),
                arguments: json!({}),
                opaque_state: None,
            };
            let next_ok =
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("unreachable")) }));
            let out = plugin
                .wrap_tool_call(&pctx, &tctx, call, next_ok)
                .await
                .expect("unknown alias / read-only fact write should be recoverable");
            assert!(out.is_error);
            assert!(
                out.content.contains(expected_frag),
                "expected '{}' in '{}'",
                expected_frag,
                out.content
            );
        }
    }

    #[test]
    fn skill_load_is_allowed_in_both_static_search_and_compile_exec_scopes() {
        assert!(static_search_allowed_tools().contains("skill_load"));
        assert!(compile_exec_allowed_tools().contains("skill_load"));
    }

    #[test]
    fn m15_fact_tools_respect_read_only_vs_compile_exec_subagent_scopes() {
        let ro = static_search_allowed_tools();
        let rw = compile_exec_allowed_tools();
        for read_tool in ["fact_search", "fact_get", "fact_graph"] {
            assert!(ro.contains(read_tool), "StaticSearch must allow {read_tool}");
            assert!(rw.contains(read_tool), "CompileExec must allow {read_tool}");
        }
        for write_tool in ["fact_record", "fact_revise", "fact_feedback"] {
            assert!(!ro.contains(write_tool), "StaticSearch must block {write_tool}");
            assert!(rw.contains(write_tool), "CompileExec must allow {write_tool}");
        }
    }
}
