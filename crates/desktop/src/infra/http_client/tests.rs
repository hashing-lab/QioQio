use super::*;

#[test]
fn loopback_url_detection_handles_v4_localhost_v6_and_remote() {
    assert!(is_loopback_http_url("http://127.0.0.1:18082/api/providers"));
    assert!(is_loopback_http_url("http://localhost:11434/v1"));
    assert!(is_loopback_http_url("http://[::1]:8000/v1"));
    assert!(!is_loopback_http_url("https://open.bigmodel.cn/api/coding/paas/v4"));
    assert!(!is_loopback_http_url("https://api.anthropic.com"));
}

#[test]
fn ping_request_spec_builds_correct_urls_and_headers_for_all_protocols() {
    let glm = build_ping_request_spec(
        "https://open.bigmodel.cn/api/coding/paas/v4",
        "openai-compat",
        Some("sk-glm-secret"),
        "glm-4.7",
    );
    assert_eq!(
        glm.url,
        "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"
    );
    assert!(glm.headers.contains(&(
        "authorization".to_owned(),
        "Bearer sk-glm-secret".to_owned()
    )));
    assert_eq!(glm.body["model"], "glm-4.7");

    let ant = build_ping_request_spec(
        "https://api.anthropic.com",
        "anthropic",
        Some("sk-ant-secret"),
        "claude-haiku-4-5",
    );
    assert_eq!(ant.url, "https://api.anthropic.com/v1/messages");
    assert!(ant.headers.contains(&(
        "x-api-key".to_owned(),
        "sk-ant-secret".to_owned()
    )));

    let gem = build_ping_request_spec(
        "https://generativelanguage.googleapis.com",
        "gemini",
        Some("AIza-secret"),
        "gemini-2.5-flash",
    );
    assert_eq!(
        gem.url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
    );
    assert!(gem.headers.contains(&(
        "x-goog-api-key".to_owned(),
        "AIza-secret".to_owned()
    )));
}

#[test]
fn ping_response_parser_extracts_pong_usage_and_scrubs_secrets() {
    let ok_json = br#"{"model":"glm-4.7","choices":[{"message":{"content":"pong"}}],"usage":{"prompt_tokens":14,"completion_tokens":2}}"#;
    let res = parse_ping_response(
        "openai-compat",
        "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
        "glm-4.7",
        200,
        245,
        ok_json,
        Some("sk-super-secret"),
    );
    assert!(res.ok);
    assert_eq!(res.latency_ms, 245);
    assert_eq!(res.reply_preview.as_deref(), Some("pong"));
    assert_eq!(res.input_tokens, Some(14));
    assert_eq!(res.output_tokens, Some(2));
    let zh = res.format_feedback(crate::i18n::Locale::ZhCn).unwrap();
    assert!(zh.contains("245 ms") && zh.contains("pong") && zh.contains("14→2"));

    let err_json = br#"{"error":{"message":"invalid key sk-super-secret"}}"#;
    let err_res = parse_ping_response(
        "openai-compat",
        "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
        "glm-4.7",
        401,
        88,
        err_json,
        Some("sk-super-secret"),
    );
    assert!(!err_res.ok);
    let err_msg = err_res.error.as_deref().unwrap_or("");
    assert!(!err_msg.contains("sk-super-secret"));
    assert!(err_msg.contains("[REDACTED]"));
}

#[tokio::test]
async fn mock_http_modes_and_trace_recording() {
    let client = AgentHttpClient::new(10);

    let ok = client.probe_health().await.expect("online ok");
    assert!(ok.ok);
    assert_eq!(ok.status, 200);

    client.set_mode(MockHttpMode::RateLimited429);
    let limited = client.probe_health().await.expect("429 response");
    assert!(!limited.ok);
    assert_eq!(limited.status, 429);

    client.set_mode(MockHttpMode::Offline);
    assert!(client.probe_health().await.is_err());

    let traces = client.recent_traces();
    assert_eq!(traces.len(), 3);
    assert_eq!(traces[0].status, 0);
    assert_eq!(traces[1].status, 429);
    assert_eq!(traces[2].status, 200);
}
