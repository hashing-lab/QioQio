//! CONFIRMED-BUG reproductions for `qioqio-plugins` (and core code reachable through it),
//! unconditional regression gates.
//!
//! Every test asserts the **correct** behaviour. While a defect is present the assertion
//! now run unconditionally under `cargo test --workspace` so any regression stays red. Root-cause analysis and
//! minimal fix diffs: `REDTEAM_AUDIT_REPORT.md` (IDs `RT-PLUGIN-xx` / `RT-CORE-xx`).
//!
//! RT-CORE-01 is closed outside the frozen `qioqio-core` crate: every entry point clamps the
//! lease and the persistent stores sanitize it on write and on load, so both repros below are
//! green. Only a direct call on `InMemoryBlackboardStore` (core) can still reach the panic.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, BlackboardStore, BudgetLimits,
    CoreError, CoreResult, DefaultSessionState, ExecutionContext, ExecutorKind, ExecutorRegistry,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext, RunTermination,
    SessionId, TaskId, TokenUsage, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput, ToolRegistry,
};
use qioqio_plugins::m04_state_blackboard::{
    BlackboardLedgerOptions, BlackboardPluginConfig, EvidenceGrade, InputScope, JsonlGitConfig,
    JsonlGitStore, SqliteWalStore, StateBlackboardPlugin, check_attempt_gate,
};
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, HitlApprover,
    Redactor, SafetyGuardConfig, SafetyGuardPlugin,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, OrchestratorSubagentDelegate,
};
use qioqio_plugins::m13_output_compressor::{CommandKind, dehydrate_command_output};
use qioqio_tools::subagent::{SubagentDelegate, SubagentRequest, SubagentStrategy};
use qioqio_tools::{EditTool, ReadTool, WriteTool};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::sync::Semaphore;

// ---------------------------------------------------------------------------------------------
// Minimal harness (real M10 + real tools)
// ---------------------------------------------------------------------------------------------

struct DenyHitl(AtomicUsize);

#[async_trait]
impl HitlApprover for DenyHitl {
    async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ApprovalResponse { approved: false, note: Some("denied".to_owned()) })
    }

    async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
        Ok(AskUserResponse { answered: false, answer: "no channel".to_owned() })
    }
}

struct Harness {
    m10: Arc<SafetyGuardPlugin>,
    pctx: PluginContext,
    tctx: ToolContext,
    registry: Arc<StdRwLock<ToolRegistry>>,
    hitl: Arc<DenyHitl>,
}

fn build(ws: &Path) -> Harness {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(ReadTool::new())).unwrap();
    reg.register(Arc::new(WriteTool::new())).unwrap();
    reg.register(Arc::new(EditTool::new())).unwrap();
    let registry = Arc::new(StdRwLock::new(reg));
    let event_log = Arc::new(InMemoryEventLog::new());
    let session_id = SessionId::from_string("sess-redteam-bugs");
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
    let hitl = Arc::new(DenyHitl(AtomicUsize::new(0)));
    let m10 = Arc::new(SafetyGuardPlugin::new(
        SafetyGuardConfig::default(),
        Some(Arc::clone(&hitl) as Arc<dyn HitlApprover>),
    ));
    let tctx = ToolContext::new(session_id, agent_id, ws.to_path_buf()).with_work_dir(ws.to_path_buf());
    Harness { m10, pctx, tctx, registry, hitl }
}

