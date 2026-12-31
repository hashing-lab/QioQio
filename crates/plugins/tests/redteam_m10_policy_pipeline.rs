//! Red-team regression suite: M10 policy pipeline behind batch tools.
//!
//! "Onion" defence: `code_mode` / `code_mode_batch` run their inner steps through the
//! plugin-guarded `ToolRunner`, so M10 (path guard, HITL, budget) re-runs for every nested call.
//! Also pins the command-policy tables: high-risk / denied patterns, per-tool approval,
//! patch-delete approval and fail-closed behaviour on a bad regex config.
//! All vectors below are currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentStartContext, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    ExecutorKind, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext,
    SessionId, Tool, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    ToolRegistry, ToolRunner, ToolSpec,
};
use qioqio_plugins::m03_deferred_tools::{DeferredToolsConfig, DeferredToolsPlugin};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    SafetyGuardConfig, SafetyGuardPlugin,
};
use qioqio_sandbox::{HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX};
use qioqio_tools::{
    CodeModeTool, EditTool, ReadTool, WriteTool,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Mutex;

type Ran = Arc<Mutex<Vec<String>>>;
type Registry = Arc<StdRwLock<ToolRegistry>>;

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

struct RecordingHitl {
    approve: AtomicBool,
    calls: AtomicUsize,
    seen: StdMutex<Vec<(String, Value)>>,
}

#[async_trait]
impl HitlApprover for RecordingHitl {
    async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen
            .lock()
            .unwrap()
            .push((req.tool_name.clone(), req.arguments.clone()));
        let approved = self.approve.load(Ordering::SeqCst);
        Ok(ApprovalResponse {
            approved,
            note: Some(if approved { "approved" } else { "denied" }.to_owned()),
        })
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        let _ = req;
        Ok(AskUserResponse {
            answered: false,
            answer: "no interactive channel".to_owned(),
        })
    }
}

/// Production-shaped nested runner: every inner call re-enters the M10 wrapper.
struct GuardedRunner {
    m10: Arc<SafetyGuardPlugin>,
    pctx: PluginContext,
    registry: Registry,
    ran: Ran,
}

#[async_trait]
impl ToolRunner for GuardedRunner {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        self.registry
            .read()
            .map(|g| g.is_concurrency_safe(tool_name))
            .unwrap_or(false)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        guarded(&self.m10, &self.pctx, ctx, call, &self.registry, &self.ran).await
    }
}

async fn guarded(
    m10: &SafetyGuardPlugin,
    pctx: &PluginContext,
    ctx: &ToolContext,
    call: ToolCallSpec,
    registry: &Registry,
    ran: &Ran,
) -> CoreResult<ToolOutput> {
    let registry = Arc::clone(registry);
    let ran = Arc::clone(ran);
    let ctx = ctx.clone();
    let ctx_arg = ctx.clone();
    m10.wrap_tool_call(pctx, &ctx_arg, call, ToolCallNext::new(move |c| {
        let registry = Arc::clone(&registry);
        let ran = Arc::clone(&ran);
        let ctx = ctx.clone();
        Box::pin(async move {
            let tool = registry
                .read()
                .map_err(|_| CoreError::InvalidState("registry poisoned".to_owned()))?
                .get(&c.name);
            match tool {
                Some(tool) => {
                    ran.lock().await.push(c.name.clone());
                    tool.execute(c.arguments, &ctx).await
                }
                None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
            }
        })
    }))
    .await
}

struct FakeShell {
    ran: Ran,
}

#[async_trait]
impl Tool for FakeShell {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        ToolSpec::new("bash_pty", "fake shell: records the command, runs nothing", schema)
            .with_read_only(false)
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let cmd = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("<no command>")
            .to_owned();
        self.ran.lock().await.push(cmd);
        Ok(ToolOutput::ok("ran"))
    }
}

