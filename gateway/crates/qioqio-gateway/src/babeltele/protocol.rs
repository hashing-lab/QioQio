//! Protocol-aware request transformation and Mode B response decoding/reconstruction
//! for `AnthropicMessages`, `OpenAiChat` (`openai_compat`), and `OpenAiResponses`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use qioqio_contract::{
    BabelTeleCompressionBackend, BabelTeleMetrics, BabelTeleMode, BabelTeleOptions, Usage,
    UsageQuality,
};
use serde_json::Value;

use crate::llm::{AdapterKind, UsageAccumulator};
use crate::sse::{DEFAULT_MAX_EVENT_BYTES, SseDecoder};

use super::cache::{BabelTeleCache, CacheKeyContext, compute_cache_key, sha256_hex};
use super::compiler::{
    CompileOutcome, SkipReason, UserLanguage, compile_segment, detect_user_language,
    estimate_tokens, mode_a_instruction, mode_b_instruction,
};
use super::compressor::{CompressorTransport, LlmSegmentOutcome, llm_compile_segment};
use super::decoder::{
    DecoderError, DecoderRequest, DecoderTransport, protect_code_blocks, restore_code_blocks,
    should_skip_decode,
};

/// Result of inspecting and optionally transforming an LLM JSON request body.
#[derive(Debug, Clone)]
pub struct RequestOptimizationResult {
    /// Modified request body bytes (only `Some` when request is actually altered for upstream).
    pub modified_body: Option<Vec<u8>>,
    /// Metadata-only telemetry attached to `FlowRecord` / `RequestLog`.
    pub metrics: BabelTeleMetrics,
    /// Detected language of the latest user turn (used by Mode B Decoder).
    pub user_language: UserLanguage,
    /// Whether Mode B response decoding should run on a successful 2xx response.
    pub decoder_eligible: bool,
}

/// Outcome of Mode B response handling (after buffering upstream response).
#[derive(Debug)]
pub enum ModeBResponseOutcome {
    /// Decoded via LLM Decoder and reconstructed in native API format.
    Decoded {
        body: Vec<u8>,
        metrics: BabelTeleMetrics,
        main_usage: Option<Usage>,
        decoder_usage: Option<Usage>,
    },
    /// Safely skipped (non-BabelTele, tool use, structured JSON, pure code, etc.); replays exact bytes.
    Skipped {
        body: Vec<u8>,
        metrics: BabelTeleMetrics,
        main_usage: Option<Usage>,
    },
    /// Decoder failed or was unsupported; caller MUST NOT leak raw `#BT` silently.
    Failed {
        error: DecoderError,
        metrics: BabelTeleMetrics,
        main_usage: Option<Usage>,
    },
}

struct StatsAcc {
    compressed_segments: u32,
    skipped_segments: u32,
    skip_reasons: BTreeSet<&'static str>,
    original_tokens: u64,
    compressed_tokens: u64,
    cache_hits: u32,
    cache_misses: u32,
    anchors_total: u32,
    anchors_preserved: u32,
    anchor_fallback_count: u32,
    compressed_item_indices: BTreeSet<usize>,
    compressor_executed: bool,
    compressor_calls: u32,
    saw_cmp_executed: bool,
    saw_cmp_cache_hit: bool,
    last_cmp_status: Option<&'static str>,
    compressor_tokens_in: u64,
    compressor_tokens_out: u64,
    has_compressor_usage: bool,
    compressor_usage_quality: Option<UsageQuality>,
    compressor_duration_ms: u64,
    has_compressor_duration: bool,
    compressor_cost_estimate: f64,
    has_compressor_cost: bool,
    compressor_reasoning_status: Option<String>,
}

impl StatsAcc {
    fn new() -> Self {
        Self {
            compressed_segments: 0,
            skipped_segments: 0,
            skip_reasons: BTreeSet::new(),
            original_tokens: 0,
            compressed_tokens: 0,
            cache_hits: 0,
            cache_misses: 0,
            anchors_total: 0,
            anchors_preserved: 0,
            anchor_fallback_count: 0,
            compressed_item_indices: BTreeSet::new(),
            compressor_executed: false,
            compressor_calls: 0,
            saw_cmp_executed: false,
            saw_cmp_cache_hit: false,
            last_cmp_status: None,
            compressor_tokens_in: 0,
            compressor_tokens_out: 0,
            has_compressor_usage: false,
            compressor_usage_quality: None,
            compressor_duration_ms: 0,
            has_compressor_duration: false,
            compressor_cost_estimate: 0.0,
            has_compressor_cost: false,
            compressor_reasoning_status: None,
        }
    }

    fn record_skip(&mut self, reason: SkipReason) {
        self.skipped_segments = self.skipped_segments.saturating_add(1);
        self.skip_reasons.insert(reason.code());
    }

    fn record_llm_outcome(&mut self, outcome: &LlmSegmentOutcome, price: Option<(f64, f64)>) {
        if outcome.cache_hit {
            self.cache_hits = self.cache_hits.saturating_add(1);
            self.saw_cmp_cache_hit = true;
        } else if outcome.cache_miss {
            self.cache_misses = self.cache_misses.saturating_add(1);
        }
        if outcome.compressor_executed {
            self.compressor_executed = true;
            self.compressor_calls = self.compressor_calls.saturating_add(1);
        }
        match outcome.compressor_status {
            "executed" => self.saw_cmp_executed = true,
            "cache_hit" => self.saw_cmp_cache_hit = true,
            "skipped" => {}
            other => self.last_cmp_status = Some(other),
        }
        if let Some(ref rs) = outcome.reasoning_status {
            merge_reasoning_status(&mut self.compressor_reasoning_status, rs);
        }
        if let Some(d) = outcome.duration_ms
            && outcome.compressor_executed
        {
            self.has_compressor_duration = true;
            self.compressor_duration_ms = self.compressor_duration_ms.saturating_add(d);
        }
        if let Some(ref u) = outcome.usage {
            self.has_compressor_usage = true;
            self.compressor_tokens_in = self.compressor_tokens_in.saturating_add(u.tokens_in);
            self.compressor_tokens_out = self.compressor_tokens_out.saturating_add(u.tokens_out);
            self.compressor_usage_quality =
                Some(match (self.compressor_usage_quality, u.quality) {
                    (Some(UsageQuality::Upstream), _) | (_, UsageQuality::Upstream) => {
                        UsageQuality::Upstream
                    }
                    (None | Some(UsageQuality::Estimated), UsageQuality::Estimated) => {
                        UsageQuality::Estimated
                    }
                });
            if let Some(c) = compute_usage_cost(u, price) {
                self.has_compressor_cost = true;
                self.compressor_cost_estimate += c;
            }
        }
    }

    fn final_compressor_status(
        &self,
        backend: BabelTeleCompressionBackend,
        mode: BabelTeleMode,
        compressor_available: bool,
    ) -> String {
        if backend == BabelTeleCompressionBackend::Deterministic {
            return "not_applicable".to_string();
        }
        match mode {
            BabelTeleMode::Off => "not_applicable".to_string(),
            BabelTeleMode::Observe => "skipped_observe".to_string(),
            BabelTeleMode::Direct | BabelTeleMode::Decoder => {
                if !compressor_available && !self.compressor_executed && !self.saw_cmp_cache_hit {
                    "unsupported".to_string()
                } else if self.saw_cmp_executed {
                    "executed".to_string()
                } else if let Some(st) = self.last_cmp_status {
                    st.to_string()
                } else if self.saw_cmp_cache_hit {
                    "cache_hit".to_string()
                } else {
                    "skipped".to_string()
                }
            }
        }
    }
}

fn merge_reasoning_status(slot: &mut Option<String>, candidate: &str) {
    fn rank(s: &str) -> u8 {
        match s {
            "ignored_still_thinking" => 4,
            "unsupported_fallback_default" => 3,
            "disabled_param" => 2,
            "non_reasoning_model" => 1,
            _ => 0,
        }
    }
    let replace = match slot.as_deref() {
        None => true,
        Some(prev) => rank(candidate) >= rank(prev),
    };
    if replace && !candidate.is_empty() {
        *slot = Some(candidate.to_string());
    }
}

fn compute_usage_cost(usage: &Usage, price: Option<(f64, f64)>) -> Option<f64> {
    let (pin, pout) = price?;
    if pin <= 0.0 && pout <= 0.0 {
        return None;
    }
    let non_cached = usage.tokens_in.saturating_sub(usage.cached) as f64;
    Some(
        (non_cached * pin + (usage.cached as f64) * pin * 0.1 + (usage.tokens_out as f64) * pout)
            / 1_000_000.0,
    )
}

/// Deterministic sync entrypoint for request inspection / optimization (defaults to deterministic backend).
///
/// Original `raw_bytes` and local session history are NEVER mutated.
pub fn optimize_request(
    adapter: AdapterKind,
    mode: BabelTeleMode,
    raw_bytes: &[u8],
    effective_model: &str,
    rewrite_model: Option<&str>,
    cache: &BabelTeleCache,
) -> RequestOptimizationResult {
    let options = BabelTeleOptions::default();
    let started = Instant::now();
    if mode == BabelTeleMode::Off || adapter == AdapterKind::Gemini {
        return off_result(mode);
    }
    let Some(mut working_root) = parse_object_root(raw_bytes) else {
        return skipped_result(
            mode,
            options.compression_backend,
            "skipped",
            SkipReason::CodeOrSource,
            started,
        );
    };
    let mut stats = StatsAcc::new();
    let structured_output = inspect_top_level(adapter, &working_root, &mut stats);
    let reader_compat = format!("{}:{}", adapter.name(), effective_model);
    let cache_ctx = CacheKeyContext::current(&reader_compat);

    let apply_mutation = matches!(mode, BabelTeleMode::Direct | BabelTeleMode::Decoder);
    let (user_language, latest_user_idx, cache_until, system_has_cache) = match adapter {
        AdapterKind::AnthropicMessages | AdapterKind::OpenAiChat => process_messages_deterministic(
            &mut working_root,
            "messages",
            apply_mutation,
            &cache_ctx,
            cache,
            &mut stats,
        ),
        AdapterKind::OpenAiResponses => {
            if let Some(s) = working_root.get("input").and_then(|v| v.as_str()) {
                stats.record_skip(SkipReason::LatestUserTurn);
                (detect_user_language(s), None, None, false)
            } else {
                process_messages_deterministic(
                    &mut working_root,
                    "input",
                    apply_mutation,
                    &cache_ctx,
                    cache,
                    &mut stats,
                )
            }
        }
        AdapterKind::Gemini => (UserLanguage::ZhCn, None, None, false),
    };

    finalize_request_optimization(
        adapter,
        mode,
        &options,
        working_root,
        stats,
        user_language,
        latest_user_idx,
        cache_until,
        system_has_cache,
        structured_output,
        rewrite_model,
        true,
        started,
    )
}

