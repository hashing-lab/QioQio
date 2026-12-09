//! Canonical API 类型（docs/implementation/00-api-contract.md §1–§3；UI 镜像
//! `app/src/lib/api/schema.ts`）。
//!
//! 字段命名逐段对齐契约文档：
//! - 顶层 JSON 一律 camelCase（`contractVersion` / `systemProxy` / `launchPool`…）；
//! - 例外：legacy `/api/health` 的 `checked_at` 保持 snake_case（schema.ts `LegacyHealth`）；
//! - 可选字段用 `Option` + 缺省省略（JSON 中缺席而非 `null`；Python 归档会输出
//!   `null`，Rust 端以缺席为准，UI 的 `field?: T` 两种都接受）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ports::{
    DEFAULT_FRONTEND_PORT, DEFAULT_GATEWAY_PORT, DEFAULT_MITM_PORT, DEFAULT_SOCKS_PORT, PortsConfig,
};
use crate::version::CONTRACT_VERSION;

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

/* ------------------------------------------------------------------ */
/* 1.2 IngressMode                                                     */
/* ------------------------------------------------------------------ */

/// 接入方式（可并存，非单选）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressMode {
    SystemProxy,
    CliWrapper,
    ConsoleLaunch,
    NetworkExtension,
}

/// 单个接入方式的意图/实际状态（契约 §1.2 `IngressState`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngressState {
    pub mode: IngressMode,
    /// 用户意图。
    pub enabled: bool,
    /// 运行时实际生效。
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 1.3 Agent / 1.4 LaunchSession                                       */
/* ------------------------------------------------------------------ */

/// 归因置信度。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionConfidence {
    Authoritative,
    BestEffort,
    #[default]
    Unknown,
}

/// 归因来源（与 discovery KNOWN_SOURCES 对齐）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionSource {
    ConsoleLaunch,
    CliWrapper,
    NetworkExtension,
    SocketAttribution,
    SiteAdapter,
    Manual,
    #[default]
    Unknown,
}

/// Agent 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    App,
    Cli,
    Web,
    Custom,
    Unknown,
}

/// Web Agent 协议支持级别（严格区分「已支持注册」与「已具备协议增强能力」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebProtocolCapability {
    RegistrationOnly,
    ObservedTrafficOnly,
    SiteAdapterReadOnly,
    SiteAdapterEnhanced,
}

/// canonical Agent（契约 §1.3；`id = "app-" + sha1(stableKey)[:16]`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    /// `launch:|exec:<script>|signing:|bundle:|exec:|pid:` 前缀稳定身份。
    pub stable_key: String,
    pub name: String,
    pub kind: AgentKind,
    /// executablePath。
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_identifier: Option<String>,
    pub running: bool,
    pub pids: Vec<u32>,
    /// 该 Agent 实际经过的入口（可多个）。
    pub ingress_sources: Vec<IngressMode>,
    pub attribution: Attribution,
    pub pinned: bool,
    pub hidden_from_dock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<f64>,
    /// UI 选择态（`inherit` = 无覆盖，落到默认规则）。
    pub strategy_override: StrategyKind,
    /// 观测信息（只读）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_models: Option<Vec<String>>,
    /// 当前实际/配置使用的模型（只读：来自生效路由规则、最近观测流量或本机 Agent 配置）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    /// `current_model` 来源：`route_rule` / `default_rule` / `observed` / `local_config`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model_source: Option<String>,
    /// 当前启用的模型/路由 Profile ID（仅路由策略预设，绝不触及凭据或系统代理）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    /// 配置来源（如 builtin_adapter / manual / converted_unknown / cli_shim）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_source: Option<String>,
    /// 配置健康状态（ok / config_only / missing / degraded / unconfigured / unknown）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_health: Option<String>,
    /// 真实可执行文件或应用包是否存在（区分真实可执行文件与仅配置目录发现）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_exists: Option<bool>,
    /// 安装状态（installed / config_only / missing / manual）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_state: Option<String>,
    /// 接入识别粒度与边界披露（例如 Desktop System Proxy 说明）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_note: Option<String>,
    /// 活跃/近期观测到的进程实例（按 PID + process_start_time 区分，防 PID 复用串号）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<Vec<AgentInstance>>,
    /// 该 Agent 访问过的 LLM Endpoint 观测汇总。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_endpoints: Option<Vec<ObservedEndpoint>>,
    /// Web Agent 规范入口 URL（仅 `kind = web` 时使用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    /// Web Agent 关联的真实业务域名及 API Host 集合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_domains: Option<Vec<String>>,
    /// Web Agent Favicon URL（仅作图标元数据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    /// 匹配的 Builtin Site Adapter ID（如 `deepseek_web` / `chatgpt_web`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_adapter_id: Option<String>,
    /// Web Agent 协议能力等级：显式区分模板注册、被动观测与协议增强。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_capability: Option<WebProtocolCapability>,
    /// 是否显式授权 MITM 与内容增强（注册 Web Agent 默认 false，绝不自动放开全部域名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mitm_authorized: Option<bool>,
    /// Capability Center 联动策略（如 `inherit` / `enabled` / `disabled`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_policy: Option<String>,
}

/// Agent 进程实例（Process Identity 级观测，PID + start_time 共同标识）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstance {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    pub executable: String,
    pub ingress: IngressMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    pub alive: bool,
    pub last_seen_at: f64,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// Agent 观测到的 Endpoint 汇总（host + endpointId + 次数）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedEndpoint {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    pub requests: u64,
    pub last_seen_at: f64,
}

/// Agent 模型/路由配置 Profile（仅覆盖策略，不改动凭据或系统代理）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub strategy: Strategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
}

/// 归因三元组（契约 §1.3 `attribution`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub source: AttributionSource,
    pub confidence: AttributionConfidence,
}

/// Launch 会话状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchSessionStatus {
    Running,
    Exited,
    Stopped,
}

/// 端口来源：`pool` = 受控池；`ephemeral` = 池满回退的临时端口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchPortSource {
    Pool,
    Ephemeral,
}

/// Launch 会话（契约 §1.4；args 已脱敏）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchSession {
    pub id: String,
    pub root_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<f64>,
    pub executable: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// 动态池分配的 loopback 端口。
    pub proxy_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_source: Option<LaunchPortSource>,
    pub status: LaunchSessionStatus,
    pub descendants: Vec<u32>,
    pub source: LaunchSource,
    pub confidence: AttributionConfidence,
    /// RFC3339。
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<String>,
}

/// Launch 会话来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchSource {
    ConsoleLaunch,
    CliWrapper,
}

/* ------------------------------------------------------------------ */
/* 1.5 Strategy                                                        */
/* ------------------------------------------------------------------ */

/// 五策略词表（`inherit` 只是 UI 选择态，不是数据面决策）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    Inherit,
    Route,
    Keep,
    Passthrough,
    Bypass,
}

/// canonical 策略（discriminated union，`kind` 判别；契约 §1.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Strategy {
    Inherit,
    Route {
        model: String,
        #[serde(default)]
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_provider: Option<String>,
    },
    Keep,
    Passthrough,
    Bypass,
}

/// 规则/数据面动作：`Exclude<Strategy, { kind: "inherit" }>`（契约 §1.6）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RuleAction {
    Route {
        model: String,
        #[serde(default)]
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_provider: Option<String>,
    },
    #[default]
    Keep,
    Passthrough,
    Bypass,
}

impl RuleAction {
    /// 动作的策略词。
    pub fn kind(&self) -> StrategyKind {
        match self {
            RuleAction::Route { .. } => StrategyKind::Route,
            RuleAction::Keep => StrategyKind::Keep,
            RuleAction::Passthrough => StrategyKind::Passthrough,
            RuleAction::Bypass => StrategyKind::Bypass,
        }
    }

    /// route 动作的 (model, provider, fallback_provider)。
    pub fn route_parts(&self) -> (&str, &str, Option<&str>) {
        match self {
            RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => (model, provider, fallback_provider.as_deref()),
            _ => ("", "", None),
        }
    }
}

impl From<&RuleAction> for Strategy {
    fn from(action: &RuleAction) -> Self {
        match action {
            RuleAction::Route {
                model,
                provider,
                fallback_provider,
            } => Strategy::Route {
                model: model.clone(),
                provider: provider.clone(),
                fallback_provider: fallback_provider.clone(),
            },
            RuleAction::Keep => Strategy::Keep,
            RuleAction::Passthrough => Strategy::Passthrough,
            RuleAction::Bypass => Strategy::Bypass,
        }
    }
}

/* ------------------------------------------------------------------ */
/* 1.6 RuleMatch / Rule                                                */
/* ------------------------------------------------------------------ */

/// 规则匹配条件：非空字段全部按 fnmatch 通配命中（大小写不敏感）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMatch {
    /// stableKey 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// endpoint id 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// original model 通配（仅 request 阶段生效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// executable basename / app name 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
}

impl RuleMatch {
    /// 无任何约束（匹配一切）。
    pub fn is_empty(&self) -> bool {
        self.app.as_deref().unwrap_or("").is_empty()
            && self.endpoint.as_deref().unwrap_or("").is_empty()
            && self.model.as_deref().unwrap_or("").is_empty()
            && self.process.as_deref().unwrap_or("").is_empty()
    }
}

/// 规则来源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    Agent,
    #[default]
    Custom,
    Default,
}

/// canonical 有序规则（契约 §1.6）。`hits24h` 如实上报（本阶段恒 0）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub origin: RuleOrigin,
    /// 显式顺序；default 规则固定最后。
    pub order: i64,
    #[serde(rename = "match")]
    pub match_: RuleMatch,
    pub action: RuleAction,
    pub hits24h: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hit_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/* ------------------------------------------------------------------ */
/* 1.7 Endpoint                                                        */
/* ------------------------------------------------------------------ */

/// endpoint 支持的协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointProtocol {
    Https,
    Websocket,
}

/// endpoint 内的路由条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRoute {
    pub path: String,
    pub methods: Vec<String>,
    pub protocols: Vec<EndpointProtocol>,
}

/// canonical Endpoint（契约 §1.7；`custom=false` 为内置注册表条目）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub hosts: Vec<String>,
    pub ports: Vec<u16>,
    pub protocols: Vec<EndpointProtocol>,
    /// `openai_responses | openai_chat | anthropic | …`
    pub adapter: String,
    pub routes: Vec<EndpointRoute>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_true_bool")]
    pub custom: bool,
}

/* ------------------------------------------------------------------ */
/* 1.8 BypassRule / BypassSnapshot                                     */
/* ------------------------------------------------------------------ */

/// bypass 作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassScope {
    Global,
    App,
    Endpoint,
}

/// canonical bypass 规则（契约 §1.8）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BypassRule {
    #[serde(default)]
    pub id: String,
    pub scope: BypassScope,
    /// global/endpoint：fnmatch 通配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// endpoint 可选；TLS 终止后才能匹配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// scope=app。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_stable_key: Option<String>,
    /// scope=app 时可用策略。
    pub policy: BypassPolicyKind,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// app 级 bypass 规则可承载的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassPolicyKind {
    Bypass,
    Keep,
    Route,
}

/// `/api/bypass` 快照（契约 §3.6）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BypassSnapshot {
    /// global bypass host 列表。
    pub global: Vec<String>,
    pub endpoints: Vec<BypassRule>,
    pub apps: Vec<BypassRule>,
}

/* ------------------------------------------------------------------ */
/* 1.9 Provider / Model                                                */
/* ------------------------------------------------------------------ */

/// Provider 协议（kebab-case，契约 §1.9）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderProtocol {
    Anthropic,
    OpenaiChat,
    OpenaiResponses,
    Gemini,
    OpenaiCompat,
}

/// Provider 健康四态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealth {
    Ok,
    Degraded,
    Down,
    Unknown,
}

/// canonical Provider（**无密钥**：只有 `keyStored` 布尔，永不回显 Key）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: ProviderProtocol,
    pub hosts: Vec<String>,
    /// 只报布尔，永不回显 Key（ARCH §10）。
    pub key_stored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<bool>,
    pub enabled: bool,
    pub health: ProviderHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<f64>,
    /// $ per 1M tokens (in/out)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Model 能力声明（只有真实探测或验证后 `verified = true`，绝不伪造）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calling: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// 同名模型在不同 Provider 下的独立定价、上下文、API Family 与能力维度。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelEntry {
    pub provider_id: String,
    pub provider_model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_in_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_out_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_cache_read_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ModelCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_route: Option<bool>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
}

