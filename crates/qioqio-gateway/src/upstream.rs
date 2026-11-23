//! 显式上游连接：直连 TCP 或经 HTTP 代理的 CONNECT 隧道。
//!
//! archive `router/upstream.py` 语义：upstream 永远是显式的（Direct 或
//! Http{host,port}），绝不静默回退直连；代理拒绝 CONNECT → 显式 502。

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use crate::{
    config::UpstreamRoute,
    error::{GatewayError, Result},
};

/// 一次上游连接。
pub struct UpstreamConnector {
    route: UpstreamRoute,
    connect_timeout: std::time::Duration,
}

const MAX_PROXY_HEAD: usize = 16 * 1024;

impl UpstreamConnector {
    pub fn new(route: UpstreamRoute, connect_timeout: std::time::Duration) -> Self {
        Self {
            route,
            connect_timeout,
        }
    }

    pub fn route(&self) -> &UpstreamRoute {
        &self.route
    }

    pub fn connect_timeout(&self) -> std::time::Duration {
        self.connect_timeout
    }

    /// 建立到 `host:port` 的 TCP 隧道（直连或经代理 CONNECT）。
    ///
    /// # Errors
    /// 连接超时/失败，或代理拒绝 CONNECT/隧道前发数据（fail-closed）。
    pub async fn tcp_stream(&self, host: &str, port: u16) -> Result<TcpStream> {
        match &self.route {
            UpstreamRoute::Direct => {
                timeout(self.connect_timeout, TcpStream::connect((host, port)))
                    .await
                    .map_err(|_| GatewayError::Timeout)?
                    .map_err(GatewayError::from)
            }
            UpstreamRoute::Http {
                host: proxy_host,
                port: proxy_port,
            } => {
                self.tunnel_via_proxy(proxy_host, *proxy_port, host, port)
                    .await
            }
        }
    }

    async fn tunnel_via_proxy(
        &self,
        proxy_host: &str,
        proxy_port: u16,
        target_host: &str,
        target_port: u16,
    ) -> Result<TcpStream> {
        let mut stream = timeout(
            self.connect_timeout,
            TcpStream::connect((proxy_host, proxy_port)),
        )
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(GatewayError::from)?;

        let request = format!(
            "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\nProxy-Connection: keep-alive\r\n\r\n"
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
}
