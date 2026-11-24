//! 显式上游连接：直连 TCP、经 HTTP 代理 CONNECT 隧道、或经 SOCKS5 上游代理。
//!
//! archive `router/upstream.py` 语义：upstream 永远是显式的（Direct / Http / Socks5），
//! 绝不静默回退直连；代理拒绝 CONNECT / SOCKS5 握手或认证失败 → 显式错误（502）与故障分类。

use std::{
    net::IpAddr,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use qioqio_contract::UpstreamProbeDiagnostic;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, lookup_host},
    time::timeout,
};

use crate::{
    config::UpstreamRoute,
    error::{GatewayError, Result},
};

/// 上游建连/代理故障细粒度分类（供控制面诊断与 Failover 区分 DNS/不可达/SOCKS/认证/环路）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamFailureKind {
    Unreachable,
    DnsFailed,
    SocksHandshakeFailed,
    AuthFailed,
    HttpConnectRefused,
    ProxyLoop,
    Timeout,
    Unknown,
}

impl UpstreamFailureKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::DnsFailed => "dns_failed",
            Self::SocksHandshakeFailed => "socks_handshake_failed",
            Self::AuthFailed => "auth_failed",
            Self::HttpConnectRefused => "http_connect_refused",
            Self::ProxyLoop => "proxy_loop",
            Self::Timeout => "timeout",
            Self::Unknown => "unknown",
        }
    }
}

/// 一次上游连接配置快照（绑定 `route` 与 `epoch`，切换上游后不影响已建立连接标注）。
pub struct UpstreamConnector {
    route: UpstreamRoute,
    connect_timeout: std::time::Duration,
    epoch: u64,
    connect_retries: u32,
}

const MAX_PROXY_HEAD: usize = 16 * 1024;

impl UpstreamConnector {
    pub fn new(route: UpstreamRoute, connect_timeout: std::time::Duration) -> Self {
        Self {
            route,
            connect_timeout,
            epoch: 1,
            connect_retries: 0,
        }
    }

    #[must_use]
    pub fn with_epoch(mut self, epoch: u64) -> Self {
        self.epoch = epoch.max(1);
        self
    }

    /// 配置预发送阶段 TCP 建连重试次数（上限 5；绝不重试已发送请求的响应或认证拒绝）。
    #[must_use]
    pub fn with_connect_retries(mut self, retries: u32) -> Self {
        self.connect_retries = retries.min(5);
        self
    }

    #[must_use]
    pub fn connect_retries(&self) -> u32 {
        self.connect_retries
    }

    #[must_use]
    pub fn route(&self) -> &UpstreamRoute {
        &self.route
    }

    #[must_use]
    pub fn connect_timeout(&self) -> std::time::Duration {
        self.connect_timeout
    }

    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// 根据 `GatewayError` 分类真实故障原因（DNS / 不可达 / SOCKS 握手 / 认证 / 超时）。
    #[must_use]
    pub fn classify_error(err: &GatewayError) -> UpstreamFailureKind {
        match err {
            GatewayError::Timeout => UpstreamFailureKind::Timeout,
            GatewayError::Upstream(msg) => {
                let lower = msg.to_ascii_lowercase();
                if lower.contains("authentication")
                    || lower.contains("407")
                    || lower.contains("auth")
                {
                    UpstreamFailureKind::AuthFailed
                } else if lower.contains("socks5") || lower.contains("socks") {
                    UpstreamFailureKind::SocksHandshakeFailed
                } else if lower.contains("dns") {
                    UpstreamFailureKind::DnsFailed
                } else if lower.contains("proxy loop") {
                    UpstreamFailureKind::ProxyLoop
                } else if lower.contains("refused connect") || lower.contains("data before tunnel")
                {
                    UpstreamFailureKind::HttpConnectRefused
                } else if lower.contains("unreachable") {
                    UpstreamFailureKind::Unreachable
                } else {
                    UpstreamFailureKind::Unknown
                }
            }
            GatewayError::Io(io_err) => {
                let lower = io_err.to_string().to_ascii_lowercase();
                if lower.contains("failed to lookup address")
                    || lower.contains("dns")
                    || lower.contains("nodename nor servname")
                    || lower.contains("name or service not known")
                {
                    UpstreamFailureKind::DnsFailed
                } else {
                    UpstreamFailureKind::Unreachable
                }
            }
            _ => UpstreamFailureKind::Unknown,
        }
    }

