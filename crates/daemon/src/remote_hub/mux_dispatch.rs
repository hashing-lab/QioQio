//! Shared multiplexed RPC/stream dispatcher for Mobile & Browser clients, enforcing RBAC
//! consistently across both direct WebSocket v2 (`/api/remote/v2/ws`) and E2EE Relay v2.

use std::collections::HashSet;
use std::sync::Arc;

use crate::error::DaemonError;

use super::RemoteHubState;
use super::bridge::{
    RemoteCreateThreadRequest, RemoteMuxClientMsg, RemoteMuxServerMsg, RemoteThreadMetaUpdate,
    RemoteTimelineItem,
};
use super::pairing::DeviceRole;

/// Per-peer authenticated state tracked across multiplexed requests.
#[derive(Clone, Debug, Default)]
pub struct MuxPeerSession {
    pub device_id: Option<String>,
    pub role: Option<DeviceRole>,
    pub subscribed_thread_id: Option<String>,
    pub terminal_ids: HashSet<String>,
}

impl MuxPeerSession {
    #[must_use]
    pub fn authenticated(device_id: String, role: DeviceRole) -> Self {
        Self {
            device_id: Some(device_id),
            role: Some(role),
            subscribed_thread_id: None,
            terminal_ids: HashSet::new(),
        }
    }

    #[must_use]
    pub fn is_authenticated(&self) -> bool {
        self.device_id.is_some() && self.role.is_some()
    }
}

/// Dispatches one decoded [`RemoteMuxClientMsg`] against [`RemoteHubState`], returning the
/// response frame(s) to send back to that peer.
pub async fn dispatch_mux_message(
    state: &Arc<RemoteHubState>,
    peer: &mut MuxPeerSession,
    msg: RemoteMuxClientMsg,
) -> Vec<RemoteMuxServerMsg> {
    match msg {
        RemoteMuxClientMsg::Ping { ts_ms } => vec![RemoteMuxServerMsg::Pong { ts_ms }],
        RemoteMuxClientMsg::RtcOffer { req_id, .. } => vec![RemoteMuxServerMsg::Error {
            req_id,
            code: "unsupported".to_owned(),
            message: "WebRTC NAT upgrade is available on Relay sessions only".to_owned(),
        }],
        RemoteMuxClientMsg::RtcIceCandidate { .. } => Vec::new(),
        RemoteMuxClientMsg::PairClaim {
            pair_id,
            device_name,
            requested_role,
        } => match state
            .pairing
            .claim_pairing(&pair_id, device_name, requested_role)
        {
            Ok((poll_secret, confirm_code)) => vec![RemoteMuxServerMsg::PairClaimed {
                pair_id,
                poll_secret,
                confirm_code,
            }],
            Err(err) => vec![RemoteMuxServerMsg::Error {
                req_id: String::new(),
                code: "pair_claim_failed".to_owned(),
                message: err.to_string(),
            }],
        },
        RemoteMuxClientMsg::PairPoll {
            pair_id,
            poll_secret,
        } => {
            let outcome = state.pairing.poll_pairing(&pair_id, &poll_secret);
            vec![RemoteMuxServerMsg::PairPollResult { outcome }]
        }
        RemoteMuxClientMsg::AuthVerify { device_token } => {
            if let Some(dev) = state.pairing.verify_device_token(&device_token) {
                peer.device_id = Some(dev.device_id.clone());
                peer.role = Some(dev.role);
                vec![RemoteMuxServerMsg::AuthOk {
                    device_id: dev.device_id,
                    role: dev.role,
                    host_name: host_display_name(),
                }]
            } else {
                vec![RemoteMuxServerMsg::Error {
                    req_id: String::new(),
                    code: "unauthorized".to_owned(),
                    message: "invalid or revoked device token".to_owned(),
                }]
            }
        }
        other => {
            let Some(role) = peer.role else {
                return vec![RemoteMuxServerMsg::Error {
                    req_id: String::new(),
                    code: "unauthorized".to_owned(),
                    message: "authenticate before issuing workspace commands".to_owned(),
                }];
            };
            dispatch_authenticated(state, peer, role, other).await
        }
    }
}

