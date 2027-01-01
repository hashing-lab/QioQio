use qioqio_daemon::local_session::{
    LocalApproval, LocalSessionInput, LocalSessionOutput, RoomMemberState, RoomTaskIsolation,
    RoomTaskWorktree,
};
use serde_json::json;

use super::*;
use crate::i18n::Locale;
use crate::state::live_turn::{LiveTurnHandle, decode_room_member_stream};

fn test_store() -> DesktopStore {
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let logs = TracingRingBuffer::new();
    let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, logs);
    store.disable_auto_acp_probe = true;
    store
}

fn sample_participant(
    id: &str,
    handle: &str,
    display_name: &str,
    backend: AgentBackend,
    is_lead: bool,
    read_only: bool,
) -> RoomParticipant {
    RoomParticipant {
        id: id.to_owned(),
        handle: handle.to_owned(),
        display_name: display_name.to_owned(),
        backend,
        model_id: None,
        reasoning_effort: Some(ReasoningEffort::High),
        role_prompt: None,
        read_only,
        is_lead,
    }
}

#[test]
fn validate_handle_accent_slots_and_wire_spec_coercion() {
    assert_eq!(validate_room_handle("  @Coder_1 ").unwrap(), "coder_1");
    assert_eq!(validate_room_handle("lead-2").unwrap(), "lead-2");
    assert!(validate_room_handle("").is_err());
    assert!(validate_room_handle("   ").is_err());
    assert!(validate_room_handle("all").is_err());
    assert!(validate_room_handle("@ALL").is_err());
    assert!(validate_room_handle("everyone").is_err());
    assert!(validate_room_handle("bad handle").is_err());
    assert!(validate_room_handle("a.b").is_err());
    assert!(validate_room_handle("---").is_err());

    assert_eq!(participant_accent_slot(0), 0);
    assert_eq!(participant_accent_slot(1), 1);
    assert_eq!(
        participant_accent_slot(ROOM_ACCENT_SLOT_COUNT as usize),
        0
    );

    let native_ro = sample_participant(
        "m-rev",
        "reviewer",
        "Reviewer",
        AgentBackend::Native,
        false,
        true,
    );
    let native_spec = native_ro.to_wire_spec("claude-sonnet-4-5", ReasoningEffort::Medium);
    assert_eq!(native_spec.executor, "native");
    assert_eq!(native_spec.model_id.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(native_spec.effort.as_deref(), Some("high"));
    assert!(native_spec.read_only);

    // ACP members honestly coerce `read_only` to false and Antigravity maps strictly to `acp:antigravity`.
    let agy = sample_participant(
        "m-agy",
        "antigravity",
        "Antigravity",
        AgentBackend::AcpAntigravity,
        false,
        true,
    );
    let agy_spec = agy.to_wire_spec("claude-sonnet-4-5", ReasoningEffort::High);
    assert_eq!(agy_spec.executor, "acp:antigravity");
    assert!(!agy_spec.read_only);
    assert_eq!(agy_spec.provider, None);
    assert_eq!(agy_spec.model_id, None);
}

#[test]
fn parse_room_mentions_handles_single_multi_all_emails_and_code_fences() {
    let roster = vec![
        sample_participant("m-lead", "lead", "Lead", AgentBackend::Native, true, false),
        sample_participant(
            "m-coder",
            "coder",
            "Coder",
            AgentBackend::AcpCodex,
            false,
            false,
        ),
        sample_participant(
            "m-rev",
            "reviewer",
            "Reviewer",
            AgentBackend::AcpClaudeCode,
            false,
            false,
        ),
    ];

    // Single case-insensitive @handle
    let single = parse_room_mentions("Please check this @CODER.", &roster);
    assert!(!single.broadcast_all);
    assert_eq!(single.member_ids, vec!["m-coder"]);
    assert_eq!(single.handles, vec!["coder"]);

    // Multiple mentions preserve order and deduplicate
    let multi = parse_room_mentions("@reviewer and @coder (cc @reviewer) review PR", &roster);
    assert!(!multi.broadcast_all);
    assert_eq!(multi.member_ids, vec!["m-rev", "m-coder"]);
    assert_eq!(multi.handles, vec!["reviewer", "coder"]);

    // @all broadcasts to entire roster in roster order
    let all = parse_room_mentions("@all summarize findings", &roster);
    assert!(all.broadcast_all);
    assert_eq!(all.member_ids, vec!["m-lead", "m-coder", "m-rev"]);
    assert_eq!(all.handles, vec!["lead", "coder", "reviewer"]);

    // Email addresses, file paths, inline backticks, and fenced code blocks are ignored
    let ignored = parse_room_mentions(
        concat!(
            "Email user@coder.com or admin@lead.io and edit @coder/main.rs.\n",
            "Inline `@reviewer` should be ignored too.\n",
            "```rust\n",
            "// @coder @all inside code fence must be ignored\n",
            "```\n",
            "~~~\n",
            "@reviewer inside tilde fence must be ignored\n",
            "~~~\n",
            "Only real ping: 请@lead看下"
        ),
        &roster,
    );
    assert!(!ignored.broadcast_all);
    assert_eq!(ignored.member_ids, vec!["m-lead"]);
    assert_eq!(ignored.handles, vec!["lead"]);
}

#[test]
fn single_agent_smooth_promotion_and_collaborate_pending_agent_switch() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("1v1 thread".into()));
    store.set_thread_agent_backend(&tid, AgentBackend::Native);
    assert!(!store.is_room_thread(&tid));

    // Adding a member smoothly promotes existing backend as participant[0] and appends participant[1].
    let added = store
        .add_room_member(
            &tid,
            sample_participant(
                "",
                "codex",
                "Codex",
                AgentBackend::AcpCodex,
                false,
                true, // ACP read_only must be coerced false
            ),
        )
        .expect("promote 1v1 thread");
    assert!(!added.read_only);
    assert!(store.is_room_thread(&tid));
    let thread = store.threads.iter().find(|t| t.id == tid).expect("thread");
    assert_eq!(thread.room_participants().len(), 2);
    assert_eq!(thread.room_participants()[0].backend, AgentBackend::Native);
    assert_eq!(thread.room_participants()[0].handle, "qioqio");
    assert!(
        thread.room_participants()[0].is_lead,
        "promoted original single-agent member should automatically become Lead"
    );
    assert_eq!(
        thread.room_participants()[1].backend,
        AgentBackend::AcpCodex
    );
    assert_eq!(thread.room_participants()[1].handle, "codex");
    assert!(!thread.room_participants()[1].is_lead);

    // If the newly added member explicitly requests `is_lead = true`, it takes Lead instead.
    let tid_explicit = store.create_thread(None, Some("1v1 explicit lead".into()));
    store.set_thread_agent_backend(&tid_explicit, AgentBackend::Native);
    store
        .add_room_member(
            &tid_explicit,
            sample_participant("", "lead2", "Lead 2", AgentBackend::Native, true, false),
        )
        .expect("promote with explicit lead");
    let th_exp = store
        .threads
        .iter()
        .find(|t| t.id == tid_explicit)
        .expect("explicit thread");
    assert!(!th_exp.room_participants()[0].is_lead);
    assert!(th_exp.room_participants()[1].is_lead);

    // Test `collaborate_pending_agent_switch` on a fresh non-empty 1v1 thread.
    let tid2 = store.create_thread(None, Some("Switchable thread".into()));
    store.set_thread_agent_backend(&tid2, AgentBackend::AcpClaudeCode);
    store.active_agent_backend = AgentBackend::AcpClaudeCode;
    store.timelines.entry(tid2.clone()).or_default().push(
        TimelineItem::UserMessage {
            id: "u-1".into(),
            text: "Audit auth".into(),
            chips: Vec::new(),
            timestamp: "10:00".into(),
            target_member_handles: Vec::new(),
        },
    );
    assert!(!store.request_agent_backend_switch(AgentBackend::AcpCodex));
    assert!(store.pending_agent_switch.is_some());

    let promoted_tid = store
        .collaborate_pending_agent_switch()
        .expect("collaborate pending switch");
    assert_eq!(promoted_tid, tid2);
    assert!(store.pending_agent_switch.is_none());
    let th2 = store.threads.iter().find(|t| t.id == tid2).expect("th2");
    assert!(th2.is_multi_agent_room());
    assert_eq!(th2.room_participants().len(), 2);
    assert_eq!(
        th2.room_participants()[0].backend,
        AgentBackend::AcpClaudeCode
    );
    assert!(th2.room_participants()[0].is_lead);
    assert_eq!(th2.room_participants()[1].backend, AgentBackend::AcpCodex);
    assert!(!th2.room_participants()[1].is_lead);
}

