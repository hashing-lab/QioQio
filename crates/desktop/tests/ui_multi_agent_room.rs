//! Headless GPUI UI interaction & layout tests for the Multi-Agent Room UI.
//!
//! Covers:
//! 1. Single-agent thread zero-noise invariant + smooth upgrade via quick team presets
//! 2. PendingAgentSwitch "Collaborate in this thread" upgrade path
//! 3. Add/Edit Member modal: honest Native-only read-only & official local ACP Antigravity
//! 4. Right Dock Member Inspector: tool log, Cancel/Reset, and independent RoomSteer
//! 5. Unified `@` grouped autocomplete (Room Members first) + non-blocking Composer Room controls
//! 6. Named timeline & approval/AskUser attribution + DiffPanel task worktree switcher
//! 7. 3-family theme rendering (`Light`, `Night`, `QioQio Cream`, `QioQio Midnight`)

mod ui_harness;

use gpui_kit::{ElementId, TestAppContext};
use qioqio_daemon::local_session::{
    RoomMemberState, RoomTaskIsolation, RoomTaskWorktree,
};

use qioqio_desktop::domain::{
    ApprovalTier, DiffScope, MemberRuntimeView, QuestionOption, RightDockTab, SessionStatus,
    ThemePreference, TimelineItem, ToolKind, ToolStatus, WorkLogEntry,
};
use qioqio_desktop::infra::service::AgentBackend;

use ui_harness::UiDriver;

#[gpui_kit::test]
fn single_agent_thread_zero_noise_and_preset_upgrade(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread id");

    // Single-agent thread: zero multi-agent UI noise; only quiet Add Collaborator button in header.
    driver.assert_visible(cx, "hdr-add-collaborator");
    driver.assert_absent(cx, "room-member-strip");
    driver.assert_absent(cx, "cmp-room-target-btn");
    driver.assert_absent(cx, "cmp-room-worktree-toggle");
    driver.assert_absent(cx, "room-member-modal");
    driver.assert_absent(cx, ElementId::Name(format!("wb-room-count-recent-{tid}").into()));

    // Clicking quiet header button opens Add Collaborator modal with built-in team presets.
    driver.click(cx, "hdr-add-collaborator");
    driver.assert_visible(cx, "room-member-modal");
    driver.assert_visible(cx, "room-preset-dev-squad");
    driver.assert_visible(cx, "room-preset-dual-review");

    // Applying Dev Squad closes the modal and reveals the compact 36px Member Strip + sidebar count.
    driver.click(cx, "room-preset-dev-squad");
    driver.assert_absent(cx, "room-member-modal");
    driver.assert_absent(cx, "hdr-add-collaborator");
    driver.assert_visible(cx, "room-member-strip");
    driver.assert_visible(cx, "room-member-pill-member-lead");
    driver.assert_visible(cx, "room-member-pill-member-coder");
    driver.assert_visible(cx, "room-member-pill-member-reviewer");
    driver.assert_visible(cx, "room-add-member-btn");

    let strip_h = f32::from(driver.bounds(cx, "room-member-strip").size.height);
    assert!(
        (34.0..=44.0).contains(&strip_h),
        "expected compact ~36px member strip, got {strip_h:.1}px"
    );
    driver.assert_visible(cx, ElementId::Name(format!("wb-room-count-recent-{tid}").into()));
}

