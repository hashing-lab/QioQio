//! Lifecycle and onboarding operation wire types.

use super::agents::AgentKind;
use super::health::{RuntimePhase, SystemProxyHealth};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
