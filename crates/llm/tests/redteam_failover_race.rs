//! Red-team regression suite: `FailoverProviderPool` under 429 storms, timeouts, racing
//! subagents and mid-flight cancellation.
//!
//! Everything is driven by scripted in-process providers (100% offline). Every boundary below is
//! currently defended: failover order + cooldown + recovery, control errors never fail over,
//! concurrent storms always terminate, aborted callers leave the pool usable, streams fail over
//! on the first chunk and forward later 429s, and the pool never deadlocks or poisons a lock.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreError, CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse,
    LlmStream, LlmStreamChunk, TokenUsage,
};
use qioqio_llm::{
    FailoverConfig, FailoverProviderPool, FailoverTarget, RateLimitTracker, is_rate_limit_error,
    is_transient_error,
};
use tokio::sync::Notify;

// ---------------------------------------------------------------------------------------------
// Scripted provider
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Ok,
    /// Every call answers HTTP 429.
    RateLimit,
    /// Every call answers a gateway timeout.
    Timeout,
    /// Every call answers a permanent 400.
    Permanent,
    /// Every call hangs until `release` fires.
    Hang,
    /// `complete` is fine; `stream` yields one delta, then a 429, then finishes.
    OkThenRateLimit,
}

fn err_429() -> CoreError {
    CoreError::Model("HTTP 429 Too Many Requests: rate limit exceeded".to_owned())
}

fn err_timeout() -> CoreError {
    CoreError::Model("[transient:504] gateway timeout".to_owned())
}

fn err_permanent() -> CoreError {
    CoreError::Model("[permanent:400] invalid request: max_tokens must be <= 1500".to_owned())
}

struct Fake {
    id: &'static str,
    mode: Mutex<Mode>,
    /// When > 0, the next calls fail with 429 (then the static mode applies).
    fail_429_n: AtomicUsize,
    calls: AtomicUsize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    release: Notify,
}

