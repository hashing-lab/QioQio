//! Offline mock HTTP tests for DeepSeek conversational web tools (`deepseek_web_search` &
//! `deepseek_read_url` across Anthropic Messages, OpenAI Responses, and Chat Completions)
//! and BigModel / GLM `web_search` (across Chat Completions and OpenAI Responses).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use qioqio_core::{AgentId, SessionId, Tool, ToolContext};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{
    BigModelSearchProvider, BigModelWebProtocol, DeepSeekFetchProvider, DeepSeekSearchProvider,
    DeepSeekWebProtocol, SearchProvider, SearchQuery, WebResearchRuntimeConfig,
    derive_bigmodel_endpoint, derive_deepseek_endpoint, ordered_api_providers_for_runtime,
    resolve_bigmodel_protocol_candidates, resolve_deepseek_protocol_candidates,
};
use crate::web::{WebEgressPolicy, WebSearchTool, WebToolsConfig};

struct MockReq {
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

struct MockResp {
    status: &'static str,
    body: Value,
}

impl MockResp {
    fn ok(body: Value) -> Self {
        Self {
            status: "200 OK",
            body,
        }
    }

    fn err(status: &'static str, body: Value) -> Self {
        Self { status, body }
    }
}

async fn spawn_mock_server<F>(handler: F) -> (SocketAddr, tokio::task::JoinHandle<()>)
where
    F: Fn(MockReq) -> MockResp + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&buf[..pos]);
                        for line in head.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let Some(end) = header_end else {
                    return;
                };
                let head_str = String::from_utf8_lossy(&buf[..end - 4]);
                let mut lines = head_str.lines();
                let req_line = lines.next().unwrap_or_default();
                let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut headers = BTreeMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let body = String::from_utf8_lossy(&buf[end..]).to_string();
                let resp = h(MockReq {
                    path,
                    headers,
                    body,
                });
                let payload = serde_json::to_vec(&resp.body).unwrap();
                let raw = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status,
                    payload.len()
                );
                let _ = stream.write_all(raw.as_bytes()).await;
                let _ = stream.write_all(&payload).await;
            });
        }
    });
    (addr, handle)
}

#[test]
fn deepseek_and_bigmodel_endpoint_derivation_and_protocol_resolution() {
    // DeepSeek endpoints preserve hosts, ports, and proxy path prefixes.
    assert_eq!(
        derive_deepseek_endpoint("https://api.deepseek.com", DeepSeekWebProtocol::Anthropic, false),
        "https://api.deepseek.com/anthropic/v1/messages"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "https://api.deepseek.com/v1",
            DeepSeekWebProtocol::Anthropic,
            false
        ),
        "https://api.deepseek.com/anthropic/v1/messages"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "http://api.deepseek.com.tsecbench.gw/anthropic",
            DeepSeekWebProtocol::Anthropic,
            true
        ),
        "http://api.deepseek.com.tsecbench.gw/anthropic/v1/messages"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "https://gw.local/proxy/deepseek/v1",
            DeepSeekWebProtocol::Anthropic,
            false
        ),
        "https://gw.local/proxy/deepseek/anthropic/v1/messages"
    );
    assert_eq!(
        derive_deepseek_endpoint("https://api.deepseek.com/v1", DeepSeekWebProtocol::Responses, false),
        "https://api.deepseek.com/responses"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "https://api.deepseek.com/v1",
            DeepSeekWebProtocol::ChatCompletions,
            false
        ),
        "https://api.deepseek.com/v1/chat/completions"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "https://api.deepseek.com/anthropic",
            DeepSeekWebProtocol::ChatCompletions,
            false
        ),
        "https://api.deepseek.com/chat/completions"
    );
    assert_eq!(
        derive_deepseek_endpoint(
            "https://api.deepseek.com",
            DeepSeekWebProtocol::LegacyTools,
            true
        ),
        "https://api.deepseek.com/v1/tools/fetch"
    );

    // DeepSeek Auto protocol resolution: unconstrained prefers Anthropic, hint honors user protocol.
    assert_eq!(
        resolve_deepseek_protocol_candidates(
            DeepSeekWebProtocol::Auto,
            "https://api.deepseek.com",
            None
        )[0],
        DeepSeekWebProtocol::Anthropic
    );
    assert_eq!(
        resolve_deepseek_protocol_candidates(
            DeepSeekWebProtocol::Auto,
            "http://api.deepseek.com.tsecbench.gw/v1",
            Some(DeepSeekWebProtocol::ChatCompletions)
        )[0],
        DeepSeekWebProtocol::ChatCompletions
    );
    assert_eq!(
        resolve_deepseek_protocol_candidates(
            DeepSeekWebProtocol::Auto,
            "https://api.deepseek.com/responses",
            None
        )[0],
        DeepSeekWebProtocol::Responses
    );

    // BigModel maps Anthropic gateway URLs cleanly to sibling Chat Completions / Responses.
    assert_eq!(
        derive_bigmodel_endpoint(
            "http://open.bigmodel.cn.tsecbench.gw/api/anthropic",
            BigModelWebProtocol::ChatCompletions
        ),
        "http://open.bigmodel.cn.tsecbench.gw/api/paas/v4/chat/completions"
    );
    assert_eq!(
        derive_bigmodel_endpoint(
            "https://open.bigmodel.cn/api/coding/paas/v4",
            BigModelWebProtocol::ChatCompletions
        ),
        "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"
    );
    assert_eq!(
        derive_bigmodel_endpoint(
            "http://open.bigmodel.cn.tsecbench.gw/api/anthropic",
            BigModelWebProtocol::Responses
        ),
        "http://open.bigmodel.cn.tsecbench.gw/api/v1/responses"
    );
    assert_eq!(
        resolve_bigmodel_protocol_candidates(
            BigModelWebProtocol::Auto,
            "https://open.bigmodel.cn/api/anthropic"
        ),
        vec![
            BigModelWebProtocol::ChatCompletions,
            BigModelWebProtocol::Responses
        ]
    );
    assert_eq!(
        resolve_bigmodel_protocol_candidates(
            BigModelWebProtocol::Auto,
            "https://open.bigmodel.cn/api/v1/responses"
        ),
        vec![
            BigModelWebProtocol::Responses,
            BigModelWebProtocol::ChatCompletions
        ]
    );
}

