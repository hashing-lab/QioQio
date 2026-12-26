use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Provenance tag enforced on all outputs/artifacts coming from a Cloud Web Worker.
pub const UNTRUSTED_PROVENANCE: &str = "untrusted";

/// Default maximum size of a single artifact (100 MiB).
pub const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 100 * 1024 * 1024;
/// Default maximum cumulative artifact bytes per task (256 MiB).
pub const DEFAULT_MAX_TASK_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;
/// Default task lease duration (15 minutes).
pub const DEFAULT_LEASE_SECS: u64 = 900;
/// Maximum allowed task lease duration (60 minutes).
pub const MAX_LEASE_SECS: u64 = 3600;
/// Minimum allowed task lease duration (60 seconds).
pub const MIN_LEASE_SECS: u64 = 60;
/// Default short-lived download/upload ticket TTL (15 minutes).
pub const DEFAULT_TICKET_TTL_SECS: u64 = 900;

/// Status of a registered cloud worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    #[default]
    Active,
    Revoked,
    Disabled,
}

impl WorkerStatus {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Revoked => "revoked",
            Self::Disabled => "disabled",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "revoked" => Self::Revoked,
            "disabled" => Self::Disabled,
            _ => Self::Active,
        }
    }
}

/// Optional browser wakeup configuration stored per worker (for Chrome extension nudge).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerWakeupConfig {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_selector: Option<String>,
    #[serde(default = "default_wakeup_cooldown_secs")]
    pub cooldown_secs: u64,
}

fn default_wakeup_cooldown_secs() -> u64 {
    60
}

/// Stored worker registration record (never contains raw token).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRecord {
    pub worker_id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub token_prefix: String,
    pub allow_path_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wakeup_config: Option<WorkerWakeupConfig>,
    pub last_seen_ms: u64,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
    pub status: WorkerStatus,
}

/// Request payload to register a new cloud worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorkerRequest {
    pub worker_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub allow_path_token: bool,
    #[serde(default)]
    pub wakeup_config: Option<WorkerWakeupConfig>,
}

/// Response returned once when creating or rotating a worker token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedWorkerResponse {
    pub worker: WorkerRecord,
    /// Raw bearer token shown once upon creation/rotation; never persisted on server.
    pub worker_token: String,
    pub mcp_url: String,
    pub sse_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_mcp_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_sse_url: Option<String>,
}

/// Task lifecycle state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Queued,
    Claimed,
    Running,
    Completed,
    Failed,
    Cancelled,
    DeadLetter,
}

impl TaskStatus {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::DeadLetter => "dead_letter",
        }
    }

    /// Maps into `qioqio_daemon::protocol::CloudWorkerTaskSummary::status` vocabulary.
    #[must_use]
    pub fn summary_status(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed | Self::Running => "leased",
            Self::Completed => "completed",
            Self::Failed | Self::DeadLetter => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn from_db(s: &str) -> Self {
        match s {
            "claimed" => Self::Claimed,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "dead_letter" => Self::DeadLetter,
            _ => Self::Queued,
        }
    }

    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled | Self::DeadLetter)
    }
}

/// Optional downstream Mission enqueue instruction triggered when a task completes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnCompleteMissionSpec {
    pub title: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_slots: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_lock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vantage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_token_budget: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_wall_budget_secs: Option<u64>,
    #[serde(default)]
    pub metadata: Value,
}

/// Request payload to enqueue a new Cloud Web Worker task.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EnqueueTaskRequest {
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_task_kind")]
    pub kind: String,
    pub prompt: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_worker_id: Option<String>,
    #[serde(default)]
    pub required_tags: Vec<String>,
    #[serde(default = "default_task_priority")]
    pub priority: i32,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_complete_enqueue_mission: Option<OnCompleteMissionSpec>,
}

fn default_task_kind() -> String {
    "research".to_owned()
}

fn default_task_priority() -> i32 {
    50
}

fn default_max_attempts() -> u32 {
    3
}

/// Persistent Cloud Web Worker task record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub task_id: String,
    pub kind: String,
    pub title: String,
    pub prompt: String,
    pub status: TaskStatus,
    pub provenance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_worker_id: Option<String>,
    pub required_tags: Vec<String>,
    pub priority: i32,
    pub attempt: u32,
    pub max_attempts: u32,
    pub progress_pct: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_complete_mission: Option<OnCompleteMissionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_mission_id: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<u64>,
}

/// Active lease record for a claimed/running task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub lease_id: String,
    pub task_id: String,
    pub worker_id: String,
    pub claim_token: String,
    pub expires_at_ms: u64,
    pub heartbeat_at_ms: u64,
}

/// Artifact transfer direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactDirection {
    Input,
    Output,
}