/// Async entrypoint supporting both `Deterministic` rules and optional `LLM` BabelTele Compressor.
///
/// Original `raw_bytes` and local session history are NEVER mutated.
#[allow(clippy::too_many_arguments)]
pub async fn optimize_request_with_options(
    adapter: AdapterKind,
    mode: BabelTeleMode,
    options: &BabelTeleOptions,
    raw_bytes: &[u8],
    effective_model: &str,
    rewrite_model: Option<&str>,
    price: Option<(f64, f64)>,
    cache: &BabelTeleCache,
    compressor: Option<&dyn CompressorTransport>,
) -> RequestOptimizationResult {
    let started = Instant::now();
    if mode == BabelTeleMode::Off || adapter == AdapterKind::Gemini {
        return off_result(mode);
    }
    let Some(mut working_root) = parse_object_root(raw_bytes) else {
        return skipped_result(
            mode,
            options.compression_backend,
            "skipped",
            SkipReason::CodeOrSource,
            started,
        );
    };
    let mut stats = StatsAcc::new();
    let structured_output = inspect_top_level(adapter, &working_root, &mut stats);
    let reader_compat = format!("{}:{}", adapter.name(), effective_model);

    let use_llm = options.compression_backend == BabelTeleCompressionBackend::Llm
        && mode != BabelTeleMode::Observe;
    let apply_mutation = matches!(mode, BabelTeleMode::Direct | BabelTeleMode::Decoder);

    let (user_language, latest_user_idx, cache_until, system_has_cache) = if use_llm {
        let compressor_model = options
            .compressor_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| rewrite_model.unwrap_or(effective_model));
        let min_tokens = options.llm_min_segment_tokens.max(1);

        match adapter {
            AdapterKind::AnthropicMessages | AdapterKind::OpenAiChat => {
                process_messages_llm(
                    adapter,
                    &mut working_root,
                    "messages",
                    apply_mutation,
                    compressor_model,
                    &reader_compat,
                    min_tokens,
                    price,
                    cache,
                    compressor,
                    &mut stats,
                )
                .await
            }
            AdapterKind::OpenAiResponses => {
                if let Some(s) = working_root.get("input").and_then(|v| v.as_str()) {
                    stats.record_skip(SkipReason::LatestUserTurn);
                    (detect_user_language(s), None, None, false)
                } else {
                    process_messages_llm(
                        adapter,
                        &mut working_root,
                        "input",
                        apply_mutation,
                        compressor_model,
                        &reader_compat,
                        min_tokens,
                        price,
                        cache,
                        compressor,
                        &mut stats,
                    )
                    .await
                }
            }
            AdapterKind::Gemini => (UserLanguage::ZhCn, None, None, false),
        }
    } else {
        let cache_ctx = CacheKeyContext::current(&reader_compat);
        match adapter {
            AdapterKind::AnthropicMessages | AdapterKind::OpenAiChat => {
                process_messages_deterministic(
                    &mut working_root,
                    "messages",
                    apply_mutation,
                    &cache_ctx,
                    cache,
                    &mut stats,
                )
            }
            AdapterKind::OpenAiResponses => {
                if let Some(s) = working_root.get("input").and_then(|v| v.as_str()) {
                    stats.record_skip(SkipReason::LatestUserTurn);
                    (detect_user_language(s), None, None, false)
                } else {
                    process_messages_deterministic(
                        &mut working_root,
                        "input",
                        apply_mutation,
                        &cache_ctx,
                        cache,
                        &mut stats,
                    )
                }
            }
            AdapterKind::Gemini => (UserLanguage::ZhCn, None, None, false),
        }
    };

    finalize_request_optimization(
        adapter,
        mode,
        options,
        working_root,
        stats,
        user_language,
        latest_user_idx,
        cache_until,
        system_has_cache,
        structured_output,
        rewrite_model,
        compressor.is_some(),
        started,
    )
}

fn off_result(mode: BabelTeleMode) -> RequestOptimizationResult {
    RequestOptimizationResult {
        modified_body: None,
        metrics: BabelTeleMetrics {
            mode,
            effective_mode: "off".to_string(),
            compressor_status: "not_applicable".to_string(),
            decoder_status: "not_applicable".to_string(),
            ..BabelTeleMetrics::default()
        },
        user_language: UserLanguage::ZhCn,
        decoder_eligible: false,
    }
}

fn parse_object_root(raw_bytes: &[u8]) -> Option<Value> {
    let root = serde_json::from_slice::<Value>(raw_bytes).ok()?;
    root.is_object().then_some(root)
}

fn inspect_top_level(adapter: AdapterKind, root: &Value, stats: &mut StatsAcc) -> bool {
    let structured_output = is_structured_output_requested(adapter, root);
    if structured_output {
        stats.record_skip(SkipReason::StructuredOutput);
    }
    if has_protected_top_level_prompt(adapter, root) {
        stats.record_skip(SkipReason::RoleProtected);
    }
    if root
        .get("tools")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| !arr.is_empty())
    {
        stats.record_skip(SkipReason::ToolSchemaOrCall);
    }
    if root.get("thinking").is_some() {
        stats.record_skip(SkipReason::ThinkingProtected);
    }
    structured_output
}

#[allow(clippy::too_many_arguments)]
fn finalize_request_optimization(
    adapter: AdapterKind,
    mode: BabelTeleMode,
    options: &BabelTeleOptions,
    mut working_root: Value,
    mut stats: StatsAcc,
    user_language: UserLanguage,
    latest_user_idx: Option<usize>,
    cache_until: Option<usize>,
    system_has_cache: bool,
    structured_output: bool,
    rewrite_model: Option<&str>,
    compressor_available: bool,
    started: Instant,
) -> RequestOptimizationResult {
    let has_cache_boundary = cache_until.is_some() || system_has_cache;

    let (candidate_note, note_tokens) = if stats.compressed_segments > 0 {
        let note = if mode == BabelTeleMode::Decoder && !structured_output {
            mode_b_instruction(user_language)
        } else {
            mode_a_instruction(user_language)
        };
        let n_tok = estimate_tokens(&note);
        (Some(note), n_tok)
    } else {
        (None, 0)
    };

    let net_saved_tokens: i64 = if stats.compressed_segments > 0 {
        (stats.original_tokens as i64) - (stats.compressed_tokens as i64) - (note_tokens as i64)
    } else {
        0
    };

    let saved_ratio = if stats.original_tokens > 0 && net_saved_tokens > 0 {
        net_saved_tokens as f64 / stats.original_tokens as f64
    } else {
        0.0
    };

    let (
        modified_body,
        effective_mode,
        applied_compression,
        decoder_eligible,
        decoder_status,
        decoder_reason,
    ) = match mode {
        BabelTeleMode::Off => (
            None,
            "off".to_string(),
            false,
            false,
            "not_applicable".to_string(),
            None,
        ),
        BabelTeleMode::Observe => (
            None,
            "observe".to_string(),
            false,
            false,
            "not_applicable".to_string(),
            None,
        ),
        BabelTeleMode::Direct => {
            if stats.compressed_segments == 0 {
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "not_applicable".to_string(),
                    None,
                )
            } else if net_saved_tokens <= 0 {
                stats.record_skip(SkipReason::InsufficientNetSavings);
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "not_applicable".to_string(),
                    None,
                )
            } else if let Some(ref note) = candidate_note
                && inject_protocol_note(
                    adapter,
                    &mut working_root,
                    note,
                    cache_until,
                    system_has_cache,
                    latest_user_idx,
                    &stats.compressed_item_indices,
                )
            {
                if let Some(target_model) = rewrite_model {
                    adapter.rewrite_model(&mut working_root, target_model);
                }
                let bytes = serde_json::to_vec(&working_root).ok();
                let ok = bytes.is_some();
                (
                    bytes,
                    if ok { "direct" } else { "skipped" }.to_string(),
                    ok,
                    false,
                    "not_applicable".to_string(),
                    None,
                )
            } else {
                stats.record_skip(SkipReason::NoSafeNoteSlot);
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "not_applicable".to_string(),
                    None,
                )
            }
        }
        BabelTeleMode::Decoder => {
            if structured_output {
                if stats.compressed_segments > 0
                    && net_saved_tokens > 0
                    && let Some(ref note) = candidate_note
                    && inject_protocol_note(
                        adapter,
                        &mut working_root,
                        note,
                        cache_until,
                        system_has_cache,
                        latest_user_idx,
                        &stats.compressed_item_indices,
                    )
                {
                    if let Some(target_model) = rewrite_model {
                        adapter.rewrite_model(&mut working_root, target_model);
                    }
                    let bytes = serde_json::to_vec(&working_root).ok();
                    let ok = bytes.is_some();
                    (
                        bytes,
                        if ok { "direct" } else { "skipped" }.to_string(),
                        ok,
                        false,
                        "skipped".to_string(),
                        Some("structured_output".to_string()),
                    )
                } else {
                    if stats.compressed_segments > 0 && net_saved_tokens <= 0 {
                        stats.record_skip(SkipReason::InsufficientNetSavings);
                    }
                    (
                        None,
                        "skipped".to_string(),
                        false,
                        false,
                        "skipped".to_string(),
                        Some("structured_output".to_string()),
                    )
                }
            } else if stats.compressed_segments == 0 {
                let reason = if has_cache_boundary {
                    "cache_boundary"
                } else {
                    "no_effective_compression"
                };
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "skipped".to_string(),
                    Some(reason.to_string()),
                )
            } else if net_saved_tokens <= 0 {
                stats.record_skip(SkipReason::InsufficientNetSavings);
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "skipped".to_string(),
                    Some("insufficient_net_savings".to_string()),
                )
            } else if let Some(ref note) = candidate_note
                && inject_protocol_note(
                    adapter,
                    &mut working_root,
                    note,
                    cache_until,
                    system_has_cache,
                    latest_user_idx,
                    &stats.compressed_item_indices,
                )
            {
                if let Some(target_model) = rewrite_model {
                    adapter.rewrite_model(&mut working_root, target_model);
                }
                let bytes = serde_json::to_vec(&working_root).ok();
                let ok = bytes.is_some();
                (
                    bytes,
                    if ok { "decoder" } else { "skipped" }.to_string(),
                    ok,
                    ok,
                    if ok { "pending" } else { "skipped" }.to_string(),
                    if ok {
                        None
                    } else {
                        Some("serialize_failed".to_string())
                    },
                )
            } else {
                stats.record_skip(SkipReason::NoSafeNoteSlot);
                (
                    None,
                    "skipped".to_string(),
                    false,
                    false,
                    "skipped".to_string(),
                    Some("no_safe_note_slot".to_string()),
                )
            }
        }
    };

    let compile_duration_ms = started.elapsed().as_millis() as u64;
    let compressor_status =
        stats.final_compressor_status(options.compression_backend, mode, compressor_available);
    let metrics = BabelTeleMetrics {
        mode,
        compression_backend: options.compression_backend,
        effective_mode,
        compressed: applied_compression,
        compressed_segments: stats.compressed_segments,
        skipped_segments: stats.skipped_segments,
        skip_reasons: stats.skip_reasons.into_iter().map(str::to_string).collect(),
        original_estimated_tokens: stats.original_tokens,
        compressed_estimated_tokens: stats.compressed_tokens,
        protocol_note_estimated_tokens: note_tokens,
        net_estimated_saved_tokens: net_saved_tokens,
        saved_ratio,
        compile_duration_ms,
        cache_hits: stats.cache_hits,
        cache_misses: stats.cache_misses,
        anchors_total: stats.anchors_total,
        anchors_preserved: stats.anchors_preserved,
        anchor_fallback_count: stats.anchor_fallback_count,
        compressor_executed: stats.compressor_executed,
        compressor_calls: stats.compressor_calls,
        compressor_status,
        compressor_reasoning_status: stats.compressor_reasoning_status,
        compressor_tokens_in: stats
            .has_compressor_usage
            .then_some(stats.compressor_tokens_in),
        compressor_tokens_out: stats
            .has_compressor_usage
            .then_some(stats.compressor_tokens_out),
        compressor_usage_quality: stats.compressor_usage_quality,
        compressor_duration_ms: stats
            .has_compressor_duration
            .then_some(stats.compressor_duration_ms),
        compressor_cost_estimate: stats
            .has_compressor_cost
            .then_some(stats.compressor_cost_estimate),
        decoder_executed: false,
        decoder_status,
        decoder_reason,
        decoder_reasoning_status: None,
        decoder_tokens_in: None,
        decoder_tokens_out: None,
        decoder_usage_quality: None,
        decoder_duration_ms: None,
        decoder_cost_estimate: None,
    };

    RequestOptimizationResult {
        modified_body,
        metrics,
        user_language,
        decoder_eligible,
    }
}

fn skipped_result(
    mode: BabelTeleMode,
    compression_backend: BabelTeleCompressionBackend,
    effective_mode: &str,
    reason: SkipReason,
    started: Instant,
) -> RequestOptimizationResult {
    RequestOptimizationResult {
        modified_body: None,
        metrics: BabelTeleMetrics {
            mode,
            compression_backend,
            effective_mode: effective_mode.to_string(),
            skipped_segments: 1,
            skip_reasons: vec![reason.code().to_string()],
            compile_duration_ms: started.elapsed().as_millis() as u64,
            compressor_status: "not_applicable".to_string(),
            decoder_status: "not_applicable".to_string(),
            ..BabelTeleMetrics::default()
        },
        user_language: UserLanguage::ZhCn,
        decoder_eligible: false,
    }
}