#[gpui_kit::test]
fn agent_switch_modal_collaborate_upgrades_same_thread_to_room(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let source_tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");
    driver.seed_completed_turn(cx, "Explain workspace layout", "Here is the summary.");

    // Requesting a backend switch mid-thread opens the PendingAgentSwitch modal with Collaborate CTA.
    driver.store_update(cx, |s| {
        assert!(!s.request_agent_backend_switch(AgentBackend::AcpCodex));
    });
    driver.assert_visible(cx, "agent-switch-dialog");
    driver.assert_visible(cx, "agent-switch-collaborate");

    // Clicking "Collaborate in this thread" promotes the SAME thread into a 2-member Room.
    driver.click(cx, "agent-switch-collaborate");
    driver.assert_absent(cx, "agent-switch-dialog");
    driver.assert_visible(cx, "room-member-strip");

    let (active_tid, backends) = driver.store_read(cx, |s| {
        let th = s.active_thread().expect("active thread");
        (
            th.id.clone(),
            th.room_participants()
                .iter()
                .map(|p| p.backend)
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(active_tid, source_tid);
    assert_eq!(backends, vec![AgentBackend::Native, AgentBackend::AcpCodex]);
}

#[gpui_kit::test]
fn member_modal_honest_readonly_and_antigravity_official_acp(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    driver.click(cx, "hdr-add-collaborator");
    driver.assert_visible(cx, "room-member-modal");
    // Native backend exposes interactive Read-only checkbox.
    driver.assert_visible(cx, "room-modal-readonly-checkbox");
    driver.assert_absent(cx, "room-modal-acp-readonly-note");

    // Selecting official Antigravity ACP replaces read-only checkbox with honest ACP note,
    // and surfaces a clear model probe hint + refresh action before ACP models have been probed.
    driver.click(cx, "room-modal-backend-AcpAntigravity");
    driver.assert_absent(cx, "room-modal-readonly-checkbox");
    driver.assert_visible(cx, "room-modal-acp-readonly-note");
    driver.assert_visible(cx, "room-modal-model-refresh");
    driver.assert_visible(cx, "room-modal-model-status");
    driver.assert_visible(cx, "room-modal-model-probe-now");

    // Once official local ACP configOptions populate models, all probed models appear in the
    // picker list and clicking one assigns that model to the member.
    driver.store_update(cx, |s| {
        s.acp_config_options.insert(
            AgentBackend::AcpAntigravity,
            vec![qioqio_desktop::state::AcpDynamicConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: Some("model".into()),
                current_value: Some("gemini-3.1-pro".into()),
                choices: vec![
                    qioqio_desktop::state::AcpConfigChoice {
                        value: "gemini-3.1-pro".into(),
                        label: "Gemini 3.1 Pro".into(),
                        description: Some("Official Antigravity ACP model".into()),
                        group: Some("Antigravity".into()),
                        meta: Default::default(),
                    },
                    qioqio_desktop::state::AcpConfigChoice {
                        value: "claude-sonnet-4-6".into(),
                        label: "Claude Sonnet 4.6".into(),
                        description: None,
                        group: Some("Antigravity".into()),
                        meta: Default::default(),
                    },
                ],
            }],
        );
    });
    driver.assert_visible(cx, "room-modal-model-list");
    driver.assert_visible(cx, "room-modal-model-inherit");
    driver.assert_visible(cx, "room-modal-model-pick-gemini-3.1-pro");
    driver.assert_visible(cx, "room-modal-model-pick-claude-sonnet-4-6");
    driver.click(cx, "room-modal-model-pick-gemini-3.1-pro");

    // Saving promotes the 1v1 thread into [Native, AcpAntigravity] with official `acp:antigravity`.
    driver.click(cx, "room-modal-save");
    driver.assert_absent(cx, "room-member-modal");
    driver.assert_visible(cx, "room-member-strip");

    let specs = driver.store_read(cx, |s| s.room_wire_specs(&tid));
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].executor, "native");
    assert_eq!(specs[1].executor, "acp:antigravity");
    assert_eq!(specs[1].model_id.as_deref(), Some("gemini-3.1-pro"));
    assert!(!specs[1].read_only);
    assert_eq!(specs[1].provider, None);

    // Clicking inline edit button on member pill opens edit modal with Reset & Remove actions.
    let second_id = specs[1].id.clone();
    driver.click(
        cx,
        ElementId::Name(format!("room-member-edit-{second_id}").into()),
    );
    driver.assert_visible(cx, "room-member-modal");
    driver.assert_visible(cx, "room-modal-reset-member");
    driver.assert_visible(cx, "room-modal-remove-member");

    // Escape closes the member modal cleanly.
    driver.press(cx, "escape");
    driver.assert_absent(cx, "room-member-modal");
}

#[gpui_kit::test]
fn member_inspector_shows_tool_log_steer_and_actions(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    driver.store_update(cx, |s| {
        s.apply_team_preset(&tid, "dev-squad")
            .expect("apply dev-squad");
        s.room_member_runtime.insert(
            (tid.clone(), "member-coder".into()),
            MemberRuntimeView {
                state: RoomMemberState::RunningTools,
                active_tool: Some("read".into()),
                active_turn_id: Some("turn-coder-ui".into()),
                draft_steer: String::new(),
                recent_tools: vec![WorkLogEntry {
                    id: "tc-ui-1".into(),
                    kind: ToolKind::Read,
                    title: "read".into(),
                    target: "src/lib.rs".into(),
                    status: ToolStatus::Running,
                    duration_ms: 0,
                    summary: "Reading src/lib.rs".into(),
                    detail_output: String::new(),
                    expanded: false,
                    diff_stats: None,
                    delegated_agent: None,
                }],
                private_turns: Vec::new(),
            },
        );
    });

    // Clicking the @coder pill in Member Strip opens Right Dock Member Inspector.
    driver.click(cx, "room-member-pill-member-coder");
    driver.assert_visible(cx, "room-member-inspector");
    driver.assert_visible(cx, "dock-tab-room-member");
    driver.assert_visible(cx, "room-insp-status");
    driver.assert_visible(cx, "room-insp-tool-tc-ui-1");
    driver.assert_visible(cx, "room-insp-steer-box");
    driver.assert_visible(cx, "room-insp-cancel");
    driver.assert_visible(cx, "room-insp-reset");
    driver.assert_visible(cx, "room-insp-edit");

    // Seed an independent steer draft for @coder, switch pills to verify per-member draft
    // restoration, and click Steer send (gracefully warns & preserves draft with no live Room Host).
    driver.store_update(cx, |s| {
        s.set_room_member_steer_draft(&tid, "member-coder", "Focus on unit tests first".into());
    });
    driver.click(cx, "room-member-pill-member-reviewer");
    driver.click(cx, "room-member-pill-member-coder");
    driver.click(cx, "room-insp-steer-send");
    assert!(driver.store_read(cx, |s| !s.toasts.is_empty()));

    // Clicking Edit inside the Member Inspector opens the Edit Room Member modal for @coder.
    driver.click(cx, "room-insp-edit");
    driver.assert_visible(cx, "room-member-modal");
    assert_eq!(
        driver.store_read(cx, |s| s
            .room_member_modal
            .as_ref()
            .and_then(|m| m.editing_member_id.clone())),
        Some("member-coder".to_owned())
    );
    driver.click(cx, "room-modal-cancel");
    driver.assert_absent(cx, "room-member-modal");

    // Closing the room-member dock tab dismisses the Member Inspector cleanly.
    driver.click(cx, "dock-tab-close-room-member");
    driver.assert_absent(cx, "room-member-inspector");
}

