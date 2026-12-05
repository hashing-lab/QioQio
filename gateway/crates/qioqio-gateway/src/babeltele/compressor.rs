//! LLM-driven BabelTele (BT-Core) semantic compressor with fail-closed Hard Anchor verification
//! and strict timeout/error fallback.
//!
//! Only processes eligible long, uncached historical natural-language prose segments above the
//! configured threshold (`llm_min_segment_tokens`, default 2000). Reuses the direct upstream LLM
//! client (`decoder::invoke_direct_llm`) with Reasoning disabled by default.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use qioqio_contract::Usage;

use crate::llm::AdapterKind;

use super::cache::{BabelTeleCache, CacheKeyContext, compute_cache_key, sha256_hex};
use super::compiler::{
    CompileOutcome, CompileResult, HardAnchorAudit, SkipReason, contains_credential,
    detect_user_language, estimate_tokens, is_code_or_structured, looks_like_babeltele,
    verify_hard_anchors,
};
use super::decoder::{
    BoxFuture, DecoderError, DirectLlmRequest, UpstreamLlmTarget, invoke_direct_llm,
    select_preferred_model,
};

pub const LLM_COMPRESSION_PROMPT_VERSION: &str = "bt-llm-v1";
pub const COMPRESSOR_CONFIG_VERSION: &str = "bt-cmp-cfg-v1";
const COMPRESSOR_TIMEOUT: Duration = Duration::from_secs(30);

/// Build the BT-Core compression system prompt grounded in BabelTele Whitepaper.
#[must_use]
pub fn bt_compressor_system_prompt() -> &'static str {
    "# Role: BabelTele Semantic Compiler (BT-Core)\n\
     Task: Convert the user's historical prose into a compact, high-density `#BT` representation for another LLM.\n\
     Rules:\n\
     1. MUST preserve verbatim: ALL constraints, numbers, units, versions, code identifiers, file paths, HTTP methods/codes, negations (`!ban:`, `!=`), chronology, causality (`=>`), branches (`if:`/`else:`), explicit requirements (`only:`, `prio`, `<=`, `>=`), and uncertain facts (`[uncertain]`).\n\
     2. NEVER add new facts, alter requirements, omit critical constraints, turn unknown items into settled facts, or behave like a planning/summary agent.\n\
     3. Output ONLY the raw compressed line(s) starting with `#BT ` — zero preamble, zero explanation, zero Markdown code fences."
}

#[derive(Debug, Clone)]
pub struct CompressorRequest {
    pub adapter: AdapterKind,
    pub model: String,
    pub raw_text: String,
    pub original_tokens_estimate: u64,
}

#[derive(Debug, Clone)]
pub struct CompressorResponse {
    pub compressed_text: String,
    pub usage: Option<Usage>,
    pub duration_ms: u64,
    pub reasoning_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompressorError {
    #[error("compressor unsupported for current provider/route: {0}")]
    Unsupported(String),
    #[error("compressor upstream returned HTTP {0}")]
    UpstreamStatus(u16),
    #[error("compressor request timed out: {0}")]
    Timeout(String),
    #[error("compressor transport error: {0}")]
    Transport(String),
    #[error("compressor response protocol error: {0}")]
    Protocol(String),
}

impl From<DecoderError> for CompressorError {
    fn from(err: DecoderError) -> Self {
        match err {
            DecoderError::Unsupported(s) => Self::Unsupported(s),
            DecoderError::UpstreamStatus(code) => Self::UpstreamStatus(code),
            DecoderError::Transport(s) => {
                if s.contains("timed out") {
                    Self::Timeout(s)
                } else {
                    Self::Transport(s)
                }
            }
            DecoderError::Protocol(s) | DecoderError::IntegrityFailed(s) => Self::Protocol(s),
        }
    }
}

/// Pluggable LLM Compressor transport abstraction (real direct upstream vs mock in tests).
pub trait CompressorTransport: Send + Sync {
    fn compress<'a>(
        &'a self,
        req: CompressorRequest,
    ) -> BoxFuture<'a, Result<CompressorResponse, CompressorError>>;
}