#[test]
fn runtime_inherits_active_llm_credentials_without_cross_provider_leak() {
    // 1. Active DeepSeek gateway (OpenAI protocol) inherits URL, QIOQIO_LLM_KEYS pool, and
    //    protocol hint, while pinning web-tool model to `deepseek-flash` even if main model is
    //    `deepseek-reasoner`.
    let mut ds_env = BTreeMap::new();
    ds_env.insert(
        "QIOQIO_LLM_URL".to_owned(),
        "http://api.deepseek.com.tsecbench.gw/v1".to_owned(),
    );
    ds_env.insert("QIOQIO_LLM_KEYS".to_owned(), "sk-ds-1,sk-ds-2".to_owned());
    ds_env.insert("QIOQIO_LLM_MODEL".to_owned(), "deepseek-reasoner".to_owned());
    ds_env.insert("QIOQIO_LLM_PROTOCOL".to_owned(), "openai".to_owned());

    let rt_ds = WebResearchRuntimeConfig::resolve_with_env_fn(
        &ds_env,
        None,
        Duration::from_secs(15),
        None,
        |_| None,
    );
    assert_eq!(rt_ds.deepseek_api_key.as_deref(), Some("sk-ds-1"));
    assert_eq!(
        rt_ds.deepseek_base_url,
        "http://api.deepseek.com.tsecbench.gw/v1"
    );
    assert_eq!(rt_ds.deepseek_model, "deepseek-flash");
    assert_eq!(
        rt_ds.deepseek_protocol_hint,
        Some(DeepSeekWebProtocol::ChatCompletions)
    );
    assert!(rt_ds.bigmodel_api_key.is_none());
    assert_eq!(rt_ds.active_llm_provider_hint.as_deref(), Some("deepseek"));

    // Explicit QIOQIO_SEARCH_DEEPSEEK_MODEL overrides the default deepseek-flash.
    ds_env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_MODEL".to_owned(),
        "deepseek-v4-pro".to_owned(),
    );
    let rt_ds_override = WebResearchRuntimeConfig::resolve_with_env_fn(
        &ds_env,
        None,
        Duration::from_secs(15),
        None,
        |_| None,
    );
    assert_eq!(rt_ds_override.deepseek_model, "deepseek-v4-pro");

    // 2. Active BigModel Anthropic gateway inherits into BigModel, never leaks into DeepSeek,
    //    and prioritizes BigModel ahead of DeepSeek in `auto` order.
    let mut bm_env = BTreeMap::new();
    bm_env.insert(
        "QIOQIO_LLM_URL".to_owned(),
        "http://open.bigmodel.cn.tsecbench.gw/api/anthropic".to_owned(),
    );
    bm_env.insert("QIOQIO_LLM_KEY".to_owned(), "sk-glm-gw".to_owned());
    bm_env.insert("QIOQIO_LLM_MODEL".to_owned(), "glm-5.3".to_owned());
    bm_env.insert("QIOQIO_LLM_PROTOCOL".to_owned(), "anthropic".to_owned());

    let rt_bm = WebResearchRuntimeConfig::resolve_with_env_fn(
        &bm_env,
        None,
        Duration::from_secs(15),
        None,
        |_| None,
    );
    assert_eq!(rt_bm.bigmodel_api_key.as_deref(), Some("sk-glm-gw"));
    assert_eq!(
        rt_bm.bigmodel_base_url,
        "http://open.bigmodel.cn.tsecbench.gw/api/anthropic"
    );
    assert_eq!(rt_bm.bigmodel_model, "glm-5.3");
    assert!(rt_bm.deepseek_api_key.is_none());
    assert_eq!(rt_bm.active_llm_provider_hint.as_deref(), Some("bigmodel"));
    let providers = ordered_api_providers_for_runtime("auto", &rt_bm);
    assert_eq!(providers[0].id(), "bigmodel");
    assert_eq!(providers[1].id(), "deepseek");
}