async fn dispatch_authenticated(
    state: &Arc<RemoteHubState>,
    peer: &mut MuxPeerSession,
    role: DeviceRole,
    msg: RemoteMuxClientMsg,
) -> Vec<RemoteMuxServerMsg> {
    let Some(bridge) = state.workspace_bridge() else {
        return vec![RemoteMuxServerMsg::Error {
            req_id: extract_req_id(&msg),
            code: "bridge_unavailable".to_owned(),
            message: "Desktop workspace bridge is not attached on this host".to_owned(),
        }];
    };

    match msg {
        RemoteMuxClientMsg::ListProjects { req_id } => {
            let projects = bridge.list_projects().await;
            vec![RemoteMuxServerMsg::Projects { req_id, projects }]
        }
        RemoteMuxClientMsg::ListWorkspaces { req_id } => {
            let (recent_projects, allowed_roots) = bridge.list_workspaces().await;
            vec![RemoteMuxServerMsg::Workspaces {
                req_id,
                recent_projects,
                allowed_roots,
            }]
        }
        RemoteMuxClientMsg::BrowseHostDir { req_id, path } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "browsing host directories")];
            }
            match bridge.browse_host_dir(path).await {
                Ok(listing) => vec![RemoteMuxServerMsg::HostDirListing {
                    req_id,
                    current_path: listing.current_path,
                    parent_path: listing.parent_path,
                    entries: listing.entries,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: match &err {
                        DaemonError::Unauthorized(_) => "unauthorized".to_owned(),
                        DaemonError::InvalidTarget(_) => "invalid_target".to_owned(),
                        _ => "browse_host_dir_failed".to_owned(),
                    },
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::SearchWorkspaceEntries {
            req_id,
            thread_id,
            query,
            kind,
            limit,
        } => {
            let clamped = limit.clamp(1, 200);
            match bridge
                .search_workspace_entries(&thread_id, &query, kind, clamped)
                .await
            {
                Ok(entries) => vec![RemoteMuxServerMsg::WorkspaceEntries {
                    req_id,
                    thread_id,
                    entries,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "search_workspace_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::GetHostCatalog { req_id } => {
            let catalog = bridge.get_host_catalog().await;
            vec![RemoteMuxServerMsg::HostCatalog { req_id, catalog }]
        }
        RemoteMuxClientMsg::ListThreads { req_id } => {
            let threads = bridge.list_threads().await;
            vec![RemoteMuxServerMsg::Threads { req_id, threads }]
        }
        RemoteMuxClientMsg::SubscribeThread {
            req_id,
            thread_id,
            last_revision,
        } => {
            if let Some(snapshot) = bridge.get_thread_snapshot(&thread_id).await {
                peer.subscribed_thread_id = Some(thread_id);
                if last_revision > 0 && snapshot.thread.revision == last_revision {
                    vec![RemoteMuxServerMsg::Ack { req_id, ok: true }]
                } else {
                    vec![RemoteMuxServerMsg::ThreadSnapshot { req_id, snapshot }]
                }
            } else {
                vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "thread_not_found".to_owned(),
                    message: format!("thread '{thread_id}' not found"),
                }]
            }
        }
        RemoteMuxClientMsg::UnsubscribeThread => {
            peer.subscribed_thread_id = None;
            Vec::new()
        }
        RemoteMuxClientMsg::CreateThread {
            req_id,
            project_id,
            title,
            initial_prompt,
            scenario,
            work_mode,
            model_id,
            agent_backend,
            use_git_worktree,
            workdir_override,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "creating threads")];
            }
            match bridge
                .create_thread(RemoteCreateThreadRequest {
                    project_id,
                    title,
                    initial_prompt,
                    scenario,
                    work_mode,
                    model_id,
                    agent_backend,
                    use_git_worktree,
                    workdir_override,
                })
                .await
            {
                Ok(thread) => {
                    peer.subscribed_thread_id = Some(thread.id.clone());
                    let mut out = vec![RemoteMuxServerMsg::ThreadCreated {
                        req_id: req_id.clone(),
                        thread: thread.clone(),
                    }];
                    if let Some(snapshot) = bridge.get_thread_snapshot(&thread.id).await {
                        out.push(RemoteMuxServerMsg::ThreadSnapshot {
                            req_id: String::new(),
                            snapshot,
                        });
                    }
                    out
                }
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: match &err {
                        DaemonError::Unauthorized(_) => "unauthorized".to_owned(),
                        DaemonError::InvalidTarget(_) => "invalid_target".to_owned(),
                        _ => "create_thread_failed".to_owned(),
                    },
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::SetThreadConfig {
            req_id,
            thread_id,
            scenario,
            work_mode,
            model_id,
            agent_backend,
            reasoning_effort,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "updating thread configuration")];
            }
            match bridge
                .set_thread_config(
                    &thread_id,
                    scenario,
                    work_mode,
                    model_id,
                    agent_backend,
                    reasoning_effort,
                )
                .await
            {
                Ok(_) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "set_thread_config_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::UpdateThreadMeta {
            req_id,
            thread_id,
            title,
            pinned,
            archived,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "updating thread metadata")];
            }
            match bridge
                .update_thread_meta(
                    &thread_id,
                    RemoteThreadMetaUpdate {
                        title,
                        pinned,
                        archived,
                    },
                )
                .await
            {
                Ok(_) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "update_thread_meta_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::DeleteThread { req_id, thread_id } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "deleting threads")];
            }
            match bridge.delete_thread(&thread_id).await {
                Ok(()) => {
                    if peer.subscribed_thread_id.as_deref() == Some(thread_id.as_str()) {
                        peer.subscribed_thread_id = None;
                    }
                    vec![RemoteMuxServerMsg::Ack { req_id, ok: true }]
                }
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "delete_thread_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::ManageQueue {
            req_id,
            thread_id,
            action,
            msg_id,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "managing queued messages")];
            }
            match bridge.manage_queue(&thread_id, action, msg_id).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "manage_queue_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::DismissErrorBanner {
            req_id,
            thread_id,
            banner_id,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "dismissing error banners")];
            }
            match bridge.dismiss_error_banner(&thread_id, &banner_id).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "dismiss_error_banner_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::ListPendingApprovals { req_id } => {
            let approvals = bridge.list_pending_approvals().await;
            vec![RemoteMuxServerMsg::PendingApprovals { req_id, approvals }]
        }
        RemoteMuxClientMsg::SendPrompt {
            req_id,
            thread_id,
            prompt,
            chips,
            target_member_ids,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "sending prompts")];
            }
            match bridge
                .send_prompt_with_targets(&thread_id, prompt, chips, target_member_ids)
                .await
            {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "send_prompt_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::ResolveApproval {
            req_id,
            thread_id,
            card_id,
            decision,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "resolving approvals")];
            }
            // Enforce RBAC for high-risk approvals: denying is allowed for Operator+,
            // approving a high-risk action requires Admin role.
            if !role.can_admin()
                && decision != super::bridge::RemoteApprovalDecision::Deny
                && let Some(snap) = bridge.get_thread_snapshot(&thread_id).await
                && snap.timeline.iter().any(|item| {
                    matches!(
                        item,
                        RemoteTimelineItem::ApprovalCard {
                            id,
                            high_risk: true,
                            ..
                        } if id == &card_id
                    )
                })
            {
                return vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "forbidden".to_owned(),
                    message: "high-risk approval requires admin device role (deny is allowed for operator)".to_owned(),
                }];
            }
            match bridge.resolve_approval(&thread_id, &card_id, decision).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "resolve_approval_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::AnswerQuestion {
            req_id,
            thread_id,
            card_id,
            selected_ids,
            custom_note,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "answering questions")];
            }
            match bridge
                .answer_question(&thread_id, &card_id, selected_ids, custom_note)
                .await
            {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "answer_question_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::ResolvePlan {
            req_id,
            thread_id,
            card_id,
            approve,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "resolving plans")];
            }
            match bridge.resolve_plan(&thread_id, &card_id, approve).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "resolve_plan_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::RewindThread {
            req_id,
            thread_id,
            target_message_id,
            revert_files,
        } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "rewinding threads")];
            }
            match bridge
                .rewind_thread(&thread_id, &target_message_id, revert_files)
                .await
            {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "rewind_thread_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::CancelTurn { req_id, thread_id } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "cancelling turns")];
            }
            match bridge.cancel_turn(&thread_id).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "cancel_turn_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::CompactThread { req_id, thread_id } => {
            if !role.can_interact() {
                return vec![forbidden(req_id, role, "compacting threads")];
            }
            match bridge.compact_thread(&thread_id).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "compact_thread_failed".to_owned(),
                    message: err.to_string(),
                }],
            }
        }
        RemoteMuxClientMsg::ListThreadFiles { .. }
        | RemoteMuxClientMsg::ReadThreadFile { .. }
        | RemoteMuxClientMsg::GetThreadGitStatus { .. }
        | RemoteMuxClientMsg::GitThreadAction { .. }
        | RemoteMuxClientMsg::GetThreadBlackboard { .. }
        | RemoteMuxClientMsg::GetThreadTasks { .. }
        | RemoteMuxClientMsg::MutateThreadTask { .. }
        | RemoteMuxClientMsg::GetThreadSessionTree { .. }
        | RemoteMuxClientMsg::RewindSessionEvent { .. } => {
            super::mux_dispatch_dock::dispatch_dock_msg(bridge, role, msg)
                .await
                .unwrap_or_default()
        }
        RemoteMuxClientMsg::ListSchedules { .. }
        | RemoteMuxClientMsg::UpsertSchedule { .. }
        | RemoteMuxClientMsg::ScheduleAction { .. }
        | RemoteMuxClientMsg::GetSettingsOverview { .. }
        | RemoteMuxClientMsg::ToggleModule { .. }
        | RemoteMuxClientMsg::ManagePairedDevice { .. } => {
            super::mux_dispatch_settings::dispatch_settings_msg(state, bridge, role, msg)
                .await
                .unwrap_or_default()
        }
        RemoteMuxClientMsg::TerminalOpen { .. }
        | RemoteMuxClientMsg::TerminalInput { .. }
        | RemoteMuxClientMsg::TerminalResize { .. }
        | RemoteMuxClientMsg::TerminalClose { .. } => {
            super::mux_dispatch_terminal::dispatch_terminal_msg(bridge, peer, role, msg)
                .await
                .unwrap_or_default()
        }
        RemoteMuxClientMsg::AuthVerify { .. }
        | RemoteMuxClientMsg::PairClaim { .. }
        | RemoteMuxClientMsg::PairPoll { .. }
        | RemoteMuxClientMsg::RtcOffer { .. }
        | RemoteMuxClientMsg::RtcIceCandidate { .. }
        | RemoteMuxClientMsg::Ping { .. } => Vec::new(),
    }
}