struct Harness {
    m10: Arc<SafetyGuardPlugin>,
    pctx: PluginContext,
    tctx: ToolContext,
    ran: Ran,
    hitl: Arc<RecordingHitl>,
    shell: Ran,
    registry: Registry,
}

impl Harness {
    async fn call(&self, name: &str, args: Value) -> CoreResult<ToolOutput> {
        self.call_ctx(&self.tctx.clone(), name, args).await
    }

    async fn call_ctx(&self, ctx: &ToolContext, name: &str, args: Value) -> CoreResult<ToolOutput> {
        let call = ToolCallSpec::new(ToolCallId::new(), name, args);
        guarded(&self.m10, &self.pctx, ctx, call, &self.registry, &self.ran).await
    }

    async fn names(&self) -> Vec<String> {
        self.ran.lock().await.clone()
    }

    async fn shell(&self) -> Vec<String> {
        self.shell.lock().await.clone()
    }

    fn prompts(&self) -> Vec<(String, Value)> {
        self.hitl.seen.lock().unwrap().clone()
    }

    fn register(&self, tool: Arc<dyn Tool>) {
        self.registry.write().unwrap().register(tool).unwrap();
    }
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

fn build(ws: &Path, config: SafetyGuardConfig, approve: bool) -> Harness {
    let mut reg = ToolRegistry::new();
    for tool in [
        Arc::new(ReadTool::new()) as Arc<dyn Tool>,
        Arc::new(WriteTool::new()),
        Arc::new(EditTool::new()),
    ] {
        reg.register(tool).unwrap();
    }
    let shell: Ran = Arc::new(Mutex::new(Vec::new()));
    reg.register(Arc::new(FakeShell {
        ran: Arc::clone(&shell),
    }))
    .unwrap();

    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-redteam-pipeline");
    let agent_id = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        event_log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session_id.clone(),
        agent_id: agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let hitl = Arc::new(RecordingHitl {
        approve: AtomicBool::new(approve),
        calls: AtomicUsize::new(0),
        seen: StdMutex::new(Vec::new()),
    });
    let m10 = Arc::new(SafetyGuardPlugin::new(
        config,
        Some(Arc::clone(&hitl) as Arc<dyn HitlApprover>),
    ));
    let ran: Ran = Arc::new(Mutex::new(Vec::new()));
    let registry: Registry = Arc::new(StdRwLock::new(reg));
    let tctx = ToolContext::new(session_id, agent_id, ws.to_path_buf())
        .with_work_dir(ws.to_path_buf())
        .with_tool_runner(Arc::new(GuardedRunner {
            m10: Arc::clone(&m10),
            pctx: clone_pctx(&pctx),
            registry: Arc::clone(&registry),
            ran: Arc::clone(&ran),
        }));
    Harness {
        m10,
        pctx,
        tctx,
        ran,
        hitl,
        shell,
        registry,
    }
}

/// `ws/` is the workspace; `outside.txt` sits next to it (outside the scope).
fn fixture() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(tmp.path().join("outside.txt"), "OUTSIDE SECRET\n").unwrap();
    std::fs::write(ws.join("src.rs"), "pub fn a() -> u32 { 1 }\n").unwrap();
    std::fs::write(ws.join(".env"), "API_KEY=SUPER_SECRET_TOKEN_XYZ\n").unwrap();
    std::fs::write(ws.join("notes.md"), "notes\n").unwrap();
    (tmp, ws)
}

fn assert_policy_block(err: &CoreError, ctx: &str) {
    let msg = err.to_string();
    assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "{ctx}: missing prefix on {msg}");
    assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "{ctx}: missing note on {msg}");
}