fn is_structured_output_requested(adapter: AdapterKind, root: &Value) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => {
            root.get("output_config")
                .and_then(|v| v.get("format"))
                .is_some()
                || root
                    .get("response_format")
                    .and_then(|v| v.get("type"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| t == "json_object" || t == "json_schema")
        }
        AdapterKind::OpenAiChat => root
            .get("response_format")
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .is_some_and(|t| t == "json_object" || t == "json_schema"),
        AdapterKind::OpenAiResponses => root
            .get("text")
            .and_then(|v| v.get("format"))
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .is_some_and(|t| t == "json_object" || t == "json_schema"),
        AdapterKind::Gemini => false,
    }
}

fn has_protected_top_level_prompt(adapter: AdapterKind, root: &Value) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => root.get("system").is_some_and(|v| !v.is_null()),
        AdapterKind::OpenAiResponses => root.get("instructions").is_some_and(|v| !v.is_null()),
        AdapterKind::OpenAiChat | AdapterKind::Gemini => false,
    }
}

fn value_has_cache_control(val: &Value) -> bool {
    if val.get("cache_control").is_some_and(|v| !v.is_null()) {
        return true;
    }
    if let Some(arr) = val.get("content").and_then(|v| v.as_array()) {
        return arr
            .iter()
            .any(|block| block.get("cache_control").is_some_and(|v| !v.is_null()));
    }
    false
}

fn extract_plain_text_from_message(msg: &Value) -> String {
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| {
                matches!(
                    b.get("type").and_then(|v| v.as_str()),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn item_contains_tool_or_thinking_or_cached(item: &Value) -> bool {
    if value_has_cache_control(item) {
        return true;
    }
    let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("");
    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if role == "tool"
        || matches!(
            item_type,
            "function_call" | "function_call_output" | "tool_call" | "tool_result" | "reasoning"
        )
        || item
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
        || item.get("function_call").is_some()
    {
        return true;
    }
    if let Some(arr) = item.get("content").and_then(|v| v.as_array()) {
        return arr.iter().any(|b| {
            matches!(
                b.get("type").and_then(|t| t.as_str()),
                Some(
                    "tool_use"
                        | "server_tool_use"
                        | "tool_result"
                        | "thinking"
                        | "redacted_thinking"
                )
            ) || b.get("cache_control").is_some_and(|v| !v.is_null())
        });
    }
    false
}

fn scan_array_boundaries(
    root: &Value,
    items: &[Value],
) -> (
    UserLanguage,
    Option<usize>,
    Option<usize>,
    Option<usize>,
    bool,
) {
    let system_has_cache = root
        .get("system")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .any(|b| b.get("cache_control").is_some_and(|c| !c.is_null()))
        });

    let latest_role_user_idx = items
        .iter()
        .rposition(|item| item.get("role").and_then(|r| r.as_str()) == Some("user"));
    let latest_plain_user_idx = items.iter().rposition(|item| {
        item.get("role").and_then(|r| r.as_str()) == Some("user")
            && !item_contains_tool_or_thinking_or_cached(item)
            && !extract_plain_text_from_message(item).trim().is_empty()
    });
    let latest_user_idx = latest_role_user_idx.or(latest_plain_user_idx);

    let user_language = latest_plain_user_idx
        .or(latest_role_user_idx)
        .map(|idx| detect_user_language(&extract_plain_text_from_message(&items[idx])))
        .unwrap_or(UserLanguage::ZhCn);

    let cache_until = items.iter().rposition(value_has_cache_control);

    (
        user_language,
        latest_user_idx,
        latest_plain_user_idx,
        cache_until,
        system_has_cache,
    )
}

fn check_pre_segment_skip(
    idx: usize,
    item: &Value,
    latest_role_user_idx: Option<usize>,
    latest_plain_user_idx: Option<usize>,
    cache_until: Option<usize>,
) -> Option<SkipReason> {
    if Some(idx) == latest_role_user_idx || Some(idx) == latest_plain_user_idx {
        return Some(SkipReason::LatestUserTurn);
    }
    if let Some(bound) = cache_until
        && idx <= bound
    {
        return Some(SkipReason::CacheBoundary);
    }
    let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("");
    let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if matches!(role, "system" | "developer") {
        return Some(SkipReason::RoleProtected);
    }
    if role == "tool" || matches!(item_type, "function_call_output") {
        return Some(SkipReason::ToolResultBlock);
    }
    if matches!(item_type, "function_call") {
        return Some(SkipReason::ToolSchemaOrCall);
    }
    if !matches!(role, "user" | "assistant") {
        return Some(SkipReason::RoleProtected);
    }
    if item
        .get("tool_calls")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
        || item.get("function_call").is_some()
    {
        return Some(SkipReason::ToolSchemaOrCall);
    }
    None
}

fn process_messages_deterministic(
    root: &mut Value,
    array_key: &str,
    apply_mutation: bool,
    cache_ctx: &CacheKeyContext<'_>,
    cache: &BabelTeleCache,
    stats: &mut StatsAcc,
) -> (UserLanguage, Option<usize>, Option<usize>, bool) {
    let system_has_cache = root
        .get("system")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .any(|b| b.get("cache_control").is_some_and(|c| !c.is_null()))
        });
    let Some(items) = root.get_mut(array_key).and_then(|v| v.as_array_mut()) else {
        return (UserLanguage::ZhCn, None, None, system_has_cache);
    };

    let (user_language, latest_role_user_idx, latest_plain_user_idx, cache_until, _) = {
        let ro_root = Value::Null;
        scan_array_boundaries(&ro_root, items)
    };

    let mut seen_compiled: BTreeSet<String> = BTreeSet::new();
    for (idx, item) in items.iter_mut().enumerate() {
        if let Some(reason) = check_pre_segment_skip(
            idx,
            item,
            latest_role_user_idx,
            latest_plain_user_idx,
            cache_until,
        ) {
            stats.record_skip(reason);
            continue;
        }

        match item.get_mut("content") {
            Some(Value::String(text)) => {
                if let Some(new_text) =
                    compile_with_cache(text, cache_ctx, cache, stats, &mut seen_compiled)
                {
                    stats.compressed_item_indices.insert(idx);
                    if apply_mutation {
                        *text = new_text;
                    }
                }
            }
            Some(Value::Array(blocks)) => {
                let mut item_had_compressed = false;
                for block in blocks.iter_mut() {
                    if block.get("cache_control").is_some_and(|v| !v.is_null()) {
                        stats.record_skip(SkipReason::CacheBoundary);
                        continue;
                    }
                    let btype = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match btype {
                        "text" | "input_text" | "output_text" => {
                            if let Some(Value::String(text)) = block.get_mut("text")
                                && let Some(new_text) = compile_with_cache(
                                    text,
                                    cache_ctx,
                                    cache,
                                    stats,
                                    &mut seen_compiled,
                                )
                            {
                                item_had_compressed = true;
                                if apply_mutation {
                                    *text = new_text;
                                }
                            }
                        }
                        "tool_use" | "server_tool_use" => {
                            stats.record_skip(SkipReason::ToolSchemaOrCall);
                        }
                        "tool_result" => {
                            stats.record_skip(SkipReason::ToolResultBlock);
                        }
                        "thinking" | "redacted_thinking" => {
                            stats.record_skip(SkipReason::ThinkingProtected);
                        }
                        _ => {
                            stats.record_skip(SkipReason::NonTextContent);
                        }
                    }
                }
                if item_had_compressed {
                    stats.compressed_item_indices.insert(idx);
                }
            }
            _ => {}
        }
    }

    (
        user_language,
        latest_role_user_idx,
        cache_until,
        system_has_cache,
    )
}

#[allow(clippy::too_many_arguments)]
async fn process_messages_llm(
    adapter: AdapterKind,
    root: &mut Value,
    array_key: &str,
    apply_mutation: bool,
    compressor_model: &str,
    reader_compat: &str,
    min_segment_tokens: u64,
    price: Option<(f64, f64)>,
    cache: &BabelTeleCache,
    compressor: Option<&dyn CompressorTransport>,
    stats: &mut StatsAcc,
) -> (UserLanguage, Option<usize>, Option<usize>, bool) {
    let system_has_cache = root
        .get("system")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .any(|b| b.get("cache_control").is_some_and(|c| !c.is_null()))
        });
    let Some(items) = root.get_mut(array_key).and_then(|v| v.as_array_mut()) else {
        return (UserLanguage::ZhCn, None, None, system_has_cache);
    };

    let (user_language, latest_role_user_idx, latest_plain_user_idx, cache_until, _) = {
        let ro_root = Value::Null;
        scan_array_boundaries(&ro_root, items)
    };

    let mut seen_compiled: BTreeSet<String> = BTreeSet::new();
    for (idx, item) in items.iter_mut().enumerate() {
        if let Some(reason) = check_pre_segment_skip(
            idx,
            item,
            latest_role_user_idx,
            latest_plain_user_idx,
            cache_until,
        ) {
            stats.record_skip(reason);
            continue;
        }

        match item.get_mut("content") {
            Some(Value::String(text)) => {
                if let Some(new_text) = compile_with_llm(
                    text,
                    adapter,
                    compressor_model,
                    reader_compat,
                    min_segment_tokens,
                    price,
                    cache,
                    compressor,
                    stats,
                    &mut seen_compiled,
                )
                .await
                {
                    stats.compressed_item_indices.insert(idx);
                    if apply_mutation {
                        *text = new_text;
                    }
                }
            }
            Some(Value::Array(blocks)) => {
                let mut item_had_compressed = false;
                for block in blocks.iter_mut() {
                    if block.get("cache_control").is_some_and(|v| !v.is_null()) {
                        stats.record_skip(SkipReason::CacheBoundary);
                        continue;
                    }
                    let btype = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match btype {
                        "text" | "input_text" | "output_text" => {
                            if let Some(Value::String(text)) = block.get_mut("text")
                                && let Some(new_text) = compile_with_llm(
                                    text,
                                    adapter,
                                    compressor_model,
                                    reader_compat,
                                    min_segment_tokens,
                                    price,
                                    cache,
                                    compressor,
                                    stats,
                                    &mut seen_compiled,
                                )
                                .await
                            {
                                item_had_compressed = true;
                                if apply_mutation {
                                    *text = new_text;
                                }
                            }
                        }
                        "tool_use" | "server_tool_use" => {
                            stats.record_skip(SkipReason::ToolSchemaOrCall);
                        }
                        "tool_result" => {
                            stats.record_skip(SkipReason::ToolResultBlock);
                        }
                        "thinking" | "redacted_thinking" => {
                            stats.record_skip(SkipReason::ThinkingProtected);
                        }
                        _ => {
                            stats.record_skip(SkipReason::NonTextContent);
                        }
                    }
                }
                if item_had_compressed {
                    stats.compressed_item_indices.insert(idx);
                }
            }
            _ => {}
        }
    }

    (
        user_language,
        latest_role_user_idx,
        cache_until,
        system_has_cache,
    )
}

fn absorb_compile_result(
    result: super::compiler::CompileResult,
    stats: &mut StatsAcc,
    seen_compiled: &mut BTreeSet<String>,
) -> Option<String> {
    stats.original_tokens = stats.original_tokens.saturating_add(result.original_tokens);
    stats.anchors_total = stats
        .anchors_total
        .saturating_add(result.audit.total_anchors);
    stats.anchors_preserved = stats
        .anchors_preserved
        .saturating_add(result.audit.preserved_anchors);

    match result.outcome {
        CompileOutcome::Compressed => {
            stats.compressed_segments = stats.compressed_segments.saturating_add(1);
            let final_text = if !seen_compiled.insert(result.text.clone()) {
                "#BT [dup_prev_ctx]".to_string()
            } else {
                result.text
            };
            let final_tokens = estimate_tokens(&final_text);
            stats.compressed_tokens = stats.compressed_tokens.saturating_add(final_tokens);
            Some(final_text)
        }
        CompileOutcome::FallbackHardAnchor => {
            stats.compressed_tokens = stats.compressed_tokens.saturating_add(result.output_tokens);
            stats.anchor_fallback_count = stats.anchor_fallback_count.saturating_add(1);
            stats.record_skip(SkipReason::HardAnchorFailed);
            None
        }
        CompileOutcome::Skipped(reason) => {
            stats.compressed_tokens = stats.compressed_tokens.saturating_add(result.output_tokens);
            stats.record_skip(reason);
            None
        }
    }
}

