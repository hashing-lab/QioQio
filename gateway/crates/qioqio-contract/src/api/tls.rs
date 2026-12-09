//! TLS observation and configuration wire types.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 入站客户端 TLS ClientHello / QUIC Initial 被动指纹观测（metadata-only，零原始握手字节）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngressTlsInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja3_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sni_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// `"captured"` | `"not_tls"` | `"incomplete"` | `"malformed"` | `"unsupported"` | `"timeout"` | `"not_observed"`
    pub capture_status: String,
    /// `"frontend_connect_mitm"` | `"frontend_connect_passthrough"` | `"frontend_http"` | `"quic_initial"` | `"unknown"`
    pub capture_point: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parser_version: Option<String>,
}

/// Egress TLS Profile 失败处理策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressTlsFallbackMode {
    /// 所选指纹无法构造、证书校验不通过或握手失败时明确报错，不回退。
    #[default]
    Strict,
    /// 仅在**尚未向任何上游提交请求字节**时允许退回标准传输并完整记录原因；
    /// 已发送请求（尤其计费 POST）后绝不自动重发。
    Compatibility,
}

/// 自定义 Egress TLS / HTTP2 Profile 参数（无 HTTP 头覆盖）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EgressTlsCustomConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alpn: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_tls_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tls_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cipher_list: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curves_list: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sigalgs_list: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grease: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permute_extensions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h2_initial_window_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h2_max_frame_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h2_enable_push: Option<bool>,
}

const fn default_binding_enabled() -> bool {
    true
}

fn default_standard_profile() -> String {
    "standard".to_string()
}

/// 绑定在具体 Egress Provider / Endpoint / Host 上的 TLS Profile（独立于 Ingress 指纹）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EgressTlsProfileBinding {
    #[serde(default = "default_binding_enabled")]
    pub enabled: bool,
    #[serde(default = "default_standard_profile")]
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<EgressTlsCustomConfig>,
    #[serde(default)]
    pub fallback_mode: EgressTlsFallbackMode,
}

impl Default for EgressTlsProfileBinding {
    fn default() -> Self {
        Self {
            enabled: true,
            profile: default_standard_profile(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Strict,
        }
    }
}

/// 单次请求的 Egress TLS Profile 实际执行观测字段（metadata-only）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressTlsExecutionInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    pub configured_profile: String,
    pub actual_transport: String,
    pub actual_profile: String,
    pub fallback_mode: EgressTlsFallbackMode,
    pub fallback_triggered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negotiated_alpn: Option<String>,
    pub status: String,
}

/// `GET /api/fingerprints/egress` 快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressTlsConfigSnapshot {
    pub profiles: BTreeMap<String, EgressTlsProfileBinding>,
    pub available_presets: Vec<String>,
}

/// `PATCH /api/fingerprints/egress` 请求体。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressTlsConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<EgressTlsProfileBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<BTreeMap<String, EgressTlsProfileBinding>>,
}
