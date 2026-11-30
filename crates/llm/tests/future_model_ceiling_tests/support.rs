//! Loopback HTTP fixtures for `future_model_ceiling_tests.rs`.
//!
//! Every test drives the real `genai` adapter stack against a scripted server on
//! `127.0.0.1`, so the payload assertions are about what actually goes on the wire. The
//! learned cache always lives in a `tempfile` directory: nothing here can reach the real
//! home directory.

use std::path::Path;
use std::sync::{Arc, Mutex};

use qioqio_core::{ChatMessage, LlmRequest};
use qioqio_llm::{
    DEFAULT_TTL, EndpointOverride, GenaiLlmProvider, GenaiProviderConfig, LEARNED_LIMITS_FILE,
    LearnedLimitCache, OutputCeiling, OutputCeilingPolicy,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One scripted HTTP answer, served in arrival order.
#[derive(Clone)]
pub(crate) struct Script {
    pub(crate) status: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) body: String,
}

/// A request the server received.
#[derive(Clone, Debug)]
pub(crate) struct Captured {
    pub(crate) path: String,
    pub(crate) body: Value,
}

fn openai_body(content: &str) -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "served-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150}
    })
}

fn json_script(status: &'static str, body: Value) -> Script {
    Script {
        status,
        content_type: "application/json",
        body: body.to_string(),
    }
}

pub(crate) fn ok_openai(content: &str) -> Script {
    json_script("200 OK", openai_body(content))
}

/// A well-formed response that ran out of output budget.
pub(crate) fn length_openai(content: &str) -> Script {
    let mut body = openai_body(content);
    body["choices"][0]["finish_reason"] = json!("length");
    json_script("200 OK", body)
}

/// A response whose single tool call has JSON arguments cut off by the output ceiling.
pub(crate) fn truncated_tool_call_openai() -> Script {
    json_script(
        "200 OK",
        json!({
            "id": "chatcmpl-cut",
            "object": "chat.completion",
            "model": "served-model",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_cut_1",
                        "type": "function",
                        "function": {
                            "name": "write",
                            "arguments": "{\"path\":\"big.txt\",\"content\":\"abc"
                        }
                    }]
                },
                "finish_reason": "length"
            }],
            "usage": {"prompt_tokens": 120, "completion_tokens": 32000, "total_tokens": 32120}
        }),
    )
}

pub(crate) fn openai_400(message: &str) -> Script {
    json_script(
        "400 Bad Request",
        json!({"error": {"message": message, "type": "invalid_request_error", "code": 400}}),
    )
}

pub(crate) fn ok_anthropic(content: &str) -> Script {
    json_script(
        "200 OK",
        json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "served-model",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": content}],
            "usage": {"input_tokens": 100, "output_tokens": 12}
        }),
    )
}

pub(crate) fn anthropic_400(message: &str) -> Script {
    json_script(
        "400 Bad Request",
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}}),
    )
}

/// A server-sent-event answer carrying `text` and a final `stop`.
pub(crate) fn sse_openai(text: &str) -> Script {
    let frames = [
        json!({"id": "chatcmpl-s", "model": "served-model", "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]}),
        json!({"id": "chatcmpl-s", "model": "served-model", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15}}),
    ];
    Script {
        status: "200 OK",
        content_type: "text/event-stream",
        body: format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            frames[0], frames[1]
        ),
    }
}

/// Serves each script to one connection, in order, and records what came in. Once the
/// scripts are used up the listener is gone, so an unexpected extra request fails loudly.
pub(crate) async fn spawn_server(scripts: Vec<Script>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        for script in scripts {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_request(&mut socket).await;
            sink.lock().expect("captured mutex").push(request);
            let response = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                script.status,
                script.content_type,
                script.body.len(),
                script.body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    Server {
        base_url: format!("http://{addr}/v1/"),
        host: addr.to_string(),
        captured,
        handle,
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Captured {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut chunk).await.expect("read");
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let path = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_owned();
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = socket.read(&mut chunk).await.expect("read body");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = &buf[header_end..buf.len().min(header_end + content_len)];
    Captured {
        path,
        body: serde_json::from_slice(body).expect("request body is json"),
    }
}

pub(crate) struct Server {
    pub(crate) base_url: String,
    /// `host:port`, usable as a `trusted_omittable_hosts` entry.
    pub(crate) host: String,
    captured: Arc<Mutex<Vec<Captured>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Server {
    /// Waits until every scripted connection has been served, then returns what arrived.
    pub(crate) async fn requests(self) -> Vec<Captured> {
        self.handle.await.expect("server task");
        Arc::try_unwrap(self.captured)
            .expect("single owner")
            .into_inner()
            .expect("captured mutex")
    }
}

/// The output caps of all captured requests.
pub(crate) fn caps_of(requests: &[Captured]) -> Vec<Option<i64>> {
    requests.iter().map(max_tokens_of).collect()
}

/// The output cap a request carried, whatever the protocol calls the field.
pub(crate) fn max_tokens_of(request: &Captured) -> Option<i64> {
    ["max_tokens", "max_completion_tokens", "max_output_tokens"]
        .iter()
        .find_map(|key| request.body.get(key).and_then(Value::as_i64))
}

/// A policy that only pins the cache location, so every test persists into its own tempdir.
pub(crate) fn policy(cache_dir: &Path) -> OutputCeilingPolicy {
    OutputCeilingPolicy {
        cache_dir: Some(cache_dir.to_path_buf()),
        ..OutputCeilingPolicy::default()
    }
}

/// A provider bound to `ceiling` through a loopback `base_url`.
pub(crate) fn provider_with(base_url: &str, adapter_kind: &str, ceiling: OutputCeiling) -> GenaiLlmProvider {
    GenaiLlmProvider::new(
        GenaiProviderConfig::new("ceiling-test")
            .with_endpoint(
                EndpointOverride::new()
                    .with_base_url(base_url)
                    .with_api_key("test-key")
                    .with_adapter_kind(adapter_kind),
            )
            .with_output_ceiling(ceiling),
    )
    .expect("provider")
}

/// A provider whose learned cache is a private, file-backed table in `cache_dir`.
pub(crate) fn provider(
    base_url: &str,
    adapter_kind: &str,
    policy: OutputCeilingPolicy,
    cache_dir: &Path,
) -> GenaiLlmProvider {
    let ceiling = OutputCeiling::isolated(policy, LearnedLimitCache::open(cache_dir, DEFAULT_TTL));
    provider_with(base_url, adapter_kind, ceiling)
}

/// Parsed `learned_model_limits.json` of `cache_dir`.
pub(crate) fn learned_file(cache_dir: &Path) -> Value {
    let raw = std::fs::read_to_string(cache_dir.join(LEARNED_LIMITS_FILE))
        .expect("learned_model_limits.json exists");
    serde_json::from_str(&raw).expect("valid json")
}

/// The single record of a one-entry cache file.
pub(crate) fn only_entry(cache_dir: &Path) -> (String, Value) {
    let mut entries: Vec<(String, Value)> = learned_file(cache_dir)["entries"]
        .as_object()
        .expect("entries object")
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(entries.len(), 1, "exactly one learned record");
    entries.pop().expect("one entry")
}

/// A minimal request: empty system prefix, one user message, no cap of its own.
pub(crate) fn request(model: &str, content: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: String::new(),
        messages: vec![ChatMessage::user(content.to_owned())],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: Some(20_000),
    }
}
