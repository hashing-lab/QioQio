//! Deterministic Golden Frame Contract Exporter & Round-Trip Verifier.
//!
//! Exports representative wire frames for `RemoteMuxClientMsg`, `RemoteMuxServerMsg`,
//! `RelayV2Wire`, `RelayHandshakeMsg`, and `E2eeEnvelope` to
//! `clients/packages/protocol/fixtures/golden_frames.ndjson` (one JSON object per line with
//! `{ "schema": "<Type>", "payload": <json> }`) and verifies lossless Rust serde round-trips.

use std::path::PathBuf;

use qioqio_daemon::{
    DeviceRole, E2eeEnvelope, E2eeRole, PairPollOutcome, RelayHandshakeMsg, RelayV2Wire,
    RemoteAgentOption, RemoteApprovalDecision, RemoteBrowseDirEntry, RemoteDiffFile,
    RemoteDiffHunk, RemoteDiffLine, RemoteHostCatalog, RemoteModelOption, RemoteMuxClientMsg,
    RemoteMuxServerMsg, RemoteProjectSummary, RemoteQuestionOption, RemoteScenarioOption,
    RemoteSearchKind, RemoteThreadSnapshot, RemoteThreadSummary, RemoteTimelineItem,
    RemoteWorkLogEntry, RemoteWorkspaceEntry, RemoteWorkspaceEntryKind,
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
    }
}

fn sample_snapshot() -> RemoteThreadSnapshot {
    RemoteThreadSnapshot {
        thread: sample_thread(),
        timeline: vec![
            RemoteTimelineItem::UserMessage {
                id: "u-1".to_owned(),
                text: "Inspect @crates/daemon/src/relay.rs".to_owned(),
                timestamp: "02:00".to_owned(),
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
            },
            RemoteTimelineItem::ProposedPlanCard {
                id: "plan-1".to_owned(),
                title: "Add static_web.rs".to_owned(),
                markdown: "1. Serve assets\n2. Add CSP".to_owned(),
                status: "pending".to_owned(),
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
        },
        RemoteMuxClientMsg::SendPrompt {
            req_id: "req-10".to_owned(),
            thread_id: "thread-1".to_owned(),
            prompt: "Run checks".to_owned(),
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
        },
        RelayV2Wire::PeerLeft {
            peer_id: "peer-1".to_owned(),
        },
        RelayV2Wire::HostOnline {
            host_id: "host-1".to_owned(),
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
    assert_eq!(
        on_disk, ndjson,
        "golden_frames.ndjson drifted from Rust protocol definitions; re-run with QIOQIO_UPDATE_GOLDEN=1"
    );
}
