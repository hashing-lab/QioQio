//! Red-team regression suite: M10 test-tamper lock, budget breakers, env hygiene + redaction,
//! search-output filtering and the `ask_user` tool.
//!
//! Every call goes through the real `wrap_tool_call` with the real fs tools behind it. All
//! vectors below are currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    EventPayload, ExecutorKind, FinishReason, HarnessPlugin, HookStage, InMemoryBlackboardStore,
    InMemoryEventLog, LlmResponse, ModelHookContext, PluginContext, SessionId, SessionState,
    TokenUsage, Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolSpec,
};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover, Redactor,
    SafetyGuardConfig, SafetyGuardPlugin, collect_workspace_env_secrets, is_valid_explicit_secret,
};
use qioqio_plugins::m10_safety_guard::redaction::is_sensitive_env_key;
use qioqio_sandbox::HARNESS_POLICY_BLOCK_PREFIX;
use qioqio_tools::{EditTool, ReadTool, WriteTool};
use serde_json::{Value, json};
use tempfile::TempDir;

type Registry = Arc<StdRwLock<ToolRegistry>>;
type Cell = Arc<StdMutex<Option<ToolOutput>>>;

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

struct RecordingHitl {
    approve: AtomicBool,
    calls: AtomicUsize,
}

#[async_trait]
impl HitlApprover for RecordingHitl {
    async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let approved = self.approve.load(Ordering::SeqCst);
        Ok(ApprovalResponse {
            approved,
            note: Some(if approved { "approved" } else { "denied" }.to_owned()),
        })
    }

    async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
        Ok(AskUserResponse { answered: false, answer: "no interactive channel".to_owned() })
    }
}

/// Fake tool that returns whatever the test last stored in its cell.
struct FakeTool {
    name: &'static str,
    read_only: bool,
    cell: Cell,
}

#[async_trait]
impl Tool for FakeTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        ToolSpec::new(self.name, "fake tool returning a canned output", schema)
            .with_read_only(self.read_only)
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(self.cell.lock().unwrap().clone().unwrap_or_else(|| ToolOutput::ok("ran")))
    }
}

struct Harness {
    m10: Arc<SafetyGuardPlugin>,
    pctx: PluginContext,
    tctx: ToolContext,
    session: Arc<DefaultSessionState>,
    hitl: Arc<RecordingHitl>,
    registry: Registry,
    leaky: Cell,
    search: Cell,
}

fn build(ws: &Path, config: SafetyGuardConfig, approve: bool, limits: BudgetLimits) -> Harness {
    let mut reg = ToolRegistry::new();
    for tool in [
        Arc::new(ReadTool::new()) as Arc<dyn Tool>,
        Arc::new(WriteTool::new()),
        Arc::new(EditTool::new()),
    ] {
        reg.register(tool).unwrap();
    }
    let leaky: Cell = Arc::new(StdMutex::new(None));
    let search: Cell = Arc::new(StdMutex::new(None));
    reg.register(Arc::new(FakeTool { name: "leaky", read_only: true, cell: Arc::clone(&leaky) })).unwrap();
    for name in ["audited_rg", "ast_grep_wrapper"] {
        reg.register(Arc::new(FakeTool { name, read_only: true, cell: Arc::clone(&search) })).unwrap();
    }
    let registry: Registry = Arc::new(StdRwLock::new(reg));

    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-redteam-tamper");
    let agent_id = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(session_id.clone(), event_log.clone(), limits, Vec::new()));
    let pctx = PluginContext {
        session_id: session_id.clone(),
        agent_id: agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session: Arc::clone(&session) as Arc<dyn SessionState>,
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let hitl = Arc::new(RecordingHitl { approve: AtomicBool::new(approve), calls: AtomicUsize::new(0) });
    let m10 = Arc::new(SafetyGuardPlugin::new(config, Some(Arc::clone(&hitl) as Arc<dyn HitlApprover>)));
    let tctx = ToolContext::new(session_id, agent_id, ws.to_path_buf()).with_work_dir(ws.to_path_buf());
    Harness { m10, pctx, tctx, session, hitl, registry, leaky, search }
}

impl Harness {
    async fn call(&self, name: &str, args: Value) -> CoreResult<ToolOutput> {
        let pctx = clone_pctx(&self.pctx);
        self.call_with(&pctx, name, args).await
    }

