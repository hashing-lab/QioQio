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
pub mod compressor;
pub mod decoder;
pub mod protocol;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use qioqio_contract::{
    BabelTeleCompressionBackend, BabelTeleConfigSnapshot, BabelTeleMetrics, BabelTeleMode,
    BabelTeleOptions,
};
use qioqio_policy::AppIdentity;

use crate::llm::AdapterKind;

pub use cache::{BabelTeleCache, DEFAULT_CACHE_CAPACITY};
pub use compiler::{UserLanguage, compile_segment, detect_user_language, estimate_tokens};
pub use compressor::{
    CompressorError, CompressorRequest, CompressorResponse, CompressorTransport,
    MockCompressorTransport, UpstreamCompressorTransport,
};
pub use decoder::{
    DecoderError, DecoderRequest, DecoderResponse, DecoderTransport, MockDecoderTransport,
    UpstreamDecoderTarget, UpstreamDecoderTransport, UpstreamLlmTarget, decoder_failure_response,
};
pub use protocol::{
    ModeBResponseOutcome, RequestOptimizationResult, optimize_request,
    optimize_request_with_options, process_mode_b_json_response, process_mode_b_sse_response,
};

fn normalize_options(mut options: BabelTeleOptions) -> BabelTeleOptions {
    if options.llm_min_segment_tokens == 0 {
        options.llm_min_segment_tokens = 2000;
    }
    options.compressor_model = options
        .compressor_model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    options.decoder_model = options
        .decoder_model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    options
}

/// Shared runtime BabelTele Context Optimizer held by `MitmDeps` and `DaemonRuntime`.
pub struct BabelTeleContextOptimizer {
    modes: RwLock<BTreeMap<String, BabelTeleMode>>,
    options: RwLock<BabelTeleOptions>,
    cache: Arc<BabelTeleCache>,
    compressor_override: Option<Arc<dyn CompressorTransport>>,
    decoder_override: Option<Arc<dyn DecoderTransport>>,
}

impl std::fmt::Debug for BabelTeleContextOptimizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BabelTeleContextOptimizer")
            .field("cache", &self.cache.stats())
            .field("options", &self.options())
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
            options: RwLock::new(BabelTeleOptions::default()),
            cache: Arc::new(BabelTeleCache::default()),
            compressor_override: None,
            decoder_override: None,
        }
    }

    /// Configure runtime BabelTele options (compression backend, thresholds, helper models).
    #[must_use]
    pub fn with_options(self, options: BabelTeleOptions) -> Self {
        self.set_options(options);
        self
    }

    /// Inject a deterministic mock LLM Compressor transport (unit/integration tests only).
    #[must_use]
    pub fn with_compressor_override(mut self, compressor: Arc<dyn CompressorTransport>) -> Self {
        self.compressor_override = Some(compressor);
        self
    }

    /// Inject a deterministic mock Decoder transport (unit/integration tests only).
    #[must_use]
    pub fn with_decoder_override(mut self, decoder: Arc<dyn DecoderTransport>) -> Self {
        self.decoder_override = Some(decoder);
        self
    }

    /// Snapshot current global experimental options.
    #[must_use]
    pub fn options(&self) -> BabelTeleOptions {
        self.options
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Update global experimental options atomically for subsequent requests.
    pub fn set_options(&self, options: BabelTeleOptions) {
        let mut guard = self
            .options
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = normalize_options(options);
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

    /// Snapshot of current Agent configurations, global options, and bounded cache statistics.
    #[must_use]
    pub fn snapshot(&self) -> BabelTeleConfigSnapshot {
        BabelTeleConfigSnapshot {
            agents: self.agents_map(),
            options: self.options(),
            cache: self.cache.stats(),
        }
    }

    /// Snapshot-isolated request optimization using an explicit `mode` fixed at request start.
    #[allow(clippy::too_many_arguments)]
    pub async fn optimize_request_with_mode(
        &self,
        adapter: AdapterKind,
        mode: BabelTeleMode,
        raw_bytes: &[u8],
        effective_model: &str,
        rewrite_model: Option<&str>,
        price: Option<(f64, f64)>,
        upstream_target: Option<UpstreamLlmTarget>,
    ) -> RequestOptimizationResult {
        let options = self.options();
        let real_transport: Option<UpstreamCompressorTransport> =
            if self.compressor_override.is_none()
                && options.compression_backend == BabelTeleCompressionBackend::Llm
                && matches!(mode, BabelTeleMode::Direct | BabelTeleMode::Decoder)
            {
                upstream_target
                    .map(|t| UpstreamCompressorTransport::new(t, options.compressor_model.clone()))
            } else {
                None
            };
        let compressor: Option<&dyn CompressorTransport> = match &self.compressor_override {
            Some(mock) => Some(mock.as_ref()),
            None => real_transport
                .as_ref()
                .map(|t| t as &dyn CompressorTransport),
        };
        optimize_request_with_options(
            adapter,
            mode,
            &options,
            raw_bytes,
            effective_model,
            rewrite_model,
            price,
            &self.cache,
            compressor,
        )
        .await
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
        let options = self.options();
        let effective_decoder_model = options
            .decoder_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(model);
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
                effective_decoder_model,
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
                effective_decoder_model,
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