#[gpui_kit::test]
fn composer_room_controls_at_autocomplete_and_nonblocking_busy_steer(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    driver.store_update(cx, |s| {
        s.workspace_files = vec!["src/coder.rs".to_owned(), "src/main.rs".to_owned()];
        s.apply_team_preset(&tid, "dev-squad")
            .expect("apply dev-squad");
    });

    // Room controls visible in Composer footer.
    driver.assert_visible(cx, "cmp-room-target-btn");
    driver.assert_visible(cx, "cmp-room-worktree-toggle");

    // Changing default routing target via popover updates `default_room_target` WITHOUT clearing Lead!
    driver.click(cx, "cmp-room-target-btn");
    driver.assert_visible(cx, "pop-room-target-member-coder");
    driver.click(cx, "pop-room-target-member-coder");
    assert_eq!(
        driver.store_read(cx, |s| s.default_room_target(&tid).map(|p| p.handle.clone())),
        Some("coder".to_owned())
    );
    assert_eq!(
        driver.store_read(cx, |s| {
            s.threads
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.room_config.as_ref())
                .and_then(|c| c.lead())
                .map(|p| p.handle.clone())
        }),
        Some("lead".to_owned()),
        "switching default routing target must preserve @lead's Lead role"
    );

    // Toggling Worktree isolation updates `room_next_isolation`.
    assert_eq!(
        driver.store_read(cx, |s| s.room_next_isolation),
        RoomTaskIsolation::Shared
    );
    driver.click(cx, "cmp-room-worktree-toggle");
    assert_eq!(
        driver.store_read(cx, |s| s.room_next_isolation),
        RoomTaskIsolation::Worktree
    );

    // Unified `@` autocomplete groups Room Members above Workspace Files and inserts `@handle `.
    driver.focus_composer(cx);
    driver.input(cx, "Ask @cod");
    driver.assert_visible(cx, "composer-autocomplete-popup");
    driver.assert_visible(cx, "rm-member-coder");
    driver.assert_visible(cx, "mf-src/coder.rs");
    let member_y = f32::from(driver.bounds(cx, "rm-member-coder").origin.y);
    let file_y = f32::from(driver.bounds(cx, "mf-src/coder.rs").origin.y);
    assert!(
        member_y < file_y,
        "expected Room Member row ({member_y:.1}) above Workspace File row ({file_y:.1})"
    );
    driver.click(cx, "rm-member-coder");
    assert_eq!(driver.composer_text(cx), "Ask @coder ");

    // Busy @coder -> targeting @coder shows Steer cue; targeting idle @reviewer stays unblocked!
    driver.store_update(cx, |s| {
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid) {
            th.status = SessionStatus::RunningTools;
        }
        s.room_member_runtime.insert(
            (tid.clone(), "member-coder".into()),
            MemberRuntimeView {
                state: RoomMemberState::RunningTools,
                active_tool: Some("bash".into()),
                active_turn_id: Some("turn-c-1".into()),
                draft_steer: String::new(),
                recent_tools: Vec::new(),
                private_turns: Vec::new(),
            },
        );
    });

    // Busy selected @coder -> shows Steer cue even when text mentions @reviewer (typing `@`
    // in text never hijacks the bottom recipient selector or steer target).
    driver.set_composer_text(cx, "Ask @reviewer to check auth changes");
    driver.assert_visible(cx, "cmp-room-steer-send");
    driver.assert_absent(cx, "cmp-queue-btn");
    assert_eq!(
        driver.store_read(cx, |s| s.default_room_target(&tid).map(|p| p.handle.clone())),
        Some("coder".to_owned())
    );

    // Clicking `cmp-room-steer-send` clears the composer AND immediately renders the user's sent
    // steer message bubble in the timeline (never silently vanishing).
    driver.click(cx, "cmp-room-steer-send");
    assert_eq!(driver.composer_text(cx), "");
    let steered_msg_id = driver
        .store_read(cx, |s| {
            s.timelines.get(&tid).and_then(|items| {
                items.iter().rev().find_map(|item| match item {
                    TimelineItem::UserMessage {
                        id,
                        text,
                        target_member_handles,
                        ..
                    } if text == "Ask @reviewer to check auth changes"
                        && target_member_handles == &vec!["coder".to_owned()] =>
                    {
                        Some(id.clone())
                    }
                    _ => None,
                })
            })
        })
        .expect("sent steer UserMessage must be visible in timeline");
    driver.assert_visible(
        cx,
        gpui_kit::ElementId::Name(format!("usr-targets-{steered_msg_id}").into()),
    );
    driver.assert_visible(
        cx,
        gpui_kit::ElementId::Name(format!("usr-target-{steered_msg_id}-coder").into()),
    );

    // Explicitly switching the bottom recipient selector to idle @reviewer unblocks Send
    // immediately, even while @coder is busy and mentioned in the prompt.
    driver.click(cx, "cmp-room-target-btn");
    driver.assert_visible(cx, "pop-room-target-member-reviewer");
    driver.assert_visible(cx, "pop-room-target-all");
    driver.click(cx, "pop-room-target-member-reviewer");
    driver.set_composer_text(cx, "Ask @coder to run targeted tests");
    driver.assert_visible(cx, "cmp-send-circle");
    driver.assert_absent(cx, "cmp-room-steer-send");
    driver.assert_absent(cx, "cmp-queue-btn");

    // Explicitly selecting `@all` from the bottom selector enables room-wide broadcast.
    driver.click(cx, "cmp-room-target-btn");
    driver.click(cx, "pop-room-target-all");
    assert!(driver.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| t.room_config.as_ref())
            .is_some_and(qioqio_desktop::domain::RoomConfig::is_broadcast_all_target)
    }));
}

