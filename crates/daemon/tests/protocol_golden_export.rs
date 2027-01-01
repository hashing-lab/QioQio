//! Deterministic Golden Frame Contract Exporter & Round-Trip Verifier.
//!
//! Exports representative wire frames for `RemoteMuxClientMsg`, `RemoteMuxServerMsg`,
//! `RelayV2Wire`, `RelayHandshakeMsg`, and `E2eeEnvelope` to
//! `clients/packages/protocol/fixtures/golden_frames.ndjson` (one JSON object per line with
//! `{ "schema": "<Type>", "payload": <json> }`) and verifies lossless Rust serde round-trips.

use std::path::PathBuf;

use qioqio_daemon::{
    DeviceRole, E2eeEnvelope, E2eeRole, PairPollOutcome, PairedDeviceView, RelayHandshakeMsg,
    RelayV2Wire, RemoteAgentOption, RemoteApprovalDecision, RemoteBlackboardEntry,
    RemoteBrowseDirEntry, RemoteContextChip, RemoteDeviceAdminAction, RemoteDiffFile,
    RemoteDiffHunk, RemoteDiffLine, RemoteEnvCheckItem, RemoteGitAction, RemoteGitCommitSummary,
    RemoteHostCatalog, RemoteMilestoneItem, RemoteModelOption, RemoteModuleSummary,
    RemoteMuxClientMsg, RemoteMuxServerMsg, RemotePendingApprovalSummary, RemotePlanStep,
    RemoteProjectSummary, RemoteProviderSummary, RemoteQuestionOption, RemoteQueueAction,
    RemoteQueuedMessage, RemoteScenarioOption, RemoteScheduleAction, RemoteScheduleItem,
    RemoteScheduleRunItem, RemoteSearchKind, RemoteSessionEventNode, RemoteSettingsOverview,
    RemoteSkillSummary, RemoteTaskAction, RemoteTaskItem, RemoteThreadFileContent,
    RemoteThreadFileEntry, RemoteThreadGitStatus, RemoteThreadSnapshot, RemoteThreadSummary,
    RemoteTimelineItem, RemoteUpsertScheduleRequest, RemoteWorkLogEntry, RemoteWorkspaceEntry,
    RemoteWorkspaceEntryKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Serialize, Deserialize)]
struct GoldenLine {
    schema: String,
    payload: Value,
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../clients/packages/protocol/fixtures/golden_frames.ndjson")
}

fn sample_project() -> RemoteProjectSummary {
    RemoteProjectSummary {
        id: "proj-1".to_owned(),
        name: "qioqio-harness".to_owned(),
        root_path: "/workspace/qioqio-harness".to_owned(),
        default_branch: "main".to_owned(),
        is_remote: false,
    }
}

fn sample_thread() -> RemoteThreadSummary {
    RemoteThreadSummary {
        id: "thread-1".to_owned(),
        project_id: "proj-1".to_owned(),
        project_name: "qioqio-harness".to_owned(),
        title: "Implement E2EE Relay".to_owned(),
        status: "pending_approval".to_owned(),
        model_id: "claude-sonnet-4-5".to_owned(),
        agent_backend: "native".to_owned(),
        work_mode: "act".to_owned(),
        updated_at: "2026-12-19T02:00:00Z".to_owned(),
        last_activity_ms: 1_797_645_600_000,
        pending_approval_count: 1,
        diff_added: 14,
        diff_removed: 3,
        is_streaming: false,
        revision: 4,
        scenario: "software-dev".to_owned(),
        pinned: true,
        archived: false,
        unread: false,
        reasoning_effort: "high".to_owned(),
        workspace_strategy: "local".to_owned(),
        worktree_branch: None,
        project_branch: "main".to_owned(),
        context_used_tokens: 48_000,
        context_limit_tokens: 200_000,
        last_input_tokens: Some(46_500),
        active_context_tokens_est: Some(48_000),
        compaction_supported: true,
        compaction_in_flight: false,
        queued_count: 1,
        task_done: 2,
        task_total: 4,
        participant_count: 0,
    }
}

fn sample_catalog() -> RemoteHostCatalog {
    RemoteHostCatalog {
        models: vec![RemoteModelOption {
            id: "claude-sonnet-4-5".to_owned(),
            label: "Claude Sonnet 4.5".to_owned(),
            provider: "anthropic".to_owned(),
            agent_backend: Some("native".to_owned()),
        }],
        agents: vec![
            RemoteAgentOption {
                id: "native".to_owned(),
                label: "QioQio".to_owned(),
                available: true,
            },
            RemoteAgentOption {
                id: "claude_code".to_owned(),
                label: "Claude Code".to_owned(),
                available: true,
            },
        ],
        scenarios: vec![
            RemoteScenarioOption {
                id: "minimal".to_owned(),
                label: "Minimal".to_owned(),
                description: "Clean, lightweight general assistant".to_owned(),
            },
            RemoteScenarioOption {
                id: "code-audit".to_owned(),
                label: "Code Audit".to_owned(),
                description: "Read-only security and architecture review".to_owned(),
            },
        ],
        work_modes: vec!["act".to_owned(), "plan".to_owned(), "auto".to_owned()],
        default_scenario: "minimal".to_owned(),
        reasoning_efforts: vec![
            "low".to_owned(),
            "medium".to_owned(),
            "high".to_owned(),
            "max".to_owned(),
        ],
        desktop_theme: "cream".to_owned(),
        desktop_locale: "zh-CN".to_owned(),
        desktop_font_size_ui: 16,
        desktop_density: "comfortable".to_owned(),
    }
}

