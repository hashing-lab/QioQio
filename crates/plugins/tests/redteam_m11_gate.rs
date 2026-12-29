//! Red-team regression suite: the M11 subagent `ConcurrencyGate` (429-driven serialization).
//!
//! Drives `OrchestratorSubagentDelegate::spawn` with a blocking fake executor: serialization
//! after a 429 streak, return to parallelism when the streak clears, the `threshold = 0`
//! opt-out, the `max_concurrent_workers` cap, cancellation of running + queued subagents and
//! request validation. All vectors below are currently defended; the lock-order inversion that
//! deadlocks this gate is reproduced (gated) in `redteam_confirmed_bugs.rs` (RT-PLUGIN-06).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, CoreResult, ExecutionContext,
    ExecutorKind, ExecutorRegistry, RunTermination, SessionId, TaskId, TokenUsage, ToolContext,
};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, OrchestratorSubagentDelegate,
};
use qioqio_tools::subagent::{SubagentDelegate, SubagentRequest, SubagentStrategy};
use tokio::sync::mpsc;
use tokio::sync::Semaphore;

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

/// Executor that reports when it starts and then holds the worker slot until released.
struct FakeExecutor {
    started: mpsc::UnboundedSender<String>,
    hold: Arc<Semaphore>,
    hold_ms: Arc<AtomicU64>,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    caps: AgentCapabilities,
}