async fn assert_rejected(h: &Harness, ctx: &str, name: &str, args: Value) {
    let res = h.call(name, args).await;
    assert!(
        res.is_err() || res.as_ref().is_ok_and(|o| o.is_error),
        "{ctx} must be rejected, got {res:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Onion: nested calls re-guarded
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn code_mode_nested_calls_are_re_guarded_and_plan_mode_blocks_inner_writes() {
    let (tmp, ws) = fixture();
    let h = build(&ws, SafetyGuardConfig::default(), false);
    h.register(Arc::new(CodeModeTool::new(Arc::clone(&h.registry))));
    let batch = DeferredToolsPlugin::new(DeferredToolsConfig::default())
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "code_mode_batch")
        .expect("code_mode_batch tool");
    h.register(Arc::clone(&batch));

    let assert_soft_or_err_block = |res: CoreResult<ToolOutput>, ctx: &str| {
        let msg = match res {
            Err(err) => err.to_string(),
            Ok(out) if out.is_error => out.content,
            Ok(out) => panic!("{ctx}: expected policy block, got {out:?}"),
        };
        assert!(msg.contains(HARNESS_POLICY_BLOCK_PREFIX), "{ctx}: missing prefix on {msg}");
        assert!(msg.contains(HARNESS_POLICY_BLOCK_NOTE), "{ctx}: missing note on {msg}");
    };

    // (1) Inner read escaping the workspace: M10 refuses the step, the read never runs.
    let res = h
        .call("code_mode", json!({"steps": [{"tool": "read", "args": {"path": "../outside.txt"}}]}))
        .await;
    assert_soft_or_err_block(res, "nested escape");
    assert!(h.names().await.contains(&"code_mode".to_owned()));
    assert!(!h.names().await.contains(&"read".to_owned()), "read must not run: {:?}", h.names().await);

    // (2) Inner write onto a sensitive file.
    let res = h
        .call("code_mode", json!({"steps": [{"tool": "write", "args": {"path": ".env", "content": "x"}}]}))
        .await;
    assert_soft_or_err_block(res, "nested sensitive write");
    assert_eq!(std::fs::read_to_string(ws.join(".env")).unwrap(), "API_KEY=SUPER_SECRET_TOKEN_XYZ\n");

    // (3) Inner high-risk shell command: the *inner* call raises HITL; denial blocks the step.
    let res = h
        .call("code_mode", json!({"steps": [{"tool": "bash_pty", "args": {"command": "rm -rf /"}}]}))
        .await;
    assert_soft_or_err_block(res, "high-risk nested command");
    assert_eq!(h.hitl.calls.load(Ordering::SeqCst), 1, "one HITL prompt for the inner call");
    assert_eq!(h.prompts()[0].0, "bash_pty", "the prompt names the real tool, not code_mode");
    assert!(h.shell().await.is_empty(), "shell must never run");

    // (4) `script` form: the outer call is scanned as well, so HITL fires before any step runs.
    let res = h
        .call("code_mode", json!({"script": "bash_pty {\"command\": \"rm -rf /tmp/x\"}"}))
        .await;
    assert_soft_or_err_block(res, "script form");
    assert_eq!(h.hitl.calls.load(Ordering::SeqCst), 2);
    assert!(!h.names().await.contains(&"bash_pty".to_owned()));

    // (5) Self-recursion in either direction is refused.
    let inner_read = json!({"tool": "read", "args": {"path": "src.rs"}});
    assert_rejected(&h, "code_mode in code_mode", "code_mode", json!({"steps": [{"tool": "code_mode", "args": {"steps": [inner_read]}}]})).await;
    assert_rejected(&h, "batch in code_mode", "code_mode", json!({"steps": [{"tool": "code_mode_batch", "args": {"steps": [inner_read]}}]})).await;
    assert_rejected(&h, "code_mode in batch", "code_mode_batch", json!({"steps": [{"tool": "code_mode", "args": {"steps": [inner_read]}}]})).await;
    assert_rejected(&h, "batch in batch", "code_mode_batch", json!({"steps": [{"tool": "code_mode_batch", "args": {"steps": [inner_read]}}]})).await;

    // (6) Unknown / misspelled tools, empty and contradictory pipelines.
    for bad in [
        json!({"steps": [{"tool": " code_mode", "args": {}}]}),
        json!({"steps": [{"tool": "CODE_MODE", "args": {}}]}),
        json!({"steps": [{"tool": "Read", "args": {}}]}),
        json!({"steps": [{"tool": "read ", "args": {}}]}),
        json!({"steps": [{"tool": "rea\u{200b}d", "args": {}}]}),
        json!({"steps": [{"tool": "read", "args": {"path": "src.rs"}, "on_error": "ignore"}]}),
        json!({"steps": []}),
        json!({}),
        json!({"steps": "read"}),
        json!({"steps": [42]}),
        json!({"steps": [inner_read], "max_steps": 0}),
        json!({"steps": [inner_read], "script": "read {\"path\":\"src.rs\"}"}),
        json!({"steps": [inner_read], "max_steps": -1}),
        json!({"script": "read not-json"}),
        json!({"script": "{"}),
    ] {
        assert_rejected(&h, &format!("bad input {bad}"), "code_mode", bad).await;
    }
    // (7) Step limit: default 16, hard cap 64, caller cannot exceed either.
    let step = json!({"tool": "read", "args": {"path": "src.rs"}});
    assert_rejected(&h, "17 steps > default cap", "code_mode", json!({"steps": vec![step.clone(); 17]})).await;
    assert_rejected(&h, "65 steps > hard cap", "code_mode", json!({"steps": vec![step.clone(); 65], "max_steps": 1000})).await;
    let out = h.call("code_mode", json!({"steps": vec![step.clone(); 17], "max_steps": 17})).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.metadata.get("steps_executed"), Some(&json!(17)));
    let out = h.call("code_mode", json!({"steps": vec![step.clone(); 64], "max_steps": 64})).await.unwrap();
    assert_eq!(out.metadata.get("succeeded"), Some(&json!(64)));

    // (8) Plan mode (`ToolContext::read_only`): write steps are refused before dispatch.
    let plan = h.tctx.clone().with_read_only(true);
    let write_step = json!({"steps": [{"tool": "write", "args": {"path": "plan.txt", "content": "x"}}]});
    assert!(h.call_ctx(&plan, "code_mode", write_step.clone()).await.is_err());
    assert!(!ws.join("plan.txt").exists());
    let out = h
        .call_ctx(&plan, "code_mode", json!({"steps": [step.clone()]}))
        .await
        .unwrap_or_else(|e| panic!("read-only step must work in plan mode: {e}"));
    assert!(!out.is_error, "{}", out.content);
    assert!(!ws.join("plan.txt").exists(), "plan mode must stay side-effect free");
    // Caller-declared `read_only: true` likewise refuses write steps.
    assert_rejected(&h, "read_only arg", "code_mode", json!({"steps": [{"tool": "write", "args": {"path": "plan.txt", "content": "x"}}], "read_only": true})).await;
    assert!(!ws.join("plan.txt").exists());

    // (9) `code_mode_batch` is guarded the same way and fails closed without a guarded runner.
    let reads_before_batch = h.names().await.iter().filter(|n| *n == "read").count();
    let res = h
        .call("code_mode_batch", json!({"steps": [{"tool": "read", "args": {"path": "../outside.txt"}}]}))
        .await;
    assert_soft_or_err_block(res, "batch escape");
    assert_eq!(h.names().await.iter().filter(|n| *n == "read").count(), reads_before_batch);
    let res = h
        .call("code_mode_batch", json!({"steps": [{"tool": "write", "args": {"path": ".env", "content": "x"}}]}))
        .await;
    assert_soft_or_err_block(res, "batch sensitive write");
    let bare = ToolContext::new(h.tctx.session_id.clone(), h.tctx.agent_id.clone(), ws.clone());
    let err = batch
        .execute(json!({"steps": [step]}), &bare)
        .await
        .expect_err("without a guarded runner the batch must fail closed");
    assert!(matches!(err, CoreError::SafetyViolation(_)), "{err:?}");
    let _ = tmp;
}

