//! Service, proxy, and runtime health wire types.

use crate::ports::{
    DEFAULT_FRONTEND_PORT, DEFAULT_GATEWAY_PORT, DEFAULT_MITM_PORT, DEFAULT_SOCKS_PORT,
};
use crate::version::CONTRACT_VERSION;
use serde::{Deserialize, Serialize};

fn default_contract_version() -> u32 {
    CONTRACT_VERSION
}

/// 回复体携带的契约版本字段（默认 1，序列化恒出现）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractVersion {
    #[serde(rename = "contractVersion", default = "default_contract_version")]
    pub contract_version: u32,
}

impl Default for ContractVersion {
    fn default() -> Self {
        Self {
            contract_version: CONTRACT_VERSION,
        }
    }
}

/* ------------------------------------------------------------------ */
/* 1.1 RuntimeStatus                                                   */
/* ------------------------------------------------------------------ */

/// 组件健康四态（契约 §1.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Ok,
    Degraded,
    Down,
    Disabled,
}

/// 可监听组件的健康条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentHealth {
    pub state: HealthState,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// 系统代理健康（契约 §1.1 `systemProxy`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyHealth {
    pub state: HealthState,
    /// 被接管的网络服务名列表。
    pub services: Vec<String>,
    /// 检测到外部变更时为 true。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_change: Option<bool>,
}

/// 上游（Clash/直连）健康。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamHealth {
    pub state: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Internet 可达性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternetHealth {
    pub state: HealthState,
}

/// Watchdog 健康。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogHealth {
    pub state: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// 运行时 phase（对齐 Recovery Journal phase 词表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePhase {
    Stopped,
    ServicesOnly,
    Applied,
    Active,
    Stopping,
    Restored,
    Failed,
    ExternalChange,
}

/// Daemon 构建与运行态身份信息（用于前后端版本一致性和旧版 Daemon 识别）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBuildInfo {
    pub version: String,
    pub git_sha: String,
    pub build_id: String,
    pub build_profile: String,
    pub build_timestamp: u64,
    pub api_revision: u32,
    /// Deterministic scoped source-tree fingerprint (16-hex SHA-256) independent of SemVer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_fingerprint: Option<String>,
    /// SHA-256 hex digest of the running executable captured once at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_addr: Option<String>,
}

/// 运行时各组件独立状态（契约 §1.1 canonical RuntimeStatus）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub contract_version: u32,
    pub gateway: ComponentHealth,
    /// HTTP Proxy Frontend（默认 18080）。
    pub frontend: ComponentHealth,
    /// SOCKS5 Frontend（默认 18083；未实现前恒 disabled）。
    pub socks: ComponentHealth,
    /// 内部 MITM（默认 18081，不出现在普通 UI）。
    pub mitm: ComponentHealth,
    pub system_proxy: SystemProxyHealth,
    pub upstream: UpstreamHealth,
    pub internet: InternetHealth,
    pub watchdog: WatchdogHealth,
    pub phase: RuntimePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonBuildInfo>,
}

impl RuntimeStatus {
    /// 以契约版本 1 与全 disabled 组件构造骨架（daemon 逐项填充）。
    pub fn skeleton(phase: RuntimePhase) -> Self {
        let disabled = |port: u16| ComponentHealth {
            state: HealthState::Disabled,
            port,
            pid: None,
        };
        Self {
            contract_version: CONTRACT_VERSION,
            gateway: disabled(DEFAULT_GATEWAY_PORT),
            frontend: disabled(DEFAULT_FRONTEND_PORT),
            socks: disabled(DEFAULT_SOCKS_PORT),
            mitm: disabled(DEFAULT_MITM_PORT),
            system_proxy: SystemProxyHealth {
                state: HealthState::Disabled,
                services: Vec::new(),
                external_change: None,
            },
            upstream: UpstreamHealth {
                state: HealthState::Disabled,
                url: None,
            },
            internet: InternetHealth {
                state: HealthState::Disabled,
            },
            watchdog: WatchdogHealth {
                state: HealthState::Disabled,
                pid: None,
            },
            phase,
            daemon: None,
        }
    }
}

/* ------------------------------------------------------------------ */
/* §5.5 HealthSummary（/api/health 的缓存分项摘要）                     */
/* ------------------------------------------------------------------ */

/// `/api/health` 的 `summary`：只含缓存分项状态，不含 argv/journal/文件路径/
/// 探测明细（plan §5.5）。全部字段可选——缓存未就绪时如实缺席。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mitm: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_proxy: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<HealthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RuntimePhase>,
}

/// legacy `/api/health` 响应（契约 §3.1；`checked_at` 保持 snake_case）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LegacyHealth {
    pub status: LegacyHealthStatus,
    pub service: String,
    pub pid: u32,
    /// legacy 端点报 unix 秒浮点数（schema.ts 注释；新端点一律 unix ms）。
    pub checked_at: f64,
    /// 缓存分项摘要（plan §5.5）。
    pub summary: HealthSummary,
    /// 契约 §0：legacy 响应追加 contractVersion。
    #[serde(rename = "contractVersion", default = "default_contract_version")]
    pub contract_version: u32,
    /// 构建与版本信息（匿名接口只暴露非敏感版本/构建信息与 loopback 控制端口）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonBuildInfo>,
}

/// legacy health 顶层状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacyHealthStatus {
    Ok,
    Degraded,
}