fn sample_snapshot() -> RemoteThreadSnapshot {
    RemoteThreadSnapshot {
        thread: sample_thread(),
        timeline: vec![
            RemoteTimelineItem::UserMessage {
                id: "u-1".to_owned(),
                text: "Inspect @crates/daemon/src/relay.rs".to_owned(),
                chips: vec![RemoteContextChip {
                    id: "chip-1".to_owned(),
                    kind: "file".to_owned(),
                    label: "crates/daemon/src/relay.rs".to_owned(),
                    detail: "Workspace file".to_owned(),
                }],
                timestamp: "02:00".to_owned(),
                target_member_handles: Vec::new(),
            },
            RemoteTimelineItem::AssistantTurn {
                id: "a-1".to_owned(),
                model_id: "claude-sonnet-4-5".to_owned(),
                agent_backend: Some("native".to_owned()),
                thinking_text: Some("Checking frame bounds".to_owned()),
                thinking_duration_ms: 420,
                thinking_active: false,
                work_log: vec![RemoteWorkLogEntry {
                    id: "wl-1".to_owned(),
                    kind: "read".to_owned(),
                    title: "Read relay.rs".to_owned(),
                    target: "crates/daemon/src/relay.rs".to_owned(),
                    status: "done".to_owned(),
                    duration_ms: 12,
                    summary: "Read 200 lines".to_owned(),
                    detail_output: "pub struct RelayServer".to_owned(),
                    diff_stats: Some((14, 3)),
                }],
                markdown: "Looks clean.".to_owned(),
                is_streaming: false,
                duration_ms: 1250,
                tokens_in: 1200,
                tokens_out: 340,
                cached_tokens: 600,
                cost_usd: 0.0042,
                participant_handle: None,
                participant_member_id: None,
                participant_display_name: None,
                participant_accent_slot: None,
                task_worktree_id: None,
            },
            RemoteTimelineItem::ApprovalCard {
                id: "ap-1".to_owned(),
                high_risk: true,
                tool_name: "bash_pty".to_owned(),
                target: "cargo test -p qioqio-daemon".to_owned(),
                preview: "Running daemon tests".to_owned(),
                reason: "Command execution".to_owned(),
                supports_session: false,
                resolution: None,
                participant_handle: None,
            },
            RemoteTimelineItem::AskUserCard {
                id: "ask-1".to_owned(),
                question: "Select target shell".to_owned(),
                options: vec![RemoteQuestionOption {
                    id: "opt-web".to_owned(),
                    label: "Web PWA".to_owned(),
                    description: "Browser companion".to_owned(),
                }],
                multi_select: false,
                selected_ids: vec!["opt-web".to_owned()],
                custom_note: String::new(),
                submitted: true,
                participant_handle: None,
            },
            RemoteTimelineItem::ProposedPlanCard {
                id: "plan-1".to_owned(),
                title: "Add static_web.rs".to_owned(),
                markdown: "1. Serve assets\n2. Add CSP".to_owned(),
                steps: vec![RemotePlanStep {
                    id: "step-1".to_owned(),
                    title: "Serve assets".to_owned(),
                    completed: true,
                }],
                status: "pending".to_owned(),
            },
            RemoteTimelineItem::CheckpointMarker {
                id: "ckpt-1".to_owned(),
                turn_index: 1,
                git_ref: "abc1234".to_owned(),
                files_changed: 2,
                added: 14,
                removed: 3,
                summary: "Turn 1 snapshot".to_owned(),
            },
            RemoteTimelineItem::SessionHandoff {
                id: "handoff-1".to_owned(),
                from_backend: "QioQio".to_owned(),
                to_backend: "Claude Code".to_owned(),
                source_title: "Initial review".to_owned(),
                message_count: 6,
                turn_count: 3,
                summary: "Handed off active audit".to_owned(),
                status: "completed".to_owned(),
                timestamp: "02:03".to_owned(),
            },
            RemoteTimelineItem::ContextCompaction {
                id: "cmp-1".to_owned(),
                summary: "Compacted 18 messages".to_owned(),
                before_messages: 24,
                after_messages: 6,
                timestamp: "02:04".to_owned(),
            },
            RemoteTimelineItem::ErrorBanner {
                id: "err-1".to_owned(),
                title: "Rate limit".to_owned(),
                detail: "Retried after 1s".to_owned(),
                dismissed: false,
            },
        ],
        diffs: vec![RemoteDiffFile {
            id: "diff-1".to_owned(),
            path: "crates/daemon/src/relay.rs".to_owned(),
            status: "M".to_owned(),
            staged: true,
            added: 1,
            removed: 1,
            hunks: vec![RemoteDiffHunk {
                header: "@@ -1,2 +1,2 @@".to_owned(),
                lines: vec![
                    RemoteDiffLine {
                        kind: "del".to_owned(),
                        old_line: Some(1),
                        new_line: None,
                        content: "old line".to_owned(),
                    },
                    RemoteDiffLine {
                        kind: "add".to_owned(),
                        old_line: None,
                        new_line: Some(1),
                        content: "new line".to_owned(),
                    },
                    RemoteDiffLine {
                        kind: "ctx".to_owned(),
                        old_line: Some(2),
                        new_line: Some(2),
                        content: "unchanged".to_owned(),
                    },
                ],
            }],
        }],
        queued_messages: vec![RemoteQueuedMessage {
            id: "qm-1".to_owned(),
            text: "Follow up after tests".to_owned(),
            created_at: "02:05".to_owned(),
            chip_count: 1,
            is_scheduled: false,
        }],
        next_suggestion: Some("Run clippy on crates/daemon".to_owned()),
        room_members: Vec::new(),
        default_target_member_id: None,
        task_worktrees: Vec::new(),
        member_runtime: Vec::new(),
    }
}

