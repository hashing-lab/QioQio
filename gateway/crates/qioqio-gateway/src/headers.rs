//! 转发前的头清洗（唯一实现，frontend 与 MITM 共用；plan §5.6「头清洗函数
//! 只有一份，proxy 与 gateway 共用测试 fixture」）。
//!
//! 规则：
//! - 剥离 hop-by-hop：`connection`（含其指名的头）、`keep-alive`、`te`、
//!   `trailer`、`upgrade`、`transfer-encoding`、`proxy-authenticate`、
//!   `proxy-authorization`、`proxy-connection`；
//! - `content-length` 剥离：hyper 依 body size hint 重新定帧
//!   （Content-Length 精确 / chunked 未知），客户端伪造或 h2→h1 转换都安全；
//! - 剥离客户端伪造的内部头：`x-agent-router-*`、`x-mock-*`；
//! - `authorization`/`cookie` 保留——它们属于 origin（随 TLS 链路转发）。

use http::header::{HeaderMap, HeaderName};

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "content-length",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "transfer-encoding",
];

const STRIP_PREFIXES: &[&str] = &["x-agent-router-", "x-mock-"];

fn is_internal(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    STRIP_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
}

/// `Connection:` 头指名的额外 hop-by-hop 头名。
fn connection_named(headers: &HeaderMap) -> Vec<HeaderName> {
    let mut named = Vec::new();
    for value in headers.get_all(http::header::CONNECTION) {
        if let Ok(text) = value.to_str() {
            for token in text.split(',') {
                let token = token.trim();
                if token.is_empty() {
                    continue;
                }
                if let Ok(name) = HeaderName::from_bytes(token.as_bytes()) {
                    named.push(name);
                }
            }
        }
    }
    named
}

fn collect_dropped(headers: &HeaderMap) -> Vec<HeaderName> {
    let mut drop = Vec::new();
    for name in headers.keys() {
        let lowered = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lowered.as_str()) || is_internal(&lowered) {
            drop.push(name.clone());
        }
    }
    drop.extend(connection_named(headers));
    drop
}

/// 请求头清洗（转发 origin 或 MITM 之前）。
pub fn sanitize_request_headers(headers: &mut HeaderMap) {
    for name in collect_dropped(headers) {
        headers.remove(&name);
    }
}

/// 响应头清洗（回给客户端之前；hop-by-hop + 内部头，framing 由 hyper 重建）。
pub fn sanitize_response_headers(headers: &mut HeaderMap) {
    for name in collect_dropped(headers) {
        headers.remove(&name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                http::HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn strips_hop_by_hop_proxy_and_internal() {
        let mut headers = header_map(&[
            ("Host", "api.example.com"),
            ("Authorization", "Bearer secret"),
            ("Proxy-Authorization", "Basic abc"),
            ("Proxy-Connection", "keep-alive"),
            ("Connection", "close"),
            ("X-Agent-Router-Token", "spoofed"),
            ("X-Agent-Router-App", "spoofed"),
            ("X-Mock-Protocol", "spoofed"),
            ("Content-Length", "5"),
            ("Transfer-Encoding", "chunked"),
            ("Keep-Alive", "timeout=5"),
            ("User-Agent", "test"),
        ]);
        sanitize_request_headers(&mut headers);
        for stripped in [
            "proxy-authorization",
            "proxy-connection",
            "connection",
            "x-agent-router-token",
            "x-agent-router-app",
            "x-mock-protocol",
            "content-length",
            "transfer-encoding",
            "keep-alive",
        ] {
            assert!(
                !headers.contains_key(stripped),
                "{stripped} must be stripped"
            );
        }
        // origin 所属头必须保留。
        assert!(headers.contains_key("authorization"));
        assert!(headers.contains_key("host"));
        assert!(headers.contains_key("user-agent"));
    }

    #[test]
    fn strips_connection_named_headers() {
        let mut headers = header_map(&[
            ("Connection", "X-Custom-Hop, close"),
            ("X-Custom-Hop", "value"),
            ("Keep-This", "value"),
        ]);
        sanitize_request_headers(&mut headers);
        assert!(!headers.contains_key("x-custom-hop"));
        assert!(!headers.contains_key("connection"));
        assert!(headers.contains_key("keep-this"));
    }

    #[test]
    fn case_insensitive_internal_prefix() {
        let mut headers = header_map(&[("x-agent-router-client-port", "1234")]);
        sanitize_request_headers(&mut headers);
        assert!(headers.is_empty());
    }
}
