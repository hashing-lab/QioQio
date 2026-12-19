//! Wire DTOs for Wave 3 Schedules & Settings Center parity.
//!
//! Strictly read-only for provider/model metadata (never transmits API keys, OAuth secrets,
//! or OS proxy takeover controls). All schedule, module, and device mutations are Admin-only.

use serde::{Deserialize, Serialize};

use super::pairing::{DeviceRole, PairChallengeView, PairedDeviceView};
use super::bridge::RemoteAgentOption;

/// Scheduled task summary projected from Desktop / `qioqiod`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteScheduleItem {
    pub id: String,
    pub title: String,
    pub prompt: String,
    /// `"once"` | `"interval"` | `"cron"`
    pub trigger_kind: String,
    /// Human-editable trigger expression (`"30m"`, `"0 9 * * *"`, or ISO datetime).
    pub trigger_expr: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub work_mode: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub run_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
}

/// Recent schedule execution log entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteScheduleRunItem {
    pub run_id: String,
    pub schedule_id: String,
    #[serde(default)]
    pub schedule_title: String,
    pub status: String,
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Payload for creating or updating a scheduled task (Admin only).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteUpsertScheduleRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub prompt: String,
    /// `"once"` | `"interval"` | `"cron"`
    pub trigger_kind: String,
    pub trigger_expr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
}

/// Action on an existing scheduled task (Admin only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteScheduleAction {
    ToggleEnabled,
    RunNow,
    Delete,
}

/// Sanitized read-only LLM provider summary (NEVER exposes API keys or secrets).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteProviderSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub key_stored: bool,
    #[serde(default)]
    pub health: String,
    #[serde(default)]
    pub model_count: usize,
}

/// Discovered local/workspace skill summary.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSkillSummary {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
}

/// M01–M13 hot-plug module state entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteModuleSummary {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub overridden: bool,
}

/// Host environment doctor item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteEnvCheckItem {
    pub id: String,
    pub category: String,
    pub title: String,
    pub severity: String,
    #[serde(default)]
    pub detail: String,
}

/// Unified sanitized Settings overview snapshot for the Web Settings Center.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSettingsOverview {
    #[serde(default)]
    pub providers: Vec<RemoteProviderSummary>,
    #[serde(default)]
    pub agents: Vec<RemoteAgentOption>,
    #[serde(default)]
    pub skills: Vec<RemoteSkillSummary>,
    #[serde(default)]
    pub modules: Vec<RemoteModuleSummary>,
    #[serde(default)]
    pub env_checked_at: String,
    #[serde(default)]
    pub env_checks: Vec<RemoteEnvCheckItem>,
    #[serde(default)]
    pub paired_devices: Vec<PairedDeviceView>,
    #[serde(default)]
    pub pending_pairings: Vec<PairChallengeView>,
}

/// Admin device management action on `RemotePairingStore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteDeviceAdminAction {
    ApprovePairing,
    RejectPairing,
    RevokeDevice,
}

/// Helper bundle for `ManagePairedDevice`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDeviceAdminRequest {
    pub action: RemoteDeviceAdminAction,
    pub target_id: String,
    pub role: Option<DeviceRole>,
}