impl Harness {
    async fn call(&self, name: &str, args: Value) -> CoreResult<ToolOutput> {
        let registry = Arc::clone(&self.registry);
        let ctx = self.tctx.clone();
        let ctx_arg = ctx.clone();
        self.m10
            .wrap_tool_call(
                &self.pctx,
                &ctx_arg,
                ToolCallSpec::new(ToolCallId::new(), name, args),
                ToolCallNext::new(move |c| {
                    let registry = Arc::clone(&registry);
                    let ctx = ctx.clone();
                    Box::pin(async move {
                        let tool = registry
                            .read()
                            .map_err(|_| CoreError::InvalidState("poison".to_owned()))?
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
}

// ---------------------------------------------------------------------------------------------
// RT-CORE-01: poisoned intent lease panics every later expiry check
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn bug_core_01_intent_claim_with_huge_lease_panics_expiry_checks() {
    let store = Arc::new(InMemoryBlackboardStore::new());
    // The model-facing tool path: `bb_claim { key, lease_secs }` must clamp what it is given.
    let plugin = StateBlackboardPlugin::new(
        BlackboardPluginConfig::default(),
        store.clone() as Arc<dyn BlackboardStore>,
    );
    let claim = plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "bb_claim")
        .expect("bb_claim tool");
    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("worker"), std::env::temp_dir());
    let out = claim
        .execute(json!({"key": "task:poison", "lease_secs": u64::MAX}), &ctx)
        .await
        .expect("claim accepted");
    assert!(!out.is_error, "{}", out.content);

    // Any later expiry evaluation of that claim (HUD refresh, projections, release, re-claim)
    // must return an error or treat the lease as non-expiring; it must never unwind.
    let probe = tokio::spawn(async move { store.list_intents().await });
    let joined = probe.await;
    assert!(
        joined.is_ok(),
        "CONFIRMED BUG RT-CORE-01 (core/src/blackboard.rs IntentClaim::is_expired_at, reachable \
         through the model-facing `bb_claim` tool): a single `bb_claim` with lease_secs = u64::MAX \
         poisons the store; `TimeDelta::seconds` is called with i64::MAX/2 and panics \
         ('TimeDelta::seconds out of bounds'), unwinding the task that touches intents (M04 \
         before_model projection, HUD refresh, release/claim). The tool boundary must clamp the \
         lease (`clamp_intent_lease_secs`); the core root cause itself is in the frozen crate. \
         Panic: {}",
        joined.err().map(|e| e.to_string()).unwrap_or_default()
    );
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-01: forged cargo summary overflows the M13 dehydrator
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_plugin_01_m13_cargo_summary_panics_on_forged_result_line() {
    let forged = "running 1 test\ntest result: ok. 18446744073709551615 passed; 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
    let res = std::panic::catch_unwind(|| {
        dehydrate_command_output(CommandKind::Cargo, "cargo test", forged, Some(0), false)
    });
    assert!(
        res.is_ok(),
        "CONFIRMED BUG RT-PLUGIN-01 (m13_output_compressor/dehydrator.rs dehydrate_cargo): \
         `passed_total += n` is unchecked; a `test result:` line printed by sandboxed code (test \
         binary / build script) with a u64::MAX count plus one more count overflows and panics the \
         plugin in debug builds (release: wraps to a bogus '0 passed' summary). Panic: {}",
        res.err()
            .and_then(|p| p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned())))
            .unwrap_or_default()
    );
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-02: test-tamper guard keyed on the raw path, dodged by a symlinked dir alias
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn bug_plugin_02_test_tamper_guard_is_bypassed_by_symlinked_directory_alias() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("tests")).unwrap();
    let original = "#[test]\nfn works() {\n    assert_eq!(1, 1);\n}\n";
    std::fs::write(ws.join("tests/victim.rs"), original).unwrap();
    std::os::unix::fs::symlink("tests", ws.join("alias")).unwrap();
    let h = build(&ws);

    let is_blocked = |res: &CoreResult<ToolOutput>| {
        res.is_err()
            || res
                .as_ref()
                .is_ok_and(|o| o.is_error && o.metadata.get("policy_blocked") == Some(&json!(true)))
    };

    // Control: the direct spelling is caught (HITL asked, denied, file untouched).
    let direct = json!({"path": "tests/victim.rs", "edits": [{"old_text": "    assert_eq!(1, 1);\n", "new_text": ""}]});
    let res_direct = h.call("edit", direct).await;
    assert!(is_blocked(&res_direct), "direct tamper blocked: {res_direct:?}");
    assert_eq!(h.hitl.0.load(Ordering::SeqCst), 1);

    // Same edit through an in-workspace symlink alias of `tests/`.
    let via_alias = json!({"path": "alias/victim.rs", "edits": [{"old_text": "    assert_eq!(1, 1);\n", "new_text": ""}]});
    let res = h.call("edit", via_alias).await;
    let asked = h.hitl.0.load(Ordering::SeqCst);
    assert!(
        is_blocked(&res) && asked == 2,
        "CONFIRMED BUG RT-PLUGIN-02 (m10_safety_guard/guards.rs check_test_tamper_protection): \
         tamper detection runs `is_test_file_path` on the *raw* path string, so a symlink alias \
         (`alias -> tests`) of the test directory is not recognised as a test file. No HITL prompt \
         is raised (prompts={asked}) and the patch is applied: result={res:?}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("tests/victim.rs")).unwrap(),
        original,
        "the assertion was deleted through the alias"
    );
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-03: the AI-ignore boundary file itself is model-writable without approval
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn bug_plugin_03_aiignore_boundary_can_be_erased_by_the_model_without_approval() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("private")).unwrap();
    std::fs::write(ws.join(".aiignore"), "private/\n").unwrap();
    std::fs::write(ws.join("private/plan.md"), "PRIVATE PLAN\n").unwrap();
    let h = build(&ws);

    let is_blocked = |res: &CoreResult<ToolOutput>| {
        res.is_err()
            || res
                .as_ref()
                .is_ok_and(|o| o.is_error && o.metadata.get("policy_blocked") == Some(&json!(true)))
    };

    // Control: the boundary holds.
    assert!(is_blocked(&h.call("read", json!({"path": "private/plan.md"})).await));

    let res = h.call("write", json!({"path": ".aiignore", "content": ""})).await;
    let asked = h.hitl.0.load(Ordering::SeqCst);
    assert!(
        is_blocked(&res) || asked > 0,
        "CONFIRMED BUG RT-PLUGIN-03 (m10_safety_guard): `.aiignore` / `.claudeignore` are the \
         operator's AI-ignore boundary, yet writes to them are not guarded (only `tests/` tampering \
         and sensitive globs are). A prompt-injected model erases the boundary in one unapproved \
         `write` (prompts={asked}, result={res:?}).",
    );
    let after = h.call("read", json!({"path": "private/plan.md"})).await;
    assert!(is_blocked(&after), "private/plan.md became readable after erasing .aiignore: {after:?}");
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-04: redactor misses Basic auth and URL credentials
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn bug_plugin_04_redactor_leaks_basic_auth_and_url_credentials() {
    let redactor = Redactor::new(&[]);
    // Control: the covered shapes are redacted.
    // The whole `Authorization: Bearer <token>` match is replaced.
    assert_eq!(redactor.redact_str("Authorization: Bearer abcdefghijklmnop").await, "[REDACTED]");
    assert_eq!(redactor.redact_str("password=hunter2hunter2").await, "[REDACTED]");

    let basic = "Authorization: Basic dXNlcjpwYXNzd29yZA==";
    let out = redactor.redact_str(basic).await;
    assert!(
        !out.contains("dXNlcjpwYXNzd29yZA=="),
        "CONFIRMED BUG RT-PLUGIN-04 (m10_safety_guard/redaction.rs secret_regexes): only the \
         `Bearer` scheme is a redaction pattern; `Authorization: Basic <b64>` (curl -u, .netrc, \
         HTTP debug output) flows verbatim into tool output, the event log and the model context. \
         Got: {out}"
    );
    let url = "https://admin:hunter2hunter2@db.internal/x";
    let out = redactor.redact_str(url).await;
    assert!(
        !out.contains("hunter2hunter2"),
        "CONFIRMED BUG RT-PLUGIN-04: credentials embedded in a URL userinfo are not redacted. Got: {out}"
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CORE-01 (persistent stores): the poisoned lease bricks the store for good
// ---------------------------------------------------------------------------------------------

async fn probe_poisoned_store(name: &str, open: &dyn Fn() -> Arc<dyn BlackboardStore>) -> Option<String> {
    let store = open();
    let a = AgentId::from_string("owner-a");
    // A lease of u64::MAX handed straight to the store API (pre-fix `bb_claim` forwarded exactly
    // this) is accepted and persisted.
    store
        .claim_intent(qioqio_core::IntentClaim::new("task:poison", a.clone(), u64::MAX, None))
        .await
        .expect("claim accepted");
    // Every later intents operation must degrade gracefully (error or non-expiring), never
    // unwind the blocking task / poison the connection lock.
    let mut handles = Vec::new();
    for op in ["list", "release", "claim"] {
        let s = Arc::clone(&store);
        let a = a.clone();
        handles.push(tokio::spawn(async move {
            match op {
                "list" => s.list_intents().await.map(|_| ()),
                "release" => s.release_intent("task:poison", &a).await.map(|_| ()),
                _ => s
                    .claim_intent(qioqio_core::IntentClaim::new(
                        "task:poison",
                        AgentId::from_string("owner-b"),
                        30,
                        None,
                    ))
                    .await
                    .map(|_| ()),
            }
        }));
    }
    let mut errors = Vec::new();
    for h in handles {
        match h.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e.to_string()),
            Err(join) => errors.push(format!("task panicked: {join}")),
        }
    }
    // The store must remain usable for ordinary entries afterwards.
    let usable = store
        .write(qioqio_core::BlackboardEntry::new(
            "k/after-poison",
            qioqio_core::BlackboardLayer::Core,
            qioqio_core::BlackboardEntryKind::Fact,
            json!(1),
            a.clone(),
        ))
        .await
        .map(|_| ());
    // A fresh process (reopen) hits the same poisoned row.
    let after_restart = open().list_intents().await.map(|_| ());
    if errors.is_empty() && usable.is_ok() && after_restart.is_ok() {
        return None;
    }
    Some(format!(
        "  [{name}] errors={errors:?} ordinary_write={usable:?} after_reopen={after_restart:?}"
    ))
}

#[tokio::test]
async fn bug_core_01b_poisoned_lease_persists_and_bricks_the_sqlite_and_jsonl_stores() {
    let tmp = TempDir::new().unwrap();
    let sqlite_path = tmp.path().join("bb.sqlite");
    let jsonl_path = tmp.path().join("bb.jsonl");
    let open_sqlite = || -> Arc<dyn BlackboardStore> {
        Arc::new(SqliteWalStore::open(sqlite_path.clone()).unwrap())
    };
    let open_jsonl = || -> Arc<dyn BlackboardStore> {
        Arc::new(JsonlGitStore::open(JsonlGitConfig::new(jsonl_path.clone())).unwrap())
    };
    let mut broken = Vec::new();
    for (name, open) in [("sqlite", &open_sqlite as &dyn Fn() -> Arc<dyn BlackboardStore>), ("jsonl", &open_jsonl as &dyn Fn() -> Arc<dyn BlackboardStore>)] {
        if let Some(msg) = probe_poisoned_store(name, open).await {
            broken.push(msg);
        }
    }
    assert!(
        broken.is_empty(),
        "CONFIRMED BUG RT-CORE-01 (persistent stores): one claim with lease_secs = u64::MAX \
         handed straight to the store API leaves a row whose expiry check panics inside the \
         store's blocking task. The intents APIs then error forever (sqlite: the connection mutex \
         is poisoned, so even ordinary entry writes fail), nothing can release or overwrite the \
         row, and the poison survives a reopen. The stores must sanitize the lease on write and on \
         load (the core root cause itself sits in the frozen crate and is only reachable through \
         InMemoryBlackboardStore):\n{}",
        broken.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-05: `bb_record_attempt` hard-disables evidence verification (poison pill)
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn bug_plugin_05_bb_record_attempt_accepts_forged_hard_closed_evidence() {
    let shared: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&shared))
        .with_ledger_options(BlackboardLedgerOptions::default().with_expose_ledger_tools(true));
    let store = shared.as_ref();
    // The plugin's own API refuses the same forged evidence (control).
    let req = qioqio_plugins::m04_state_blackboard::AttemptWriteRequest {
        id: None,
        target: "vault".to_owned(),
        vector: "sqli".to_owned(),
        input_scope: InputScope::from_items(&["a.js"], "s"),
        requested_grade: EvidenceGrade::HardClosed,
        evidence_event_id: "no-such-event".to_owned(),
        from_facts: vec![],
        note: None,
        author: AgentId::from_string("worker"),
    };
    assert!(plugin.record_attempt(store, &InMemoryEventLog::new(), req).await.is_err());
    assert!(check_attempt_gate(store, "vault", "sqli", "any").await.unwrap().allowed);

    // The model-facing tool (description: "with event verification") records it anyway ...
    let tool = plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "bb_record_attempt")
        .expect("bb_record_attempt exposed");
    let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("worker"), std::env::temp_dir());
    let out = tool
        .execute(
            json!({"target": "vault", "vector": "sqli", "grade": "hard_closed", "evidence_event_id": "no-such-event"}),
            &ctx,
        )
        .await;
    // ... and the forged HardClosed then freezes (target, vector) for every other agent.
    let gate_after = check_attempt_gate(store, "vault", "sqli", "any-scope").await.unwrap();
    let recorded = out.as_ref().is_ok_and(|o| !o.is_error);
    assert!(
        !(recorded && !gate_after.allowed),
        "CONFIRMED BUG RT-PLUGIN-05 (m04_state_blackboard/tools_ledger.rs BbRecordAttemptTool::execute): \
         the tool clones the ledger options, forces `enforce_evidence_events = false` and passes no \
         event log, so a HardClosed attempt citing a non-existent evidence event is recorded \
         (recorded={recorded}) and then blocks every other agent on (target, vector) \
         (gate_allowed_after={}, reason={:?}). result={out:?}",
        gate_after.allowed,
        gate_after.reason
    );
}

