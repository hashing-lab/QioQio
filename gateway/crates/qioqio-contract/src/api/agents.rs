//! Agent identity, ingress, and launch-session wire types.

use super::policy::{Strategy, StrategyKind};
use serde::{Deserialize, Serialize};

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
