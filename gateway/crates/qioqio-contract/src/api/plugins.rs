//! Plugin lifecycle and external MCP configuration types.

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