fn default_true_bool() -> bool {
    true
}

/// Model 目录条目（支持多 Provider 同一逻辑模型）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_route: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_entries: Option<Vec<ProviderModelEntry>>,
}

/// 官方订阅账号授权方式（仅官方 OAuth 2.0 PKCE 或 RFC 8628 Device Auth，绝不做客户端逆向/Cookie 窃取）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAuthMethod {
    OauthPkce,
    DeviceAuth,
}

/// 订阅账号认证状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAuthStatus {
    Active,
    Expiring,
    Expired,
    ReauthRequired,
    Revoked,
    Disabled,
    Pending,
    Error,
}

fn default_adapter_id() -> String {
    "generic_oauth".to_string()
}

fn default_availability() -> String {
    "pending".to_string()
}

/// 订阅账号单个额度时间窗口（百分比、请求次数或独立 Credits 不混合计算）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuotaWindow {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<f64>,
    #[serde(default)]
    pub unlimited: bool,
    #[serde(default)]
    pub stale: bool,
    pub known: bool,
}

/// 订阅账号额度（无法从官方来源获取时 `known = false` 且 `remaining`/`limit` 为 `None`，绝不估算冒充）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SubscriptionQuotaWindow>,
    pub known: bool,
}

impl Default for SubscriptionQuota {
    fn default() -> Self {
        Self {
            remaining: None,
            used: None,
            limit: None,
            unit: None,
            period: None,
            reset_at: None,
            plan_type: None,
            source: "unavailable".to_string(),
            updated_at: None,
            stale: false,
            last_error: None,
            windows: Vec::new(),
            known: false,
        }
    }
}

/// 订阅账号发现的模型记录（明确标注发现来源，绝不把本地推断伪装为官方返回）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionModelRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `"provider_discovered" | "local_alias" | "inferred"`
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_apis: Vec<String>,
    #[serde(default = "default_true_bool")]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

/// 订阅适配器统一配置表单字段定义（供 UI 通用渲染，无需按厂商硬编码独立页面）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAdapterFieldSchema {
    pub key: String,
    pub label: String,
    pub field_type: String,
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 已注册的订阅适配器能力描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAdapterDescriptor {
    pub adapter_id: String,
    pub provider_id: String,
    pub display_name: String,
    pub auth_methods: Vec<SubscriptionAuthMethod>,
    pub supports_model_discovery: bool,
    pub supports_quota_query: bool,
    pub supports_token_refresh: bool,
    #[serde(default)]
    pub config_schema: Vec<SubscriptionAdapterFieldSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// 官方订阅账号元数据（**无 Token 明文**：Access/Refresh Token 仅存隔离 Keychain）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionAccount {
    pub id: String,
    pub provider_id: String,
    #[serde(default = "default_adapter_id")]
    pub adapter_id: String,
    pub label: String,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default = "default_availability")]
    pub availability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    pub auth_method: SubscriptionAuthMethod,
    pub auth_status: SubscriptionAuthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<f64>,
    #[serde(default)]
    pub available_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_models: Vec<SubscriptionModelRecord>,
    pub health: ProviderHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<SubscriptionQuota>,
    pub token_stored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_discovery_at: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_config: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_authorize_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_token_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    pub created_at: f64,
    pub updated_at: f64,
}

/// `POST /api/subscriptions/{id}/auth/start` 响应（PKCE 授权地址或 RFC 8628 User Code）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceAuthStartResponse {
    pub account_id: String,
    pub auth_method: SubscriptionAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    pub state: String,
    pub expires_in_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_secs: Option<u64>,
}

/* ------------------------------------------------------------------ */
/* 1.9.1 Stage 04: Routing Groups, Strategies & Intent Routing        */
/* ------------------------------------------------------------------ */

/// 可解释路由策略（12 种）。每种策略均定义输入数据源、缺失数据处理、并列规则与回退语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RoutingStrategy {
    Fixed,
    #[default]
    InOrder,
    RoundRobin,
    Weighted,
    LeastUsed,
    SpeedFirst,
    CheapestFirst,
    SmallContextFirst,
    QuotaFirst,
    UseBeforeExpiry,
    FreeFirst,
    Drain,
}

fn default_weight_one() -> u32 {
    1
}

/* ------------------------------------------------------------------ */
/* 1.9.2 Stage 05: Session Affinity, Retry / Failover & Circuit       */
/* ------------------------------------------------------------------ */

/// Session Affinity 模式（5 种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AffinityMode {
    /// 根据缓存收益、健康与当前会话状态自动维持粘性（默认）。
    #[default]
    Auto,
    /// 同一 Session 固定候选账号 / Provider（不健康时允许切换）。
    Session,
    /// 同一轮请求内固定（跨请求不保持）。
    Turn,
    /// 明确关闭粘性。
    Off,
    /// 严格固定：目标不可用时报错拒绝，绝不静默切换。
    Strict,
}

/// Session Key 来源（透明标记是否退化到局部派生键，绝不假装存在全局精确会话 ID）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionKeySource {
    ExplicitHeader,
    ExplicitBody,
    LaunchSession,
    LocalDerived,
    #[default]
    None,
}

/// 请求失败细粒度分类（禁止把部分流输出 / 认证 / 客户端取消混为一般错误盲目重放）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    ConnectFailed,
    TlsHandshakeFailed,
    TlsVerifyFailed,
    HttpAuthError,
    HttpRateLimited,
    HttpServerError,
    HttpClientError,
    UpstreamTimeout,
    ResponseAborted,
    PartialStreamDelivered,
    ClientCancelled,
    ProtocolIncompatible,
}

/// 熔断器三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    #[default]
    Closed,
    Open,
    HalfOpen,
}

fn default_max_attempts() -> u8 {
    2
}
fn default_cooldown_secs() -> u64 {
    30
}
fn default_probe_limit() -> u32 {
    1
}

/// Failover 与安全重试策略（避免分层重试引发请求风暴，禁止部分流式输出后盲目重放）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailoverPolicy {
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u8,
    #[serde(default = "default_true_bool")]
    pub retry_on_connect_error: bool,
    #[serde(default = "default_true_bool")]
    pub retry_on_rate_limit: bool,
    #[serde(default = "default_true_bool")]
    pub retry_on_server_error: bool,
    #[serde(default)]
    pub retry_on_timeout: bool,
    #[serde(default)]
    pub allow_non_idempotent_retry: bool,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_probe_limit")]
    pub half_open_probe_limit: u32,
}

impl Default for FailoverPolicy {
    fn default() -> Self {
        Self {
            max_attempts: default_max_attempts(),
            retry_on_connect_error: true,
            retry_on_rate_limit: true,
            retry_on_server_error: true,
            retry_on_timeout: false,
            allow_non_idempotent_retry: false,
            cooldown_secs: default_cooldown_secs(),
            half_open_probe_limit: default_probe_limit(),
        }
    }
}

/// 单次尝试记录（每次候选选择、失败分类与切换理由）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptRecord {
    pub attempt: u8,
    pub candidate_id: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub latency_ms: f64,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Provider 熔断与渐进恢复状态快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCircuitSnapshot {
    pub provider_id: String,
    pub state: CircuitState,
    pub failure_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<f64>,
    pub probes_in_flight: u32,
    pub recovery_ramp_pct: u8,
}

/// RequestLog 携带的 Session Affinity 观测字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestAffinityInfo {
    pub mode: AffinityMode,
    pub hit: bool,
    pub session_key_source: SessionKeySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_limitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_candidate_id: Option<String>,
    #[serde(default)]
    pub switched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_reason: Option<String>,
}

/// Routing Group 单个候选目标（可绑定 Provider / Model / 官方订阅账号，或浅层嵌套子 Group）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_group_id: Option<String>,
    #[serde(default = "default_weight_one")]
    pub weight: u32,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub is_free: bool,
}

/// Routing Group 定义（支持版本冻结、优先级列表与确定性 fallback Group）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub strategy: RoutingStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub candidates: Vec<RoutingCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_group_id: Option<String>,
    #[serde(default)]
    pub affinity_mode: AffinityMode,
    #[serde(default)]
    pub failover_policy: FailoverPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Intent 规则匹配条件（只消费真实可获取请求元数据）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentMatchConditions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// 单个 Intent 分类定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentCategory {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub target_group_id: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
    #[serde(default)]
    pub match_conditions: IntentMatchConditions,
}

fn default_intent_timeout_ms() -> u64 {
    2000
}

/// 可选 Intent Routing 配置（默认关闭；分类模型与候选路由解耦）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentRouterConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_model_id: Option<String>,
    #[serde(default = "default_intent_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_group_id: Option<String>,
    #[serde(default)]
    pub session_intent_persistence: bool,
    #[serde(default = "default_true_bool")]
    pub minimize_input: bool,
    #[serde(default)]
    pub categories: Vec<IntentCategory>,
}

impl Default for IntentRouterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            classifier_provider_id: None,
            classifier_model_id: None,
            timeout_ms: default_intent_timeout_ms(),
            default_group_id: None,
            session_intent_persistence: false,
            minimize_input: true,
            categories: Vec::new(),
        }
    }
}

/// 被资格过滤器排除的候选及原因（可解释路由轨迹）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludedCandidate {
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub reason: String,
}

/// 策略排序后的合格候选列表条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedCandidate {
    pub rank: usize,
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub score_summary: String,
}

/// Intent Routing 分类与回退轨迹。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentDecisionTrace {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_intent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub inherited_from_session: bool,
}

/// 单次请求的完整可解释路由决策说明（版本、规则/意图、过滤与排序、粘性、故障切换、最终选择）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingExplanation {
    pub config_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<RoutingStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentDecisionTrace>,
    #[serde(default)]
    pub excluded_candidates: Vec<ExcludedCandidate>,
    #[serde(default)]
    pub ranked_candidates: Vec<RankedCandidate>,
    #[serde(default)]
    pub affinity_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_mode: Option<AffinityMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_source: Option<SessionKeySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key_limitation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_error: Option<String>,
    #[serde(default)]
    pub failover_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failover_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<AttemptRecord>,
}

/* ------------------------------------------------------------------ */
/* 1.10 RequestLog / FlowRecord（仅元数据）                             */
/* ------------------------------------------------------------------ */

/// 请求终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Streaming,
    Ok,
    Error,
    Tunnel,
}

/// 请求策略（Exclude inherit）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStrategy {
    Route,
    Keep,
    Passthrough,
    Bypass,
}

/// 评估轨迹单步（唯一 PolicyEvaluator 输出；契约 §1.10 `trace`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceStep {
    pub rule_id: String,
    pub name: String,
    pub matched: bool,
    pub note: String,
}

/// 一条 [`TraceStep`] 的轨迹序列。
pub type DecisionTrace = Vec<TraceStep>;

/// usage 质量：上游真实值或本地估算（估算必须标记，ARCH §10）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageQuality {
    Upstream,
    Estimated,
}

/// token 用量（仅计数，不含任何正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    pub quality: UsageQuality,
    /// 估算方法说明（quality=estimated 时建议填写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

impl Usage {
    /// 无 method 的便捷构造。
    pub fn counts(tokens_in: u64, tokens_out: u64, cached: u64, quality: UsageQuality) -> Self {
        Self {
            tokens_in,
            tokens_out,
            cached,
            quality,
            method: None,
        }
    }
}

/// provider fallback 记录（只在请求提交上游前发生）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackInfo {
    pub from: String,
    pub to: String,
    pub reason: String,
}

/// 头部键值对（保序、保留重复头；开发模式记录用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderPair {
    pub name: String,
    pub value: String,
}