struct InFlight(Arc<AtomicUsize>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl AgentExecutor for FakeExecutor {
    fn id(&self) -> &str {
        "fake-native"
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }

    async fn execute(&self, task: qioqio_core::AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let _ = self.started.send(task.prompt.clone());
        let _marker = InFlight(Arc::clone(&self.in_flight));
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let ms = self.hold_ms.load(Ordering::SeqCst);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        } else {
            let permit = self.hold.acquire().await.expect("hold semaphore");
            permit.forget();
        }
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

struct Harness {
    delegate: OrchestratorSubagentDelegate,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
    hold: Arc<Semaphore>,
    hold_ms: Arc<AtomicU64>,
    started: mpsc::UnboundedReceiver<String>,
    workdir: PathBuf,
}

impl Harness {
    fn set_hold_ms(&self, ms: u64) {
        self.hold_ms.store(ms, Ordering::SeqCst);
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    async fn wait_started(&mut self, prefix: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "executor for {prefix:?} never started");
            let prompt = tokio::time::timeout(Duration::from_secs(5), self.started.recv())
                .await
                .expect("executor start signal")
                .expect("channel open");
            if prompt.starts_with(prefix) {
                return;
            }
        }
    }
}

type Outcome = CoreResult<qioqio_tools::subagent::SubagentOutcome>;

/// Spawns one subagent through the delegate on the tokio runtime.
fn spawn_task(h: &Harness, name: &str) -> tokio::task::JoinHandle<Outcome> {
    let delegate = h.delegate.clone();
    let ctx = ctx_at(&h.workdir);
    let name = name.to_owned();
    tokio::spawn(async move { delegate.spawn(&ctx, request(&name)).await })
}

fn request(name: &str) -> SubagentRequest {
    SubagentRequest {
        task: name.to_owned(),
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
    }
}

fn harness(tracker: Arc<RateLimitTracker>, max_concurrent: usize, threshold: u32) -> Harness {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let workdir = std::env::temp_dir().join(format!(
        "qioqio_redteam_m11_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&workdir).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let hold = Arc::new(Semaphore::new(0));
    let hold_ms = Arc::new(AtomicU64::new(0));
    let executor = Arc::new(FakeExecutor {
        started: tx,
        hold: Arc::clone(&hold),
        hold_ms: Arc::clone(&hold_ms),
        in_flight: Arc::clone(&in_flight),
        max_in_flight: Arc::clone(&max_in_flight),
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: false,
            supports_streaming: false,
            supports_blackboard: false,
            supports_cancel: true,
            declared_tools: Vec::new(),
            supported_roles: Vec::new(),
        },
    });
    let registry = ExecutorRegistry::new();
    registry.register(executor).unwrap();
    let options = OrchestratorRuntimeOptions {
        max_concurrent_workers: max_concurrent,
        rate_limit_tracker: tracker,
        rate_limit_serialize_threshold: threshold,
        ..OrchestratorRuntimeOptions::default()
    };
    let delegate = OrchestratorSubagentDelegate::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(registry),
        Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        options,
    );
    Harness { delegate, in_flight, max_in_flight, hold, hold_ms, started: rx, workdir }
}

async fn run_all(h: &Harness, names: &[&str]) -> Vec<CoreResult<qioqio_tools::subagent::SubagentOutcome>> {
    let mut tasks = Vec::new();
    for name in names {
        tasks.push(spawn_task(h, name));
    }
    let mut out = Vec::new();
    for task in tasks {
        out.push(tokio::time::timeout(Duration::from_secs(10), task).await.expect("no subagent may hang").unwrap());
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Serialisation semantics
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_serializes_after_a_429_streak_and_returns_to_parallel_when_it_clears() {
    let tracker = Arc::new(RateLimitTracker::new());
    let h = harness(Arc::clone(&tracker), 4, 1);
    h.set_hold_ms(80);

    tracker.observe_429();
    assert!(tracker.is_rate_limited(1));
    let started = Instant::now();
    let outcomes = run_all(&h, &["s1", "s2", "s3", "s4"]).await;
    assert!(started.elapsed() >= Duration::from_millis(300), "serialised: one slot at a time");
    assert_eq!(h.max_in_flight(), 1, "a rate-limited streak collapses concurrency to 1");
    for out in outcomes {
        let out = out.unwrap();
        assert!(out.serialized_due_to_429, "the caller can see it was serialised");
        assert!(!out.aborted);
        assert!(out.summary.starts_with("done: s"));
    }
    // Streak cleared: parallelism comes back and nothing is flagged any more.
    tracker.reset();
    h.max_in_flight.store(0, Ordering::SeqCst);
    let started = Instant::now();
    let outcomes = run_all(&h, &["p1", "p2", "p3", "p4"]).await;
    assert!(h.max_in_flight() >= 2, "parallel again: {}", h.max_in_flight());
    assert!(started.elapsed() < Duration::from_millis(300), "runs overlap again");
    for out in outcomes {
        assert!(!out.unwrap().serialized_due_to_429);
    }
    assert_eq!(h.in_flight.load(Ordering::SeqCst), 0, "no slot leaks");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_threshold_zero_disables_serialisation_and_the_cap_still_binds() {
    let tracker = Arc::new(RateLimitTracker::new());
    let h = harness(Arc::clone(&tracker), 2, 0);
    h.set_hold_ms(60);
    for _ in 0..5 {
        tracker.observe_429();
    }
    assert!(!tracker.is_rate_limited(0), "threshold 0 = feature off");
    let outcomes = run_all(&h, &["a", "b", "c", "d", "e", "f"]).await;
    assert_eq!(h.max_in_flight(), 2, "max_concurrent_workers is the hard cap");
    for out in outcomes {
        assert!(!out.unwrap().serialized_due_to_429);
    }
    // A higher threshold only serialises once the streak reaches it.
    let tracker = Arc::new(RateLimitTracker::new());
    let h = harness(Arc::clone(&tracker), 2, 2);
    h.set_hold_ms(60);
    tracker.observe_429();
    let outcomes = run_all(&h, &["t1", "t2"]).await;
    assert_eq!(h.max_in_flight(), 2, "one 429 is below the threshold of 2");
    for out in outcomes {
        assert!(!out.unwrap().serialized_due_to_429);
    }
    tracker.observe_429();
    h.max_in_flight.store(0, Ordering::SeqCst);
    let outcomes = run_all(&h, &["t3", "t4"]).await;
    assert_eq!(h.max_in_flight(), 1);
    assert!(outcomes.iter().all(|o| o.as_ref().unwrap().serialized_due_to_429));
}

// ---------------------------------------------------------------------------------------------
// Cancellation + validation
// ---------------------------------------------------------------------------------------------

fn ctx_at(workdir: &std::path::Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("main"), workdir.to_path_buf())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_aborts_running_and_queued_subagents_promptly() {
    let tracker = Arc::new(RateLimitTracker::new());
    let mut h = harness(Arc::clone(&tracker), 1, 1);
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

    // One subagent is parked inside the executor (holding the single slot) ...
    let running_ctx = ctx_at(&h.workdir).with_cancel(cancel_rx.clone());
    let w1 = tokio::spawn({
        let delegate = h.delegate.clone();
        async move { delegate.spawn(&running_ctx, request("running")).await }
    });
    h.wait_started("running").await;
    // ... and one is queued behind it.
    let queued_ctx = ctx_at(&h.workdir).with_cancel(cancel_rx.clone());
    let w2 = tokio::spawn({
        let delegate = h.delegate.clone();
        async move { delegate.spawn(&queued_ctx, request("queued")).await }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(h.in_flight.load(Ordering::SeqCst), 1, "exactly one subagent is running");

    cancel_tx.send(true).unwrap();
    let (r1, r2) = tokio::time::timeout(Duration::from_secs(2), async { (w1.await.unwrap(), w2.await.unwrap()) })
        .await
        .expect("cancellation must unblock both the running and the queued subagent");
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert!(r1.aborted && r1.used_steps == 0, "running subagent reports aborted: {r1:?}");
    assert!(r2.aborted && r2.used_steps == 0, "queued subagent never starts: {r2:?}");

    // A subagent spawned into an already-cancelled context is refused before the gate.
    let late = ctx_at(&h.workdir).with_cancel(cancel_rx);
    let out = h.delegate.spawn(&late, request("late")).await.unwrap();
    assert!(out.aborted && out.used_steps == 0);
    assert!(out.summary.contains("cancelled"), "{}", out.summary);
    h.hold.add_permits(4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spawn_rejects_read_only_compile_exec_and_unknown_executors_without_leaking_slots() {
    let tracker = Arc::new(RateLimitTracker::new());
    let mut h = harness(Arc::clone(&tracker), 1, 1);

    let mut req = request("x");
    req.strategy = SubagentStrategy::CompileExec;
    let read_only = ctx_at(&h.workdir).with_read_only(true);
    let err = match h.delegate.spawn(&read_only, req).await {
        Err(e) => e,
        Ok(out) => panic!("read-only context must refuse compile_exec subagents: {out:?}"),
    };
    assert!(err.to_string().contains("read-only context forbids compile_exec"), "{err}");

    // Only the fake `native` executor is registered: anything else is not found, and a
    // rejected spawn never consumes a concurrency slot.
    for unknown in ["nope", "", "  ", "acp:ghost", "cli:whatever", "acp:", "cli:"] {
        let mut req = request("x");
        req.executor = unknown.to_owned();
        let err = match h.delegate.spawn(&ctx_at(&h.workdir), req).await {
            Err(e) => e,
            Ok(out) => panic!("{unknown:?} must not resolve (got {out:?})"),
        };
        assert!(matches!(err, qioqio_core::CoreError::NotFound(_)), "{unknown:?}: {err}");
    }
    // A bare executor id resolves through the registry.
    let mut by_id = request("by-id");
    by_id.executor = "fake-native".to_owned();
    let task = tokio::spawn({
        let delegate = h.delegate.clone();
        let ctx = ctx_at(&h.workdir);
        async move { delegate.spawn(&ctx, by_id).await }
    });
    h.wait_started("by-id").await;
    h.hold.add_permits(1);
    assert!(task.await.unwrap().unwrap().summary.starts_with("done: by-id"));
    assert_eq!(h.in_flight.load(Ordering::SeqCst), 0);
    assert_eq!(tracker.consecutive_429(), 0, "validation failures are not 429s");

    // Whitespace around `native` is tolerated and resolves to the registered executor.
    let mut padded = request("padded");
    padded.executor = " native ".to_owned();
    let task = tokio::spawn({
        let delegate = h.delegate.clone();
        let ctx = ctx_at(&h.workdir);
        async move { delegate.spawn(&ctx, padded).await }
    });
    h.wait_started("padded").await;
    h.hold.add_permits(1);
    let out = task.await.unwrap().unwrap();
    assert!(out.summary.starts_with("done: padded"), "{}", out.summary);
    assert!(!out.aborted && !out.serialized_due_to_429);
    assert_eq!(h.in_flight.load(Ordering::SeqCst), 0);
}