#[test]
fn default_room_target_prefers_explicit_default_then_lead_then_first_without_clearing_lead() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Routing room".into()));
    store
        .apply_team_preset(&tid, "dual-review")
        .expect("apply dual-review");

    // Dual Review has no Lead: builder (first), reviewer (second).
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("builder")
    );

    // Explicit default_target_member_id selects reviewer when no Lead exists.
    store
        .set_default_room_target(&tid, Some("member-reviewer"))
        .expect("set explicit default");
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("reviewer")
    );

    // Setting a Lead automatically selects that Lead as default target.
    store
        .set_room_lead(&tid, Some("member-builder"))
        .expect("set lead");
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("builder")
    );

    // Switching default routing target preserves Lead role intact!
    store
        .set_default_room_target(&tid, Some("member-reviewer"))
        .expect("set explicit default while lead active");
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("reviewer")
    );
    let lead_after = store
        .threads
        .iter()
        .find(|t| t.id == tid)
        .and_then(|t| t.room_config.as_ref())
        .and_then(RoomConfig::lead)
        .map(|p| p.handle.as_str());
    assert_eq!(lead_after, Some("builder"));

    // Clearing explicit default falls back to active Lead (builder).
    store
        .set_default_room_target(&tid, None)
        .expect("clear explicit default");
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("builder")
    );

    // Clearing Lead falls back to first participant (builder).
    store.set_room_lead(&tid, None).expect("clear lead");
    assert_eq!(
        store.default_room_target(&tid).map(|p| p.handle.as_str()),
        Some("builder")
    );
}