fn forbidden(req_id: String, role: DeviceRole, action: &str) -> RemoteMuxServerMsg {
    RemoteMuxServerMsg::Error {
        req_id,
        code: "forbidden".to_owned(),
        message: format!(
            "device role '{}' is read-only; {action} requires operator or admin role",
            role.as_str()
        ),
    }
}

fn extract_req_id(msg: &RemoteMuxClientMsg) -> String {
    match msg {
        RemoteMuxClientMsg::ListProjects { req_id }
        | RemoteMuxClientMsg::ListWorkspaces { req_id }
        | RemoteMuxClientMsg::BrowseHostDir { req_id, .. }
        | RemoteMuxClientMsg::SearchWorkspaceEntries { req_id, .. }
        | RemoteMuxClientMsg::GetHostCatalog { req_id }
        | RemoteMuxClientMsg::ListThreads { req_id }
        | RemoteMuxClientMsg::SubscribeThread { req_id, .. }
        | RemoteMuxClientMsg::CreateThread { req_id, .. }
        | RemoteMuxClientMsg::SetThreadConfig { req_id, .. }
        | RemoteMuxClientMsg::UpdateThreadMeta { req_id, .. }
        | RemoteMuxClientMsg::DeleteThread { req_id, .. }
        | RemoteMuxClientMsg::ManageQueue { req_id, .. }
        | RemoteMuxClientMsg::DismissErrorBanner { req_id, .. }
        | RemoteMuxClientMsg::ListPendingApprovals { req_id }
        | RemoteMuxClientMsg::SendPrompt { req_id, .. }
        | RemoteMuxClientMsg::ResolveApproval { req_id, .. }
        | RemoteMuxClientMsg::AnswerQuestion { req_id, .. }
        | RemoteMuxClientMsg::ResolvePlan { req_id, .. }
        | RemoteMuxClientMsg::RewindThread { req_id, .. }
        | RemoteMuxClientMsg::CancelTurn { req_id, .. }
        | RemoteMuxClientMsg::CompactThread { req_id, .. }
        | RemoteMuxClientMsg::ListThreadFiles { req_id, .. }
        | RemoteMuxClientMsg::ReadThreadFile { req_id, .. }
        | RemoteMuxClientMsg::GetThreadGitStatus { req_id, .. }
        | RemoteMuxClientMsg::GitThreadAction { req_id, .. }
        | RemoteMuxClientMsg::GetThreadBlackboard { req_id, .. }
        | RemoteMuxClientMsg::GetThreadTasks { req_id, .. }
        | RemoteMuxClientMsg::MutateThreadTask { req_id, .. }
        | RemoteMuxClientMsg::GetThreadSessionTree { req_id, .. }
        | RemoteMuxClientMsg::RewindSessionEvent { req_id, .. }
        | RemoteMuxClientMsg::ListSchedules { req_id }
        | RemoteMuxClientMsg::UpsertSchedule { req_id, .. }
        | RemoteMuxClientMsg::ScheduleAction { req_id, .. }
        | RemoteMuxClientMsg::GetSettingsOverview { req_id }
        | RemoteMuxClientMsg::ToggleModule { req_id, .. }
        | RemoteMuxClientMsg::ManagePairedDevice { req_id, .. }
        | RemoteMuxClientMsg::TerminalOpen { req_id, .. }
        | RemoteMuxClientMsg::TerminalInput { req_id, .. }
        | RemoteMuxClientMsg::TerminalResize { req_id, .. }
        | RemoteMuxClientMsg::TerminalClose { req_id, .. }
        | RemoteMuxClientMsg::RtcOffer { req_id, .. } => req_id.clone(),
        RemoteMuxClientMsg::AuthVerify { .. }
        | RemoteMuxClientMsg::PairClaim { .. }
        | RemoteMuxClientMsg::PairPoll { .. }
        | RemoteMuxClientMsg::UnsubscribeThread
        | RemoteMuxClientMsg::RtcIceCandidate { .. }
        | RemoteMuxClientMsg::Ping { .. } => String::new(),
    }
}