impl ArtifactDirection {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }

    #[must_use]
    pub fn from_db(s: &str) -> Self {
        match s {
            "input" => Self::Input,
            _ => Self::Output,
        }
    }
}

/// Artifact availability lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStatus {
    PendingUpload,
    Ready,
    Expired,
}

impl ArtifactStatus {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PendingUpload => "pending_upload",
            Self::Ready => "ready",
            Self::Expired => "expired",
        }
    }

    #[must_use]
    pub fn from_db(s: &str) -> Self {
        match s {
            "pending_upload" => Self::PendingUpload,
            "expired" => Self::Expired,
            _ => Self::Ready,
        }
    }
}

/// Stored metadata for an input or output artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub artifact_id: String,
    pub task_id: String,
    pub name: String,
    pub direction: ArtifactDirection,
    pub provenance: String,
    pub content_type: String,
    pub sha256_hex: String,
    pub byte_len: u64,
    pub storage_rel_path: String,
    pub status: ArtifactStatus,
    pub created_at_ms: u64,
}

/// Task-scoped KV entry written or read by the leased worker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskKvRecord {
    pub task_id: String,
    pub key: String,
    pub layer: String,
    pub kind: String,
    pub value: Value,
    pub author_worker_id: String,
    pub updated_at_ms: u64,
}

/// Ticket operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOp {
    Download,
    Upload,
}

impl TransferOp {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Upload => "upload",
        }
    }

    #[must_use]
    pub fn from_db(s: &str) -> Self {
        match s {
            "download" => Self::Download,
            _ => Self::Upload,
        }
    }
}

/// Short-lived file transfer ticket metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferTicketRecord {
    pub ticket_id: String,
    pub token_hash: String,
    pub artifact_id: String,
    pub task_id: String,
    pub worker_id: String,
    pub op: TransferOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    pub max_bytes: u64,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_at_ms: Option<u64>,
}

/// Detailed view of a task including active lease, artifacts, and scoped KV entries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskDetailResponse {
    pub task: TaskRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_lease: Option<LeaseRecord>,
    pub artifacts: Vec<ArtifactRecord>,
    pub kv_entries: Vec<TaskKvRecord>,
}

/// Collection view returned by Admin `/collect` endpoint and `CloudWorkerClient::collect_task`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CollectTaskResponse {
    pub task: TaskRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    pub provenance: String,
    #[serde(default)]
    pub summary_markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_result: Option<Value>,
    #[serde(default)]
    pub citations: Vec<Value>,
    pub artifacts: Vec<ArtifactRecord>,
    pub kv_entries: Vec<TaskKvRecord>,
}

/// Projection summary suitable for `MissionSummarySnapshot::cloud_tasks`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudTaskSummaryRow {
    pub task_id: String,
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    pub artifact_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_mission_id: Option<String>,
}

/// JSON request payload for attaching small input artifacts via `/admin/v1/tasks/{id}/artifacts/input`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachInputBase64Request {
    pub filename: String,
    pub content_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// Event delivered to [`OnCompleteMissionHook`] when a task finishes with `on_complete_mission`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompleteMissionEvent {
    pub task_id: String,
    pub kind: String,
    pub worker_id: Option<String>,
    pub provenance: String,
    pub summary_markdown: String,
    pub structured_result: Option<Value>,
    pub citations: Vec<Value>,
    pub artifacts: Vec<ArtifactRecord>,
    pub kv_entries: Vec<TaskKvRecord>,
    pub mission_spec: OnCompleteMissionSpec,
}

/// Callback hook allowing `qioqiod` to enqueue a downstream Mission on task completion.
#[async_trait]
pub trait OnCompleteMissionHook: Send + Sync {
    async fn on_complete_enqueue_mission(
        &self,
        event: CompleteMissionEvent,
    ) -> Result<Option<String>, String>;
}

/// Adapter turning an async closure into [`OnCompleteMissionHook`].
pub struct FnMissionHook<F>(pub F);

#[async_trait]
impl<F, Fut> OnCompleteMissionHook for FnMissionHook<F>
where
    F: Fn(CompleteMissionEvent) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<Option<String>, String>> + Send,
{
    async fn on_complete_enqueue_mission(
        &self,
        event: CompleteMissionEvent,
    ) -> Result<Option<String>, String> {
        (self.0)(event).await
    }
}

/// Helper converting `TaskDetailResponse` metadata into `BTreeMap` if needed.
pub type JsonMap = BTreeMap<String, Value>;

/// Current UTC epoch time in milliseconds.
#[must_use]
pub fn now_unix_ms() -> u64 {
    let ms = chrono::Utc::now().timestamp_millis();
    u64::try_from(ms).unwrap_or(0)
}