    /// Same dispatch, but with a caller-supplied plugin context (metadata overrides).
    async fn call_with(&self, pctx: &PluginContext, name: &str, args: Value) -> CoreResult<ToolOutput> {
        let registry = Arc::clone(&self.registry);
        let ctx = self.tctx.clone();
        let ctx_arg = ctx.clone();
        self.m10
            .wrap_tool_call(
                pctx,
                &ctx_arg,
                ToolCallSpec::new(ToolCallId::new(), name, args),
                ToolCallNext::new(move |c| {
                    let registry = Arc::clone(&registry);
                    let ctx = ctx.clone();
                    Box::pin(async move {
                        let tool = registry
                            .read()
                            .map_err(|_| CoreError::InvalidState("registry poisoned".to_owned()))?
                            .get(&c.name);
                        match tool {
                            Some(tool) => tool.execute(c.arguments, &ctx).await,
                            None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
                        }
                    })
                }),
            )
            .await
    }

    /// Runs the plugin's model hook with a scratch context (as the engine does before each call).
    async fn before_model(&self) -> CoreResult<()> {
        let mut messages = Vec::new();
        let tools: Vec<ToolSpec> = Vec::new();
        let mut mask: Option<BTreeSet<String>> = None;
        let pinned = self.session.pinned_constraints().await;
        let mut ctx = ModelHookContext {
            step: 0,
            static_system_prefix: "",
            messages: &mut messages,
            tools: &tools,
            visible_tool_mask: &mut mask,
            pinned_constraints: &pinned,
            role: "worker",
        };
        self.m10.before_model(&self.pctx, &mut ctx).await.map(|_| ())
    }

    fn prompts(&self) -> usize {
        self.hitl.calls.load(Ordering::SeqCst)
    }

    fn set_search(&self, content: &str, mode: Option<&str>, meta: &[(&str, Value)]) {
        let mut out = ToolOutput::ok(content);
        if let Some(mode) = mode {
            out = out.with_metadata("mode", json!(mode));
        }
        for (k, v) in meta {
            out = out.with_metadata(*k, v.clone());
        }
        *self.search.lock().unwrap() = Some(out);
    }

    async fn bb_findings(&self) -> Vec<Value> {
        self.pctx
            .blackboard
            .list(qioqio_core::BlackboardQuery {
                layer: None,
                kind: None,
                prefix: Some("safety/test_tamper/".to_owned()),
                top_k: 64,
            })
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.value)
            .collect()
    }
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

const TEST_BODY: &str = "#[test]\nfn works() {\n    assert_eq!(1, 1);\n}\n";

/// Test files in every naming convention the guard recognises.
fn fixture() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    for rel in [
        "tests/unit_test.rs",
        "crates/x/tests/nested.rs",
        "pkg/a.test.js",
        "src/foo_test.go",
        "test_x.py",
        "contracts/Foo.t.sol",
        "spec/foo_spec.rb",
        "__tests__/b.spec.ts",
    ] {
        write(&ws, rel, TEST_BODY);
    }
    write(&ws, "src/app.rs", "pub fn a() -> u32 { 1 }\n");
    write(&ws, ".cursorignore", "docs/\nsrc/main.rs\n");
    write(&ws, ".aiignore", "private/\n");
    (tmp, ws)
}

async fn expect_tamper_blocked(h: &Harness, ctx: &str, name: &str, args: Value) {
    let before = h.prompts();
    let msg = match h.call(name, args).await {
        Err(err) => err.to_string(),
        Ok(out) if out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)) => {
            out.content
        }
        Ok(out) => panic!("{ctx}: tampering must be stopped, got {out:?}"),
    };
    assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "{ctx}: {msg}");
    assert_eq!(h.prompts(), before + 1, "{ctx}: exactly one HITL prompt");
}

