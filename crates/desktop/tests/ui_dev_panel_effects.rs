//! Headless GPUI UI tests for Developer Panel interactive showcases, timeline injectors,
//! floating modal triggers, theme/font/scenario switchers, and Component Preview motion demos.

mod ui_harness;

use gpui_kit::TestAppContext;
use qioqio_desktop::domain::{DevPanelTab, RightDockTab, ThemePreference, TimelineItem};
use qioqio_desktop::i18n::Locale;
use qioqio_desktop::state::PrimaryMode;

use ui_harness::UiDriver;

fn open_dev_tab(ui: &UiDriver, cx: &mut TestAppContext, tab: DevPanelTab) {
    ui.store_update(cx, |s| {
        s.config.show_developer_tools = true;
        s.dev_mock_mode = true;
        s.right_dock_open = true;
        s.right_dock_tab = RightDockTab::DevPanel;
        s.dev_panel_tab = tab;
    });
}

#[gpui_kit::test]
fn ui_dev_panel_feature_showcases_and_presets_remain_accessible(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);
    open_dev_tab(&ui, cx, DevPanelTab::Presets);

    // Core preset card stays visible above the fold alongside new showcases.
    ui.assert_visible(cx, "dev-preset-IdleWorkspace");
    ui.assert_visible(cx, "dev-feat-showcase-room");
    ui.assert_visible(cx, "dev-feat-showcase-schedule");
    ui.assert_visible(cx, "dev-feat-showcase-schedule-nl");
    ui.assert_visible(cx, "dev-feat-showcase-screenshots");

    // 1. Multi-Agent Room showcase populates a 3-member Room and renders Room member strip.
    ui.click(cx, "dev-feat-showcase-room");
    let (is_room, participant_count) = ui.store_read(cx, |s| {
        let th = s.active_thread().expect("active room showcase thread");
        (th.is_multi_agent_room(), th.room_participants().len())
    });
    assert!(is_room);
    assert_eq!(participant_count, 3);

    // 2. Persistent Schedule showcase binds a ReuseThread schedule + compaction + scheduled badge.
    ui.click(cx, "dev-feat-showcase-schedule");
    let (has_compaction, has_sched_prompt, sched_count) = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.as_ref().expect("active thread");
        let items = s.timelines.get(tid).expect("timeline");
        let compact = items
            .iter()
            .any(|i| matches!(i, TimelineItem::ContextCompaction { .. }));
        let sched_u = items.iter().any(|i| match i {
            TimelineItem::UserMessage { text, .. } => {
                qioqio_desktop::domain::parse_scheduled_trigger_prompt(text).is_some()
            }
            _ => false,
        });
        (compact, sched_u, s.scheduled_tasks.len())
    });
    assert!(has_compaction);
    assert!(has_sched_prompt);
    assert!(sched_count >= 1);

    // 3. Inline screenshots showcase generates real PNGs & injects image chip + screenshot tool.
    ui.click(cx, "dev-feat-showcase-screenshots");
    let has_img_chip = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.as_ref().expect("active thread");
        s.timelines.get(tid).is_some_and(|items| {
            items.iter().any(|i| match i {
                TimelineItem::UserMessage { chips, .. } => chips
                    .iter()
                    .any(|c| c.is_image() && std::path::Path::new(&c.detail).is_file()),
                _ => false,
            })
        })
    });
    assert!(has_img_chip);

    // 4. Conversational NL Schedule Proposal showcase opens guided Workspace thread with locked tag + review card.
    ui.click(cx, "dev-feat-showcase-schedule-nl");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    ui.assert_visible(cx, "cmp-schedule-mode-tag");
    let has_proposal = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.as_ref().expect("active thread");
        s.timelines.get(tid).is_some_and(|items| {
            items
                .iter()
                .any(|i| matches!(i, TimelineItem::ScheduleProposalCard { .. }))
        })
    });
    assert!(has_proposal);
}

