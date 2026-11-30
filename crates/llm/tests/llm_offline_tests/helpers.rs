use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmRequest, ToolSpec};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub(crate) fn base_request(model: &str) -> LlmRequest {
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

pub(crate) fn tool_with_unordered_schema(name: &str, reverse_keys: bool) -> ToolSpec {
    let mut inner = serde_json::Map::new();
    let mut props = serde_json::Map::new();
    if reverse_keys {
        inner.insert("z_flag".to_owned(), json!({"type": "boolean"}));
        inner.insert("a_path".to_owned(), json!({"type": "string"}));
        props.insert("nested".to_owned(), Value::Object(inner));
        props.insert("alpha".to_owned(), json!({"type": "integer"}));
    } else {
        inner.insert("a_path".to_owned(), json!({"type": "string"}));
        inner.insert("z_flag".to_owned(), json!({"type": "boolean"}));
        props.insert("alpha".to_owned(), json!({"type": "integer"}));
        props.insert("nested".to_owned(), Value::Object(inner));
    }

    let mut schema = BTreeMap::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(props));
    ToolSpec::new(name, format!("Tool {name}"), schema)
}

#[derive(Debug)]
pub(crate) struct CapturedHttpRequest {
    pub(crate) path: String,
    pub(crate) body: Value,
}

pub(crate) async fn spawn_mock_http_server(
    responses: Vec<(&'static str, String)>,
) -> (String, Arc<Mutex<Vec<CapturedHttpRequest>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        for (content_type, body_str) in responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end;
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    header_end = buf.len();
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }

            let headers_str = String::from_utf8_lossy(&buf[..header_end]);
            let first_line = headers_str.lines().next().unwrap_or_default();
            let path = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();

            let content_len = headers_str
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        val.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);

            while buf.len() < header_end + content_len {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }

            let body_slice = &buf[header_end..buf.len().min(header_end + content_len)];
            let json_body: Value =
                serde_json::from_slice(body_slice).unwrap_or_else(|_| json!({}));
            captured_clone
                .lock()
                .unwrap()
                .push(CapturedHttpRequest { path, body: json_body });

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                body_str.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });

    (format!("http://{addr}/"), captured, handle)
}

pub(crate) async fn spawn_raw_http_server(
    raw_responses: Vec<Vec<u8>>,
    stall_connections: usize,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        for raw in raw_responses {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut tmp = [0u8; 4096];
            let mut buf = Vec::new();
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = socket.write_all(&raw).await;
            let _ = socket.shutdown().await;
        }
        for _ in 0..stall_connections {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(socket);
        }
    });

    (format!("http://{addr}/"), handle)
}

pub(crate) fn build_http_json_response(status_line: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}