#[gpui_kit::test]
fn timeline_attribution_diff_task_worktrees_and_all_themes(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    driver.store_update(cx, |s| {
        s.apply_team_preset(&tid, "dev-squad")
            .expect("apply dev-squad");
        let wt = RoomTaskWorktree {
            task_id: "task-99".into(),
            branch: "room/task-99".into(),
            path: "/tmp/qioqio-test-wt-99".into(),
            member_id: Some("member-coder".into()),
            member_handle: Some("coder".into()),
            summary: "Refactor parser".into(),
        };
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid)
            && let Some(cfg) = th.room_config.as_mut()
        {
            cfg.task_worktrees.push(wt);
        }
        let coder_tag = s
            .room_participant_tag(&tid, Some("member-coder"), Some("coder"))
            .expect("coder tag");
        let reviewer_tag = s
            .room_participant_tag(&tid, Some("member-reviewer"), Some("reviewer"))
            .expect("reviewer tag");
        let tl = s.timelines.entry(tid.clone()).or_default();
        tl.push(TimelineItem::UserMessage {
            id: "u-room-1".into(),
            text: "@coder @reviewer inspect parser changes".into(),
            chips: Vec::new(),
            timestamp: "2026-04-12T10:00:00Z".into(),
            target_member_handles: vec!["coder".into(), "reviewer".into()],
        });
        tl.push(TimelineItem::AssistantTurn {
            id: "turn-room-1".into(),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(AgentBackend::Native),
            participant: Some(coder_tag.clone()),
            task_worktree_id: Some("task-99".into()),
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: "Implemented parser fix in isolated worktree.".into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 820,
            tokens_in: 120,
            tokens_out: 48,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        tl.push(TimelineItem::ApprovalCard {
            id: "appr-room-1".into(),
            tier: ApprovalTier::Standard,
            tool_name: "bash_pty".into(),
            target: "cargo test -p parser".into(),
            preview: "Run targeted parser tests".into(),
            reason: "Verify patch".into(),
            resolution: None,
            participant: Some(coder_tag),
        });
        tl.push(TimelineItem::AskUserCard {
            id: "ask-room-1".into(),
            question: "Should we keep backwards compatibility for v1 schema?".into(),
            options: vec![QuestionOption {
                id: "yes".into(),
                label: "Yes".into(),
                description: "Keep v1 fallback".into(),
            }],
            multi_select: false,
            selected_ids: Vec::new(),
            custom_note: String::new(),
            submitted: false,
            participant: Some(reviewer_tag),
        });
    });

    // Unresolved ApprovalCard & AskUserCard dock above the Composer with pagination & named attribution.
    driver.assert_visible(cx, "pending-dock");
    driver.assert_visible(cx, "appr-participant-appr-room-1");
    driver.click(cx, "pending-dock-next");
    driver.assert_visible(cx, "ask-participant-ask-room-1");
    driver.click(cx, "pending-dock-toggle");
    driver.assert_absent(cx, "ask-participant-ask-room-1");
    driver.click(cx, "pending-dock-toggle");
    driver.assert_visible(cx, "ask-participant-ask-room-1");

    // Verify UserMessage target pills & AssistantTurn (+ worktree pill) in the main timeline.
    driver.assert_visible(cx, "usr-targets-u-room-1");
    driver.assert_visible(cx, "asst-participant-turn-room-1");
    driver.assert_visible(cx, "asst-worktree-turn-room-1");

    // Clicking the worktree pill opens DiffPanel scoped to `task-99` with Merge & Discard controls.
    driver.click(cx, "asst-worktree-turn-room-1");
    assert_eq!(driver.store_read(cx, |s| s.right_dock_tab), RightDockTab::Diff);
    assert!(matches!(
        driver.store_read(cx, |s| s.diff_scope.clone()),
        DiffScope::TaskWorktree { ref task_id, .. } if task_id == "task-99"
    ));
    driver.assert_visible(cx, "diff-task-worktrees-bar");
    driver.assert_visible(cx, "diff-wt-pill-task-99");
    driver.assert_visible(cx, "diff-wt-merge-task-99");
    driver.assert_visible(cx, "diff-wt-discard-task-99");

    // Render cleanly across all 3 theme families (Light, Night, QioQio Cream & Midnight).
    for pref in [
        ThemePreference::Light,
        ThemePreference::Dark,
        ThemePreference::QioQioCream,
        ThemePreference::QioQioMidnight,
    ] {
        driver.store_update(cx, |s| {
            s.set_theme_mode(pref);
        });
        driver.assert_visible(cx, "room-member-strip");
        driver.assert_visible(cx, "diff-task-worktrees-bar");
    }
}

#[gpui_kit::test]
fn inline_markdown_images_and_screenshot_tool_cards_render_and_open_lightbox(
    cx: &mut TestAppContext,
) {
    // Valid minimal 1x1 PNG bytes for real local file rendering + dimension sniffing.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
        0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
        0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
        0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let tmp = tempfile::tempdir().expect("tempdir");
    let shot_a = tmp.path().join("desktop-shot.png");
    let shot_b = tmp.path().join("web-shot.png");
    std::fs::write(&shot_a, TINY_PNG).expect("write png a");
    std::fs::write(&shot_b, TINY_PNG).expect("write png b");

    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    let shot_a_str = shot_a.to_string_lossy().into_owned();
    let shot_b_str = shot_b.to_string_lossy().into_owned();

    driver.store_update(cx, |s| {
        let tl = s.timelines.entry(tid.clone()).or_default();
        // Turn 1: collapsed screenshot tool call without explicit Markdown image -> auto-shows inline card!
        tl.push(TimelineItem::AssistantTurn {
            id: "turn-shot-auto".into(),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![WorkLogEntry {
                id: "call-shot-1".into(),
                kind: ToolKind::Mcp,
                title: "screenshot".into(),
                target: "screen".into(),
                status: ToolStatus::Success,
                duration_ms: 210,
                summary: "1×1 · screen".into(),
                detail_output: serde_json::json!({
                    "ok": true,
                    "path": shot_a_str,
                    "mime_type": "image/png",
                    "mode": "screen",
                    "width": 1,
                    "height": 1,
                    "caption": "Current Desktop"
                })
                .to_string(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            }],
            work_log_collapsed: true,
            markdown: "Captured your screen.".into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 300,
            tokens_in: 50,
            tokens_out: 20,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        // Turn 2: both screenshot tool output AND Markdown image referencing the same path -> deduplicated!
        tl.push(TimelineItem::AssistantTurn {
            id: "turn-shot-md".into(),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![WorkLogEntry {
                id: "call-shot-2".into(),
                kind: ToolKind::Mcp,
                title: "screenshot".into(),
                target: "https://example.com".into(),
                status: ToolStatus::Success,
                duration_ms: 480,
                summary: "1×1 · web".into(),
                detail_output: serde_json::json!({
                    "ok": true,
                    "path": shot_b_str,
                    "mime_type": "image/png",
                    "mode": "web",
                    "width": 1,
                    "height": 1,
                    "caption": "Example Homepage"
                })
                .to_string(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            }],
            work_log_collapsed: true,
            markdown: format!("Homepage preview:\n![Example Homepage](<{shot_b_str}>)"),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 520,
            tokens_in: 60,
            tokens_out: 24,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
    });

    // Turn 1 tool screenshot renders inline even though work_log is collapsed.
    driver.assert_visible(cx, "wl-img-turn-shot-auto-call-shot-1");
    // Turn 2 Markdown image renders natively and suppresses duplicate tool card.
    driver.assert_visible(cx, "asst-img-turn-shot-md-1");
    driver.assert_absent(cx, "wl-img-turn-shot-md-call-shot-2");

    // Clicking the inline image card opens the full-resolution attachment lightbox.
    driver.click(cx, "asst-img-turn-shot-md-1");
    assert!(
        driver.store_read(cx, |s| s.attachment_preview.is_some()),
        "clicking inline image card must open full-resolution lightbox preview"
    );
}

#[gpui_kit::test]
fn inline_thread_rename_in_header_and_sidebar_locks_against_ai_overwrites(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::ThreadTitleSource;
    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    // 1. Clicking header breadcrumb title opens the inline rename input.
    driver.assert_visible(cx, "hdr-thread-title");
    driver.click(cx, "hdr-thread-title");
    driver.assert_visible(cx, "hdr-thread-rename-input");

    // 2. Manual rename normalizes newlines, locks ThreadTitleSource::UserLocked, and blocks AI updates.
    driver.store_update(cx, |s| {
        assert!(s.rename_thread_manually(&tid, "自定义\n项目标题"));
    });
    driver.assert_absent(cx, "hdr-thread-rename-input");
    driver.assert_visible(cx, "hdr-thread-title");
    let (title, source) = driver.store_read(cx, |s| {
        let t = s.threads.iter().find(|t| t.id == tid).unwrap();
        (t.title.clone(), t.title_source)
    });
    assert_eq!(title, "自定义 项目标题");
    assert_eq!(source, ThreadTitleSource::UserLocked);

    driver.store_update(cx, |s| {
        assert!(
            !s.apply_ai_generated_title(&tid, "AI不应覆盖", false),
            "AI auto-title must never overwrite a user-locked title"
        );
    });
    assert_eq!(
        driver.store_read(cx, |s| s.threads.iter().find(|t| t.id == tid).unwrap().title.clone()),
        "自定义 项目标题"
    );

    // 3. Opening sidebar inline rename renders the row input cleanly.
    driver.store_update(cx, |s| {
        s.start_renaming_thread(
            &tid,
            qioqio_desktop::state::ThreadRenameSurface::Sidebar {
                prefix: "recent".into(),
            },
        );
    });
    driver.assert_visible(
        cx,
        gpui_kit::ElementId::Name(format!("wb-rename-input-recent-{tid}").into()),
    );
}

#[gpui_kit::test]
fn composer_plus_button_opens_add_context_and_capabilities_popover(cx: &mut TestAppContext) {
    let driver = UiDriver::launch_empty_thread(cx);
    driver.assert_visible(cx, "cmp-attach-btn");
    driver.assert_absent(cx, "cmp-add-context-menu");

    // Clicking `+` opens the structured Add Context & Capabilities menu instead of a raw file dialog.
    driver.click(cx, "cmp-attach-btn");
    for id in [
        "cmp-add-context-menu",
        "cmp-add-files",
        "cmp-add-folder",
        "cmp-add-mention",
        "cmp-add-skill",
        "cmp-add-command",
        "cmp-add-pr",
        "cmp-add-research",
        "cmp-add-room",
        "cmp-add-modules",
        "cmp-add-extensions",
    ] {
        driver.assert_visible(cx, id);
    }

    // Clicking "Mentions" dismisses the menu, inserts `@`, and opens the `@` autocomplete popup.
    driver.click(cx, "cmp-add-mention");
    driver.assert_absent(cx, "cmp-add-context-menu");
    assert_eq!(driver.composer_text(cx), "@");
    assert_eq!(
        driver.store_read(cx, |s| s.composer_popup),
        Some(qioqio_desktop::state::ComposerPopupKind::MentionFile)
    );

    // Clicking `+` -> "Deep Research" toggles Deep Research mode cleanly.
    driver.click(cx, "cmp-attach-btn");
    driver.click(cx, "cmp-add-research");
    assert_eq!(
        driver.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier),
        qioqio_desktop::domain::ResearchTier::Deep
    );
}

#[gpui_kit::test]
fn member_inspector_matches_normal_chat_with_collapsed_thinking_and_tools(
    cx: &mut TestAppContext,
) {
    use qioqio_desktop::domain::{MemberPrivateTurn, ThinkingBlock, TurnSegment};

    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    driver.store_update(cx, |s| {
        s.apply_team_preset(&tid, "dev-squad")
            .expect("apply dev-squad");
        let lead_tag = s
            .room_participant_tag(&tid, Some("member-lead"), Some("lead"))
            .expect("lead tag");
        // Seed one public room turn (rendered in main chat AND right drawer simultaneously)
        s.timelines
            .entry(tid.clone())
            .or_default()
            .push(TimelineItem::AssistantTurn {
                id: "turn-pub-1".into(),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(AgentBackend::Native),
                participant: Some(lead_tag),
                task_worktree_id: None,
                thinking: Some(ThinkingBlock {
                    text: "Public reasoning trace".into(),
                    duration_ms: 1200,
                    expanded: false,
                    is_active: false,
                }),
                work_log: Vec::new(),
                work_log_collapsed: true,
                markdown: "Public room update.".into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 1500,
                tokens_in: 80,
                tokens_out: 40,
                cached_tokens: 0,
                cost_usd: 0.0,
            });
        // Seed one completed private DM with thinking + tool call (both collapsed by default)
        s.room_member_runtime.insert(
            (tid.clone(), "member-lead".into()),
            MemberRuntimeView {
                state: RoomMemberState::Idle,
                active_tool: None,
                active_turn_id: None,
                draft_steer: String::new(),
                recent_tools: Vec::new(),
                private_turns: vec![MemberPrivateTurn {
                    id: "dm-1".into(),
                    request_id: "req-dm-1".into(),
                    user_prompt: "hello privately".into(),
                    is_steer_note: false,
                    model_id: "claude-sonnet-4-5".into(),
                    thinking: "Internal private reasoning block".into(),
                    thinking_active: false,
                    thinking_expanded: false,
                    thinking_duration_ms: 2100,
                    tools: vec![WorkLogEntry {
                        id: "call-dm-1".into(),
                        kind: ToolKind::Read,
                        title: "read".into(),
                        target: "Cargo.toml".into(),
                        status: ToolStatus::Success,
                        duration_ms: 45,
                        summary: "Read Cargo.toml".into(),
                        detail_output: "[workspace]".into(),
                        expanded: false,
                        diff_stats: None,
                        delegated_agent: None,
                    }],
                    work_log_collapsed: true,
                    markdown: "Private reply with `inline code`.".into(),
                    segments: vec![
                        TurnSegment::Thinking(ThinkingBlock {
                            text: "Internal private reasoning block".into(),
                            duration_ms: 2100,
                            expanded: false,
                            is_active: false,
                        }),
                        TurnSegment::ToolGroup {
                            id: "grp-dm-1".into(),
                            entry_ids: vec!["call-dm-1".into()],
                            collapsed: true,
                        },
                        TurnSegment::Markdown {
                            id: "md-dm-1".into(),
                            text: "Private reply with `inline code`.".into(),
                        },
                    ],
                    is_streaming: false,
                    duration_ms: 2400,
                    tokens_in: 120,
                    tokens_out: 60,
                    error: None,
                    timestamp: "23:31".into(),
                }],
            },
        );
    });

    // Open @lead in the Right Dock Member Inspector.
    driver.click(cx, "room-member-pill-member-lead");
    driver.assert_visible(cx, "room-member-inspector");

    // Main timeline AND right drawer render the public turn simultaneously with distinct IDs.
    driver.assert_visible(cx, "turn-meta-turn-pub-1");
    driver.assert_visible(cx, "insp-turn-meta-turn-pub-1");

    // Private DM bubble, assistant turn, and footer render with normal-chat widgets.
    driver.assert_visible(cx, "insp-usr-bubble-dm-1");
    driver.assert_visible(cx, "room-insp-dm-dm-1");
    driver.assert_visible(cx, "insp-turn-meta-dm-1");

    // Completed turn folds [Thinking, ToolGroup] into a single process disclosure matching normal chat.
    driver.assert_visible(cx, "insp-turn-proc-fold-dm-1");
    driver.assert_absent(cx, "insp-think-hdr-dm-1");
    driver.assert_absent(cx, "insp-wl-hdr-dm-1");

    // Expanding the top-level fold and inner process cluster reveals thinking and tool headers collapsed.
    driver.click(cx, "insp-turn-proc-fold-dm-1");
    driver.assert_visible(cx, "insp-proc-cluster-dm-1-0");
    driver.click(cx, "insp-proc-cluster-dm-1-0");
    driver.assert_visible(cx, "insp-think-hdr-dm-1");
    driver.assert_absent(cx, "insp-think-body-dm-1-0");
    driver.assert_visible(cx, "insp-wl-hdr-dm-1");
    driver.assert_absent(cx, "insp-wl-row-dm-1-call-dm-1");

    // Clicking thinking header expands reasoning; clicking again collapses it.
    driver.click(cx, "insp-think-hdr-dm-1");
    driver.assert_visible(cx, "insp-think-body-dm-1-0");
    driver.click(cx, "insp-think-hdr-dm-1");
    driver.assert_absent(cx, "insp-think-body-dm-1-0");

    // Clicking tool group header expands step row cleanly.
    driver.click(cx, "insp-wl-hdr-dm-1");
    driver.assert_visible(cx, "insp-wl-row-dm-1-call-dm-1");
}

#[gpui_kit::test]
fn feedback_channel_entry_points_slash_command_ten_screenshots_and_mock_submit(
    cx: &mut TestAppContext,
) {
    let driver = UiDriver::launch_empty_thread(cx);
    driver.store_update(cx, |s| {
        s.dev_mock_mode = true;
    });

    // 1. Top header feedback button is visible; sidebar feedback row above Settings is removed.
    driver.assert_visible(cx, "hdr-feedback-btn");
    driver.assert_absent(cx, "sb-feedback-btn");
    driver.assert_absent(cx, "feedback-modal-card");

    // 2. Clicking the prominent header button opens the Feedback Modal; Escape closes it.
    driver.click(cx, "hdr-feedback-btn");
    driver.assert_visible(cx, "feedback-modal-card");
    driver.assert_visible(cx, "fb-add-btn");
    driver.press(cx, "escape");
    driver.assert_absent(cx, "feedback-modal-card");

    // 3. `/feedback` slash command triggers IMMEDIATELY on Tab AND Enter without sending a message.
    let timeline_before = driver.store_read(cx, |s| s.active_timeline().len());
    driver.focus_composer(cx);
    driver.input(cx, "/feed");
    driver.assert_visible(cx, "composer-autocomplete-popup");
    driver.assert_visible(cx, "sc-/feedback");
    driver.press(cx, "tab");
    driver.assert_visible(cx, "feedback-modal-card");
    assert_eq!(driver.composer_text(cx), "");
    assert_eq!(
        driver.store_read(cx, |s| s.active_timeline().len()),
        timeline_before,
        "Tab on /feedback must open modal directly without sending a chat message"
    );
    driver.click(cx, "fb-cancel");
    driver.assert_absent(cx, "feedback-modal-card");

    driver.focus_composer(cx);
    driver.input(cx, "/feed");
    driver.assert_visible(cx, "composer-autocomplete-popup");
    driver.press(cx, "enter");
    driver.assert_visible(cx, "feedback-modal-card");
    assert_eq!(driver.composer_text(cx), "");
    assert_eq!(
        driver.store_read(cx, |s| s.active_timeline().len()),
        timeline_before,
        "Enter on /feedback must open modal directly without sending a chat message"
    );
    driver.press(cx, "escape");
    driver.assert_absent(cx, "feedback-modal-card");

    // 4. Clicking `sc-/feedback` in `/` popup also opens the modal immediately.
    driver.focus_composer(cx);
    driver.input(cx, "/feed");
    driver.assert_visible(cx, "composer-autocomplete-popup");
    driver.click(cx, "sc-/feedback");
    driver.assert_visible(cx, "feedback-modal-card");

    // Select category + click `+` -> shows BOTH Capture Screenshot & Choose Local File options.
    driver.click(cx, "fb-cat-feature");
    driver.click(cx, "fb-add-btn");
    driver.assert_visible(cx, "fb-add-menu");
    driver.assert_visible(cx, "fb-add-capture");
    driver.assert_visible(cx, "fb-add-file");

    // Clicking "Capture Screenshot" attaches a mock PNG screenshot and closes the `+` menu.
    driver.click(cx, "fb-add-capture");
    driver.assert_absent(cx, "fb-add-menu");
    assert_eq!(
        driver.store_read(cx, |s| s.feedback_modal.attachments.len()),
        1
    );
    let first_att_id = driver.store_read(cx, |s| s.feedback_modal.attachments[0].id.clone());
    let tile_id = ElementId::Name(format!("fb-att-tile-{first_att_id}").into());
    driver.assert_visible(cx, tile_id.clone());

    // Clicking the screenshot thumbnail opens the lightbox ON TOP of Feedback Modal;
    // pressing Escape closes ONLY the lightbox while preserving the modal.
    driver.click(cx, tile_id);
    assert!(driver.store_read(cx, |s| s.attachment_preview.is_some()));
    driver.press(cx, "escape");
    assert!(driver.store_read(cx, |s| s.attachment_preview.is_none()));
    driver.assert_visible(cx, "feedback-modal-card");

    // 5. Enforce maximum 10 screenshots cap: adding 9 more fills 10/10 and hides `+`.
    for _ in 0..9 {
        driver.click(cx, "fb-add-btn");
        driver.click(cx, "fb-add-capture");
    }
    assert_eq!(
        driver.store_read(cx, |s| s.feedback_modal.attachments.len()),
        10
    );
    driver.assert_absent(cx, "fb-add-btn");

    // Removing one screenshot re-enables `+` (`9/10`).
    let rm_id = ElementId::Name(format!("fb-att-remove-{first_att_id}").into());
    driver.click(cx, rm_id);
    assert_eq!(
        driver.store_read(cx, |s| s.feedback_modal.attachments.len()),
        9
    );
    driver.assert_visible(cx, "fb-add-btn");

    // 6. Mock submission records the ticket, closes & resets the modal, and shows toast.
    driver.click(cx, "fb-submit");
    driver.assert_absent(cx, "feedback-modal-card");
    let (submitted_count, last_att_count, last_cat) = driver.store_read(cx, |s| {
        let last = s.submitted_feedback.last().expect("submitted feedback");
        (s.submitted_feedback.len(), last.attachments.len(), last.category)
    });
    assert_eq!(submitted_count, 1);
    assert_eq!(last_att_count, 9);
    assert_eq!(last_cat, qioqio_desktop::state::FeedbackCategory::Feature);

    // 7. Drag-and-drop an image file directly onto the open Feedback modal attaches it to
    //    Feedback ONLY (never leaking to the underlying workspace composer drop zone), and
    //    pasting a clipboard image attaches cleanly too.
    use gpui_kit::{AppContext as _, InputEvent as _};
    let drop_tmp = tempfile::tempdir().expect("tempdir for feedback drop");
    let drop_png = drop_tmp.path().join("dropped-screenshot.png");
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08, 0x06, 0x00, 0x00, 0x00, 0xA9,
        0xF1, 0x9E, 0x7E, 0x00, 0x00, 0x00, 0x15, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x34,
        0xCA, 0x5D, 0xF0, 0x9F, 0x01, 0x09, 0x30, 0x31, 0xA0, 0x01, 0xC2, 0x02, 0x00, 0x92, 0xE4,
        0x02, 0x46, 0xFA, 0xC0, 0xFC, 0x1B, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
        0x42, 0x60, 0x82,
    ];
    std::fs::write(&drop_png, png_bytes).expect("write drop png");
    let sub_dir = drop_tmp.path().join("ignored-folder");
    std::fs::create_dir_all(&sub_dir).expect("mkdir");

    driver.click(cx, "hdr-feedback-btn");
    driver.assert_visible(cx, "feedback-modal-card");
    let card_center = driver.bounds(cx, "feedback-modal-card").center();
    let ext_paths =
        gpui_kit::ExternalPaths([drop_png.clone(), sub_dir].into_iter().collect());
    cx.update_window(driver.handle.into(), |_, window, cx| {
        window.dispatch_event(
            gpui_kit::FileDropEvent::Entered {
                position: card_center,
                paths: ext_paths,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            gpui_kit::FileDropEvent::Submit {
                position: card_center,
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("dispatch file drop onto feedback modal");
    cx.run_until_parked();
    driver.render(cx);

    let (fb_atts, composer_chips_count) = driver.store_read(cx, |s| {
        (s.feedback_modal.attachments.clone(), s.composer_chips.len())
    });
    assert_eq!(
        fb_atts.len(),
        1,
        "dropped image must attach to Feedback modal while directories are ignored"
    );
    assert!(fb_atts[0].is_image);
    assert_eq!(fb_atts[0].label, "dropped-screenshot.png");
    assert_eq!(
        composer_chips_count, 0,
        "drop onto Feedback modal must not leak to underlying chat composer"
    );

    // Pasting a clipboard image attaches a second image to the Feedback modal.
    cx.update(|cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_image(&gpui_kit::Image {
            format: gpui_kit::ImageFormat::Png,
            bytes: png_bytes.to_vec(),
            id: 42,
        }));
    });
    cx.update_window(driver.handle.into(), |_, window, cx| {
        window.dispatch_action(Box::new(gpui_kit::component::input::Paste), cx);
    })
    .expect("dispatch paste action inside feedback modal");
    cx.run_until_parked();
    driver.render(cx);
    assert_eq!(
        driver.store_read(cx, |s| s.feedback_modal.attachments.len()),
        2,
        "pasting a clipboard image inside Feedback modal must attach it"
    );
}

#[gpui_kit::test]
fn one_member_room_modal_effort_backend_clear_and_inspector_escape(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ReasoningEffort;

    let driver = UiDriver::launch_empty_thread(cx);
    let tid = driver
        .store_read(cx, |s| s.active_thread_id.clone())
        .expect("active thread");

    // Promote to 2-member Room, then remove 1 member -> 1-member Room stays a Room!
    driver.store_update(cx, |s| {
        s.apply_team_preset(&tid, "dual-review")
            .expect("apply dual-review");
        let second_id = s
            .threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .room_participants()[1]
            .id
            .clone();
        s.remove_room_member(&tid, &second_id)
            .expect("remove second member");
    });

    // 1-member Room keeps Member Strip & Room Target selector, hides header '+' and `@all`.
    driver.assert_visible(cx, "room-member-strip");
    driver.assert_absent(cx, "hdr-add-collaborator");
    driver.assert_visible(cx, "cmp-room-target-btn");
    driver.click(cx, "cmp-room-target-btn");
    driver.assert_absent(cx, "pop-room-target-all");
    driver.press(cx, "escape");

    // Edit member: seed a model_id, verify switching backend clears stale model_id, pick Max effort.
    let first_id = driver.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .room_participants()[0]
            .id
            .clone()
    });
    driver.store_update(cx, |s| {
        if let Some(th) = s.threads.iter_mut().find(|t| t.id == tid)
            && let Some(cfg) = th.room_config.as_mut()
        {
            cfg.participants[0].model_id = Some("claude-sonnet-4-5".into());
        }
    });
    driver.click(
        cx,
        ElementId::Name(format!("room-member-edit-{first_id}").into()),
    );
    driver.assert_visible(cx, "room-member-modal");
    driver.assert_visible(cx, "room-modal-effort-max");
    driver.click(cx, "room-modal-backend-AcpCodex");
    assert_eq!(
        driver.store_read(cx, |s| {
            s.room_member_modal
                .as_ref()
                .and_then(|m| m.model_id.clone())
        }),
        None,
        "switching backend in member modal must clear stale model_id"
    );
    driver.click(cx, "room-modal-backend-Native");
    driver.click(cx, "room-modal-effort-max");
    driver.click(cx, "room-modal-save");
    driver.assert_absent(cx, "room-member-modal");

    let saved_effort = driver.store_read(cx, |s| {
        s.threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .room_participants()[0]
            .reasoning_effort
    });
    assert_eq!(saved_effort, Some(ReasoningEffort::Max));

    // Expanding Member Inspector via dock toggle hides the main chat strip, and pressing Escape
    // exits fullscreen cleanly while keeping the inspector open in the Right Dock.
    driver.click(
        cx,
        ElementId::Name(format!("room-member-pill-{first_id}").into()),
    );
    driver.assert_visible(cx, "room-member-inspector");
    driver.click(cx, "dock-child-view-toggle");
    driver.assert_absent(cx, "room-member-strip");
    driver.press(cx, "escape");
    driver.assert_visible(cx, "room-member-strip");
    driver.assert_visible(cx, "room-member-inspector");
}
