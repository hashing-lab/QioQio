use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ChatMessage, CoreError, LlmProvider, LlmRequest, LlmStreamChunk};
use qioqio_llm::{
    EndpointOverride, FailoverConfig, FailoverProviderPool, GenaiLlmProvider,
    GenaiProviderConfig, MockLlmProvider, RateLimitTracker, is_rate_limit_error,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn base_request(model: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "You are a deterministic test harness.".to_owned(),
        messages: vec![ChatMessage::user("hello")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

#[test]
fn rate_limit_tracker_counters_reset_and_threshold() {
    let tracker = RateLimitTracker::new();
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 0);
    assert!(!tracker.is_rate_limited(0));
    assert!(!tracker.is_rate_limited(1));

    tracker.observe_429();
    tracker.observe_429();
    assert_eq!(tracker.consecutive_429(), 2);
    assert_eq!(tracker.total_429(), 2);
    assert!(!tracker.is_rate_limited(0));
    assert!(tracker.is_rate_limited(2));
    assert!(!tracker.is_rate_limited(3));

    tracker.reset();
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 2);
    assert!(!tracker.is_rate_limited(1));

    tracker.observe_429();
    assert_eq!(tracker.consecutive_429(), 1);
    assert_eq!(tracker.total_429(), 3);
}

#[test]
fn is_rate_limit_error_classification() {
    assert!(is_rate_limit_error(&CoreError::Model(
        "[transient:429] rate limit: slow down".to_owned()
    )));
    assert!(is_rate_limit_error(&CoreError::Model(
        "HTTP 429 Too Many Requests".to_owned()
    )));
    assert!(is_rate_limit_error(&CoreError::Model(
        "Rate Limit Exceeded".to_owned()
    )));

    assert!(!is_rate_limit_error(&CoreError::Model(
        "[permanent:400] max 429 chars allowed".to_owned()
    )));
    assert!(!is_rate_limit_error(&CoreError::Model(
        "[transient:503] service unavailable".to_owned()
    )));
    assert!(!is_rate_limit_error(&CoreError::Cancelled));
    assert!(!is_rate_limit_error(&CoreError::Io(std::io::Error::other(
        "broken pipe"
    ))));
}

#[tokio::test]
async fn failover_pool_complete_tracks_consecutive_429_and_resets_on_success() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));
    let shared_tracker = Arc::new(RateLimitTracker::new());

    let pool = FailoverProviderPool::from_providers(
        "pool-complete",
        vec![primary.clone(), backup.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(15),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&shared_tracker));
    assert!(Arc::ptr_eq(&pool.rate_limit_tracker(), &shared_tracker));

    // Both targets fail with 429 -> exhausted, consecutive=2, total=2
    primary.push_rate_limit("p-429");
    backup.push_rate_limit("b-429");
    let err = pool.complete(base_request("m")).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[transient:exhausted]")));
    assert_eq!(shared_tracker.consecutive_429(), 2);
    assert_eq!(shared_tracker.total_429(), 2);
    assert!(shared_tracker.is_rate_limited(2));

    // Wait for cooldown, primary returns non-429 503, backup succeeds -> consecutive=0, total=2
    tokio::time::sleep(Duration::from_millis(25)).await;
    primary.push_transient_error("p-503");
    backup.push_text("recovered");
    let ok = pool.complete(base_request("m")).await.unwrap();
    assert_eq!(ok.content, "recovered");
    assert_eq!(shared_tracker.consecutive_429(), 0);
    assert_eq!(shared_tracker.total_429(), 2);
    assert!(!shared_tracker.is_rate_limited(1));

    // Permanent error containing "429" does not increment tracker
    tokio::time::sleep(Duration::from_millis(25)).await;
    primary.push_error(CoreError::Model(
        "[permanent:400] prompt exceeded 429 limit".to_owned(),
    ));
    let perm = pool.complete(base_request("m")).await.unwrap_err();
    assert!(matches!(perm, CoreError::Model(m) if m.contains("[permanent:400]")));
    assert_eq!(shared_tracker.consecutive_429(), 0);
    assert_eq!(shared_tracker.total_429(), 2);
}

