//! Multiplexed client-to-host and host-to-client RPC wire messages shared identically across
//! direct LAN/Tailscale WebSocket v2 and E2EE Relay v2.

use serde::{Deserialize, Serialize};

use crate::error::DaemonResult;
use crate::protocol::OutboundRedactor;

use super::bridge::{
    RemoteApprovalDecision, RemoteBrowseDirEntry, RemoteHostCatalog, RemoteProjectSummary,
    RemoteSearchKind, RemoteThreadSnapshot, RemoteThreadSummary, RemoteWorkspaceEntry,
};
use super::bridge_dock::{
    RemoteBlackboardEntry, RemoteGitAction, RemoteMilestoneItem, RemoteSessionEventNode,
    RemoteTaskAction, RemoteTaskItem, RemoteThreadFileContent, RemoteThreadFileEntry,
    RemoteThreadGitStatus,
};
use super::bridge_ext::{
    RemoteContextChip, RemotePendingApprovalSummary, RemoteQueueAction,
};
use super::bridge_settings::{
    RemoteDeviceAdminAction, RemoteScheduleAction, RemoteScheduleItem, RemoteScheduleRunItem,
    RemoteSettingsOverview, RemoteUpsertScheduleRequest,
};

fn default_search_limit() -> usize {
    40
}

