use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

async fn read_http_body(socket: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut reader = BufReader::new(socket);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await.ok()? == 0 {
        return None;
    }
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.ok()?;
        if n == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut buf = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut buf).await.ok()?;
    }
    Some(serde_json::from_slice(&buf).unwrap_or(Value::Null))
}

pub(super) fn spawn_local_openai_server(
    rt: &tokio::runtime::Runtime,
) -> (String, tokio::task::JoinHandle<()>) {
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let mut turn_idx = 0u64;
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some(body) = read_http_body(&mut socket).await else {
                    continue;
                };
                turn_idx += 1;
                let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                let prompt_tokens = (body.to_string().len() as u64 / 4).max(16);
                let reply = format!("REAL_LOCAL_HTTP_ACK_{turn_idx}");
                if is_stream {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let c1 = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply}, "finish_reason": null}]
                    });
                    let c2 = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 14, "total_tokens": prompt_tokens + 14}
                    });
                    let _ = socket
                        .write_all(format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n").as_bytes())
                        .await;
                } else {
                    let payload = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": reply},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": 14,
                            "total_tokens": prompt_tokens + 14
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{addr}/v1"), handle)
    })
}

pub(super) fn write_openai_overlay(dir: &Path) -> PathBuf {
    let overlay = dir.join("persist_overlay.toml");
    fs::write(
        &overlay,
        concat!(
            "[model]\nprovider = \"openai\"\ndefault_model = \"gpt-4o-mini\"\n\n",
            "[sandbox]\nkind = \"local\"\n\n",
            "[plugins.config.m10_safety_guard]\nredact_secrets_in_output = false\n\n",
            "[plugins.config.m05_context_hygiene]\n",
            "compaction_message_threshold = 999\n",
            "compaction_target_tokens = 120\n",
            "compaction_keep_recent = 2\n",
        ),
    )
    .expect("write overlay");
    overlay
}