#[test]
fn busy_member_routes_as_steer_while_idle_sibling_sends_in_parallel() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Parallel room".into()));
    store
        .apply_team_preset(&tid, "dev-squad")
        .expect("apply dev-squad");

    let (handle, mut wire_rx) = LiveTurnHandle::for_test_room("room-host-1");
    store.local_sessions.insert(tid.clone(), handle);

    // Mark @coder as actively running tools while @reviewer stays Idle.
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-1".into(),
        output: LocalSessionOutput::RoomMemberStatus {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            state: RoomMemberState::RunningTools,
            active_tool: Some("bash".into()),
            turn_id: Some("turn-coder-1".into()),
        },
    });

    // 1. Selected busy @coder routes as non-blocking RoomSteer even when text mentions @reviewer
    //    (inline `@handle` in text never hijacks routing away from the selected target), AND
    //    immediately appends the sent UserMessage to the timeline so the user sees what they sent.
    store
        .set_default_room_target(&tid, Some("member-coder"))
        .expect("select busy @coder");
    assert_eq!(
        wire_rx.try_recv().expect("sync default target"),
        LocalSessionInput::RoomSetDefaultTarget {
            member_id: Some("member-coder".into()),
        }
    );
    let plan1 = store
        .prepare_room_message(&tid, "Ask @reviewer to check, and use cargo nextest instead")
        .expect("steer plan");
    assert_eq!(plan1, RoomDispatchPlan::Dispatched);
    let msg1 = wire_rx.try_recv().expect("wire steer frame");
    let steer_req_id = match msg1 {
        LocalSessionInput::RoomSteer {
            member_id,
            prompt,
            request_id,
            private,
        } => {
            assert_eq!(member_id, "member-coder");
            assert_eq!(
                prompt,
                "Ask @reviewer to check, and use cargo nextest instead"
            );
            assert!(!private);
            request_id.expect("public steer carries UserMessage id as request_id")
        }
        other => panic!("expected RoomSteer, got {other:?}"),
    };
    let tl_after_steer = store.timelines.get(&tid).expect("timeline after steer");
    assert!(
        matches!(
            tl_after_steer.last(),
            Some(TimelineItem::UserMessage { id, text, target_member_handles, .. })
                if id == &steer_req_id
                    && text == "Ask @reviewer to check, and use cargo nextest instead"
                    && target_member_handles == &vec!["coder".to_owned()]
        ),
        "expected visible UserMessage in timeline after steer, got {tl_after_steer:?}"
    );

    // 2. Switching recipient selector to idle @reviewer while @coder is busy NEVER blocks —
    //    sends RoomSend + UserMessage to @reviewer even when prompt mentions @coder, and resets
    //    `room_next_isolation` back to `Shared`.
    store
        .set_default_room_target(&tid, Some("member-reviewer"))
        .expect("select idle @reviewer");
    let _ = wire_rx.try_recv().expect("sync default target");
    store.toggle_room_next_isolation();
    assert_eq!(store.room_next_isolation, RoomTaskIsolation::Worktree);

    let plan2 = store
        .prepare_room_message(&tid, "Ask @coder to refactor token parsing")
        .expect("parallel send plan");
    assert_eq!(plan2, RoomDispatchPlan::Dispatched);
    assert_eq!(store.room_next_isolation, RoomTaskIsolation::Shared);

    let msg2 = wire_rx.try_recv().expect("wire send frame");
    match msg2 {
        LocalSessionInput::RoomSend {
            target_member_ids,
            isolation,
            task_label,
            ..
        } => {
            assert_eq!(target_member_ids, vec!["member-reviewer"]);
            assert_eq!(isolation, RoomTaskIsolation::Worktree);
            assert!(task_label.is_some());
        }
        other => panic!("expected RoomSend, got {other:?}"),
    }

    let tl = store.timelines.get(&tid).expect("timeline");
    assert!(matches!(
        tl.last(),
        Some(TimelineItem::UserMessage { target_member_handles, .. })
            if target_member_handles == &vec!["reviewer".to_owned()]
    ));

    // 2b. Explicitly selecting `@all` in the recipient selector broadcasts to idle members via
    //     RoomSend AND steers busy members via RoomSteer with the same request_id so nobody is dropped.
    store
        .set_default_room_target(&tid, Some(ROOM_TARGET_ALL))
        .expect("select @all");
    let _ = wire_rx.try_recv().expect("sync default target");
    let plan_all = store
        .prepare_room_message(&tid, "Status sync across the team")
        .expect("broadcast plan");
    assert_eq!(plan_all, RoomDispatchPlan::Dispatched);
    let msg_all = wire_rx.try_recv().expect("wire broadcast frame");
    let all_req_id = match msg_all {
        LocalSessionInput::RoomSend {
            request_id,
            target_member_ids,
            ..
        } => {
            assert_eq!(target_member_ids, vec!["member-lead"]);
            request_id
        }
        other => panic!("expected RoomSend for @all, got {other:?}"),
    };
    let mut steered_members = Vec::new();
    while let Ok(frame) = wire_rx.try_recv() {
        match frame {
            LocalSessionInput::RoomSteer {
                member_id,
                prompt,
                request_id,
                private,
            } => {
                assert_eq!(prompt, "Status sync across the team");
                assert_eq!(request_id.as_deref(), Some(all_req_id.as_str()));
                assert!(!private);
                steered_members.push(member_id);
            }
            other => panic!("expected RoomSteer for busy @all sibling, got {other:?}"),
        }
    }
    steered_members.sort();
    assert_eq!(steered_members, vec!["member-coder", "member-reviewer"]);

    // 3. Adding a new member syncs `RoomUpsertMember` to the live Room Host immediately.
    let extra = store
        .add_room_member(
            &tid,
            sample_participant("m-pi", "pi", "Pi", AgentBackend::AcpPi, false, false),
        )
        .expect("add live member");
    let msg3 = wire_rx.try_recv().expect("wire upsert frame");
    assert!(matches!(
        msg3,
        LocalSessionInput::RoomUpsertMember { member } if member.id == extra.id && member.executor == "acp:pi_agent"
    ));
}