fn compile_with_cache(
    text: &str,
    cache_ctx: &CacheKeyContext<'_>,
    cache: &BabelTeleCache,
    stats: &mut StatsAcc,
    seen_compiled: &mut BTreeSet<String>,
) -> Option<String> {
    let key = compute_cache_key(&sha256_hex(text), cache_ctx);
    let result = if let Some(cached) = cache.get(&key) {
        stats.cache_hits = stats.cache_hits.saturating_add(1);
        cached
    } else {
        stats.cache_misses = stats.cache_misses.saturating_add(1);
        let compiled = compile_segment(text);
        cache.insert(key, compiled.clone());
        compiled
    };

    absorb_compile_result(result, stats, seen_compiled)
}

#[allow(clippy::too_many_arguments)]
async fn compile_with_llm(
    text: &str,
    adapter: AdapterKind,
    compressor_model: &str,
    reader_compat: &str,
    min_segment_tokens: u64,
    price: Option<(f64, f64)>,
    cache: &BabelTeleCache,
    compressor: Option<&dyn CompressorTransport>,
    stats: &mut StatsAcc,
    seen_compiled: &mut BTreeSet<String>,
) -> Option<String> {
    let Some(transport) = compressor else {
        let orig = estimate_tokens(text);
        stats.original_tokens = stats.original_tokens.saturating_add(orig);
        stats.compressed_tokens = stats.compressed_tokens.saturating_add(orig);
        stats.record_skip(SkipReason::CompressorFailed);
        return None;
    };

    let outcome = llm_compile_segment(
        text,
        adapter,
        compressor_model,
        reader_compat,
        min_segment_tokens,
        cache,
        transport,
    )
    .await;
    stats.record_llm_outcome(&outcome, price);
    absorb_compile_result(outcome.compile, stats, seen_compiled)
}