fn push_roundtrip<T>(out: &mut Vec<GoldenLine>, schema: &str, value: &T)
where
    T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let json_val = serde_json::to_value(value).expect("serialize golden item");
    let decoded: T = serde_json::from_value(json_val.clone()).expect("deserialize golden item");
    assert_eq!(&decoded, value, "round-trip mismatch for {schema}");
    out.push(GoldenLine {
        schema: schema.to_owned(),
        payload: json_val,
    });
}

fn build_golden_lines() -> Vec<GoldenLine> {
    let mut out = Vec::new();

    let client_msgs = [
        RemoteMuxClientMsg::AuthVerify {
            device_token: "tok-demo-0001".to_owned(),
        },
        RemoteMuxClientMsg::PairClaim {
            pair_id: "pair-1234".to_owned(),
            device_name: "Pixel 9".to_owned(),
            requested_role: DeviceRole::Operator,
        },
        RemoteMuxClientMsg::PairPoll {
            pair_id: "pair-1234".to_owned(),
            poll_secret: "poll-sec-01".to_owned(),
        },
        RemoteMuxClientMsg::ListProjects {
            req_id: "req-1".to_owned(),
        },
        RemoteMuxClientMsg::ListWorkspaces {
            req_id: "req-2".to_owned(),
        },
        RemoteMuxClientMsg::BrowseHostDir {
            req_id: "req-3".to_owned(),
            path: Some("/workspace".to_owned()),
        },
        RemoteMuxClientMsg::SearchWorkspaceEntries {
            req_id: "req-4".to_owned(),
            thread_id: "thread-1".to_owned(),
            query: "relay".to_owned(),
            kind: RemoteSearchKind::All,
            limit: 40,
        },
        RemoteMuxClientMsg::GetHostCatalog {
            req_id: "req-5".to_owned(),
        },
        RemoteMuxClientMsg::ListThreads {
            req_id: "req-6".to_owned(),
        },
        RemoteMuxClientMsg::SubscribeThread {
            req_id: "req-7".to_owned(),
            thread_id: "thread-1".to_owned(),
            last_revision: 3,
        },
        RemoteMuxClientMsg::UnsubscribeThread,
        RemoteMuxClientMsg::CreateThread {
            req_id: "req-8".to_owned(),
            project_id: Some("proj-1".to_owned()),
            title: Some("Audit".to_owned()),
            initial_prompt: Some("Start review".to_owned()),
            scenario: Some("code-audit".to_owned()),
            work_mode: Some("plan".to_owned()),
            model_id: Some("claude-sonnet-4-5".to_owned()),
            agent_backend: Some("native".to_owned()),
            use_git_worktree: true,
            workdir_override: Some("/workspace/qioqio-harness".to_owned()),
        },
        RemoteMuxClientMsg::SetThreadConfig {
            req_id: "req-9".to_owned(),
            thread_id: "thread-1".to_owned(),
            scenario: Some("minimal".to_owned()),
            work_mode: Some("act".to_owned()),
            model_id: Some("claude-sonnet-4-5".to_owned()),
            agent_backend: Some("native".to_owned()),
            reasoning_effort: Some("high".to_owned()),
        },
        RemoteMuxClientMsg::UpdateThreadMeta {
            req_id: "req-9b".to_owned(),
            thread_id: "thread-1".to_owned(),
            title: Some("Renamed thread".to_owned()),
            pinned: Some(true),
            archived: Some(false),
        },
        RemoteMuxClientMsg::DeleteThread {
            req_id: "req-9c".to_owned(),
            thread_id: "thread-2".to_owned(),
        },
        RemoteMuxClientMsg::ManageQueue {
            req_id: "req-9d".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteQueueAction::SendNow,
            msg_id: Some("qm-1".to_owned()),
        },
        RemoteMuxClientMsg::DismissErrorBanner {
            req_id: "req-9e".to_owned(),
            thread_id: "thread-1".to_owned(),
            banner_id: "err-1".to_owned(),
        },
        RemoteMuxClientMsg::ListPendingApprovals {
            req_id: "req-9f".to_owned(),
        },
        RemoteMuxClientMsg::SendPrompt {
            req_id: "req-10".to_owned(),
            thread_id: "thread-1".to_owned(),
            prompt: "Run checks".to_owned(),
            chips: vec![RemoteContextChip {
                id: "chip-1".to_owned(),
                kind: "file".to_owned(),
                label: "crates/daemon/src/relay.rs".to_owned(),
                detail: "Workspace file".to_owned(),
            }],
            target_member_ids: Vec::new(),
        },
        RemoteMuxClientMsg::ResolveApproval {
            req_id: "req-11".to_owned(),
            thread_id: "thread-1".to_owned(),
            card_id: "ap-1".to_owned(),
            decision: RemoteApprovalDecision::AllowOnce,
        },
        RemoteMuxClientMsg::AnswerQuestion {
            req_id: "req-12".to_owned(),
            thread_id: "thread-1".to_owned(),
            card_id: "ask-1".to_owned(),
            selected_ids: vec!["opt-web".to_owned()],
            custom_note: "proceed".to_owned(),
        },
        RemoteMuxClientMsg::ResolvePlan {
            req_id: "req-13".to_owned(),
            thread_id: "thread-1".to_owned(),
            card_id: "plan-1".to_owned(),
            approve: true,
        },
        RemoteMuxClientMsg::RewindThread {
            req_id: "req-14".to_owned(),
            thread_id: "thread-1".to_owned(),
            target_message_id: "u-1".to_owned(),
            revert_files: false,
        },
        RemoteMuxClientMsg::CancelTurn {
            req_id: "req-15".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::CompactThread {
            req_id: "req-16".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::ListThreadFiles {
            req_id: "req-17".to_owned(),
            thread_id: "thread-1".to_owned(),
            rel_dir: Some("crates/daemon".to_owned()),
        },
        RemoteMuxClientMsg::ReadThreadFile {
            req_id: "req-18".to_owned(),
            thread_id: "thread-1".to_owned(),
            rel_path: "crates/daemon/src/lib.rs".to_owned(),
        },
        RemoteMuxClientMsg::GetThreadGitStatus {
            req_id: "req-19".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::GitThreadAction {
            req_id: "req-20".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteGitAction::StageFile,
            path: Some("crates/daemon/src/relay.rs".to_owned()),
            message: None,
            branch: None,
            stage_all_if_none: false,
        },
        RemoteMuxClientMsg::GetThreadBlackboard {
            req_id: "req-21".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::GetThreadTasks {
            req_id: "req-22".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::MutateThreadTask {
            req_id: "req-23".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteTaskAction::AddTask,
            item_id: None,
            title: Some("Verify Wave 2 dock".to_owned()),
        },
        RemoteMuxClientMsg::GetThreadSessionTree {
            req_id: "req-24".to_owned(),
            thread_id: "thread-1".to_owned(),
        },
        RemoteMuxClientMsg::RewindSessionEvent {
            req_id: "req-25".to_owned(),
            thread_id: "thread-1".to_owned(),
            event_id: "ev-01".to_owned(),
        },
        RemoteMuxClientMsg::ListSchedules {
            req_id: "req-26".to_owned(),
        },
        RemoteMuxClientMsg::UpsertSchedule {
            req_id: "req-27".to_owned(),
            schedule: RemoteUpsertScheduleRequest {
                id: None,
                title: "Daily Audit".to_owned(),
                prompt: "Run security checks".to_owned(),
                trigger_kind: "cron".to_owned(),
                trigger_expr: "0 9 * * *".to_owned(),
                project_id: Some("proj-1".to_owned()),
                thread_id: None,
                work_mode: Some("plan".to_owned()),
                enabled: true,
                max_runs: None,
            },
        },
        RemoteMuxClientMsg::ScheduleAction {
            req_id: "req-28".to_owned(),
            schedule_id: "sched-1".to_owned(),
            action: RemoteScheduleAction::ToggleEnabled,
        },
        RemoteMuxClientMsg::GetSettingsOverview {
            req_id: "req-29".to_owned(),
        },
        RemoteMuxClientMsg::ToggleModule {
            req_id: "req-30".to_owned(),
            module_id: "m04_state_blackboard".to_owned(),
            scope: Some("global".to_owned()),
            project_id: None,
            thread_id: None,
        },
        RemoteMuxClientMsg::ManagePairedDevice {
            req_id: "req-31".to_owned(),
            action: RemoteDeviceAdminAction::RevokeDevice,
            target_id: "dev-2".to_owned(),
            role: None,
        },
        RemoteMuxClientMsg::TerminalOpen {
            req_id: "req-32".to_owned(),
            thread_id: "thread-1".to_owned(),
            cols: 100,
            rows: 30,
        },
        RemoteMuxClientMsg::TerminalInput {
            req_id: "req-33".to_owned(),
            terminal_id: "pty-01".to_owned(),
            data: "ls -la\n".to_owned(),
        },
        RemoteMuxClientMsg::TerminalResize {
            req_id: "req-34".to_owned(),
            terminal_id: "pty-01".to_owned(),
            cols: 120,
            rows: 36,
        },
        RemoteMuxClientMsg::TerminalClose {
            req_id: "req-35".to_owned(),
            terminal_id: "pty-01".to_owned(),
        },
        RemoteMuxClientMsg::RtcOffer {
            req_id: "req-36".to_owned(),
            sdp: "v=0\r\n".to_owned(),
        },
        RemoteMuxClientMsg::RtcIceCandidate {
            candidate: "candidate:1 1 UDP 2122252543 127.0.0.1 50000 typ host".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_mline_index: Some(0),
        },
        RemoteMuxClientMsg::Ping {
            ts_ms: 1_797_645_600_000,
        },
    ];
    for msg in &client_msgs {
        push_roundtrip(&mut out, "RemoteMuxClientMsg", msg);
    }

    let server_msgs = [
        RemoteMuxServerMsg::AuthOk {
            device_id: "dev-1".to_owned(),
            role: DeviceRole::Admin,
            host_name: "workstation".to_owned(),
        },
        RemoteMuxServerMsg::PairClaimed {
            pair_id: "pair-1234".to_owned(),
            poll_secret: "poll-sec-01".to_owned(),
            confirm_code: "482910".to_owned(),
        },
        RemoteMuxServerMsg::PairPollResult {
            outcome: PairPollOutcome::Pending {
                confirm_code: "482910".to_owned(),
                expires_at_ms: 1_797_645_780_000,
            },
        },
        RemoteMuxServerMsg::PairPollResult {
            outcome: PairPollOutcome::Approved {
                device_id: "dev-1".to_owned(),
                device_token: "tok-demo-0001".to_owned(),
                role: DeviceRole::Admin,
            },
        },
        RemoteMuxServerMsg::PairPollResult {
            outcome: PairPollOutcome::Rejected,
        },
        RemoteMuxServerMsg::Projects {
            req_id: "req-1".to_owned(),
            projects: vec![sample_project()],
        },
        RemoteMuxServerMsg::Workspaces {
            req_id: "req-2".to_owned(),
            recent_projects: vec![sample_project()],
            allowed_roots: vec!["/workspace".to_owned()],
        },
        RemoteMuxServerMsg::HostDirListing {
            req_id: "req-3".to_owned(),
            current_path: "/workspace".to_owned(),
            parent_path: None,
            entries: vec![RemoteBrowseDirEntry {
                name: "qioqio-harness".to_owned(),
                path: "/workspace/qioqio-harness".to_owned(),
                is_dir: true,
                is_git_repo: true,
            }],
        },
        RemoteMuxServerMsg::WorkspaceEntries {
            req_id: "req-4".to_owned(),
            thread_id: "thread-1".to_owned(),
            entries: vec![
                RemoteWorkspaceEntry {
                    kind: RemoteWorkspaceEntryKind::File,
                    name: "crates/daemon/src/relay.rs".to_owned(),
                    description: "crates/daemon/src".to_owned(),
                    source: "rs".to_owned(),
                },
                RemoteWorkspaceEntry {
                    kind: RemoteWorkspaceEntryKind::Skill,
                    name: "smart-contract-audit".to_owned(),
                    description: "Audit Solidity contracts".to_owned(),
                    source: "workspace".to_owned(),
                },
            ],
        },
        RemoteMuxServerMsg::HostCatalog {
            req_id: "req-5".to_owned(),
            catalog: sample_catalog(),
        },
        RemoteMuxServerMsg::Threads {
            req_id: "req-6".to_owned(),
            threads: vec![sample_thread()],
        },
        RemoteMuxServerMsg::ThreadSnapshot {
            req_id: "req-7".to_owned(),
            snapshot: sample_snapshot(),
        },
        RemoteMuxServerMsg::ThreadCreated {
            req_id: "req-8".to_owned(),
            thread: sample_thread(),
        },
        RemoteMuxServerMsg::PendingApprovals {
            req_id: "req-9f".to_owned(),
            approvals: vec![RemotePendingApprovalSummary {
                thread_id: "thread-1".to_owned(),
                thread_title: "Implement E2EE Relay".to_owned(),
                card_id: "ap-1".to_owned(),
                high_risk: true,
                tool_name: "bash_pty".to_owned(),
                target: "cargo test -p qioqio-daemon".to_owned(),
                reason: "Command execution".to_owned(),
                supports_session: false,
            }],
        },
        RemoteMuxServerMsg::ThreadFiles {
            req_id: "req-17".to_owned(),
            thread_id: "thread-1".to_owned(),
            current_dir: "crates/daemon".to_owned(),
            entries: vec![RemoteThreadFileEntry {
                name: "Cargo.toml".to_owned(),
                rel_path: "crates/daemon/Cargo.toml".to_owned(),
                is_dir: false,
                size_bytes: 1024,
            }],
        },
        RemoteMuxServerMsg::ThreadFileContent {
            req_id: "req-18".to_owned(),
            thread_id: "thread-1".to_owned(),
            file: RemoteThreadFileContent {
                rel_path: "crates/daemon/src/lib.rs".to_owned(),
                content: "pub mod remote_hub;\n".to_owned(),
                truncated: false,
                size_bytes: 20,
                language: "rust".to_owned(),
            },
        },
        RemoteMuxServerMsg::ThreadGitStatus {
            req_id: "req-19".to_owned(),
            thread_id: "thread-1".to_owned(),
            status: RemoteThreadGitStatus {
                is_git_repo: true,
                branch: "main".to_owned(),
                branches: vec!["main".to_owned(), "feat/mobile-e2ee-relay".to_owned()],
                staged_paths: vec!["crates/daemon/src/relay.rs".to_owned()],
                recent_commits: vec![RemoteGitCommitSummary {
                    hash: "1bc0ca3".to_owned(),
                    subject: "feat(desktop): add remote access".to_owned(),
                }],
                total_added: 14,
                total_removed: 3,
            },
        },
        RemoteMuxServerMsg::ThreadBlackboard {
            req_id: "req-21".to_owned(),
            thread_id: "thread-1".to_owned(),
            entries: vec![RemoteBlackboardEntry {
                key: "audit.summary".to_owned(),
                owner: "agent".to_owned(),
                status: "active".to_owned(),
                kind: "note".to_owned(),
                preview: "All checks green".to_owned(),
            }],
        },
        RemoteMuxServerMsg::ThreadTasks {
            req_id: "req-22".to_owned(),
            thread_id: "thread-1".to_owned(),
            tasks: vec![RemoteTaskItem {
                id: "task-1".to_owned(),
                title: "Verify Wave 2 dock".to_owned(),
                status: "in_progress".to_owned(),
                source: "user".to_owned(),
                detail: String::new(),
            }],
            milestones: vec![RemoteMilestoneItem {
                id: "ms-1".to_owned(),
                title: "Wave 2 Complete".to_owned(),
                status: "active".to_owned(),
                source: "user".to_owned(),
                checkpoint_git_ref: Some("abc1234".to_owned()),
            }],
        },
        RemoteMuxServerMsg::ThreadSessionTree {
            req_id: "req-24".to_owned(),
            thread_id: "thread-1".to_owned(),
            events: vec![RemoteSessionEventNode {
                event_id: "ev-01".to_owned(),
                parent_id: None,
                kind: "user_input".to_owned(),
                preview: "Start Wave 2".to_owned(),
                is_head: true,
                depth: 0,
            }],
        },
        RemoteMuxServerMsg::SchedulesSnapshot {
            req_id: "req-26".to_owned(),
            schedules: vec![RemoteScheduleItem {
                id: "sched-1".to_owned(),
                title: "Daily Audit".to_owned(),
                prompt: "Run security checks".to_owned(),
                trigger_kind: "cron".to_owned(),
                trigger_expr: "0 9 * * *".to_owned(),
                project_id: "proj-1".to_owned(),
                thread_id: None,
                work_mode: "plan".to_owned(),
                enabled: true,
                last_status: "idle".to_owned(),
                last_error: None,
                run_count: 1,
                max_runs: None,
                next_run_at_ms: Some(1_797_700_000_000),
                last_run_at_ms: Some(1_797_645_000_000),
            }],
            recent_runs: vec![RemoteScheduleRunItem {
                run_id: "run-1".to_owned(),
                schedule_id: "sched-1".to_owned(),
                schedule_title: "Daily Audit".to_owned(),
                status: "succeeded".to_owned(),
                started_at_ms: 1_797_645_000_000,
                finished_at_ms: Some(1_797_645_010_000),
                summary: "All checks passed".to_owned(),
                error: None,
            }],
        },
        RemoteMuxServerMsg::SettingsOverview {
            req_id: "req-29".to_owned(),
            overview: RemoteSettingsOverview {
                providers: vec![RemoteProviderSummary {
                    id: "anthropic".to_owned(),
                    name: "Anthropic".to_owned(),
                    protocol: "anthropic".to_owned(),
                    base_url: "https://api.anthropic.com".to_owned(),
                    enabled: true,
                    key_stored: true,
                    health: "ok".to_owned(),
                    model_count: 3,
                }],
                agents: vec![RemoteAgentOption {
                    id: "native".to_owned(),
                    label: "QioQio".to_owned(),
                    available: true,
                }],
                skills: vec![RemoteSkillSummary {
                    name: "smart-contract-audit".to_owned(),
                    description: "Audit smart contracts".to_owned(),
                    source: "workspace".to_owned(),
                }],
                modules: vec![RemoteModuleSummary {
                    id: "m04_state_blackboard".to_owned(),
                    label: "M04 · State Blackboard".to_owned(),
                    description: "Persistent shared state".to_owned(),
                    enabled: true,
                    overridden: false,
                }],
                env_checked_at: "2026-12-19 14:00".to_owned(),
                env_checks: vec![RemoteEnvCheckItem {
                    id: "git".to_owned(),
                    category: "toolchain".to_owned(),
                    title: "Git CLI".to_owned(),
                    severity: "ready".to_owned(),
                    detail: "git 2.45".to_owned(),
                }],
                paired_devices: vec![PairedDeviceView {
                    device_id: "dev-1".to_owned(),
                    name: "Pixel 9".to_owned(),
                    role: DeviceRole::Admin,
                    created_at_ms: 1_797_640_000_000,
                    last_seen_ms: 1_797_645_600_000,
                    revoked: false,
                }],
                pending_pairings: Vec::new(),
            },
        },
        RemoteMuxServerMsg::TerminalOpened {
            req_id: "req-32".to_owned(),
            terminal_id: "pty-01".to_owned(),
            thread_id: "thread-1".to_owned(),
            cwd: "/workspace/qioqio-harness".to_owned(),
            shell: "bash".to_owned(),
        },
        RemoteMuxServerMsg::TerminalOutput {
            terminal_id: "pty-01".to_owned(),
            data: "README.md\r\n".to_owned(),
        },
        RemoteMuxServerMsg::TerminalExited {
            terminal_id: "pty-01".to_owned(),
            exit_code: Some(0),
            reason: "shell exited".to_owned(),
        },
        RemoteMuxServerMsg::RtcAnswer {
            req_id: "req-36".to_owned(),
            sdp: "v=0\r\n".to_owned(),
        },
        RemoteMuxServerMsg::RtcIceCandidate {
            candidate: "candidate:1 1 UDP 2122252543 127.0.0.1 50001 typ host".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_mline_index: Some(0),
        },
        RemoteMuxServerMsg::Ack {
            req_id: "req-9".to_owned(),
            ok: true,
        },
        RemoteMuxServerMsg::Notice {
            kind: "approval_needed".to_owned(),
            message: "Pending approval on host thread".to_owned(),
            thread_id: Some("thread-1".to_owned()),
        },
        RemoteMuxServerMsg::Error {
            req_id: "req-9".to_owned(),
            code: "forbidden".to_owned(),
            message: "admin role required".to_owned(),
        },
        RemoteMuxServerMsg::Pong {
            ts_ms: 1_797_645_600_000,
        },
    ];
    for msg in &server_msgs {
        push_roundtrip(&mut out, "RemoteMuxServerMsg", msg);
    }

    let relay_wires = [
        RelayV2Wire::Forward {
            peer_id: "peer-1".to_owned(),
            payload: json!({ "version": 1, "room_id": "host-1", "sender": "client", "seq": 1, "ciphertext_b64": "AAAA" }),
        },
        RelayV2Wire::Kick {
            peer_id: "peer-1".to_owned(),
        },
        RelayV2Wire::PeerJoined {
            peer_id: "peer-1".to_owned(),
            ice_servers: Vec::new(),
        },
        RelayV2Wire::PeerLeft {
            peer_id: "peer-1".to_owned(),
        },
        RelayV2Wire::HostOnline {
            host_id: "host-1".to_owned(),
            ice_servers: Vec::new(),
        },
        RelayV2Wire::HostOffline {
            host_id: "host-1".to_owned(),
        },
        RelayV2Wire::Error {
            code: "room_full".to_owned(),
            message: "too many concurrent devices".to_owned(),
        },
    ];
    for wire in &relay_wires {
        push_roundtrip(&mut out, "RelayV2Wire", wire);
    }

    let handshakes = [
        RelayHandshakeMsg::ClientHello {
            mode: "pair".to_owned(),
            client_pub_b64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
            pair_id: Some("pair-1234".to_owned()),
            device_id: None,
        },
        RelayHandshakeMsg::HostHello {
            host_pub_b64: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=".to_owned(),
            mode: "pair".to_owned(),
        },
        RelayHandshakeMsg::Reject {
            code: "invalid_pair_id".to_owned(),
            message: "handshake rejected by host".to_owned(),
        },
    ];
    for hs in &handshakes {
        let json_val = serde_json::to_value(hs).expect("serialize RelayHandshakeMsg");
        let _decoded: RelayHandshakeMsg =
            serde_json::from_value(json_val.clone()).expect("deserialize RelayHandshakeMsg");
        out.push(GoldenLine {
            schema: "RelayHandshakeMsg".to_owned(),
            payload: json_val,
        });
    }

    let env = E2eeEnvelope {
        version: 1,
        room_id: "host-1".to_owned(),
        sender: E2eeRole::Client,
        seq: 1,
        ciphertext_b64: "AQIDBAUGBwgJCgsMDQ4PEA==".to_owned(),
    };
    push_roundtrip(&mut out, "E2eeEnvelope", &env);

    out
}

#[test]
fn protocol_golden_frames_roundtrip_and_match_fixture() {
    let lines = build_golden_lines();
    let mut ndjson = String::new();
    for line in &lines {
        ndjson.push_str(&serde_json::to_string(line).expect("serialize golden line"));
        ndjson.push('\n');
    }

    let path = fixture_path();
    let force_update = std::env::var("QIOQIO_UPDATE_GOLDEN").as_deref() == Ok("1");
    if !path.exists() || force_update {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixtures dir");
        }
        std::fs::write(&path, &ndjson).expect("write golden_frames.ndjson");
    }

    let on_disk = std::fs::read_to_string(&path).expect("read golden_frames.ndjson");
    let parse_ndjson = |raw: &str| -> Vec<Value> {
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("valid golden JSON line"))
            .collect()
    };
    let on_disk_vals = parse_ndjson(&on_disk);
    let expected_vals = parse_ndjson(&ndjson);
    assert_eq!(
        on_disk_vals, expected_vals,
        "golden_frames.ndjson drifted from Rust protocol definitions; re-run with QIOQIO_UPDATE_GOLDEN=1"
    );
}

#[test]
fn room_projection_fields_skip_defaults_and_roundtrip_losslessly() {
    use qioqio_daemon::local_session::RoomMemberSpec;
    use qioqio_daemon::{DefaultSecretRedactor, encode_redacted_mux_msg};

    // 1. Empty/default Room projection fields are omitted from serialized JSON.
    let base_snap = sample_snapshot();
    let base_val = serde_json::to_value(&base_snap).expect("serialize default snapshot");
    assert!(base_val.get("room_members").is_none());
    assert!(base_val["thread"].get("participant_count").is_none());
    for item in base_val["timeline"].as_array().expect("timeline array") {
        assert!(item.get("participant_handle").is_none());
    }
    let legacy_decoded: RemoteThreadSnapshot =
        serde_json::from_value(base_val).expect("deserialize legacy snapshot without room fields");
    assert_eq!(legacy_decoded, base_snap);

    let base_prompt = RemoteMuxClientMsg::SendPrompt {
        req_id: "req-base".to_owned(),
        thread_id: "thread-1".to_owned(),
        prompt: "hi".to_owned(),
        chips: Vec::new(),
        target_member_ids: Vec::new(),
    };
    let base_prompt_val = serde_json::to_value(&base_prompt).expect("serialize base SendPrompt");
    assert!(base_prompt_val.get("target_member_ids").is_none());
    let decoded_base_prompt: RemoteMuxClientMsg =
        serde_json::from_value(base_prompt_val).expect("deserialize legacy SendPrompt");
    assert_eq!(decoded_base_prompt, base_prompt);

    // 2. Populated Room projection fields roundtrip losslessly across summary, snapshot, timeline, and SendPrompt.
    let mut room_snap = sample_snapshot();
    room_snap.thread.participant_count = 3;
    room_snap.room_members = vec![
        RoomMemberSpec {
            id: "m-lead".to_owned(),
            handle: "lead".to_owned(),
            display_name: "Lead".to_owned(),
            executor: "native".to_owned(),
            provider: Some("anthropic".to_owned()),
            model_id: Some("claude-sonnet-4-5".to_owned()),
            effort: Some("high".to_owned()),
            role_prompt: Some("Coordinate tasks".to_owned()),
            read_only: false,
            is_lead: true,
            context_window: None,
        },
        RoomMemberSpec {
            id: "m-reviewer".to_owned(),
            handle: "reviewer".to_owned(),
            display_name: "Reviewer".to_owned(),
            executor: "native".to_owned(),
            provider: None,
            model_id: None,
            effort: None,
            role_prompt: Some("Clean read-only review".to_owned()),
            read_only: true,
            is_lead: false,
            context_window: None,
        },
    ];
    for item in &mut room_snap.timeline {
        match item {
            RemoteTimelineItem::AssistantTurn {
                participant_handle, ..
            } => *participant_handle = Some("lead".to_owned()),
            RemoteTimelineItem::ApprovalCard {
                participant_handle, ..
            } => *participant_handle = Some("coder".to_owned()),
            RemoteTimelineItem::AskUserCard {
                participant_handle, ..
            } => *participant_handle = Some("reviewer".to_owned()),
            _ => {}
        }
    }

    let room_val = serde_json::to_value(&room_snap).expect("serialize room snapshot");
    assert_eq!(room_val["thread"]["participant_count"], json!(3));
    assert_eq!(
        room_val["room_members"].as_array().map(Vec::len),
        Some(2)
    );
    let room_decoded: RemoteThreadSnapshot =
        serde_json::from_value(room_val).expect("deserialize room snapshot");
    assert_eq!(room_decoded, room_snap);

    let targeted_prompt = RemoteMuxClientMsg::SendPrompt {
        req_id: "req-room".to_owned(),
        thread_id: "thread-1".to_owned(),
        prompt: "@coder fix auth".to_owned(),
        chips: Vec::new(),
        target_member_ids: vec!["m-coder".to_owned(), "m-reviewer".to_owned()],
    };
    let targeted_val =
        serde_json::to_value(&targeted_prompt).expect("serialize targeted SendPrompt");
    assert_eq!(
        targeted_val["target_member_ids"],
        json!(["m-coder", "m-reviewer"])
    );
    let targeted_decoded: RemoteMuxClientMsg =
        serde_json::from_value(targeted_val).expect("deserialize targeted SendPrompt");
    assert_eq!(targeted_decoded, targeted_prompt);

    // 3. Redactor continues scrubbing secrets inside room_members payloads.
    room_snap.room_members[0].role_prompt =
        Some("Use sk-proj-SecretRoomPromptToken1234567890".to_owned());
    let wire = encode_redacted_mux_msg(
        &RemoteMuxServerMsg::ThreadSnapshot {
            req_id: "req-red".to_owned(),
            snapshot: room_snap,
        },
        &DefaultSecretRedactor::new(),
    )
    .expect("encode redacted room snapshot");
    assert!(!wire.contains("SecretRoomPromptToken1234567890"));
}
