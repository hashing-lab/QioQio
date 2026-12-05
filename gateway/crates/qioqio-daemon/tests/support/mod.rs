//! 集成测试支撑：临时 QIOQIO_HOME + 临时端口真实起 daemon（in-process），
//! raw-socket HTTP 客户端（无第三方依赖），全部流量只走 127.0.0.1。

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use qioqio_gateway_daemon::supervisor::ServeOptions;

/// 唯一临时目录（进程 id + 纳秒；测试结束由调用方清理）。
pub fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qioqio-daemon-it-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 测试 ServeOptions：隔离 home + 临时端口 + 内存 Keychain + 短 SSE 心跳。
pub fn test_options(home: &Path) -> ServeOptions {
    ServeOptions {
        ephemeral_ports: true,
        test_keychain: true,
        disable_system_proxy_backend: false,
        takeover: false,
        log_level: Some(qioqio_core::LogLevel::Error),
        supervision: None,
        home_override: Some(home.to_path_buf()),
        sse_heartbeat: Some(Duration::from_millis(300)),
        // None → supervisor 按 test_keychain 门自动造内存 Fake（绝不触碰
        // 真实系统代理）；需要预置 active 的用例显式注入。
        system_proxy_backend: None,
        // None → supervisor 用 SystemContext::real()（只读 ps）；事务相关
        // 用例注入 FakeClock/FakeProcessInfo/FakeProcessControl 字面量。
        system_proxy_context: None,
        // None → ephemeral 测试路径短路为 NoScutilReader：**绝不 spawn 真实
        // scutil**（t-upstream-scutil）；auto 解析用例显式注入固定输出桩。
        scutil_proxy: None,
        // None → 默认使用只读 MacosSocketProcessResolver（未连 Frontend 时零子进程开销）；
        // 归因/碰撞单测可注入 FakeSocketProcessResolver。
        socket_process: None,
        ..ServeOptions::default()
    }
}

/// 启动运行时并返回（runtime 引用保留用于关机/事件注入）。
pub async fn start_daemon(home: &Path) -> (ArcRuntime, StartedPorts) {
    let started = qioqio_gateway_daemon::start_runtime(test_options(home))
        .await
        .expect("daemon start");
    let runtime = ArcRuntime(started.runtime.clone());
    let ports = StartedPorts {
        control: started.ports.control,
        frontend: started.ports.frontend,
        mitm: started.ports.mitm,
    };
    (runtime, ports)
}

/// Arc 运行时句柄（关机/事件注入用）。
#[derive(Clone)]
pub struct ArcRuntime(pub std::sync::Arc<qioqio_gateway_daemon::supervisor::DaemonRuntime>);

/// 解析后的真实端口。
#[derive(Debug, Clone, Copy)]
pub struct StartedPorts {
    pub control: u16,
    pub frontend: u16,
    pub mitm: u16,
}

/// raw HTTP 响应。
#[derive(Debug)]
pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl RawResponse {
    /// 头取值（小写名）。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// body JSON。
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|err| {
            panic!(
                "body is not JSON ({err}): {}",
                &self.body[..self.body.len().min(400)]
            )
        })
    }
}

/// raw HTTP/1.1 请求（Connection: close → 服务端回完即关，read_to_end 安全）。
pub async fn http_request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> RawResponse {
    http_request_with_headers(port, method, path, token, body, &[]).await
}

pub async fn http_request_with_headers(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
    extra: &[(&str, &str)],
) -> RawResponse {
    let host = format!("127.0.0.1:{port}");
    http_request_with_host_extra(port, method, path, Some(&host), token, body, extra).await
}

/// Host 头可控变体（`None` = 完全不发 Host 头）：Host 校验 fail-closed 的
/// 集成用例（t-host-header）。不要用 [`http_request_with_headers`] 的
/// `extra` 叠第二个 Host。
pub async fn http_request_with_host(
    port: u16,
    method: &str,
    path: &str,
    host: Option<&str>,
    token: Option<&str>,
    body: Option<&str>,
) -> RawResponse {
    http_request_with_host_extra(port, method, path, host, token, body, &[]).await
}

async fn http_request_with_host_extra(
    port: u16,
    method: &str,
    path: &str,
    host: Option<&str>,
    token: Option<&str>,
    body: Option<&str>,
    extra: &[(&str, &str)],
) -> RawResponse {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect control port");
    let mut request = format!("{method} {path} HTTP/1.1\r\n");
    if let Some(host) = host {
        request.push_str(&format!("Host: {host}\r\n"));
    }
    request.push_str("Connection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(body) = body {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    for (name, value) in extra {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).await.unwrap();
    }
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("response within 10s")
        .expect("read response");
    parse_response(&raw)
}

/// 解析 HTTP 响应（head + body）。
pub fn parse_response(raw: &[u8]) -> RawResponse {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    RawResponse {
        status,
        headers,
        body: body.to_string(),
    }
}

