//! 连接身份解析（archive `FrontendRuntime.app_identity` 的注入点拆分）。
//!
//! socket 归因（按 client port 找进程）属于 Stage 6 进程发现，不在本 crate：
//! daemon/CLI 注入 [`IdentityResolver`] 实现。默认实现如实返回
//! `source=unknown / confidence=unknown`，绝不猜测。

use qioqio_policy::AppIdentity;

/// 由 client 端口解析应用身份。
pub trait IdentityResolver: Send + Sync + 'static {
    fn identify(&self, client_port: u16) -> AppIdentity;
}

/// 恒返回 unknown 身份（默认；不做 socket 归因）。
#[derive(Debug, Default)]
pub struct UnknownIdentityResolver;

impl IdentityResolver for UnknownIdentityResolver {
    fn identify(&self, _client_port: u16) -> AppIdentity {
        AppIdentity::default()
    }
}

/// 固定身份（Console Launch 会话 / 测试注入）。
#[derive(Debug, Clone)]
pub struct FixedIdentityResolver {
    identity: AppIdentity,
}

impl FixedIdentityResolver {
    pub fn new(identity: AppIdentity) -> Self {
        Self { identity }
    }
}

impl IdentityResolver for FixedIdentityResolver {
    fn identify(&self, _client_port: u16) -> AppIdentity {
        self.identity.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::{AttributionConfidence, AttributionSource};

    #[test]
    fn unknown_resolver_is_honest() {
        let identity = UnknownIdentityResolver.identify(51234);
        assert_eq!(identity.source, AttributionSource::Unknown);
        assert_eq!(identity.confidence, AttributionConfidence::Unknown);
        assert_eq!(identity.stable_key(), "unknown");
    }
}
