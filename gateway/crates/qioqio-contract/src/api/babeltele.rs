//! BabelTele configuration and metrics wire types.

use super::request_log::UsageQuality;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 实验性 BabelTele 上下文优化模式（默认 Off）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BabelTeleMode {
    #[default]
    Off,
    Observe,
    Direct,
    Decoder,
}

/// 实验性 BabelTele 压缩引擎后端（默认 Deterministic）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BabelTeleCompressionBackend {
    #[default]
    Deterministic,
    Llm,
}

const fn default_llm_min_segment_tokens() -> u64 {
    2000
}

/// 实验性 BabelTele 全局运行选项（持久化在 `settings.json`，不改变默认 OFF 策略）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BabelTeleOptions {
    pub compression_backend: BabelTeleCompressionBackend,
    #[serde(default = "default_llm_min_segment_tokens")]
    pub llm_min_segment_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_model: Option<String>,
}

impl Default for BabelTeleOptions {
    fn default() -> Self {
        Self {
            compression_backend: BabelTeleCompressionBackend::Deterministic,
            llm_min_segment_tokens: default_llm_min_segment_tokens(),
            compressor_model: None,
            decoder_model: None,
        }
    }
}

/// 实验性 BabelTele 请求级元数据（只含统计与状态，不含正文/凭据）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BabelTeleMetrics {
    pub mode: BabelTeleMode,
    #[serde(default)]
    pub compression_backend: BabelTeleCompressionBackend,
    pub effective_mode: String,
    pub compressed: bool,
    pub compressed_segments: u32,
    pub skipped_segments: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_reasons: Vec<String>,
    pub original_estimated_tokens: u64,
    pub compressed_estimated_tokens: u64,
    #[serde(default)]
    pub protocol_note_estimated_tokens: u64,
    #[serde(default)]
    pub net_estimated_saved_tokens: i64,
    pub saved_ratio: f64,
    pub compile_duration_ms: u64,
    pub cache_hits: u32,
    pub cache_misses: u32,
    pub anchors_total: u32,
    pub anchors_preserved: u32,
    pub anchor_fallback_count: u32,
    #[serde(default)]
    pub compressor_executed: bool,
    #[serde(default)]
    pub compressor_calls: u32,
    #[serde(default)]
    pub compressor_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_reasoning_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_tokens_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_usage_quality: Option<UsageQuality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor_cost_estimate: Option<f64>,
    pub decoder_executed: bool,
    pub decoder_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_reasoning_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_tokens_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_tokens_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_usage_quality: Option<UsageQuality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decoder_cost_estimate: Option<f64>,
}

/// BabelTele 有界本地缓存统计（`GET /api/experimental/babeltele`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BabelTeleCacheStats {
    pub entries: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// 实验性 BabelTele 按 Agent 配置快照（`GET /api/experimental/babeltele`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BabelTeleConfigSnapshot {
    pub agents: BTreeMap<String, BabelTeleMode>,
    pub cache: BabelTeleCacheStats,
    #[serde(default)]
    pub options: BabelTeleOptions,
}

/// `PATCH /api/experimental/babeltele` 请求体（单个 Agent 或批量映射/选项）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BabelTeleConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<BabelTeleMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<BTreeMap<String, BabelTeleMode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<BabelTeleOptions>,
}
