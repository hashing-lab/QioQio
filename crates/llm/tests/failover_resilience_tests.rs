use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ChatMessage, CoreError, LlmProvider, LlmRequest, LlmStreamChunk};
use qioqio_llm::{
    EndpointOverride, FailoverConfig, FailoverProviderPool, FailoverTarget, GenaiLlmProvider,
    GenaiProviderConfig, MockLlmProvider, is_tier_rejection_error, is_transient_error,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn sample_request(model: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: String::new(),
        messages: vec![ChatMessage::user("hello")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: Some(32),
        timeout_ms: None,
    }
}

async fn read_http_request(socket: &mut BufReader<tokio::net::TcpStream>) {
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        let n = socket.read_line(&mut line).await.unwrap();
        if n == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    if content_length > 0 {
        let mut body = vec![0u8; content_length];
        socket.read_exact(&mut body).await.unwrap();
    }
}

async fn spawn_http_script(responses: Vec<(&'static str, &'static str, &'static str)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for (status, mime, body) in responses {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let mut reader = BufReader::new(stream);
            read_http_request(&mut reader).await;
            let mut stream = reader.into_inner();
            let raw = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(raw.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    format!("http://{addr}/v1/")
}

#[tokio::test]
async fn tier_auth_quota_and_thinking_400_fail_over_when_enabled() {
    let primary_url = spawn_http_script(vec![
        (
            "402 Payment Required",
            "application/json",
            r#"{"error":{"message":"insufficient balance"}}"#,
        ),
        (
            "401 Unauthorized",
            "application/json",
            r#"{"error":{"message":"invalid api key"}}"#,
        ),
        (
            "400 Bad Request",
            "application/json",
            r#"{"error":{"message":"thinking.budget_tokens is not supported for this model"}}"#,
        ),
    ])
    .await;

    let backup_url = spawn_http_script(vec![
        (
            "200 OK",
            "application/json",
            r#"{"id":"b1","model":"backup-m","choices":[{"index":0,"message":{"role":"assistant","content":"from-backup-1"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ),
        (
            "200 OK",
            "application/json",
            r#"{"id":"b2","model":"backup-m","choices":[{"index":0,"message":{"role":"assistant","content":"from-backup-2"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ),
        (
            "200 OK",
            "application/json",
            r#"{"id":"b3","model":"backup-m","choices":[{"index":0,"message":{"role":"assistant","content":"from-backup-3"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ),
    ])
    .await;

    let primary: Arc<dyn LlmProvider> = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("primary-openai").with_endpoint(
                EndpointOverride::new()
                    .with_base_url(primary_url)
                    .with_adapter_kind("openai")
                    .with_api_key("k-primary")
                    .with_model_override("primary-m"),
            ),
        )
        .unwrap(),
    );
    let backup: Arc<dyn LlmProvider> = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("backup-openai").with_endpoint(
                EndpointOverride::new()
                    .with_base_url(backup_url)
                    .with_adapter_kind("openai")
                    .with_api_key("k-backup")
                    .with_model_override("backup-m"),
            ),
        )
        .unwrap(),
    );

    let pool = FailoverProviderPool::new(
        "tier-failover-test",
        vec![
            FailoverTarget::new(primary).with_model_override("openai::primary-m"),
            FailoverTarget::new(backup).with_model_override("openai::backup-m"),
        ],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_breaker_threshold(3)
    .with_fail_over_on_tier_rejection(true);

    // 1st failure (402): fails over immediately, breaker stays closed (1/3)
    let r1 = pool.complete(sample_request("openai::primary-m")).await.unwrap();
    assert_eq!(r1.content, "from-backup-1");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(pool.consecutive_failures(0), 1);

    // 2nd failure (401): fails over immediately, breaker stays closed (2/3)
    let r2 = pool.complete(sample_request("openai::primary-m")).await.unwrap();
    assert_eq!(r2.content, "from-backup-2");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(pool.consecutive_failures(0), 2);

    // 3rd failure (thinking 400): fails over AND opens breaker (3/3)
    let r3 = pool.complete(sample_request("openai::primary-m")).await.unwrap();
    assert_eq!(r3.content, "from-backup-3");
    assert!(pool.is_in_cooldown(0));
    assert_eq!(pool.consecutive_failures(0), 3);
}

#[tokio::test]
async fn breaker_threshold_and_half_open_recovery_work_cleanly() {
    let primary = Arc::new(MockLlmProvider::new("primary"));
    let backup = Arc::new(MockLlmProvider::new("backup"));

    // 3 failures open the breaker; then after cooldown, 1 failure re-opens it;
    // after the second cooldown, a success resets consecutive failures to 0.
    primary.push_error(CoreError::Model("[tier:402] out of credit 1".to_owned()));
    primary.push_error(CoreError::Model("[tier:402] out of credit 2".to_owned()));
    primary.push_error(CoreError::Model("[tier:402] out of credit 3".to_owned()));
    primary.push_error(CoreError::Model("[tier:402] half-open fail".to_owned()));
    primary.push_text("primary-recovered");

    for i in 1..=4 {
        backup.push_text(format!("backup-{i}"));
    }

    assert!(is_tier_rejection_error(&CoreError::Model(
        "[tier:402] quota".to_owned()
    )));
    assert!(!is_transient_error(&CoreError::Model(
        "[tier:402] quota".to_owned()
    )));

    let pool = FailoverProviderPool::from_providers(
        "breaker-half-open",
        vec![primary.clone(), backup.clone()],
        FailoverConfig {
            cooldown: Duration::from_millis(80),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_breaker_threshold(3)
    .with_fail_over_on_tier_rejection(true);

    for expected in ["backup-1", "backup-2"] {
        let resp = pool.complete(sample_request("m")).await.unwrap();
        assert_eq!(resp.content, expected);
        assert!(!pool.is_in_cooldown(0));
    }
    let resp3 = pool.complete(sample_request("m")).await.unwrap();
    assert_eq!(resp3.content, "backup-3");
    assert!(pool.is_in_cooldown(0));

    // Wait for cooldown -> half-open probe fails -> immediately re-opens cooldown.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let resp4 = pool.complete(sample_request("m")).await.unwrap();
    assert_eq!(resp4.content, "backup-4");
    assert!(pool.is_in_cooldown(0));

    // Wait for second cooldown -> half-open probe succeeds -> resets streak to 0.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let resp5 = pool.complete(sample_request("m")).await.unwrap();
    assert_eq!(resp5.content, "primary-recovered");
    assert!(!pool.is_in_cooldown(0));
    assert_eq!(pool.consecutive_failures(0), 0);
}

#[tokio::test]
async fn handshake_timeout_fails_over_while_long_streaming_body_survives() {
    // Primary accepts TCP and stalls forever without sending headers.
    let hang_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_url = format!("http://{}/v1/", hang_listener.local_addr().unwrap());
    tokio::spawn(async move {
        if let Ok((stream, _)) = hang_listener.accept().await {
            let mut reader = BufReader::new(stream);
            read_http_request(&mut reader).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Backup responds with headers + first chunk quickly, then streams slowly over ~350ms
    // (longer than the 180ms handshake timeout, shorter than the 500ms stream_idle_timeout).
    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url = format!("http://{}/v1/", slow_listener.local_addr().unwrap());
    tokio::spawn(async move {
        if let Ok((stream, _)) = slow_listener.accept().await {
            let mut reader = BufReader::new(stream);
            read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Cache-Control: no-cache\r\n",
                "Connection: close\r\n\r\n",
            );
            let _ = sock.write_all(headers.as_bytes()).await;
            let chunks = [
                "data: {\"id\":\"s\",\"model\":\"backup-m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"part1-\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"s\",\"model\":\"backup-m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"part2-\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"s\",\"model\":\"backup-m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"part3\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"s\",\"model\":\"backup-m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ];
            for (idx, chunk) in chunks.iter().enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(85)).await;
                }
                if sock.write_all(chunk.as_bytes()).await.is_err() {
                    break;
                }
                let _ = sock.flush().await;
            }
            let _ = sock.shutdown().await;
        }
    });

    let primary: Arc<dyn LlmProvider> = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("hang-primary")
                .with_handshake_timeout_ms(180)
                .with_stream_idle_timeout_ms(500)
                .with_endpoint(
                    EndpointOverride::new()
                        .with_base_url(hang_url)
                        .with_adapter_kind("openai")
                        .with_api_key("k1")
                        .with_model_override("m1"),
                ),
        )
        .unwrap(),
    );
    let backup: Arc<dyn LlmProvider> = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("slow-stream-backup")
                .with_handshake_timeout_ms(180)
                .with_stream_idle_timeout_ms(500)
                .with_endpoint(
                    EndpointOverride::new()
                        .with_base_url(slow_url)
                        .with_adapter_kind("openai")
                        .with_api_key("k2")
                        .with_model_override("backup-m"),
                ),
        )
        .unwrap(),
    );

    let pool = FailoverProviderPool::new(
        "handshake-vs-stream",
        vec![
            FailoverTarget::new(primary).with_model_override("openai::m1"),
            FailoverTarget::new(backup).with_model_override("openai::backup-m"),
        ],
        FailoverConfig::default(),
    )
    .unwrap();

    let mut rx = pool.stream(sample_request("openai::m1")).await.unwrap();
    let mut final_text = String::new();
    while let Some(item) = rx.recv().await {
        if let LlmStreamChunk::Done(resp) = item.unwrap() {
            final_text = resp.content;
        }
    }
    assert_eq!(final_text, "part1-part2-part3");
}

#[tokio::test]
async fn stream_idle_timeout_aborts_stalled_midstream() {
    let stall_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stall_url = format!("http://{}/v1/", stall_listener.local_addr().unwrap());
    tokio::spawn(async move {
        if let Ok((stream, _)) = stall_listener.accept().await {
            let mut reader = BufReader::new(stream);
            read_http_request(&mut reader).await;
            let mut sock = reader.into_inner();
            let raw = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"id\":\"s\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"},\"finish_reason\":null}]}\n\n",
            );
            let _ = sock.write_all(raw.as_bytes()).await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("midstream-stall")
            .with_handshake_timeout_ms(500)
            .with_stream_idle_timeout_ms(150)
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(stall_url)
                    .with_adapter_kind("openai")
                    .with_api_key("k")
                    .with_model_override("m"),
            ),
    )
    .unwrap();

    let mut rx = provider.stream(sample_request("openai::m")).await.unwrap();
    let mut saw_timeout = false;
    while let Some(item) = rx.recv().await {
        if let Err(CoreError::Model(msg)) = item
            && msg.contains("[transient:timeout]")
            && msg.contains("stream idle")
        {
            saw_timeout = true;
            break;
        }
    }
    assert!(saw_timeout, "expected stream idle timeout error");
}