#[tokio::test]
async fn deepseek_anthropic_messages_search_and_read_url_end_to_end() {
    let (addr, server) = spawn_mock_server(|req| {
        assert_eq!(req.path, "/anthropic/v1/messages");
        assert_eq!(
            req.headers.get("x-api-key").map(String::as_str),
            Some("sk-ds-anth")
        );
        assert_eq!(
            req.headers.get("anthropic-version").map(String::as_str),
            Some("2023-06-01")
        );
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["stream"], false);
        assert_eq!(body["thinking"]["type"], "disabled");
        let tool_type = body["tools"][0]["type"].as_str().unwrap();
        assert_eq!(body["tools"][0]["name"].as_str(), Some(tool_type));

        if tool_type == "deepseek_web_search" {
            return MockResp::ok(json!({
                "id": "msg_search_1",
                "type": "message",
                "role": "assistant",
                "content": [
                    {
                        "type": "server_tool_use",
                        "id": "srvtoolu_s_00",
                        "name": "deepseek_web_search",
                        "input": { "action": "search", "queries": ["rust 2024"] },
                        "kind": "search"
                    },
                    {
                        "type": "web_search_tool_result",
                        "tool_use_id": "srvtoolu_s_00",
                        "kind": "search",
                        "content": [
                            {
                                "type": "web_search_result",
                                "title": "Rust 2024 Edition Guide",
                                "url": "https://doc.rust-lang.org/edition-guide/rust-2024/",
                                "snippet": "Overview of Rust 2024 language and cargo changes.",
                                "page_age": "2026-02-20T00:00:00+00:00",
                                "site_name": "Rust Docs"
                            }
                        ]
                    },
                    {
                        "type": "text",
                        "text": "Rust 2024 stabilized async closures and gen reservation.",
                        "citations": [
                            {
                                "type": "web_search_result_location",
                                "url": "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0.html",
                                "title": "Announcing Rust 1.85.0 and Rust 2024",
                                "cited_text": "Rust 2024 stabilized async closures."
                            }
                        ]
                    }
                ]
            }));
        }

        if tool_type == "deepseek_read_url" {
            let prompt = body["messages"][0]["content"].as_str().unwrap();
            assert!(prompt.contains("http://127.0.0.1:"));
            return MockResp::ok(json!({
                "id": "msg_fetch_1",
                "type": "message",
                "role": "assistant",
                "content": [
                    {
                        "type": "server_tool_use",
                        "id": "srvtoolu_rl_00",
                        "name": "deepseek_read_url",
                        "input": { "action": "read_link", "url": "http://127.0.0.1/doc" },
                        "kind": "read_link"
                    },
                    {
                        "type": "web_fetch_tool_result",
                        "tool_use_id": "srvtoolu_rl_00",
                        "kind": "read_link",
                        "content": {
                            "type": "web_fetch_result",
                            "url": "http://127.0.0.1/doc",
                            "content": {
                                "type": "document",
                                "source": { "type": "text", "media_type": "text/plain", "data": "" },
                                "title": "DeepSeek Read URL Guide"
                            },
                            "published_at": "2026-03-01"
                        },
                        "signature": "opaque-sig"
                    },
                    {
                        "type": "text",
                        "text": "# DeepSeek Read URL Guide\n\nExtracted verbatim technical details."
                    }
                ]
            }));
        }

        MockResp::err("400 Bad Request", json!({"error": "unexpected tool"}))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        deepseek_api_key: Some("sk-ds-anth".to_owned()),
        deepseek_base_url: format!("http://{addr}"),
        deepseek_protocol: DeepSeekWebProtocol::Auto,
        ..WebResearchRuntimeConfig::default()
    };

    let search_out = DeepSeekSearchProvider
        .search(
            &SearchQuery {
                query: "rust 2024 edition".to_owned(),
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("anthropic deepseek_web_search ok");
    assert_eq!(search_out.provider, "deepseek");
    assert_eq!(search_out.hits.len(), 2);
    assert_eq!(search_out.hits[0].title, "Rust 2024 Edition Guide");
    assert_eq!(
        search_out.hits[0].published_at.as_deref(),
        Some("2026-02-20T00:00:00+00:00")
    );
    assert_eq!(
        search_out.hits[1].url,
        "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0.html"
    );

    let test_policy = WebEgressPolicy::GuardedPublic {
        blocked_domains: Vec::new(),
        allow_loopback_hosts: vec!["127.0.0.1".to_owned()],
    };
    let fetch_out = DeepSeekFetchProvider::fetch(&format!("http://{addr}/doc"), &test_policy, &rt)
        .await
        .expect("anthropic deepseek_read_url ok");
    assert_eq!(fetch_out.title, "DeepSeek Read URL Guide");
    assert!(fetch_out.content.contains("Extracted verbatim technical details."));

    server.abort();
}

#[tokio::test]
async fn deepseek_read_url_rejects_unexecuted_or_failed_fetch_without_hallucination() {
    let (addr, server) = spawn_mock_server(|req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        if prompt.contains("/blocked") {
            return MockResp::ok(json!({
                "id": "msg_err",
                "type": "message",
                "content": [
                    {
                        "type": "web_fetch_tool_result",
                        "tool_use_id": "srvtoolu_rl_1",
                        "kind": "read_link",
                        "content": {
                            "type": "web_fetch_tool_result_error",
                            "error_code": "url_not_accessible"
                        }
                    },
                    { "type": "text", "text": "Sorry I cannot access that page." }
                ]
            }));
        }
        // Hallucinated text with zero web_fetch_tool_result block
        MockResp::ok(json!({
            "id": "msg_no_tool",
            "type": "message",
            "content": [
                { "type": "text", "text": "Guessed contents without reading the URL." }
            ]
        }))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        deepseek_api_key: Some("sk-ds".to_owned()),
        deepseek_base_url: format!("http://{addr}/anthropic"),
        ..WebResearchRuntimeConfig::default()
    };
    let policy = WebEgressPolicy::GuardedPublic {
        blocked_domains: Vec::new(),
        allow_loopback_hosts: vec!["127.0.0.1".to_owned()],
    };

    let err1 = DeepSeekFetchProvider::fetch(&format!("http://{addr}/blocked"), &policy, &rt)
        .await
        .expect_err("failed read_link must error");
    assert!(err1.contains("url_not_accessible"), "{err1}");

    let err2 = DeepSeekFetchProvider::fetch(&format!("http://{addr}/unexecuted"), &policy, &rt)
        .await
        .expect_err("unexecuted read_link must error");
    assert!(err2.contains("did not execute read_link"), "{err2}");

    server.abort();
}

#[tokio::test]
async fn deepseek_auto_falls_back_from_404_anthropic_to_chat_completions_and_responses() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let (addr, server) = spawn_mock_server(move |req| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        if req.path == "/anthropic/v1/messages" {
            return MockResp::err("404 Not Found", json!({"error": "route not exposed"}));
        }
        if req.path == "/chat/completions" {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer sk-ds-fb")
            );
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let tool = body["tools"][0]["type"].as_str().unwrap();
            if tool == "deepseek_web_search" {
                return MockResp::ok(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "Found advisory.",
                            "server_tool_calls": [{
                                "index": 0,
                                "calls": [{
                                    "index": 0,
                                    "id": "srvtoolu_s_1",
                                    "type": "deepseek_web_search",
                                    "kind": "search",
                                    "status": "completed",
                                    "sources": [{
                                        "type": "url",
                                        "url": "https://nvd.nist.gov/vuln/detail/CVE-2026-0001",
                                        "title": "CVE-2026-0001 Advisory",
                                        "snippet": "Remote code execution details.",
                                        "published_at": "2026-01-10T00:00:00Z"
                                    }]
                                }]
                            }]
                        }
                    }]
                }));
            }
            // Force Chat Completions 404 on read_url to verify Responses fallback too!
            return MockResp::err("404 Not Found", json!({"error": "use responses"}));
        }
        if req.path == "/responses" {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(body["tools"][0]["type"], "deepseek_read_url");
            return MockResp::ok(json!({
                "id": "resp_1",
                "status": "completed",
                "output": [
                    {
                        "type": "web_search_call",
                        "id": "srvtoolu_rl_1",
                        "status": "completed",
                        "kind": "read_link",
                        "action": { "type": "open_page", "url": "http://127.0.0.1/resp-doc" },
                        "page": { "url": "http://127.0.0.1/resp-doc", "title": "Responses Page" }
                    },
                    {
                        "type": "message",
                        "content": [{
                            "type": "output_text",
                            "text": "# Responses Page\n\nContent read via Responses API."
                        }]
                    }
                ]
            }));
        }
        MockResp::err("404 Not Found", json!({"error": "unknown"}))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        deepseek_api_key: Some("sk-ds-fb".to_owned()),
        deepseek_base_url: format!("http://{addr}"),
        deepseek_protocol: DeepSeekWebProtocol::Auto,
        ..WebResearchRuntimeConfig::default()
    };

    let out = DeepSeekSearchProvider
        .search(
            &SearchQuery {
                query: "CVE-2026-0001".to_owned(),
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("auto fallback to chat completions ok");
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].title, "CVE-2026-0001 Advisory");

    let policy = WebEgressPolicy::GuardedPublic {
        blocked_domains: Vec::new(),
        allow_loopback_hosts: vec!["127.0.0.1".to_owned()],
    };
    let fetched = DeepSeekFetchProvider::fetch(&format!("http://{addr}/resp-doc"), &policy, &rt)
        .await
        .expect("auto fallback to responses ok");
    assert_eq!(fetched.title, "Responses Page");
    assert!(fetched.content.contains("Content read via Responses API."));
    assert_eq!(calls.load(Ordering::SeqCst), 5); // 2 for search + 3 for fetch

    server.abort();
}