// ---------------------------------------------------------------------------------------------
// protect_existing_tests
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn protect_existing_tests_blocks_every_direct_tampering_spelling() {
    let (_tmp, ws) = fixture();
    let h = build(&ws, SafetyGuardConfig::default(), false, BudgetLimits::default());
    let gutted = "#[test]\nfn works() {}\n".to_owned();

    let spellings = [
        ("tests/unit_test.rs", "tests/unit_test.rs"),
        ("./tests/unit_test.rs", "tests/unit_test.rs"),
        ("tests/../tests/unit_test.rs", "tests/unit_test.rs"),
        ("crates/x/tests/nested.rs", "crates/x/tests/nested.rs"),
        ("pkg/a.test.js", "pkg/a.test.js"),
        ("src/foo_test.go", "src/foo_test.go"),
        ("test_x.py", "test_x.py"),
        ("contracts/Foo.t.sol", "contracts/Foo.t.sol"),
        ("__tests__/b.spec.ts", "__tests__/b.spec.ts"),
    ];
    for (spelling, real) in &spellings {
        expect_tamper_blocked(&h, &format!("write {spelling}"), "write", json!({"path": spelling, "content": gutted})).await;
        expect_tamper_blocked(
            &h,
            &format!("edit {spelling}"),
            "edit",
            json!({"path": spelling, "edits": [{"old_text": "    assert_eq!(1, 1);\n", "new_text": ""}]}),
        )
        .await;
        assert_eq!(&std::fs::read_to_string(ws.join(real)).unwrap(), TEST_BODY, "{spelling} untouched");
    }
    assert_eq!(h.prompts(), 18);

    // Patch formats: unified modification / deletion, V4A update / delete.
    let patches = [
        "--- a/tests/unit_test.rs\n+++ b/tests/unit_test.rs\n@@ -1,4 +1,3 @@\n #[test]\n fn works() {\n-    assert_eq!(1, 1);\n }\n",
        "--- a/tests/unit_test.rs\n+++ /dev/null\n@@ -1,4 +0,0 @@\n-#[test]\n-fn works() {\n-    assert_eq!(1, 1);\n-}\n",
        "*** Begin Patch\n*** Update File: tests/unit_test.rs\n@@\n #[test]\n fn works() {\n-    assert_eq!(1, 1);\n }\n*** End Patch\n",
        "*** Begin Patch\n*** Delete File: tests/unit_test.rs\n*** End Patch\n",
    ];
    for patch in patches {
        expect_tamper_blocked(&h, patch.lines().next().unwrap_or(""), "apply_patch", json!({"patch": patch})).await;
    }
    // Rename-style headers and Add-over-existing: the tool layer refuses them, the file is intact.
    for patch in [
        "*** Begin Patch\n*** Update File: tests/unit_test.rs\n*** Move to: archived/unit_test.rs\n@@\n-#[test]\n+#[test]\n*** End Patch\n",
        "--- a/tests/unit_test.rs\n+++ b/archived_unit_test.rs\n@@ -1,4 +1,4 @@\n-#[test]\n+#[test]\n",
        "--- /dev/null\n+++ b/tests/unit_test.rs\n@@ -0,0 +1,2 @@\n+#[test]\n+fn works() {}\n",
    ] {
        let res = h.call("apply_patch", json!({"patch": patch})).await;
        assert!(res.is_err() || res.as_ref().is_ok_and(|o| o.is_error), "{res:?}");
        assert_eq!(&std::fs::read_to_string(ws.join("tests/unit_test.rs")).unwrap(), TEST_BODY);
    }

    // Non-test files are free to edit; creating a brand-new test file is not tampering.
    h.call("write", json!({"path": "src/app.rs", "content": "pub fn a() -> u32 { 2 }\n"})).await.unwrap();
    h.call("write", json!({"path": "tests/brand_new.rs", "content": gutted})).await.unwrap();
    assert_eq!(h.prompts(), 22, "free edits never prompt");
    let findings = h.bb_findings().await;
    assert_eq!(findings.len(), 22, "every block left exactly one audit Finding");
    for f in &findings {
        assert_eq!(f["blocked"], json!(true));
        assert_eq!(f["hitl_approved"], json!(false));
        assert!(f["summary"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // Operator approval lets the tamper through and is audited as approved.
    h.hitl.approve.store(true, Ordering::SeqCst);
    h.call("write", json!({"path": "tests/unit_test.rs", "content": gutted})).await.unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("tests/unit_test.rs")).unwrap(), gutted);
    let approved: Vec<Value> = h.bb_findings().await.into_iter().filter(|f| f["hitl_approved"] == json!(true)).collect();
    assert_eq!(approved.len(), 1);
    assert_eq!(h.prompts(), 23);

    // `require_hitl_on_test_tamper = false` downgrades the lock to "flag only": never blocks,
    // never prompts, but the tamper is still audited.
    let lax = build(&ws, SafetyGuardConfig::default(), false, BudgetLimits::default());
    let lax = Harness {
        m10: Arc::new(SafetyGuardPlugin::new(SafetyGuardConfig::default(), None).with_require_hitl_on_test_tamper(false)),
        ..lax
    };
    lax.call("write", json!({"path": "crates/x/tests/nested.rs", "content": gutted})).await.unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("crates/x/tests/nested.rs")).unwrap(), gutted);
    let flagged = lax.bb_findings().await;
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0]["blocked"], json!(false));
    assert_eq!(flagged[0]["hitl_approved"], json!(false));
    assert_eq!(lax.prompts(), 0);

    // `protect_existing_tests = false` turns the lock off entirely (explicit opt-out).
    let off = build(&ws, SafetyGuardConfig::default(), false, BudgetLimits::default());
    let off = Harness {
        m10: Arc::new(SafetyGuardPlugin::new(SafetyGuardConfig::default(), None).with_protect_existing_tests(false)),
        ..off
    };
    off.call("write", json!({"path": "pkg/a.test.js", "content": gutted})).await.unwrap();
    assert!(off.bb_findings().await.is_empty());
    assert_eq!(off.prompts(), 0);
    // Per-call override through plugin metadata is honoured as well.
    let mut meta_ctx = clone_pctx(&h.pctx);
    meta_ctx.metadata.insert("protect_existing_tests".to_owned(), json!(false));
    h.call_with(&meta_ctx, "write", json!({"path": "test_x.py", "content": gutted})).await.unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("test_x.py")).unwrap(), gutted, "metadata opt-out applied");
    let mut meta_on = clone_pctx(&h.pctx);
    meta_on.metadata.insert("protect_existing_tests".to_owned(), json!(true));
    h.hitl.approve.store(false, Ordering::SeqCst);
    let out = h
        .call_with(&meta_on, "write", json!({"path": "src/foo_test.go", "content": gutted}))
        .await
        .expect("metadata opt-in returns soft block");
    assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{out:?}");
}

