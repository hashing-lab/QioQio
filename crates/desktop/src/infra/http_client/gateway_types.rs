//! Gateway wire data that is adapted for desktop views.

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Typed provider summary returned by Gateway Control API `GET /api/providers`.
/// Maps directly to canonical `qioqio_contract::api::ProviderConfig` (never carries raw secrets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayProviderSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default, alias = "hasKey")]
    pub key_stored: bool,
    #[serde(default)]
    pub local: Option<bool>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub health: String,
    #[serde(default)]
    pub p50: Option<f64>,
    #[serde(default)]
    pub err_rate: Option<f64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_limits: qioqio_contract::ProviderModelLimits,
    #[serde(default)]
    pub auth_type: Option<String>,
}

impl GatewayProviderSummary {
    pub fn display_name(&self) -> &str {
        if !self.name.trim().is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    pub fn is_local(&self) -> bool {
        self.local.unwrap_or(false)
            || self.base_url.contains("127.0.0.1")
            || self.base_url.contains("localhost")
    }
}

/// Payload for creating a provider via `POST /api/providers` (never carries plaintext API keys).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateGatewayProviderRequest {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_limits: qioqio_contract::ProviderModelLimits,
}

/// Payload for updating an existing provider's metadata via `PATCH /api/providers/{id}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateGatewayProviderRequest {
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    pub local: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub model_limits: qioqio_contract::ProviderModelLimits,
}

/// Lightweight decoded skill summary from `GET /api/capabilities/snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySkillSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub read_only: bool,
}

/// Lightweight decoded MCP declared tool/resource/prompt item from `GET /api/capabilities/snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpDeclaredItem {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Lightweight decoded MCP server summary from `GET /api/capabilities/snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayMcpSummary {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub command_or_url: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_keys: Vec<String>,
    #[serde(default)]
    pub connection_status: String,
    #[serde(default)]
    pub config_enabled: bool,
    #[serde(default)]
    pub authorized: bool,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub declared_tools: Vec<GatewayMcpDeclaredItem>,
}

/// Decoded snapshot summary from `GET /api/capabilities/snapshot` & `POST /api/capabilities/scan`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCapabilitiesSummary {
    #[serde(default)]
    pub last_scanned_at: u64,
    #[serde(default)]
    pub skills: Vec<GatewaySkillSummary>,
    #[serde(default)]
    pub mcp_servers: Vec<GatewayMcpSummary>,
}

/// Pending Browser Extension pairing request from `GET /api/extension/pair/pending`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPairSession {
    pub pair_id: String,
    #[serde(default)]
    pub extension_id: String,
    #[serde(default)]
    pub extension_origin: String,
    #[serde(default)]
    pub extension_name: Option<String>,
    #[serde(default)]
    pub browser_hint: Option<String>,
    #[serde(default)]
    pub status: String,
}

/// Summary of a pending/recent Gateway capability approval returned by `GET /api/capabilities/approvals`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCapabilityApproval {
    pub approval_id: String,
    #[serde(default)]
    pub capability_kind: String,
    #[serde(default)]
    pub capability_id: String,
    #[serde(default)]
    pub capability_name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub arguments_summary: String,
    #[serde(default)]
    pub side_effects_hint: String,
    #[serde(default)]
    pub status: String,
}

/// Snapshot returned by `GET /api/capabilities/approvals`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayApprovalsSnapshot {
    #[serde(default)]
    pub pending: Vec<GatewayCapabilityApproval>,
    #[serde(default)]
    pub recent: Vec<GatewayCapabilityApproval>,
}

/// Live browser extension research readiness from `GET /api/v1/research/extension-status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionResearchStatusSummary {
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub research_enabled: bool,
    #[serde(default)]
    pub last_heartbeat_ms: Option<u64>,
    #[serde(default)]
    pub active_web_ai_sites: Vec<String>,
    #[serde(default)]
    pub pending_tasks: usize,
    #[serde(default)]
    pub in_flight_tasks: usize,
}