/// Direct upstream LLM Compressor reusing `decoder::invoke_direct_llm`.
pub struct UpstreamCompressorTransport {
    target: UpstreamLlmTarget,
    configured_model: Option<String>,
}

impl UpstreamCompressorTransport {
    #[must_use]
    pub fn new(target: UpstreamLlmTarget, configured_model: Option<String>) -> Self {
        Self {
            target,
            configured_model,
        }
    }
}

impl CompressorTransport for UpstreamCompressorTransport {
    fn compress<'a>(
        &'a self,
        req: CompressorRequest,
    ) -> BoxFuture<'a, Result<CompressorResponse, CompressorError>> {
        Box::pin(async move {
            let model = select_preferred_model(
                &req.model,
                self.configured_model.as_deref(),
                self.target.fallback_non_reasoning_model.as_deref(),
            );
            let bounded_max = (req.original_tokens_estimate / 2)
                .saturating_add(256)
                .clamp(256, 2048);
            let res = invoke_direct_llm(
                &self.target,
                DirectLlmRequest {
                    adapter: req.adapter,
                    model,
                    system_instruction: bt_compressor_system_prompt().to_string(),
                    user_text: req.raw_text,
                    max_tokens: bounded_max,
                    timeout: COMPRESSOR_TIMEOUT,
                },
            )
            .await
            .map_err(CompressorError::from)?;
            Ok(CompressorResponse {
                compressed_text: res.text,
                usage: res.usage,
                duration_ms: res.duration_ms,
                reasoning_status: res.reasoning_status,
            })
        })
    }
}

/// Deterministic mock LLM Compressor transport for unit & integration tests (zero network).
#[derive(Debug, Clone)]
pub struct MockCompressorTransport {
    pub outcome: Result<(String, Option<Usage>, u64, String), CompressorError>,
    calls: Arc<AtomicUsize>,
}

