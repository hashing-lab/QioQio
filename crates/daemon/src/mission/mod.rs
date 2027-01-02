//! Thread-bound SQLite WAL Mission Queue, mutual-exclusion scheduler, two-tier budgets,
//! hot/cold suspend & resume, and Clean-Epoch continuity for `qioqiod`.

pub mod lifecycle;
pub mod scheduler;
pub mod store;

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::DaemonResult;
pub use crate::protocol::{
    CloudWorkerTaskSummary, MissionStatus, MissionSummarySnapshot, MissionUnitSummary, UnitStatus,
};
pub use lifecycle::{
    CleanEpochArtifacts, MissionAdvisorHook, MissionUnitExecutor, UnitLaunchContext,
    UnitLaunchMode, UnitRunOutcome, UnitTerminationReason, prepare_clean_epoch_handoff,
};
pub use scheduler::{CloudTasksProvider, MissionScheduler, MissionSchedulerConfig, SchedulerControlAdapter};
pub use store::{BudgetDebitOutcome, MissionQueueStore};

/// Configuration for opening and managing [`MissionQueueStore`].
#[derive(Clone, Debug)]
pub struct MissionQueueConfig {
    pub db_path: PathBuf,
    pub sessions_root_dir: Option<PathBuf>,
}

impl MissionQueueConfig {
    #[must_use]
    pub fn new(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            sessions_root_dir: None,
        }
    }

    #[must_use]
    pub fn with_sessions_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.sessions_root_dir = Some(root.into());
        self
    }
}

/// Resolves the default SQLite WAL Mission Queue database path (`$QIOQIO_HOME/missions.db`).
#[must_use]
pub fn default_missions_db_path(qioqio_home: Option<&str>, home: Option<&str>) -> PathBuf {
    let base = if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir).join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio")
    };
    base.join("missions.db")
}

/// Resolves the dedicated local IPC endpoint used by `qioqiod` to serve `ClientFrame::MissionControl`
/// requests even when no interactive hosted chat session is currently open.
///
/// Priority: `QIOQIO_MISSION_CONTROL_IPC` -> `$QIOQIO_HOME/run/mission-control.sock` (or Windows pipe).
#[must_use]
pub fn default_mission_control_ipc_endpoint(
    qioqio_home: Option<&str>,
    home: Option<&str>,
) -> crate::ipc::IpcEndpoint {
    if let Some(raw) = std::env::var("QIOQIO_MISSION_CONTROL_IPC")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return crate::ipc::IpcEndpoint::from_target_string(&raw);
    }
    #[cfg(unix)]
    {
        let path = crate::ipc::resolve_unix_socket_path("mission-control", qioqio_home, home)
            .unwrap_or_else(|_| std::env::temp_dir().join("qioqio/run/mission-control.sock"));
        crate::ipc::IpcEndpoint::UnixSocket(path)
    }
    #[cfg(windows)]
    {
        let _ = (qioqio_home, home);
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_owned());
        let name = crate::ipc::format_windows_pipe_name(&user, "mission-control")
            .unwrap_or_else(|_| r"\\.\pipe\qioqio-mission-control".to_owned());
        crate::ipc::IpcEndpoint::NamedPipe(name)
    }
}

/// Broadcast pause signal compatible with `M17` `PauseState`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseStateSignal {
    pub paused: bool,
    pub release_lock: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
}

/// Persistent row from `missions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionRecord {
    pub mission_id: String,
    pub title: String,
    pub status: MissionStatus,
    pub scenario_profile: String,
    pub workdir: String,
    pub max_slots: usize,
    pub mission_token_budget: u64,
    pub mission_wall_budget_secs: u64,
    pub tokens_used: u64,
    pub wall_secs_used: u64,
    pub advisor_session_id: Option<String>,
    pub provenance: String,
    pub source_cloud_task_id: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Persistent row from `mission_units`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionUnitRecord {
    pub unit_id: String,
    pub mission_id: String,
    pub title: String,
    pub prompt: String,
    pub status: UnitStatus,
    pub priority: i32,
    pub resource_lock: Option<String>,
    pub vantage: Option<String>,
    pub epoch: u32,
    pub session_id: Option<String>,
    pub session_dir: Option<String>,
    pub events_log_path: Option<String>,
    pub head_event_id: Option<String>,
    pub radix_state_path: Option<String>,
    pub unit_token_budget: u64,
    pub unit_wall_budget_secs: u64,
    pub tokens_used: u64,
    pub wall_secs_used: u64,
    #[serde(default)]
    pub epoch_tokens_used: u64,
    #[serde(default)]
    pub epoch_wall_secs_used: u64,
    pub verified_findings: usize,
    pub candidate_findings: usize,
    pub pending_steer: Option<String>,
    pub release_lock_on_pause: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl MissionUnitRecord {
    #[must_use]
    pub fn to_summary(&self) -> MissionUnitSummary {
        MissionUnitSummary {
            unit_id: self.unit_id.clone(),
            title: self.title.clone(),
            status: self.status,
            epoch: self.epoch,
            resource_lock: self.resource_lock.clone(),
            vantage: self.vantage.clone(),
            verified_findings: self.verified_findings,
            candidate_findings: self.candidate_findings,
            tokens_used: self.tokens_used,
            wall_secs_used: self.wall_secs_used,
            session_id: self.session_id.clone(),
        }
    }
}

/// Persistent audit row from `mission_events`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MissionEventRecord {
    pub seq: i64,
    pub mission_id: String,
    pub unit_id: Option<String>,
    pub event_kind: String,
    pub payload_json: Value,
    pub created_at_ms: u64,
}

