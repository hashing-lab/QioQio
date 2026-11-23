//! Bounded in-memory LRU cache for compiled BabelTele segments.
//!
//! Cache key incorporates:
//! - SHA-256 of raw input text
//! - BabelTele compiler version
//! - Compression prompt/rule version
//! - Compressor model version
//! - Target reader model & compatibility context
//! - Compression boundary/policy version
//!
//! Never caches credentials or raw secret-bearing segments.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use qioqio_contract::BabelTeleCacheStats;
use sha2::{Digest, Sha256};

use super::compiler::{
    COMPILER_VERSION, COMPRESSION_PROMPT_VERSION, COMPRESSOR_MODEL_VERSION, CompileOutcome,
    CompileResult, POLICY_VERSION,
};

/// Default bounded cache capacity (number of compiled segments).
pub const DEFAULT_CACHE_CAPACITY: usize = 1024;

/// Version/compatibility context included in every cache key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeyContext<'a> {
    pub compiler_version: &'a str,
    pub compression_backend: &'a str,
    pub compression_prompt_version: &'a str,
    pub compressor_model_id: &'a str,
    pub compressor_config_version: &'a str,
    pub reasoning_setting: &'a str,
    pub reader_model_compat: &'a str,
    pub policy_version: &'a str,
}

impl<'a> CacheKeyContext<'a> {
    #[must_use]
    pub fn current(reader_model_compat: &'a str) -> Self {
        Self {
            compiler_version: COMPILER_VERSION,
            compression_backend: "deterministic",
            compression_prompt_version: COMPRESSION_PROMPT_VERSION,
            compressor_model_id: COMPRESSOR_MODEL_VERSION,
            compressor_config_version: "cfg-v1",
            reasoning_setting: "none",
            reader_model_compat,
            policy_version: POLICY_VERSION,
        }
    }

    #[must_use]
    pub fn for_llm(
        compression_prompt_version: &'a str,
        compressor_model_id: &'a str,
        compressor_config_version: &'a str,
        reasoning_setting: &'a str,
        reader_model_compat: &'a str,
    ) -> Self {
        Self {
            compiler_version: COMPILER_VERSION,
            compression_backend: "llm",
            compression_prompt_version,
            compressor_model_id,
            compressor_config_version,
            reasoning_setting,
            reader_model_compat,
            policy_version: POLICY_VERSION,
        }
    }
}

/// Compute SHA-256 hex digest of UTF-8 text.
#[must_use]
pub fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Compute composite cache key digest from raw content SHA-256 and version/model dimensions.
#[must_use]
pub fn compute_cache_key(content_sha256: &str, ctx: &CacheKeyContext<'_>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for field in [
        content_sha256,
        ctx.compiler_version,
        ctx.compression_backend,
        ctx.compression_prompt_version,
        ctx.compressor_model_id,
        ctx.compressor_config_version,
        ctx.reasoning_setting,
        ctx.reader_model_compat,
        ctx.policy_version,
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.finalize().into()
}

/// Cached compilation artifact (never holds raw uncompiled prompt if compressed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedEntry {
    pub result: CompileResult,
}

#[derive(Debug)]
struct LruInner {
    capacity: usize,
    entries: HashMap<[u8; 32], CachedEntry>,
    order: VecDeque<[u8; 32]>,
}

/// Thread-safe bounded LRU cache with explicit hit/miss/eviction counters.
#[derive(Debug)]
pub struct BabelTeleCache {
    inner: Mutex<LruInner>,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl Default for BabelTeleCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY)
    }
}