#[tokio::test]
async fn active_stream_survives_past_request_timeout_when_idle_timeout_is_set() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let active_url = format!("http://{addr}/v1");

    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let mut reader = tokio::io::BufReader::new(stream);
            let mut buf = String::new();
            while reader.read_line(&mut buf).await.unwrap_or(0) > 0 {
                if buf.ends_with("\r\n\r\n") {
                    break;
                }
            }
            let mut sock = reader.into_inner();
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.flush().await;
            // Stream 6 chunks spaced 60ms apart (~360ms total > request.timeout_ms=200ms).
            for i in 0..6 {
                let chunk = format!(
                    "data: {{\"id\":\"s\",\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"c{i}\"}},\"finish_reason\":null}}]}}\n\n"
                );
                let _ = sock.write_all(chunk.as_bytes()).await;
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let done = concat!(
                "data: {\"id\":\"s\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let _ = sock.write_all(done.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("active-long-stream")
            .with_handshake_timeout_ms(200)
            .with_stream_idle_timeout_ms(200)
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(active_url)
                    .with_adapter_kind("openai")
                    .with_api_key("k")
                    .with_model_override("m"),
            ),
    )
    .unwrap();

    let mut req = sample_request("openai::m");
    req.timeout_ms = Some(200);
    let mut rx = provider.stream(req).await.unwrap();
    let mut final_content = String::new();
    while let Some(item) = rx.recv().await {
        match item {
            Ok(qioqio_core::LlmStreamChunk::Done(resp)) => {
                final_content = resp.content;
            }
            Ok(_) => {}
            Err(e) => panic!("active stream should not time out while chunks flow: {e}"),
        }
    }
    assert_eq!(final_content, "c0c1c2c3c4c5");
}

