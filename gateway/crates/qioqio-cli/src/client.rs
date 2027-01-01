//! Control API 客户端（阻塞式 HTTP/1.1 over loopback TcpStream；无第三方
//! HTTP 依赖）。
//!
//! - 只连 `127.0.0.1:<port>`；Bearer token 从 0600 文件解析或 `--token`；
//! - `Connection: close`：单请求一连接（daemon 侧 hyper 原生支持）；
//! - 响应解析 (status, headers, body JSON)；错误信封原样透传给调用方；
//! - SSE tail：连接后逐行转发原始帧（event/id/data/注释）到 stdout。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use qioqio_contract::ports::BIND_HOST;

/// 客户端错误（退出码由调用方映射）。
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Control API 不可达 / 响应不完整。
    #[error("control API unreachable: {0}")]
    Unreachable(String),
    /// 响应不是合法 HTTP 或 JSON。
    #[error("malformed response: {0}")]
    Malformed(String),
    /// I/O 失败。
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 单次响应。
#[derive(Debug, Clone)]
pub struct Response {
    /// HTTP 状态码。
    pub status: u16,
    /// 响应头（原样顺序）。
    pub headers: Vec<(String, String)>,
    /// body 原文。
    pub body: String,
}

impl Response {
    /// 头取值（大小写不敏感）。
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// body 解析为 JSON。
    ///
    /// # Errors
    /// body 非法 JSON。
    pub fn json(&self) -> Result<serde_json::Value, ClientError> {
        serde_json::from_str(&self.body)
            .map_err(|err| ClientError::Malformed(format!("body is not JSON: {err}")))
    }
}

/// Control API 客户端。
#[derive(Debug, Clone)]
pub struct ControlClient {
    /// Control 端口（来自 config.json / --port）。
    pub port: u16,
    /// Bearer token（来自 0600 文件 / --token）。
    pub token: Option<String>,
    /// 连接超时。
    pub timeout: Duration,
}

impl ControlClient {
    /// 构造。
    #[must_use]
    pub fn new(port: u16, token: Option<String>) -> Self {
        Self {
            port,
            token,
            timeout: Duration::from_secs(10),
        }
    }

    /// 发送 JSON API 请求（body 序列化为 JSON；None = 无 body）。
    ///
    /// # Errors
    /// [`ClientError`]。
    pub fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<Response, ClientError> {
        let body_text = body.map(serde_json::Value::to_string);
        self.send_with_headers(method, path, &[], body_text.as_deref(), body.is_some())
    }

    /// 发送带额外请求头的 JSON API 请求（用于 Streamable HTTP MCP 会话头与 Agent 标识）。
    ///
    /// # Errors
    /// [`ClientError`]。
    pub fn call_with_headers(
        &self,
        method: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: Option<&serde_json::Value>,
    ) -> Result<Response, ClientError> {
        let body_text = body.map(serde_json::Value::to_string);
        self.send_with_headers(
            method,
            path,
            extra_headers,
            body_text.as_deref(),
            body.is_some(),
        )
    }

    /// SSE 连接并逐帧回调（返回即连接关闭/出错）。
    ///
    /// # Errors
    /// [`ClientError`]。
    pub fn sse_tail(&self, path: &str, mut on_frame: impl FnMut(&str)) -> Result<(), ClientError> {
        let mut stream = self.connect()?;
        let mut request = format!(
            "GET {path} HTTP/1.1\r\nHost: {BIND_HOST}:{}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n",
            self.port
        );
        if let Some(token) = &self.token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .map_err(|err| ClientError::Unreachable(err.to_string()))?;
        stream.flush()?;
        // 转发响应体（跳过头）。
        let mut buffer = [0u8; 4096];
        let mut head_done = false;
        let mut leftover: Vec<u8> = Vec::new();
        loop {
            let n = stream.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            leftover.extend_from_slice(&buffer[..n]);
            if !head_done {
                let Some(pos) = find_head_end(&leftover) else {
                    continue;
                };
                for line in String::from_utf8_lossy(&leftover[..pos]).lines() {
                    on_frame(line);
                }
                leftover.drain(..pos);
                head_done = true;
            }
            // Only emit complete lines terminated by '\n' so partial lines and
            // split multi-byte UTF-8 sequences stay intact for the next read.
            if let Some(last_nl) = leftover.iter().rposition(|&b| b == b'\n') {
                let complete = &leftover[..=last_nl];
                for line in String::from_utf8_lossy(complete).lines() {
                    on_frame(line);
                }
                leftover.drain(..=last_nl);
            }
        }
    }

    fn connect(&self) -> Result<TcpStream, ClientError> {
        let addr = format!("{BIND_HOST}:{}", self.port);
        TcpStream::connect(&addr).map_err(|err| ClientError::Unreachable(err.to_string()))
    }

    fn send_with_headers(
        &self,
        method: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: Option<&str>,
        with_content_type: bool,
    ) -> Result<Response, ClientError> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {BIND_HOST}:{}\r\nConnection: close\r\n",
            self.port
        );
        if let Some(token) = &self.token {
            request.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        for (name, val) in extra_headers {
            if !name.contains(['\r', '\n']) && !val.contains(['\r', '\n']) {
                request.push_str(&format!("{name}: {val}\r\n"));
            }
        }
        if let Some(text) = body {
            if with_content_type {
                request.push_str("Content-Type: application/json\r\n");
            }
            request.push_str(&format!("Content-Length: {}\r\n", text.len()));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .map_err(|err| ClientError::Unreachable(err.to_string()))?;
        if let Some(text) = body {
            stream
                .write_all(text.as_bytes())
                .map_err(|err| ClientError::Unreachable(err.to_string()))?;
        }
        stream.flush()?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|err| ClientError::Unreachable(err.to_string()))?;
        parse_response(&raw)
    }
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

/// 解析 HTTP 响应字节（状态行 + 头 + body）。
///
/// # Errors
/// 非 HTTP 响应。
pub fn parse_response(raw: &[u8]) -> Result<Response, ClientError> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| ClientError::Malformed("no header terminator".to_string()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| ClientError::Malformed("empty response".to_string()))?;
    if !status_line.starts_with("HTTP/") {
        return Err(ClientError::Malformed(format!("not HTTP: {status_line}")));
    }
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| ClientError::Malformed(format!("bad status line: {status_line}")))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    Ok(Response {
        status,
        headers,
        body: body.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_response_status_headers_and_body() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-QioQio-Contract: 1\r\n\r\n{\"ok\":true}";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.header("x-qioqio-contract"), Some("1"));
        assert_eq!(response.json().unwrap()["ok"], true);
    }

    #[test]
    fn parse_response_rejects_non_http() {
        assert!(parse_response(b"garbage").is_err());
        assert!(parse_response(b"HTTP/1.1 oops\r\n\r\n").is_err());
    }

    #[test]
    fn error_envelope_shapes_are_carried_through() {
        let raw = b"HTTP/1.1 501 Not Implemented\r\nContent-Type: application/json\r\n\r\n{\"error\":\"not_implemented\",\"detail\":\"x\",\"contractVersion\":1}";
        let response = parse_response(raw).unwrap();
        assert_eq!(response.status, 501);
        let body = response.json().unwrap();
        assert_eq!(body["error"], "not_implemented");
        assert_eq!(body["contractVersion"], 1);
    }
}