impl MockCompressorTransport {
    #[must_use]
    pub fn ok(
        compressed_text: impl Into<String>,
        tokens_in: u64,
        tokens_out: u64,
        duration_ms: u64,
    ) -> Self {
        Self {
            outcome: Ok((
                compressed_text.into(),
                Some(Usage::counts(
                    tokens_in,
                    tokens_out,
                    0,
                    qioqio_contract::UsageQuality::Upstream,
                )),
                duration_ms,
                "disabled_param".to_string(),
            )),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[must_use]
    pub fn with_reasoning_status(mut self, status: impl Into<String>) -> Self {
        if let Ok((_, _, _, ref mut rs)) = self.outcome {
            *rs = status.into();
        }
        self
    }

    #[must_use]
    pub fn fail(err: CompressorError) -> Self {
        Self {
            outcome: Err(err),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[must_use]
    pub fn timeout() -> Self {
        Self::fail(CompressorError::Timeout("mock compressor timed out".into()))
    }

    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CompressorTransport for MockCompressorTransport {
    fn compress<'a>(
        &'a self,
        _req: CompressorRequest,
    ) -> BoxFuture<'a, Result<CompressorResponse, CompressorError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let outcome = self.outcome.clone();
        Box::pin(async move {
            let (compressed_text, usage, duration_ms, reasoning_status) = outcome?;
            Ok(CompressorResponse {
                compressed_text,
                usage,
                duration_ms,
                reasoning_status,
            })
        })
    }
}

/// Detailed outcome of compiling one segment via the LLM Compressor backend.
#[derive(Debug, Clone)]
pub struct LlmSegmentOutcome {
    pub compile: CompileResult,
    pub cache_hit: bool,
    pub cache_miss: bool,
    pub compressor_executed: bool,
    pub compressor_status: &'static str,
    pub reasoning_status: Option<String>,
    pub usage: Option<Usage>,
    pub duration_ms: Option<u64>,
}

fn normalize_llm_bt_output(raw_llm: &str) -> Option<String> {
    let trimmed = raw_llm.trim();
    if trimmed.is_empty() || trimmed.contains("```") {
        return None;
    }
    let normalized = if trimmed.starts_with("#BT ") || trimmed == "#BT" {
        trimmed.to_string()
    } else if let Some(rest) = trimmed.strip_prefix("#BT") {
        format!("#BT {}", rest.trim_start())
    } else {
        format!("#BT {trimmed}")
    };
    if normalized.trim().len() <= 4 {
        return None;
    }
    Some(normalized)
}

/// Compile a single eligible text segment using an LLM Compressor with strict safety,
/// threshold, cache, Hard Anchor Lock, and error/timeout fallbacks.
#[allow(clippy::too_many_arguments)]
pub async fn llm_compile_segment(
    raw: &str,
    adapter: AdapterKind,
    compressor_model: &str,
    reader_compat: &str,
    min_segment_tokens: u64,
    cache: &BabelTeleCache,
    transport: &dyn CompressorTransport,
) -> LlmSegmentOutcome {
    let trimmed = raw.trim();
    let user_language = detect_user_language(trimmed);
    let original_tokens = estimate_tokens(raw);

    let pass_audit = HardAnchorAudit {
        passed: true,
        total_anchors: 0,
        preserved_anchors: 0,
        missing_anchors: Vec::new(),
        negation_preserved: true,
        condition_preserved: true,
    };

    let skip = |reason: SkipReason, status: &'static str| LlmSegmentOutcome {
        compile: CompileResult {
            text: raw.to_string(),
            outcome: CompileOutcome::Skipped(reason),
            original_tokens,
            output_tokens: original_tokens,
            audit: pass_audit.clone(),
            user_language,
        },
        cache_hit: false,
        cache_miss: false,
        compressor_executed: false,
        compressor_status: status,
        reasoning_status: None,
        usage: None,
        duration_ms: None,
    };

    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.chars().count() < 12 {
        return skip(SkipReason::EmptyOrTrivial, "skipped");
    }
    if looks_like_babeltele(trimmed) {
        return skip(SkipReason::AlreadyBabelTele, "skipped");
    }
    if contains_credential(trimmed) {
        return skip(SkipReason::CredentialDetected, "skipped");
    }
    if is_code_or_structured(trimmed) {
        return skip(SkipReason::CodeOrSource, "skipped");
    }
    if original_tokens < min_segment_tokens {
        return skip(SkipReason::BelowLlmThreshold, "skipped");
    }

    let content_hash = sha256_hex(raw);
    let ctx = CacheKeyContext::for_llm(
        LLM_COMPRESSION_PROMPT_VERSION,
        compressor_model,
        COMPRESSOR_CONFIG_VERSION,
        "reasoning_off",
        reader_compat,
    );
    let key = compute_cache_key(&content_hash, &ctx);

    if let Some(cached) = cache.get(&key) {
        return LlmSegmentOutcome {
            compile: cached,
            cache_hit: true,
            cache_miss: false,
            compressor_executed: false,
            compressor_status: "cache_hit",
            reasoning_status: None,
            usage: None,
            duration_ms: Some(0),
        };
    }

    let resp = match transport
        .compress(CompressorRequest {
            adapter,
            model: compressor_model.to_string(),
            raw_text: trimmed.to_string(),
            original_tokens_estimate: original_tokens,
        })
        .await
    {
        Ok(r) => r,
        Err(CompressorError::Timeout(_)) => {
            return LlmSegmentOutcome {
                compile: CompileResult {
                    text: raw.to_string(),
                    outcome: CompileOutcome::Skipped(SkipReason::CompressorTimeout),
                    original_tokens,
                    output_tokens: original_tokens,
                    audit: pass_audit,
                    user_language,
                },
                cache_hit: false,
                cache_miss: true,
                compressor_executed: true,
                compressor_status: "timeout_fallback",
                reasoning_status: None,
                usage: None,
                duration_ms: None,
            };
        }
        Err(_) => {
            return LlmSegmentOutcome {
                compile: CompileResult {
                    text: raw.to_string(),
                    outcome: CompileOutcome::Skipped(SkipReason::CompressorFailed),
                    original_tokens,
                    output_tokens: original_tokens,
                    audit: pass_audit,
                    user_language,
                },
                cache_hit: false,
                cache_miss: true,
                compressor_executed: true,
                compressor_status: "error_fallback",
                reasoning_status: None,
                usage: None,
                duration_ms: None,
            };
        }
    };

    let Some(candidate) = normalize_llm_bt_output(&resp.compressed_text) else {
        return LlmSegmentOutcome {
            compile: CompileResult {
                text: raw.to_string(),
                outcome: CompileOutcome::Skipped(SkipReason::CompressorFailed),
                original_tokens,
                output_tokens: original_tokens,
                audit: pass_audit,
                user_language,
            },
            cache_hit: false,
            cache_miss: true,
            compressor_executed: true,
            compressor_status: "invalid_output_fallback",
            reasoning_status: Some(resp.reasoning_status),
            usage: resp.usage,
            duration_ms: Some(resp.duration_ms),
        };
    };

    let audit = verify_hard_anchors(trimmed, &candidate);
    if !audit.passed {
        let compiled = CompileResult {
            text: raw.to_string(),
            outcome: CompileOutcome::FallbackHardAnchor,
            original_tokens,
            output_tokens: original_tokens,
            audit,
            user_language,
        };
        cache.insert(key, compiled.clone());
        return LlmSegmentOutcome {
            compile: compiled,
            cache_hit: false,
            cache_miss: true,
            compressor_executed: true,
            compressor_status: "anchor_fallback",
            reasoning_status: Some(resp.reasoning_status),
            usage: resp.usage,
            duration_ms: Some(resp.duration_ms),
        };
    }

    let output_tokens = estimate_tokens(&candidate);
    if output_tokens >= original_tokens {
        let compiled = CompileResult {
            text: raw.to_string(),
            outcome: CompileOutcome::Skipped(SkipReason::NoSavings),
            original_tokens,
            output_tokens: original_tokens,
            audit,
            user_language,
        };
        cache.insert(key, compiled.clone());
        return LlmSegmentOutcome {
            compile: compiled,
            cache_hit: false,
            cache_miss: true,
            compressor_executed: true,
            compressor_status: "no_savings_fallback",
            reasoning_status: Some(resp.reasoning_status),
            usage: resp.usage,
            duration_ms: Some(resp.duration_ms),
        };
    }

    let compiled = CompileResult {
        text: candidate,
        outcome: CompileOutcome::Compressed,
        original_tokens,
        output_tokens,
        audit,
        user_language,
    };
    cache.insert(key, compiled.clone());
    LlmSegmentOutcome {
        compile: compiled,
        cache_hit: false,
        cache_miss: true,
        compressor_executed: true,
        compressor_status: "executed",
        reasoning_status: Some(resp.reasoning_status),
        usage: resp.usage,
        duration_ms: Some(resp.duration_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn llm_compressor_succeeds_caches_and_preserves_hard_anchors() {
        let cache = BabelTeleCache::default();
        let src = "我们前面确认了 src/lib.rs 中的 `should_retry()`：仅允许 GET 与 HEAD，禁止 POST，超时 500ms 封顶 30s。";
        let mock = MockCompressorTransport::ok(
            "#BT @file=src/lib.rs | should_retry() only:GET|HEAD | !ban:POST | backoff=500ms<=30s",
            120,
            24,
            45,
        );

        let res1 = llm_compile_segment(
            src,
            AdapterKind::AnthropicMessages,
            "deepseek-v4.1-flash",
            "anthropic_messages:deepseek-v4.1-flash",
            10,
            &cache,
            &mock,
        )
        .await;
        assert_eq!(res1.compile.outcome, CompileOutcome::Compressed);
        assert!(res1.compressor_executed);
        assert_eq!(res1.compressor_status, "executed");
        assert_eq!(res1.reasoning_status.as_deref(), Some("disabled_param"));
        assert_eq!(mock.call_count(), 1);

        // Second call with identical text and context hits cache without calling transport again.
        let res2 = llm_compile_segment(
            src,
            AdapterKind::AnthropicMessages,
            "deepseek-v4.1-flash",
            "anthropic_messages:deepseek-v4.1-flash",
            10,
            &cache,
            &mock,
        )
        .await;
        assert!(res2.cache_hit);
        assert!(!res2.compressor_executed);
        assert_eq!(mock.call_count(), 1);
    }

    #[tokio::test]
    async fn llm_compressor_falls_back_on_error_timeout_threshold_and_anchor_loss() {
        let cache = BabelTeleCache::default();
        let src = "请在 src/lib.rs 保持 `retry_delay_ms()` 上限 30s，禁止抖动 jitter，仅允许 GET。";

        // Below threshold -> skipped cleanly with 0 transport calls.
        let mock_ok = MockCompressorTransport::ok(
            "#BT src/lib.rs retry_delay_ms() <=30s !ban:jitter only:GET",
            80,
            15,
            10,
        );
        let below = llm_compile_segment(
            src,
            AdapterKind::AnthropicMessages,
            "m",
            "anthropic_messages:m",
            2000,
            &cache,
            &mock_ok,
        )
        .await;
        assert_eq!(
            below.compile.outcome,
            CompileOutcome::Skipped(SkipReason::BelowLlmThreshold)
        );
        assert_eq!(mock_ok.call_count(), 0);

        // Hard anchor drop -> falls back to exact original text.
        let bad_anchor = MockCompressorTransport::ok("#BT 放宽限制并允许抖动", 80, 12, 10);
        let fallback = llm_compile_segment(
            src,
            AdapterKind::AnthropicMessages,
            "m",
            "anthropic_messages:m",
            10,
            &cache,
            &bad_anchor,
        )
        .await;
        assert_eq!(fallback.compile.outcome, CompileOutcome::FallbackHardAnchor);
        assert_eq!(fallback.compile.text, src);

        // HTTP error fallback -> original text.
        let err_tx = MockCompressorTransport::fail(CompressorError::UpstreamStatus(503));
        let err_res = llm_compile_segment(
            &format!("{src} [err_variant]"),
            AdapterKind::AnthropicMessages,
            "m",
            "anthropic_messages:m",
            10,
            &cache,
            &err_tx,
        )
        .await;
        assert_eq!(
            err_res.compile.outcome,
            CompileOutcome::Skipped(SkipReason::CompressorFailed)
        );
        assert_eq!(err_res.compressor_status, "error_fallback");

        // Timeout fallback -> original text.
        let to_tx = MockCompressorTransport::timeout();
        let to_res = llm_compile_segment(
            &format!("{src} [timeout_variant]"),
            AdapterKind::AnthropicMessages,
            "m",
            "anthropic_messages:m",
            10,
            &cache,
            &to_tx,
        )
        .await;
        assert_eq!(
            to_res.compile.outcome,
            CompileOutcome::Skipped(SkipReason::CompressorTimeout)
        );
        assert_eq!(to_res.compressor_status, "timeout_fallback");

        // Suspected code (tilde fence + minified single-line JS/SQL) must never invoke LLM Compressor.
        let never_call = MockCompressorTransport::ok("#BT bad", 10, 5, 5);
        for snippet in [
            "~~~rust\nfn x() { println!(\"ok\"); }\n~~~",
            "帮看下：function min(a,b){return a<b?a:b;}",
            "SELECT id,name FROM users WHERE active=1;",
        ] {
            let skipped = llm_compile_segment(
                snippet,
                AdapterKind::AnthropicMessages,
                "m",
                "anthropic_messages:m",
                10,
                &cache,
                &never_call,
            )
            .await;
            assert_eq!(
                skipped.compile.outcome,
                CompileOutcome::Skipped(SkipReason::CodeOrSource),
                "{snippet}"
            );
            assert_eq!(skipped.compile.text, snippet);
        }
        assert_eq!(never_call.call_count(), 0);
    }
}