#[test]
fn room_steer_splits_streaming_turn_chronologically_and_dedups_raced_finish() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Chronological steer".into()));
    store
        .apply_team_preset(&tid, "dev-squad")
        .expect("apply dev-squad");
    let (handle, mut wire_rx) = LiveTurnHandle::for_test_room("room-host-chrono");
    store.local_sessions.insert(tid.clone(), handle);
    store
        .set_default_room_target(&tid, Some("member-coder"))
        .expect("select @coder");
    let _ = wire_rx.try_recv().expect("sync default target");

    // Start a live turn for @coder and stream initial text before steering.
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-chrono".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "turn-coder-1".into(),
            request_id: "u-init".into(),
            task_worktree: None,
            private: false,
        },
    });
    store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
        thread_id: tid.clone(),
        turn_id: "turn-coder-1".into(),
        chunk: "Working on initial plan...".into(),
    });

    // 1. Mid-flight steer archives the pre-steer turn above the new UserMessage and places a
    //    streaming continuation with `turn-coder-1` below it so post-steer output stays chronological.
    let plan = store
        .prepare_room_message(&tid, "Only update the cache module")
        .expect("steer plan");
    assert_eq!(plan, RoomDispatchPlan::Dispatched);
    assert!(matches!(
        wire_rx.try_recv(),
        Ok(LocalSessionInput::RoomSteer { member_id, .. }) if member_id == "member-coder"
    ));

    let tl = store.timelines.get(&tid).expect("timeline");
    assert_eq!(tl.len(), 3, "expected [pre-steer, UserMessage, continuation], got {tl:?}");
    assert!(matches!(
        &tl[0],
        TimelineItem::AssistantTurn { id, is_streaming: false, markdown, .. }
            if id.starts_with("turn-coder-1-pre-steer-") && markdown == "Working on initial plan..."
    ));
    assert!(matches!(
        &tl[1],
        TimelineItem::UserMessage { text, target_member_handles, .. }
            if text == "Only update the cache module" && target_member_handles == &vec!["coder".to_owned()]
    ));
    assert!(matches!(
        &tl[2],
        TimelineItem::AssistantTurn { id, is_streaming: true, markdown, .. }
            if id == "turn-coder-1" && markdown.is_empty()
    ));

    // 2. A rapid second steer relocates the empty continuation below the second UserMessage
    //    without leaving an empty ghost turn between the two user bubbles.
    let plan2 = store
        .prepare_room_message(&tid, "Also keep existing tests green")
        .expect("second steer plan");
    assert_eq!(plan2, RoomDispatchPlan::Dispatched);
    let _ = wire_rx.try_recv().expect("second RoomSteer");
    let tl2 = store.timelines.get(&tid).expect("timeline after second steer");
    assert_eq!(tl2.len(), 4);
    assert!(matches!(
        &tl2[2],
        TimelineItem::UserMessage { text, .. } if text == "Also keep existing tests green"
    ));
    assert!(matches!(
        &tl2[3],
        TimelineItem::AssistantTurn { id, is_streaming: true, .. } if id == "turn-coder-1"
    ));

    // 3. If the old turn finished with the already-rendered pre-steer text (race with idle
    //    fallback), the empty continuation placeholder is dropped instead of duplicating text.
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-chrono".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "turn-coder-1".into(),
            final_text: "Working on initial plan...".into(),
            tokens_in: 10,
            tokens_out: 5,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: false,
        },
    });
    let tl3 = store.timelines.get(&tid).expect("timeline after raced finish");
    assert_eq!(
        tl3.len(),
        3,
        "empty continuation should be removed on duplicate pre-steer finish, got {tl3:?}"
    );
    assert!(matches!(&tl3[2], TimelineItem::UserMessage { .. }));
}

#[test]
fn per_member_approval_isolates_only_target_member_leaving_siblings_running() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("HITL room".into()));
    store
        .apply_team_preset(&tid, "dev-squad")
        .expect("apply dev-squad");

    let (handle, mut wire_rx) = LiveTurnHandle::for_test_room("room-host-hitl");
    store.local_sessions.insert(tid.clone(), handle);

    // Both coder and reviewer are actively working.
    for (mid, h, turn_id, state) in [
        ("member-coder", "coder", "t-coder", RoomMemberState::RunningTools),
        ("member-reviewer", "reviewer", "t-rev", RoomMemberState::Streaming),
    ] {
        store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
            thread_id: tid.clone(),
            turn_id: "room-host-hitl".into(),
            output: LocalSessionOutput::RoomMemberStatus {
                member_id: mid.into(),
                handle: h.into(),
                state,
                active_tool: None,
                turn_id: Some(turn_id.into()),
            },
        });
    }

    // Coder requests HITL approval.
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-hitl".into(),
        output: LocalSessionOutput::LocalApproval {
            approval: LocalApproval {
                id: "appr-coder-1".into(),
                high_risk: false,
                tool: Some("bash".into()),
                question: "Run git status?".into(),
                target: Some("git status".into()),
                options: vec!["1) Allow once".into(), "2) Allow session".into()],
                multi_select: false,
                default_choice: Some(0),
                allow_once_choice: Some(0),
                member_id: Some("member-coder".into()),
                member_handle: Some("coder".into()),
            },
        },
    });

    // ONLY coder transitions to PendingApproval; reviewer remains Streaming!
    assert_eq!(
        store.room_member_view(&tid, "member-coder").map(|v| v.state),
        Some(RoomMemberState::PendingApproval)
    );
    assert_eq!(
        store
            .room_member_view(&tid, "member-reviewer")
            .map(|v| v.state),
        Some(RoomMemberState::Streaming)
    );
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .map(|t| t.status),
        Some(SessionStatus::PendingApproval)
    );

    // ApprovalCard is tagged with coder's deterministic ParticipantTag.
    let tl = store.timelines.get(&tid).expect("timeline");
    assert!(matches!(
        tl.last(),
        Some(TimelineItem::ApprovalCard {
            id,
            participant: Some(tag),
            ..
        }) if id == "appr-coder-1" && tag.member_id == "member-coder" && tag.handle == "coder" && tag.accent_slot == 1
    ));

    // Approving unblocks coder back to RunningTools and forwards Resolve on the wire.
    store.resolve_local_approval("appr-coder-1", ApprovalDecision::AllowOnce);
    assert_eq!(
        wire_rx.try_recv().expect("resolve wire frame"),
        LocalSessionInput::Resolve {
            request_id: "appr-coder-1".into(),
            choice: Some(0),
            answer: None,
        }
    );
    assert_eq!(
        store.room_member_view(&tid, "member-coder").map(|v| v.state),
        Some(RoomMemberState::RunningTools)
    );
    assert_eq!(
        store
            .room_member_view(&tid, "member-reviewer")
            .map(|v| v.state),
        Some(RoomMemberState::Streaming)
    );
}