impl Fake {
    fn new(id: &'static str, mode: Mode) -> Arc<Self> {
        Arc::new(Self {
            id,
            mode: Mutex::new(mode),
            fail_429_n: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            release: Notify::new(),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    fn set_mode(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    /// Decides what the next `complete` call does.
    fn next_outcome(&self) -> Mode {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut left = self.fail_429_n.load(Ordering::SeqCst);
        while left > 0 {
            match self.fail_429_n.compare_exchange_weak(left, left - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Mode::RateLimit,
                Err(actual) => left = actual,
            }
        }
        *self.mode.lock().unwrap()
    }

    /// RAII in-flight marker: an aborted (dropped) call still decrements.
    fn enter(&self) -> InFlight<'_> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        InFlight(self)
    }
}

struct InFlight<'a>(&'a Fake);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn response(model: &str) -> LlmResponse {
    LlmResponse {
        model: model.to_owned(),
        content: "ok 👨‍👩‍👧‍👦".to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

#[async_trait]
impl LlmProvider for Fake {
    fn provider_id(&self) -> &str {
        self.id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let _guard = self.enter();
        match self.next_outcome() {
            Mode::Ok | Mode::OkThenRateLimit => Ok(response(&request.model)),
            Mode::RateLimit => Err(err_429()),
            Mode::Timeout => Err(err_timeout()),
            Mode::Permanent => Err(err_permanent()),
            Mode::Hang => {
                self.release.notified().await;
                Ok(response(&request.model))
            }
        }
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let _guard = self.enter();
        let outcome = self.next_outcome();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        match outcome {
            Mode::RateLimit => {
                tx.send(Err(err_429())).await.ok();
            }
            Mode::Ok => {
                tx.send(Ok(LlmStreamChunk::TextDelta("hello".to_owned()))).await.ok();
                tx.send(Ok(LlmStreamChunk::Done(response(&request.model)))).await.ok();
            }
            Mode::OkThenRateLimit => {
                tx.send(Ok(LlmStreamChunk::TextDelta("partial".to_owned()))).await.ok();
                tx.send(Err(err_429())).await.ok();
                tx.send(Ok(LlmStreamChunk::Done(response(&request.model)))).await.ok();
            }
            Mode::Timeout | Mode::Permanent | Mode::Hang => {
                // A silent stream whose producer is still alive: it never emits and never ends.
                std::mem::forget(tx);
            }
        }
        Ok(rx)
    }
}

fn request() -> LlmRequest {
    LlmRequest {
        model: "primary-model".to_owned(),
        static_system_prefix: "sys".to_owned(),
        messages: vec![ChatMessage::user("hi")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

fn make_pool(targets: Vec<Arc<Fake>>, cooldown: Duration) -> FailoverProviderPool {
    FailoverProviderPool::new(
        "redteam-pool",
        targets.into_iter().map(|p| FailoverTarget::new(p)).collect(),
        FailoverConfig { cooldown, fail_over_on_all_model_errors: false },
    )
    .unwrap()
}

async fn complete(pool: &FailoverProviderPool) -> CoreResult<LlmResponse> {
    pool.complete(request()).await
}

async fn collect(stream: LlmStream) -> Vec<CoreResult<LlmStreamChunk>> {
    let mut out = Vec::new();
    let mut stream = stream;
    while let Some(item) = stream.recv().await {
        out.push(item);
    }
    out
}

const SOON: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------------------------
// Classifiers
// ---------------------------------------------------------------------------------------------

#[test]
fn error_classifiers_recognise_rate_limits_and_transient_faults_but_never_control_errors() {
    let m = CoreError::Model;
    for rate_limited in [
        m("HTTP 429".to_owned()),
        m("429".to_owned()),
        m("Rate limit exceeded".to_owned()),
        m("too many requests".to_owned()),
        m("[transient:429] quota".to_owned()),
        m("[transient:exhausted] all healthy providers in failover pool 'p' failed: a: model error: HTTP 429".to_owned()),
    ] {
        assert!(is_rate_limit_error(&rate_limited), "{rate_limited}");
        assert!(is_transient_error(&rate_limited), "{rate_limited}");
    }
    for transient_only in [
        m("request timeout".to_owned()),
        m("upstream timed out".to_owned()),
        m("502 Bad Gateway".to_owned()),
        m("503".to_owned()),
        m("504".to_owned()),
        m("connection reset by peer".to_owned()),
        m("temporarily unavailable".to_owned()),
        m("[transient:cooldown] all 2 providers in failover pool 'p' are in cooldown".to_owned()),
        m("[transient:exhausted] all healthy providers in failover pool 'p' failed: a: model error: 503".to_owned()),
        CoreError::Io(std::io::Error::other("socket closed")),
    ] {
        assert!(is_transient_error(&transient_only), "{transient_only}");
        assert!(!is_rate_limit_error(&transient_only), "{transient_only} is not a 429");
    }
    for hard in [
        m("[permanent:400] bad request".to_owned()),
        m("[permanent:401] unauthorized".to_owned()),
        m("invalid api key".to_owned()),
        m("context length exceeded".to_owned()),
        m("model not found".to_owned()),
        CoreError::Cancelled,
        CoreError::BudgetExceeded("x".to_owned()),
        CoreError::SafetyViolation("x".to_owned()),
        CoreError::HookBlocked { stage: qioqio_core::HookStage::BeforeModel, plugin_id: "p".to_owned(), reason: "r".to_owned() },
        CoreError::InvalidState("x".to_owned()),
        CoreError::NotFound("x".to_owned()),
    ] {
        assert!(!is_transient_error(&hard), "{hard}");
        assert!(!is_rate_limit_error(&hard), "{hard}");
    }
    // `[permanent:` wins even when the message also mentions 429 / timeout.
    assert!(!is_transient_error(&m("[permanent:429] quota exhausted for key".to_owned())));
    assert!(!is_rate_limit_error(&m("[permanent:429] x".to_owned())));
    // Only `Model` errors are classified; `Io` is transient but never a rate limit.
    let io = CoreError::Io(std::io::Error::other("too many requests"));
    assert!(is_transient_error(&io));
    assert!(!is_rate_limit_error(&io));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_tracker_threshold_reset_and_concurrent_saturation() {
    let t = RateLimitTracker::new();
    assert!(!t.is_rate_limited(0), "threshold 0 disables serialization");
    assert!(!t.is_rate_limited(1));
    t.observe_429();
    assert_eq!((t.consecutive_429(), t.total_429()), (1, 1));
    assert!(t.is_rate_limited(1));
    assert!(!t.is_rate_limited(2));
    t.observe_429();
    assert!(t.is_rate_limited(2));
    t.reset();
    assert_eq!(t.consecutive_429(), 0);
    assert_eq!(t.total_429(), 2, "reset keeps the cumulative counter");
    assert!(!t.is_rate_limited(1));
    // Concurrent observers never lose an update.
    let t = Arc::new(t);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let t = Arc::clone(&t);
        tasks.push(tokio::spawn(async move {
            for _ in 0..1_000 {
                t.observe_429();
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(t.consecutive_429(), 16_000);
    assert_eq!(t.total_429(), 16_002);
}

// ---------------------------------------------------------------------------------------------
// complete(): failover order, cooldown, recovery
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn complete_fails_over_in_priority_order_marks_cooldown_and_recovers_after_it_expires() {
    let a = Fake::new("a", Mode::RateLimit);
    let b = Fake::new("b", Mode::Ok);
    let pool = make_pool(vec![Arc::clone(&a), Arc::clone(&b)], Duration::from_millis(120));
    let tracker = pool.rate_limit_tracker();

    let resp = complete(&pool).await.unwrap();
    assert_eq!(resp.model, "primary-model");
    assert_eq!((a.calls(), b.calls()), (1, 1));
    assert!(pool.is_in_cooldown(0) && !pool.is_in_cooldown(1));
    assert_eq!(tracker.consecutive_429(), 0, "the success on `b` resets the streak");

    // While `a` cools down it is not even called.
    complete(&pool).await.unwrap();
    complete(&pool).await.unwrap();
    assert_eq!((a.calls(), b.calls()), (1, 3));

    // Cooldown elapsed: `a` is probed again (and heals once it stops rate limiting).
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!pool.is_in_cooldown(0));
    complete(&pool).await.unwrap();
    assert_eq!((a.calls(), b.calls()), (2, 4), "a is retried first, b catches the 429");
    a.set_mode(Mode::Ok);
    tokio::time::sleep(Duration::from_millis(150)).await;
    complete(&pool).await.unwrap();
    assert_eq!((a.calls(), b.calls()), (3, 4), "healthy primary serves again");

    // Fail-N-times provider recovers without any operator action.
    let flaky = Fake::new("flaky", Mode::Ok);
    flaky.fail_429_n.store(3, Ordering::SeqCst);
    let backup = Fake::new("backup", Mode::Ok);
    let pool = make_pool(vec![Arc::clone(&flaky), Arc::clone(&backup)], Duration::from_millis(40));
    for _ in 0..4 {
        assert!(complete(&pool).await.is_ok(), "every call still succeeds via the backup");
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!((flaky.calls(), backup.calls()), (4, 3), "three 429s absorbed, then healthy");
}

#[tokio::test]
async fn all_in_cooldown_is_a_transient_error_that_never_touches_the_provider() {
    let a = Fake::new("a", Mode::Timeout);
    let pool = make_pool(vec![Arc::clone(&a)], Duration::from_secs(3600));
    let err = pool.complete(request()).await.expect_err("first call fails");
    assert!(is_transient_error(&err) && !is_rate_limit_error(&err));
    let err = pool.complete(request()).await.expect_err("cooldown");
    let msg = err.to_string();
    assert!(msg.contains("[transient:cooldown]") && msg.contains("all 1 providers"), "{msg}");
    assert_eq!(a.calls(), 1, "a cooling provider is never called");
    let err = pool.stream(request()).await.expect_err("stream honours cooldown too");
    assert!(err.to_string().contains("[transient:cooldown]"));
    assert_eq!(a.calls(), 1);
    assert!(is_transient_error(&err), "the caller may retry later");
    // Out-of-range indices are simply "not in cooldown".
    assert!(!pool.is_in_cooldown(99));
    assert_eq!(pool.targets().len(), 1);
    assert_eq!(pool.config().cooldown, Duration::from_secs(3600));
    assert_eq!(pool.provider_id(), "redteam-pool");
    // A zero cooldown disables cooling entirely: every call tries the provider again.
    let b = Fake::new("b", Mode::Timeout);
    let eager = make_pool(vec![Arc::clone(&b)], Duration::ZERO);
    for _ in 0..3 {
        assert!(eager.complete(request()).await.is_err());
    }
    assert_eq!(b.calls(), 3);
    assert!(!eager.is_in_cooldown(0));
}

#[tokio::test]
async fn permanent_and_control_errors_never_fail_over_and_never_cool_down() {
    let a = Fake::new("a", Mode::Permanent);
    let b = Fake::new("b", Mode::Ok);
    let pool = make_pool(vec![Arc::clone(&a), Arc::clone(&b)], Duration::from_secs(60));
    let err = complete(&pool).await.expect_err("permanent error surfaces");
    assert!(err.to_string().contains("[permanent:400]"), "{err}");
    assert_eq!((a.calls(), b.calls()), (1, 0), "no failover on a permanent error");
    assert!(!pool.is_in_cooldown(0));

    // Opt-in: fail over on every model error.
    let lax = FailoverProviderPool::new(
        "lax",
        vec![
            FailoverTarget::new(Arc::clone(&a) as Arc<dyn LlmProvider>),
            FailoverTarget::new(Arc::clone(&b) as Arc<dyn LlmProvider>),
        ],
        FailoverConfig { cooldown: Duration::from_secs(60), fail_over_on_all_model_errors: true },
    )
    .unwrap();
    let resp = lax.complete(request()).await.unwrap();
    assert_eq!(resp.model, "primary-model");
    assert!(lax.is_in_cooldown(0));
    assert_eq!(b.calls(), 1);

    // Control / budget errors propagate untouched: no failover, no cooldown, no tracker change.
    let cancelled = Fail::with_error(|| CoreError::Cancelled);
    let budget = Fail::with_error(|| CoreError::BudgetExceeded("tokens".to_owned()));
    let blocked = Fail::with_error(|| CoreError::HookBlocked {
        stage: qioqio_core::HookStage::BeforeModel,
        plugin_id: "m10".to_owned(),
        reason: "denied".to_owned(),
    });
    for (prim, want) in [(Arc::clone(&cancelled), "cancelled"), (Arc::clone(&budget), "budget"), (Arc::clone(&blocked), "blocked")] {
        let backup = Fake::new("backup", Mode::Ok);
        let pool = FailoverProviderPool::from_providers(want, vec![prim, backup.clone()], FailoverConfig::default()).unwrap();
        let tracker = pool.rate_limit_tracker();
        let err = pool.complete(request()).await.expect_err(want);
        assert!(!is_transient_error(&err), "{want}: {err}");
        assert_eq!(backup.calls(), 0, "{want}: backup must not be tried");
        assert!(!pool.is_in_cooldown(0), "{want}");
        assert_eq!(tracker.total_429(), 0);
        let err = pool.stream(request()).await.expect_err(want);
        assert!(!is_transient_error(&err));
        assert_eq!(backup.calls(), 0);
    }
}

/// Provider that always returns one fixed error (for control-error cases).
struct Fail {
    make_error: fn() -> CoreError,
}

impl Fail {
    fn with_error(make_error: fn() -> CoreError) -> Arc<Self> {
        Arc::new(Self { make_error })
    }
}

#[async_trait]
impl LlmProvider for Fail {
    fn provider_id(&self) -> &str {
        "fail"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        Err((self.make_error)())
    }

    async fn stream(&self, _request: LlmRequest) -> CoreResult<LlmStream> {
        Err((self.make_error)())
    }
}

#[tokio::test]
async fn model_override_is_applied_per_target_and_empty_pools_are_rejected() {
    assert!(FailoverProviderPool::from_providers("empty", vec![], FailoverConfig::default()).is_err());
    let a = Fake::new("a", Mode::RateLimit);
    let b = Fake::new("b", Mode::Ok);
    let pool = FailoverProviderPool::new(
        "override",
        vec![
            FailoverTarget::new(Arc::clone(&a) as Arc<dyn LlmProvider>).with_model_override("fallback-vision 👨‍👩‍👧‍👦"),
            FailoverTarget::new(Arc::clone(&b) as Arc<dyn LlmProvider>),
        ],
        FailoverConfig::default(),
    )
    .unwrap();
    assert_eq!(pool.targets()[0].model_override.as_deref(), Some("fallback-vision 👨‍👩‍👧‍👦"));
    // The overriding primary still rate-limits, so the untouched backup sees the caller's model.
    let resp = pool.complete(request()).await.unwrap();
    assert_eq!(resp.model, "primary-model");
    let mut req = request();
    req.model = "explicit".to_owned();
    let resp = pool.complete(req).await.unwrap();
    assert_eq!(resp.model, "explicit");
    assert_eq!(pool.targets()[1].model_override, None);
    let shared = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers("shared", vec![Arc::clone(&b) as Arc<dyn LlmProvider>], FailoverConfig::default())
        .unwrap()
        .with_rate_limit_tracker(Arc::clone(&shared));
    assert!(Arc::ptr_eq(&pool.rate_limit_tracker(), &shared));
}

// ---------------------------------------------------------------------------------------------
// Concurrency: storms, cancellation, races
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_429_storm_with_slow_backup_always_terminates_and_recovers() {
    let a = Fake::new("a", Mode::RateLimit);
    let b = Fake::new("b", Mode::Ok);
    let pool = Arc::new(make_pool(vec![Arc::clone(&a), Arc::clone(&b)], Duration::from_millis(60)));
    let tracker = pool.rate_limit_tracker();

    let started = Instant::now();
    let mut tasks = Vec::new();
    for i in 0..96u32 {
        let pool = Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            let mut req = request();
            req.model = format!("m{i}");
            match pool.complete(req).await {
                Ok(resp) => (resp.model, None),
                Err(e) => (String::new(), Some(e.to_string())),
            }
        }));
    }
    let mut ok = 0;
    let mut cooldown_errs = 0;
    for task in tasks {
        let (model, err) = tokio::time::timeout(SOON, task).await.expect("no request may hang").unwrap();
        match err {
            None => {
                assert!(model.starts_with('m'), "{model}");
                ok += 1;
            }
            Some(e) => {
                assert!(e.contains("[transient:cooldown]") || e.contains("[transient:exhausted]"), "{e}");
                cooldown_errs += 1;
            }
        }
    }
    assert!(started.elapsed() < SOON, "the storm is bounded: {:?}", started.elapsed());
    assert!(ok >= 90, "the healthy backup absorbs the storm: ok={ok} errs={cooldown_errs}");
    assert!(tracker.total_429() >= 1);
    assert!(tracker.consecutive_429() <= 1, "successes keep resetting the streak");
    assert!(a.max_in_flight() >= 1);
    assert!(b.max_in_flight() >= 2, "backup really served concurrently: {}", b.max_in_flight());

    // After the primary heals (and its cooldown lapses) it serves again.
    a.set_mode(Mode::Ok);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = a.calls();
    let mut served = 0;
    for _ in 0..16 {
        if complete(&pool).await.is_ok() {
            served += 1;
        }
    }
    assert_eq!(served, 16);
    assert!(a.calls() > before, "healed primary is used again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aborted_callers_mid_failover_leave_the_pool_usable_and_never_poison_it() {
    let hang = Fake::new("hang", Mode::Hang);
    let backup = Fake::new("backup", Mode::Ok);
    let pool = Arc::new(make_pool(vec![Arc::clone(&hang), Arc::clone(&backup)], Duration::from_millis(30)));

    // 64 callers pile up on the hanging primary, then are all cancelled mid-flight.
    let mut callers = Vec::new();
    for _ in 0..64 {
        let pool = Arc::clone(&pool);
        callers.push(tokio::spawn(async move { pool.complete(request()).await }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hang.in_flight.load(Ordering::SeqCst), 64, "every caller is parked on the primary");
    for caller in callers {
        caller.abort();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hang.in_flight.load(Ordering::SeqCst), 0, "aborted callers release their slot");
    // The primary now rate-limits instead of hanging: the pool keeps serving through the backup.
    hang.set_mode(Mode::RateLimit);
    let mut ok = 0;
    for _ in 0..16 {
        if tokio::time::timeout(SOON, complete(&pool)).await.expect("pool must stay responsive").is_ok() {
            ok += 1;
        }
    }
    assert_eq!(ok, 16, "backup serves while the primary hangs");
    assert_eq!(backup.calls(), 16);
    // Streaming callers can be dropped at every stage as well.
    for _ in 0..32 {
        let stream = pool.stream(request()).await;
        drop(stream);
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    hang.set_mode(Mode::Ok);
    assert!(complete(&pool).await.is_ok(), "healed primary serves again");
    assert!(!pool.is_in_cooldown(0));
}

// ---------------------------------------------------------------------------------------------
// stream(): first-chunk failover, forwarding, backpressure, drops
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn stream_fails_over_on_first_chunk_error_and_forwards_later_429s() {
    let a = Fake::new("a", Mode::RateLimit);
    let b = Fake::new("b", Mode::OkThenRateLimit);
    let pool = make_pool(vec![Arc::clone(&a), Arc::clone(&b)], Duration::from_secs(60));
    let tracker = pool.rate_limit_tracker();

    let items = collect(pool.stream(request()).await.unwrap()).await;
    assert!(pool.is_in_cooldown(0), "first-chunk 429 cools the primary");
    assert_eq!(a.calls(), 1);
    let texts: Vec<&str> = items
        .iter()
        .flatten()
        .filter_map(|c| match c {
            LlmStreamChunk::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["partial"], "the partial output before the 429 is preserved");
    assert!(items.iter().any(|r| matches!(r, Err(e) if is_rate_limit_error(e))), "mid-stream 429 is forwarded");
    assert!(items.iter().any(|r| matches!(r, Ok(LlmStreamChunk::Done(_)))), "the stream still terminates");
    assert_eq!(tracker.total_429(), 2, "both the failover 429 and the forwarded 429 are observed");

    // A healthy stream resets the streak.
    b.set_mode(Mode::Ok);
    tracker.observe_429();
    let items = collect(pool.stream(request()).await.unwrap()).await;
    assert!(items.iter().all(CoreResult::is_ok));
    assert_eq!(tracker.consecutive_429(), 0);
}

#[tokio::test]
async fn stream_backpressure_slow_consumer_receives_everything_in_order_and_drops_are_clean() {
    let b = Fake::new("b", Mode::Ok);
    let pool = make_pool(vec![Arc::clone(&b)], Duration::from_secs(60));
    let stream = pool.stream(request()).await.unwrap();
    // Consumer is far slower than the 64-slot forward buffer forces: the stream must not lose data.
    let mut stream = stream;
    let mut got = Vec::new();
    while let Some(item) = stream.recv().await {
        got.push(item);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(matches!(got[0], Ok(LlmStreamChunk::TextDelta(_))));
    assert!(matches!(got[1], Ok(LlmStreamChunk::Done(_))));
    // Dropping the stream immediately (before the first read) is fine.
    drop(pool.stream(request()).await.unwrap());
    drop(pool.stream(request()).await.unwrap());
    assert!(complete(&pool).await.is_ok());
}

#[tokio::test]
async fn silent_open_stream_waits_forever_and_is_safely_droppable() {
    let silent = Fake::new("silent", Mode::Timeout);
    let pool = Arc::new(make_pool(vec![Arc::clone(&silent)], Duration::from_secs(60)));
    // The provider hands back a live channel that never emits: `stream()` waits for the first
    // chunk, so a caller must be able to time out / drop it without wedging the pool.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), pool.stream(request())).await.is_err(),
        "no first chunk yet"
    );
    let waiter = tokio::spawn({
        let pool = Arc::clone(&pool);
        async move { pool.stream(request()).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    waiter.abort();
    let _ = waiter.await;
    // A provider whose `stream()` itself fails returns that error (never a silent success).
    let strict = FailoverProviderPool::from_providers(
        "strict",
        vec![Fail::with_error(err_permanent)],
        FailoverConfig::default(),
    )
    .unwrap();
    let err = strict.stream(request()).await.expect_err("stream() surfaces provider errors");
    assert!(err.to_string().contains("[permanent:400]"), "{err}");
    assert!(!strict.is_in_cooldown(0), "permanent errors never cool down");
    // The pool is still fully usable afterwards.
    silent.set_mode(Mode::Ok);
    assert_eq!(collect(pool.stream(request()).await.unwrap()).await.len(), 2);
    assert!(complete(&pool).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_complete_and_stream_share_cooldown_state_without_races() {
    let a = Fake::new("a", Mode::RateLimit);
    a.fail_429_n.store(40, Ordering::SeqCst);
    let b = Fake::new("b", Mode::Ok);
    let pool = Arc::new(make_pool(vec![Arc::clone(&a), Arc::clone(&b)], Duration::from_millis(15)));
    let mut tasks = Vec::new();
    for i in 0..64 {
        let pool = Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            if i % 2 == 0 {
                pool.complete(request()).await.map(|_| ()).map_err(|e| e.to_string())
            } else {
                let items = collect(pool.stream(request()).await.map_err(|e| e.to_string())?).await;
                if items.iter().all(CoreResult::is_ok) {
                    Ok(())
                } else {
                    Err("stream error".to_owned())
                }
            }
        }));
    }
    let mut ok = 0;
    for task in tasks {
        let res = tokio::time::timeout(SOON, task).await.expect("no hang").unwrap();
        match res {
            Ok(()) => ok += 1,
            Err(e) => assert!(e.contains("[transient:") || e == "stream error", "{e}"),
        }
    }
    assert_eq!(ok, 64, "every request ends on the healthy backup");
    assert_eq!(b.calls(), 64, "every request reaches the healthy backup exactly once");
    assert!(pool.rate_limit_tracker().total_429() >= 1);
    assert_eq!(a.in_flight.load(Ordering::SeqCst), 0);
    assert_eq!(b.in_flight.load(Ordering::SeqCst), 0);
}