#[tokio::test]
async fn bigmodel_chat_completions_and_responses_fallback_end_to_end() {
    let (addr, server) = spawn_mock_server(|req| {
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-glm-test")
        );
        let body: Value = serde_json::from_str(&req.body).unwrap();
        if req.path == "/api/paas/v4/chat/completions" {
            assert_eq!(body["model"], "glm-5.3");
            let ws = &body["tools"][0]["web_search"];
            assert_eq!(body["tools"][0]["type"], "web_search");
            assert_eq!(ws["enable"], true);
            assert_eq!(ws["search_engine"], "search_pro");
            assert_eq!(ws["search_result"], true);
            assert_eq!(ws["require_search"], true);
            assert_eq!(ws["search_domain_filter"], "docs.rs");
            assert_eq!(ws["search_recency_filter"], "oneWeek");

            if ws["search_query"]
                .as_str()
                .unwrap_or("")
                .contains("trigger-responses")
            {
                return MockResp::err("404 Not Found", json!({"error": "use responses"}));
            }

            return MockResp::ok(json!({
                "id": "chatcmpl_glm_1",
                "choices": [{
                    "index": 0,
                    "finish_reason": "stop",
                    "message": {
                        "role": "assistant",
                        "content": "Summary from GLM web_search."
                    }
                }],
                "web_search": [
                    {
                        "title": "Tokio Docs",
                        "link": "https://docs.rs/tokio/latest/tokio/",
                        "content": "An event-driven, non-blocking I/O platform for Rust.",
                        "media": "docs.rs",
                        "publish_date": "2026-04-01",
                        "refer": "ref_1"
                    }
                ]
            }));
        }
        if req.path == "/api/v1/responses" {
            assert_eq!(body["tools"][0]["type"], "web_search");
            return MockResp::ok(json!({
                "id": "resp_glm_1",
                "status": "completed",
                "output": [
                    {
                        "type": "web_search_call",
                        "id": "ws_1",
                        "status": "completed",
                        "action": { "type": "search", "queries": ["trigger-responses"] },
                        "result": [
                            {
                                "title": "GLM Responses Result",
                                "link": "https://docs.rs/reqwest/latest/reqwest/",
                                "content": "Ergonomic HTTP client for Rust.",
                                "publish_date": "2026-04-02"
                            }
                        ]
                    }
                ]
            }));
        }
        MockResp::err("404 Not Found", json!({"error": "not found"}))
    })
    .await;

    // Inherit from BigModel Anthropic URL — verifies zero conflict with main Anthropic protocol!
    let mut ctx_env = BTreeMap::new();
    ctx_env.insert(
        "QIOQIO_LLM_URL".to_owned(),
        format!("http://{addr}/api/anthropic"),
    );
    ctx_env.insert("QIOQIO_LLM_KEY".to_owned(), "sk-glm-test".to_owned());
    ctx_env.insert("QIOQIO_LLM_MODEL".to_owned(), "glm-5.3".to_owned());
    ctx_env.insert("QIOQIO_LLM_PROTOCOL".to_owned(), "anthropic".to_owned());

    let rt = WebResearchRuntimeConfig::resolve_with_env_fn(
        &ctx_env,
        None,
        Duration::from_secs(15),
        None,
        |_| None,
    );
    assert!(BigModelSearchProvider.is_configured(&rt));

    let out = BigModelSearchProvider
        .search(
            &SearchQuery {
                query: "tokio async runtime".to_owned(),
                max_results: 5,
                domains: vec!["docs.rs".to_owned()],
                recency_days: Some(7),
                need_content: true,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("bigmodel chat completions search ok");
    assert_eq!(out.provider, "bigmodel");
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].title, "Tokio Docs");
    assert_eq!(
        out.hits[0].url,
        "https://docs.rs/tokio/latest/tokio/"
    );
    assert!(out.hits[0].content.is_some());

    // Verify automatic fallback from Chat Completions 404 -> Responses API
    let out_resp = BigModelSearchProvider
        .search(
            &SearchQuery {
                query: "trigger-responses reqwest".to_owned(),
                max_results: 5,
                domains: vec!["docs.rs".to_owned()],
                recency_days: Some(7),
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("bigmodel responses fallback ok");
    assert_eq!(out_resp.hits.len(), 1);
    assert_eq!(out_resp.hits[0].title, "GLM Responses Result");

    // End-to-end WebSearchTool execution with BigModel auto-selected via QIOQIO_LLM_*
    let tmp = tempfile::tempdir().unwrap();
    let tool = WebSearchTool::new(WebToolsConfig {
        enable_browser_extension: false,
        ..WebToolsConfig::default()
    });
    let mut ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("test-agent"),
        tmp.path().to_path_buf(),
    );
    ctx.env = ctx_env;
    let tool_out = tool
        .execute(
            json!({
                "query": "tokio async runtime",
                "domains": ["docs.rs"],
                "recency_days": 7,
                "max_results": 3
            }),
            &ctx,
        )
        .await
        .expect("web_search tool ok");
    assert!(!tool_out.is_error, "{}", tool_out.content);
    assert_eq!(tool_out.metadata.get("provider"), Some(&json!("bigmodel")));
    assert!(tool_out.content.contains("Tokio Docs"));

    server.abort();
}