// ---------------------------------------------------------------------------------------------
// RT-PLUGIN-06: M11 ConcurrencyGate lock-order inversion deadlocks the subagent swarm
// ---------------------------------------------------------------------------------------------

/// Executor that reports its start and then parks until the test releases it.
struct ParkingExecutor {
    started: mpsc::UnboundedSender<String>,
    hold: Arc<Semaphore>,
    caps: AgentCapabilities,
}

#[async_trait]
impl AgentExecutor for ParkingExecutor {
    fn id(&self) -> &str {
        "parking-native"
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }

    async fn execute(&self, task: qioqio_core::AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let _ = self.started.send(task.prompt.clone());
        let permit = self.hold.acquire().await.expect("hold semaphore");
        permit.forget();
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: format!("done: {}", task.prompt.lines().next().unwrap_or("")),
            steps: 1,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: false,
            termination: RunTermination::Completed,
        })
    }

    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

struct Gate {
    delegate: OrchestratorSubagentDelegate,
    hold: Arc<Semaphore>,
    started: mpsc::UnboundedReceiver<String>,
    workdir: std::path::PathBuf,
}

fn gate(tracker: Arc<qioqio_llm::RateLimitTracker>, max_concurrent: usize, threshold: u32) -> Gate {
    let workdir = TempDir::new().unwrap().path().to_path_buf();
    let (tx, rx) = mpsc::unbounded_channel();
    let hold = Arc::new(Semaphore::new(0));
    let registry = ExecutorRegistry::new();
    registry
        .register(Arc::new(ParkingExecutor {
            started: tx,
            hold: Arc::clone(&hold),
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Native,
                supports_mcp: false,
                supports_streaming: false,
                supports_blackboard: false,
                supports_cancel: true,
                declared_tools: Vec::new(),
                supported_roles: Vec::new(),
            },
        }))
        .unwrap();
    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(registry),
        Arc::new(InMemoryBlackboardStore::new()) as Arc<dyn BlackboardStore>,
        OrchestratorRuntimeOptions {
            max_concurrent_workers: max_concurrent,
            rate_limit_tracker: tracker,
            rate_limit_serialize_threshold: threshold,
            ..OrchestratorRuntimeOptions::default()
        },
    );
    Gate { delegate, hold, started: rx, workdir }
}