/// 开发模式（settings `devMode`）下由网关采集的完整请求/响应字段。
///
/// 凭据值按 settings `redact` 掩码为可辨认指纹（`redact=false` 时原样
/// 保留）；正文不受本类型影响（[`RequestLog::request_body`] /
/// [`RequestLog::response_body`] 在开发模式下不截断）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevCapture {
    /// 请求行 query（不含 `?`；无 query = 缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// 实际发往上游的 URL（route 后指向 provider；keep = origin）。
    pub upstream_url: String,
    /// 客户端 → 网关的请求头（原始）。
    pub request_headers: Vec<HeaderPair>,
    /// 网关 → 上游的请求头（route 改写 / 凭据注入 / 清洗之后）。
    pub upstream_request_headers: Vec<HeaderPair>,
    /// 上游 → 网关的响应头（hop-by-hop 清洗后的端到端头）。
    pub response_headers: Vec<HeaderPair>,
}

/// 开发模式附加字段（挂在 [`RequestLog::dev`]；默认模式 JSON 缺席）：
/// FlowRecord 里未进默认映射的元数据 + [`DevCapture`]（同层展开）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestLogDev {
    /// 决策原因（PolicyEvaluator reason）。
    pub reason: String,
    /// 网关内部说明 / 错误形状（metadata-only）。
    pub detail: String,
    /// 模型来源（rule|manual|session|application|endpoint|default|keep）。
    pub model_source: String,
    pub adapter: String,
    pub connection_id: String,
    /// `frontend` | `mitm`。
    pub listener: String,
    /// 响应是 SSE 流。
    pub streaming: bool,
    /// SSE 首个完整事件时延（毫秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_event_ms: Option<u64>,
    /// 转发上游的请求体字节数。
    pub bytes_to_upstream: u64,
    /// 回给客户端的响应体字节数。
    pub bytes_to_client: u64,
    #[serde(flatten)]
    pub capture: DevCapture,
}

/// 默认日志磁盘空间上限（5 GiB = 5120 MiB）。
pub const DEFAULT_LOG_STORAGE_LIMIT_MB: u32 = 5120;
/// 最小可配置日志磁盘上限（64 MiB）。
pub const MIN_LOG_STORAGE_LIMIT_MB: u32 = 64;
/// 最大可配置日志磁盘上限（1 TiB）。
pub const MAX_LOG_STORAGE_LIMIT_MB: u32 = 1_048_576;

fn default_log_storage_limit_mb() -> u32 {
    DEFAULT_LOG_STORAGE_LIMIT_MB
}

/// 从正文 JSON 中剥离并独立存储的大文件 / Base64 媒体引用（允许在配额淘汰时优先丢失）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRef {
    pub sha256: String,
    /// `"request"` | `"response"`。
    pub side: String,
    pub mime: String,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    #[serde(default)]
    pub evicted: bool,
}

/// 请求/响应文本正文存储元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyStorageMeta {
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub evicted: bool,
    #[serde(default)]
    pub binary_omitted: bool,
}

/// 日志与正文磁盘存储占用统计（`GET /api/storage`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    pub limit_bytes: u64,
    pub total_bytes: u64,
    pub meta_bytes: u64,
    pub text_bodies_bytes: u64,
    pub media_bytes: u64,
    pub events_bytes: u64,
    pub request_count: u64,
    pub text_body_count: u64,
    pub media_count: u64,
    pub evicted_body_count: u64,
    pub evicted_media_count: u64,
}

/// 清理结果（`POST /api/storage/clear-*`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageClearResult {
    pub freed_bytes: u64,
    pub cleared_items: u64,
    pub stats: StorageStats,
}

/// 单条请求的有序生命周期事件（Stage 09 Event Stream；仅含元数据与时间偏移）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestTimelineEvent {
    pub offset_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// 请求日志：元数据 + 正文（settings `storeBodies`，默认开、64KiB/侧截断）
/// 以及开发模式字段（settings `devMode`）。头部/query 里的凭据值按
/// settings `redact` 掩码（默认开）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestLog {
    pub id: String,
    /// unix ms。
    pub ts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 来源展示名（稳定身份 + 展示名）。
    pub agent_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub original_model: Option<String>,
    pub actual_model: Option<String>,
    pub provider: String,
    pub strategy: RequestStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    /// 唯一 PolicyEvaluator 输出。
    pub trace: DecisionTrace,
    pub status: RequestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackInfo>,
    pub request_modified: bool,
    /// 请求正文（settings `storeBodies` 开启时出现；默认 64KiB 截断带标记，
    /// `devMode` 下不截断。2026-11-23 用户决策默认开启）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    /// 响应正文（同上；流式为分片累计）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body: Option<String>,
    /// 开发模式附加字段（settings `devMode` 开启时出现；默认模式 JSON 缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<RequestLogDev>,
    /// 请求正文存储元数据（大小/截断/配额淘汰/二进制省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body_meta: Option<BodyStorageMeta>,
    /// 响应正文存储元数据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body_meta: Option<BodyStorageMeta>,
    /// 已从正文 JSON 剥离的大文件 / Base64 媒体引用（独立目录，可单独清理）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_refs: Vec<MediaRef>,
    /// 实验性 BabelTele 上下文压缩与解码观测元数据（默认关闭；不含原文或凭据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babel_tele: Option<BabelTeleMetrics>,
    /// 入站客户端 TLS ClientHello 被动指纹采集元数据（不存放原始 ClientHello 字节）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_tls: Option<IngressTlsInfo>,
    /// Egress TLS / HTTP2 Profile 执行情况（默认 standard 可缺席；不与入站 JA4 混淆）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_tls_profile: Option<EgressTlsExecutionInfo>,
    /// 融合应用归因视图（强本地归因 > 手工绑定 > 单义指纹 > 共享冲突/未知）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_attribution: Option<ApplicationAttribution>,
    /// Stage 05：Session Affinity 命中与来源详情。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_info: Option<RequestAffinityInfo>,
    /// Stage 05：Retry / Failover 尝试序列与原因记录。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_attempts: Vec<AttemptRecord>,
    /// Stage 06：请求级 Middleware 执行轨迹（含耗时、状态与脱敏审计摘要，不含敏感正文）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub middleware_trace: Vec<MiddlewareTraceEntry>,
    /// Stage 08：连接/请求建立时绑定的上游链路快照（如 direct / http://... / socks5://...）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_path: Option<String>,
    /// Stage 08：连接/请求创建时所属上游配置 Epoch（切换上游后不重写旧连接归属）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_epoch: Option<u64>,
    /// Stage 09：请求传输协议（sse | http | ws | tunnel）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Stage 09：是否为流式响应。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    /// Stage 09：标准化错误分类（如 auth_failed / rate_limited / timeout / upstream_http_5xx）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_category: Option<String>,
    /// Stage 09：真实价格表 + 真实用量算出的估算费用（缺失价格或缺失用量时恒为 None → Unknown）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    /// Stage 09：可追溯会话 ID（来自显式 Header / Launch Session / Affinity / 本地推断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Stage 09：会话来源分类（explicit_header | protocol_session_id | launch_session | local_inferred）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source: Option<String>,
    /// Stage 09：完整路由决策解释（候选列表、过滤原因、排序权重等，缺席时不编造）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_explanation: Option<RoutingExplanation>,
    /// Stage 09：按时间顺序排列的请求生命周期事件流。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<RequestTimelineEvent>,
}

/* ------------------------------------------------------------------ */
/* 1.11 Gateway Middleware & Lifecycle Hooks（Stage 06）              */
/* ------------------------------------------------------------------ */

/// Gateway Middleware 内建确定性变换类型（不引入脚本运行时或 Tool Calling Loop）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareKind {
    ParamTransform,
    ModelAlias,
    HeaderNormalize,
    SystemPromptInject,
    HistoryTrim,
    SensitiveRedact,
    ResponseHeaderFix,
}

/// Middleware 挂接阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewarePhase {
    #[default]
    Request,
    ResponseHeaders,
}

/// Middleware 超时或内部异常时的隔离策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareErrorPolicy {
    #[default]
    FailOpen,
    FailClosed,
}

/// 单次请求中一条 Middleware 的实际执行结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareStatus {
    Applied,
    Skipped,
    TimedOut,
    ErrorFailOpen,
    ErrorFailClosed,
    BlockedSecurity,
}

fn default_mw_timeout_ms() -> u64 {
    50
}

fn default_hook_timeout_ms() -> u64 {
    100
}

fn default_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// 一条可声明顺序、超时、错误策略与副作用的 Gateway Middleware 配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewareSpec {
    pub id: String,
    pub name: String,
    pub kind: MiddlewareKind,
    #[serde(default)]
    pub phase: MiddlewarePhase,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub order: i32,
    #[serde(default = "default_mw_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub error_policy: MiddlewareErrorPolicy,
    #[serde(default)]
    pub side_effects: Vec<String>,
    #[serde(default)]
    pub io_spec: String,
    #[serde(default = "default_json_object")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// 单次请求中每条 Middleware 的执行 Trace（不含完整敏感正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewareTraceEntry {
    pub id: String,
    pub kind: MiddlewareKind,
    pub phase: MiddlewarePhase,
    pub order: i32,
    pub duration_us: u64,
    pub status: MiddlewareStatus,
    pub modified: bool,
    pub prompt_mutated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Gateway 生命周期 Hook 事件（只覆盖当前架构真实存在的生命周期节点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayHookEvent {
    RequestReceived,
    RequestNormalized,
    RequestBeforeRoute,
    RequestAfterRoute,
    UpstreamBeforeSend,
    UpstreamHeaders,
    UpstreamChunk,
    ResponseCompleted,
    RequestFailed,
    RequestCancelled,
}

/// Hook 派发模式（默认异步，不阻塞响应完成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookMode {
    #[default]
    Async,
    Sync,
}

/// 内建安全 Hook 实现类型（禁止在 Gateway 内嵌入任意代码脚本/Tool Runtime）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    RuntimeEventBridge,
    MetricsCounter,
    AuditLog,
    LocalWebhook,
}

/// 一条 Gateway Hook 订阅规则。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayHookSpec {
    pub id: String,
    pub name: String,
    pub kind: HookKind,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub events: Vec<GatewayHookEvent>,
    #[serde(default)]
    pub mode: HookMode,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

/// Hook 最近投递与隔离状态记录（供控制面观测与错误排查）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDeliveryRecord {
    pub hook_id: String,
    pub event: GatewayHookEvent,
    pub connection_id: String,
    pub ts_ms: u64,
    pub duration_us: u64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `POST /api/middleware/preview` 响应契约。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewarePreviewResult {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub modified: bool,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    #[serde(default)]
    pub trace: Vec<MiddlewareTraceEntry>,
}

/* ------------------------------------------------------------------ */
/* 1.12 QioQio Plugin System & External MCP Config（Stage 07）        */
/* ------------------------------------------------------------------ */

/// 当前宿主支持的插件 API 版本号（不兼容版本默认拒绝）。
pub const PLUGIN_API_VERSION: u32 = 1;

/// 插件生命周期状态（discover / install / enable / disable / update / rollback / fail）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginLifecycleState {
    #[default]
    Discovered,
    Installed,
    Enabled,
    Disabled,
    Failed,
    Updating,
    RolledBack,
}

/// 插件来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginOrigin {
    BuiltinOfficial,
    #[default]
    LocalDeclarative,
}

/// 插件信任与隔离边界标注。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTrustBoundary {
    InProcessBuiltin,
    #[default]
    DeclarativeConfigOnly,
    ExternalProcessRpcReserved,
}

/// 允许插件扩展的 UI Slot（严禁覆盖核心导航或关键安全提示）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginUiSlot {
    HomeSummary,
    TrafficAnalytics,
    RoutingExtension,
    SettingsSection,
}

/// 插件完整性 / 签名元数据（若发布链提供则校验格式与摘要）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIntegrityMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default)]
    pub signed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
}

fn default_plugin_config_schema() -> Value {
    Value::Object(serde_json::Map::new())
}

/// 版本化插件清单（强校验：未知 capability / permission / API 版本默认拒绝）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    pub plugin_api_version: u32,
    pub supported_qioqio_versions: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub requested_permissions: Vec<String>,
    #[serde(default)]
    pub entrypoint: String,
    #[serde(default)]
    pub adapter_type: String,
    #[serde(default = "default_plugin_config_schema")]
    pub config_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<PluginIntegrityMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_slot: Option<PluginUiSlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
}

