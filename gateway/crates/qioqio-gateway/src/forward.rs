//! 请求级 origin 转发（frontend 直连路径与 MITM 终止后的共用实现）。
//!
//! hyper 处理 HTTP/1.1 帧定（keep-alive/chunked/流式 body/hop-by-hop 语义）；
//! 本模块只负责：
//! - 每请求一条全新上游连接（连接池是明确的非目标，见 StageOutcome notDone）；
//! - 头清洗（[`crate::headers`]，单一实现）+ URI 重建（origin-form 语义由
//!   hyper client 完成）；
//! - body 走 [`LimitBody`] 上限（超限 → 413 显式映射）；
//! - 响应头清洗后原样流式回传。

use std::error::Error as StdError;

use bytes::Bytes;
use http::{HeaderMap, Method, Uri};
use http_body_util::{BodyExt, combinators::UnsyncBoxBody};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

use crate::{
    authority::Authority,
    body::{LimitBody, is_body_limit_error},
    error::GatewayError,
    headers::{sanitize_request_headers, sanitize_response_headers},
    tls::UpstreamTls,
    upstream::UpstreamConnector,
};

pub type BoxError = Box<dyn StdError + Send + Sync>;
pub type BoxBody = UnsyncBoxBody<bytes::Bytes, BoxError>;

/// 上游 IO（plain / TLS 二选一；桥接为 hyper rt IO）。
/// TLS 流体积大于 TCP 流（rustls 连接状态），Box 化不值得为每请求多一次堆分配。
#[allow(clippy::large_enum_variant)]
enum UpstreamIo {
    Plain(TokioIo<TcpStream>),
    Tls(TokioIo<TlsStream<TcpStream>>),
}

impl hyper::rt::Read for UpstreamIo {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: hyper::rt::ReadBufCursor<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            UpstreamIo::Plain(io) => std::pin::Pin::new(io).poll_read(cx, buf),
            UpstreamIo::Tls(io) => std::pin::Pin::new(io).poll_read(cx, buf),
        }
    }
}

impl hyper::rt::Write for UpstreamIo {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            UpstreamIo::Plain(io) => std::pin::Pin::new(io).poll_write(cx, buf),
            UpstreamIo::Tls(io) => std::pin::Pin::new(io).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            UpstreamIo::Plain(io) => std::pin::Pin::new(io).poll_flush(cx),
            UpstreamIo::Tls(io) => std::pin::Pin::new(io).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            UpstreamIo::Plain(io) => std::pin::Pin::new(io).poll_shutdown(cx),
            UpstreamIo::Tls(io) => std::pin::Pin::new(io).poll_shutdown(cx),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            UpstreamIo::Plain(io) => io.is_write_vectored(),
            UpstreamIo::Tls(io) => io.is_write_vectored(),
        }
    }
}

/// 转发失败（映射显式状态码）。
#[derive(Debug)]
pub enum ForwardError {
    /// 上游连接失败 → 502。
    Connect(GatewayError),
    /// body 超限 → 413。
    TooLarge,
    /// 协议层失败 → 502。
    Protocol(BoxError),
}

impl ForwardError {
    pub fn status(&self) -> http::StatusCode {
        match self {
            Self::TooLarge => http::StatusCode::PAYLOAD_TOO_LARGE,
            _ => http::StatusCode::BAD_GATEWAY,
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Connect(err) => format!("upstream unavailable: {err}"),
            Self::TooLarge => "request body exceeds configured limit".to_string(),
            Self::Protocol(err) => format!("upstream protocol error: {err}"),
        }
    }
}

/// 转发一个请求到 origin（`authority`），返回流式响应。
///
/// `use_tls` 决定 origin 传输层（endpoint protocols 含 https 或 port=443）。
/// `tls` 仅在 `use_tls=true` 时需要；plain 路径传 `None`。
/// 响应头已经清洗（hop-by-hop/内部头剥离），body 原样流式。
/// 每请求一条全新上游连接（无连接池——明确的非目标，见 StageOutcome）。
///
/// # Errors
/// 一次 origin 转发的全部输入（[`forward_request`] 的参数打包）。
pub struct ForwardSpec<'a> {
    pub method: Method,
    pub path_and_query: Option<&'a http::uri::PathAndQuery>,
    pub headers: HeaderMap,
    /// 调用方装箱的请求体（`Incoming` 直通或已收集的 `Full<Bytes>`；
    /// 上限在调用方/本函数内经 [`LimitBody`] 强制）。
    pub body: BoxBody,
    pub authority: &'a Authority,
    /// `use_tls` 决定 origin 传输层（endpoint protocols 含 https 或 port=443）。
    pub use_tls: bool,
    pub upstream: &'a UpstreamConnector,
    /// 仅在 `use_tls=true` 时需要；plain 路径传 `None`。
    pub tls: Option<&'a UpstreamTls>,
    pub handshake_timeout: std::time::Duration,
}