pub(crate) fn host_display_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "QioQio Host".to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tokio::sync::broadcast;

    use super::*;
    use crate::error::DaemonResult;
    use crate::multi_session::MultiSessionManager;
    use crate::remote_hub::bridge::{
        RemoteApprovalDecision, RemoteBridgeEvent, RemoteContextChip, RemoteProjectSummary,
        RemoteThreadSnapshot, RemoteThreadSummary, RemoteWorkspaceBridge,
    };
    use crate::remote_hub::{RemoteHubConfig, RemotePairingStore};

    struct TargetCaptureBridge {
        captured: Mutex<Vec<(String, String, Vec<String>)>>,
        events_tx: broadcast::Sender<RemoteBridgeEvent>,
    }

    #[async_trait::async_trait]
    impl RemoteWorkspaceBridge for TargetCaptureBridge {
        async fn list_projects(&self) -> Vec<RemoteProjectSummary> {
            Vec::new()
        }
        async fn list_threads(&self) -> Vec<RemoteThreadSummary> {
            Vec::new()
        }
        async fn get_thread_snapshot(&self, _thread_id: &str) -> Option<RemoteThreadSnapshot> {
            None
        }
        async fn create_thread(
            &self,
            _req: RemoteCreateThreadRequest,
        ) -> DaemonResult<RemoteThreadSummary> {
            Ok(RemoteThreadSummary::default())
        }
        async fn send_prompt(&self, _thread_id: &str, _prompt: String) -> DaemonResult<()> {
            Ok(())
        }
        async fn send_prompt_with_targets(
            &self,
            thread_id: &str,
            prompt: String,
            _chips: Vec<RemoteContextChip>,
            target_member_ids: Vec<String>,
        ) -> DaemonResult<()> {
            self.captured
                .lock()
                .unwrap()
                .push((thread_id.to_owned(), prompt, target_member_ids));
            Ok(())
        }
        async fn resolve_approval(
            &self,
            _thread_id: &str,
            _card_id: &str,
            _decision: RemoteApprovalDecision,
        ) -> DaemonResult<()> {
            Ok(())
        }
        async fn answer_question(
            &self,
            _thread_id: &str,
            _card_id: &str,
            _selected_ids: Vec<String>,
            _custom_note: String,
        ) -> DaemonResult<()> {
            Ok(())
        }
        async fn cancel_turn(&self, _thread_id: &str) -> DaemonResult<()> {
            Ok(())
        }
        async fn compact_thread(&self, _thread_id: &str) -> DaemonResult<()> {
            Ok(())
        }
        fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
            self.events_tx.subscribe()
        }
    }

    #[tokio::test]
    async fn send_prompt_forwards_target_member_ids_and_enforces_rbac() {
        let (events_tx, _) = broadcast::channel(8);
        let bridge = Arc::new(TargetCaptureBridge {
            captured: Mutex::new(Vec::new()),
            events_tx,
        });
        let state = RemoteHubState::with_components(
            Arc::new(MultiSessionManager::new()),
            Arc::new(RemotePairingStore::new()),
            RemoteHubConfig::loopback(0),
            None,
            Some(bridge.clone()),
        );

        let mut viewer = MuxPeerSession::authenticated("dev-v".to_owned(), DeviceRole::Viewer);
        let denied = dispatch_mux_message(
            &state,
            &mut viewer,
            RemoteMuxClientMsg::SendPrompt {
                req_id: "r1".to_owned(),
                thread_id: "t1".to_owned(),
                prompt: "@coder check".to_owned(),
                chips: Vec::new(),
                target_member_ids: vec!["m-coder".to_owned()],
            },
        )
        .await;
        assert!(matches!(
            denied.as_slice(),
            [RemoteMuxServerMsg::Error { code, .. }] if code == "forbidden"
        ));

        let mut op = MuxPeerSession::authenticated("dev-op".to_owned(), DeviceRole::Operator);
        let ok = dispatch_mux_message(
            &state,
            &mut op,
            RemoteMuxClientMsg::SendPrompt {
                req_id: "r2".to_owned(),
                thread_id: "t1".to_owned(),
                prompt: "@coder check".to_owned(),
                chips: Vec::new(),
                target_member_ids: vec!["m-coder".to_owned(), "m-rev".to_owned()],
            },
        )
        .await;
        assert!(matches!(
            ok.as_slice(),
            [RemoteMuxServerMsg::Ack { req_id, ok: true }] if req_id == "r2"
        ));
        assert_eq!(
            *bridge.captured.lock().unwrap(),
            vec![(
                "t1".to_owned(),
                "@coder check".to_owned(),
                vec!["m-coder".to_owned(), "m-rev".to_owned()]
            )]
        );
    }
}