/// SSE 连接（保留响应头之后已到达的 body 字节，避免分片丢失导致
/// chunked 失步）。
pub struct SseStream {
    stream: tokio::net::TcpStream,
    /// 已读入但尚未解码的字节（HTTP 头之后的原始 chunked 字节）。
    raw: Vec<u8>,
    /// 已解码的 SSE 字节。
    body: Vec<u8>,
    /// chunked 解码状态。
    decode: ChunkedDecode,
}

enum ChunkedDecode {
    /// 等待 chunk 大小行。
    Size,
    /// 等待 size 字节的数据 + \r\n。
    Data(usize),
}

/// 连接 SSE 并校验响应头。
pub async fn sse_connect(port: u16, token: &str, last_event_id: Option<&str>) -> SseStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect for sse");
    let mut request = format!(
        "GET /api/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\nAuthorization: Bearer {token}\r\n"
    );
    if let Some(last) = last_event_id {
        request.push_str(&format!("Last-Event-ID: {last}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    // 读到头结束（\r\n\r\n）；之后的字节保留进 raw。
    let mut head = Vec::new();
    loop {
        let mut chunk = [0u8; 512];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("sse head timeout")
            .expect("sse head read");
        if n == 0 {
            panic!("sse stream closed before headers");
        }
        head.extend_from_slice(&chunk[..n]);
        if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&head[..pos]);
            let status_line = text.split("\r\n").next().unwrap_or("");
            let status: u16 = status_line
                .split(' ')
                .nth(1)
                .and_then(|code| code.parse().ok())
                .unwrap_or(0);
            assert_eq!(status, 200, "SSE must be 200: {text}");
            assert!(
                text.to_ascii_lowercase()
                    .contains("content-type: text/event-stream"),
                "SSE content-type: {text}"
            );
            // head.extend 已包含本 chunk 全部字节；pos+4 之后的字节就是
            // 头部读取期间已经到达的 body（chunked）字节，直接进 raw。
            let raw = head[pos + 4..].to_vec();
            let mut sse = SseStream {
                stream,
                raw,
                body: Vec::new(),
                decode: ChunkedDecode::Size,
            };
            sse.decode_raw();
            return sse;
        }
    }
}

impl SseStream {
    /// 读取一个完整 SSE 帧（事件帧或注释帧；超时保护）。
    pub async fn read_frame(&mut self) -> String {
        use tokio::io::AsyncReadExt;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.decode_raw();
            if let Some(pos) = self.body.windows(2).position(|w| w == b"\n\n") {
                let frame = String::from_utf8_lossy(&self.body[..pos + 2]).to_string();
                self.body.drain(..pos + 2);
                return frame;
            }
            if Instant::now() > deadline {
                panic!(
                    "sse frame timeout; decoded so far: {:?}",
                    String::from_utf8_lossy(&self.body)
                );
            }
            let mut chunk = [0u8; 1024];
            let remaining = deadline.saturating_duration_since(Instant::now());
            let n = tokio::time::timeout(remaining, self.stream.read(&mut chunk))
                .await
                .expect("sse read timeout")
                .expect("sse read");
            if n == 0 {
                panic!(
                    "sse stream closed; decoded: {:?}",
                    String::from_utf8_lossy(&self.body)
                );
            }
            self.raw.extend_from_slice(&chunk[..n]);
        }
    }

    /// 从 raw 解码 chunked 字节到 body（尽力而为；不完整则留待下次）。
    fn decode_raw(&mut self) {
        loop {
            match self.decode {
                ChunkedDecode::Size => {
                    let Some(line_end) = self.raw.windows(2).position(|w| w == b"\r\n") else {
                        return;
                    };
                    let line = String::from_utf8_lossy(&self.raw[..line_end]).to_string();
                    self.raw.drain(..line_end + 2);
                    let hex = line.split(';').next().unwrap_or("0").trim();
                    let size = usize::from_str_radix(hex, 16).unwrap_or(0);
                    if size == 0 {
                        // 终结 chunk：丢弃尾部 \r\n（若有）。
                        if self.raw.len() >= 2 {
                            self.raw.drain(..2);
                        }
                        continue;
                    }
                    self.decode = ChunkedDecode::Data(size);
                }
                ChunkedDecode::Data(size) => {
                    if self.raw.len() < size + 2 {
                        return;
                    }
                    self.body.extend_from_slice(&self.raw[..size]);
                    self.raw.drain(..size + 2);
                    self.decode = ChunkedDecode::Size;
                }
            }
        }
    }
}

/// 轮询等待文件出现并返回内容。
pub fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
        if Instant::now() > deadline {
            panic!("file {} did not appear within {timeout:?}", path.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 清理临时目录（测试尾部调用；失败不 panic）。
pub fn cleanup(home: &Path) {
    let _ = std::fs::remove_dir_all(home);
}