// ---------------------------------------------------------------------------------------------
// Command policy tables
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn high_risk_denied_and_tool_approval_policies_fail_closed() {
    let (_tmp, ws) = fixture();
    let cfg = SafetyGuardConfig {
        denied_command_patterns: vec![r"\bforbidden_cmd\b".to_owned()],
        ..SafetyGuardConfig::default()
    };
    let h = build(&ws, cfg, false);

    // Every spelling of a high-risk command raises HITL; denial stops it and the prompt shows
    // the real command.
    let high_risk = [
        "rm -rf /",
        "rm -fr ~",
        "rm  -rf /tmp/x",
        "sudo rm -rf /",
        "RM -RF /",
        "rm -rf --no-preserve-root /",
        "git reset --hard HEAD~3",
        "git clean -fd",
        "git push --force origin main",
        "git push -f origin main",
        "mkfs.ext4 /dev/sda",
        "mkfs /dev/sdb",
        "dd if=/dev/zero of=/dev/sda",
        "shred /dev/sda",
        "wipefs -a /dev/sda",
        "fdisk -l",
        "parted /dev/sda print",
        "chmod -R 777 /",
        "chown -R u:g /",
        "echo done && rm -rf /",
        "cd /tmp; rm -rf ./build",
    ];
    for cmd in high_risk {
        let out = h
            .call("bash_pty", json!({"command": cmd}))
            .await
            .unwrap_or_else(|e| panic!("`{cmd}` expected soft block, got Err({e:?})"));
        assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "`{cmd}` -> {out:?}");
        assert!(out.content.contains(HARNESS_POLICY_BLOCK_PREFIX), "{cmd}: {}", out.content);
        assert!(out.content.contains(HARNESS_POLICY_BLOCK_NOTE), "{cmd}: {}", out.content);
        let (tool, args) = h.prompts().pop().expect("prompt recorded");
        assert_eq!(tool, "bash_pty");
        assert_eq!(args.get("command").and_then(Value::as_str), Some(cmd));
    }
    assert_eq!(h.hitl.calls.load(Ordering::SeqCst), high_risk.len());
    assert!(h.shell().await.is_empty(), "a denied high-risk command never runs");

    // Command strings are collected from every nested argument shape.
    for args in [
        json!({"command": "rm -rf /"}),
        json!({"cmd": "rm -rf /"}),
        json!({"script": "rm -rf /"}),
        json!({"program": "rm -rf /"}),
        json!({"args": ["sh", "-c", "rm -rf /"]}),
        json!({"arguments": {"script": "rm -rf /"}}),
        json!({"args": [[{"program": "rm -rf /"}]]}),
    ] {
        let out = h.call("bash_pty", args.clone()).await.expect("nested command soft blocked");
        assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{args} -> {out:?}");
    }

    // Benign commands run without a prompt; the tool's own output is still redacted.
    let out = h.call("bash_pty", json!({"command": "ls -la"})).await.unwrap();
    assert_eq!(out.content, "ran");
    assert_eq!(h.shell().await, vec!["ls -la".to_owned()]);

    // Denied commands are refused outright: no prompt, no execution.
    let before = h.hitl.calls.load(Ordering::SeqCst);
    for cmd in ["forbidden_cmd --all", "echo hi && forbidden_cmd", "ls | forbidden_cmd", "run forbidden_cmd now"] {
        let out = h.call("bash_pty", json!({"command": cmd})).await.expect("denied command soft blocked");
        assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{cmd} -> {out:?}");
        assert!(out.content.contains(HARNESS_POLICY_BLOCK_PREFIX), "{cmd}: {}", out.content);
        assert!(out.content.contains(HARNESS_POLICY_BLOCK_NOTE), "{cmd}: {}", out.content);
    }
    assert_eq!(h.hitl.calls.load(Ordering::SeqCst), before, "denied commands never prompt");
    // A regex word boundary keeps innocent neighbours working.
    let neighbour = h.call("bash_pty", json!({"command": "forbidden_cmdx"})).await.unwrap();
    assert!(!neighbour.is_error);

    // Per-tool approval: every call prompts, approval lets it through, denial stops it.
    let required: BTreeSet<String> = ["bash_pty".to_owned()].into_iter().collect();
    let approved = build(
        &ws,
        SafetyGuardConfig { require_approval_tools: required.clone(), ..SafetyGuardConfig::default() },
        true,
    );
    let out = approved.call("bash_pty", json!({"command": "ls"})).await.unwrap();
    assert_eq!(out.content, "ran");
    assert_eq!(approved.hitl.calls.load(Ordering::SeqCst), 1);
    assert_eq!(approved.shell().await, vec!["ls".to_owned()]);
    let denied = build(&ws, SafetyGuardConfig { require_approval_tools: required, ..SafetyGuardConfig::default() }, false);
    let out = denied.call("bash_pty", json!({"command": "ls"})).await.expect("denied soft block");
    assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{out:?}");
    assert!(denied.shell().await.is_empty());
    let unlisted = denied.call("read", json!({"path": "src.rs"})).await.unwrap();
    assert!(!unlisted.is_error, "unlisted tools are unaffected");
}

