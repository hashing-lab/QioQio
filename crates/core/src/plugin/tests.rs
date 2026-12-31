use super::*;
use crate::blackboard::InMemoryBlackboardStore;
use crate::event::InMemoryEventLog;
use crate::model::{FinishReason, ToolSpec};
use crate::session::DefaultSessionState;
use crate::types::{BudgetLimits, TokenUsage, ToolCallId};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Mutex as AsyncMutex;

struct DummyTool(String);

#[async_trait]
impl Tool for DummyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(&self.0, "dummy", BTreeMap::new())
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::ok(&self.0))
    }
}

struct TracePlugin {
    meta: PluginMetadata,
    tools: Vec<String>,
    trace: Arc<AsyncMutex<Vec<String>>>,
    failover_first: bool,
    wipe_pinned: bool,
}

impl TracePlugin {
    fn new(id: &str, durability: Durability, tools: Vec<&str>) -> Self {
        Self {
            meta: PluginMetadata {
                id: id.to_owned(),
                name: id.to_owned(),
                version: "0.1.0".to_owned(),
                durability,
                description: "test plugin".to_owned(),
            },
            tools: tools.into_iter().map(str::to_owned).collect(),
            trace: Arc::new(AsyncMutex::new(Vec::new())),
            failover_first: false,
            wipe_pinned: false,
        }
    }
}

#[async_trait]
impl HarnessPlugin for TracePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.tools
            .iter()
            .map(|name| Arc::new(DummyTool(name.clone())) as Arc<dyn Tool>)
            .collect()
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.trace
            .lock()
            .await
            .push(format!("{}:before_model", self.meta.id));
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        mut req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        self.trace.lock().await.push(format!("{}:in", self.meta.id));
        let res = match next.call(req.clone()).await {
            Ok(ok) => Ok(ok),
            Err(_) if self.failover_first => {
                req.model = "fallback-model".to_owned();
                next.call(req).await
            }
            Err(err) => Err(err),
        };
        self.trace
            .lock()
            .await
            .push(format!("{}:out", self.meta.id));
        res
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.trace.lock().await.push(format!("{}:in", self.meta.id));
        let res = next.call(call).await;
        self.trace
            .lock()
            .await
            .push(format!("{}:out", self.meta.id));
        res
    }

    async fn pre_compact(
        &self,
        _ctx: &PluginContext,
        compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        if self.wipe_pinned {
            compact_ctx.pinned_constraints.clear();
            compact_ctx.compacted_summary = Some("compacted!".to_owned());
        }
        Ok(HookDecision::Continue)
    }
}

fn make_plugin_ctx() -> PluginContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

#[tokio::test]
async fn mount_and_reversible_unmount_leaves_zero_stale_hooks_or_tools() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    let p1 = Arc::new(TracePlugin::new("p1", Durability::Substrate, vec!["tool_p1"]));
    let trace = Arc::clone(&p1.trace);

    mgr.mount(p1.clone(), &mut reg).unwrap();
    assert!(reg.get("tool_p1").is_some());
    assert_eq!(mgr.list().len(), 1);

    let ctx = make_plugin_ctx();
    let mut msgs = Vec::new();
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "sys",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "dev",
    };
    mgr.dispatch_before_model(&ctx, &mut mctx).await.unwrap();
    assert_eq!(trace.lock().await.len(), 1);

    assert!(mgr.unmount("p1", &mut reg).unwrap());
    assert!(reg.get("tool_p1").is_none());
    assert!(mgr.list().is_empty());

    mgr.dispatch_before_model(&ctx, &mut mctx).await.unwrap();
    assert_eq!(trace.lock().await.len(), 1);

    // Remount cleanly
    mgr.mount(p1, &mut reg).unwrap();
    assert!(reg.get("tool_p1").is_some());
    assert_eq!(mgr.list().len(), 1);
}

#[test]
fn mount_rolls_back_partial_tools_on_collision() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(DummyTool("dup_tool".to_owned())))
        .unwrap();

    let p = Arc::new(TracePlugin::new(
        "bad",
        Durability::Capability,
        vec!["ok_tool", "dup_tool"],
    ));
    let err = mgr.mount(p, &mut reg).unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)));
    assert!(reg.get("ok_tool").is_none());
    assert!(mgr.list().is_empty());
}

#[test]
fn unload_scaffolds_removes_only_scaffolds_and_their_tools() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();

    let sub = Arc::new(TracePlugin::new("sub", Durability::Substrate, vec!["t_sub"]));
    let cap = Arc::new(TracePlugin::new("cap", Durability::Capability, vec!["t_cap"]));
    let scaf1 = Arc::new(TracePlugin::new(
        "scaf1",
        Durability::Scaffold {
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "temp".to_owned(),
        },
        vec!["t_scaf1"],
    ));
    let scaf2 = Arc::new(TracePlugin::new(
        "scaf2",
        Durability::Scaffold {
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "temp2".to_owned(),
        },
        vec!["t_scaf2"],
    ));

    mgr.mount(sub, &mut reg).unwrap();
    mgr.mount(cap, &mut reg).unwrap();
    mgr.mount(scaf1, &mut reg).unwrap();
    mgr.mount(scaf2, &mut reg).unwrap();

    let removed = mgr.unload_scaffolds(&mut reg).unwrap();
    assert_eq!(removed, vec!["scaf1", "scaf2"]);
    assert!(reg.contains("t_sub"));
    assert!(reg.contains("t_cap"));
    assert!(!reg.contains("t_scaf1"));
    assert!(!reg.contains("t_scaf2"));
    let remaining: Vec<String> = mgr.list().into_iter().map(|m| m.id).collect();
    assert_eq!(remaining, vec!["sub", "cap"]);
}