#[test]
fn room_member_turn_started_stream_and_finished_project_timeline_and_worktree() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Projection room".into()));
    store
        .apply_team_preset(&tid, "dev-squad")
        .expect("apply dev-squad");

    let (handle, _wire_rx) = LiveTurnHandle::for_test_room("room-host-proj");
    store.local_sessions.insert(tid.clone(), handle);

    let wt = RoomTaskWorktree {
        task_id: "task-42".into(),
        branch: "room/task-42".into(),
        path: "/tmp/wt/task-42".into(),
        member_id: Some("member-coder".into()),
        member_handle: Some("coder".into()),
        summary: "Implement parser".into(),
    };

    // 1. RoomMemberTurnStarted creates a tagged streaming AssistantTurn
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-proj".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "rm-turn-1".into(),
            request_id: "req-1".into(),
            task_worktree: None,
            private: false,
        },
    });

    // 2. RoomMemberStream decodes thinking, tool call, tool result, and markdown chunks
    let stream_events = [
        json!({"type": "reasoning_delta", "delta": "Checking parser logic"}),
        json!({"type": "tool_call", "call_id": "tc-1", "name": "read", "arguments": {"path": "src/lib.rs"}}),
        json!({"type": "tool_result", "call_id": "tc-1", "name": "read", "is_error": false, "duration_ms": 12, "output": "ok"}),
        json!({"type": "text_delta", "delta": "Patched "}),
    ];
    for payload in stream_events {
        let ev = decode_room_member_stream(&tid, "rm-turn-1", &payload).expect("decode stream");
        store.apply_live_turn_event(ev);
    }

    // Inspector opens ChildConversation with this member's recent_tools populated
    assert!(store.open_room_member_inspector("member-coder"));
    let (_, member, runtime) = store.active_room_inspector().expect("active inspector");
    assert_eq!(member.handle, "coder");
    assert_eq!(runtime.expect("runtime").recent_tools.len(), 1);
    assert_eq!(runtime.expect("runtime").recent_tools[0].status, ToolStatus::Success);

    // 3. RoomMemberTurnFinished finalizes turn, appends tail text, and records task_worktree
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-proj".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "rm-turn-1".into(),
            final_text: "Patched parser cleanly.".into(),
            tokens_in: 300,
            tokens_out: 80,
            cached_tokens: 42,
            error: None,
            task_worktree: Some(wt.clone()),
            private: false,
        },
    });

    let tl = store.timelines.get(&tid).expect("timeline");
    let turn = tl
        .iter()
        .find(|item| item.id() == "rm-turn-1")
        .expect("assistant turn");
    match turn {
        TimelineItem::AssistantTurn {
            participant,
            task_worktree_id,
            markdown,
            work_log,
            is_streaming,
            tokens_in,
            tokens_out,
            ..
        } => {
            assert!(!is_streaming);
            assert_eq!(markdown, "Patched parser cleanly.");
            assert_eq!(*tokens_in, 300);
            assert_eq!(*tokens_out, 80);
            assert_eq!(work_log.len(), 1);
            assert_eq!(task_worktree_id.as_deref(), Some("task-42"));
            let tag = participant.as_ref().expect("participant tag");
            assert_eq!(tag.member_id, "member-coder");
            assert_eq!(tag.handle, "coder");
            assert_eq!(tag.accent_slot, 1);
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }

    // Task worktree is recorded on RoomConfig and selectable in DiffScope
    let selected = store
        .select_task_worktree_diff(&tid, "task-42")
        .expect("select task worktree diff");
    assert_eq!(selected, wt);
    assert_eq!(
        store.diff_scope.label_for(Locale::EnUs),
        "Task · room/task-42"
    );
    assert_eq!(
        store.diff_scope.label_for(Locale::ZhCn),
        "任务 · room/task-42"
    );

    let removed = store
        .remove_task_worktree_record(&tid, "task-42")
        .expect("remove task worktree");
    assert_eq!(removed.task_id, "task-42");
    assert_eq!(store.diff_scope, DiffScope::Uncommitted);
    assert!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| t.room_config.as_ref())
            .expect("room_config")
            .task_worktrees
            .is_empty()
    );
}

