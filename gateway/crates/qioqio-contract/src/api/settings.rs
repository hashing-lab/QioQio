//! Application configuration and settings wire types.

use super::agents::IngressState;
use super::babeltele::{BabelTeleMode, BabelTeleOptions};
use super::request_log::default_log_storage_limit_mb;
use super::tls::EgressTlsProfileBinding;
use crate::ports::PortsConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