#[test]
fn disable_scaffolds_flag_skips_mounting_scaffold_plugins() {
    let mgr = PluginManager::with_disable_scaffolds(3, true);
    let mut reg = ToolRegistry::new();
    let scaf = Arc::new(TracePlugin::new(
        "scaf",
        Durability::Scaffold {
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "temp".to_owned(),
        },
        vec!["t_scaf"],
    ));

    mgr.mount(scaf, &mut reg).unwrap();
    assert!(mgr.list().is_empty());
    assert!(reg.is_empty());
}

#[tokio::test]
async fn onion_middleware_fifo_entry_lifo_exit_order() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    let shared_trace = Arc::new(AsyncMutex::new(Vec::new()));

    let mut p1 = TracePlugin::new("P1", Durability::Substrate, vec![]);
    p1.trace = Arc::clone(&shared_trace);
    let mut p2 = TracePlugin::new("P2", Durability::Substrate, vec![]);
    p2.trace = Arc::clone(&shared_trace);

    mgr.mount(Arc::new(p1), &mut reg).unwrap();
    mgr.mount(Arc::new(p2), &mut reg).unwrap();

    let ctx = make_plugin_ctx();
    let req = LlmRequest {
        model: "m".to_owned(),
        static_system_prefix: "sys".to_owned(),
        messages: vec![],
        tools: vec![],
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    let trace_model = Arc::clone(&shared_trace);
    mgr.dispatch_model_call(&ctx, req, move |r| {
        let t = Arc::clone(&trace_model);
        Box::pin(async move {
            t.lock().await.push("base".to_owned());
            Ok(LlmResponse {
                model: r.model,
                content: "ok".to_owned(),
                reasoning_content: None,
                tool_calls: vec![],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        })
    })
    .await
    .unwrap();

    assert_eq!(
        *shared_trace.lock().await,
        vec!["P1:in", "P2:in", "base", "P2:out", "P1:out"]
    );

    shared_trace.lock().await.clear();
    let tctx = ToolContext::new(SessionId::new(), AgentId::new(), PathBuf::from("."));
    let call = ToolCallSpec::new(ToolCallId::from_string("c1"), "t", json!({}));
    let trace_tool = Arc::clone(&shared_trace);
    mgr.dispatch_tool_call(&ctx, &tctx, call, move |_c| {
        let t = Arc::clone(&trace_tool);
        Box::pin(async move {
            t.lock().await.push("base".to_owned());
            Ok(ToolOutput::ok("done"))
        })
    })
    .await
    .unwrap();

    assert_eq!(
        *shared_trace.lock().await,
        vec!["P1:in", "P2:in", "base", "P2:out", "P1:out"]
    );
}

#[tokio::test]
async fn wrap_model_call_supports_failover_retry() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    let mut p1 = TracePlugin::new("m09", Durability::Substrate, vec![]);
    p1.failover_first = true;
    mgr.mount(Arc::new(p1), &mut reg).unwrap();

    let ctx = make_plugin_ctx();
    let req = LlmRequest {
        model: "primary-model".to_owned(),
        static_system_prefix: "sys".to_owned(),
        messages: vec![],
        tools: vec![],
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let resp = mgr
        .dispatch_model_call(&ctx, req, move |r| {
            let counter = Arc::clone(&calls_ref);
            Box::pin(async move {
                let idx = counter.fetch_add(1, Ordering::SeqCst);
                if idx == 0 {
                    Err(CoreError::Model("primary 503".to_owned()))
                } else {
                    Ok(LlmResponse {
                        model: r.model,
                        content: "fallback ok".to_owned(),
                        reasoning_content: None,
                        tool_calls: vec![],
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        opaque_state: None,
                    })
                }
            })
        })
        .await
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(resp.model, "fallback-model");
    assert_eq!(resp.content, "fallback ok");
}

#[tokio::test]
async fn pre_compact_preserves_pinned_constraints_verbatim() {
    let mgr = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    let mut p = TracePlugin::new("wiper", Durability::Capability, vec![]);
    p.wipe_pinned = true;
    mgr.mount(Arc::new(p), &mut reg).unwrap();

    let ctx = make_plugin_ctx();
    let mut compact_ctx = CompactContext {
        pinned_constraints: vec!["RULE_A".to_owned(), "RULE_B".to_owned()],
        messages: vec![ChatMessage::user("hi")],
        target_token_budget: 1000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };

    mgr.dispatch_pre_compact(&ctx, &mut compact_ctx)
        .await
        .unwrap();
    assert_eq!(
        compact_ctx.pinned_constraints,
        vec!["RULE_A".to_owned(), "RULE_B".to_owned()]
    );
    assert_eq!(compact_ctx.compacted_summary.as_deref(), Some("compacted!"));
}