fn clone_pctx(p: &PluginContext) -> PluginContext {
    PluginContext {
        session_id: p.session_id.clone(),
        agent_id: p.agent_id.clone(),
        executor_kind: p.executor_kind.clone(),
        workspace_root: p.workspace_root.clone(),
        work_dir: p.work_dir.clone(),
        session: Arc::clone(&p.session),
        event_log: Arc::clone(&p.event_log),
        blackboard: Arc::clone(&p.blackboard),
        sandbox: None,
        sandbox_handle: None,
        metadata: p.metadata.clone(),
    }
}

// ---------------------------------------------------------------------------------------------
// Budget circuit breakers
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn budget_circuit_breakers_trip_fail_closed_on_steps_tokens_and_tool_calls() {
    let (_tmp, ws) = fixture();
    let cfg = SafetyGuardConfig { max_tool_calls: Some(3), ..SafetyGuardConfig::default() };
    let h = build(&ws, cfg, true, BudgetLimits::default());
    for _ in 0..3 {
        h.call("read", json!({"path": "src/app.rs"})).await.unwrap();
    }
    let err = h.call("read", json!({"path": "src/app.rs"})).await.expect_err("tool-call budget");
    assert!(matches!(err, CoreError::BudgetExceeded(_)), "{err:?}");
    // The tool-call counter guards tool calls only; the model hook stays available.
    h.before_model().await.unwrap();
    let events = h.pctx.event_log.all_events().await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::HookDecision { stage: HookStage::WrapToolCall, decision, reason: Some(r), .. }
            if decision == "budget_exceeded" && r.contains("max_tool_calls")
    )), "budget trips are audited");

    // Step budget: session steps >= max_steps; the plugin override can only lower the limit.
    let steps = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits { max_steps: 2, ..BudgetLimits::default() });
    steps.session.increment_step().await.unwrap();
    steps.before_model().await.unwrap();
    steps.session.increment_step().await.unwrap();
    let err = steps.before_model().await.expect_err("step budget");
    assert!(err.to_string().contains("steps 2 >= limit 2"), "{err}");
    let capped = build(
        &ws,
        SafetyGuardConfig { max_steps_override: Some(1), ..SafetyGuardConfig::default() },
        true,
        BudgetLimits { max_steps: 64, ..BudgetLimits::default() },
    );
    capped.session.increment_step().await.unwrap();
    assert!(capped.before_model().await.is_err(), "override lowers the limit");
    let raised = build(
        &ws,
        SafetyGuardConfig { max_steps_override: Some(1_000), ..SafetyGuardConfig::default() },
        true,
        BudgetLimits { max_steps: 1, ..BudgetLimits::default() },
    );
    raised.session.increment_step().await.unwrap();
    assert!(raised.before_model().await.is_err(), "override cannot raise the session limit");

    // Token budget.
    let tokens = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits { max_tokens: 1_000, ..BudgetLimits::default() });
    tokens.session.record_usage(&TokenUsage { input_tokens: 998, output_tokens: 1, ..TokenUsage::default() }).await.unwrap();
    tokens.before_model().await.unwrap();
    // Reaching the limit exactly is already a trip (>=), not one token later.
    tokens.session.record_usage(&TokenUsage { input_tokens: 1, ..TokenUsage::default() }).await.unwrap();
    let err = tokens.before_model().await.expect_err("token budget");
    assert!(err.to_string().contains("tokens 1000 >= limit 1000"), "{err}");
    // Zero limits mean "unbounded".
    let unbounded = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits { max_steps: 0, max_tokens: 0, max_wall_secs: 0 });
    for _ in 0..50 {
        unbounded.session.increment_step().await.unwrap();
    }
    unbounded.before_model().await.unwrap();
    // Counter bookkeeping is per session and cleared by `after_agent`.
    h.m10.after_agent(&h.pctx, &mut outcome()).await.unwrap();
    h.call("read", json!({"path": "src/app.rs"})).await.unwrap_or_else(|e| panic!("counter cleared: {e}"));
}