#[test]
fn private_dm_streams_thinking_and_reply_into_inspector_without_polluting_main_timeline() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Private DM room".into()));
    store.apply_team_preset(&tid, "dev-squad").expect("preset");
    let (handle, mut rx) = LiveTurnHandle::for_test_room("room-host-dm");
    store.local_sessions.insert(tid.clone(), handle);

    let plan = store
        .prepare_room_private_message(&tid, "member-coder", "Check edge cases quietly")
        .expect("plan");
    assert_eq!(plan, RoomDispatchPlan::Dispatched);

    let sent = rx.try_recv().expect("private RoomSend");
    let req_id = match sent {
        LocalSessionInput::RoomSend {
            request_id,
            target_member_ids,
            private,
            ..
        } => {
            assert!(private);
            assert_eq!(target_member_ids, vec!["member-coder".to_owned()]);
            request_id
        }
        other => panic!("expected private RoomSend, got {other:?}"),
    };

    assert!(store.timelines.get(&tid).is_none_or(Vec::is_empty));

    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-dm".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "dm-turn-1".into(),
            request_id: req_id,
            task_worktree: None,
            private: true,
        },
    });
    for payload in [
        json!({"type": "reasoning_delta", "delta": "Inspecting private constraints"}),
        json!({"type": "text_delta", "delta": "Private answer here."}),
    ] {
        let ev = decode_room_member_stream(&tid, "dm-turn-1", &payload).expect("decode");
        store.apply_live_turn_event(ev);
    }
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-dm".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "dm-turn-1".into(),
            final_text: "Private answer here.".into(),
            tokens_in: 120,
            tokens_out: 40,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: true,
        },
    });

    assert!(store.timelines.get(&tid).is_none_or(Vec::is_empty));
    let view = store.room_member_view(&tid, "member-coder").expect("view");
    assert_eq!(view.state, RoomMemberState::Idle);
    assert_eq!(view.private_turns.len(), 1);
    assert_eq!(view.private_turns[0].user_prompt, "Check edge cases quietly");
    assert!(view.private_turns[0].thinking.contains("Inspecting private constraints"));
    assert_eq!(view.private_turns[0].markdown, "Private answer here.");
}

#[test]
fn colliding_legacy_turn_id_never_hijacks_completed_historical_turn() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Restart resilience".into()));
    store.apply_team_preset(&tid, "dev-squad").expect("preset");
    let (handle, _rx) = LiveTurnHandle::for_test_room("room-host-r1");
    store.local_sessions.insert(tid.clone(), handle);

    // Historical turn 1 ("hi" -> "Hello from lead") already completed.
    store.timelines.entry(tid.clone()).or_default().push(TimelineItem::UserMessage {
        id: "u-1".into(),
        text: "hi".into(),
        chips: Vec::new(),
        timestamp: "11:01".into(),
        target_member_handles: vec!["lead".into()],
    });
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-r1".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            request_id: "req-1".into(),
            task_worktree: None,
            private: false,
        },
    });
    store.apply_live_turn_event(
        decode_room_member_stream(&tid, "turn-lead-1", &json!({"type": "text_delta", "delta": "Hello from lead"}))
            .unwrap(),
    );
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-r1".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            final_text: "Hello from lead".into(),
            tokens_in: 10,
            tokens_out: 5,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: false,
        },
    });

    // User sends a second message; simulate a legacy host emitting the same `turn-lead-1`.
    store.timelines.entry(tid.clone()).or_default().push(TimelineItem::UserMessage {
        id: "u-2".into(),
        text: "What did everyone say?".into(),
        chips: Vec::new(),
        timestamp: "11:46".into(),
        target_member_handles: vec!["lead".into()],
    });
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-r1".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            request_id: "req-2".into(),
            task_worktree: None,
            private: false,
        },
    });
    store.apply_live_turn_event(
        decode_room_member_stream(
            &tid,
            "turn-lead-1",
            &json!({"type": "text_delta", "delta": "Fresh reply at bottom"}),
        )
        .unwrap(),
    );
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-r1".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            final_text: "Fresh reply at bottom".into(),
            tokens_in: 20,
            tokens_out: 10,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: false,
        },
    });

    let tl = store.timelines.get(&tid).expect("timeline");
    assert_eq!(tl.len(), 4, "must append new turn after u-2 instead of mutating turn 1");
    match &tl[1] {
        TimelineItem::AssistantTurn { markdown, .. } => {
            assert_eq!(markdown, "Hello from lead");
        }
        other => panic!("expected historical AssistantTurn at pos 1, got {other:?}"),
    }
    match &tl[3] {
        TimelineItem::AssistantTurn { markdown, .. } => {
            assert_eq!(markdown, "Fresh reply at bottom");
        }
        other => panic!("expected new AssistantTurn at pos 3, got {other:?}"),
    }
}