#[gpui_kit::test]
fn ui_dev_panel_inject_cards_modals_layout_and_component_motion(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // 1. Inject tab: modern timeline cards & floating modals
    open_dev_tab(&ui, cx, DevPanelTab::Inject);
    ui.click(cx, "inj-sched-turn");
    ui.click(cx, "inj-compact");
    ui.click(cx, "inj-handoff");
    ui.click(cx, "inj-queue");
    ui.click(cx, "inj-room-reply");

    let (has_compact, has_handoff, has_participant, queued_len) = ui.store_read(cx, |s| {
        let tid = s.active_thread_id.as_ref().expect("active thread");
        let items = s.timelines.get(tid).expect("timeline");
        (
            items
                .iter()
                .any(|i| matches!(i, TimelineItem::ContextCompaction { .. })),
            items
                .iter()
                .any(|i| matches!(i, TimelineItem::SessionHandoff { .. })),
            items.iter().any(|i| {
                matches!(
                    i,
                    TimelineItem::AssistantTurn {
                        participant: Some(_),
                        ..
                    }
                )
            }),
            s.queued_messages.get(tid).map_or(0, Vec::len),
        )
    });
    assert!(has_compact);
    assert!(has_handoff);
    assert!(has_participant);
    assert!(queued_len >= 2);

    // Trigger & dismiss Feedback modal + Lightbox + >10MB Asset Prompt
    ui.click(cx, "inj-modal-feedback");
    assert!(ui.store_read(cx, |s| s.feedback_modal.open && !s.feedback_modal.attachments.is_empty()));
    ui.press(cx, "escape");
    assert!(ui.store_read(cx, |s| !s.feedback_modal.open));

    ui.click(cx, "inj-modal-lightbox");
    assert!(ui.store_read(cx, |s| s.attachment_preview.is_some()));
    ui.assert_visible(cx, "att-preview-close");
    ui.click(cx, "att-preview-close");
    assert!(ui.store_read(cx, |s| s.attachment_preview.is_none()));

    ui.click(cx, "inj-modal-large-import");
    assert!(ui.store_read(cx, |s| s.assets.pending_large_import.is_some()));
    ui.focus_shell(cx);
    ui.press(cx, "escape");
    assert!(ui.store_read(cx, |s| s.assets.pending_large_import.is_none()));

    // 2. Layout tab: 4-Theme Swatch Switcher, Language & Font Size
    open_dev_tab(&ui, cx, DevPanelTab::Layout);
    ui.click(cx, "dev-theme-midnight");
    assert_eq!(
        ui.store_read(cx, |s| s.config.theme_mode),
        ThemePreference::QioQioMidnight
    );
    ui.click(cx, "dev-lang-zh");
    assert_eq!(
        ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_locale),
        Locale::ZhCn
    );
    ui.click(cx, "dev-font-18");
    assert!((ui.store_read(cx, |s| s.config.font_size_ui) - 18.0).abs() < 0.01);

    // 3. State tab: Scenario switcher & Sidebar status dots variety
    open_dev_tab(&ui, cx, DevPanelTab::State);
    ui.click(cx, "dev-sc-code-audit");
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread().and_then(|t| t.scenario_id.clone())),
        Some("code-audit".to_owned())
    );
    ui.click(cx, "dev-state-sidebar-dots");
    assert!(ui.store_read(cx, |s| s.threads.iter().any(|t| t.id == "dev-dot-waiting")));

    // 4. Component Preview tab: Motion replay & reveal toggle keep store untouched
    open_dev_tab(&ui, cx, DevPanelTab::Components);
    let before = ui.store_read(cx, |s| (s.active_thread_id.clone(), s.config.theme_mode, s.threads.len()));
    ui.scroll(cx, "preview-toggle", -680.0);
    ui.assert_visible(cx, "preview-replay-motion");
    ui.click(cx, "preview-replay-motion");
    ui.click(cx, "preview-reveal-toggle");
    ui.assert_absent(cx, "preview-reveal-body");
    ui.click(cx, "preview-reveal-toggle");
    ui.assert_visible(cx, "preview-reveal-body");
    assert_eq!(
        ui.store_read(cx, |s| (s.active_thread_id.clone(), s.config.theme_mode, s.threads.len())),
        before
    );
}