/// 升级前快照（支持失败自动回滚与显式版本回滚）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginVersionRecord {
    pub version: String,
    pub manifest: PluginManifest,
    pub config: Value,
    pub installed_at: f64,
    pub status: String,
}

/// 插件生命周期操作历史事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLifecycleEvent {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_version: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub ts: f64,
}

/// 宿主维护的完整插件记录与授权权限集。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRecord {
    pub manifest: PluginManifest,
    pub origin: PluginOrigin,
    pub trust_boundary: PluginTrustBoundary,
    pub state: PluginLifecycleState,
    #[serde(default)]
    pub granted_permissions: Vec<String>,
    #[serde(default = "default_plugin_config_schema")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<PluginVersionRecord>,
    #[serde(default)]
    pub history: Vec<PluginLifecycleEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub registered_resources: Vec<String>,
    pub updated_at: f64,
}

/// Manifest 校验响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginValidationResult {
    pub valid: bool,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub granted_permissions: Vec<String>,
}

/// 外部 MCP Server 配置适配条目（仅管理外部 Agent 的 MCP 配置元数据；QioQio 绝不执行 MCP 工具）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalMcpServerConfig {
    pub id: String,
    pub name: String,
    /// `"stdio"` | `"sse"` | `"streamable_http"`。
    pub transport: String,
    pub command_or_url: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// 仅声明所需环境变量**键名**（绝不存储密钥或敏感环境变量值）。
    #[serde(default)]
    pub env_keys: Vec<String>,
    #[serde(default)]
    pub target_agents: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}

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

impl RequestLog {
    /// 判断当前请求是否为模型调用请求（区别于 pre-TLS CONNECT 隧道、MCP、
    /// 静态资源/遥测等普通非推理 HTTP 流量）。
    #[must_use]
    pub fn is_model_invocation(&self) -> bool {
        if self.status == RequestStatus::Tunnel {
            return false;
        }
        if self
            .method
            .as_deref()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("CONNECT"))
        {
            return false;
        }
        self.endpoint_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
            || self
                .original_model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
            || self
                .actual_model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
            || self.usage.is_some()
    }

    /// 列表视图：剥掉重载荷（正文 + 开发模式字段），只留元数据。
    /// 完整记录走 `GET /api/requests/{id}`。
    #[must_use]
    pub fn without_payload(mut self) -> Self {
        self.request_body = None;
        self.response_body = None;
        self.dev = None;
        self.request_body_meta = None;
        self.response_body_meta = None;
        self.media_refs.clear();
        self
    }
}

/// 连接级 flow 记录（元数据：tunnel/raw 透传也如实留痕；契约 §1.12 evidence
/// 的 "flow id" 指向这类记录）。请求/响应正文只在 storeBodies 开启时出现在
/// RequestLog（本类型不含正文）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub id: String,
    /// unix ms。
    pub ts: u64,
    /// `tunnel`（raw tunnel/CONNECT）或 `http`（MITM 后可见请求行）。
    pub kind: FlowKind,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_mode: Option<IngressMode>,
    /// 评估结论（bypass/passthrough 时无 endpointId）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
}

/// flow 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowKind {
    Tunnel,
    Http,
}

/* ------------------------------------------------------------------ */
/* §3.9 Requests / Usage 查询形状                                       */
/* ------------------------------------------------------------------ */

/// `GET /api/requests` 查询参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RequestStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
}

/// `GET /api/requests` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestsPage {
    pub requests: Vec<RequestLog>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_since_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_matched: Option<u64>,
}

/// `GET /api/usage` 聚合维度。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroupBy {
    Agent,
    Endpoint,
    Provider,
    #[default]
    Model,
    Time,
}

/// `GET /api/usage` 查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<UsageGroupBy>,
}

/// usage 聚合桶。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    pub key: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    pub requests: u64,
    pub errors: u64,
    /// 无可靠价格数据时如实缺席（诚实性：不编造 cost）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    #[serde(default)]
    pub priced_requests: u64,
    #[serde(default)]
    pub unpriced_requests: u64,
    #[serde(default)]
    pub missing_usage_requests: u64,
}

/// Usage 统计采样与缺失诚实声明。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCoverageSummary {
    pub total_requests: u64,
    pub observed_usage_requests: u64,
    pub missing_usage_requests: u64,
    pub unparsed_or_passthrough_requests: u64,
    pub priced_requests: u64,
    pub unpriced_requests: u64,
    pub note: String,
}

/// `GET /api/usage` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    pub buckets: Vec<UsageBucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<UsageCoverageSummary>,
}

/* ------------------------------------------------------------------ */
/* 1.14 Session Aggregation & Timeline (Stage 09)                     */
/* ------------------------------------------------------------------ */

/// 会话汇总视图（支持可追溯来源说明，无法确定时明确标为 local_inferred）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub session_id: String,
    pub session_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub agent_label: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub request_count: u64,
    pub error_count: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    #[serde(default)]
    pub unpriced_requests: u64,
    pub started_at: u64,
    pub last_activity_at: u64,
}

/// `GET /api/sessions` 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionsPage {
    pub sessions: Vec<SessionSummary>,
    pub total: u64,
}

/// `GET /api/sessions/{id}` 响应（按时间正序关联该会话的所有元数据请求）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub session: SessionSummary,
    pub requests: Vec<RequestLog>,
}

/* ------------------------------------------------------------------ */
/* 1.11 DiagnosticEvent / RecoveryEvent / §3.10 Diagnostics             */
/* ------------------------------------------------------------------ */

/// 诊断事件组件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticComponent {
    Gateway,
    Frontend,
    Socks,
    SystemProxy,
    Upstream,
    Internet,
    Watchdog,
}

/// 诊断事件级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLevel {
    Info,
    Warn,
    Error,
    Ok,
}

/// 诊断事件类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Incident,
    Repair,
}

/// 诊断事件（契约 §1.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    pub level: DiagnosticLevel,
    pub kind: DiagnosticKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<DiagnosticComponent>,
}

/// Recovery phase（journal 词表；不含 `prepared` 之外的暂态扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryPhase {
    Prepared,
    Applied,
    Active,
    Stopping,
    Restored,
    Failed,
    ExternalChange,
}

/// Recovery 事件（契约 §1.11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    pub phase: RecoveryPhase,
    pub journal_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `GET /api/recovery` 响应：journal 当前内容 + 事件列表。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoverySnapshot {
    /// journal 原样内容（daemon 侧转发的 JSON 对象）。
    pub journal: Value,
    pub events: Vec<RecoveryEvent>,
}

/// `POST /api/diagnostics/checks` 请求。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsCheckRequest {
    /// 缺省执行全部检查。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<String>>,
}

/// 单项诊断结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsCheckResult {
    pub id: String,
    pub ok: bool,
    pub level: DiagnosticLevel,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `POST /api/diagnostics/checks` 响应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsCheckResponse {
    pub results: Vec<DiagnosticsCheckResult>,
}

/// `GET /api/diagnostics/events` 查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<DiagnosticLevel>,
}

/* ------------------------------------------------------------------ */
/* §2 PolicyEvaluator 输出 / dry-run                                    */
/* ------------------------------------------------------------------ */

/// 评估阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyPhase {
    PreTls,
    Request,
}

/// canonical 策略决策（唯一 PolicyEvaluator 输出；契约 §2）。
///
/// `decision` 是数据面动作；`strategy` 记录用户请求的策略（bypass 在某些入口
/// 只能降级为 passthrough——trace 解释差异）。`trace` 随 RequestLog 与 dry-run
/// 返回。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDecision {
    /// `route | keep | passthrough | bypass`。
    pub decision: String,
    /// 用户请求的策略（含 `inherit`，见 [`Strategy`]）。
    pub strategy: Strategy,
    pub reason: String,
    pub phase: PolicyPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackInfo>,
    pub request_modified: bool,
    /// legacy 视图的 application policy（`inherit|bypass_llm|bypass_all`）。
    pub app_policy_legacy: String,
    #[serde(default)]
    pub detail: String,
    pub trace: DecisionTrace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_explanation: Option<RoutingExplanation>,
}

impl PolicyDecision {
    /// 最小骨架（其余字段为缺省值）。
    pub fn empty(phase: PolicyPhase) -> Self {
        Self {
            decision: String::new(),
            strategy: Strategy::Inherit,
            reason: String::new(),
            phase,
            selected_rule_id: None,
            rule_name: None,
            endpoint_id: None,
            adapter: None,
            original_model: None,
            actual_model: None,
            provider: None,
            fallback_provider: None,
            fallback: None,
            request_modified: false,
            app_policy_legacy: "inherit".to_string(),
            detail: String::new(),
            trace: Vec::new(),
            routing_explanation: None,
        }
    }

    /// route/keep 都进 Gateway（legacy action `gateway`）；passthrough/bypass
    /// 都是 raw tunnel（legacy action `passthrough`）。默认规则命中的 legacy
    /// reason 归一为 `known_endpoint`（保持 Python 归档行为）。
    pub fn to_gateway(&self) -> bool {
        self.decision == "route" || self.decision == "keep"
    }

    /// legacy `Decision` 形状（frontend 等旧消费者使用）。
    pub fn legacy_view(&self) -> LegacyDecision {
        let mut reason = self.reason.clone();
        if self.to_gateway() {
            let rule = self.selected_rule_id.as_deref().unwrap_or("");
            if rule.is_empty() || rule == "default" {
                reason = "known_endpoint".to_string();
            }
        }
        LegacyDecision {
            action: if self.to_gateway() {
                "gateway".to_string()
            } else {
                "passthrough".to_string()
            },
            reason,
            phase: self.phase,
            endpoint_id: self.endpoint_id.clone(),
            application_policy: self.app_policy_legacy.clone(),
            request_modified: self.request_modified,
            detail: self.detail.clone(),
        }
    }
}

/// legacy `Decision`（`router/policy.py` Decision 同形，proxy frontend 消费）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LegacyDecision {
    /// `gateway | passthrough`。
    pub action: String,
    pub reason: String,
    pub phase: PolicyPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// 字段名沿用 Python `application_policy`。
    #[serde(default)]
    pub application_policy: String,
    pub request_modified: bool,
    #[serde(default)]
    pub detail: String,
}

/// dry-run 输入（契约 §3.7 `POST /api/rules/dry-run`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DryRunInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_stable_key: Option<String>,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub ingress_mode: IngressMode,
}

/// dry-run 两阶段结果（键名沿用 Python `dry_run` 的 `pre_tls`/`request`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunPhases {
    pub pre_tls: PolicyDecision,
    pub request: PolicyDecision,
}

/// dry-run 响应：主决策（有 path 时为 request 阶段）展开在顶层 +
/// 两阶段完整结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DryRunResponse {
    #[serde(flatten)]
    pub primary: PolicyDecision,
    pub phases: DryRunPhases,
}

/* ------------------------------------------------------------------ */
/* 1.12 RuntimeEvent                                                    */
/* ------------------------------------------------------------------ */

/// 事件来源（契约 §1.12）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventSource {
    Frontend,
    Gateway,
    Mitm,
    Watchdog,
    Control,
    Launch,
}

/// 事件作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventScope {
    Connection,
    Request,
    Session,
    System,
}

/// 观测性质：直接观测或推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventObservation {
    Observed,
    Inferred,
}

/// 证据引用（日志行 / flow id），不嵌正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEvidence {
    pub kind: String,
    pub r#ref: String,
}

/// 已知事件类型（开放集合；`type` 字段本身是 string，未知类型必须原样保留）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntimeEventType {
    #[serde(rename = "request.started")]
    RequestStarted,
    #[serde(rename = "request.completed")]
    RequestCompleted,
    #[serde(rename = "agent.seen")]
    AgentSeen,
    #[serde(rename = "launch.updated")]
    LaunchUpdated,
    #[serde(rename = "proxy.changed")]
    ProxyChanged,
    #[serde(rename = "proxy.external_change")]
    ProxyExternalChange,
    #[serde(rename = "health.changed")]
    HealthChanged,
    #[serde(rename = "recovery.phase")]
    RecoveryPhase,
    #[serde(rename = "session.failed")]
    SessionFailed,
}