#[test]
fn faster_room_member_relocates_above_still_streaming_sibling_and_keeps_acp_model_clean() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Concurrent ordering".into()));
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.model_id = "qwen4-35b-a3b-custom-uncensored".into();
        t.agent_backend = AgentBackend::Native;
    }
    store.apply_team_preset(&tid, "dev-squad").expect("preset");
    // Ensure @reviewer is an external ACP member with no explicit model override (default model).
    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid)
        && let Some(cfg) = t.room_config.as_mut()
        && let Some(rev) = cfg.participants.iter_mut().find(|p| p.id == "member-reviewer")
    {
        rev.backend = AgentBackend::AcpAntigravity;
        rev.model_id = None;
    }
    let (handle, _rx) = LiveTurnHandle::for_test_room("room-host-order");
    store.local_sessions.insert(tid.clone(), handle);

    store
        .timelines
        .entry(tid.clone())
        .or_default()
        .push(TimelineItem::UserMessage {
            id: "u-order-1".into(),
            text: "继续".into(),
            chips: Vec::new(),
            timestamp: "13:49".into(),
            target_member_handles: vec!["lead".into()],
        });

    // 1. Lead starts streaming first (pos 1).
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            request_id: "u-order-1".into(),
            task_worktree: None,
            private: false,
        },
    });
    store.apply_live_turn_event(
        decode_room_member_stream(
            &tid,
            "turn-lead-1",
            &json!({"type": "text_delta", "delta": "Delegating to @reviewer..."}),
        )
        .unwrap(),
    );

    // 2. Delegated ACP member @reviewer starts while @lead is still streaming (pos 2).
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-reviewer".into(),
            handle: "reviewer".into(),
            turn_id: "turn-rev-1".into(),
            request_id: "lead-dispatch-1".into(),
            task_worktree: None,
            private: false,
        },
    });
    // Also start @coder (pos 3) to verify multi-member completion ordering.
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnStarted {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "turn-coder-1".into(),
            request_id: "lead-dispatch-2".into(),
            task_worktree: None,
            private: false,
        },
    });

    // 3. @reviewer finishes FIRST while @lead and @coder are still streaming -> @reviewer MUST
    //    relocate before @lead instead of remaining pinned at the bottom!
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-reviewer".into(),
            handle: "reviewer".into(),
            turn_id: "turn-rev-1".into(),
            final_text: "Blocked by safety filter".into(),
            tokens_in: 10,
            tokens_out: 10,
            cached_tokens: 0,
            error: Some("filtered".into()),
            task_worktree: None,
            private: false,
        },
    });

    let tl1 = store.timelines.get(&tid).expect("timeline after rev finish");
    assert_eq!(tl1.len(), 5, "expected [User, @rev, ErrorBanner, @lead, @coder], got {tl1:?}");
    assert!(matches!(
        &tl1[1],
        TimelineItem::AssistantTurn {
            id,
            is_streaming: false,
            agent_backend: Some(AgentBackend::AcpAntigravity),
            model_id,
            ..
        } if id == "turn-rev-1" && model_id.is_empty()
    ));
    assert!(matches!(&tl1[2], TimelineItem::ErrorBanner { title, .. } if title.contains("@reviewer")));
    assert!(matches!(
        &tl1[3],
        TimelineItem::AssistantTurn { id, is_streaming: true, .. } if id == "turn-lead-1"
    ));
    assert!(matches!(
        &tl1[4],
        TimelineItem::AssistantTurn { id, is_streaming: true, .. } if id == "turn-coder-1"
    ));

    // 4. @coder finishes SECOND while @lead is still streaming -> @coder moves right before @lead
    //    (after @reviewer + its ErrorBanner).
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-coder".into(),
            handle: "coder".into(),
            turn_id: "turn-coder-1".into(),
            final_text: "Coder finished second".into(),
            tokens_in: 20,
            tokens_out: 15,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: false,
        },
    });

    let tl2 = store.timelines.get(&tid).expect("timeline after coder finish");
    assert!(matches!(
        &tl2[3],
        TimelineItem::AssistantTurn { id, is_streaming: false, .. } if id == "turn-coder-1"
    ));
    assert!(matches!(
        &tl2[4],
        TimelineItem::AssistantTurn { id, is_streaming: true, .. } if id == "turn-lead-1"
    ));

    // 5. @lead streams final output at the bottom and finishes LAST.
    store.apply_live_turn_event(
        decode_room_member_stream(
            &tid,
            "turn-lead-1",
            &json!({"type": "text_delta", "delta": "\n\nFinal diagnosis complete."}),
        )
        .unwrap(),
    );
    store.apply_live_turn_event(LiveTurnEvent::LocalOutput {
        thread_id: tid.clone(),
        turn_id: "room-host-order".into(),
        output: LocalSessionOutput::RoomMemberTurnFinished {
            member_id: "member-lead".into(),
            handle: "lead".into(),
            turn_id: "turn-lead-1".into(),
            final_text: "Delegating to @reviewer...\n\nFinal diagnosis complete.".into(),
            tokens_in: 100,
            tokens_out: 50,
            cached_tokens: 0,
            error: None,
            task_worktree: None,
            private: false,
        },
    });

    let tl3 = store.timelines.get(&tid).expect("final timeline");
    assert!(matches!(
        &tl3[4],
        TimelineItem::AssistantTurn { id, is_streaming: false, markdown, .. }
            if id == "turn-lead-1" && markdown.contains("Final diagnosis complete.")
    ));
}

#[test]
fn one_member_room_persists_and_removing_last_member_dissolves_cleanly() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Dissolve room".into()));
    store
        .apply_team_preset(&tid, "dual-review")
        .expect("apply dual-review");
    let (handle, mut wire_rx) = LiveTurnHandle::for_test_room("room-host-dissolve");
    store.local_sessions.insert(tid.clone(), handle);

    // Idle persistent Room Host must NOT report busy.
    assert!(!store.is_local_session_busy(&tid));

    // Removing 1 of 2 members keeps a 1-member Room alive.
    store
        .remove_room_member(&tid, "member-reviewer")
        .expect("remove reviewer");
    assert!(store.is_room_thread(&tid));
    assert_eq!(
        store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .map(|t| t.room_participants().len()),
        Some(1)
    );
    assert!(store.local_sessions.contains_key(&tid));
    assert!(matches!(
        wire_rx.try_recv(),
        Ok(LocalSessionInput::RoomRemoveMember { member_id }) if member_id == "member-reviewer"
    ));

    // Removing the last member (1 -> 0) dissolves the Room and closes the live Room Host.
    store
        .remove_room_member(&tid, "member-builder")
        .expect("remove last member");
    assert!(!store.is_room_thread(&tid));
    assert!(!store.local_sessions.contains_key(&tid));
    let mut saw_close = false;
    while let Ok(frame) = wire_rx.try_recv() {
        if matches!(frame, LocalSessionInput::RoomClose) {
            saw_close = true;
        }
    }
    assert!(saw_close, "removing last member must emit RoomClose");
}

