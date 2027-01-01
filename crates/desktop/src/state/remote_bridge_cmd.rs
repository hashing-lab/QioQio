//! Async command enum dispatched from `DesktopRemoteBridge` into GPUI's authoritative `AppState`.

use qioqio_daemon::{
    DaemonResult, RemoteApprovalDecision, RemoteContextChip, RemoteCreateThreadRequest,
    RemoteGitAction, RemoteMilestoneItem, RemoteQueueAction, RemoteScheduleAction,
    RemoteScheduleItem, RemoteScheduleRunItem, RemoteSettingsOverview, RemoteTaskAction,
    RemoteTaskItem, RemoteThreadGitStatus, RemoteThreadMetaUpdate, RemoteThreadSummary,
    RemoteUpsertScheduleRequest,
};
use tokio::sync::oneshot;

/// Command dispatched from a remote Mobile/Browser client into Desktop's GPUI `AppState`.
pub enum DesktopRemoteCommand {
    CreateThread {
        req: RemoteCreateThreadRequest,
        reply: oneshot::Sender<DaemonResult<RemoteThreadSummary>>,
    },
    SetThreadConfig {
        thread_id: String,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
        reasoning_effort: Option<String>,
        reply: oneshot::Sender<DaemonResult<RemoteThreadSummary>>,
    },
    UpdateThreadMeta {
        thread_id: String,
        update: RemoteThreadMetaUpdate,
        reply: oneshot::Sender<DaemonResult<RemoteThreadSummary>>,
    },
    DeleteThread {
        thread_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    ManageQueue {
        thread_id: String,
        action: RemoteQueueAction,
        msg_id: Option<String>,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    DismissErrorBanner {
        thread_id: String,
        banner_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    SendPrompt {
        thread_id: String,
        prompt: String,
        chips: Vec<RemoteContextChip>,
        target_member_ids: Vec<String>,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    ResolveApproval {
        thread_id: String,
        card_id: String,
        decision: RemoteApprovalDecision,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    AnswerQuestion {
        thread_id: String,
        card_id: String,
        selected_ids: Vec<String>,
        custom_note: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    ResolvePlan {
        thread_id: String,
        card_id: String,
        approve: bool,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    RewindThread {
        thread_id: String,
        target_message_id: String,
        revert_files: bool,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    CancelTurn {
        thread_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    CompactThread {
        thread_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    GitThreadAction {
        thread_id: String,
        action: RemoteGitAction,
        path: Option<String>,
        message: Option<String>,
        branch: Option<String>,
        stage_all_if_none: bool,
        reply: oneshot::Sender<DaemonResult<RemoteThreadGitStatus>>,
    },
    MutateThreadTask {
        thread_id: String,
        action: RemoteTaskAction,
        item_id: Option<String>,
        title: Option<String>,
        reply: oneshot::Sender<DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)>>,
    },
    RewindSessionEvent {
        thread_id: String,
        event_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    UpsertSchedule {
        schedule: RemoteUpsertScheduleRequest,
        reply: oneshot::Sender<DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)>>,
    },
    ScheduleAction {
        schedule_id: String,
        action: RemoteScheduleAction,
        reply: oneshot::Sender<DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)>>,
    },
    ToggleModule {
        module_id: String,
        scope: Option<String>,
        project_id: Option<String>,
        thread_id: Option<String>,
        reply: oneshot::Sender<DaemonResult<RemoteSettingsOverview>>,
    },
}