impl RuntimeEventType {
    /// 事件类型字符串（`request.started` 等点分小写形式）。
    pub fn as_str(&self) -> &'static str {
        match self {
            RuntimeEventType::RequestStarted => "request.started",
            RuntimeEventType::RequestCompleted => "request.completed",
            RuntimeEventType::AgentSeen => "agent.seen",
            RuntimeEventType::LaunchUpdated => "launch.updated",
            RuntimeEventType::ProxyChanged => "proxy.changed",
            RuntimeEventType::ProxyExternalChange => "proxy.external_change",
            RuntimeEventType::HealthChanged => "health.changed",
            RuntimeEventType::RecoveryPhase => "recovery.phase",
            RuntimeEventType::SessionFailed => "session.failed",
        }
    }
}

/// 运行时事件（SSE `data` 载荷；契约 §1.12）。`payload` 只允许元数据，
/// 禁止 prompt/密钥/响应正文。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEvent {
    pub id: String,
    /// unix ms。
    pub at: u64,
    /// 事件类型字符串（开放集合，如 `request.started`）。
    pub r#type: String,
    pub source: RuntimeEventSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Vec<EventEvidence>>,
    pub observation: RuntimeEventObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<AttributionConfidence>,
    pub scope: RuntimeEventScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl RuntimeEvent {
    /// 以已知事件类型构造（`type` 用 [`RuntimeEventType::as_str`]）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        at: u64,
        event_type: RuntimeEventType,
        source: RuntimeEventSource,
        observation: RuntimeEventObservation,
        scope: RuntimeEventScope,
    ) -> Self {
        Self {
            id: id.into(),
            at,
            r#type: event_type.as_str().to_string(),
            source,
            launch_session_id: None,
            request_id: None,
            agent_id: None,
            evidence: None,
            observation,
            confidence: None,
            scope,
            payload: None,
        }
    }
}

/* ------------------------------------------------------------------ */
/* §3.1 / §3.11 Config / Settings                                       */
/* ------------------------------------------------------------------ */

/// `GET /api/config` 响应（契约 §3.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub ports: PortsConfig,
    pub upstream: UpstreamSetting,
    pub ingress: Vec<IngressState>,
    pub launch_at_login: bool,
}

/// config/settings 里的 upstream 展示形状。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamSetting {
    pub url: String,
}

/// `PATCH /api/config` 请求（局部字段；非法 → 400 `invalid_config`，
/// 冲突/需重启 → 409）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<PortsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_at_login: Option<bool>,
}

/// 关闭窗口行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    Hide,
    Quit,
}

/// 外观。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    System,
    Light,
    Dark,
    Cream,
}

/// 全局流量运行模式（独立于持久化路由规则，切回 `normal_routing` 后完整恢复用户配置）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalTrafficMode {
    /// 正常执行既有 Agent / Custom / Default 路由规则与能力增强。
    #[default]
    NormalRouting,
    /// 全局 LLM 直通：停止路由改写与能力增强，保持兼容代理转发。
    LlmPassthrough,
    /// 全局完全绕过：通过安全透传路径绕过 QioQio 内容处理与 MITM。
    FullBypass,
}

/// `GET /api/settings` 响应（契约 §3.11；无 `accessMode`、无单一 `port` 字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub launch_at_login: bool,
    pub close_behavior: CloseBehavior,
    pub appearance: Appearance,
    pub menubar_icon: bool,
    pub ingress: Vec<IngressState>,
    pub ports: PortsConfig,
    pub store_bodies: bool,
    pub log_retention: u32,
    /// 日志与正文磁盘空间总上限（MiB，默认 5120 = 5 GiB）。
    #[serde(default = "default_log_storage_limit_mb")]
    pub log_storage_limit_mb: u32,
    /// 凭据掩码：作用于开发模式记录里头部/query 的凭据**值**（见
    /// [`RequestLogDev`]）；默认模式不采集头部，本开关无作用对象。
    pub redact: bool,
    /// 开发模式：记录保留所有字段（正文不截断、请求/上游请求/响应头与
    /// query 入记录、`dev` 下补齐被默认映射省略的元数据）。恒蕴含正文捕获。
    /// 启动快照：PATCH 后下次 daemon 启动生效。
    pub dev_mode: bool,
    pub timeout: u32,
    pub retries: u32,
    pub concurrency: u32,
    pub telemetry: bool,
    pub https_inspection: bool,
    /// 全局流量运行模式（立即热生效，不修改 rules.json）。
    #[serde(default)]
    pub traffic_mode: GlobalTrafficMode,
    /// 实验性 BabelTele 按 Agent 模式配置（默认空 = 全部关闭）。
    #[serde(default)]
    pub babel_tele_agents: BTreeMap<String, BabelTeleMode>,
    /// 实验性 BabelTele 全局选项（压缩后端 / 阈值 / 可选模型覆写）。
    #[serde(default)]
    pub babel_tele_options: BabelTeleOptions,
    /// 按 Egress Provider / Endpoint / Host 显式配置的出站 TLS Profile 绑定（默认空 = standard）。
    #[serde(default)]
    pub egress_tls_profiles: BTreeMap<String, EgressTlsProfileBinding>,
}

/// `PATCH /api/settings` 请求（全部局部）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_at_login: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_behavior: Option<CloseBehavior>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Appearance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menubar_icon: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress: Option<Vec<IngressState>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<PortsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_bodies: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_retention: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_storage_limit_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redact: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_inspection: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_mode: Option<GlobalTrafficMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babel_tele_agents: Option<BTreeMap<String, BabelTeleMode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babel_tele_options: Option<BabelTeleOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_tls_profiles: Option<BTreeMap<String, EgressTlsProfileBinding>>,
}

/* ------------------------------------------------------------------ */
/* §3.2 / §3.3 / §3.13 操作响应                                          */
/* ------------------------------------------------------------------ */

/// `POST /api/shutdown` 202 响应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownResponse {
    /// 恒 `shutting_down`。
    pub status: ShutdownStatus,
}

/// shutdown 状态枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownStatus {
    ShuttingDown,
}

/// `POST /api/proxy/restore` 响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRestoreResult {
    pub restored: bool,
    /// 被恢复的网络服务列表。
    pub network: Vec<String>,
}

/// external_change 处理动作（契约 §3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictAction {
    KeepUser,
    Retake,
    RestoreBackup,
}

/// 端口冲突条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortConflict {
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
}

/// `POST /api/takeover` 响应（dry-run 带预览；正式接管回 systemProxy + phase）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TakeoverResult {
    DryRun {
        #[serde(rename = "dryRun")]
        dry_run: True,
        conflicts: Vec<PortConflict>,
        preview: Value,
    },
    Applied {
        // 契约/UI（schema.ts `TakeoverResult`）为 camelCase `systemProxy`；
        // untagged 枚举无容器级 rename_all，必须逐字段显式改名。
        #[serde(rename = "systemProxy")]
        system_proxy: SystemProxyHealth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<RuntimePhase>,
    },
}

/// serde 单元 `true`（dryRun 字段恒为 true）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct True;

impl Serialize for True {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(true)
    }
}

impl<'de> Deserialize<'de> for True {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = bool::deserialize(deserializer)?;
        if value {
            Ok(True)
        } else {
            Err(serde::de::Error::custom("dryRun must be true"))
        }
    }
}

/// `POST /api/providers/{id}/test` 响应（真实连通性/Ping 探测 + 可选模型列表发现，绝不回显密钥）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// RFC3339。
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

/// 未知进程（契约 §3.3；UI types.ts 同形）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnknownProcess {
    pub id: String,
    pub process: String,
    pub pid: u32,
    pub path: String,
    pub requests: u64,
    pub hosts: Vec<String>,
    /// unix ms。
    pub last_seen_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored: Option<bool>,
    /// 身份验证等级（authoritative / best_effort / unknown；禁止把启发式误标为 authoritative）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_level: Option<AttributionConfidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_source: Option<AttributionSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Vec<String>>,
}

/// onboarding 环境检查结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvCheckResult {
    pub mac_os: String,
    pub networksetup_available: bool,
    pub existing_proxy: Value,
    pub conflict_ports: Vec<PortConflict>,
}

/// onboarding backup 结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnboardingBackupResult {
    pub snapshot_path: String,
}

/// `POST /api/gateway/test-request` 结果（真实走 Gateway 的探测请求）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayTestRequestResult {
    pub ok: bool,
    pub ttft_ms: f64,
    pub marker: String,
}

/// 内置 Agent 模板（CLI / Desktop / 第一批 Web 站点模板）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTemplateRecord {
    pub id: String,
    pub name: String,
    pub kind: AgentKind,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub site_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_adapter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_capability: Option<WebProtocolCapability>,
    pub already_registered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_agent_id: Option<String>,
}

/// 从已观察流量中聚合出的候选 AI 网站（用于 Add Agent -> 从已观察网站流量选择）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservedSiteCandidate {
    pub host: String,
    pub canonical_host: String,
    pub name: String,
    pub site_url: String,
    #[serde(default)]
    pub site_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_adapter_id: Option<String>,
    pub protocol_capability: WebProtocolCapability,
    pub requests: u64,
    pub last_seen_at: f64,
    #[serde(default)]
    pub browsers: Vec<String>,
    pub already_registered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored: Option<bool>,
}

/// `POST /api/agents/inspect-path` 本机 CLI / .app 路径解析与查重结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathInspectResult {
    pub valid: bool,
    pub exists: bool,
    pub kind: AgentKind,
    pub name: String,
    pub normalized_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    pub already_registered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/* ------------------------------------------------------------------ */
/* §3.5 / §3.7 注册表请求形状                                            */
/* ------------------------------------------------------------------ */

/// `GET /api/endpoints` 响应。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointsResponse {
    pub endpoints: Vec<EndpointConfig>,
    /// 注册表文档版本，恒 1。
    pub version: u32,
}

/// `GET /api/rules` / reorder / lifecycle 响应。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesResponse {
    /// 按 order 升序，default 规则固定最后。
    pub rules: Vec<Rule>,
}