/// [`ForwardError`]（调用方映射状态码与 `connection.closed` 原因）。
pub async fn forward_request(
    spec: ForwardSpec<'_>,
) -> Result<http::Response<BoxBody>, ForwardError> {
    let ForwardSpec {
        method,
        path_and_query,
        headers,
        body,
        authority,
        use_tls,
        upstream,
        tls,
        handshake_timeout,
    } = spec;
    let stream = upstream
        .tcp_stream(authority.host(), authority.port())
        .await
        .map_err(ForwardError::Connect)?;

    let io = if use_tls {
        let tls_connector = tls.ok_or_else(|| {
            ForwardError::Protocol("upstream TLS connector not configured".into())
        })?;
        let tls_stream = tls_connector
            .connect(
                authority.host(),
                authority.port(),
                stream,
                handshake_timeout,
            )
            .await
            .map_err(ForwardError::Connect)?;
        UpstreamIo::Tls(TokioIo::new(tls_stream))
    } else {
        UpstreamIo::Plain(TokioIo::new(stream))
    };

    let mut client_headers = headers;
    sanitize_request_headers(&mut client_headers);

    let mut builder = Uri::builder()
        .scheme(if use_tls { "https" } else { "http" })
        .authority(authority.authority_value());
    builder = match path_and_query {
        Some(pq) => builder.path_and_query(pq.clone()),
        None => builder.path_and_query("/"),
    };
    let uri = builder
        .build()
        .map_err(|err| ForwardError::Protocol(Box::new(err)))?;

    let mut request = http::Request::builder()
        .method(method)
        .uri(uri)
        .body(body)
        .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
    *request.headers_mut() = client_headers;
    // body 上限：由调用方经 [`box_incoming_limited`]（流式）或收集时强制；
    // max_body_bytes 保留在 spec 上供调用方对齐。

    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
    tokio::spawn(async move {
        // 每请求一条上游连接：请求完成（或失败）即随之结束（无连接池）。
        if connection.await.is_err() {
            // 连接级失败由 send_request 的错误路径显式返回给服务层。
        }
    });

    let response = sender.send_request(request).await.map_err(|err| {
        if is_body_limit_error(&err) {
            ForwardError::TooLarge
        } else {
            ForwardError::Protocol(Box::new(err))
        }
    })?;

    let (parts, body) = response.into_parts();
    let mut out = http::Response::builder()
        .status(parts.status)
        .version(parts.version)
        .body(body.map_err(|err| Box::new(err) as BoxError).boxed_unsync())
        .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
    // 上游响应头保真复制（content-type 等随响应走），再剥 hop-by-hop/内部头。
    *out.headers_mut() = parts.headers;
    sanitize_response_headers(out.headers_mut());
    Ok(out)
}

/// 有界收集请求体（LLM route 需要解析 body；上限内不改变流式语义——
/// 只是把 body 一次性读出，转发仍按 Content-Length/chunked 正常定帧）。
///
/// # Errors
/// 超限 → [`ForwardError::TooLarge`]（413）；底层读失败 →
/// [`ForwardError::Protocol`]。
pub async fn collect_bounded(body: Incoming, max_bytes: u64) -> Result<Bytes, ForwardError> {
    let limited = LimitBody::new(body, max_bytes);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) if is_body_limit_error(&err) => Err(ForwardError::TooLarge),
        Err(err) => Err(ForwardError::Protocol(Box::new(err))),
    }
}

/// 把 `Incoming` 装箱为 [`BoxBody`] 并内联 [`LimitBody`] 上限（流式直通，
/// 不缓冲；超限错误沿 hyper 错误链可被 [`is_body_limit_error`] 判定 → 413）。
#[must_use]
pub fn box_incoming_limited(body: Incoming, max_bytes: u64) -> BoxBody {
    LimitBody::new(body, max_bytes)
        .map_err(|err| Box::new(err) as BoxError)
        .boxed_unsync()
}

/// 把静态/内存字节装箱为 [`BoxBody`]（零 `Infallible` unreachable 警告）。
#[must_use]
pub fn full_body(data: impl Into<Bytes>) -> BoxBody {
    http_body_util::Full::new(data.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}