/// Multiplexed client-to-host message carried either inside E2EE Relay envelopes or direct WS v2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteMuxClientMsg {
    /// Authenticate an already-paired device over E2EE Relay (proves knowledge of `device_token`).
    AuthVerify {
        device_token: String,
    },
    /// Claim a QR pairing challenge over E2EE Relay (runs inside the bootstrap-PSK E2EE channel).
    PairClaim {
        pair_id: String,
        #[serde(default)]
        device_name: String,
        #[serde(default)]
        requested_role: super::pairing::DeviceRole,
    },
    /// Poll a claimed pairing challenge over E2EE Relay until approved/rejected/expired.
    PairPoll {
        pair_id: String,
        poll_secret: String,
    },
    ListProjects {
        #[serde(default)]
        req_id: String,
    },
    ListWorkspaces {
        #[serde(default)]
        req_id: String,
    },
    BrowseHostDir {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        path: Option<String>,
    },
    SearchWorkspaceEntries {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        kind: RemoteSearchKind,
        #[serde(default = "default_search_limit")]
        limit: usize,
    },
    GetHostCatalog {
        #[serde(default)]
        req_id: String,
    },
    ListThreads {
        #[serde(default)]
        req_id: String,
    },
    SubscribeThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        last_revision: u64,
    },
    UnsubscribeThread,
    CreateThread {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        initial_prompt: Option<String>,
        #[serde(default)]
        scenario: Option<String>,
        #[serde(default)]
        work_mode: Option<String>,
        #[serde(default)]
        model_id: Option<String>,
        #[serde(default)]
        agent_backend: Option<String>,
        #[serde(default)]
        use_git_worktree: bool,
        #[serde(default)]
        workdir_override: Option<String>,
    },
    SetThreadConfig {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        scenario: Option<String>,
        #[serde(default)]
        work_mode: Option<String>,
        #[serde(default)]
        model_id: Option<String>,
        #[serde(default)]
        agent_backend: Option<String>,
        #[serde(default)]
        reasoning_effort: Option<String>,
    },
    UpdateThreadMeta {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        pinned: Option<bool>,
        #[serde(default)]
        archived: Option<bool>,
    },
    DeleteThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    ManageQueue {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        action: RemoteQueueAction,
        #[serde(default)]
        msg_id: Option<String>,
    },
    DismissErrorBanner {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        banner_id: String,
    },
    ListPendingApprovals {
        #[serde(default)]
        req_id: String,
    },
    SendPrompt {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        prompt: String,
        #[serde(default)]
        chips: Vec<RemoteContextChip>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_member_ids: Vec<String>,
    },
    ResolveApproval {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        decision: RemoteApprovalDecision,
    },
    AnswerQuestion {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        #[serde(default)]
        selected_ids: Vec<String>,
        #[serde(default)]
        custom_note: String,
    },
    ResolvePlan {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        card_id: String,
        approve: bool,
    },
    RewindThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        target_message_id: String,
        #[serde(default)]
        revert_files: bool,
    },
    CancelTurn {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    CompactThread {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    // --- Wave 2: 6-Tab Right Dock RPCs ---
    ListThreadFiles {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        rel_dir: Option<String>,
    },
    ReadThreadFile {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        rel_path: String,
    },
    GetThreadGitStatus {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    GitThreadAction {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        action: RemoteGitAction,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        stage_all_if_none: bool,
    },
    GetThreadBlackboard {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    GetThreadTasks {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    MutateThreadTask {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        action: RemoteTaskAction,
        #[serde(default)]
        item_id: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    GetThreadSessionTree {
        #[serde(default)]
        req_id: String,
        thread_id: String,
    },
    RewindSessionEvent {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        event_id: String,
    },
    // --- Wave 3: Schedules & Settings Center RPCs ---
    ListSchedules {
        #[serde(default)]
        req_id: String,
    },
    UpsertSchedule {
        #[serde(default)]
        req_id: String,
        schedule: RemoteUpsertScheduleRequest,
    },
    ScheduleAction {
        #[serde(default)]
        req_id: String,
        schedule_id: String,
        action: RemoteScheduleAction,
    },
    GetSettingsOverview {
        #[serde(default)]
        req_id: String,
    },
    ToggleModule {
        #[serde(default)]
        req_id: String,
        module_id: String,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        thread_id: Option<String>,
    },
    ManagePairedDevice {
        #[serde(default)]
        req_id: String,
        action: RemoteDeviceAdminAction,
        target_id: String,
        #[serde(default)]
        role: Option<super::pairing::DeviceRole>,
    },
    // --- Wave 4: Admin-Only E2EE Controlled Web Terminal ---
    TerminalOpen {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
    },
    TerminalInput {
        #[serde(default)]
        req_id: String,
        terminal_id: String,
        data: String,
    },
    TerminalResize {
        #[serde(default)]
        req_id: String,
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    TerminalClose {
        #[serde(default)]
        req_id: String,
        terminal_id: String,
    },
    // --- WebRTC / coturn NAT Hole-Punching Signaling (Encrypted inside E2eeEnvelope) ---
    RtcOffer {
        #[serde(default)]
        req_id: String,
        sdp: String,
    },
    RtcIceCandidate {
        candidate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mline_index: Option<u16>,
    },
    Ping {
        ts_ms: u64,
    },
}

/// Multiplexed host-to-client message (always scrubbed by `OutboundRedactor` before leaving host).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RemoteMuxServerMsg {
    AuthOk {
        device_id: String,
        role: super::pairing::DeviceRole,
        host_name: String,
    },
    PairClaimed {
        pair_id: String,
        poll_secret: String,
        confirm_code: String,
    },
    PairPollResult {
        outcome: super::pairing::PairPollOutcome,
    },
    Projects {
        #[serde(default)]
        req_id: String,
        projects: Vec<RemoteProjectSummary>,
    },
    Workspaces {
        #[serde(default)]
        req_id: String,
        recent_projects: Vec<RemoteProjectSummary>,
        allowed_roots: Vec<String>,
    },
    HostDirListing {
        #[serde(default)]
        req_id: String,
        current_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_path: Option<String>,
        entries: Vec<RemoteBrowseDirEntry>,
    },
    WorkspaceEntries {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        entries: Vec<RemoteWorkspaceEntry>,
    },
    HostCatalog {
        #[serde(default)]
        req_id: String,
        catalog: RemoteHostCatalog,
    },
    Threads {
        #[serde(default)]
        req_id: String,
        threads: Vec<RemoteThreadSummary>,
    },
    ThreadSnapshot {
        #[serde(default)]
        req_id: String,
        snapshot: RemoteThreadSnapshot,
    },
    ThreadCreated {
        #[serde(default)]
        req_id: String,
        thread: RemoteThreadSummary,
    },
    PendingApprovals {
        #[serde(default)]
        req_id: String,
        approvals: Vec<RemotePendingApprovalSummary>,
    },
    // --- Wave 2: 6-Tab Right Dock Responses ---
    ThreadFiles {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        current_dir: String,
        entries: Vec<RemoteThreadFileEntry>,
    },
    ThreadFileContent {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        file: RemoteThreadFileContent,
    },
    ThreadGitStatus {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        status: RemoteThreadGitStatus,
    },
    ThreadBlackboard {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        entries: Vec<RemoteBlackboardEntry>,
    },
    ThreadTasks {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        tasks: Vec<RemoteTaskItem>,
        milestones: Vec<RemoteMilestoneItem>,
    },
    ThreadSessionTree {
        #[serde(default)]
        req_id: String,
        thread_id: String,
        events: Vec<RemoteSessionEventNode>,
    },
    // --- Wave 3: Schedules & Settings Center Responses ---
    SchedulesSnapshot {
        #[serde(default)]
        req_id: String,
        schedules: Vec<RemoteScheduleItem>,
        recent_runs: Vec<RemoteScheduleRunItem>,
    },
    SettingsOverview {
        #[serde(default)]
        req_id: String,
        overview: RemoteSettingsOverview,
    },
    // --- Wave 4: Admin-Only E2EE Controlled Web Terminal Responses ---
    TerminalOpened {
        #[serde(default)]
        req_id: String,
        terminal_id: String,
        thread_id: String,
        cwd: String,
        shell: String,
    },
    TerminalOutput {
        terminal_id: String,
        data: String,
    },
    TerminalExited {
        terminal_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default)]
        reason: String,
    },
    // --- WebRTC / coturn NAT Hole-Punching Signaling Responses ---
    RtcAnswer {
        #[serde(default)]
        req_id: String,
        sdp: String,
    },
    RtcIceCandidate {
        candidate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mline_index: Option<u16>,
    },
    Ack {
        #[serde(default)]
        req_id: String,
        ok: bool,
    },
    Notice {
        kind: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Error {
        #[serde(default)]
        req_id: String,
        code: String,
        message: String,
    },
    Pong {
        ts_ms: u64,
    },
}

/// Serializes a [`RemoteMuxServerMsg`] with mandatory [`OutboundRedactor`] scrubbing.
pub fn encode_redacted_mux_msg(
    msg: &RemoteMuxServerMsg,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<String> {
    let mut val = serde_json::to_value(msg)?;
    if !matches!(
        msg,
        RemoteMuxServerMsg::PairPollResult { .. }
            | RemoteMuxServerMsg::PairClaimed { .. }
            | RemoteMuxServerMsg::RtcAnswer { .. }
            | RemoteMuxServerMsg::RtcIceCandidate { .. }
    ) {
        redactor.redact_value(&mut val);
    }
    Ok(serde_json::to_string(&val)?)
}