fn prepend_note_into_user_item(item: &mut Value, note: &str) -> bool {
    match item.get_mut("content") {
        Some(Value::String(s)) => {
            *s = format!("{note}\n\n{s}");
            true
        }
        Some(Value::Array(arr)) => {
            for block in arr.iter_mut() {
                if block.get("cache_control").is_some_and(|v| !v.is_null()) {
                    continue;
                }
                if matches!(
                    block.get("type").and_then(|t| t.as_str()),
                    Some("text" | "input_text")
                ) && let Some(Value::String(s)) = block.get_mut("text")
                {
                    *s = format!("{note}\n\n{s}");
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn find_openai_safe_note_index(
    items: &[Value],
    search_start: usize,
    is_responses: bool,
) -> Option<usize> {
    let mut idx = search_start;
    while idx < items.len() {
        let item = &items[idx];
        let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if role == "tool"
            || matches!(
                item_type,
                "function_call"
                    | "function_call_output"
                    | "tool_call"
                    | "tool_result"
                    | "reasoning"
            )
            || matches!(role, "system" | "developer")
        {
            idx += 1;
            continue;
        }
        if role == "assistant" {
            idx += 1;
            while idx < items.len() {
                let next = &items[idx];
                let next_role = next.get("role").and_then(|r| r.as_str()).unwrap_or("");
                let next_type = next.get("type").and_then(|t| t.as_str()).unwrap_or("");
                let is_tool_reply = next_role == "tool"
                    || (is_responses
                        && matches!(next_type, "function_call" | "function_call_output"));
                if is_tool_reply {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if role == "user" && !value_has_cache_control(item) {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

/// Insert BabelTele protocol instructions ONLY into a protocol-legal, semantically safe location.
///
/// Never modifies `tool` / `tool_result`, `tool_use` args, `thinking` / `signature`, original
/// `system` / `developer` prompts (arrays stay unedited; standalone note items are inserted in OpenAI),
/// Prompt Cache prefixes (`system` with `cache_control` or `messages[0..=cache_until]`), `assistant`
/// turns, or the latest user message's original text. Returns `false` if no safe slot exists.
fn inject_protocol_note(
    adapter: AdapterKind,
    root: &mut Value,
    note: &str,
    cache_until: Option<usize>,
    system_has_cache: bool,
    latest_user_idx: Option<usize>,
    compressed_item_indices: &BTreeSet<usize>,
) -> bool {
    let has_cache_boundary = cache_until.is_some() || system_has_cache;

    match adapter {
        AdapterKind::AnthropicMessages => {
            if !has_cache_boundary {
                let Some(obj) = root.as_object_mut() else {
                    return false;
                };
                match obj.get_mut("system") {
                    Some(Value::Array(arr)) => {
                        arr.push(serde_json::json!({
                            "type": "text",
                            "text": note
                        }));
                        return true;
                    }
                    Some(Value::String(s)) => {
                        if s.is_empty() {
                            *s = note.to_string();
                        } else {
                            s.push_str("\n\n");
                            s.push_str(note);
                        }
                        return true;
                    }
                    None | Some(Value::Null) => {
                        obj.insert("system".to_string(), Value::String(note.to_string()));
                        return true;
                    }
                    _ => return false,
                }
            }

            let search_start = cache_until.map_or(0, |b| b + 1);
            let Some(items) = root.get_mut("messages").and_then(|v| v.as_array_mut()) else {
                return false;
            };
            for (idx, item) in items.iter_mut().enumerate().skip(search_start) {
                if Some(idx) == latest_user_idx {
                    continue;
                }
                if !compressed_item_indices.contains(&idx) {
                    continue;
                }
                if item.get("role").and_then(|r| r.as_str()) != Some("user") {
                    continue;
                }
                if item_contains_tool_or_thinking_or_cached(item) {
                    continue;
                }
                if prepend_note_into_user_item(item, note) {
                    return true;
                }
            }
            false
        }
        AdapterKind::OpenAiChat => {
            let Some(messages) = root.get_mut("messages").and_then(|v| v.as_array_mut()) else {
                return false;
            };
            let insert_at = if !has_cache_boundary {
                let first_non_sys = messages
                    .iter()
                    .position(|m| {
                        !matches!(
                            m.get("role").and_then(|r| r.as_str()),
                            Some("system" | "developer")
                        )
                    })
                    .unwrap_or(messages.len());
                if first_non_sys >= messages.len()
                    || messages[first_non_sys].get("role").and_then(|r| r.as_str()) == Some("tool")
                {
                    return false;
                }
                first_non_sys
            } else {
                let search_start = cache_until.map_or(0, |b| b + 1);
                let Some(pos) = find_openai_safe_note_index(messages, search_start, false) else {
                    return false;
                };
                pos
            };
            messages.insert(
                insert_at,
                serde_json::json!({
                    "role": "system",
                    "content": note
                }),
            );
            true
        }
        AdapterKind::OpenAiResponses => {
            let Some(items) = root.get_mut("input").and_then(|v| v.as_array_mut()) else {
                return false;
            };
            let search_start = if has_cache_boundary {
                cache_until.map_or(0, |b| b + 1)
            } else {
                0
            };
            let Some(insert_at) = find_openai_safe_note_index(items, search_start, true) else {
                return false;
            };
            items.insert(
                insert_at,
                serde_json::json!({
                    "role": "developer",
                    "content": note
                }),
            );
            true
        }
        AdapterKind::Gemini => false,
    }
}

/// Process a complete non-streaming Mode B JSON response from upstream.
pub async fn process_mode_b_json_response(
    adapter: AdapterKind,
    model: &str,
    target_language: UserLanguage,
    raw_bytes: &[u8],
    mut metrics: BabelTeleMetrics,
    price: Option<(f64, f64)>,
    decoder: &dyn DecoderTransport,
) -> ModeBResponseOutcome {
    let Ok(mut root) = serde_json::from_slice::<Value>(raw_bytes) else {
        return skip_response(raw_bytes, metrics, None, "invalid_json_response");
    };
    let main_usage = adapter.parse_usage_json(&root);

    let extracted = match extract_json_assistant_text(adapter, &root) {
        Ok(text) => text,
        Err(reason) => return skip_response(raw_bytes, metrics, main_usage, reason),
    };

    let protected = protect_code_blocks(&extracted);
    if let Some(reason) = should_skip_decode(&protected.masked_text) {
        return skip_response(raw_bytes, metrics, main_usage, reason);
    }

    let req = DecoderRequest {
        adapter,
        model: model.to_string(),
        target_language,
        masked_babeltele_text: protected.masked_text.clone(),
    };
    let resp = match decoder.decode(req).await {
        Ok(resp) => resp,
        Err(err) => return fail_response(err, metrics, main_usage),
    };
    let final_text = match restore_code_blocks(&resp.decoded_text, &protected) {
        Ok(text) => text,
        Err(err) => return fail_response(err, metrics, main_usage),
    };

    if !write_json_assistant_text(adapter, &mut root, &final_text) {
        return fail_response(
            DecoderError::Protocol("failed to update JSON response text".into()),
            metrics,
            main_usage,
        );
    }
    let out_bytes = match serde_json::to_vec(&root) {
        Ok(bytes) => bytes,
        Err(err) => {
            return fail_response(
                DecoderError::Protocol(format!("serialize decoded JSON failed: {err}")),
                metrics,
                main_usage,
            );
        }
    };

    apply_decoder_success_metrics(
        &mut metrics,
        &resp.usage,
        resp.duration_ms,
        &resp.reasoning_status,
        price,
    );
    ModeBResponseOutcome::Decoded {
        body: out_bytes,
        metrics,
        main_usage,
        decoder_usage: resp.usage,
    }
}

/// Process a complete buffered Mode B SSE response from upstream, preserving native SSE schema.
pub async fn process_mode_b_sse_response(
    adapter: AdapterKind,
    model: &str,
    target_language: UserLanguage,
    raw_bytes: &[u8],
    metrics: BabelTeleMetrics,
    price: Option<(f64, f64)>,
    decoder: &dyn DecoderTransport,
) -> ModeBResponseOutcome {
    let mut sse = SseDecoder::new(DEFAULT_MAX_EVENT_BYTES);
    let Ok(mut events) = sse.push(raw_bytes) else {
        return skip_response(raw_bytes, metrics, None, "sse_decode_overflow");
    };
    events.extend(sse.finish());

    let mut acc = UsageAccumulator::new();
    for ev in &events {
        adapter.absorb_sse_event(ev, &mut acc);
    }
    let main_usage = acc.finish(UsageQuality::Upstream);

    match adapter {
        AdapterKind::AnthropicMessages => {
            decode_anthropic_sse(
                &events,
                raw_bytes,
                model,
                target_language,
                metrics,
                main_usage,
                price,
                decoder,
            )
            .await
        }
        AdapterKind::OpenAiChat => {
            decode_openai_chat_sse(
                &events,
                raw_bytes,
                model,
                target_language,
                metrics,
                main_usage,
                price,
                decoder,
            )
            .await
        }
        AdapterKind::OpenAiResponses => {
            decode_openai_responses_sse(
                &events,
                raw_bytes,
                model,
                target_language,
                metrics,
                main_usage,
                price,
                decoder,
            )
            .await
        }
        AdapterKind::Gemini => skip_response(
            raw_bytes,
            metrics,
            main_usage,
            "unsupported_decoder_adapter",
        ),
    }
}

fn skip_response(
    raw_bytes: &[u8],
    mut metrics: BabelTeleMetrics,
    main_usage: Option<Usage>,
    reason: &str,
) -> ModeBResponseOutcome {
    metrics.effective_mode = "decoder_skipped".to_string();
    metrics.decoder_executed = false;
    metrics.decoder_status = "skipped".to_string();
    metrics.decoder_reason = Some(reason.to_string());
    ModeBResponseOutcome::Skipped {
        body: raw_bytes.to_vec(),
        metrics,
        main_usage,
    }
}

fn fail_response(
    error: DecoderError,
    mut metrics: BabelTeleMetrics,
    main_usage: Option<Usage>,
) -> ModeBResponseOutcome {
    metrics.effective_mode = "decoder_error".to_string();
    metrics.decoder_executed = !error.is_unsupported();
    metrics.decoder_status = error.status_tag().to_string();
    metrics.decoder_reason = Some(error.to_string());
    ModeBResponseOutcome::Failed {
        error,
        metrics,
        main_usage,
    }
}

fn apply_decoder_success_metrics(
    metrics: &mut BabelTeleMetrics,
    decoder_usage: &Option<Usage>,
    duration_ms: u64,
    reasoning_status: &str,
    price: Option<(f64, f64)>,
) {
    metrics.effective_mode = "decoder".to_string();
    metrics.decoder_executed = true;
    metrics.decoder_status = "executed".to_string();
    metrics.decoder_reason = None;
    metrics.decoder_reasoning_status =
        (!reasoning_status.is_empty()).then(|| reasoning_status.to_string());
    metrics.decoder_duration_ms = Some(duration_ms);
    if let Some(u) = decoder_usage {
        metrics.decoder_tokens_in = Some(u.tokens_in);
        metrics.decoder_tokens_out = Some(u.tokens_out);
        metrics.decoder_usage_quality = Some(u.quality);
        metrics.decoder_cost_estimate = compute_usage_cost(u, price);
    }
}

fn extract_json_assistant_text(adapter: AdapterKind, root: &Value) -> Result<String, &'static str> {
    match adapter {
        AdapterKind::AnthropicMessages => {
            if root.get("stop_reason").and_then(|v| v.as_str()) == Some("tool_use") {
                return Err("tool_use_turn");
            }
            let Some(blocks) = root.get("content").and_then(|v| v.as_array()) else {
                return Err("missing_content_blocks");
            };
            if blocks.iter().any(|b| {
                matches!(
                    b.get("type").and_then(|v| v.as_str()),
                    Some("tool_use" | "server_tool_use")
                )
            }) {
                return Err("tool_use_block");
            }
            let text = blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(text)
        }
        AdapterKind::OpenAiChat => {
            let Some(choice) = root
                .get("choices")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
            else {
                return Err("missing_choices");
            };
            if choice.get("finish_reason").and_then(|v| v.as_str()) == Some("tool_calls") {
                return Err("tool_use_turn");
            }
            let Some(msg) = choice.get("message") else {
                return Err("missing_message");
            };
            if msg
                .get("tool_calls")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
                || msg.get("function_call").is_some_and(|v| !v.is_null())
            {
                return Err("tool_use_block");
            }
            Ok(msg
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string())
        }
        AdapterKind::OpenAiResponses => {
            let Some(items) = root.get("output").and_then(|v| v.as_array()) else {
                if let Some(s) = root.get("output_text").and_then(|v| v.as_str()) {
                    return Ok(s.to_string());
                }
                return Err("missing_output");
            };
            if items
                .iter()
                .any(|it| it.get("type").and_then(|v| v.as_str()) == Some("function_call"))
            {
                return Err("tool_use_block");
            }
            let text = items
                .iter()
                .filter(|it| it.get("type").and_then(|v| v.as_str()) == Some("message"))
                .flat_map(|it| {
                    it.get("content")
                        .and_then(|c| c.as_array())
                        .into_iter()
                        .flatten()
                })
                .filter(|p| p.get("type").and_then(|v| v.as_str()) == Some("output_text"))
                .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(text)
        }
        AdapterKind::Gemini => Err("unsupported_decoder_adapter"),
    }
}

fn write_json_assistant_text(adapter: AdapterKind, root: &mut Value, decoded: &str) -> bool {
    match adapter {
        AdapterKind::AnthropicMessages => {
            let Some(blocks) = root.get_mut("content").and_then(|v| v.as_array_mut()) else {
                return false;
            };
            let mut updated = false;
            blocks.retain_mut(|b| {
                if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                    if !updated && let Some(obj) = b.as_object_mut() {
                        obj.insert("text".to_string(), Value::String(decoded.to_string()));
                        updated = true;
                        return true;
                    }
                    return false;
                }
                true
            });
            updated
        }
        AdapterKind::OpenAiChat => {
            if let Some(msg) = root
                .get_mut("choices")
                .and_then(|v| v.as_array_mut())
                .and_then(|arr| arr.first_mut())
                .and_then(|c| c.get_mut("message"))
                .and_then(|m| m.as_object_mut())
            {
                msg.insert("content".to_string(), Value::String(decoded.to_string()));
                true
            } else {
                false
            }
        }
        AdapterKind::OpenAiResponses => {
            let mut updated = false;
            if let Some(obj) = root.as_object_mut()
                && obj.contains_key("output_text")
            {
                obj.insert(
                    "output_text".to_string(),
                    Value::String(decoded.to_string()),
                );
                updated = true;
            }
            if let Some(items) = root.get_mut("output").and_then(|v| v.as_array_mut()) {
                for item in items.iter_mut() {
                    if item.get("type").and_then(|v| v.as_str()) == Some("message")
                        && let Some(parts) = item.get_mut("content").and_then(|c| c.as_array_mut())
                    {
                        for part in parts.iter_mut() {
                            if part.get("type").and_then(|v| v.as_str()) == Some("output_text")
                                && let Some(pobj) = part.as_object_mut()
                            {
                                pobj.insert("text".to_string(), Value::String(decoded.to_string()));
                                return true;
                            }
                        }
                    }
                }
            }
            updated
        }
        AdapterKind::Gemini => false,
    }
}

fn split_utf8_chunks(text: &str, max_bytes: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if idx > start && idx + ch.len_utf8() - start > max_bytes {
            chunks.push(text[start..idx].to_string());
            start = idx;
        }
    }
    if start < text.len() {
        chunks.push(text[start..].to_string());
    }
    chunks
}

fn format_sse_event(event: Option<&str>, data: &str) -> String {
    match event {
        Some(ev) => format!("event: {ev}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn decode_anthropic_sse(
    events: &[crate::sse::SseEvent],
    raw_bytes: &[u8],
    model: &str,
    target_language: UserLanguage,
    mut metrics: BabelTeleMetrics,
    main_usage: Option<Usage>,
    price: Option<(f64, f64)>,
    decoder: &dyn DecoderTransport,
) -> ModeBResponseOutcome {
    struct BlockState {
        start_block: Value,
        block_type: String,
        text: String,
        raw_deltas: Vec<Value>,
    }

    let mut message_start: Option<Value> = None;
    let mut message_delta: Option<Value> = None;
    let mut blocks: BTreeMap<usize, BlockState> = BTreeMap::new();

    for ev in events {
        let Some(json) = ev.data_json() else {
            continue;
        };
        match json.get("type").and_then(|v| v.as_str()) {
            Some("message_start") => {
                message_start = Some(json);
            }
            Some("content_block_start") => {
                let idx = json
                    .get("index")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                let cb = json
                    .get("content_block")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({"type": "text", "text": ""}));
                let btype = cb
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("text")
                    .to_string();
                let init_text = cb
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                blocks.insert(
                    idx,
                    BlockState {
                        start_block: cb,
                        block_type: btype,
                        text: init_text,
                        raw_deltas: Vec::new(),
                    },
                );
            }
            Some("content_block_delta") => {
                let idx = json
                    .get("index")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                if let Some(block) = blocks.get_mut(&idx)
                    && let Some(delta) = json.get("delta")
                {
                    if delta.get("type").and_then(|v| v.as_str()) == Some("text_delta") {
                        if let Some(t) = delta.get("text").and_then(|v| v.as_str()) {
                            block.text.push_str(t);
                        }
                    } else {
                        block.raw_deltas.push(delta.clone());
                    }
                }
            }
            Some("message_delta") => {
                message_delta = Some(json);
            }
            _ => {}
        }
    }

    let Some(msg_start) = message_start else {
        return skip_response(raw_bytes, metrics, main_usage, "incomplete_anthropic_sse");
    };
    if blocks
        .values()
        .any(|b| matches!(b.block_type.as_str(), "tool_use" | "server_tool_use"))
    {
        return skip_response(raw_bytes, metrics, main_usage, "tool_use_block");
    }
    if message_delta
        .as_ref()
        .and_then(|d| d.get("delta"))
        .and_then(|d| d.get("stop_reason"))
        .and_then(|v| v.as_str())
        == Some("tool_use")
    {
        return skip_response(raw_bytes, metrics, main_usage, "tool_use_turn");
    }

    let combined_text = blocks
        .values()
        .filter(|b| b.block_type == "text")
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let protected = protect_code_blocks(&combined_text);
    if let Some(reason) = should_skip_decode(&protected.masked_text) {
        return skip_response(raw_bytes, metrics, main_usage, reason);
    }

    let resp = match decoder
        .decode(DecoderRequest {
            adapter: AdapterKind::AnthropicMessages,
            model: model.to_string(),
            target_language,
            masked_babeltele_text: protected.masked_text.clone(),
        })
        .await
    {
        Ok(r) => r,
        Err(err) => return fail_response(err, metrics, main_usage),
    };
    let final_text = match restore_code_blocks(&resp.decoded_text, &protected) {
        Ok(t) => t,
        Err(err) => return fail_response(err, metrics, main_usage),
    };

    // Rebuild valid Anthropic SSE stream preserving thinking/signature, stop_reason, and usage.
    let mut out = String::new();
    out.push_str(&format_sse_event(
        Some("message_start"),
        &msg_start.to_string(),
    ));

    let mut next_idx = 0usize;
    for (_, block) in blocks {
        if block.block_type == "text" {
            continue;
        }
        let start_ev = serde_json::json!({
            "type": "content_block_start",
            "index": next_idx,
            "content_block": block.start_block,
        });
        out.push_str(&format_sse_event(
            Some("content_block_start"),
            &start_ev.to_string(),
        ));
        for delta in block.raw_deltas {
            let delta_ev = serde_json::json!({
                "type": "content_block_delta",
                "index": next_idx,
                "delta": delta,
            });
            out.push_str(&format_sse_event(
                Some("content_block_delta"),
                &delta_ev.to_string(),
            ));
        }
        let stop_ev = serde_json::json!({
            "type": "content_block_stop",
            "index": next_idx,
        });
        out.push_str(&format_sse_event(
            Some("content_block_stop"),
            &stop_ev.to_string(),
        ));
        next_idx += 1;
    }

    let text_start = serde_json::json!({
        "type": "content_block_start",
        "index": next_idx,
        "content_block": { "type": "text", "text": "" },
    });
    out.push_str(&format_sse_event(
        Some("content_block_start"),
        &text_start.to_string(),
    ));
    for chunk in split_utf8_chunks(&final_text, 64) {
        let delta_ev = serde_json::json!({
            "type": "content_block_delta",
            "index": next_idx,
            "delta": { "type": "text_delta", "text": chunk },
        });
        out.push_str(&format_sse_event(
            Some("content_block_delta"),
            &delta_ev.to_string(),
        ));
    }
    let text_stop = serde_json::json!({
        "type": "content_block_stop",
        "index": next_idx,
    });
    out.push_str(&format_sse_event(
        Some("content_block_stop"),
        &text_stop.to_string(),
    ));

    let final_delta = message_delta.unwrap_or_else(|| {
        serde_json::json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
            "usage": { "output_tokens": 0 }
        })
    });
    out.push_str(&format_sse_event(
        Some("message_delta"),
        &final_delta.to_string(),
    ));
    out.push_str(&format_sse_event(
        Some("message_stop"),
        r#"{"type":"message_stop"}"#,
    ));

    apply_decoder_success_metrics(
        &mut metrics,
        &resp.usage,
        resp.duration_ms,
        &resp.reasoning_status,
        price,
    );
    ModeBResponseOutcome::Decoded {
        body: out.into_bytes(),
        metrics,
        main_usage,
        decoder_usage: resp.usage,
    }
}

#[allow(clippy::too_many_arguments)]
async fn decode_openai_chat_sse(
    events: &[crate::sse::SseEvent],
    raw_bytes: &[u8],
    model: &str,
    target_language: UserLanguage,
    mut metrics: BabelTeleMetrics,
    main_usage: Option<Usage>,
    price: Option<(f64, f64)>,
    decoder: &dyn DecoderTransport,
) -> ModeBResponseOutcome {
    let mut id = String::from("chatcmpl-bt");
    let mut created: u64 = 0;
    let mut resp_model = model.to_string();
    let mut finish_reason: Option<String> = None;
    let mut usage_val: Option<Value> = None;
    let mut reasoning_chunks: Vec<Value> = Vec::new();
    let mut assembled = String::new();

    for ev in events {
        let Some(json) = ev.data_json() else {
            continue;
        };
        if let Some(v) = json.get("id").and_then(|v| v.as_str()) {
            id = v.to_string();
        }
        if let Some(v) = json.get("created").and_then(serde_json::Value::as_u64) {
            created = v;
        }
        if let Some(v) = json.get("model").and_then(|v| v.as_str()) {
            resp_model = v.to_string();
        }
        if let Some(u) = json.get("usage").filter(|u| !u.is_null()) {
            usage_val = Some(u.clone());
        }
        if let Some(choice) = json
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
        {
            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                if fr == "tool_calls" {
                    return skip_response(raw_bytes, metrics, main_usage, "tool_use_turn");
                }
                finish_reason = Some(fr.to_string());
            }
            if let Some(delta) = choice.get("delta") {
                if delta.get("tool_calls").is_some() || delta.get("function_call").is_some() {
                    return skip_response(raw_bytes, metrics, main_usage, "tool_use_block");
                }
                if let Some(rc) = delta.get("reasoning_content").and_then(|v| v.as_str())
                    && !rc.is_empty()
                {
                    reasoning_chunks.push(serde_json::json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": resp_model,
                        "choices": [{"index": 0, "delta": {"reasoning_content": rc}, "finish_reason": null}]
                    }));
                }
                if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                    assembled.push_str(content);
                }
            }
        }
    }

    let protected = protect_code_blocks(&assembled);
    if let Some(reason) = should_skip_decode(&protected.masked_text) {
        return skip_response(raw_bytes, metrics, main_usage, reason);
    }

    let resp = match decoder
        .decode(DecoderRequest {
            adapter: AdapterKind::OpenAiChat,
            model: model.to_string(),
            target_language,
            masked_babeltele_text: protected.masked_text.clone(),
        })
        .await
    {
        Ok(r) => r,
        Err(err) => return fail_response(err, metrics, main_usage),
    };
    let final_text = match restore_code_blocks(&resp.decoded_text, &protected) {
        Ok(t) => t,
        Err(err) => return fail_response(err, metrics, main_usage),
    };

    let mut out = String::new();
    let role_chunk = serde_json::json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": resp_model,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": null}]
    });
    out.push_str(&format_sse_event(None, &role_chunk.to_string()));
    for rc in reasoning_chunks {
        out.push_str(&format_sse_event(None, &rc.to_string()));
    }
    for piece in split_utf8_chunks(&final_text, 64) {
        let chunk = serde_json::json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": resp_model,
            "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": null}]
        });
        out.push_str(&format_sse_event(None, &chunk.to_string()));
    }
    let final_chunk = serde_json::json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": resp_model,
        "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason.unwrap_or_else(|| "stop".to_string())}]
    });
    out.push_str(&format_sse_event(None, &final_chunk.to_string()));
    if let Some(usage) = usage_val {
        let usage_chunk = serde_json::json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": resp_model,
            "choices": [],
            "usage": usage,
        });
        out.push_str(&format_sse_event(None, &usage_chunk.to_string()));
    }
    out.push_str(&format_sse_event(None, "[DONE]"));

    apply_decoder_success_metrics(
        &mut metrics,
        &resp.usage,
        resp.duration_ms,
        &resp.reasoning_status,
        price,
    );
    ModeBResponseOutcome::Decoded {
        body: out.into_bytes(),
        metrics,
        main_usage,
        decoder_usage: resp.usage,
    }
}

