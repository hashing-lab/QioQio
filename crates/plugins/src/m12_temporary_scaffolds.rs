use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, CoreResult, Durability, HarnessPlugin,
    HookDecision, LlmResponse, PluginContext, PluginMetadata, SessionId, StopContext,
    ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, canonical_json_string, fnv1a_hex,
};
use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m12_temporary_scaffolds";
pub const SCAFFOLD_INTRODUCED_AT: &str = "2026-11-26";
pub const SCAFFOLD_EXPIRES_AT: &str = "2027-02-24";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TemporaryScaffoldsConfig {
    pub enable_loop_detection: bool,
    pub loop_repeat_threshold: usize,
    pub loop_window_size: usize,
    pub max_loop_interventions: usize,
    pub enable_reflector: bool,
    pub max_reflections_per_streak: usize,
    pub enable_pre_completion_checklist: bool,
    pub checklist_items: Vec<String>,
    pub write_tool_names: Vec<String>,
    pub verify_tool_names: Vec<String>,
}

impl Default for TemporaryScaffoldsConfig {
    fn default() -> Self {
        Self {
            enable_loop_detection: true,
            loop_repeat_threshold: 3,
            loop_window_size: 8,
            max_loop_interventions: 2,
            enable_reflector: true,
            max_reflections_per_streak: 1,
            enable_pre_completion_checklist: true,
            checklist_items: vec![
                "Verify modified files compile and relevant tests pass".to_owned(),
                "Confirm no unresolved TODO/FIXME/unimplemented! placeholders remain".to_owned(),
            ],
            write_tool_names: vec![
                "write".to_owned(),
                "edit".to_owned(),
            ],
            verify_tool_names: vec![
                "deterministic_verify".to_owned(),
                "bash_pty".to_owned(),
                "critic_review".to_owned(),
                "verify_citations".to_owned(),
            ],
        }
    }
}

#[derive(Default)]
struct ScaffoldSessionTracker {
    recent_tool_hashes: VecDeque<String>,
    recent_model_hashes: VecDeque<String>,
    loop_interventions: usize,
    consecutive_tool_errors: usize,
    reflections_used: usize,
    had_edits: bool,
    verified_after_edit: bool,
}

pub struct TemporaryScaffoldsPlugin {
    meta: PluginMetadata,
    config: TemporaryScaffoldsConfig,
    trackers: Mutex<HashMap<(SessionId, AgentId), ScaffoldSessionTracker>>,
}

impl TemporaryScaffoldsPlugin {
    pub fn new(config: TemporaryScaffoldsConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "temporary_scaffolds".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Scaffold {
                    introduced_at: SCAFFOLD_INTRODUCED_AT.to_owned(),
                    expires_at: SCAFFOLD_EXPIRES_AT.to_owned(),
                    rationale: "90-day temporary LoopDetection, Reflector, and PreCompletionChecklist scaffolds for Deletion Test ablation.".to_owned(),
                },
                description: "Temporary 90-day scaffold bundle (LoopDetection, Reflector, PreCompletionChecklist) with zero tools and zero pinned_constraints residue.".to_owned(),
            },
            config,
            trackers: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> &TemporaryScaffoldsConfig {
        &self.config
    }

    fn key(ctx: &PluginContext) -> (SessionId, AgentId) {
        (ctx.session_id.clone(), ctx.agent_id.clone())
    }
}

impl Default for TemporaryScaffoldsPlugin {
    fn default() -> Self {
        Self::new(TemporaryScaffoldsConfig::default())
    }
}

fn push_bounded(queue: &mut VecDeque<String>, item: String, max_len: usize) {
    if max_len == 0 {
        return;
    }
    while queue.len() >= max_len {
        queue.pop_front();
    }
    queue.push_back(item);
}