#[test]
fn private_dm_turns_persist_across_db_reopen_and_clear_on_reset() {
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let logs = TracingRingBuffer::new();

    let tid = {
        let mut store = DesktopStore::bootstrap(
            rt.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            logs.clone(),
        );
        store.disable_auto_acp_probe = true;
        let tid = store.create_thread(None, Some("Persisted DM room".into()));
        store.apply_team_preset(&tid, "dev-squad").expect("preset");
        let (handle, _rx) = LiveTurnHandle::for_test_room("room-host-persist");
        store.local_sessions.insert(tid.clone(), handle);

        let _ = store
            .prepare_room_private_message(&tid, "member-coder", "Secret checklist")
            .expect("plan");
        tid
    };

    // Reopen on-disk SQLite DB -> private turn is hydrated and settled cleanly.
    let mut reopened = DesktopStore::bootstrap(rt, cfg_path, db_path, false, logs);
    reopened.disable_auto_acp_probe = true;
    let view = reopened
        .room_member_view(&tid, "member-coder")
        .expect("hydrated view");
    assert_eq!(view.private_turns.len(), 1);
    assert_eq!(view.private_turns[0].user_prompt, "Secret checklist");
    assert!(
        !view.private_turns[0].is_streaming,
        "interrupted streaming private turn must settle on restart"
    );

    // Offline reset clears both in-memory and persisted private turns.
    assert!(reopened.reset_room_member(&tid, "member-coder"));
    assert!(
        reopened
            .room_member_view(&tid, "member-coder")
            .is_none_or(|v| v.private_turns.is_empty())
    );
    assert!(
        reopened
            .db
            .load_all_room_private_turns()
            .expect("load db")
            .is_empty()
    );
}

#[test]
fn parse_mentions_ignores_urls_double_backticks_and_single_line_triple_backticks() {
    let roster = vec![
        sample_participant("m-lead", "lead", "Lead", AgentBackend::Native, true, false),
        sample_participant("m-coder", "coder", "Coder", AgentBackend::Native, false, false),
    ];
    let parsed = parse_room_mentions(
        "Check https://github.com/@lead, ``@coder``, and ```@coder``` then ask @lead.",
        &roster,
    );
    assert_eq!(parsed.member_ids, vec!["m-lead"]);
    assert_eq!(parsed.handles, vec!["lead"]);
}

#[test]
fn approval_keyboard_shortcut_targets_selected_pending_dock_card() {
    let mut store = test_store();
    let tid = store.create_thread(None, Some("Dock order".into()));
    store.select_thread(&tid);
    store.timelines.insert(
        tid.clone(),
        vec![
            TimelineItem::ApprovalCard {
                id: "appr-first".into(),
                tier: ApprovalTier::Standard,
                tool_name: "read".into(),
                target: "README.md".into(),
                preview: String::new(),
                reason: String::new(),
                resolution: None,
                participant: None,
            },
            TimelineItem::ApprovalCard {
                id: "appr-second".into(),
                tier: ApprovalTier::HighRisk,
                tool_name: "bash".into(),
                target: "rm -rf /tmp/x".into(),
                preview: String::new(),
                reason: String::new(),
                resolution: None,
                participant: None,
            },
        ],
    );
    // Default Pending Dock shows the FIRST pending card (`appr-first`), NOT the last (`appr-second`).
    assert!(store.resolve_active_approval_key("y"));
    let tl = store.timelines.get(&tid).expect("timeline");
    assert!(matches!(
        &tl[0],
        TimelineItem::ApprovalCard { id, resolution: Some(ApprovalDecision::AllowOnce), .. }
            if id == "appr-first"
    ));
    assert!(matches!(
        &tl[1],
        TimelineItem::ApprovalCard { id, resolution: None, .. } if id == "appr-second"
    ));
}

#[test]
fn task_worktree_snapshot_never_mutates_project_branch_and_resets_on_thread_switch() {
    let mut store = test_store();
    let tid1 = store.create_thread(None, Some("Room A".into()));
    let tid2 = store.create_thread(None, Some("Thread B".into()));
    store.select_thread(&tid1);
    let pid = store
        .threads
        .iter()
        .find(|t| t.id == tid1)
        .expect("t1")
        .project_id
        .clone();
    if let Some(p) = store.projects.iter_mut().find(|p| p.id == pid) {
        p.default_branch = "main".into();
    }
    store.diff_scope = DiffScope::TaskWorktree {
        task_id: "task-1".into(),
        branch: "room/task-1".into(),
        path: "/tmp/wt-1".into(),
    };
    store.apply_git_snapshot_with_scope(
        &tid1,
        WorkspaceGitSnapshot {
            is_git_repo: true,
            branch: "room/task-1".into(),
            files: Vec::new(),
            total_added: 3,
            total_removed: 1,
        },
        true,
    );
    assert_eq!(
        store
            .projects
            .iter()
            .find(|p| p.id == pid)
            .map(|p| p.default_branch.as_str()),
        Some("main"),
        "task worktree diff snapshot must not overwrite project.default_branch"
    );
    store.select_thread(&tid2);
    assert_eq!(
        store.diff_scope,
        DiffScope::Uncommitted,
        "switching threads must reset TaskWorktree diff_scope"
    );
}