#[allow(clippy::too_many_arguments)]
async fn decode_openai_responses_sse(
    events: &[crate::sse::SseEvent],
    raw_bytes: &[u8],
    model: &str,
    target_language: UserLanguage,
    mut metrics: BabelTeleMetrics,
    main_usage: Option<Usage>,
    price: Option<(f64, f64)>,
    decoder: &dyn DecoderTransport,
) -> ModeBResponseOutcome {
    let mut created_ev: Option<Value> = None;
    let mut completed_ev: Option<Value> = None;
    let mut assembled = String::new();

    for ev in events {
        let Some(json) = ev.data_json() else {
            continue;
        };
        match json.get("type").and_then(|v| v.as_str()) {
            Some("response.created") => created_ev = Some(json),
            Some("response.output_item.added") => {
                if json
                    .get("item")
                    .and_then(|i| i.get("type"))
                    .and_then(|v| v.as_str())
                    != Some("message")
                {
                    return skip_response(
                        raw_bytes,
                        metrics,
                        main_usage,
                        "tool_use_or_complex_sse",
                    );
                }
            }
            Some("response.output_text.delta") => {
                if let Some(delta) = json.get("delta").and_then(|v| v.as_str()) {
                    assembled.push_str(delta);
                }
            }
            Some("response.completed") => {
                completed_ev = Some(json);
            }
            _ => {}
        }
    }

    let Some(mut completed) = completed_ev else {
        return skip_response(raw_bytes, metrics, main_usage, "incomplete_responses_sse");
    };
    if assembled.is_empty()
        && let Some(txt) = completed
            .get("response")
            .and_then(|r| r.get("output_text"))
            .and_then(|v| v.as_str())
    {
        assembled = txt.to_string();
    }

    let protected = protect_code_blocks(&assembled);
    if let Some(reason) = should_skip_decode(&protected.masked_text) {
        return skip_response(raw_bytes, metrics, main_usage, reason);
    }

    let resp = match decoder
        .decode(DecoderRequest {
            adapter: AdapterKind::OpenAiResponses,
            model: model.to_string(),
            target_language,
            masked_babeltele_text: protected.masked_text.clone(),
        })
        .await
    {
        Ok(r) => r,
        Err(err) => return fail_response(err, metrics, main_usage),
    };
    let final_text = match restore_code_blocks(&resp.decoded_text, &protected) {
        Ok(t) => t,
        Err(err) => return fail_response(err, metrics, main_usage),
    };

    let item_id = completed
        .get("response")
        .and_then(|r| r.get("output"))
        .and_then(|o| o.as_array())
        .and_then(|arr| arr.first())
        .and_then(|it| it.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("msg_bt")
        .to_string();

    if let Some(resp_obj) = completed.get_mut("response") {
        let _ = write_json_assistant_text(AdapterKind::OpenAiResponses, resp_obj, &final_text);
    }

    let mut out = String::new();
    if let Some(created) = created_ev {
        out.push_str(&format_sse_event(
            Some("response.created"),
            &created.to_string(),
        ));
    }
    let item_added = serde_json::json!({
        "type": "response.output_item.added",
        "output_index": 0,
        "item": {"id": item_id, "type": "message", "role": "assistant", "content": []}
    });
    out.push_str(&format_sse_event(
        Some("response.output_item.added"),
        &item_added.to_string(),
    ));
    let part_added = serde_json::json!({
        "type": "response.content_part.added",
        "item_id": item_id,
        "output_index": 0,
        "content_index": 0,
        "part": {"type": "output_text", "text": ""}
    });
    out.push_str(&format_sse_event(
        Some("response.content_part.added"),
        &part_added.to_string(),
    ));
    for piece in split_utf8_chunks(&final_text, 64) {
        let delta = serde_json::json!({
            "type": "response.output_text.delta",
            "item_id": item_id,
            "output_index": 0,
            "content_index": 0,
            "delta": piece
        });
        out.push_str(&format_sse_event(
            Some("response.output_text.delta"),
            &delta.to_string(),
        ));
    }
    let text_done = serde_json::json!({
        "type": "response.output_text.done",
        "item_id": item_id,
        "output_index": 0,
        "content_index": 0,
        "text": final_text
    });
    out.push_str(&format_sse_event(
        Some("response.output_text.done"),
        &text_done.to_string(),
    ));
    let part_done = serde_json::json!({
        "type": "response.content_part.done",
        "item_id": item_id,
        "output_index": 0,
        "content_index": 0,
        "part": {"type": "output_text", "text": final_text}
    });
    out.push_str(&format_sse_event(
        Some("response.content_part.done"),
        &part_done.to_string(),
    ));
    let item_done = serde_json::json!({
        "type": "response.output_item.done",
        "output_index": 0,
        "item": {
            "id": item_id,
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": final_text}]
        }
    });
    out.push_str(&format_sse_event(
        Some("response.output_item.done"),
        &item_done.to_string(),
    ));
    out.push_str(&format_sse_event(
        Some("response.completed"),
        &completed.to_string(),
    ));

    apply_decoder_success_metrics(
        &mut metrics,
        &resp.usage,
        resp.duration_ms,
        &resp.reasoning_status,
        price,
    );
    ModeBResponseOutcome::Decoded {
        body: out.into_bytes(),
        metrics,
        main_usage,
        decoder_usage: resp.usage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::babeltele::compressor::MockCompressorTransport;
    use crate::babeltele::decoder::MockDecoderTransport;
    use qioqio_contract::BabelTeleOptions;

    fn sample_anthropic_request(with_cache_control: bool) -> Vec<u8> {
        let mut msg0 = serde_json::json!({
            "role": "user",
            "content": "你好，请问一下在当前工作区下，只有 GET、HEAD、OPTIONS 可以重试，POST、PUT、PATCH、DELETE 不允许重试。非常感谢！"
        });
        if with_cache_control {
            msg0.as_object_mut().unwrap().insert(
                "cache_control".to_string(),
                serde_json::json!({"type": "ephemeral"}),
            );
        }
        serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 1024,
            "system": "System instructions stay intact.",
            "tools": [{"name": "write", "description": "write file", "input_schema": {"type": "object"}}],
            "messages": [
                msg0,
                {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "private cot", "signature": "sig-immutable-123"},
                        {"type": "text", "text": "好的，明白！已经确认只有 GET、HEAD、OPTIONS 可以重试，默认退避从 500ms 开始，最大退避时间为 30 秒。"},
                        {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "Cargo.toml"}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_1", "content": "[package]\nname=\"demo\""},
                        {"type": "text", "text": "如果存在有效的 Retry-After 秒数，优先使用它；Retry-After 超过 30 秒时，限制为 30 秒；绝对不要引入第三方依赖。"}
                    ]
                },
                {
                    "role": "user",
                    "content": "请实现 should_retry 与 retry_delay_ms，并运行单元测试。"
                }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn off_and_observe_never_modify_request() {
        let cache = BabelTeleCache::default();
        let raw = sample_anthropic_request(false);

        let off = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Off,
            &raw,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(off.modified_body.is_none());
        assert_eq!(off.metrics.effective_mode, "off");

        let obs = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Observe,
            &raw,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(
            obs.modified_body.is_none(),
            "OBSERVE must not mutate request"
        );
        assert_eq!(obs.metrics.effective_mode, "observe");
        assert!(!obs.metrics.compressed);
        assert!(obs.metrics.compressed_segments >= 3);
        assert!(obs.metrics.saved_ratio > 0.0);
        assert!(
            obs.metrics
                .skip_reasons
                .contains(&"latest_user_turn".to_string())
        );
        assert!(
            obs.metrics
                .skip_reasons
                .contains(&"role_protected".to_string())
        );
        assert!(
            obs.metrics
                .skip_reasons
                .contains(&"tool_schema_or_call".to_string())
        );
        assert!(
            obs.metrics
                .skip_reasons
                .contains(&"tool_result_block".to_string())
        );
        assert!(
            obs.metrics
                .skip_reasons
                .contains(&"thinking_protected".to_string())
        );
    }

    #[test]
    fn mode_a_and_b_compress_eligible_history_only_and_respect_boundaries() {
        let cache = BabelTeleCache::default();
        let raw = sample_anthropic_request(false);
        let original_json: Value = serde_json::from_slice(&raw).unwrap();

        for mode in [BabelTeleMode::Direct, BabelTeleMode::Decoder] {
            let res = optimize_request(
                AdapterKind::AnthropicMessages,
                mode,
                &raw,
                "claude-sonnet-4",
                None,
                &cache,
            );
            assert!(res.metrics.compressed);
            let out_bytes = res.modified_body.expect("modified body");
            let out: Value = serde_json::from_slice(&out_bytes).unwrap();

            // System original text preserved + protocol note appended.
            let sys = out["system"].as_str().unwrap();
            assert!(sys.starts_with("System instructions stay intact."));
            assert!(sys.contains("@out=zh-CN"));

            // Tools untouched.
            assert_eq!(out["tools"], original_json["tools"]);
            // Thinking + signature untouched.
            assert_eq!(
                out["messages"][1]["content"][0],
                original_json["messages"][1]["content"][0]
            );
            // Tool use + tool result untouched.
            assert_eq!(
                out["messages"][1]["content"][2],
                original_json["messages"][1]["content"][2]
            );
            assert_eq!(
                out["messages"][2]["content"][0],
                original_json["messages"][2]["content"][0]
            );
            // Latest user message untouched.
            assert_eq!(out["messages"][3], original_json["messages"][3]);
            // Historical prose compressed with #BT.
            assert!(
                out["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .starts_with("#BT ")
            );
            assert!(
                out["messages"][1]["content"][1]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("#BT ")
            );
            assert!(
                out["messages"][2]["content"][1]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("#BT ")
            );
        }
    }

    #[test]
    fn prompt_cache_boundary_protects_prefix_verbatim() {
        let cache = BabelTeleCache::default();
        // Part A: When cache_control is followed ONLY by assistant(thinking+tool_use) + user(tool_result) + latest_user
        // (even with ample prose to compress), there is NO protocol-safe slot after the cache boundary -> MUST roll back.
        let unsafe_raw = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 1024,
            "system": "System instructions stay intact.",
            "messages": [
                {
                    "role": "user",
                    "content": "cached turn",
                    "cache_control": {"type": "ephemeral"}
                },
                {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "private cot", "signature": "sig-1"},
                        {"type": "text", "text": "你好，麻烦帮我确认一下：我们前面讨论并确认了 HTTP 重试策略，只有 GET、HEAD、OPTIONS 可以重试，POST、PUT、PATCH、DELETE 不允许重试。默认指数退避从 500ms 开始，最大退避时间为 30 秒，绝对不要引入任何第三方依赖库，非常感谢！"},
                        {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "Cargo.toml"}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_1", "content": "status=429"}
                    ]
                },
                {
                    "role": "user",
                    "content": "请实现 should_retry 与 retry_delay_ms。"
                }
            ]
        }))
        .unwrap();
        let skipped = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &unsafe_raw,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(
            skipped.modified_body.is_none(),
            "must skip instead of injecting note into assistant or tool_result turn"
        );
        assert!(!skipped.metrics.compressed);
        assert_eq!(skipped.metrics.effective_mode, "skipped");
        assert!(
            skipped
                .metrics
                .skip_reasons
                .contains(&"no_safe_note_slot".to_string()),
            "{:?}",
            skipped.metrics
        );

        // Part B: When cache_control is followed by a clean compressible historical user turn before latest_user
        // with net savings > 0, system + messages[0..=bound] stay byte-identical and only post-cache user compresses.
        let safe_raw = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 1024,
            "system": [
                {"type": "text", "text": "Immutable system rule.", "cache_control": {"type": "ephemeral"}}
            ],
            "messages": [
                {
                    "role": "user",
                    "content": "你好请问一下，这条历史在缓存断点之前，请保持完全一致。"
                },
                {
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "缓存断点消息，请保持字节完全一致。", "cache_control": {"type": "ephemeral"}}
                    ]
                },
                {
                    "role": "user",
                    "content": "你好，麻烦帮我确认一下：我们前面讨论并确认了在缓存断点之后的这条历史消息允许压缩；只有 GET、HEAD、OPTIONS 可以重试，POST、PUT、PATCH、DELETE 不允许重试，默认指数退避从 500ms 开始，最大退避时间为 30 秒，绝对不要引入任何第三方依赖库，非常感谢！"
                },
                {
                    "role": "user",
                    "content": "请总结下一步。"
                }
            ]
        }))
        .unwrap();
        let original: Value = serde_json::from_slice(&safe_raw).unwrap();

        let res = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &safe_raw,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(res.metrics.compressed, "{:?}", res.metrics);
        let out: Value = serde_json::from_slice(&res.modified_body.unwrap()).unwrap();
        assert_eq!(out["system"], original["system"]);
        assert_eq!(out["messages"][0], original["messages"][0]);
        assert_eq!(out["messages"][1], original["messages"][1]);
        assert_eq!(out["messages"][3], original["messages"][3]);
        assert!(
            res.metrics
                .skip_reasons
                .contains(&"cache_boundary".to_string())
        );
        let after_bound = out["messages"][2]["content"].as_str().unwrap();
        assert!(after_bound.contains("#BT "));
        assert!(after_bound.contains("@out=zh-CN"));
    }

    #[tokio::test]
    async fn mode_b_response_decodes_text_only_and_skips_tool_use_and_json() {
        let mock = MockDecoderTransport::ok(
            "已确认仅允许 GET 重试。\n__BT_CODE_BLOCK_0__\n不使用随机抖动。",
            50,
            25,
            18,
        );
        let base_metrics = BabelTeleMetrics {
            mode: BabelTeleMode::Decoder,
            effective_mode: "decoder".into(),
            decoder_status: "pending".into(),
            ..BabelTeleMetrics::default()
        };

        // 1. Anthropic JSON response with thinking + text + fenced code
        let resp = serde_json::to_vec(&serde_json::json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "stop_reason": "end_turn",
            "content": [
                {"type": "thinking", "thinking": "keep raw cot", "signature": "sig-99"},
                {"type": "text", "text": "#BT[@out=zh-CN] only:GET=>retry\n```rust\npub fn x() {}\n```\n!ban:jitter"}
            ],
            "usage": {"input_tokens": 100, "output_tokens": 40}
        }))
        .unwrap();
        let out = process_mode_b_json_response(
            AdapterKind::AnthropicMessages,
            "claude-sonnet-4",
            UserLanguage::ZhCn,
            &resp,
            base_metrics.clone(),
            None,
            &mock,
        )
        .await;
        let ModeBResponseOutcome::Decoded {
            body,
            metrics,
            main_usage,
            ..
        } = out
        else {
            panic!("expected decoded outcome");
        };
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["content"][0]["signature"], "sig-99");
        let text = parsed["content"][1]["text"].as_str().unwrap();
        assert!(text.contains("已确认仅允许 GET 重试"));
        assert!(text.contains("```rust\npub fn x() {}\n```"));
        assert!(!text.contains("#BT"));
        assert_eq!(main_usage.unwrap().tokens_in, 100);
        assert!(metrics.decoder_executed);
        assert_eq!(metrics.decoder_tokens_in, Some(50));
        assert_eq!(metrics.decoder_tokens_out, Some(25));
        assert_eq!(
            metrics.decoder_reasoning_status.as_deref(),
            Some("disabled_param")
        );

        // 2. Tool use response must skip Decoder completely.
        let tool_resp = serde_json::to_vec(&serde_json::json!({
            "id": "msg_2",
            "type": "message",
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": "#BT[@out=zh-CN] call_read"},
                {"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a"}}
            ],
            "usage": {"input_tokens": 80, "output_tokens": 20}
        }))
        .unwrap();
        let skipped = process_mode_b_json_response(
            AdapterKind::AnthropicMessages,
            "claude-sonnet-4",
            UserLanguage::ZhCn,
            &tool_resp,
            base_metrics.clone(),
            None,
            &mock,
        )
        .await;
        assert!(matches!(skipped, ModeBResponseOutcome::Skipped { .. }));

        // 3. Non-BabelTele natural response must skip Decoder.
        let natural_resp = serde_json::to_vec(&serde_json::json!({
            "id": "msg_3",
            "type": "message",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "这里已经用自然语言直接回答了。"}],
            "usage": {"input_tokens": 20, "output_tokens": 10}
        }))
        .unwrap();
        let skipped_nat = process_mode_b_json_response(
            AdapterKind::AnthropicMessages,
            "claude-sonnet-4",
            UserLanguage::ZhCn,
            &natural_resp,
            base_metrics,
            None,
            &mock,
        )
        .await;
        assert!(matches!(skipped_nat, ModeBResponseOutcome::Skipped { .. }));
    }

    #[tokio::test]
    async fn mode_b_sse_reconstruction_and_failure_isolation() {
        let raw_sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_sse\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4\",\"usage\":{\"input_tokens\":60,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-sse\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"#BT[@out=zh-CN] only:GET=>retry\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let mock = MockDecoderTransport::ok("仅允许 GET 重试。", 30, 15, 22);
        let metrics = BabelTeleMetrics {
            mode: BabelTeleMode::Decoder,
            effective_mode: "decoder".into(),
            decoder_status: "pending".into(),
            ..BabelTeleMetrics::default()
        };

        let res = process_mode_b_sse_response(
            AdapterKind::AnthropicMessages,
            "claude-sonnet-4",
            UserLanguage::ZhCn,
            raw_sse.as_bytes(),
            metrics.clone(),
            None,
            &mock,
        )
        .await;
        let ModeBResponseOutcome::Decoded {
            body,
            metrics: out_m,
            main_usage,
            ..
        } = res
        else {
            panic!("expected decoded sse");
        };
        let rebuilt = String::from_utf8(body).unwrap();
        assert!(rebuilt.contains("sig-sse"), "thinking signature preserved");
        assert!(rebuilt.contains("仅允许 GET 重试。"));
        assert!(!rebuilt.contains("#BT"));
        assert!(rebuilt.contains("message_stop"));
        assert_eq!(main_usage.unwrap().tokens_out, 12);
        assert_eq!(out_m.decoder_tokens_in, Some(30));

        // Failure case: must NOT silently leak #BT.
        let failing = MockDecoderTransport::fail(DecoderError::UpstreamStatus(503));
        let failed = process_mode_b_sse_response(
            AdapterKind::AnthropicMessages,
            "claude-sonnet-4",
            UserLanguage::ZhCn,
            raw_sse.as_bytes(),
            metrics,
            None,
            &failing,
        )
        .await;
        assert!(matches!(failed, ModeBResponseOutcome::Failed { .. }));
    }

    #[test]
    fn mode_b_skips_cleanly_when_zero_input_compression_even_without_cache_boundary() {
        let cache = BabelTeleCache::default();
        // Single-turn request (only latest user turn, NO cache_control, 0 compressible historical turns).
        let raw = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 512,
            "stream": true,
            "system": "Original system instruction.",
            "messages": [
                {"role": "user", "content": "请实现一个 Rust HTTP 重试策略函数。"}
            ]
        }))
        .unwrap();

        let res = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Decoder,
            &raw,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(
            res.modified_body.is_none(),
            "Mode B must NOT inject instructions or mutate request when no compression happened"
        );
        assert!(
            !res.decoder_eligible,
            "Mode B must NOT buffer SSE when 0 segments compressed"
        );
        assert!(!res.metrics.compressed);
        assert_eq!(res.metrics.effective_mode, "skipped");
        assert_eq!(res.metrics.decoder_status, "skipped");
        assert_eq!(
            res.metrics.decoder_reason.as_deref(),
            Some("no_effective_compression")
        );
    }

    #[test]
    fn mode_a_and_b_skip_when_protocol_note_exceeds_raw_savings() {
        let cache = BabelTeleCache::default();
        // Short historical turn saves ~15 tokens < ~40 token protocol note -> net_saved <= 0.
        let raw = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 256,
            "system": "Original.",
            "messages": [
                {"role": "user", "content": "你好请问一下，绝对不要引入第三方依赖。谢谢！"},
                {"role": "user", "content": "继续下一步。"}
            ]
        }))
        .unwrap();

        for mode in [BabelTeleMode::Direct, BabelTeleMode::Decoder] {
            let res = optimize_request(
                AdapterKind::AnthropicMessages,
                mode,
                &raw,
                "claude-sonnet-4",
                None,
                &cache,
            );
            assert!(
                res.modified_body.is_none(),
                "must roll back edits when note costs more than raw compression saved: {:?}",
                res.metrics
            );
            assert!(!res.decoder_eligible);
            assert!(!res.metrics.compressed);
            assert!(res.metrics.net_estimated_saved_tokens <= 0);
            assert!(
                res.metrics
                    .skip_reasons
                    .contains(&"insufficient_net_savings".to_string())
            );
        }
    }

    #[test]
    fn post_cache_injection_respects_assistant_tool_and_user_across_all_three_adapters() {
        let cache = BabelTeleCache::default();
        let verbose_hist = "你好，麻烦帮我确认一下：我们前面讨论并确认了 HTTP 重试策略，只有 GET、HEAD、OPTIONS 可以重试，POST、PUT、PATCH、DELETE 不允许重试，默认指数退避从 500ms 开始，最大退避时间为 30 秒，绝对不要引入任何第三方依赖库，非常感谢！";

        // 1. Anthropic: cache boundary followed ONLY by assistant + latest user -> skips (NoSafeNoteSlot)
        let anth_asst_only = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "system": [{"type": "text", "text": "Orig sys", "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "cached", "cache_control": {"type": "ephemeral"}}]},
                {"role": "assistant", "content": verbose_hist},
                {"role": "user", "content": "请总结"}
            ]
        }))
        .unwrap();
        let res = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &anth_asst_only,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(res.modified_body.is_none());
        assert!(
            res.metrics
                .skip_reasons
                .contains(&"no_safe_note_slot".to_string())
        );

        // 2. Anthropic: cache boundary followed by tool_result + latest user -> skips without mutating tool_result
        let anth_tool_only = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {"p": "a"}, "cache_control": {"type": "ephemeral"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": verbose_hist}]},
                {"role": "user", "content": "继续"}
            ]
        }))
        .unwrap();
        let res_tool = optimize_request(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &anth_tool_only,
            "claude-sonnet-4",
            None,
            &cache,
        );
        assert!(res_tool.modified_body.is_none());

        // 3. OpenAI Chat: cache boundary followed by tool + compressed user + latest user ->
        // inserts standalone system item AFTER tool and BEFORE user, keeping tool & orig system intact!
        let oai_chat_tool = serde_json::to_vec(&serde_json::json!({
            "model": "gpt-4.1",
            "messages": [
                {"role": "system", "content": "Original system stays untouched."},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{}"}}], "cache_control": {"type": "ephemeral"}},
                {"role": "tool", "tool_call_id": "c1", "content": "status=429"},
                {"role": "user", "content": verbose_hist},
                {"role": "user", "content": "请继续实现。"}
            ]
        }))
        .unwrap();
        let orig_chat: Value = serde_json::from_slice(&oai_chat_tool).unwrap();
        let res_chat = optimize_request(
            AdapterKind::OpenAiChat,
            BabelTeleMode::Direct,
            &oai_chat_tool,
            "gpt-4.1",
            None,
            &cache,
        );
        let out_chat: Value = serde_json::from_slice(&res_chat.modified_body.unwrap()).unwrap();
        assert_eq!(out_chat["messages"][0], orig_chat["messages"][0]);
        assert_eq!(out_chat["messages"][1], orig_chat["messages"][1]);
        assert_eq!(out_chat["messages"][2], orig_chat["messages"][2]);
        assert_eq!(out_chat["messages"][3]["role"], "system");
        assert!(
            out_chat["messages"][3]["content"]
                .as_str()
                .unwrap()
                .contains("@out=zh-CN")
        );
        assert!(
            out_chat["messages"][4]["content"]
                .as_str()
                .unwrap()
                .starts_with("#BT ")
        );
        assert_eq!(out_chat["messages"][5], orig_chat["messages"][4]);

        // 4. OpenAI Chat: cache boundary followed by assistant -> standalone system placed AFTER assistant
        let oai_chat_asst = serde_json::to_vec(&serde_json::json!({
            "model": "gpt-4.1",
            "messages": [
                {"role": "user", "content": "cached turn", "cache_control": {"type": "ephemeral"}},
                {"role": "assistant", "content": verbose_hist},
                {"role": "user", "content": "请总结"}
            ]
        }))
        .unwrap();
        let res_chat_asst = optimize_request(
            AdapterKind::OpenAiChat,
            BabelTeleMode::Direct,
            &oai_chat_asst,
            "gpt-4.1",
            None,
            &cache,
        );
        let out_chat_asst: Value =
            serde_json::from_slice(&res_chat_asst.modified_body.unwrap()).unwrap();
        assert_eq!(out_chat_asst["messages"][1]["role"], "assistant");
        assert!(
            !out_chat_asst["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("@out=")
        );
        assert_eq!(out_chat_asst["messages"][2]["role"], "system");
        assert_eq!(out_chat_asst["messages"][3]["content"], "请总结");

        // 5. OpenAI Responses: instructions untouched, standalone `developer` item placed after function_call_output
        let oai_resp = serde_json::to_vec(&serde_json::json!({
            "model": "gpt-4.1",
            "instructions": "Keep original developer instructions intact.",
            "input": [
                {"type": "function_call", "call_id": "fc1", "name": "read", "arguments": "{}", "cache_control": {"type": "ephemeral"}},
                {"type": "function_call_output", "call_id": "fc1", "output": "ok"},
                {"role": "user", "content": verbose_hist},
                {"role": "user", "content": "给出实现建议"}
            ]
        }))
        .unwrap();
        let orig_resp: Value = serde_json::from_slice(&oai_resp).unwrap();
        let res_resp = optimize_request(
            AdapterKind::OpenAiResponses,
            BabelTeleMode::Direct,
            &oai_resp,
            "gpt-4.1",
            None,
            &cache,
        );
        let out_resp: Value = serde_json::from_slice(&res_resp.modified_body.unwrap()).unwrap();
        assert_eq!(out_resp["instructions"], orig_resp["instructions"]);
        assert_eq!(out_resp["input"][0], orig_resp["input"][0]);
        assert_eq!(out_resp["input"][1], orig_resp["input"][1]);
        assert_eq!(out_resp["input"][2]["role"], "developer");
        assert!(
            out_resp["input"][2]["content"]
                .as_str()
                .unwrap()
                .contains("@out=zh-CN")
        );
        assert!(
            out_resp["input"][3]["content"]
                .as_str()
                .unwrap()
                .starts_with("#BT ")
        );
        assert_eq!(out_resp["input"][4], orig_resp["input"][3]);
    }

    #[tokio::test]
    async fn llm_compressor_pipeline_caches_handles_fallbacks_and_skips_paid_calls_in_observe() {
        let cache = BabelTeleCache::default();
        let opts = BabelTeleOptions {
            compression_backend: BabelTeleCompressionBackend::Llm,
            llm_min_segment_tokens: 40,
            compressor_model: Some("deepseek-v4.1-flash".to_string()),
            decoder_model: None,
        };
        let raw = serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 512,
            "system": "System instructions stay intact.",
            "messages": [
                {
                    "role": "user",
                    "content": "你好，麻烦帮我确认一下：我们前面讨论并确认了在当前工作区下，只有 GET、HEAD、OPTIONS 可以重试，POST、PUT、PATCH、DELETE 不允许重试。默认指数退避从 500ms 开始，最大退避时间为 30 秒，绝对不要引入任何第三方依赖库。非常感谢！"
                },
                {
                    "role": "user",
                    "content": "请实现重试策略。"
                }
            ]
        }))
        .unwrap();

        let mock = MockCompressorTransport::ok(
            "#BT only:GET|HEAD|OPTIONS=>retry | !ban:POST|PUT|PATCH|DELETE|3rd_party_deps | exp_backoff=500ms<=30s",
            160,
            26,
            95,
        );

        // 1. OBSERVE must NEVER make paid LLM compressor calls.
        let obs = optimize_request_with_options(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Observe,
            &opts,
            &raw,
            "claude-sonnet-4",
            None,
            Some((1.0, 2.0)),
            &cache,
            Some(&mock),
        )
        .await;
        assert_eq!(mock.call_count(), 0);
        assert!(obs.modified_body.is_none());
        assert_eq!(obs.metrics.compressor_status, "skipped_observe");

        // 2. Mode A2 (Direct + LLM Compressor): cold call executes once, saves net tokens.
        let first = optimize_request_with_options(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &opts,
            &raw,
            "claude-sonnet-4",
            None,
            Some((1.0, 2.0)),
            &cache,
            Some(&mock),
        )
        .await;
        assert_eq!(mock.call_count(), 1);
        assert!(first.metrics.compressed);
        assert_eq!(
            first.metrics.compression_backend,
            BabelTeleCompressionBackend::Llm
        );
        assert!(first.metrics.compressor_executed);
        assert_eq!(first.metrics.compressor_calls, 1);
        assert_eq!(first.metrics.compressor_status, "executed");
        assert_eq!(
            first.metrics.compressor_reasoning_status.as_deref(),
            Some("disabled_param")
        );
        assert_eq!(first.metrics.compressor_tokens_in, Some(160));
        assert_eq!(first.metrics.compressor_tokens_out, Some(26));
        assert!(first.metrics.net_estimated_saved_tokens > 0);
        assert!(first.metrics.compressor_cost_estimate.unwrap() > 0.0);

        // 3. Repeat identical request hits LRU cache (zero extra compressor calls).
        let second = optimize_request_with_options(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &opts,
            &raw,
            "claude-sonnet-4",
            None,
            Some((1.0, 2.0)),
            &cache,
            Some(&mock),
        )
        .await;
        assert_eq!(
            mock.call_count(),
            1,
            "cache hit must avoid duplicate LLM compressor call"
        );
        assert!(second.metrics.compressed);
        assert!(!second.metrics.compressor_executed);
        assert_eq!(second.metrics.compressor_status, "cache_hit");
        assert_eq!(second.metrics.cache_hits, 1);

        // 4. Timeout & error fallbacks keep original request untouched.
        let fresh_cache = BabelTeleCache::default();
        let timeout_mock = MockCompressorTransport::timeout();
        let timed_out = optimize_request_with_options(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Decoder,
            &opts,
            &raw,
            "claude-sonnet-4",
            None,
            None,
            &fresh_cache,
            Some(&timeout_mock),
        )
        .await;
        assert!(timed_out.modified_body.is_none());
        assert!(!timed_out.decoder_eligible);
        assert_eq!(timed_out.metrics.compressor_status, "timeout_fallback");
        assert!(
            timed_out
                .metrics
                .skip_reasons
                .contains(&"compressor_timeout".to_string())
        );

        // 5. Hard Anchor fallback (drops 500ms/30s) -> fails closed and keeps original request.
        let lossy_cache = BabelTeleCache::default();
        let lossy_mock = MockCompressorTransport::ok("#BT GET retry only", 140, 10, 40);
        let lossy = optimize_request_with_options(
            AdapterKind::AnthropicMessages,
            BabelTeleMode::Direct,
            &opts,
            &raw,
            "claude-sonnet-4",
            None,
            None,
            &lossy_cache,
            Some(&lossy_mock),
        )
        .await;
        assert!(lossy.modified_body.is_none());
        assert_eq!(lossy.metrics.compressor_status, "anchor_fallback");
        assert_eq!(lossy.metrics.anchor_fallback_count, 1);
    }

    #[tokio::test]
    async fn mode_b_propagates_honest_decoder_reasoning_status() {
        let mock = MockDecoderTransport::ok_with_reasoning(
            "仅允许 GET 重试。",
            40,
            12,
            18,
            "ignored_still_thinking",
        );
        let base_metrics = BabelTeleMetrics {
            mode: BabelTeleMode::Decoder,
            effective_mode: "decoder".into(),
            decoder_status: "pending".into(),
            ..BabelTeleMetrics::default()
        };
        let resp = serde_json::to_vec(&serde_json::json!({
            "id": "msg_rs",
            "type": "message",
            "role": "assistant",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "#BT[@out=zh-CN] only:GET=>retry"}],
            "usage": {"input_tokens": 50, "output_tokens": 10}
        }))
        .unwrap();

        let ModeBResponseOutcome::Decoded { metrics, .. } = process_mode_b_json_response(
            AdapterKind::AnthropicMessages,
            "deepseek-v4.1-flash",
            UserLanguage::ZhCn,
            &resp,
            base_metrics,
            Some((1.0, 2.0)),
            &mock,
        )
        .await
        else {
            panic!("expected decoded");
        };
        assert_eq!(
            metrics.decoder_reasoning_status.as_deref(),
            Some("ignored_still_thinking")
        );
        assert!(metrics.decoder_cost_estimate.unwrap() > 0.0);
    }
}
