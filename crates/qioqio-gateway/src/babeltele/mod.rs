//! Experimental BabelTele Context Optimizer (default OFF).
//!
//! Independent context optimization layer inside `qioqio-gateway`:
//! - Per-Agent configuration (`Off | Observe | Direct | Decoder`), defaulting to `Off`;
//! - Deterministic omnilingual compiler + fail-closed Hard Anchor Lock (`compiler`);
//! - Bounded local LRU cache keyed by raw SHA-256 + compiler/prompt/model/policy versions (`cache`);
//! - Protocol-aware request transformation and Mode B native JSON/SSE response reconstruction (`protocol`);
//! - Direct upstream LLM Decoder transport with gateway loop guard (`decoder`).

pub mod cache;
pub mod compiler;
pub mod decoder;
pub mod protocol;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use qioqio_contract::{BabelTeleConfigSnapshot, BabelTeleMetrics, BabelTeleMode};
use qioqio_policy::AppIdentity;

use crate::llm::AdapterKind;

pub use cache::{BabelTeleCache, DEFAULT_CACHE_CAPACITY};
pub use compiler::{UserLanguage, compile_segment, detect_user_language, estimate_tokens};
pub use decoder::{
    DecoderError, DecoderRequest, DecoderResponse, DecoderTransport, MockDecoderTransport,
    UpstreamDecoderTarget, UpstreamDecoderTransport, decoder_failure_response,
};
pub use protocol::{
    ModeBResponseOutcome, RequestOptimizationResult, optimize_request,
    process_mode_b_json_response, process_mode_b_sse_response,
};

/// Shared runtime BabelTele Context Optimizer held by `MitmDeps` and `DaemonRuntime`.
pub struct BabelTeleContextOptimizer {
    modes: RwLock<BTreeMap<String, BabelTeleMode>>,
    cache: Arc<BabelTeleCache>,
    decoder_override: Option<Arc<dyn DecoderTransport>>,
}

impl std::fmt::Debug for BabelTeleContextOptimizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BabelTeleContextOptimizer")
            .field("cache", &self.cache.stats())
            .finish_non_exhaustive()
    }
}

impl Default for BabelTeleContextOptimizer {
    fn default() -> Self {
        Self::new()
    }
}

impl BabelTeleContextOptimizer {
    #[must_use]
    pub fn new() -> Self {
        Self::from_agents(BTreeMap::new())
    }

    #[must_use]
    pub fn from_agents(agents: BTreeMap<String, BabelTeleMode>) -> Self {
        let mut filtered = BTreeMap::new();
        for (k, v) in agents {
            let trimmed = k.trim();
            if !trimmed.is_empty() && v != BabelTeleMode::Off {
                filtered.insert(trimmed.to_string(), v);
            }
        }
        Self {
            modes: RwLock::new(filtered),
            cache: Arc::new(BabelTeleCache::default()),
            decoder_override: None,
        }
    }

    /// Inject a deterministic mock Decoder transport (unit/integration tests only).
    #[must_use]
    pub fn with_decoder_override(mut self, decoder: Arc<dyn DecoderTransport>) -> Self {
        self.decoder_override = Some(decoder);
        self
    }

    /// Lookup configured mode for an `AppIdentity`.
    /// Checks `stable_key`, `application_id`, and lowercase `name`; defaults to `Off`.
    #[must_use]
    pub fn mode_for(&self, identity: &AppIdentity) -> BabelTeleMode {
        let guard = self
            .modes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_empty() {
            return BabelTeleMode::Off;
        }
        let stable = identity.stable_key();
        if let Some(&m) = guard.get(&stable) {
            return m;
        }
        let app_id = identity.application_id();
        if let Some(&m) = guard.get(&app_id) {
            return m;
        }
        let name = identity.name.trim();
        if let Some(&m) = guard.get(name) {
            return m;
        }
        let lower = name.to_ascii_lowercase();
        if let Some(&m) = guard.get(&lower) {
            return m;
        }
        BabelTeleMode::Off
    }

    /// Set or clear a single Agent's BabelTele mode (applies to new requests only).
    pub fn set_agent_mode(&self, agent_key: &str, mode: BabelTeleMode) {
        let key = agent_key.trim();
        if key.is_empty() {
            return;
        }
        let mut guard = self
            .modes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if mode == BabelTeleMode::Off {
            guard.remove(key);
        } else {
            guard.insert(key.to_string(), mode);
        }
    }

    /// Replace all per-Agent modes atomically (e.g. from `PATCH /api/settings`).
    pub fn replace_agents(&self, agents: &BTreeMap<String, BabelTeleMode>) {
        let mut guard = self
            .modes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        for (k, v) in agents {
            let trimmed = k.trim();
            if !trimmed.is_empty() && *v != BabelTeleMode::Off {
                guard.insert(trimmed.to_string(), *v);
            }
        }
    }

    /// Return current per-Agent modes map (non-Off entries).
    #[must_use]
    pub fn agents_map(&self) -> BTreeMap<String, BabelTeleMode> {
        self.modes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Snapshot of current Agent configurations and bounded cache statistics.
    #[must_use]
    pub fn snapshot(&self) -> BabelTeleConfigSnapshot {
        BabelTeleConfigSnapshot {
            agents: self.agents_map(),
            cache: self.cache.stats(),
        }
    }

    /// Snapshot-isolated request optimization using an explicit `mode` fixed at request start.
    #[must_use]
    pub fn optimize_request_with_mode(
        &self,
        adapter: AdapterKind,
        mode: BabelTeleMode,
        raw_bytes: &[u8],
        effective_model: &str,
        rewrite_model: Option<&str>,
    ) -> RequestOptimizationResult {
        optimize_request(
            adapter,
            mode,
            raw_bytes,
            effective_model,
            rewrite_model,
            &self.cache,
        )
    }

    /// Decode a buffered Mode B upstream response (JSON or SSE) via `decoder_override` or
    /// direct upstream transport.
    #[allow(clippy::too_many_arguments)]
    pub async fn decode_response(
        &self,
        adapter: AdapterKind,
        model: &str,
        target_language: UserLanguage,
        is_sse: bool,
        raw_bytes: &[u8],
        metrics: BabelTeleMetrics,
        price: Option<(f64, f64)>,
        upstream_target: UpstreamDecoderTarget,
    ) -> ModeBResponseOutcome {
        let real_transport;
        let decoder: &dyn DecoderTransport = match &self.decoder_override {
            Some(mock) => mock.as_ref(),
            None => {
                real_transport = UpstreamDecoderTransport::new(upstream_target);
                &real_transport
            }
        };
        if is_sse {
            process_mode_b_sse_response(
                adapter,
                model,
                target_language,
                raw_bytes,
                metrics,
                price,
                decoder,
            )
            .await
        } else {
            process_mode_b_json_response(
                adapter,
                model,
                target_language,
                raw_bytes,
                metrics,
                price,
                decoder,
            )
            .await
        }
    }
}
