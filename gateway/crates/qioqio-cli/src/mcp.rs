//! `qioqio mcp serve` — stdio NDJSON <-> Daemon `/api/mcp` 统一能力访问桥。
//!
//! 绝不读取或修改 `~/.claude.json`、`~/.codex/config.toml`、`~/.pi` 等外部 Agent 配置文件；
//! 外部 Agent 通过手动配置 `command: "qioqio", args: ["mcp", "serve"]` 接入 QioQio 统一能力。

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};

use crate::client::ControlClient;
use crate::error::CliError;

/// 从 `reader` 逐行读取 JSON-RPC 2.0 消息，通过 `/api/mcp` 与运行中的 Daemon 交换并写回 `writer`。
///
/// # Errors
/// 仅当无法写入 stdout 时提前退出；单条 JSON 解析或 Daemon 瞬态错误以标准 JSON-RPC error 写回 `writer`。
pub fn serve_mcp_stdio(
    client: &ControlClient,
    mut reader: impl BufRead,
    mut writer: impl Write,
    agent_id: Option<&str>,
) -> Result<(), CliError> {
    let mut mcp_client = client.clone();
    mcp_client.timeout = Duration::from_secs(45);
    let mut session_id: Option<String> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| CliError::Local(format!("read stdin failed: {e}")))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req_val: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                write_json_line(&mut writer, &err_resp)?;
                continue;
            }
        };

        let mut headers: Vec<(&str, &str)> =
            vec![("Accept", "application/json, text/event-stream")];
        if let Some(sid) = session_id.as_deref() {
            headers.push(("Mcp-Session-Id", sid));
        }
        if let Some(aid) = agent_id {
            headers.push(("X-QioQio-Agent-Id", aid));
        }

        match mcp_client.call_with_headers("POST", "/api/mcp", &headers, Some(&req_val)) {
            Ok(resp) => {
                if let Some(new_sid) = resp.header("Mcp-Session-Id")
                    && !new_sid.is_empty()
                {
                    session_id = Some(new_sid.to_string());
                }
                if resp.status == 202 || resp.body.trim().is_empty() {
                    continue;
                }
                if resp.status >= 400 {
                    let req_id = req_val.get("id").cloned().unwrap_or(Value::Null);
                    let err_resp = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32001,
                            "message": format!("QioQio /api/mcp HTTP {}: {}", resp.status, resp.body)
                        }
                    });
                    write_json_line(&mut writer, &err_resp)?;
                    continue;
                }
                match resp.json() {
                    Ok(json_body) => write_json_line(&mut writer, &json_body)?,
                    Err(err) => {
                        let req_id = req_val.get("id").cloned().unwrap_or(Value::Null);
                        let err_resp = json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32603, "message": format!("invalid daemon JSON: {err}") }
                        });
                        write_json_line(&mut writer, &err_resp)?;
                    }
                }
            }
            Err(err) => {
                if let Some(req_id) = req_val.get("id") {
                    let err_resp = json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32000, "message": err.to_string() }
                    });
                    write_json_line(&mut writer, &err_resp)?;
                }
            }
        }
    }

    if let Some(sid) = session_id.as_deref() {
        let _ =
            mcp_client.call_with_headers("DELETE", "/api/mcp", &[("Mcp-Session-Id", sid)], None);
    }
    Ok(())
}

fn write_json_line(writer: &mut impl Write, val: &Value) -> Result<(), CliError> {
    let encoded = serde_json::to_string(val).map_err(|e| CliError::Local(e.to_string()))?;
    writeln!(writer, "{encoded}")
        .map_err(|e| CliError::Local(format!("write stdout failed: {e}")))?;
    writer
        .flush()
        .map_err(|e| CliError::Local(format!("flush stdout failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};
    use std::net::TcpListener;

    #[test]
    fn stdio_bridge_roundtrips_jsonrpc_against_loopback_http_server() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut target_len: Option<usize> = None;
                loop {
                    let n = sock.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if target_len.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        target_len = Some(hdr_end + cl);
                    }
                    if let Some(total) = target_len
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&raw).to_string();
                let resp = if idx == 0 {
                    assert!(req.contains("POST /api/mcp"));
                    assert!(req.contains("Authorization: Bearer tok-test"));
                    let body =
                        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sid-99\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if idx == 1 {
                    assert!(req.contains("Mcp-Session-Id: sid-99"));
                    assert!(req.contains("X-QioQio-Agent-Id: claude-code"));
                    "HTTP/1.1 202 Accepted\r\nMcp-Session-Id: sid-99\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    assert!(req.contains("DELETE /api/mcp"));
                    assert!(req.contains("Mcp-Session-Id: sid-99"));
                    let body = r#"{"closed":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                sock.write_all(resp.as_bytes()).unwrap();
            }
        });

        let client = ControlClient::new(port, Some("tok-test".into()));
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n"
        );
        let mut output = Vec::new();
        serve_mcp_stdio(
            &client,
            Cursor::new(input.as_bytes()),
            &mut output,
            Some("claude-code"),
        )
        .unwrap();
        srv.join().unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let v: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
    }
}