    /// 主动探测当前上游健康与协议可连通性（环路 / DNS / TCP / HTTP CONNECT 或 SOCKS5 协商）。
    pub async fn probe(&self, local_service_ports: &[u16]) -> UpstreamProbeDiagnostic {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let target = self.route.display();
        let started = Instant::now();

        match &self.route {
            UpstreamRoute::Direct => UpstreamProbeDiagnostic {
                target,
                ok: true,
                failure_kind: None,
                detail: "direct egress configured (no upstream proxy hop)".to_string(),
                latency_ms: Some(0),
                checked_at: now_secs,
            },
            UpstreamRoute::Http { host, port } => {
                if *port != 0 && local_service_ports.contains(port) {
                    return UpstreamProbeDiagnostic {
                        target,
                        ok: false,
                        failure_kind: Some(UpstreamFailureKind::ProxyLoop.as_str().to_string()),
                        detail: format!(
                            "upstream port {port} collides with local QioQio service port (proxy loop)"
                        ),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        checked_at: now_secs,
                    };
                }
                match self.connect_tcp_classified(host, *port).await {
                    Ok(_) => UpstreamProbeDiagnostic {
                        target,
                        ok: true,
                        failure_kind: None,
                        detail: "HTTP upstream proxy TCP reachable".to_string(),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        checked_at: now_secs,
                    },
                    Err(err) => {
                        let kind = Self::classify_error(&err);
                        UpstreamProbeDiagnostic {
                            target,
                            ok: false,
                            failure_kind: Some(kind.as_str().to_string()),
                            detail: err.to_string(),
                            latency_ms: Some(started.elapsed().as_millis() as u64),
                            checked_at: now_secs,
                        }
                    }
                }
            }
            UpstreamRoute::Socks5 {
                host,
                port,
                username,
                password,
            } => {
                if *port != 0 && local_service_ports.contains(port) {
                    return UpstreamProbeDiagnostic {
                        target,
                        ok: false,
                        failure_kind: Some(UpstreamFailureKind::ProxyLoop.as_str().to_string()),
                        detail: format!(
                            "upstream SOCKS5 port {port} collides with local QioQio service port (proxy loop)"
                        ),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        checked_at: now_secs,
                    };
                }
                let probe_res = match self.connect_tcp_classified(host, *port).await {
                    Ok(mut stream) => {
                        negotiate_socks5_auth(
                            &mut stream,
                            username.as_deref(),
                            password.as_deref(),
                            self.connect_timeout,
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };
                match probe_res {
                    Ok(()) => UpstreamProbeDiagnostic {
                        target,
                        ok: true,
                        failure_kind: None,
                        detail: "SOCKS5 upstream method/auth negotiation succeeded".to_string(),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        checked_at: now_secs,
                    },
                    Err(err) => {
                        let kind = Self::classify_error(&err);
                        UpstreamProbeDiagnostic {
                            target,
                            ok: false,
                            failure_kind: Some(kind.as_str().to_string()),
                            detail: err.to_string(),
                            latency_ms: Some(started.elapsed().as_millis() as u64),
                            checked_at: now_secs,
                        }
                    }
                }
            }
        }
    }

    /// 建立到 `host:port` 的 TCP 隧道（直连、HTTP CONNECT 或 SOCKS5 上游代理）。
    ///
    /// # Errors
    /// 连接超时/DNS 失败/不可达，或代理拒绝 CONNECT/SOCKS5 握手/认证（fail-closed）。
    pub async fn tcp_stream(&self, host: &str, port: u16) -> Result<TcpStream> {
        match &self.route {
            UpstreamRoute::Direct => self.connect_tcp_classified(host, port).await,
            UpstreamRoute::Http {
                host: proxy_host,
                port: proxy_port,
            } => {
                self.tunnel_via_proxy(proxy_host, *proxy_port, host, port)
                    .await
            }
            UpstreamRoute::Socks5 {
                host: proxy_host,
                port: proxy_port,
                username,
                password,
            } => {
                self.tunnel_via_socks5(
                    proxy_host,
                    *proxy_port,
                    username.as_deref(),
                    password.as_deref(),
                    host,
                    port,
                )
                .await
            }
        }
    }

    async fn connect_tcp_classified(&self, host: &str, port: u16) -> Result<TcpStream> {
        let total_attempts = self.connect_retries.saturating_add(1);
        let mut attempt = 0u32;
        loop {
            match self.connect_tcp_once(host, port).await {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    attempt += 1;
                    let kind = Self::classify_error(&err);
                    // 仅重试预发送阶段的瞬时建连不可达或超时；DNS/环路/认证/协议拒绝立停。
                    let retryable = matches!(
                        kind,
                        UpstreamFailureKind::Unreachable | UpstreamFailureKind::Timeout
                    );
                    if !retryable || attempt >= total_attempts {
                        return Err(err);
                    }
                    let backoff = std::time::Duration::from_millis(50 * u64::from(attempt));
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    async fn connect_tcp_once(&self, host: &str, port: u16) -> Result<TcpStream> {
        let stripped = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = stripped.parse::<IpAddr>() {
            return timeout(self.connect_timeout, TcpStream::connect((ip, port)))
                .await
                .map_err(|_| GatewayError::Timeout)?
                .map_err(|err| {
                    GatewayError::Upstream(format!("unreachable {host}:{port}: {err}"))
                });
        }

        let resolved: Vec<std::net::SocketAddr> =
            timeout(self.connect_timeout, lookup_host((stripped, port)))
                .await
                .map_err(|_| GatewayError::Timeout)?
                .map_err(|err| {
                    GatewayError::Upstream(format!("dns lookup failed for {host}: {err}"))
                })?
                .collect();

        if resolved.is_empty() {
            return Err(GatewayError::Upstream(format!(
                "dns lookup returned no addresses for {host}"
            )));
        }

        let mut last_err = None;
        for addr in resolved {
            match timeout(self.connect_timeout, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(err)) => last_err = Some(err.to_string()),
                Err(_) => return Err(GatewayError::Timeout),
            }
        }
        Err(GatewayError::Upstream(format!(
            "unreachable {host}:{port}: {}",
            last_err.unwrap_or_else(|| "connect failed".to_string())
        )))
    }

    async fn tunnel_via_proxy(
        &self,
        proxy_host: &str,
        proxy_port: u16,
        target_host: &str,
        target_port: u16,
    ) -> Result<TcpStream> {
        let mut stream = self.connect_tcp_classified(proxy_host, proxy_port).await?;

        let target_authority = if target_host.contains(':') && !target_host.starts_with('[') {
            format!("[{target_host}]:{target_port}")
        } else {
            format!("{target_host}:{target_port}")
        };
        let request = format!(
            "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(GatewayError::from)?;

        let head = read_proxy_head(&mut stream).await?;
        let status_line = head.status_line().to_string();
        let mut parts = status_line.split(' ');
        let version = parts.next().unwrap_or("");
        let code = parts
            .next()
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| {
                GatewayError::Upstream(format!("malformed proxy response: {status_line}"))
            })?;
        if code == 407 {
            return Err(GatewayError::Upstream(format!(
                "upstream proxy authentication failed (407): {status_line}"
            )));
        }
        if !version.starts_with("HTTP/") || !(200..300).contains(&code) {
            return Err(GatewayError::Upstream(format!(
                "upstream proxy refused CONNECT: {status_line}"
            )));
        }
        if !head.extra.is_empty() {
            // 隧道建立前出现数据属于协议违规，绝不去掉后当普通隧道用。
            return Err(GatewayError::Upstream(
                "upstream proxy sent data before tunnel established".to_string(),
            ));
        }
        Ok(stream)
    }

    async fn tunnel_via_socks5(
        &self,
        proxy_host: &str,
        proxy_port: u16,
        username: Option<&str>,
        password: Option<&str>,
        target_host: &str,
        target_port: u16,
    ) -> Result<TcpStream> {
        let mut stream = self.connect_tcp_classified(proxy_host, proxy_port).await?;
        negotiate_socks5_auth(&mut stream, username, password, self.connect_timeout).await?;

        let clean_target = target_host.trim_start_matches('[').trim_end_matches(']');
        let mut connect_req = Vec::with_capacity(7 + clean_target.len());
        connect_req.extend_from_slice(&[0x05, 0x01, 0x00]);
        match clean_target.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => {
                connect_req.push(0x01);
                connect_req.extend_from_slice(&v4.octets());
            }
            Ok(IpAddr::V6(v6)) => {
                connect_req.push(0x04);
                connect_req.extend_from_slice(&v6.octets());
            }
            Err(_) => {
                let host_bytes = clean_target.as_bytes();
                let len = u8::try_from(host_bytes.len()).map_err(|_| {
                    GatewayError::Upstream("socks5 target hostname exceeds 255 bytes".to_string())
                })?;
                connect_req.push(0x03);
                connect_req.push(len);
                connect_req.extend_from_slice(host_bytes);
            }
        }
        connect_req.extend_from_slice(&target_port.to_be_bytes());

        timeout(self.connect_timeout, async {
            stream
                .write_all(&connect_req)
                .await
                .map_err(GatewayError::from)?;
            let mut reply_hdr = [0u8; 4];
            stream
                .read_exact(&mut reply_hdr)
                .await
                .map_err(GatewayError::from)?;
            if reply_hdr[0] != 0x05 {
                return Err(GatewayError::Upstream(
                    "socks5 handshake failed: unexpected reply version".to_string(),
                ));
            }
            if reply_hdr[1] != 0x00 {
                return Err(GatewayError::Upstream(format!(
                    "socks5 handshake failed: upstream reply error 0x{:02x}",
                    reply_hdr[1]
                )));
            }
            match reply_hdr[3] {
                0x01 => {
                    let mut rest = [0u8; 6];
                    stream
                        .read_exact(&mut rest)
                        .await
                        .map_err(GatewayError::from)?;
                }
                0x04 => {
                    let mut rest = [0u8; 18];
                    stream
                        .read_exact(&mut rest)
                        .await
                        .map_err(GatewayError::from)?;
                }
                0x03 => {
                    let mut len_buf = [0u8; 1];
                    stream
                        .read_exact(&mut len_buf)
                        .await
                        .map_err(GatewayError::from)?;
                    let mut rest = vec![0u8; usize::from(len_buf[0]) + 2];
                    stream
                        .read_exact(&mut rest)
                        .await
                        .map_err(GatewayError::from)?;
                }
                other => {
                    return Err(GatewayError::Upstream(format!(
                        "socks5 handshake failed: unsupported reply ATYP 0x{other:02x}"
                    )));
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map(|()| stream)
    }
}

async fn negotiate_socks5_auth(
    stream: &mut TcpStream,
    username: Option<&str>,
    password: Option<&str>,
    step_timeout: std::time::Duration,
) -> Result<()> {
    let has_creds = username.is_some();
    let greeting: Vec<u8> = if has_creds {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    };

    let selected = timeout(step_timeout, async {
        stream.write_all(&greeting).await?;
        let mut resp = [0u8; 2];
        stream.read_exact(&mut resp).await?;
        Ok::<[u8; 2], std::io::Error>(resp)
    })
    .await
    .map_err(|_| GatewayError::Timeout)?
    .map_err(|err| GatewayError::Upstream(format!("socks5 handshake failed: {err}")))?;

    if selected[0] != 0x05 {
        return Err(GatewayError::Upstream(format!(
            "socks5 handshake failed: unexpected version {}",
            selected[0]
        )));
    }
    match selected[1] {
        0x00 => Ok(()),
        0x02 => {
            let user = username.unwrap_or_default();
            let pass = password.unwrap_or_default();
            if user.is_empty() && pass.is_empty() {
                return Err(GatewayError::Upstream(
                    "upstream proxy socks5 authentication required".to_string(),
                ));
            }
            let u_len = u8::try_from(user.len()).map_err(|_| {
                GatewayError::Upstream("socks5 authentication username too long".to_string())
            })?;
            let p_len = u8::try_from(pass.len()).map_err(|_| {
                GatewayError::Upstream("socks5 authentication password too long".to_string())
            })?;
            let mut auth_msg = Vec::with_capacity(3 + user.len() + pass.len());
            auth_msg.push(0x01);
            auth_msg.push(u_len);
            auth_msg.extend_from_slice(user.as_bytes());
            auth_msg.push(p_len);
            auth_msg.extend_from_slice(pass.as_bytes());

            let auth_resp = timeout(step_timeout, async {
                stream.write_all(&auth_msg).await?;
                let mut resp = [0u8; 2];
                stream.read_exact(&mut resp).await?;
                Ok::<[u8; 2], std::io::Error>(resp)
            })
            .await
            .map_err(|_| GatewayError::Timeout)?
            .map_err(|err| {
                GatewayError::Upstream(format!("socks5 authentication failed: {err}"))
            })?;

            if auth_resp[0] != 0x01 || auth_resp[1] != 0x00 {
                return Err(GatewayError::Upstream(
                    "upstream proxy socks5 authentication failed".to_string(),
                ));
            }
            Ok(())
        }
        0xff => Err(GatewayError::Upstream(
            "socks5 handshake failed: no acceptable auth method".to_string(),
        )),
        other => Err(GatewayError::Upstream(format!(
            "socks5 handshake failed: unsupported method 0x{other:02x}"
        ))),
    }
}

struct ProxyHead {
    status_line: String,
    extra: Vec<u8>,
}

impl ProxyHead {
    fn status_line(&self) -> &str {
        &self.status_line
    }
}

/// 从 TCP 流读取一个 HTTP/1.1 应答头（到 `\r\n\r\n` 为止）。
///
/// 返回 (状态行, 头之后的剩余字节)。剩余字节非空即协议违规
/// （CONNECT 200 之后不允许立刻有 body），由调用方 fail-closed。
///
/// # Errors
/// EOF/超限（[`GatewayError::Upstream`]）。
pub(crate) async fn read_http_head(
    stream: &mut TcpStream,
    max_bytes: usize,
) -> Result<(String, Vec<u8>)> {
    let mut data = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        if data.len() > max_bytes {
            return Err(GatewayError::Upstream(
                "response head too large".to_string(),
            ));
        }
        let n = stream.read(&mut chunk).await.map_err(GatewayError::from)?;
        if n == 0 {
            return Err(GatewayError::Upstream(
                "peer closed before response head".to_string(),
            ));
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head_bytes = &data[..pos];
            let extra = data[pos + 4..].to_vec();
            let status_line =
                String::from_utf8_lossy(head_bytes.split(|b| *b == b'\n').next().unwrap_or(&[]))
                    .trim_end_matches('\r')
                    .to_string();
            return Ok((status_line, extra));
        }
    }
}

/// 读代理应答头（cap 16KiB；多余字节返回在 `extra`）。
async fn read_proxy_head(stream: &mut TcpStream) -> Result<ProxyHead> {
    let (status_line, extra) = read_http_head(stream, MAX_PROXY_HEAD).await?;
    Ok(ProxyHead { status_line, extra })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    /// 假上游代理：回 200 后把流量回显。
    #[tokio::test]
    async fn tunnel_via_dummy_http_proxy() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(request.starts_with("CONNECT target.internal:443 HTTP/1.1"));
            sock.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
        });

        let connector = UpstreamConnector::new(
            UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
            },
            std::time::Duration::from_secs(5),
        );
        let stream = connector.tcp_stream("target.internal", 443).await.unwrap();
        let peer = stream.peer_addr().unwrap();
        assert_eq!(peer.port(), proxy_port);
    }

    #[tokio::test]
    async fn proxy_refusal_is_explicit_upstream_error() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 403 Denied\r\n\r\n")
                .await
                .unwrap();
        });
        let connector = UpstreamConnector::new(
            UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
            },
            std::time::Duration::from_secs(5),
        );
        let err = connector
            .tcp_stream("target.internal", 443)
            .await
            .unwrap_err();
        assert!(
            matches!(err, GatewayError::Upstream(ref msg) if msg.contains("403")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn proxy_early_data_fails_closed() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 ok\r\n\r\njunk")
                .await
                .unwrap();
        });
        let connector = UpstreamConnector::new(
            UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
            },
            std::time::Duration::from_secs(5),
        );
        let err = connector
            .tcp_stream("target.internal", 443)
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::Upstream(msg) if msg.contains("data before tunnel")));
    }

    #[tokio::test]
    async fn connect_retries_transient_tcp_refusal_until_listener_appears() {
        let probe_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = probe_listener.local_addr().unwrap().port();
        drop(probe_listener);

        let connector =
            UpstreamConnector::new(UpstreamRoute::Direct, std::time::Duration::from_millis(400))
                .with_connect_retries(4);

        let server_task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
                let _ = listener.accept().await;
            }
        });

        let stream = connector
            .tcp_stream("127.0.0.1", port)
            .await
            .expect("pre-send connect retries must succeed once listener binds");
        assert_eq!(stream.peer_addr().unwrap().port(), port);
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn connect_retries_never_retry_post_connect_http_refusal() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_c = Arc::clone(&accepted);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                accepted_c.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
                });
            }
        });

        let connector = UpstreamConnector::new(
            UpstreamRoute::Http {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
            },
            std::time::Duration::from_secs(2),
        )
        .with_connect_retries(3);

        let err = connector
            .tcp_stream("target.internal", 443)
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::Upstream(msg) if msg.contains("403")));
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            1,
            "HTTP 403 proxy refusal after TCP connect must never be retried"
        );
    }
}