/// Request to enqueue a new unit inside a Mission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueUnitRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    pub title: String,
    pub prompt: String,
    #[serde(default = "default_unit_priority")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_lock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vantage: Option<String>,
    #[serde(default)]
    pub unit_token_budget: u64,
    #[serde(default)]
    pub unit_wall_budget_secs: u64,
}

const fn default_unit_priority() -> i32 {
    50
}

impl Default for EnqueueUnitRequest {
    fn default() -> Self {
        Self {
            unit_id: None,
            title: String::new(),
            prompt: String::new(),
            priority: default_unit_priority(),
            resource_lock: None,
            vantage: None,
            unit_token_budget: 0,
            unit_wall_budget_secs: 0,
        }
    }
}

/// Request to enqueue a new thread-bound Mission (with initial units).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueMissionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub title: String,
    pub scenario_profile: String,
    pub workdir: String,
    #[serde(default = "default_max_slots")]
    pub max_slots: usize,
    #[serde(default)]
    pub mission_token_budget: u64,
    #[serde(default)]
    pub mission_wall_budget_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_cloud_task_id: Option<String>,
    #[serde(default)]
    pub units: Vec<EnqueueUnitRequest>,
}

const fn default_max_slots() -> usize {
    2
}

impl Default for EnqueueMissionRequest {
    fn default() -> Self {
        Self {
            mission_id: None,
            title: String::new(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: ".".to_owned(),
            max_slots: default_max_slots(),
            mission_token_budget: 0,
            mission_wall_budget_secs: 0,
            advisor_session_id: None,
            provenance: None,
            source_cloud_task_id: None,
            units: Vec::new(),
        }
    }
}

/// Control request dispatched from `ClientFrame::MissionControl`, CLI, or Main Thread tools.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionControlRequest {
    pub mission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub release_lock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_wall_secs: Option<u64>,
}

/// Normalized action parsed from [`MissionControlRequest::action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissionControlAction {
    Pause,
    Resume,
    Steer,
    ExtendBudget,
    Cancel,
    Tick,
}

impl MissionControlAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pause" => Some(Self::Pause),
            "resume" => Some(Self::Resume),
            "steer" => Some(Self::Steer),
            "extend_budget" => Some(Self::ExtendBudget),
            "cancel" => Some(Self::Cancel),
            "tick" | "wakeup" => Some(Self::Tick),
            _ => None,
        }
    }
}

/// Event-driven wakeup notification emitted by [`MissionScheduler`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MissionNotification {
    UnitStarted {
        mission_id: String,
        unit_id: String,
        epoch: u32,
    },
    UnitPaused {
        mission_id: String,
        unit_id: String,
        release_lock: bool,
    },
    UnitSuspended {
        mission_id: String,
        unit_id: String,
    },
    UnitResumed {
        mission_id: String,
        unit_id: String,
    },
    UnitCleanEpoch {
        mission_id: String,
        unit_id: String,
        new_epoch: u32,
    },
    UnitSteered {
        mission_id: String,
        unit_id: String,
        forwarded_hot: bool,
    },
    UnitFindingReported {
        mission_id: String,
        unit_id: String,
        verified_findings: usize,
        candidate_findings: usize,
    },
    UnitCompleted {
        mission_id: String,
        unit_id: String,
        status: UnitStatus,
    },
    UnitBudgetExhausted {
        mission_id: String,
        unit_id: String,
    },
    MissionBudgetPaused {
        mission_id: String,
        tokens_used: u64,
        mission_token_budget: u64,
        wall_secs_used: u64,
        mission_wall_budget_secs: u64,
    },
    MissionBudgetExtended {
        mission_id: String,
        mission_token_budget: u64,
        mission_wall_budget_secs: u64,
    },
    MissionStatusChanged {
        mission_id: String,
        status: MissionStatus,
    },
}

/// Handler bridging [`crate::server::DaemonSessionHost`] (`ClientFrame::MissionControl`) to
/// [`MissionScheduler`] / `qioqiod`.
#[async_trait]
pub trait MissionControlHandler: Send + Sync {
    async fn handle_mission_control(
        &self,
        req: MissionControlRequest,
    ) -> DaemonResult<MissionSummarySnapshot>;

    async fn current_snapshot(
        &self,
        mission_id: Option<&str>,
    ) -> DaemonResult<Option<MissionSummarySnapshot>>;
}

struct MissionControlOnlyBackend {
    session_id: qioqio_core::SessionId,
}

#[async_trait]
impl crate::backend::DaemonSessionBackend for MissionControlOnlyBackend {
    fn session_id(&self) -> qioqio_core::SessionId {
        self.session_id.clone()
    }

