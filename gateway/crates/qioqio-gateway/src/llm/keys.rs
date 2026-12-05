//! Provider key 引用解析（经 qioqio-platform 的 Keychain 抽象）。
//!
//! 密钥材料只在请求提交上游前由 [`KeyResolver::bearer_for`] 取出并直接
//! 注入 Authorization 头——绝不进日志/事件/FlowRecord/错误 detail。
//! 生产用 Keychain 后端由 daemon 注入；自动化测试注入
//! `qioqio_platform::FakeKeychain`。

use std::sync::Arc;

use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};

/// provider id → Authorization 头解析器。
#[derive(Clone)]
pub struct KeyResolver {
    backend: Arc<dyn KeychainBackend>,
}

impl std::fmt::Debug for KeyResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 绝不打印任何密钥材料。
        f.debug_struct("KeyResolver").finish_non_exhaustive()
    }
}

impl KeyResolver {
    pub fn new(backend: Arc<dyn KeychainBackend>) -> Self {
        Self { backend }
    }

    /// provider 的 Bearer 值（`Bearer <key>`）；未存密钥 → `Ok(None)`。
    ///
    /// # Errors
    /// Keychain 后端读取失败（调用方 fail-safe 降级 keep，绝不改写）。
    pub fn bearer_for(
        &self,
        provider_id: &str,
    ) -> Result<Option<String>, qioqio_platform::PlatformError> {
        let key_ref = KeyRef::provider(provider_id);
        match self.backend.load(&key_ref)? {
            Some(secret) => Ok(Some(format!("Bearer {}", secret.expose_secret()))),
            None => Ok(None),
        }
    }

    /// 读取 provider 原始 API Key（供 Anthropic `x-api-key` 等非 Bearer 协议头使用）。
    ///
    /// # Errors
    /// Keychain 后端读取失败（调用方 fail-safe 降级 keep）。
    pub fn raw_key_for(
        &self,
        provider_id: &str,
    ) -> Result<Option<String>, qioqio_platform::PlatformError> {
        let key_ref = KeyRef::provider(provider_id);
        Ok(self
            .backend
            .load(&key_ref)?
            .map(|secret| secret.expose_secret().to_string()))
    }

    /// provider 是否已存密钥（测试/诊断用）。
    ///
    /// # Errors
    /// Keychain 后端失败。
    pub fn has_key(&self, provider_id: &str) -> Result<bool, qioqio_platform::PlatformError> {
        self.backend.exists(&KeyRef::provider(provider_id))
    }
}

/// 便捷构造：把已取出的密钥存入后端（daemon `provider key set` 路径）。
///
/// # Errors
/// 后端写入失败。
pub fn store_provider_key(
    backend: &dyn KeychainBackend,
    provider_id: &str,
    key: &str,
) -> Result<(), qioqio_platform::PlatformError> {
    backend.save(&KeyRef::provider(provider_id), &SecretString::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::keychain::FakeKeychain;

    fn failing_backend() -> Arc<dyn KeychainBackend> {
        struct Failing;
        impl KeychainBackend for Failing {
            fn save(
                &self,
                _key_ref: &KeyRef,
                _secret: &SecretString,
            ) -> qioqio_platform::Result<()> {
                Err(qioqio_platform::PlatformError::Keychain(
                    "backend unavailable".into(),
                ))
            }
            fn load(&self, _key_ref: &KeyRef) -> qioqio_platform::Result<Option<SecretString>> {
                Err(qioqio_platform::PlatformError::Keychain(
                    "backend unavailable".into(),
                ))
            }
            fn delete(&self, _key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
                Err(qioqio_platform::PlatformError::Keychain(
                    "backend unavailable".into(),
                ))
            }
            fn exists(&self, _key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
                Err(qioqio_platform::PlatformError::Keychain(
                    "backend unavailable".into(),
                ))
            }
        }
        Arc::new(Failing)
    }

    #[test]
    fn bearer_resolved_from_fake_keychain() {
        let fake = FakeKeychain::new();
        store_provider_key(&fake, "mock", "sk-mock-secret").unwrap();
        let resolver = KeyResolver::new(Arc::new(fake));
        assert_eq!(
            resolver.bearer_for("mock").unwrap().as_deref(),
            Some("Bearer sk-mock-secret")
        );
        assert!(resolver.has_key("mock").unwrap());
        // 未存密钥的 provider → None（不是错误，也不是编造值）。
        assert_eq!(resolver.bearer_for("other").unwrap(), None);
        assert!(!resolver.has_key("other").unwrap());
    }

    #[test]
    fn keychain_failure_propagates() {
        let resolver = KeyResolver::new(failing_backend());
        assert!(resolver.bearer_for("mock").is_err());
    }

    #[test]
    fn secret_debug_never_exposes_material() {
        let fake = FakeKeychain::new();
        store_provider_key(&fake, "mock", "sk-very-secret").unwrap();
        let resolver = KeyResolver::new(Arc::new(fake));
        assert_eq!(
            resolver.bearer_for("mock").unwrap().as_deref(),
            Some("Bearer sk-very-secret")
        );
        // Debug 形状（如日志误用）不含密钥材料。
        let debugged = format!("{:?}", qioqio_platform::keychain::SecretString::new("x"));
        assert!(debugged.contains("REDACTED"));
        assert!(!debugged.contains("sk-very-secret"));
    }
}
