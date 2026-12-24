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
async fn failover_pool_transient_5xx_and_network_backoff_recovers_without_polluting_429() {
    let primary = Arc::new(MockLlmProvider::new("single-tier-5xx"));
    let tracker = Arc::new(RateLimitTracker::new());
    let pool = FailoverProviderPool::from_providers(
        "pool-transient-backoff",
        vec![primary.clone()],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_rate_limit_tracker(Arc::clone(&tracker))
    .with_fail_over_on_tier_rejection(true)
    .with_rate_limit_backoff(3, Duration::from_millis(5), Duration::from_millis(20));

    // 1. complete(): 504 + 502 recover seamlessly without tripping breaker or incrementing 429.
    primary.push_error(CoreError::Model(
        "[transient:504] upstream gateway timeout".to_owned(),
    ));
    primary.push_error(CoreError::Model(
        "[transient:502] bad gateway".to_owned(),
    ));
    primary.push_text("ok-after-504");
    let resp = pool.complete(base_request("m")).await.unwrap();
    assert_eq!(resp.content, "ok-after-504");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(tracker.total_429(), 0);
    assert_eq!(tracker.consecutive_429(), 0);

    // 2. stream(): 504 stream-start + premature empty stream recover seamlessly without polluting 429.
    primary.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:504] upstream server error: Web stream error".to_owned(),
    ))]);
    primary.push_stream_chunks(vec![]);
    primary.push_stream_chunks(vec![Ok(LlmStreamChunk::TextDelta(
        "stream-ok-after-504".to_owned(),
    ))]);
    let mut s = pool.stream(base_request("m")).await.unwrap();
    assert_eq!(
        s.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("stream-ok-after-504".to_owned())
    );
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(tracker.total_429(), 0);

    // 3. Hard tier auth/billing rejection ([tier:401]) MUST NOT retry in the transient backoff loop.
    let before_calls = primary.request_count();
    primary.push_error(CoreError::Model("[tier:401] invalid api key".to_owned()));
    primary.push_text("must-not-be-reached");
    let err = pool.complete(base_request("m")).await.unwrap_err();
    assert!(err.to_string().contains("[transient:exhausted]"));
    assert_eq!(
        primary.request_count(),
        before_calls + 1,
        "hard [tier:401] must not consume transient backoff retries"
    );
    assert!(pool.is_in_cooldown(0));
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