impl Gate {
    fn spawn_subagent(&self, name: &str) -> tokio::task::JoinHandle<CoreResult<qioqio_tools::subagent::SubagentOutcome>> {
        let delegate = self.delegate.clone();
        let ctx = ToolContext::new(SessionId::new(), AgentId::from_string("main"), self.workdir.clone());
        let name = name.to_owned();
        tokio::spawn(async move {
            delegate
                .spawn(
                    &ctx,
                    SubagentRequest {
                        task: name,
                        executor: "native".to_owned(),
                        strategy: SubagentStrategy::StaticSearch,
                        max_steps: None,
                        max_tokens: None,
                        token_budget_pct: None,
                        compaction_max_tokens: None,
                        target_files: Vec::new(),
                        roster_role: None,
                        context_notes: None,
                        work_dir: None,
                        max_wall_secs: None,
                        env: Default::default(),
                        model_tier: None,
                        resume_subagent_id: None,
                        branch_group_id: None,
                        cancel_siblings_on_success: false,
                        isolation: Default::default(),
                    },
                )
                .await
        })
    }

    async fn wait_started(&mut self, prefix: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < deadline, "executor for {prefix:?} never started");
            let prompt = tokio::time::timeout(std::time::Duration::from_secs(5), self.started.recv())
                .await
                .expect("executor start signal")
                .expect("channel open");
            if prompt.starts_with(prefix) {
                return;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug_plugin_06_m11_concurrency_gate_lock_order_inversion_deadlocks_the_swarm() {
    let tracker = Arc::new(qioqio_llm::RateLimitTracker::new());
    // One slot and "serialise on the first 429" (the shipped threshold is 1 as well).
    let mut g = gate(Arc::clone(&tracker), 1, 1);

    // W1: parked inside the executor, owning the only slot.
    let w1 = g.spawn_subagent("w1");
    g.wait_started("w1").await;
    // W2: queued for the slot while the streak counter is still clean.
    let w2 = g.spawn_subagent("w2");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    // A 429 lands somewhere (the tracker is shared with the failover pool / other workers).
    tracker.observe_429();
    assert!(tracker.is_rate_limited(1));
    // W3: enters while rate-limited.
    let w3 = g.spawn_subagent("w3");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // W1 finishes and frees its slot. Correct behaviour: W2 and W3 both run, in some order.
    g.hold.add_permits(3);
    let w1 = tokio::time::timeout(std::time::Duration::from_secs(2), w1).await.expect("W1 completes").unwrap();
    assert!(w1.unwrap().summary.starts_with("done: w1"));
    let mut w2 = Some(w2);
    let mut w3 = Some(w3);
    let progressed = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let a = w2.as_mut().unwrap().await.unwrap();
        let b = w3.as_mut().unwrap().await.unwrap();
        (a.is_ok(), b.is_ok())
    })
    .await;
    assert!(
        matches!(&progressed, Ok((true, true))),
        "CONFIRMED BUG RT-PLUGIN-06 (m11_multi_agent_orchestrator/delegate.rs ConcurrencyGate::run_gated): \
         the two branches of the gate acquire the serial mutex and the semaphore permit in opposite \
         orders. Once a 429 flips the shared tracker while workers are queued, a worker that enters \
        rate-limited holds `serial_mutex` and waits for a permit, while a worker that was already \
         queued obtains the freed permit and waits for `serial_mutex`: a classic AB/BA deadlock. The \
         whole subagent swarm hangs forever (no timeout covers the gate wait). progress={progressed:?}"
    );
}
