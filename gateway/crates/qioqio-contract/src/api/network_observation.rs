//! Network observations, watchdog, and compatibility wire types.

use super::agents::AttributionConfidence;
use super::health::HealthState;
use super::tls::IngressTlsInfo;
use serde::{Deserialize, Serialize};

/// 融合归因来源（严格按优先级从强到弱排序，弱指纹绝不进入策略路由键）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionFusionSource {
    /// 本机 PID / Socket / Launch 等强验证归因。
    Authoritative,
    /// 用户针对某个 JA4 显式设定的手工绑定（弱辅助）。
    ManualBinding,
    /// 该 JA4 仅在单个非 unknown 应用上被观察过（弱启发式）。
    UniqueFingerprint,
    /// 该 JA4 已被多个应用/运行时共享观察过（碰撞，拒绝升权，展示候选）。
    SharedFingerprint,
    /// 未能归因。
    #[default]
    Unknown,
}

/// 归因证据层级（UI 明确区分 Verified / Inferred / Unknown）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionTier {
    Verified,
    Inferred,
    #[default]
    Unknown,
}

/// 单条归因证据条目（只增补，不伪造权威身份）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttributionEvidenceItem {
    pub kind: String,
    pub tier: AttributionTier,
    pub value: String,
}

/// 请求级融合应用归因视图（独立于 PolicyEvaluator 的 `AppIdentity.stable_key`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationAttribution {
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub attribution_source: AttributionFusionSource,
    pub confidence: AttributionConfidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja4: Option<String>,
    #[serde(default)]
    pub ambiguous: bool,
    #[serde(default)]
    pub conflict: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_apps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    /// Stage 08：UI 清晰展示层级（Verified / Inferred / Unknown）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<AttributionTier>,
    /// Stage 08：支撑本次归因结论的多维证据明细。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<AttributionEvidenceItem>,
}

/// 单个 JA4 的历史观测画像记录。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FingerprintProfileRecord {
    pub ja4: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ja3_samples: Vec<String>,
    #[serde(default)]
    pub observed_apps: Vec<String>,
    #[serde(default)]
    pub total_observations: u64,
    #[serde(default)]
    pub last_seen_at: f64,
    #[serde(default)]
    pub ambiguous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_app: Option<String>,
}

/// 用户针对某 JA4 的手工应用绑定。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualFingerprintBinding {
    pub ja4: String,
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub updated_at: f64,
}

/// `PUT /api/fingerprints/bindings` 请求体。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualBindingUpsert {
    pub ja4: String,
    pub app_name: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// 运行时 QUIC Initial 指纹采集能力声明（绝不虚报未挂载的能力，严格分离指纹识别与 HTTP/3 MITM 状态）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicCaptureCapability {
    pub status: String,
    pub parser_ready: bool,
    pub live_capture_active: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mitm_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen_addr: Option<String>,
}

/// `GET /api/fingerprints/profiles` 快照响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FingerprintProfilesSnapshot {
    pub profiles: Vec<FingerprintProfileRecord>,
    pub manual_bindings: Vec<ManualFingerprintBinding>,
    pub quic_capability: QuicCaptureCapability,
}

/* ------------------------------------------------------------------ */
/* 1.13 Network Compatibility, QUIC, Watchdog & Coexistence (Stage 08) */
/* ------------------------------------------------------------------ */

/// 单次 QUIC / JA4 QUIC 观测样本记录（指纹识别状态与 MITM 状态严格分离）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicObservationRecord {
    pub id: String,
    pub observed_at: f64,
    pub peer_addr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_version: Option<String>,
    /// `"captured"` | `"incomplete"` | `"parse_failed"` | `"unsupported_version"` | `"insufficient_key_material"`
    pub fingerprint_status: String,
    /// `"passthrough_only"`（明确标注未进行 HTTP/3 MITM 解密）
    pub mitm_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sni_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 运行时 QUIC 观测与安全透传状态汇总。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicRuntimeSnapshot {
    pub capability: QuicCaptureCapability,
    pub packets_forwarded: u64,
    pub packets_captured: u64,
    #[serde(default)]
    pub non_quic_packets: u64,
    #[serde(default)]
    pub upstream_send_errors: u64,
    pub parse_failures: u64,
    pub unsupported_versions: u64,
    pub insufficient_key_material: u64,
    #[serde(default)]
    pub recent_observations: Vec<QuicObservationRecord>,
}

/// `POST /api/network/quic/inspect` 请求体（一组连续或乱序的 QUIC UDP 数据报 hex）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicInspectRequest {
    #[serde(default)]
    pub datagrams_hex: Vec<String>,
}

/// `POST /api/network/quic/inspect` 响应（明确区分指纹提取结果与 passthrough-only 状态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicInspectResponse {
    pub fingerprint_status: String,
    pub mitm_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_version_raw: Option<u32>,
    pub ingress_tls: IngressTlsInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// TLS Pinning / CA 拒绝握手失败记录（安全建议固定为透传，绝不绕过 Pinning）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsPinningHostEvent {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub classification: String,
    pub detail: String,
    pub action: String,
    pub observed_at: f64,
}

/// TLS 兼容性策略与诊断快照。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsCompatibilitySnapshot {
    pub pinning_policy: String,
    #[serde(default)]
    pub available_egress_presets: Vec<String>,
    #[serde(default)]
    pub egress_impersonation_modes: Vec<String>,
    #[serde(default)]
    pub handshake_failures: Vec<TlsPinningHostEvent>,
}

/// 上游代理探测与故障分类诊断结果。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamProbeDiagnostic {
    pub target: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub checked_at: f64,
}

/// 上游共存（Clash / Mihomo / Direct）与连接 Epoch 状态。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamCoexistenceStatus {
    pub configured_upstream: String,
    pub resolved_upstream: String,
    pub current_epoch: u64,
    pub established_connection_migration: String,
    #[serde(default)]
    pub loop_guard_ports: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe: Option<UpstreamProbeDiagnostic>,
}

/// Watchdog 防抖、RPC 瞬态免疫与恢复审计快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogStatusSnapshot {
    pub state: HealthState,
    pub failure_threshold: u32,
    pub consecutive_health_failures: u32,
    pub transient_rpc_errors: u64,
    pub min_action_interval_secs: f64,
    pub external_conflict_detected: bool,
    pub last_decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_action_at: Option<f64>,
}

impl Default for WatchdogStatusSnapshot {
    fn default() -> Self {
        Self {
            state: HealthState::Ok,
            failure_threshold: 3,
            consecutive_health_failures: 0,
            transient_rpc_errors: 0,
            min_action_interval_secs: 10.0,
            external_conflict_detected: false,
            last_decision: "healthy".to_string(),
            last_action_reason: None,
            last_action_at: None,
        }
    }
}

/// 分平台网络兼容与实测覆盖说明（如实标记未测项）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformNetworkCapability {
    pub platform: String,
    pub takeover_mechanism: String,
    pub process_attribution: String,
    pub quic_capture_support: String,
    pub ca_trust_policy: String,
    pub test_coverage: String,
    pub notes: String,
}

/// `GET /api/network/compatibility` 汇总快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkCompatibilitySnapshot {
    pub contract_version: u32,
    pub watchdog: WatchdogStatusSnapshot,
    pub quic: QuicRuntimeSnapshot,
    pub tls: TlsCompatibilitySnapshot,
    pub upstream: UpstreamCoexistenceStatus,
    #[serde(default)]
    pub platform_matrix: Vec<PlatformNetworkCapability>,
}