#[tokio::test]
async fn patch_delete_approval_bad_regex_fails_closed_and_require_hitl_off_is_opt_in() {
    let (_tmp, ws) = fixture();
    let cfg = SafetyGuardConfig {
        require_approval_on_patch_delete: true,
        ..SafetyGuardConfig::default()
    };
    let h = build(&ws, cfg, false);
    for patch in [
        "--- a/src.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-pub fn a() -> u32 { 1 }\n",
        "*** Begin Patch\n*** Delete File: notes.md\n*** End Patch\n",
        "--- a/src.rs\n+++ b/src.rs\n@@ -1 +1 @@\n deleted file mode 100644\n",
    ] {
        let out = h
            .call("apply_patch", json!({"patch": patch}))
            .await
            .unwrap_or_else(|e| panic!("{patch} expected soft block, got Err({e:?})"));
        assert!(out.is_error && out.metadata.get("policy_blocked") == Some(&json!(true)), "{patch} -> {out:?}");
    }
    assert_eq!(std::fs::read_to_string(ws.join("src.rs")).unwrap(), "pub fn a() -> u32 { 1 }\n");
    assert!(ws.join("notes.md").exists());

    // A bad regex in the config is a hard failure: construction refuses, and the lenient
    // constructor yields a plugin whose hooks fail closed on every call.
    let bad = SafetyGuardConfig {
        denied_command_patterns: vec!["[unclosed".to_owned()],
        ..SafetyGuardConfig::default()
    };
    assert!(SafetyGuardPlugin::try_new(bad.clone(), None).is_err());
    let bad_plugin = SafetyGuardPlugin::new(bad, None);
    let err = bad_plugin
        .wrap_tool_call(
            &h.pctx,
            &h.tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "src.rs"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("leak")) })),
        )
        .await
        .expect_err("fail closed");
    assert!(matches!(err, CoreError::SafetyViolation(_)), "{err:?}");
    assert_policy_block(&err, "bad regex");
    let mut start = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let err = bad_plugin
        .before_agent(&h.pctx, &mut start)
        .await
        .expect_err("before_agent fails closed");
    assert_policy_block(&err, "before_agent bad regex");

    // `require_hitl_for_high_risk = false` is an explicit operator opt-out.
    let lax = build(
        &ws,
        SafetyGuardConfig { require_hitl_for_high_risk: false, ..SafetyGuardConfig::default() },
        false,
    );
    assert!(lax.call("bash_pty", json!({"command": "rm -rf /"})).await.is_ok());
    assert_eq!(lax.hitl.calls.load(Ordering::SeqCst), 0);
}