#[test]
fn rate_limit_precedence_over_400_403_and_quota_and_billing_402_classification() {
    use qioqio_llm::{
        classify_http_error, is_hard_auth_or_quota_tier_error, is_tier_rejection_error,
        is_transient_error,
    };

    // 1. Rate-limit semantics MUST beat HTTP 400/403 and beat "quota" wording.
    for (status, body) in [
        (400, r#"{"error":{"message":"rate limit quota exceeded"}}"#),
        (403, r#"{"error":{"message":"Too many requests for this key"}}"#),
        (400, r#"{"error":{"message":"RPM limit reached (quota)"}}"#),
        (403, r#"{"error":{"message":"TPM exceeded per minute"}}"#),
        (403, r#"{"error":{"message":"QPS quota limit exceeded"}}"#),
        (400, r#"{"error":{"message":"触发速率限制，请稍后重试"}}"#),
        (403, r#"{"error":{"message":"每分钟请求配额已满"}}"#),
        (403, r#"{"error":{"message":"分钟级限流"}}"#),
        (400, r#"{"error":{"code":"1302","message":"quota limit"}}"#),
        (403, r#"{"error":{"code": 1305, "message":"high concurrency"}}"#),
        (403, r#"{"error":{"code":"1311","message":"rate throttled"}}"#),
        (429, r#"{"error":{"type":"rate_limit_error","message":"insufficient_quota per minute"}}"#),
        (429, r#"{"error":{"message":"quota exceeded"}}"#),
    ] {
        let err = classify_http_error(status, body);
        let msg = err.to_string();
        assert!(
            msg.contains("[transient:429]"),
            "status={status} body={body} expected [transient:429], got: {msg}"
        );
        assert!(is_rate_limit_error(&err), "{msg}");
        assert!(is_transient_error(&err), "{msg}");
        assert!(!is_tier_rejection_error(&err), "{msg}");
        assert!(!is_hard_auth_or_quota_tier_error(&err), "{msg}");
    }

    // 2. Hard billing / balance exhaustion markers classify as [tier:402] when NOT rate-limited.
    for (status, body) in [
        (
            429,
            r#"Status: 429 Too Many Requests {"error":{"type":"insufficient_quota","message":"You exceeded your current quota, check billing"}}"#,
        ),
        (400, r#"{"error":{"type":"billing_error","message":"Your credit balance is too low"}}"#),
        (403, r#"{"error":{"message":"insufficient balance on account"}}"#),
        (403, r#"{"error":{"message":"账户欠费，请充值"}}"#),
        (400, r#"{"error":{"message":"账户余额不足"}}"#),
        (403, r#"{"error":{"message":"account in arrearage"}}"#),
    ] {
        let err = classify_http_error(status, body);
        let msg = err.to_string();
        assert!(
            msg.contains("[tier:402]"),
            "status={status} body={body} expected [tier:402], got: {msg}"
        );
        assert!(is_tier_rejection_error(&err), "{msg}");
        assert!(is_hard_auth_or_quota_tier_error(&err), "{msg}");
        assert!(!is_rate_limit_error(&err), "{msg}");
        assert!(!is_transient_error(&err), "{msg}");
    }

    // 3. Ordinary 400 mentioning 1302 as a count (not error code) stays [permanent:400].
    let plain_400 = classify_http_error(400, "prompt exceeded 1302 tokens");
    assert!(plain_400.to_string().contains("[permanent:400]"));
    assert!(!is_rate_limit_error(&plain_400));

    // 4. Untagged model errors follow the same precedence.
    let untagged_rl = CoreError::Model("HTTP 403: 每分钟速率限制 (quota)".to_owned());
    assert!(is_rate_limit_error(&untagged_rl));
    assert!(is_transient_error(&untagged_rl));
    assert!(!is_tier_rejection_error(&untagged_rl));

    let untagged_billing = CoreError::Model("HTTP 429: insufficient_quota".to_owned());
    assert!(!is_rate_limit_error(&untagged_billing));
    assert!(!is_transient_error(&untagged_billing));
    assert!(is_tier_rejection_error(&untagged_billing));
    assert!(is_hard_auth_or_quota_tier_error(&untagged_billing));
}

#[tokio::test]
async fn genai_http_403_vendor_1302_and_429_insufficient_quota_classify_precisely() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let responses = [
            (
                "403 Forbidden",
                r#"{"error":{"code":"1302","message":"quota limit reached"}}"#,
            ),
            (
                "429 Too Many Requests",
                r#"{"error":{"type":"insufficient_quota","message":"You exceeded your current quota, please check billing."}}"#,
            ),
        ];
        for (status, body) in responses {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        }
    });

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("precedence-http").with_endpoint(
            EndpointOverride::new()
                .with_base_url(format!("http://{addr}/v1/"))
                .with_api_key("test-key")
                .with_adapter_kind("openai"),
        ),
    )
    .unwrap();

    let err_1302 = provider.complete(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        err_1302.to_string().contains("[transient:429]"),
        "403 vendor 1302 must map to [transient:429], got: {err_1302}"
    );
    assert!(is_rate_limit_error(&err_1302));

    let err_billing = provider.complete(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        err_billing.to_string().contains("[tier:402]"),
        "429 insufficient_quota must map to [tier:402], got: {err_billing}"
    );
    assert!(!is_rate_limit_error(&err_billing));
    assert!(qioqio_llm::is_hard_auth_or_quota_tier_error(&err_billing));

    server.await.unwrap();
}

#[tokio::test]
async fn cross_process_key_cooldown_store_is_atomic_secret_free_bounded_and_fail_open() {
    use qioqio_llm::{
        DEFAULT_KEY_COOLDOWN_TTL, FailoverTarget, KeyCooldownStore, MAX_KEY_COOLDOWN_TTL,
        key_cooldown_fingerprint,
    };

    let tmp = tempfile::TempDir::new().unwrap();
    let store_path = tmp.path().join("cooldowns.json");

    // 1. Fingerprint stability & zero-secret guarantee.
    let secret_a = "sk-secret-primary-abcdef123456";
    let secret_b = "sk-secret-backup-zyxwvu987654";
    let fp_a = key_cooldown_fingerprint("https://api.example.com/v1/", "m1", Some(secret_a));
    let fp_a_norm = key_cooldown_fingerprint("https://api.example.com/v1", "m1", Some(secret_a));
    let fp_b = key_cooldown_fingerprint("https://api.example.com/v1", "m1", Some(secret_b));
    assert_eq!(fp_a, fp_a_norm);
    assert_ne!(fp_a, fp_b);
    assert_eq!(fp_a.len(), 24);
    assert!(fp_a.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert!(!fp_a.contains("sk-secret"));

    // 2. Bounded TTL: default 5 min, max capped at 10 min (not 1 hour).
    let default_store = KeyCooldownStore::new(&store_path);
    assert_eq!(default_store.ttl(), DEFAULT_KEY_COOLDOWN_TTL);
    let capped_store = KeyCooldownStore::new(&store_path).with_ttl(Duration::from_secs(3600));
    assert_eq!(capped_store.ttl(), MAX_KEY_COOLDOWN_TTL);

    // 3. Tolerant read on missing & corrupt file.
    assert!(default_store.load_active().is_empty());
    std::fs::write(&store_path, "{not-valid-json").unwrap();
    assert!(default_store.load_active().is_empty());

    // 4. Cross-process sharing: Pool A cools down key A; Pool B skips key A and serves from key B.
    let store_a = Arc::new(KeyCooldownStore::new(&store_path).with_ttl(Duration::from_secs(300)));
    let p_a1 = Arc::new(MockLlmProvider::new("a-primary"));
    let p_a2 = Arc::new(MockLlmProvider::new("a-backup"));
    p_a1.push_error(CoreError::Model("[tier:402] insufficient balance".to_owned()));
    p_a2.push_text("served-by-pool-a-backup");

    let pool_a = FailoverProviderPool::new(
        "pool-a",
        vec![
            FailoverTarget::new(p_a1.clone()).with_cooldown_key(fp_a.clone()),
            FailoverTarget::new(p_a2.clone()).with_cooldown_key(fp_b.clone()),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_fail_over_on_tier_rejection(true)
    .with_key_cooldown_store(Arc::clone(&store_a));

    let resp_a = pool_a.complete(base_request("m1")).await.unwrap();
    assert_eq!(resp_a.content, "served-by-pool-a-backup");

    // Verify persisted file contains fingerprint and ZERO raw secrets or leftover tmp files.
    let disk_json = std::fs::read_to_string(&store_path).unwrap();
    assert!(disk_json.contains(&fp_a), "expected fingerprint on disk: {disk_json}");
    assert!(!disk_json.contains(secret_a), "raw secret must never be written to disk");
    assert!(!disk_json.contains(secret_b), "raw secret must never be written to disk");
    let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "atomic rename must leave zero tmp files");

    // Pool B (fresh instance simulating another process) sees key A cooled down and goes straight to key B.
    let store_b = Arc::new(KeyCooldownStore::new(&store_path).with_ttl(Duration::from_secs(300)));
    let p_b1 = Arc::new(MockLlmProvider::new("b-primary"));
    let p_b2 = Arc::new(MockLlmProvider::new("b-backup"));
    p_b1.push_text("should-be-skipped-while-b-healthy");
    p_b2.push_text("served-directly-by-b-backup");
    let pool_b = FailoverProviderPool::new(
        "pool-b",
        vec![
            FailoverTarget::new(p_b1.clone()).with_cooldown_key(fp_a.clone()),
            FailoverTarget::new(p_b2.clone()).with_cooldown_key(fp_b.clone()),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_fail_over_on_tier_rejection(true)
    .with_key_cooldown_store(Arc::clone(&store_b));

    assert!(pool_b.is_in_cooldown(0));
    assert!(!pool_b.is_in_cooldown(1));
    let resp_b = pool_b.complete(base_request("m1")).await.unwrap();
    assert_eq!(resp_b.content, "served-directly-by-b-backup");
    assert_eq!(p_b1.request_count(), 0);
    assert_eq!(p_b2.request_count(), 1);

    // 5. CRITICAL FAIL-OPEN INVARIANT: when ALL keys are cooled down (persisted or in-memory),
    //    the pool MUST fail-open and probe the earliest-expiring target rather than deadlocking.
    store_b.record_cooldown(&fp_a, Duration::from_secs(120), "earlier-expiry");
    store_b.record_cooldown(&fp_b, Duration::from_secs(300), "later-expiry");
    assert!(pool_b.is_in_cooldown(0));
    assert!(pool_b.is_in_cooldown(1));

    // Target 0 expires earlier (120s < 300s) so fail-open probes target 0 and heals it on success!
    let resp_fail_open = pool_b.complete(base_request("m1")).await.unwrap();
    assert_eq!(resp_fail_open.content, "should-be-skipped-while-b-healthy");
    assert_eq!(p_b1.request_count(), 1);
    assert!(!pool_b.is_in_cooldown(0), "successful fail-open probe clears cooldown");
    assert!(
        !store_b.load_active().contains_key(&fp_a),
        "successful probe clears persisted cooldown entry"
    );

    // 6. Fail-open rotation when probed target still fails: probing refreshes its cooldown so
    //    the next request rotates to the other target.
    let p_rot1 = Arc::new(MockLlmProvider::new("rot-1"));
    let p_rot2 = Arc::new(MockLlmProvider::new("rot-2"));
    p_rot1.push_error(CoreError::Model("[transient:503] still down".to_owned()));
    p_rot2.push_text("rot-2-recovered");
    let rot_path = tmp.path().join("rot.json");
    let rot_store = Arc::new(KeyCooldownStore::new(&rot_path).with_ttl(Duration::from_secs(300)));
    rot_store.record_cooldown("fp-rot-1", Duration::from_secs(10), "older");
    rot_store.record_cooldown("fp-rot-2", Duration::from_secs(20), "newer");
    let rot_pool = FailoverProviderPool::new(
        "pool-rot",
        vec![
            FailoverTarget::new(p_rot1.clone()).with_cooldown_key("fp-rot-1"),
            FailoverTarget::new(p_rot2.clone()).with_cooldown_key("fp-rot-2"),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(60),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_key_cooldown_store(rot_store);

    // First call probes rot-1 (10s < 20s) which fails -> rot-1 gets refreshed to 60s.
    let err1 = rot_pool.complete(base_request("m1")).await.unwrap_err();
    assert!(err1.to_string().contains("[transient:exhausted]"));
    assert_eq!(p_rot1.request_count(), 1);
    assert_eq!(p_rot2.request_count(), 0);
    // Second call probes rot-2 (20s < 60s) which succeeds!
    let ok2 = rot_pool.complete(base_request("m1")).await.unwrap();
    assert_eq!(ok2.content, "rot-2-recovered");
    assert_eq!(p_rot2.request_count(), 1);
}