#[tokio::test]
async fn deepseek_read_url_skips_local_dns_and_search_handles_object_error_and_zero_hits() {
    let (addr, server) = spawn_mock_server(|req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let tool = body["tools"][0]["type"].as_str().unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        if tool == "deepseek_read_url" {
            assert!(prompt.contains("https://no-local-dns.example.invalid/advisory"));
            return MockResp::ok(json!({
                "id": "msg_nodns",
                "type": "message",
                "content": [
                    {
                        "type": "web_fetch_tool_result",
                        "tool_use_id": "srvtoolu_rl_nodns",
                        "kind": "read_link",
                        "content": {
                            "type": "web_fetch_result",
                            "url": "https://no-local-dns.example.invalid/advisory",
                            "content": {
                                "type": "document",
                                "source": { "type": "text", "media_type": "text/plain", "data": "" },
                                "title": "Server-Resolved Advisory"
                            }
                        }
                    },
                    { "type": "text", "text": "# Server-Resolved Advisory\n\nFetched cleanly by server." }
                ]
            }));
        }
        if prompt.contains("obj-error") {
            return MockResp::ok(json!({
                "id": "msg_obj_err",
                "type": "message",
                "content": [
                    {
                        "type": "web_search_tool_result",
                        "tool_use_id": "srvtoolu_s_err",
                        "content": {
                            "type": "web_search_tool_result_error",
                            "error_code": "unavailable"
                        }
                    }
                ]
            }));
        }
        MockResp::ok(json!({
            "id": "msg_empty",
            "type": "message",
            "content": [{ "type": "text", "text": "Answered from memory without searching." }]
        }))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        deepseek_api_key: Some("sk-ds".to_owned()),
        deepseek_base_url: format!("http://{addr}/anthropic"),
        ..WebResearchRuntimeConfig::default()
    };

    // Unresolvable host succeeds via server-side deepseek_read_url without local DNS lookup.
    let fetched = DeepSeekFetchProvider::fetch(
        "https://no-local-dns.example.invalid/advisory",
        &WebEgressPolicy::default(),
        &rt,
    )
    .await
    .expect("server-side read_url must not fail on container local DNS");
    assert_eq!(fetched.title, "Server-Resolved Advisory");
    assert!(fetched.content.contains("Fetched cleanly by server."));

    // Object-form web_search_tool_result_error surfaces as Err.
    let err_obj = DeepSeekSearchProvider
        .search(
            &SearchQuery {
                query: "obj-error test".to_owned(),
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect_err("object-form error must fail");
    assert!(err_obj.contains("unavailable"), "{err_obj}");

    // 0-hit unexecuted search surfaces as Err so search chain can fall back.
    let err_empty = DeepSeekSearchProvider
        .search(
            &SearchQuery {
                query: "zero-hit test".to_owned(),
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect_err("0-hit search must fail so fallback chain runs");
    assert!(err_empty.contains("0 structured results"), "{err_empty}");

    server.abort();
}

#[tokio::test]
async fn bigmodel_clamps_70_char_query_uses_string_search_intent_and_falls_back_to_coding_plan() {
    let (addr, server) = spawn_mock_server(|req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let ws = &body["tools"][0]["web_search"];
        assert_eq!(ws["search_intent"], json!("false"));
        let sq = ws["search_query"].as_str().unwrap();
        assert!(
            sq.chars().count() <= 70,
            "search_query exceeded 70 chars: {}",
            sq.chars().count()
        );
        if req.path == "/api/paas/v4/chat/completions" {
            return MockResp::err(
                "429 Too Many Requests",
                json!({"error": {"code": "1113", "message": "余额不足或无可用资源包"}}),
            );
        }
        if req.path == "/api/coding/paas/v4/chat/completions" {
            return MockResp::ok(json!({
                "choices": [{ "message": { "role": "assistant", "content": "ok" } }],
                "web_search": [{
                    "title": "Coding Plan Search Hit",
                    "link": "https://example.org/coding-plan",
                    "content": "Resolved via Coding Plan fallback."
                }]
            }));
        }
        MockResp::err("404 Not Found", json!({"error": "unexpected"}))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        bigmodel_api_key: Some("sk-coding-only".to_owned()),
        bigmodel_base_url: format!("http://{addr}/api/anthropic"),
        ..WebResearchRuntimeConfig::default()
    };

    let long_q = "CVE-2026-12345 enterprise middleware deserialization vulnerability root cause analysis and patch diff verification details".to_owned();
    let out = BigModelSearchProvider
        .search(
            &SearchQuery {
                query: long_q,
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("coding plan fallback ok");
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].title, "Coding Plan Search Hit");
    assert!(out.query_used.chars().count() <= 70);

    server.abort();
}

#[tokio::test]
async fn bigmodel_thinking_400_fallback_preserves_429_retry_error_for_coding_plan_failover() {
    let (addr, server) = spawn_mock_server(|req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        if req.path == "/api/paas/v4/chat/completions" {
            if body.get("thinking").is_some() {
                return MockResp::err(
                    "400 Bad Request",
                    json!({"error": {"code": "1210", "message": "API 调用参数有误: thinking not supported"}}),
                );
            }
            return MockResp::err(
                "429 Too Many Requests",
                json!({"error": {"code": "1113", "message": "余额不足或无可用资源包"}}),
            );
        }
        if req.path == "/api/coding/paas/v4/chat/completions" {
            if body.get("thinking").is_some() {
                return MockResp::err(
                    "400 Bad Request",
                    json!({"error": {"code": "1210", "message": "thinking not supported"}}),
                );
            }
            return MockResp::ok(json!({
                "choices": [{ "message": { "role": "assistant", "content": "ok" } }],
                "web_search": [{
                    "title": "Coding Plan After Thinking Fallback",
                    "link": "https://example.org/coding-plan-thinking-fallback",
                    "content": "Resolved cleanly after 400/1210 -> 429/1113 failover."
                }]
            }));
        }
        MockResp::err("404 Not Found", json!({"error": "unexpected"}))
    })
    .await;

    let rt = WebResearchRuntimeConfig {
        bigmodel_api_key: Some("sk-coding-thinking-fb".to_owned()),
        bigmodel_base_url: format!("http://{addr}/api/anthropic"),
        ..WebResearchRuntimeConfig::default()
    };

    let out = BigModelSearchProvider
        .search(
            &SearchQuery {
                query: "CVE-2026-99999".to_owned(),
                max_results: 5,
                ..SearchQuery::default()
            },
            &rt,
        )
        .await
        .expect("must preserve retry 429/1113 and fail over to coding plan");
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].title, "Coding Plan After Thinking Fallback");

    server.abort();
}

#[tokio::test]
async fn deepseek_web_search_preserves_full_untruncated_synthesis_and_hits() {
    let long_detail = "exact_handler_param=alpha_beta_gamma ".repeat(80);
    let part1 = format!("## Full Technical Findings\n\nPrimary section: {long_detail}");
    let part2 = "Continuation without broken newline: endpoint=/api/v2/upload key=payload_file.";
    let expected_full = format!("{part1}{part2}");

    let p1 = part1.clone();
    let p2 = part2.to_owned();
    let (addr, server) = spawn_mock_server(move |req| {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["max_tokens"], 8192);
        MockResp::ok(json!({
            "id": "msg_full_search",
            "type": "message",
            "role": "assistant",
            "content": [
                {
                    "type": "web_search_tool_result",
                    "tool_use_id": "srv_1",
                    "content": [
                        {
                            "type": "web_search_result",
                            "title": "Upstream Reference",
                            "url": "https://example.org/ref",
                            "snippet": "Short snippet from index."
                        }
                    ]
                },
                {
                    "type": "text",
                    "text": p1,
                    "citations": [
                        {
                            "type": "web_search_result_location",
                            "url": "https://example.org/ref",
                            "title": "Upstream Reference",
                            "cited_text": "Additional cited evidence from same URL."
                        }
                    ]
                },
                {
                    "type": "text",
                    "text": p2
                }
            ]
        }))
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ToolContext::new(
        SessionId::from_string("sess-full-search"),
        AgentId::from_string("a1"),
        tmp.path().to_path_buf(),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_API_KEY".to_owned(),
        "sk-full-search".to_owned(),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_BASE_URL".to_owned(),
        format!("http://{addr}"),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_PROTOCOL".to_owned(),
        "anthropic".to_owned(),
    );

    let tool = WebSearchTool::new(WebToolsConfig {
        enable_browser_extension: false,
        ..WebToolsConfig::default()
    });
    let out = tool
        .execute(json!({ "query": "example handler parameter" }), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("=== Full Search Findings ==="));
    assert!(
        out.content.contains(&expected_full),
        "full synthesis must be preserved without truncation or broken joins"
    );
    assert!(out.content.contains("Additional cited evidence from same URL."));

    server.abort();
}

#[tokio::test]
async fn web_fetch_extract_focus_passes_directive_and_isolates_snapshot_cache() {
    use crate::web::WebFetchTool;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let (addr, server) = spawn_mock_server(move |req| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap_or("");
        let extracted = if prompt.contains("Focus: extract handler_fn") {
            "# Focused Extract\n\nfn handler_fn() { let field = \"target_param\"; }\n".repeat(8)
        } else {
            "# Full Document\n\nOverview header content without deep function body.\n".repeat(8)
        };
        MockResp::ok(json!({
            "id": "msg_focus_fetch",
            "type": "message",
            "role": "assistant",
            "content": [
                {
                    "type": "web_fetch_tool_result",
                    "tool_use_id": "srv_rl",
                    "content": {
                        "type": "web_fetch_result",
                        "url": "https://example.org/large_file.rs",
                        "title": "large_file.rs"
                    }
                },
                { "type": "text", "text": extracted }
            ]
        }))
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = ToolContext::new(
        SessionId::from_string("sess-focus-cache"),
        AgentId::from_string("a1"),
        tmp.path().to_path_buf(),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_API_KEY".to_owned(),
        "sk-focus".to_owned(),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_BASE_URL".to_owned(),
        format!("http://{addr}"),
    );
    ctx.env.insert(
        "QIOQIO_SEARCH_DEEPSEEK_PROTOCOL".to_owned(),
        "anthropic".to_owned(),
    );

    let tool = WebFetchTool::new(WebToolsConfig {
        enable_browser_extension: false,
        ..WebToolsConfig::default()
    });

    // 1. Unfocused fetch populates full-page cache.
    let full = tool
        .execute(json!({ "url": "https://example.org/large_file.rs" }), &ctx)
        .await
        .unwrap();
    assert!(!full.is_error, "{}", full.content);
    assert!(full.content.contains("Overview header content"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. Focused fetch MUST NOT return the unfocused cache; it passes Focus to DeepSeek.
    let focused = tool
        .execute(
            json!({
                "url": "https://example.org/large_file.rs",
                "extract_focus": "extract handler_fn"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!focused.is_error, "{}", focused.content);
    assert!(focused.content.contains("target_param"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // 3. Repeat focused fetch hits the isolated focused cache without another upstream call.
    let focused_cached = tool
        .execute(
            json!({
                "url": "https://example.org/large_file.rs",
                "extract_focus": "extract handler_fn"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!focused_cached.is_error);
    assert!(focused_cached.content.contains("target_param"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // 4. Repeat unfocused fetch still hits the original full-page cache cleanly.
    let full_cached = tool
        .execute(json!({ "url": "https://example.org/large_file.rs" }), &ctx)
        .await
        .unwrap();
    assert!(!full_cached.is_error);
    assert!(full_cached.content.contains("Overview header content"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    server.abort();
}