    async fn status(&self) -> qioqio_core::SessionStatus {
        qioqio_core::SessionStatus::Active
    }

    async fn head_event_id(&self) -> Option<qioqio_core::EventId> {
        None
    }

    async fn pending_hitl(&self) -> Vec<crate::backend::PendingHitlItem> {
        Vec::new()
    }

    async fn submit_follow_up(
        &self,
        _prompt: String,
        _attachments: Vec<crate::protocol::AttachmentRef>,
    ) -> DaemonResult<()> {
        Err(crate::error::DaemonError::Unsupported(
            "mission-control endpoint only serves MissionControl frames".to_owned(),
        ))
    }

    async fn submit_steer(
        &self,
        _target_agent: Option<String>,
        _message: String,
    ) -> DaemonResult<()> {
        Err(crate::error::DaemonError::Unsupported(
            "mission-control endpoint only serves MissionControl frames".to_owned(),
        ))
    }

    async fn submit_hitl_decision(
        &self,
        _request_id: String,
        _approved: bool,
        _user_input: Option<String>,
    ) -> DaemonResult<()> {
        Err(crate::error::DaemonError::Unsupported(
            "mission-control endpoint only serves MissionControl frames".to_owned(),
        ))
    }

    async fn cancel_current_turn(&self, _target_agent: Option<String>) -> DaemonResult<()> {
        Ok(())
    }

    async fn rewind(
        &self,
        _target_event_id: qioqio_core::EventId,
        _include_workspace: bool,
    ) -> DaemonResult<()> {
        Err(crate::error::DaemonError::Unsupported(
            "mission-control endpoint only serves MissionControl frames".to_owned(),
        ))
    }

    async fn shutdown(&self) -> DaemonResult<()> {
        Ok(())
    }
}

/// Lightweight local IPC listener hosted by `qioqiod` to serve `ClientFrame::MissionControl`
/// requests (`qioqio-harness mission` CLI and `mission_*` tools) even with zero active chat sessions.
pub struct MissionControlIpcServer {
    host: std::sync::Arc<crate::server::DaemonSessionHost>,
    join: tokio::task::JoinHandle<()>,
}

impl MissionControlIpcServer {
    pub async fn bind_and_spawn(
        endpoint: &crate::ipc::IpcEndpoint,
        handler: std::sync::Arc<dyn MissionControlHandler>,
    ) -> DaemonResult<Self> {
        let listener = crate::ipc::IpcListener::bind(endpoint).await?;
        let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = std::sync::Arc::new(MissionControlOnlyBackend {
            session_id: qioqio_core::SessionId::from_string("qioqiod-mission-control"),
        });
        let cfg = crate::server::DaemonHostConfig {
            mission_control: Some(handler),
            ..crate::server::DaemonHostConfig::default()
        };
        let host = crate::server::DaemonSessionHost::start(backend, rx, cfg);
        let serve_host = std::sync::Arc::clone(&host);
        let join = tokio::spawn(async move {
            if let Err(err) = listener.serve(serve_host).await {
                tracing::debug!(error = %err, "mission-control IPC server stopped");
            }
        });
        Ok(Self { host, join })
    }

    #[must_use]
    pub fn host(&self) -> std::sync::Arc<crate::server::DaemonSessionHost> {
        std::sync::Arc::clone(&self.host)
    }

    pub async fn shutdown(self) {
        self.host.trigger_shutdown();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.join).await;
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub(crate) fn mission_status_to_str(status: MissionStatus) -> &'static str {
    match status {
        MissionStatus::Pending => "pending",
        MissionStatus::Running => "running",
        MissionStatus::Paused => "paused",
        MissionStatus::Completed => "completed",
        MissionStatus::Failed => "failed",
        MissionStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn mission_status_from_str(raw: &str) -> MissionStatus {
    match raw {
        "running" => MissionStatus::Running,
        "paused" => MissionStatus::Paused,
        "completed" => MissionStatus::Completed,
        "failed" => MissionStatus::Failed,
        "cancelled" => MissionStatus::Cancelled,
        _ => MissionStatus::Pending,
    }
}

pub(crate) fn unit_status_to_str(status: UnitStatus) -> &'static str {
    match status {
        UnitStatus::Queued => "queued",
        UnitStatus::Running => "running",
        UnitStatus::Paused => "paused",
        UnitStatus::Suspended => "suspended",
        UnitStatus::Succeeded => "succeeded",
        UnitStatus::Failed => "failed",
        UnitStatus::BudgetExhausted => "budget_exhausted",
        UnitStatus::Cancelled => "cancelled",
    }
}

pub(crate) fn unit_status_from_str(raw: &str) -> UnitStatus {
    match raw {
        "running" => UnitStatus::Running,
        "paused" => UnitStatus::Paused,
        "suspended" => UnitStatus::Suspended,
        "succeeded" => UnitStatus::Succeeded,
        "failed" => UnitStatus::Failed,
        "budget_exhausted" => UnitStatus::BudgetExhausted,
        "cancelled" => UnitStatus::Cancelled,
        _ => UnitStatus::Queued,
    }
}