#[tokio::test]
async fn hard_tier_auth_quota_rejection_applies_extended_cooldown_while_zero_stays_fast() {
    // 1. With cooldown >= 1s (30s), a [tier:402] rejection applies extended cooldown >= 300s,
    //    while a normal transient 503 stays at base cooldown <= 30s.
    let key0 = Arc::new(MockLlmProvider::new("key0"));
    let key1 = Arc::new(MockLlmProvider::new("key1"));
    let key2 = Arc::new(MockLlmProvider::new("key2"));
    key0.push_error(CoreError::Model("[tier:402] quota exhausted".to_owned()));
    key1.push_error(CoreError::Model("[transient:503] busy".to_owned()));
    key2.push_text("served-by-key2");

    let pool = FailoverProviderPool::from_providers(
        "multi-key-cooldown",
        vec![key0, key1, key2],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_breaker_threshold(1)
    .with_fail_over_on_tier_rejection(true);

    let resp = pool.complete(sample_request("m")).await.unwrap();
    assert_eq!(resp.content, "served-by-key2");

    let rem_key0 = pool.cooldown_remaining(0).expect("key0 must be in cooldown");
    let rem_key1 = pool.cooldown_remaining(1).expect("key1 must be in cooldown");
    assert!(
        rem_key0 >= Duration::from_secs(290),
        "hard [tier:402] cooldown should be >= 300s, got {rem_key0:?}"
    );
    assert!(
        rem_key1 <= Duration::from_secs(30),
        "normal transient 503 cooldown should remain <= 30s, got {rem_key1:?}"
    );

    // 2. With cooldown == Duration::ZERO, zero-cooldown tests remain fast (no cooldown set).
    let z0 = Arc::new(MockLlmProvider::new("z0"));
    let z1 = Arc::new(MockLlmProvider::new("z1"));
    z0.push_error(CoreError::Model("[tier:401] bad key".to_owned()));
    z1.push_text("served-by-z1");
    let zero_pool = FailoverProviderPool::from_providers(
        "zero-cooldown",
        vec![z0, z1],
        FailoverConfig {
            cooldown: Duration::ZERO,
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap()
    .with_breaker_threshold(1)
    .with_fail_over_on_tier_rejection(true);
    let z_resp = zero_pool.complete(sample_request("m")).await.unwrap();
    assert_eq!(z_resp.content, "served-by-z1");
    assert!(!zero_pool.is_in_cooldown(0));
}