impl BabelTeleCache {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(LruInner {
                capacity: capacity.max(1),
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    /// Look up by precomputed composite key, updating LRU recency and hit/miss counters.
    #[must_use]
    pub fn get(&self, key: &[u8; 32]) -> Option<CompileResult> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = inner.entries.get(key).cloned() {
            if let Some(pos) = inner.order.iter().position(|k| k == key) {
                inner.order.remove(pos);
            }
            inner.order.push_back(*key);
            drop(inner);
            self.hits.fetch_add(1, Ordering::Relaxed);
            Some(entry.result)
        } else {
            drop(inner);
            self.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// Insert a compilation result (only caches safe non-credential outcomes).
    pub fn insert(&self, key: [u8; 32], result: CompileResult) {
        if matches!(
            result.outcome,
            CompileOutcome::Skipped(super::compiler::SkipReason::CredentialDetected)
        ) {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.entries.contains_key(&key) {
            if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                inner.order.remove(pos);
            }
            inner.order.push_back(key);
            inner.entries.insert(key, CachedEntry { result });
            return;
        }
        if inner.entries.len() >= inner.capacity
            && let Some(oldest) = inner.order.pop_front()
        {
            inner.entries.remove(&oldest);
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
        inner.order.push_back(key);
        inner.entries.insert(key, CachedEntry { result });
    }

    /// Current bounded cache telemetry snapshot.
    #[must_use]
    pub fn stats(&self) -> BabelTeleCacheStats {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        BabelTeleCacheStats {
            entries: inner.entries.len(),
            capacity: inner.capacity,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::babeltele::compiler::compile_segment;

    #[test]
    fn cache_hits_misses_and_invalidation_across_versions() {
        let cache = BabelTeleCache::new(4);
        let text = "请确认只有 GET、HEAD、OPTIONS 可以重试，默认退避从 500ms 开始，最大 30 秒。";
        let content_hash = sha256_hex(text);

        let ctx_v1 = CacheKeyContext::current("anthropic_messages:claude-sonnet-4");
        let k1 = compute_cache_key(&content_hash, &ctx_v1);
        assert!(cache.get(&k1).is_none());

        let compiled = compile_segment(text);
        cache.insert(k1, compiled.clone());
        assert_eq!(cache.get(&k1).unwrap().text, compiled.text);

        // Changing any dimension must miss (invalidate).
        let mut ctx_comp = ctx_v1.clone();
        ctx_comp.compiler_version = "bt-rust-v99";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_comp))
                .is_none()
        );

        let mut ctx_prompt = ctx_v1.clone();
        ctx_prompt.compression_prompt_version = "bt-rule-v99";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_prompt))
                .is_none()
        );

        let mut ctx_model = ctx_v1.clone();
        ctx_model.compressor_model_id = "deepseek-v4.1-flash";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_model))
                .is_none()
        );

        let mut ctx_backend = ctx_v1.clone();
        ctx_backend.compression_backend = "llm";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_backend))
                .is_none()
        );

        let mut ctx_cfg = ctx_v1.clone();
        ctx_cfg.compressor_config_version = "cfg-v2";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_cfg))
                .is_none()
        );

        let mut ctx_reason = ctx_v1.clone();
        ctx_reason.reasoning_setting = "disabled_param";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_reason))
                .is_none()
        );

        let mut ctx_reader = ctx_v1.clone();
        ctx_reader.reader_model_compat = "openai_chat:gpt-5";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_reader))
                .is_none()
        );

        let mut ctx_policy = ctx_v1.clone();
        ctx_policy.policy_version = "bt-policy-v99";
        assert!(
            cache
                .get(&compute_cache_key(&content_hash, &ctx_policy))
                .is_none()
        );

        let other_hash = sha256_hex("另一段不同的内容，退避 1000ms");
        assert!(
            cache
                .get(&compute_cache_key(&other_hash, &ctx_v1))
                .is_none()
        );

        let stats = cache.stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 10);
        assert_eq!(stats.entries, 1);
    }

    #[test]
    fn cache_evicts_oldest_when_capacity_exceeded() {
        let cache = BabelTeleCache::new(2);
        let ctx = CacheKeyContext::current("anthropic_messages:m");
        let k1 = compute_cache_key(&sha256_hex("one"), &ctx);
        let k2 = compute_cache_key(&sha256_hex("two"), &ctx);
        let k3 = compute_cache_key(&sha256_hex("three"), &ctx);

        let res = compile_segment("请确保全部单元测试通过，允许 GET 重试 500ms。");
        cache.insert(k1, res.clone());
        cache.insert(k2, res.clone());
        // Touch k1 so k2 becomes LRU.
        assert!(cache.get(&k1).is_some());
        cache.insert(k3, res);

        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
        assert_eq!(cache.stats().evictions, 1);
    }
}