/// `POST /api/rules/reorder` 请求：全序 id 列表（必须覆盖全部非 default 规则）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesReorderRequest {
    pub ids: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_status_serializes_contract_field_names() {
        let mut status = RuntimeStatus::skeleton(RuntimePhase::ServicesOnly);
        status.gateway = ComponentHealth {
            state: HealthState::Ok,
            port: 8787,
            pid: Some(100),
        };
        status.frontend = ComponentHealth {
            state: HealthState::Ok,
            port: 18080,
            pid: None,
        };
        status.socks = ComponentHealth {
            state: HealthState::Disabled,
            port: 18083,
            pid: None,
        };
        status.mitm = ComponentHealth {
            state: HealthState::Ok,
            port: 18081,
            pid: None,
        };
        status.system_proxy = SystemProxyHealth {
            state: HealthState::Down,
            services: vec!["Wi-Fi".into()],
            external_change: Some(true),
        };
        status.upstream = UpstreamHealth {
            state: HealthState::Degraded,
            url: Some("http://127.0.0.1:7890".into()),
        };
        status.internet = InternetHealth {
            state: HealthState::Ok,
        };
        status.watchdog = WatchdogHealth {
            state: HealthState::Ok,
            pid: Some(7),
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["contractVersion"], 1);
        assert_eq!(json["gateway"]["port"], 8787);
        assert_eq!(json["systemProxy"]["externalChange"], true);
        assert_eq!(
            json["systemProxy"]["services"],
            serde_json::json!(["Wi-Fi"])
        );
        assert_eq!(json["phase"], "services_only");
        assert_eq!(json["internet"]["state"], "ok");
        // pid 缺席而不是 null。
        assert!(json["frontend"].get("pid").is_none());
        let round: RuntimeStatus = serde_json::from_value(json).unwrap();
        assert_eq!(round, status);
    }

    #[test]
    fn legacy_health_keeps_checked_at_snake_case() {
        let health = LegacyHealth {
            status: LegacyHealthStatus::Ok,
            service: "qioqio-daemon".into(),
            pid: 42,
            checked_at: 1710000000.0,
            summary: HealthSummary {
                phase: Some(RuntimePhase::Active),
                ..HealthSummary::default()
            },
            contract_version: 1,
            daemon: None,
        };
        let json = serde_json::to_value(&health).unwrap();
        assert!(
            json.get("checked_at").is_some(),
            "checked_at 必须是 snake_case"
        );
        assert!(json.get("checkedAt").is_none());
        assert_eq!(json["contractVersion"], 1);
    }

    #[test]
    fn strategy_tagged_serialization() {
        let route = Strategy::Route {
            model: "mock-strong".into(),
            provider: "mock".into(),
            fallback_provider: Some("backup".into()),
        };
        let json = serde_json::to_value(&route).unwrap();
        assert_eq!(json["kind"], "route");
        assert_eq!(json["model"], "mock-strong");
        assert_eq!(json["fallbackProvider"], "backup");
        let keep = serde_json::to_value(Strategy::Keep).unwrap();
        assert_eq!(keep, serde_json::json!({"kind": "keep"}));
        let parsed: Strategy =
            serde_json::from_value(serde_json::json!({"kind": "passthrough"})).unwrap();
        assert_eq!(parsed, Strategy::Passthrough);
    }

    #[test]
    fn rule_action_rejects_inherit() {
        // inherit 只是 UI 态：RuleAction 词表里没有它，反序列化必须失败。
        let parsed = serde_json::from_value::<RuleAction>(serde_json::json!({"kind": "inherit"}));
        assert!(parsed.is_err());
    }

    #[test]
    fn dry_run_response_shape_matches_contract() {
        let decision = PolicyDecision {
            decision: "route".into(),
            strategy: Strategy::Route {
                model: "mock-strong".into(),
                provider: "mock".into(),
                fallback_provider: None,
            },
            reason: "rule:dry".into(),
            phase: PolicyPhase::Request,
            selected_rule_id: Some("dry".into()),
            rule_name: Some("dry".into()),
            endpoint_id: Some("openai-responses".into()),
            adapter: Some("openai_responses".into()),
            original_model: Some("gpt-5".into()),
            actual_model: Some("mock-strong".into()),
            provider: Some("mock".into()),
            fallback_provider: None,
            fallback: None,
            request_modified: true,
            app_policy_legacy: "inherit".into(),
            detail: String::new(),
            trace: vec![TraceStep {
                rule_id: "dry".into(),
                name: "dry".into(),
                matched: true,
                note: "matched".into(),
            }],
            routing_explanation: None,
        };
        let response = DryRunResponse {
            primary: decision.clone(),
            phases: DryRunPhases {
                pre_tls: decision.clone(),
                request: decision,
            },
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["decision"], "route");
        assert_eq!(json["strategy"]["kind"], "route");
        assert_eq!(json["phase"], "request");
        assert_eq!(json["endpointId"], "openai-responses");
        assert_eq!(json["trace"][0]["ruleId"], "dry");
        assert_eq!(json["phases"]["pre_tls"]["decision"], "route");
    }

    #[test]
    fn provider_config_has_no_key_material_field() {
        let provider = ProviderConfig {
            id: "mock".into(),
            name: "Mock".into(),
            base_url: "http://127.0.0.1:8787".into(),
            protocol: ProviderProtocol::OpenaiCompat,
            hosts: vec!["127.0.0.1".into()],
            key_stored: true,
            key_updated_at: Some(1710000000.0),
            local: Some(true),
            enabled: true,
            health: ProviderHealth::Ok,
            p50: None,
            err_rate: None,
            last_check_at: None,
            price: None,
            auth_type: Some("api_key".into()),
            config_source: Some("builtin".into()),
            last_error: None,
            discovered_models: Some(vec!["mock-fast".into()]),
            created_at: None,
            updated_at: None,
        };
        let json = serde_json::to_value(&provider).unwrap();
        assert_eq!(json["baseUrl"], "http://127.0.0.1:8787");
        assert_eq!(json["keyStored"], true);
        assert_eq!(json["protocol"], "openai-compat");
        // 只有 keyStored/keyUpdatedAt，不存在任何 key 字段。
        let text = serde_json::to_string(&provider).unwrap();
        assert!(
            !text.contains("\"key\""),
            " ProviderConfig 绝不携带密钥字段: {text}"
        );
    }

    #[test]
    fn model_entries_and_subscription_types_roundtrip() {
        let model = Model {
            id: "gpt-4o".into(),
            label: "GPT-4o".into(),
            alias: Some("4o".into()),
            context: "128k".into(),
            providers: vec!["openai".into(), "azure".into()],
            enabled: true,
            api_family: Some("openai_responses".into()),
            default_route: Some(true),
            provider_entries: Some(vec![
                ProviderModelEntry {
                    provider_id: "openai".into(),
                    provider_model_id: "gpt-4o".into(),
                    api_family: Some("openai_responses".into()),
                    context_window: Some(128_000),
                    price_in_per_1m: Some(2.5),
                    price_out_per_1m: Some(10.0),
                    price_cache_read_per_1m: Some(1.25),
                    price_source: Some("official_pricing".into()),
                    price_updated_at: Some(1_795_000_000_000.0),
                    price_verified: Some(true),
                    capabilities: Some(ModelCapabilities {
                        streaming: Some(true),
                        tool_calling: Some(true),
                        vision: Some(true),
                        reasoning: Some(false),
                        verified: true,
                        source: Some("provider_probe".into()),
                        updated_at: Some(1_795_000_000_000.0),
                    }),
                    default_route: Some(true),
                    enabled: true,
                },
                ProviderModelEntry {
                    provider_id: "custom-compat".into(),
                    provider_model_id: "openai/gpt-4o".into(),
                    api_family: Some("openai_compat".into()),
                    context_window: None,
                    price_in_per_1m: None,
                    price_out_per_1m: None,
                    price_cache_read_per_1m: None,
                    price_source: None,
                    price_updated_at: None,
                    price_verified: None,
                    capabilities: None,
                    default_route: Some(false),
                    enabled: true,
                },
            ]),
        };
        let m_json = serde_json::to_value(&model).unwrap();
        assert_eq!(m_json["providerEntries"][0]["priceInPer1m"], 2.5);
        assert_eq!(serde_json::from_value::<Model>(m_json).unwrap(), model);

        let sub = SubscriptionAccount {
            id: "sub-1".into(),
            provider_id: "openai".into(),
            adapter_id: "openai_chatgpt".into(),
            label: "Work Codex".into(),
            enabled: true,
            availability: "available".into(),
            account_identity: Some("user@example.com".into()),
            plan_type: Some("pro".into()),
            auth_method: SubscriptionAuthMethod::OauthPkce,
            auth_status: SubscriptionAuthStatus::Active,
            expires_at: Some(1_800_000_000.0),
            available_models: vec!["gpt-5".into()],
            discovered_models: Vec::new(),
            health: ProviderHealth::Ok,
            quota: Some(SubscriptionQuota::default()),
            token_stored: true,
            last_error: None,
            last_refresh_at: None,
            last_model_discovery_at: None,
            adapter_config: BTreeMap::new(),
            oauth_authorize_url: Some("https://auth.example.com/authorize".into()),
            oauth_token_url: Some("https://auth.example.com/oauth/token".into()),
            device_auth_url: None,
            client_id: Some("cli-client".into()),
            scopes: Some(vec!["openid".into()]),
            created_at: 1_795_000_000_000.0,
            updated_at: 1_795_000_000_000.0,
        };
        let s_json = serde_json::to_value(&sub).unwrap();
        assert_eq!(s_json["authMethod"], "oauth_pkce");
        assert_eq!(s_json["quota"]["known"], false);
        assert_eq!(
            serde_json::from_value::<SubscriptionAccount>(s_json).unwrap(),
            sub
        );
    }

    #[test]
    fn runtime_event_type_strings_are_dotted() {
        assert_eq!(RuntimeEventType::RequestStarted.as_str(), "request.started");
        assert_eq!(
            RuntimeEventType::ProxyExternalChange.as_str(),
            "proxy.external_change"
        );
        let parsed: RuntimeEventType =
            serde_json::from_value(serde_json::json!("proxy.external_change")).unwrap();
        assert_eq!(parsed, RuntimeEventType::ProxyExternalChange);
    }

    #[test]
    fn runtime_event_keeps_unknown_type_string() {
        let event = RuntimeEvent {
            id: "evt-1".into(),
            at: 1,
            r#type: "future.thing".into(),
            source: RuntimeEventSource::Control,
            launch_session_id: None,
            request_id: None,
            agent_id: None,
            evidence: None,
            observation: RuntimeEventObservation::Observed,
            confidence: None,
            scope: RuntimeEventScope::System,
            payload: None,
        };
        let round: RuntimeEvent =
            serde_json::from_value(serde_json::to_value(&event).unwrap()).unwrap();
        assert_eq!(round.r#type, "future.thing");
    }

    #[test]
    fn takeover_result_dry_run_roundtrip() {
        let dry = TakeoverResult::DryRun {
            dry_run: True,
            conflicts: vec![PortConflict {
                port: 18080,
                holder: Some("another-daemon".into()),
            }],
            preview: serde_json::json!({"phase": "services_only"}),
        };
        let json = serde_json::to_value(&dry).unwrap();
        assert_eq!(json["dryRun"], true);
        assert_eq!(json["conflicts"][0]["port"], 18080);
        let parsed: TakeoverResult = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, dry);
        // dryRun=false 的形状不可反序列化（恒 true 标记）。
        assert!(
            serde_json::from_value::<TakeoverResult>(serde_json::json!({
                "dryRun": false, "conflicts": [], "preview": {}
            }))
            .is_err()
        );
    }

    #[test]
    fn takeover_result_applied_serializes_system_proxy_camel_case() {
        // 契约/UI（schema.ts:570 `{ systemProxy; phase? }`）与
        // RuntimeStatus.systemProxy 同为 camelCase；snake_case 形状必须
        // 反序列化失败（untagged 双形状会互相吞）。
        let applied = TakeoverResult::Applied {
            system_proxy: SystemProxyHealth {
                state: HealthState::Ok,
                services: vec!["Wi-Fi".into(), "Ethernet".into()],
                external_change: None,
            },
            phase: Some(RuntimePhase::Active),
        };
        let json = serde_json::to_value(&applied).unwrap();
        assert_eq!(json["systemProxy"]["state"], "ok");
        assert_eq!(
            json["systemProxy"]["services"],
            serde_json::json!(["Wi-Fi", "Ethernet"])
        );
        assert_eq!(json["phase"], "active");
        assert!(json.get("system_proxy").is_none(), "no snake_case leak");
        let parsed: TakeoverResult = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, applied);
    }

    #[test]
    fn config_and_settings_field_names() {
        let cfg = AppConfig {
            ports: PortsConfig::default(),
            upstream: UpstreamSetting {
                url: "http://127.0.0.1:7890".into(),
            },
            ingress: vec![IngressState {
                mode: IngressMode::SystemProxy,
                enabled: true,
                active: false,
                detail: Some("not taken over".into()),
            }],
            launch_at_login: true,
        };
        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(json["launchAtLogin"], true);
        assert_eq!(json["ingress"][0]["mode"], "system_proxy");
        assert!(json["ingress"][0].get("detail").is_some());
        assert_eq!(json["upstream"]["url"], "http://127.0.0.1:7890");
    }

    #[test]
    fn ports_config_field_names_align_with_schema_ts() {
        // schema.ts DEFAULT_PORTS 镜像：字段名 camelCase、launchPool 是二元数组。
        let raw = serde_json::json!({
            "frontend": 18080,
            "mitm": 18081,
            "gateway": 8787,
            "control": 18082,
            "socks": 18083,
            "launchPool": [18100, 18199],
            "upstream": "auto"
        });
        let parsed: PortsConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed, PortsConfig::default());
    }

    #[test]
    fn babeltele_contract_types_roundtrip_camel_case() {
        let mut agents = BTreeMap::new();
        agents.insert("claude".to_string(), BabelTeleMode::Direct);
        agents.insert("codex".to_string(), BabelTeleMode::Decoder);
        let snap = BabelTeleConfigSnapshot {
            agents,
            cache: BabelTeleCacheStats {
                entries: 3,
                capacity: 1024,
                hits: 10,
                misses: 4,
                evictions: 0,
            },
            options: BabelTeleOptions {
                compression_backend: BabelTeleCompressionBackend::Llm,
                llm_min_segment_tokens: 2048,
                compressor_model: Some("deepseek-v4.1-flash".into()),
                decoder_model: Some("deepseek-v4.1-flash".into()),
            },
        };
        let json = serde_json::to_value(&snap).unwrap();
        assert_eq!(json["agents"]["claude"], "direct");
        assert_eq!(json["agents"]["codex"], "decoder");
        assert_eq!(json["cache"]["entries"], 3);
        assert_eq!(json["options"]["compressionBackend"], "llm");
        assert_eq!(json["options"]["llmMinSegmentTokens"], 2048);
        let round: BabelTeleConfigSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(round, snap);

        let metrics = BabelTeleMetrics {
            mode: BabelTeleMode::Decoder,
            compression_backend: BabelTeleCompressionBackend::Llm,
            effective_mode: "decoder".into(),
            compressed: true,
            compressed_segments: 4,
            skipped_segments: 2,
            skip_reasons: vec!["latest_user_turn".into(), "role_protected".into()],
            original_estimated_tokens: 400,
            compressed_estimated_tokens: 180,
            protocol_note_estimated_tokens: 45,
            net_estimated_saved_tokens: 175,
            saved_ratio: 0.55,
            compile_duration_ms: 2,
            cache_hits: 1,
            cache_misses: 3,
            anchors_total: 12,
            anchors_preserved: 12,
            anchor_fallback_count: 0,
            compressor_executed: true,
            compressor_calls: 1,
            compressor_status: "executed".into(),
            compressor_reasoning_status: Some("disabled_param".into()),
            compressor_tokens_in: Some(150),
            compressor_tokens_out: Some(60),
            compressor_usage_quality: Some(UsageQuality::Upstream),
            compressor_duration_ms: Some(120),
            compressor_cost_estimate: Some(0.0001),
            decoder_executed: true,
            decoder_status: "executed".into(),
            decoder_reason: None,
            decoder_reasoning_status: Some("disabled_param".into()),
            decoder_tokens_in: Some(80),
            decoder_tokens_out: Some(120),
            decoder_usage_quality: Some(UsageQuality::Upstream),
            decoder_duration_ms: Some(320),
            decoder_cost_estimate: Some(0.0002),
        };
        let mjson = serde_json::to_value(&metrics).unwrap();
        assert_eq!(mjson["mode"], "decoder");
        assert_eq!(mjson["compressionBackend"], "llm");
        assert_eq!(mjson["compressorExecuted"], true);
        assert_eq!(mjson["effectiveMode"], "decoder");
        assert_eq!(mjson["decoderExecuted"], true);
        assert_eq!(mjson["decoderTokensIn"], 80);
        let mround: BabelTeleMetrics = serde_json::from_value(mjson).unwrap();
        assert_eq!(mround, metrics);
    }

    #[test]
    fn egress_tls_contract_types_roundtrip_camel_case() {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "provider:openai".to_string(),
            EgressTlsProfileBinding {
                enabled: true,
                profile: "chrome_131".to_string(),
                custom: None,
                fallback_mode: EgressTlsFallbackMode::Compatibility,
            },
        );
        let snap = EgressTlsConfigSnapshot {
            profiles,
            available_presets: vec!["standard".into(), "chrome_131".into()],
        };
        let json = serde_json::to_value(&snap).unwrap();
        assert_eq!(
            json["profiles"]["provider:openai"]["fallbackMode"],
            "compatibility"
        );
        assert_eq!(json["availablePresets"][1], "chrome_131");
        let parsed: EgressTlsConfigSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, snap);
    }

    #[test]
    fn agent_instance_profile_and_unknown_roundtrip_camel_case() {
        let agent = Agent {
            id: "app-0123456789abcdef".into(),
            stable_key: "exec:/usr/local/bin/claude".into(),
            name: "Claude Code".into(),
            kind: AgentKind::Cli,
            path: "/usr/local/bin/claude".into(),
            bundle_id: None,
            signing_identifier: None,
            running: true,
            pids: vec![1234],
            ingress_sources: vec![IngressMode::CliWrapper],
            attribution: Attribution {
                source: AttributionSource::CliWrapper,
                confidence: AttributionConfidence::Authoritative,
            },
            pinned: true,
            hidden_from_dock: false,
            last_seen_at: Some(1_795_000_000_000.0),
            last_used_at: Some(1_795_000_000_000.0),
            strategy_override: StrategyKind::Inherit,
            endpoint: Some("api.anthropic.com".into()),
            api_path: Some("/v1/messages".into()),
            native_models: Some(vec!["claude-sonnet-4-5".into()]),
            current_model: None,
            current_model_source: None,
            active_profile_id: Some("prof-1".into()),
            config_source: Some("builtin_adapter".into()),
            config_health: Some("ok".into()),
            executable_exists: Some(true),
            install_state: Some("installed".into()),
            access_note: Some("CLI wrapper active".into()),
            instances: Some(vec![AgentInstance {
                pid: 1234,
                process_start_time: Some(1_795_000_000.0),
                parent_pid: Some(100),
                executable: "/usr/local/bin/claude".into(),
                ingress: IngressMode::CliWrapper,
                launch_session_id: Some("launch-1".into()),
                alive: true,
                last_seen_at: 1_795_000_000_000.0,
                evidence: vec!["cli_wrapper".into()],
            }]),
            observed_endpoints: Some(vec![ObservedEndpoint {
                host: "api.anthropic.com".into(),
                endpoint_id: Some("anthropic".into()),
                requests: 5,
                last_seen_at: 1_795_000_000_000.0,
            }]),
            site_url: None,
            site_domains: None,
            favicon_url: None,
            site_adapter_id: None,
            protocol_capability: None,
            mitm_authorized: None,
            capability_policy: None,
        };
        let a_json = serde_json::to_value(&agent).unwrap();
        assert_eq!(a_json["activeProfileId"], "prof-1");
        assert_eq!(a_json["instances"][0]["processStartTime"], 1_795_000_000.0);
        assert_eq!(serde_json::from_value::<Agent>(a_json).unwrap(), agent);

        let web_agent = Agent {
            id: "app-web123".into(),
            stable_key: "web:chat.deepseek.com".into(),
            name: "DeepSeek Web".into(),
            kind: AgentKind::Web,
            path: "https://chat.deepseek.com".into(),
            bundle_id: None,
            signing_identifier: None,
            running: false,
            pids: vec![],
            ingress_sources: vec![IngressMode::SystemProxy],
            attribution: Attribution {
                source: AttributionSource::SiteAdapter,
                confidence: AttributionConfidence::BestEffort,
            },
            pinned: false,
            hidden_from_dock: false,
            last_seen_at: None,
            last_used_at: None,
            strategy_override: StrategyKind::Inherit,
            endpoint: Some("chat.deepseek.com".into()),
            api_path: None,
            native_models: None,
            current_model: None,
            current_model_source: None,
            active_profile_id: None,
            config_source: Some("web_template".into()),
            config_health: Some("ok".into()),
            executable_exists: None,
            install_state: Some("web".into()),
            access_note: None,
            instances: None,
            observed_endpoints: None,
            site_url: Some("https://chat.deepseek.com".into()),
            site_domains: Some(vec!["chat.deepseek.com".into(), "api.deepseek.com".into()]),
            favicon_url: Some("https://chat.deepseek.com/favicon.ico".into()),
            site_adapter_id: Some("deepseek_web".into()),
            protocol_capability: Some(WebProtocolCapability::SiteAdapterEnhanced),
            mitm_authorized: Some(false),
            capability_policy: Some("inherit".into()),
        };
        let w_json = serde_json::to_value(&web_agent).unwrap();
        assert_eq!(w_json["kind"], "web");
        assert_eq!(w_json["attribution"]["source"], "site_adapter");
        assert_eq!(w_json["protocolCapability"], "site_adapter_enhanced");
        assert_eq!(w_json["mitmAuthorized"], false);
        assert_eq!(serde_json::from_value::<Agent>(w_json).unwrap(), web_agent);

        let profile = AgentProfile {
            id: "prof-1".into(),
            name: "Fast Claude".into(),
            agent_id: Some(agent.id.clone()),
            strategy: Strategy::Route {
                model: "claude-3-5-haiku".into(),
                provider: "anthropic".into(),
                fallback_provider: None,
            },
            description: Some("Fast tier".into()),
            created_at: 1_795_000_000_000.0,
            updated_at: 1_795_000_000_000.0,
        };
        let p_json = serde_json::to_value(&profile).unwrap();
        assert_eq!(p_json["strategy"]["kind"], "route");
        assert_eq!(
            serde_json::from_value::<AgentProfile>(p_json).unwrap(),
            profile
        );

        let unknown = UnknownProcess {
            id: "unk-1".into(),
            process: "mystery-cli".into(),
            pid: 9999,
            path: "/tmp/mystery-cli".into(),
            requests: 2,
            hosts: vec!["api.openai.com".into()],
            last_seen_at: 1_795_000_000_000,
            ignored: Some(false),
            verification_level: Some(AttributionConfidence::BestEffort),
            attribution_source: Some(AttributionSource::SocketAttribution),
            process_start_time: Some(1_795_000_000.0),
            parent_pid: Some(1),
            stable_key: Some("exec:/tmp/mystery-cli".into()),
            evidence: Some(vec!["socket_attribution".into()]),
        };
        let u_json = serde_json::to_value(&unknown).unwrap();
        assert_eq!(u_json["verificationLevel"], "best_effort");
        assert_eq!(
            serde_json::from_value::<UnknownProcess>(u_json).unwrap(),
            unknown
        );
    }

    #[test]
    fn stage04_routing_dto_serde_roundtrip() {
        let group = RoutingGroup {
            id: "grp-fast".into(),
            name: "Fast Pool".into(),
            description: Some("Low latency".into()),
            enabled: true,
            strategy: RoutingStrategy::SpeedFirst,
            default_model: Some("gpt-4o-mini".into()),
            candidates: vec![RoutingCandidate {
                id: "c1".into(),
                provider_id: Some("openai".into()),
                model_id: Some("gpt-4o-mini".into()),
                subscription_account_id: None,
                nested_group_id: None,
                weight: 2,
                priority: 10,
                enabled: true,
                is_free: false,
            }],
            fallback_group_id: Some("grp-safe".into()),
            affinity_mode: AffinityMode::Auto,
            failover_policy: FailoverPolicy::default(),
            updated_at: Some(1_795_000_000_000.0),
        };
        let g_json = serde_json::to_value(&group).unwrap();
        assert_eq!(g_json["strategy"], "speed_first");
        assert_eq!(
            serde_json::from_value::<RoutingGroup>(g_json).unwrap(),
            group
        );

        let intent = IntentRouterConfig {
            enabled: true,
            classifier_provider_id: Some("openai".into()),
            classifier_model_id: Some("gpt-4o-mini".into()),
            timeout_ms: 1500,
            default_group_id: Some("grp-fast".into()),
            session_intent_persistence: false,
            minimize_input: true,
            categories: vec![IntentCategory {
                id: "code".into(),
                name: "Code".into(),
                description: "Programming tasks".into(),
                target_group_id: "grp-fast".into(),
                priority: 10,
                enabled: true,
                match_conditions: IntentMatchConditions {
                    agent: Some("codex".into()),
                    keywords: vec!["refactor".into()],
                    ..IntentMatchConditions::default()
                },
            }],
        };
        let i_json = serde_json::to_value(&intent).unwrap();
        assert_eq!(
            serde_json::from_value::<IntentRouterConfig>(i_json).unwrap(),
            intent
        );
    }

    #[test]
    fn stage05_affinity_failover_dto_serde_roundtrip() {
        let circuit = ProviderCircuitSnapshot {
            provider_id: "p1".into(),
            state: CircuitState::HalfOpen,
            failure_count: 2,
            last_failure_kind: Some(FailureKind::HttpRateLimited),
            cooldown_until: Some(1_795_000_030.0),
            probes_in_flight: 1,
            recovery_ramp_pct: 50,
        };
        let c_json = serde_json::to_value(&circuit).unwrap();
        assert_eq!(c_json["state"], "half_open");
        assert_eq!(c_json["lastFailureKind"], "http_rate_limited");
        assert_eq!(
            serde_json::from_value::<ProviderCircuitSnapshot>(c_json).unwrap(),
            circuit
        );

        let aff = RequestAffinityInfo {
            mode: AffinityMode::Strict,
            hit: true,
            session_key_source: SessionKeySource::ExplicitHeader,
            session_key_limitation: None,
            pinned_candidate_id: Some("c1".into()),
            switched: false,
            switch_reason: None,
        };
        let a_json = serde_json::to_value(&aff).unwrap();
        assert_eq!(a_json["mode"], "strict");
        assert_eq!(a_json["sessionKeySource"], "explicit_header");
        assert_eq!(
            serde_json::from_value::<RequestAffinityInfo>(a_json).unwrap(),
            aff
        );
    }

    #[test]
    fn stage06_middleware_hooks_dto_serde_roundtrip() {
        let mw = MiddlewareSpec {
            id: "mw-alias".into(),
            name: "Model Alias".into(),
            kind: MiddlewareKind::ModelAlias,
            phase: MiddlewarePhase::Request,
            enabled: true,
            order: 10,
            timeout_ms: 50,
            error_policy: MiddlewareErrorPolicy::FailOpen,
            side_effects: vec!["mutate_request_model".into()],
            io_spec: "json_body -> json_body".into(),
            config: serde_json::json!({"aliases":{"gpt-fast":"gpt-4o-mini"}}),
            updated_at: Some(100.0),
        };
        let mw_j = serde_json::to_value(&mw).unwrap();
        assert_eq!(mw_j["kind"], "model_alias");
        assert_eq!(mw_j["phase"], "request");
        assert_eq!(mw_j["errorPolicy"], "fail_open");
        assert_eq!(serde_json::from_value::<MiddlewareSpec>(mw_j).unwrap(), mw);

        let hk = GatewayHookSpec {
            id: "hk-audit".into(),
            name: "Audit".into(),
            kind: HookKind::AuditLog,
            enabled: true,
            events: vec![
                GatewayHookEvent::RequestReceived,
                GatewayHookEvent::UpstreamChunk,
                GatewayHookEvent::ResponseCompleted,
            ],
            mode: HookMode::Async,
            timeout_ms: 100,
            target_url: Some("http://127.0.0.1:9999/hook".into()),
            updated_at: None,
        };
        let hk_j = serde_json::to_value(&hk).unwrap();
        assert_eq!(hk_j["kind"], "audit_log");
        assert_eq!(hk_j["mode"], "async");
        assert_eq!(serde_json::from_value::<GatewayHookSpec>(hk_j).unwrap(), hk);
    }

    #[test]
    fn stage07_plugin_manifest_dto_serde_roundtrip() {
        let manifest = PluginManifest {
            plugin_id: "qioqio.builtin.analytics-slot".into(),
            name: "Analytics Slot".into(),
            version: "1.0.0".into(),
            description: "Usage analytics summary UI slot".into(),
            publisher: "QioQio Official".into(),
            plugin_api_version: PLUGIN_API_VERSION,
            supported_qioqio_versions: ">=0.1.0".into(),
            capabilities: vec!["usage_analytics_slot".into(), "dashboard_slot".into()],
            requested_permissions: vec!["read_usage_summary".into(), "register_ui_slot".into()],
            entrypoint: "builtin::analytics_slot".into(),
            adapter_type: "ui_slot".into(),
            config_schema: serde_json::json!({"type":"object"}),
            integrity: Some(PluginIntegrityMetadata {
                sha256: Some("a".repeat(64)),
                signed: true,
                signer: Some("QioQio Release Key".into()),
            }),
            ui_slot: Some(PluginUiSlot::TrafficAnalytics),
            update_url: None,
            homepage: None,
        };
        let mj = serde_json::to_value(&manifest).unwrap();
        assert_eq!(mj["pluginApiVersion"], PLUGIN_API_VERSION);
        assert_eq!(mj["uiSlot"], "traffic_analytics");
        assert_eq!(
            serde_json::from_value::<PluginManifest>(mj).unwrap(),
            manifest
        );

        let mcp = ExternalMcpServerConfig {
            id: "ext-git".into(),
            name: "External Git MCP".into(),
            transport: "stdio".into(),
            command_or_url: "npx".into(),
            args: vec!["-y".into(), "@modelcontextprotocol/server-git".into()],
            env_keys: vec!["GIT_AUTHOR_NAME".into()],
            target_agents: vec!["claude-code".into()],
            enabled: true,
            note: Some("External config only; QioQio does not execute MCP tools".into()),
            updated_at: Some(10.0),
        };
        let mcp_j = serde_json::to_value(&mcp).unwrap();
        assert_eq!(
            serde_json::from_value::<ExternalMcpServerConfig>(mcp_j).unwrap(),
            mcp
        );
    }

    #[test]
    fn stage08_network_compatibility_dto_serde_roundtrip() {
        let attr = ApplicationAttribution {
            app_name: "claude-code".into(),
            app_id: Some("claude".into()),
            attribution_source: AttributionFusionSource::Authoritative,
            confidence: AttributionConfidence::Authoritative,
            ja4: Some("t13d1516h2_8daaf6152771_e5627efa2ab1".into()),
            ambiguous: false,
            conflict: false,
            candidate_apps: vec![],
            explanation: Some("Verified PID + start_time".into()),
            tier: Some(AttributionTier::Verified),
            evidence: vec![AttributionEvidenceItem {
                kind: "pid_start_time".into(),
                tier: AttributionTier::Verified,
                value: "pid=4242".into(),
            }],
        };
        let a_j = serde_json::to_value(&attr).unwrap();
        assert_eq!(a_j["tier"], "verified");
        assert_eq!(
            serde_json::from_value::<ApplicationAttribution>(a_j).unwrap(),
            attr
        );

        let snap = NetworkCompatibilitySnapshot {
            contract_version: CONTRACT_VERSION,
            watchdog: WatchdogStatusSnapshot::default(),
            quic: QuicRuntimeSnapshot {
                capability: QuicCaptureCapability {
                    status: "parser_ready".into(),
                    parser_ready: true,
                    live_capture_active: false,
                    reason: "Passthrough only for HTTP/3".into(),
                    fingerprint_status: Some("supported_offline_and_udp_relay".into()),
                    mitm_status: Some("passthrough_only".into()),
                    listen_addr: None,
                },
                packets_forwarded: 12,
                packets_captured: 2,
                non_quic_packets: 0,
                upstream_send_errors: 0,
                parse_failures: 0,
                unsupported_versions: 1,
                insufficient_key_material: 3,
                recent_observations: vec![QuicObservationRecord {
                    id: "quic-1".into(),
                    observed_at: 1000.0,
                    peer_addr: "127.0.0.1:50000".into(),
                    upstream_addr: Some("127.0.0.1:8443".into()),
                    quic_version: Some("v1".into()),
                    fingerprint_status: "captured".into(),
                    mitm_status: "passthrough_only".into(),
                    ja4: Some("q13d0204h3_aaaa_bbbb".into()),
                    ja3: Some("deadbeef".into()),
                    alpn: Some("h3".into()),
                    sni_present: Some(true),
                    detail: None,
                }],
            },
            tls: TlsCompatibilitySnapshot {
                pinning_policy: "safe_passthrough_never_bypass_pinning".into(),
                available_egress_presets: vec!["standard".into(), "observed_ingress".into()],
                egress_impersonation_modes: vec![
                    "observed_ingress_hint".into(),
                    "explicit_profile".into(),
                ],
                handshake_failures: vec![TlsPinningHostEvent {
                    host: "pinned.example.com".into(),
                    port: 443,
                    app: Some("claude".into()),
                    classification: "client_rejected_ca_or_pinned".into(),
                    detail: "unknown ca alert".into(),
                    action: "safe_passthrough_never_bypass_pinning".into(),
                    observed_at: 1001.0,
                }],
            },
            upstream: UpstreamCoexistenceStatus {
                configured_upstream: "auto".into(),
                resolved_upstream: "http://127.0.0.1:7890".into(),
                current_epoch: 1,
                established_connection_migration: "not_supported_new_connections_only".into(),
                loop_guard_ports: vec![18080, 18081, 18082],
                last_probe: Some(UpstreamProbeDiagnostic {
                    target: "http://127.0.0.1:7890".into(),
                    ok: true,
                    failure_kind: None,
                    detail: "reachable".into(),
                    latency_ms: Some(2),
                    checked_at: 1002.0,
                }),
            },
            platform_matrix: vec![PlatformNetworkCapability {
                platform: "macos".into(),
                takeover_mechanism: "SystemConfiguration/scproxy".into(),
                process_attribution: "lsof+ps".into(),
                quic_capture_support: "udp_relay_and_quic_initial".into(),
                ca_trust_policy: "explicit_user_auth_only".into(),
                test_coverage: "verified_mock_and_loopback".into(),
                notes: "Redirector passive probe only".into(),
            }],
        };
        let s_j = serde_json::to_value(&snap).unwrap();
        assert_eq!(
            serde_json::from_value::<NetworkCompatibilitySnapshot>(s_j).unwrap(),
            snap
        );
    }

    #[test]
    fn stage09_monitor_usage_sessions_dto_serde_roundtrip() {
        let ev = RequestTimelineEvent {
            offset_ms: 42,
            kind: "upstream.ttft".into(),
            detail: "first token emitted".into(),
        };
        let report = UsageReport {
            buckets: vec![UsageBucket {
                key: "2026-11-24".into(),
                tokens_in: 1200,
                tokens_out: 300,
                cached: 200,
                requests: 2,
                errors: 0,
                cost_estimate: Some(0.015),
                priced_requests: 1,
                unpriced_requests: 1,
                missing_usage_requests: 0,
            }],
            coverage: Some(UsageCoverageSummary {
                total_requests: 3,
                observed_usage_requests: 2,
                missing_usage_requests: 0,
                unparsed_or_passthrough_requests: 1,
                priced_requests: 1,
                unpriced_requests: 1,
                note: "1 passthrough excluded; 1 unpriced reported as Unknown".into(),
            }),
        };
        let r_j = serde_json::to_value(&report).unwrap();
        assert_eq!(serde_json::from_value::<UsageReport>(r_j).unwrap(), report);
        assert_eq!(
            serde_json::to_value(UsageGroupBy::Time).unwrap(),
            serde_json::json!("time")
        );

        let page = SessionsPage {
            sessions: vec![SessionSummary {
                session_id: "sess-launch-1".into(),
                session_source: "launch_session".into(),
                session_source_note: Some("QioQio console launch".into()),
                agent_id: Some("claude".into()),
                agent_label: "Claude Code".into(),
                providers: vec!["anthropic".into()],
                models: vec!["claude-sonnet-4".into()],
                request_count: 1,
                error_count: 0,
                tokens_in: 1200,
                tokens_out: 300,
                cached: 200,
                cost_estimate: None,
                unpriced_requests: 1,
                started_at: 1000,
                last_activity_at: 2000,
            }],
            total: 1,
        };
        let p_j = serde_json::to_value(&page).unwrap();
        assert_eq!(serde_json::from_value::<SessionsPage>(p_j).unwrap(), page);
        assert_eq!(
            serde_json::from_value::<RequestTimelineEvent>(serde_json::to_value(&ev).unwrap())
                .unwrap(),
            ev
        );
    }

    #[test]
    fn observed_site_candidate_serializes_empty_arrays_explicitly() {
        let candidate = ObservedSiteCandidate {
            host: "open.bigmodel.cn".into(),
            canonical_host: "open.bigmodel.cn".into(),
            name: "open.bigmodel.cn".into(),
            site_url: "https://open.bigmodel.cn".into(),
            site_domains: Vec::new(),
            favicon_url: None,
            site_adapter_id: None,
            protocol_capability: WebProtocolCapability::ObservedTrafficOnly,
            requests: 1,
            last_seen_at: 1000.0,
            browsers: Vec::new(),
            already_registered: false,
            existing_agent_id: None,
            ignored: None,
        };
        let value = serde_json::to_value(&candidate).unwrap();
        assert_eq!(value.get("browsers"), Some(&serde_json::json!([])));
        assert_eq!(value.get("siteDomains"), Some(&serde_json::json!([])));
        assert_eq!(
            serde_json::from_value::<ObservedSiteCandidate>(value).unwrap(),
            candidate
        );
    }
}
