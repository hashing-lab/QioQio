//! CONNECT / absolute-form authority 解析与规范化。
//!
//! 语义对齐 archive `router/frontend.py` 的 `_host_port` / `_validate_authority`
//! （frontend.py:105-143）：空 host、>253 字符、空白/控制字符、`/?#@`、
//! 端口 ∉ 1-65535 全部拒绝；IPv6 必须 bracket 形式，缺省端口取默认值。

use std::fmt;
use std::net::IpAddr;

/// authority 解析/校验错误（400 直出）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthorityError {
    #[error("empty host in authority")]
    EmptyHost,
    #[error("host too long")]
    HostTooLong,
    #[error("invalid character in host")]
    InvalidCharacter,
    #[error("bad IPv6 authority")]
    BadIpv6,
    #[error("bad port in authority: {0}")]
    BadPort(String),
}

/// 已校验的 host:port。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    host: String,
    port: u16,
}

impl Authority {
    /// 从已拆出的 host/port 构造（仅做校验；`http::Uri` 路径使用）。
    ///
    /// # Errors
    /// host/port 不合法时返回 [`AuthorityError`]。
    pub fn from_parts(host: &str, port: u16) -> Result<Self, AuthorityError> {
        validate_host(host)?;
        if port == 0 {
            return Err(AuthorityError::BadPort("0".to_string()));
        }
        Ok(Self {
            host: host.to_string(),
            port,
        })
    }

    /// 解析 CONNECT target / authority 字符串（缺省端口取 `default_port`）。
    ///
    /// # Errors
    /// 形状非法时返回 [`AuthorityError`]。
    pub fn parse(target: &str, default_port: u16) -> Result<Self, AuthorityError> {
        let (host, port) = split_authority(target, default_port)?;
        Self::from_parts(&host, port)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Host/authority 头取值：host:port（IPv6 加 bracket；端口恒保留，与
    /// archive frontend `Host: {host}:{port}` 一致）。
    pub fn authority_value(&self) -> String {
        if is_ipv6_literal(&self.host) {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// 规范化展示：默认端口省略、IPv6 加 bracket。
    pub fn normalized(&self) -> String {
        if is_ipv6_literal(&self.host) {
            format!("[{}]:{}", self.host, self.port)
        } else if self.port == 443 || self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

impl fmt::Display for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.authority_value())
    }
}

/// 拆 host:port（archive `_host_port` 语义）。
fn split_authority(target: &str, default_port: u16) -> Result<(String, u16), AuthorityError> {
    if let Some(rest) = target.strip_prefix('[') {
        let end = rest.find(']').ok_or(AuthorityError::BadIpv6)?;
        let host = &rest[..end];
        let tail = &rest[end + 1..];
        let port = if let Some(port_text) = tail.strip_prefix(':') {
            if port_text.is_empty() {
                return Err(AuthorityError::BadIpv6);
            }
            parse_port(port_text)?
        } else if tail.is_empty() {
            default_port
        } else {
            return Err(AuthorityError::BadIpv6);
        };
        Ok((host.to_string(), port))
    } else if let Some(colon) = target.rfind(':') {
        let host = &target[..colon];
        let port_text = &target[colon + 1..];
        if port_text.is_empty() {
            return Err(AuthorityError::BadPort(port_text.to_string()));
        }
        Ok((host.to_string(), parse_port(port_text)?))
    } else {
        Ok((target.to_string(), default_port))
    }
}

fn parse_port(text: &str) -> Result<u16, AuthorityError> {
    let port: u16 = text
        .parse()
        .map_err(|_| AuthorityError::BadPort(text.to_string()))?;
    if port == 0 {
        return Err(AuthorityError::BadPort(text.to_string()));
    }
    Ok(port)
}

/// host 字符校验（archive `_validate_authority`：空白/控制字符、`/?#@` 拒绝）。
pub fn validate_host(host: &str) -> Result<(), AuthorityError> {
    if host.is_empty() {
        return Err(AuthorityError::EmptyHost);
    }
    if host.len() > 253 {
        return Err(AuthorityError::HostTooLong);
    }
    for ch in host.chars() {
        if ch.is_whitespace() || (ch as u32) < 0x21 || (ch as u32) > 0x7E {
            return Err(AuthorityError::InvalidCharacter);
        }
        if matches!(ch, '/' | '?' | '#' | '@') {
            return Err(AuthorityError::InvalidCharacter);
        }
    }
    Ok(())
}

/// loopback 字面量判定（archive `_is_loopback_host`：localhost / ::1 / 127.*）。
pub fn is_loopback_host(host: &str) -> bool {
    let normalized = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    let normalized = normalized.trim_end_matches('.');
    if normalized == "localhost" || normalized == "::1" {
        return true;
    }
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    normalized.starts_with("127.")
}

/// 是否 IPv6 字面量（Host 头需要 bracket）。
pub fn is_ipv6_literal(host: &str) -> bool {
    host.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_connect_targets() {
        let a = Authority::parse("api.example.com:443", 443).unwrap();
        assert_eq!((a.host(), a.port()), ("api.example.com", 443));
        assert_eq!(a.authority_value(), "api.example.com:443");
        assert_eq!(a.normalized(), "api.example.com");

        let bare = Authority::parse("api.example.com", 443).unwrap();
        assert_eq!(bare.port(), 443);

        let v6 = Authority::parse("[::1]:8443", 443).unwrap();
        assert_eq!((v6.host(), v6.port()), ("::1", 8443));
        assert_eq!(v6.authority_value(), "[::1]:8443");

        let v6_default = Authority::parse("[::1]", 443).unwrap();
        assert_eq!(v6_default.port(), 443);
    }

    #[test]
    fn rejects_bad_authorities() {
        assert!(matches!(
            Authority::parse("", 443),
            Err(AuthorityError::EmptyHost)
        ));
        assert!(matches!(
            Authority::parse("h t:443", 443),
            Err(AuthorityError::InvalidCharacter)
        ));
        assert!(matches!(
            Authority::parse("host/#frag:443", 443),
            Err(AuthorityError::InvalidCharacter)
        ));
        assert!(matches!(
            Authority::parse("host:", 443),
            Err(AuthorityError::BadPort(_))
        ));
        assert!(matches!(
            Authority::parse("host:70000", 443),
            Err(AuthorityError::BadPort(_))
        ));
        assert!(matches!(
            Authority::parse("host:0", 443),
            Err(AuthorityError::BadPort(_))
        ));
        assert!(matches!(
            Authority::parse("[::1:443", 443),
            Err(AuthorityError::BadIpv6)
        ));
        assert!(matches!(
            Authority::parse("[::1]x", 443),
            Err(AuthorityError::BadIpv6)
        ));
        let long_host = "a".repeat(254);
        assert!(matches!(
            Authority::parse(&long_host, 443),
            Err(AuthorityError::HostTooLong)
        ));
    }

    #[test]
    fn loopback_detection() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "[::1]",
        ] {
            assert!(is_loopback_host(host), "{host} should be loopback");
        }
        for host in ["example.com", "10.0.0.1", "localhost.example.com"] {
            assert!(!is_loopback_host(host), "{host} must not be loopback");
        }
    }
}
