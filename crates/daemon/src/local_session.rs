//! Stdio protocol between the native Desktop client and a local Harness session owner.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalWorkMode {
    #[default]
    Act,
    Plan,
    Auto,
    FullAccess,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMemberSpec {
    pub id: String,
    pub handle: String,
    pub display_name: String,
    /// Executor string: `"native"`, `"acp:claude_code"`, `"acp:codex"`, `"acp:antigravity"`, `"acp:zcode"`, `"acp:pi"`.
    pub executor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_prompt: Option<String>,
    /// Honest read-only flag honored strictly by Native members (external ACP follows its own mode).
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub is_lead: bool,
    /// Optional per-member context window token limit (avoids process-global `QIOQIO_CONTEXT_WINDOW` leaks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomMemberState {
    #[default]
    Idle,
    Thinking,
    Streaming,
    RunningTools,
    PendingApproval,
    WaitingUserInput,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomTaskIsolation {
    #[default]
    Shared,
    Worktree,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTaskWorktree {
    pub task_id: String,
    pub branch: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_handle: Option<String>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomFeedKind {
    User,
    MemberReply,
    LeaderUpdate,
}

/// Minimal append-only entry stored in `<session_dir>/room_feed.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomFeedEntry {
    pub seq: u64,
    pub kind: RoomFeedKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_handles: Vec<String>,
    pub text: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_worktree: Option<RoomTaskWorktree>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LocalSessionAction {
    Turn {
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_msg_id: Option<String>,
    },
    SwitchScenario { scenario: String },
    ReadBlackboard,
    WriteBlackboard { key: String, value: String },
    /// Starts a thin persistent multi-agent Room loop reusing the same desktop-stdio pipe.
    RoomSession {
        members: Vec<RoomMemberSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_target_member_id: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalSessionStart {
    pub work_mode: LocalWorkMode,
    #[serde(default)]
    pub previous_scenario: Option<String>,
    #[serde(flatten)]
    pub action: LocalSessionAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LocalSessionInput {
    MessageChild {
        session_id: String,
        request_id: String,
        message: String,
    },
    InspectBackgroundJob {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail_lines: Option<usize>,
    },
    KillBackgroundJob {
        job_id: String,
    },
    #[serde(rename = "steer")]
    Steer {
        prompt: String,
    },
    SetWorkMode {
        work_mode: LocalWorkMode,
    },
    Resolve {
        request_id: String,
        choice: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
    },
    Cancel,
    RoomSend {
        request_id: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_member_ids: Vec<String>,
        #[serde(default)]
        isolation: RoomTaskIsolation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_label: Option<String>,
        /// When true, routes a private DM directly to target member(s) without posting to the
        /// shared `room_feed.jsonl` or leaking to sibling members' `<room_delta>`.
        #[serde(default)]
        private: bool,
    },
    RoomSteer {
        member_id: String,
        prompt: String,
        /// Optional client message ID (`TimelineItem::UserMessage::id`) so public composer
        /// steers anchor 1:1 in `room_feed.jsonl` for sibling `<room_delta>` and rewind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// When true, the steer originated from the private Member Inspector and MUST NOT be
        /// posted into the shared public `room_feed.jsonl`.
        #[serde(default)]
        private: bool,
    },
    RoomCancelMember {
        member_id: String,
    },
    RoomUpsertMember {
        member: RoomMemberSpec,
    },
    RoomRemoveMember {
        member_id: String,
    },
    RoomResetMember {
        member_id: String,
    },
    RoomSetDefaultTarget {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        member_id: Option<String>,
    },
    RoomRewind {
        request_id: String,
        /// Rewinds the public room feed and every affected member to before `target_seq`
        /// (retaining entries with `seq < target_seq`).
        target_seq: u64,
    },
    RoomClose,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalApproval {
    pub id: String,
    pub high_risk: bool,
    pub tool: Option<String>,
    pub question: String,
    pub target: Option<String>,
    pub options: Vec<String>,
    #[serde(default)]
    pub multi_select: bool,
    pub default_choice: Option<usize>,
    pub allow_once_choice: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_handle: Option<String>,
}

impl LocalApproval {
    pub fn allow_session_choice(&self) -> Option<usize> {
        self.options.iter().position(|option| option.starts_with("2) Allow "))
    }

    pub fn allow_session_all_choice(&self) -> Option<usize> {
        self.options
            .iter()
            .position(|option| option.starts_with("3) Allow all "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBlackboardEntry {
    pub key: String,
    pub owner: String,
    pub status: String,
    pub kind: qioqio_core::BlackboardEntryKind,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBackgroundJob {
    pub id: String,
    pub command: String,
    pub alive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub last_line: String,
    #[serde(default)]
    pub is_auto_background: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSessionStatus {
    pub scenario: String,
    pub scenario_locked_by_user: bool,
    pub work_mode: LocalWorkMode,
    pub enabled_modules: Vec<String>,
    pub context_used_tokens: u64,
    pub context_window_tokens: u64,
    #[serde(default)]
    pub context_breakdown: Vec<String>,
    pub prefix_guard_epochs: Vec<u64>,
    pub frontier_covered: usize,
    pub frontier_total: usize,
    pub facts_count: usize,
    pub findings_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildTranscriptKind {
    Prompt,
    Thinking,
    Assistant,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalSessionOutput {
    LocalChild {
        call_id: String,
        session_id: String,
        writable: bool,
    },
    LocalChildActivity {
        session_id: String,
        tool: String,
        failed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_preview: Option<String>,
    },
    LocalChildTranscript {
        session_id: String,
        kind: ChildTranscriptKind,
        text: String,
    },
    LocalChildReceipt {
        session_id: String,
        request_id: String,
        delivery: ChildDelivery,
    },
    LocalApproval {
        approval: LocalApproval,
    },
    LocalStatus {
        status: LocalSessionStatus,
    },
    LocalBlackboard {
        entries: Vec<LocalBlackboardEntry>,
    },
    LocalBlackboardMutation {
        key: String,
        kind: Option<qioqio_core::BlackboardEntryKind>,
        op: qioqio_core::BlackboardOp,
    },
    LocalNotice {
        message: String,
    },
    LocalBackgroundJobs {
        jobs: Vec<LocalBackgroundJob>,
    },
    LocalBackgroundJobOutput {
        job_id: String,
        output: String,
        alive: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    RoomReady {
        members: Vec<RoomMemberSpec>,
        latest_seq: u64,
    },
    RoomMemberStatus {
        member_id: String,
        handle: String,
        state: RoomMemberState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    RoomMemberTurnStarted {
        member_id: String,
        handle: String,
        turn_id: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_worktree: Option<RoomTaskWorktree>,
        #[serde(default)]
        private: bool,
    },
    /// Reuses the exact `stream-json` event payload shape (`text_delta`, `reasoning_delta`,
    /// `tool_call`, `tool_result`, `plan_update`) scoped to a room member turn.
    RoomMemberStream {
        member_id: String,
        turn_id: String,
        payload: serde_json::Value,
    },
    RoomMemberTurnFinished {
        member_id: String,
        handle: String,
        turn_id: String,
        final_text: String,
        tokens_in: u64,
        tokens_out: u64,
        #[serde(default)]
        cached_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_worktree: Option<RoomTaskWorktree>,
        #[serde(default)]
        private: bool,
    },
    RoomFeedAppended {
        entry: RoomFeedEntry,
    },
    UserInputPersisted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_msg_id: Option<String>,
        event_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_event_id: Option<String>,
    },
    RoomRewound {
        request_id: String,
        latest_seq: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rewound_members: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    LocalDone,
}

/// Queue acceptance and consumption by the child engine are different events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildDelivery {
    Queued,
    Received,
    Unavailable,
    ReadOnly,
    Rejected,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steer_input_roundtrips_compact_wire_json() {
        let input = LocalSessionInput::Steer {
            prompt: "Focus on primary RFC specs and skip blog recaps".to_owned(),
        };
        let encoded = serde_json::to_string(&input).expect("serialize steer");
        assert!(encoded.contains(r#""action":"steer""#), "encoded={encoded}");
        assert!(
            encoded.contains(r#""prompt":"Focus on primary RFC specs and skip blog recaps""#),
            "encoded={encoded}"
        );
        let decoded: LocalSessionInput = serde_json::from_str(&encoded).expect("deserialize steer");
        assert_eq!(decoded, input);
    }

    #[test]
    fn room_session_wire_frames_roundtrip() {
        let start = LocalSessionStart {
            work_mode: LocalWorkMode::Act,
            previous_scenario: None,
            action: LocalSessionAction::RoomSession {
                members: vec![RoomMemberSpec {
                    id: "m-lead".into(),
                    handle: "lead".into(),
                    display_name: "Lead".into(),
                    executor: "native".into(),
                    provider: None,
                    model_id: Some("claude-sonnet-4".into()),
                    effort: Some("high".into()),
                    role_prompt: Some("Coordinate tasks".into()),
                    read_only: false,
                    is_lead: true,
                    context_window: None,
                }],
                default_target_member_id: Some("m-lead".into()),
            },
        };
        let encoded_start = serde_json::to_string(&start).expect("serialize room start");
        let decoded_start: LocalSessionStart =
            serde_json::from_str(&encoded_start).expect("deserialize room start");
        assert!(matches!(
            decoded_start.action,
            LocalSessionAction::RoomSession { ref members, .. } if members.len() == 1
        ));

        let send = LocalSessionInput::RoomSend {
            request_id: "req-1".into(),
            prompt: "@coder fix auth".into(),
            target_member_ids: vec!["m-coder".into()],
            isolation: RoomTaskIsolation::Worktree,
            task_label: Some("oauth-refresh".into()),
            private: false,
        };
        let decoded_send: LocalSessionInput =
            serde_json::from_str(&serde_json::to_string(&send).expect("encode send"))
                .expect("decode send");
        assert_eq!(decoded_send, send);

        let steer = LocalSessionInput::RoomSteer {
            member_id: "m-coder".into(),
            prompt: "Focus only on cache layer".into(),
            request_id: Some("u-steer-1".into()),
            private: false,
        };
        let decoded_steer: LocalSessionInput =
            serde_json::from_str(&serde_json::to_string(&steer).expect("encode steer"))
                .expect("decode steer");
        assert_eq!(decoded_steer, steer);

        let legacy_steer: LocalSessionInput = serde_json::from_str(
            r#"{"action":"room_steer","member_id":"m-coder","prompt":"legacy steer"}"#,
        )
        .expect("decode legacy steer");
        assert_eq!(
            legacy_steer,
            LocalSessionInput::RoomSteer {
                member_id: "m-coder".into(),
                prompt: "legacy steer".into(),
                request_id: None,
                private: false,
            }
        );
    }

    #[test]
    fn background_job_wire_frames_roundtrip() {
        let inspect = LocalSessionInput::InspectBackgroundJob {
            job_id: "bg_4".into(),
            tail_lines: Some(150),
        };
        let kill = LocalSessionInput::KillBackgroundJob {
            job_id: "bg_4".into(),
        };
        assert_eq!(
            serde_json::from_str::<LocalSessionInput>(&serde_json::to_string(&inspect).unwrap())
                .unwrap(),
            inspect
        );
        assert_eq!(
            serde_json::from_str::<LocalSessionInput>(&serde_json::to_string(&kill).unwrap())
                .unwrap(),
            kill
        );

        let jobs_out = LocalSessionOutput::LocalBackgroundJobs {
            jobs: vec![LocalBackgroundJob {
                id: "bg_4".into(),
                command: "cargo test --workspace".into(),
                alive: true,
                exit_code: None,
                created_at_ms: 1_700_000_000_000,
                finished_at_ms: None,
                last_line: "running 12 tests".into(),
                is_auto_background: true,
            }],
        };
        let encoded = serde_json::to_string(&jobs_out).unwrap();
        assert!(encoded.contains(r#""type":"local_background_jobs""#));
        let decoded: LocalSessionOutput = serde_json::from_str(&encoded).unwrap();
        assert!(matches!(
            decoded,
            LocalSessionOutput::LocalBackgroundJobs { ref jobs } if jobs.len() == 1 && jobs[0].id == "bg_4"
        ));

        let output_frame = LocalSessionOutput::LocalBackgroundJobOutput {
            job_id: "bg_4".into(),
            output: "test result: ok".into(),
            alive: false,
            error: None,
        };
        let encoded_out = serde_json::to_string(&output_frame).unwrap();
        assert!(encoded_out.contains(r#""type":"local_background_job_output""#));
        let decoded_out: LocalSessionOutput = serde_json::from_str(&encoded_out).unwrap();
        assert!(matches!(
            decoded_out,
            LocalSessionOutput::LocalBackgroundJobOutput { ref job_id, alive: false, .. } if job_id == "bg_4"
        ));
    }

    #[test]
    fn rewind_and_anchor_wire_frames_roundtrip() {
        let turn = LocalSessionAction::Turn {
            prompt: "hello".into(),
            client_msg_id: Some("u-1234".into()),
        };
        let encoded_turn = serde_json::to_string(&turn).unwrap();
        let decoded_turn: LocalSessionAction = serde_json::from_str(&encoded_turn).unwrap();
        assert!(matches!(
            decoded_turn,
            LocalSessionAction::Turn { ref prompt, ref client_msg_id }
                if prompt == "hello" && client_msg_id.as_deref() == Some("u-1234")
        ));

        let legacy_turn: LocalSessionAction =
            serde_json::from_str(r#"{"action":"turn","prompt":"legacy"}"#).unwrap();
        assert!(matches!(
            legacy_turn,
            LocalSessionAction::Turn { ref prompt, client_msg_id: None } if prompt == "legacy"
        ));

        let rewind = LocalSessionInput::RoomRewind {
            request_id: "rw-1".into(),
            target_seq: 5,
        };
        assert_eq!(
            serde_json::from_str::<LocalSessionInput>(&serde_json::to_string(&rewind).unwrap())
                .unwrap(),
            rewind
        );

        let rewound = LocalSessionOutput::RoomRewound {
            request_id: "rw-1".into(),
            latest_seq: 4,
            rewound_members: vec!["m-lead".into(), "m-acp".into()],
            error: None,
        };
        let decoded_rewound: LocalSessionOutput =
            serde_json::from_str(&serde_json::to_string(&rewound).unwrap()).unwrap();
        assert!(matches!(
            decoded_rewound,
            LocalSessionOutput::RoomRewound { ref request_id, latest_seq: 4, ref rewound_members, error: None }
                if request_id == "rw-1" && rewound_members.len() == 2
        ));

        let persisted = LocalSessionOutput::UserInputPersisted {
            client_msg_id: Some("u-1234".into()),
            event_id: "ev-42".into(),
            parent_event_id: Some("ev-41".into()),
        };
        let decoded_persisted: LocalSessionOutput =
            serde_json::from_str(&serde_json::to_string(&persisted).unwrap()).unwrap();
        assert!(matches!(
            decoded_persisted,
            LocalSessionOutput::UserInputPersisted {
                ref client_msg_id,
                ref event_id,
                ref parent_event_id,
            } if client_msg_id.as_deref() == Some("u-1234")
                && event_id == "ev-42"
                && parent_event_id.as_deref() == Some("ev-41")
        ));
    }
}