#[async_trait]
impl HarnessPlugin for TemporaryScaffoldsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    // Intentionally registers ZERO tools and NEVER calls session.pin_constraint so
    // unload_scaffolds / --disable-scaffolds leaves zero residue.

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if let Durability::Scaffold { expires_at, .. } = &self.meta.durability
            && let Ok(exp_date) = NaiveDate::parse_from_str(expires_at, "%Y-%m-%d")
            && Utc::now().date_naive() > exp_date
        {
            tracing::warn!(
                plugin_id = PLUGIN_ID,
                expires_at = %expires_at,
                "90-day temporary scaffold has passed its expiration date; run Deletion Test"
            );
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
        let call_hash = fnv1a_hex(
            format!("{}:{}", call.name, canonical_json_string(&call.arguments)).as_bytes(),
        );
        let tool_name = call.name.clone();

        let mut out = next.call(call).await?;

        let mut loop_warn = false;
        if let Ok(mut guard) = self.trackers.lock() {
            let tracker = guard.entry(Self::key(ctx)).or_default();

            if self.config.enable_loop_detection {
                push_bounded(
                    &mut tracker.recent_tool_hashes,
                    call_hash.clone(),
                    self.config.loop_window_size,
                );
                let count = tracker
                    .recent_tool_hashes
                    .iter()
                    .filter(|h| *h == &call_hash)
                    .count();
                if count >= self.config.loop_repeat_threshold.max(2) {
                    loop_warn = true;
                }
            }

            if out.is_error {
                tracker.consecutive_tool_errors = tracker.consecutive_tool_errors.saturating_add(1);
            } else {
                tracker.consecutive_tool_errors = 0;
                tracker.reflections_used = 0;
                if self.config.write_tool_names.iter().any(|w| w == &tool_name) {
                    tracker.had_edits = true;
                    tracker.verified_after_edit = false;
                } else if self.config.verify_tool_names.iter().any(|v| v == &tool_name) {
                    tracker.verified_after_edit = true;
                }
            }
        }

        if loop_warn {
            out.content.push_str(
                "\n\n[LoopDetection] Identical tool call repeated multiple times; try a different approach or stop repeating the same arguments.",
            );
        }

        Ok(out)
    }

    async fn after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        let tool_sigs: Vec<(&str, &serde_json::Value)> = resp
            .tool_calls
            .iter()
            .map(|c| (c.name.as_str(), &c.arguments))
            .collect();
        let model_sig = fnv1a_hex(
            serde_json::to_string(&(&resp.content, &tool_sigs))
                .unwrap_or_default()
                .as_bytes(),
        );

        let Ok(mut guard) = self.trackers.lock() else {
            return Ok(HookDecision::Continue);
        };
        let tracker = guard.entry(Self::key(ctx)).or_default();

        if self.config.enable_loop_detection {
            push_bounded(
                &mut tracker.recent_model_hashes,
                model_sig.clone(),
                self.config.loop_window_size,
            );
            let repeats = tracker
                .recent_model_hashes
                .iter()
                .filter(|h| *h == &model_sig)
                .count();
            if repeats >= self.config.loop_repeat_threshold.max(2)
                && tracker.loop_interventions < self.config.max_loop_interventions
            {
                tracker.loop_interventions = tracker.loop_interventions.saturating_add(1);
                return Ok(HookDecision::Retry {
                    feedback: "[LoopDetection] Identical model step repeated; change strategy rather than repeating the previous action.".to_owned(),
                });
            }
        }

        if self.config.enable_reflector
            && tracker.consecutive_tool_errors > 0
            && resp.tool_calls.is_empty()
            && tracker.reflections_used < self.config.max_reflections_per_streak
        {
            tracker.reflections_used = tracker.reflections_used.saturating_add(1);
            return Ok(HookDecision::Retry {
                feedback: "[Reflector] Tool errors occurred earlier in this streak; inspect the error output and verify before concluding.".to_owned(),
            });
        }

        Ok(HookDecision::Continue)
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if !self.config.enable_pre_completion_checklist || stop_ctx.stop_retry_count > 0 {
            return Ok(HookDecision::Continue);
        }

        let unverified_edits = self
            .trackers
            .lock()
            .ok()
            .and_then(|g| g.get(&Self::key(ctx)).map(|t| t.had_edits && !t.verified_after_edit))
            .unwrap_or(false);

        let last_resp = stop_ctx.last_response.as_deref().unwrap_or("").trim();
        let has_unresolved_markers = last_resp.is_empty()
            || last_resp.contains("TODO")
            || last_resp.contains("FIXME")
            || last_resp.contains("unimplemented!");

        if unverified_edits || has_unresolved_markers {
            let items = self.config.checklist_items.join("; ");
            return Ok(HookDecision::Retry {
                feedback: format!(
                    "[PreCompletionChecklist] Before finishing, confirm: {items}"
                ),
            });
        }

        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if let Ok(mut guard) = self.trackers.lock() {
            guard.remove(&Self::key(ctx));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentTask, BudgetLimits, DefaultSessionState, EventLog, EventPayload, ExecutionContext,
        FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
        LlmRequest, PluginManager, RunTermination, SessionState, TokenUsage, Tool, ToolCallId,
        ToolRegistry, ToolSpec,
    };
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, RwLock as StdRwLock};

    struct StubTool {
        name: String,
        fail: bool,
    }

    #[async_trait]
    impl Tool for StubTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "stub", BTreeMap::new())
        }

        async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            if self.fail {
                Ok(ToolOutput::err("stub error"))
            } else {
                Ok(ToolOutput::ok("stub ok"))
            }
        }
    }

    struct ScriptedLlm {
        responses: Mutex<VecDeque<LlmResponse>>,
    }

    #[async_trait]
    impl LlmProvider for ScriptedLlm {
        fn provider_id(&self) -> &str {
            "m12-mock"
        }

        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            Ok(self.responses.lock().unwrap().pop_front().unwrap())
        }
    }

    #[tokio::test]
    async fn m12_loop_reflector_checklist_expiry_and_zero_residue() {
        let plugin = Arc::new(TemporaryScaffoldsPlugin::default());
        assert!(plugin.tools().is_empty());
        match &plugin.metadata().durability {
            Durability::Scaffold {
                introduced_at,
                expires_at,
                ..
            } => {
                let d1 = NaiveDate::parse_from_str(introduced_at, "%Y-%m-%d").unwrap();
                let d2 = NaiveDate::parse_from_str(expires_at, "%Y-%m-%d").unwrap();
                assert_eq!((d2 - d1).num_days(), 90);
            }
            other => panic!("expected Scaffold durability, got {other:?}"),
        }

        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(StubTool {
            name: "write".to_owned(),
            fail: false,
        }))
        .unwrap();
        reg.register_builtin(Arc::new(StubTool {
            name: "failing_tool".to_owned(),
            fail: true,
        }))
        .unwrap();

        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin, &mut reg).unwrap();

        // Test LoopDetection + Reflector + PreCompletionChecklist in HarnessEngine
        let llm = Arc::new(ScriptedLlm {
            responses: Mutex::new(VecDeque::from([
                // 3 identical write tool calls -> LoopDetection triggers on 3rd tool result
                LlmResponse {
                    model: "m".to_owned(),
                    content: "step".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c1"),
                        "write",
                        serde_json::json!({"k": 1}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "step".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c2"),
                        "write",
                        serde_json::json!({"k": 1}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                LlmResponse {
                    model: "m".to_owned(),
                    content: "step".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c3"),
                        "write",
                        serde_json::json!({"k": 1}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                // Trigger failing_tool -> consecutive_tool_errors = 1
                LlmResponse {
                    model: "m".to_owned(),
                    content: "trying".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c4"),
                        "failing_tool",
                        serde_json::json!({}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                },
                // Try to finish right after error -> Reflector catches once via after_model Retry!
                LlmResponse {
                    model: "m".to_owned(),
                    content: "all good".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
                // Next turn finishes -> PreCompletionChecklist catches unverified edits once on on_stop (retry 0 -> retry 1)
                LlmResponse {
                    model: "m".to_owned(),
                    content: "TODO: check tests".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
                // Final turn after checklist feedback passes (stop_retry_count == 1)
                LlmResponse {
                    model: "m".to_owned(),
                    content: "Verified complete".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ])),
        });

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            pm.clone(),
            Arc::new(StdRwLock::new(reg)),
        );
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: std::path::PathBuf::from("."),
            work_dir: std::path::PathBuf::from("."),
            session: session.clone(),
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };

        let outcome = engine
            .run(
                AgentTask {
                    task_id: qioqio_core::TaskId::new(),
                    prompt: "Run task".to_owned(),
                    role: "dev".to_owned(),
                    static_system_prefix: "SYS".to_owned(),
                    model: "m".to_owned(),
                    budget: BudgetLimits::default(),
                    metadata: BTreeMap::new(),
                },
                &ctx,
            )
            .await
            .unwrap();
        assert!(outcome.verified);
        assert_eq!(outcome.termination, RunTermination::Completed);
        assert!(session.pinned_constraints().await.is_empty());

        let events = log.all_events().await.unwrap();
        assert!(events.iter().any(|e| match &e.payload {
            EventPayload::ToolResult { output, .. } => output.content.contains("[LoopDetection]"),
            EventPayload::HookDecision { plugin_id, decision, reason: Some(r), .. } => {
                plugin_id == PLUGIN_ID && decision == "retry" && r.contains("[LoopDetection]")
            }
            _ => false,
        }));
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::HookDecision { plugin_id, decision, reason: Some(r), .. }
                if plugin_id == PLUGIN_ID && decision == "retry" && r.contains("[Reflector]")
        )));
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::HookDecision { plugin_id, decision, reason: Some(r), .. }
                if plugin_id == PLUGIN_ID && decision == "retry" && r.contains("[PreCompletionChecklist]")
        )));
    }
}