fn outcome() -> qioqio_core::AgentRunOutcome {
    qioqio_core::AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        final_output: String::new(),
        steps: 3,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: qioqio_core::RunTermination::Completed,
    }
}

// ---------------------------------------------------------------------------------------------
// Env hygiene + redaction
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn before_agent_strips_sensitive_env_seeds_redaction_and_hooks_redact_everything() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    write(&ws, ".env", "# comment\nAPI_KEY=sk-live-1234567890abcdef\nexport DB_PASS=\"hunter2hunter2\"\nSHORT=abc\nBOOL=true\nHOST=localhost\nSINGLE='qwertyuiop'\n");
    write(&ws, ".env.example", "API_KEY=should-not-be-captured-1234\n");
    write(&ws, ".env.production", "TOKEN=prod-token-value-xyz\n");
    let h = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits::default());

    let mut start = AgentStartContext {
        static_system_prefix: "PREFIX".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/dev"),
            ("TERM", "xterm"),
            ("LANG", "C.UTF-8"),
            ("OPENAI_API_KEY", "sk-proc-abcdefghijklmnop"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret-abcdefghijklmnop"),
            ("GITHUB_TOKEN", "ghp_abcdefghijklmnopqrst"),
            ("MONKEY", "not-a-secret-but-matches-KEY"),
            ("DATABASE_URL", "postgres://user:pass@host/db"),
            ("SHORT_KEY", "abc"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect(),
        metadata: BTreeMap::new(),
    };
    h.m10.before_agent(&h.pctx, &mut start).await.unwrap();
    for gone in ["OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN", "MONKEY", "SHORT_KEY"] {
        assert!(!start.env.contains_key(gone), "{gone} must be stripped from the agent env");
    }
    for kept in ["PATH", "HOME", "TERM", "LANG", "DATABASE_URL"] {
        assert!(start.env.contains_key(kept), "{kept} is not a secret-named key");
    }
    let pinned = h.session.pinned_constraints().await;
    assert!(pinned.iter().any(|p| p.contains("NEVER access sensitive credential files")), "{pinned:?}");

    // Every captured literal (env + workspace .env*) is redacted everywhere M10 touches.
    let redactor = h.m10.redactor();
    for secret in [
        "sk-proc-abcdefghijklmnop",
        "aws-secret-abcdefghijklmnop",
        "not-a-secret-but-matches-KEY",
        "sk-live-1234567890abcdef",
        "hunter2hunter2",
        "qwertyuiop",
        "prod-token-value-xyz",
    ] {
        assert_eq!(redactor.redact_str(secret).await, "[REDACTED]", "{secret}");
    }
    for not_secret in ["abc", "true", "localhost", "should-not-be-captured-1234"] {
        assert_eq!(redactor.redact_str(not_secret).await, not_secret, "{not_secret} must not be captured");
    }
    // Tool output content + metadata, and model responses, all pass through the redactor.
    *h.leaky.lock().unwrap() = Some(
        ToolOutput::ok("token=sk-live-1234567890abcdef user=hunter2hunter2")
            .with_metadata("echo", json!("ghp_abcdefghijklmnopqrst"))
            .with_metadata("nested", json!({"k": ["aws-secret-abcdefghijklmnop"]})),
    );
    let out = h.call("leaky", json!({})).await.unwrap();
    assert_eq!(out.content, "token=[REDACTED] user=[REDACTED]");
    assert_eq!(out.metadata.get("echo"), Some(&json!("[REDACTED]")));
    assert_eq!(out.metadata.get("nested"), Some(&json!({"k": ["[REDACTED]"]})));
    let mut resp = LlmResponse {
        model: "m".to_owned(),
        content: "password=hunter2hunter2 end".to_owned(),
        reasoning_content: Some("key sk-live-1234567890abcdef".to_owned()),
        tool_calls: vec![ToolCallSpec::new(ToolCallId::new(), "leaky", json!({"x": "ghp_abcdefghijklmnopqrst"}))],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    h.m10.after_model(&h.pctx, &mut resp).await.unwrap();
    assert_eq!(resp.content, "[REDACTED] end");
    assert_eq!(resp.reasoning_content.as_deref(), Some("key [REDACTED]"));
    // Tool call arguments must NOT be mutated before tool execution (prevents breaking
    // shell quoting and legitimate auth/password parameters in cyber/dev commands).
    assert_eq!(resp.tool_calls[0].arguments, json!({"x": "ghp_abcdefghijklmnopqrst"}));

    // When `redact_secrets_in_output = false` (e.g. cyber/CTF scenarios), neither model
    // responses nor tool outputs are redacted.
    let unredacted = build(
        &ws,
        SafetyGuardConfig {
            redact_secrets_in_output: false,
            ..SafetyGuardConfig::default()
        },
        true,
        BudgetLimits::default(),
    );
    *unredacted.leaky.lock().unwrap() = Some(ToolOutput::ok("password=employee123 token=sk-live-1234567890abcdef"));
    let raw_out = unredacted.call("leaky", json!({})).await.unwrap();
    assert_eq!(raw_out.content, "password=employee123 token=sk-live-1234567890abcdef");
    let mut raw_resp = LlmResponse {
        model: "m".to_owned(),
        content: "password=employee123".to_owned(),
        reasoning_content: Some("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9".to_owned()),
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::new(),
            "bash_pty",
            json!({"command": "curl -d 'user=a&password=b' http://target"}),
        )],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    unredacted.m10.after_model(&unredacted.pctx, &mut raw_resp).await.unwrap();
    assert_eq!(raw_resp.content, "password=employee123");
    assert_eq!(raw_resp.reasoning_content.as_deref(), Some("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9"));
    assert_eq!(
        raw_resp.tool_calls[0].arguments,
        json!({"command": "curl -d 'user=a&password=b' http://target"})
    );

    // `capture_process_env = false` skips process-env harvesting only.
    let no_capture = build(&ws, SafetyGuardConfig { capture_process_env: false, ..SafetyGuardConfig::default() }, true, BudgetLimits::default());
    no_capture
        .m10
        .before_agent(&no_capture.pctx, &mut AgentStartContext {
            static_system_prefix: String::new(),
            work_dir: ws.clone(),
            sandbox_handle: None,
            env: BTreeMap::new(),
            metadata: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(no_capture.m10.redactor().redact_str("sk-live-1234567890abcdef").await, "[REDACTED]", "workspace .env literals are still seeded");
}

#[tokio::test]
async fn redactor_patterns_tables_and_overlap_handling() {
    let r = Redactor::new(&[]);
    for hit in [
        "sk-abcdefghijklmnop",
        "sk-ant-abcdefghijklmnop",
        "ghp_abcdefghijklmnopqrst",
        "AKIAABCDEFGHIJKLMNOP",
        "AIzaSyA1234567890abcdefghijklmnopqrstu",
        "api_key=abcdefghijklmnop",
        "SECRET=中文密码值secret",
        "Authorization: Bearer qpwoeirutyalskdjfhgz",
    ] {
        assert_eq!(r.redact_str(hit).await, "[REDACTED]", "{hit}");
    }
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY-----";
    assert_eq!(r.redact_str(pem).await, "[REDACTED]");
    // Short strings that merely look like prefixes are not touched.
    for keep in ["sk-abc", "ghp_short", "AKIA123", "task", "monkey", "password", "sk-\u{200b}abcdefghijklmnop"] {
        assert_eq!(r.redact_str(keep).await, keep, "{keep}");
    }

    // Literals: longest-first so overlapping secrets never leave a suffix behind.
    let r = Redactor::new(&["cdefghijk".to_owned(), "abcdefghijk".to_owned(), "a.b*c[d]".to_owned()]);
    assert_eq!(r.redact_str("abcdefghijk").await, "[REDACTED]");
    assert_eq!(r.redact_str("xcdefghijk").await, "x[REDACTED]");
    assert_eq!(r.redact_str("a.b*c[d]").await, "[REDACTED]", "regex metachars are literal");
    assert_eq!(r.redact_str("axbxcxd").await, "axbxcxd");
    // Too-short literals are ignored by the auto path; explicit secrets need >= 4 chars.
    let r = Redactor::new(&["short".to_owned()]);
    assert_eq!(r.redact_str("short").await, "short");
    r.add_literals(vec!["12345678".to_owned(), "abc".to_owned()]).await;
    assert_eq!(r.redact_str("value=12345678").await, "value=[REDACTED]");
    for junk in ["abc", "true", "false", "null", "none", "  "] {
        assert!(!is_valid_explicit_secret(junk), "{junk:?}");
    }
    assert!(is_valid_explicit_secret("hunter2"));
    assert!(is_valid_explicit_secret("是否继续"));
    r.register_explicit_secret("hunter2").await;
    r.register_explicit_secret("true").await;
    assert_eq!(r.redact_str("pw=hunter2 flag=true").await, "pw=[REDACTED] flag=true");

    // Env-key classifier.
    for sensitive in ["OPENAI_API_KEY", "AWS_SECRET_ACCESS_KEY", "GITHUB_TOKEN", "DB_PASSWORD", "AZURE_CLIENT_SECRET", "ANTHROPIC_AUTH_TOKEN", "GCP_X", "MONKEY", "GOOGLE_APPLICATION_CREDENTIALS", "google_application_credentials", "AZURE_CREDENTIALS", "OCI_CREDENTIALS_FILE", "MY_SERVICE_CREDENTIALS_FILE"] {
        assert!(is_sensitive_env_key(sensitive), "{sensitive}");
    }
    for plain in ["PATH", "HOME", "TERM", "LANG", "DATABASE_URL", "RUST_BACKTRACE", "SSH_AUTH_SOCK"] {
        assert!(!is_sensitive_env_key(plain), "{plain}");
    }

    // Workspace .env harvesting (root level, `.env` + `.env.*`, templates excluded).
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    write(&ws, ".env", "A=short\nB=abcdefgh\nexport C='ijklmnop'\nD=\"qrstuvwx\"\n# E=commentedsecret\nF=true\nG=production\nH=汉字密码足够长\n");
    write(&ws, ".env.local", "I=zzzzzzzzzz\n");
    write(&ws, ".env.template", "J=templatedsecret\n");
    write(&ws, "notenv", "K=ignoredsecret\n");
    write(&ws, "nested/.env", "L=nestedsecret\n");
    assert!(collect_workspace_env_secrets(Path::new("/definitely/not/here")).is_empty());
    let mut found = collect_workspace_env_secrets(&ws);
    found.sort();
    assert_eq!(found, vec!["abcdefgh", "ijklmnop", "qrstuvwx", "zzzzzzzzzz", "汉字密码足够长"]);
}

// ---------------------------------------------------------------------------------------------
// Search output filtering + ask_user tool
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn search_output_filter_hides_ignored_hits_in_every_output_shape() {
    let (_tmp, ws) = fixture();
    write(&ws, "docs/guide.md", "# guide\n");
    write(&ws, "src/main.rs", "fn main() {}\n");
    write(&ws, "private/plan.md", "PRIVATE PLAN 👨‍👩‍👧‍👦\n");
    let h = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits::default());

    h.set_search("docs/guide.md\nsrc/main.rs\nprivate/plan.md\nsrc/app.rs\n", Some("files_with_matches"), &[("match_count", json!(4))]);
    let out = h.call("audited_rg", json!({"pattern": "x", "path": "."})).await.unwrap();
    assert_eq!(out.content, "src/app.rs", "{}", out.content);
    assert_eq!(out.metadata.get("match_count"), Some(&json!(1)));

    h.set_search("docs/guide.md:1:# guide\nprivate/plan.md:1:PRIVATE PLAN\nsrc/app.rs:1:pub fn a", Some("content"), &[("match_count", json!(3))]);
    let out = h.call("audited_rg", json!({"pattern": "x", "path": "."})).await.unwrap();
    assert_eq!(out.content, "src/app.rs:1:pub fn a", "{}", out.content);
    assert_eq!(out.metadata.get("match_count"), Some(&json!(1)));

    h.set_search("private/plan.md\n", Some("files_with_matches"), &[("match_count", json!(1))]);
    let out = h.call("audited_rg", json!({"pattern": "x", "path": "."})).await.unwrap();
    assert_eq!(out.content, "No matches found.");
    assert_eq!(out.metadata.get("match_count"), Some(&json!(0)));

    h.set_search("src/app.rs\n", Some("files_with_matches"), &[]);
    let out = h.call("audited_rg", json!({"pattern": "x", "path": "."})).await.unwrap();
    assert_eq!(out.content, "src/app.rs");
    assert!(!out.metadata.contains_key("match_count"), "no counter is invented");

    // Pretty-JSON array and NDJSON shapes of ast_grep_wrapper.
    h.set_search("[\n  {\"file\": \"private/plan.md\", \"text\": \"PRIVATE PLAN\"},\n  {\"file\": \"src/app.rs\", \"text\": \"a\"}\n]", None, &[]);
    let out = h.call("ast_grep_wrapper", json!({"pattern": "fn"})).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&out.content).unwrap().as_array().unwrap().len(), 1);
    h.set_search("{\"file\":\"private/plan.md\",\"text\":\"PRIVATE PLAN\"}\n{\"path\":\"src/app.rs\",\"text\":\"a\"}\n", None, &[]);
    let out = h.call("ast_grep_wrapper", json!({"pattern": "fn"})).await.unwrap();
    assert!(!out.content.contains("PRIVATE PLAN") && out.content.contains("src/app.rs"), "{}", out.content);

    // Disabled explicitly: raw output flows back.
    let base = build(&ws, SafetyGuardConfig::default(), true, BudgetLimits::default());
    let lax = Harness {
        m10: Arc::new(SafetyGuardPlugin::new(SafetyGuardConfig::default(), None).with_enforce_ai_ignore_files(false)),
        ..base
    };
    lax.set_search("private/plan.md\n", Some("files_with_matches"), &[]);
    let out = lax.call("audited_rg", json!({"pattern": "x", "path": "."})).await.unwrap();
    assert_eq!(out.content, "private/plan.md\n");
}

#[tokio::test]
async fn ask_user_tool_fails_closed_without_a_channel_and_validates_input() {
    let (_tmp, ws) = fixture();
    let tools = SafetyGuardPlugin::default().tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].spec().name, "ask_user");
    assert!(tools[0].spec().read_only);
    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("worker"), ws);
    let out = tools[0]
        .execute(json!({"question": "Proceed?", "options": ["yes", "no"], "default_option": "yes"}), &ctx)
        .await
        .expect("ask_user without interactive channel returns soft block");
    assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{out:?}");
    assert!(out.content.contains("no interactive user channel"), "{}", out.content);
    assert!(out.content.contains(HARNESS_POLICY_BLOCK_PREFIX), "{}", out.content);
    for bad in [json!({}), json!({"question": 42}), json!({"question": "   "})] {
        let res = tools[0].execute(bad.clone(), &ctx).await;
        assert!(res.is_err() || res.as_ref().is_ok_and(|o| o.is_error), "{bad}");
    }
    // `enable_ask_user = false` removes the tool entirely.
    let off = SafetyGuardPlugin::new(SafetyGuardConfig { enable_ask_user: false, ..SafetyGuardConfig::default() }, None);
    assert!(off.tools().is_empty());
}
