use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{CoreError, LlmProvider, LlmStreamChunk};
use qioqio_llm::{
    EndpointOverride, FailoverConfig, FailoverProviderPool, GenaiLlmProvider,
    GenaiProviderConfig, MockLlmProvider,
};

use crate::helpers::{base_request, build_http_json_response, spawn_raw_http_server};

#[tokio::test]
async fn genai_stream_direct_errors_on_http_503_429_timeout_and_premature_eof() {
    let http_503 = build_http_json_response(
        "503 Service Unavailable",
        r#"{"error":{"message":"overloaded","code":503}}"#,
    );
    let http_429 = build_http_json_response(
        "429 Too Many Requests",
        r#"{"error":{"message":"rate limit","code":429}}"#,
    );
    let premature_sse = concat!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n"
    )
    .as_bytes()
    .to_vec();

    let (base_url, server) =
        spawn_raw_http_server(vec![http_503, http_429, premature_sse], 1).await;

    let provider = GenaiLlmProvider::new(
        GenaiProviderConfig::new("openai-err").with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_api_key("test-key")
                .with_adapter_kind("openai"),
        ),
    )
    .unwrap();

    // 1. HTTP 503 surfaces directly from stream() (before returning Ok(rx)).
    let err_503 = provider.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        matches!(&err_503, CoreError::Model(m) if m.contains("[transient:503]")),
        "expected [transient:503], got {err_503:?}"
    );

    // 2. HTTP 429 surfaces directly from stream().
    let err_429 = provider.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(
        matches!(&err_429, CoreError::Model(m) if m.contains("[transient:429]")),
        "expected [transient:429], got {err_429:?}"
    );

    // 3. Premature SSE EOF (HTTP 200 OK without [DONE]) emits [transient:network] on rx.
    let mut eof_rx = provider.stream(base_request("gpt-4o")).await.unwrap();
    let first = eof_rx.recv().await.unwrap().unwrap();
    assert_eq!(first, LlmStreamChunk::TextDelta("hi".to_owned()));
    let second = eof_rx.recv().await.unwrap().unwrap_err();
    assert!(
        matches!(&second, CoreError::Model(m) if m.contains("[transient:network]")),
        "expected [transient:network], got {second:?}"
    );

    // 4. Stalled HTTP handshake times out directly in stream().
    let mut timeout_req = base_request("gpt-4o");
    timeout_req.timeout_ms = Some(100);
    let err_timeout = provider.stream(timeout_req).await.unwrap_err();
    assert!(
        matches!(&err_timeout, CoreError::Model(m) if m.contains("[transient:timeout]")),
        "expected [transient:timeout], got {err_timeout:?}"
    );

    server.await.unwrap();
}

#[tokio::test]
async fn failover_pool_stream_fails_over_on_genai_http_503_429_timeout_and_peek_error() {
    let http_503 = build_http_json_response(
        "503 Service Unavailable",
        r#"{"error":{"message":"overloaded","code":503}}"#,
    );
    let http_429 = build_http_json_response(
        "429 Too Many Requests",
        r#"{"error":{"message":"rate limit","code":429}}"#,
    );
    let http_400 = build_http_json_response(
        "400 Bad Request",
        r#"{"error":{"message":"bad_request","code":400}}"#,
    );

    let (base_url, server) =
        spawn_raw_http_server(vec![http_503, http_429, http_400], 1).await;

    let primary_genai = Arc::new(
        GenaiLlmProvider::new(
            GenaiProviderConfig::new("primary-genai").with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_api_key("test-key")
                    .with_adapter_kind("openai"),
            ),
        )
        .unwrap(),
    );

    // 1. HTTP 503 on GenaiLlmProvider fails over to MockLlmProvider and marks cooldown.
    let backup1 = Arc::new(MockLlmProvider::new("backup-1"));
    backup1.push_text("backup after 503");
    let pool1 = FailoverProviderPool::from_providers(
        "pool-503",
        vec![primary_genai.clone(), backup1.clone()],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();
    let mut s1 = pool1.stream(base_request("gpt-4o")).await.unwrap();
    assert!(pool1.is_in_cooldown(0));
    assert!(!pool1.is_in_cooldown(1));
    assert_eq!(
        s1.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after 503".to_owned())
    );

    // 2. HTTP 429 on GenaiLlmProvider fails over to MockLlmProvider.
    let backup2 = Arc::new(MockLlmProvider::new("backup-2"));
    backup2.push_text("backup after 429");
    let pool2 = FailoverProviderPool::from_providers(
        "pool-429",
        vec![primary_genai.clone(), backup2.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut s2 = pool2.stream(base_request("gpt-4o")).await.unwrap();
    assert!(pool2.is_in_cooldown(0));
    assert_eq!(
        s2.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after 429".to_owned())
    );

    // 3. Permanent HTTP 400 on GenaiLlmProvider does NOT fail over and does NOT enter cooldown.
    let backup3 = Arc::new(MockLlmProvider::new("backup-3"));
    backup3.push_text("should not run");
    let pool3 = FailoverProviderPool::from_providers(
        "pool-400",
        vec![primary_genai.clone(), backup3.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    let err_400 = pool3.stream(base_request("gpt-4o")).await.unwrap_err();
    assert!(matches!(err_400, CoreError::Model(m) if m.contains("[permanent:400]")));
    assert!(!pool3.is_in_cooldown(0));
    assert_eq!(backup3.request_count(), 0);

    // 4. Stalled handshake timeout on GenaiLlmProvider fails over to MockLlmProvider.
    let backup4 = Arc::new(MockLlmProvider::new("backup-4"));
    backup4.push_text("backup after timeout");
    let pool4 = FailoverProviderPool::from_providers(
        "pool-timeout",
        vec![primary_genai, backup4],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut req_to = base_request("gpt-4o");
    req_to.timeout_ms = Some(100);
    let mut s4 = pool4.stream(req_to).await.unwrap();
    assert!(pool4.is_in_cooldown(0));
    assert_eq!(
        s4.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after timeout".to_owned())
    );

    // 5. Channel-level immediate transient error (peeked via rx.recv()) fails over cleanly,
    //    and empty stream (None) is handled gracefully.
    let mock_primary = Arc::new(MockLlmProvider::new("mock-primary"));
    mock_primary.push_stream_chunks(vec![Err(CoreError::Model(
        "[transient:503] delayed channel error".to_owned(),
    ))]);
    mock_primary.push_stream_chunks(vec![]);
    let mock_backup = Arc::new(MockLlmProvider::new("mock-backup"));
    mock_backup.push_text("backup after channel peek");

    let pool_peek = FailoverProviderPool::from_providers(
        "pool-peek",
        vec![mock_primary.clone(), mock_backup],
        FailoverConfig {
            cooldown: Duration::from_secs(30),
            fail_over_on_all_model_errors: false,
        },
    )
    .unwrap();
    let mut s5 = pool_peek.stream(base_request("m")).await.unwrap();
    assert!(pool_peek.is_in_cooldown(0));
    assert_eq!(
        s5.recv().await.unwrap().unwrap(),
        LlmStreamChunk::TextDelta("backup after channel peek".to_owned())
    );

    let pool_empty = FailoverProviderPool::from_providers(
        "pool-empty",
        vec![mock_primary],
        FailoverConfig::default(),
    )
    .unwrap();
    let mut empty_stream = pool_empty.stream(base_request("m")).await.unwrap();
    assert!(empty_stream.recv().await.is_none());

    server.await.unwrap();
}