#[tokio::test]
async fn failover_pool_stream_tracks_429_and_resets_on_ok_or_empty() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let body = r#"{"error":{"message":"rate limit"}}"#;
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        }
    });

    let primary_genai = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("primary-genai").with_endpoint(
                EndpointOverride::new()
                    .with_base_url(format!("http://{addr}/v1/"))
                    .with_api_key("test-key")
                    .with_adapter_kind("openai"),
            ),
        )
        .unwrap(),
    );
    let backup = Arc::new(MockLlmProvider::new("backup-stream"));
    backup.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:429] channel peek rate limit".to_owned(),
    ))]);

    let pool = FailoverProviderPool::from_providers(
        "pool-stream",
        vec![primary_genai, backup.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(15),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();
    let tracker = pool.rate_limit_tracker();

    // 1. Handshake 429 on Genai + peeked channel 429 on Mock -> consecutive=2, total=2
    let err = pool.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(matches!(err, CoreError::Model(m) if m.contains("[transient:exhausted]")));
    assert_eq!(tracker.consecutive_429(), 2);
    assert_eq!(tracker.total_429(), 2);

    // 2. Cooldown expires, backup returns Ok chunk followed by mid-stream 429 error
    tokio::time::sleep(Duration::from_millis(25)).await;
    backup.push_stream_chunks(vec![
        Ok(LlmStreamChunk::TextDelta("partial".to_owned())),
        Err(CoreError::Model("[transient:429] midstream 429".to_owned())),
    ]);
    let mut s = pool.stream(base_request("gpt-4o")).await.unwrap();
    assert_eq!(
        s.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("partial".to_owned())
    );
    // The pool observes a forwarded 429 before handing it over, so the counters are only
    // stable once the error has been received. The reset on the first Ok chunk is what
    // keeps the consecutive counter at 1 rather than 3.
    let mid_err = s.recv().await.unwrap().unwrap_err();
    assert!(is_rate_limit_error(&mid_err));
    assert_eq!(tracker.consecutive_429(), 1);
    assert_eq!(tracker.total_429(), 3);

    // 3. Empty stream (None) resets consecutive_429 while preserving total_429
    let empty_mock = Arc::new(MockLlmProvider::new("empty-mock"));
    empty_mock.push_stream_chunks(vec![]);
    let empty_pool = FailoverProviderPool::from_providers(
        "pool-empty",
        vec![empty_mock],
        FailoverConfig::default(),
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker));
    let mut empty_stream = empty_pool.stream(base_request("m")).await.unwrap();
    assert!(empty_stream.recv().await.is_none());
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 3);

    server.await.unwrap();
}

#[tokio::test]
async fn rate_limit_tracker_concurrent_updates_thread_safe() {
    let tracker = Arc::new(RateLimitTracker::new());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let t = Arc::clone(&tracker);
        handles.push(tokio::spawn(async move {
            for _ in 0..25 {
                t.observe_429();
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(tracker.total_429(), 200);
    assert_eq!(tracker.consecutive_429(), 200);
}

#[tokio::test]
async fn failover_pool_rate_limit_backoff_recovers_single_tier_without_tripping_breaker() {
    let primary = Arc::new(MockLlmProvider::new("single-tier"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "pool-rl-backoff",
        vec![primary.clone()],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker))
    .with_rate_limit_backoff(3, Duration::from_millis(5), Duration::from_millis(20));

    // complete(): two transient 429s followed by success recover seamlessly.
    primary.push_rate_limit("burst-1");
    primary.push_rate_limit("burst-2");
    primary.push_text("ok-after-backoff");
    let resp = pool.complete(base_request("m")).await.unwrap();
    assert_eq!(resp.content, "ok-after-backoff");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 2);

    // stream(): two transient 429s followed by stream chunk recover seamlessly.
    primary.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:429] stream burst 1".to_owned(),
    ))]);
    primary.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:429] stream burst 2".to_owned(),
    ))]);
    primary.push_stream_chunks(vec![Ok(LlmStreamChunk::TextDelta(
        "stream-ok".to_owned(),
    ))]);
    let mut s = pool.stream(base_request("m")).await.unwrap();
    assert_eq!(
        s.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("stream-ok".to_owned())
    );
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(tracker.consecutive_429(), 0);
    assert_eq!(tracker.total_429(), 4);
}

#[tokio::test]
async fn rate_limit_tracker_aimd_steps_down_and_recovers_after_clean_window() {
    let tracker = RateLimitTracker::new();
    assert_eq!(tracker.adaptive_concurrency(3), 3);

    // First 429 steps down concurrency from 3 -> 2 (subsequent instant 429s within debounce stay at 2).
    tracker.observe_429();
    tracker.observe_429();
    assert_eq!(
        tracker.adaptive_concurrency_with_policy(3, Duration::from_millis(25), 2),
        2
    );

    // Clean successes before recovery window expires do NOT recover early.
    tracker.observe_success();
    tracker.observe_success();
    assert_eq!(
        tracker.adaptive_concurrency_with_policy(3, Duration::from_millis(25), 2),
        2
    );

    // Once clean window elapses with >= 2 clean successes, AIMD steps back up +1 (2 -> 3).
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert_eq!(
        tracker.adaptive_concurrency_with_policy(3, Duration::from_millis(25), 2),
        3
    );
    assert_eq!(tracker.throttle_steps(), 0);
}
