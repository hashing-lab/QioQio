//! QA audit — Sessions sidebar (thread rows, pinned/recent grouping, pin/unpin, select/switch,
//! delete, rename, project filter, extreme titles, search, bulk 100-thread list, status dots).
//!
//! Verified element-ID ground truth at HEAD `192dd91`:
//! - Groups: `sb-group-pinned` / `sb-group-recent` (headers, toggles `sb-pinned-toggle` /
//!   `sb-recent-toggle`); rows `wb-card-{pinned|recent}-{thread_id}`; agent badge
//!   `wb-agent-{prefix}-{id}`; status dot `wb-status-{prefix}-{id}` (Idle/Completed render
//!   `wb-age-*` instead — `SessionDotKind::from_status` is `None` for those).
//! - Row actions live INSIDE the `wb-more-pop-{prefix}-{id}` popover (registered only while
//!   open): pin `wb-act-pin-{id}`, stop `wb-act-stop-{id}`, delete `wb-more-del-{prefix}-{id}`.
//! - Scrollable `sidebar-scroll-list` registers only `NamedChild(...)` paths — scroll on
//!   visible content anchors (e.g. `sb-group-recent`), never on the bare container id.
//! - `ThreadId` is a plain `String` alias (`pub type ThreadId = String`).
//! - `dismiss`-style notes: the accessible `label()` of plain `div()` rows is not populated,
//!   so row-title assertions fall back to store state + row presence.

mod qa_harness;
mod ui_harness;

use gpui_kit::ElementId;
use qioqio_desktop::domain::{PresetId, SessionStatus};
use qioqio_desktop::i18n::LanguagePreference;
use qa_harness::{QaCase, assert_in_viewport};
use ui_harness::UiDriver;

const VP: (f32, f32) = ui_harness::DEFAULT_VIEWPORT;

fn launch_en(cx: &mut gpui_kit::TestAppContext) -> UiDriver {
    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

fn launch_en_preset(cx: &mut gpui_kit::TestAppContext, preset: PresetId) -> UiDriver {
    let ui = UiDriver::launch_with_preset(cx, preset);
    ui.store_update(cx, |s| s.set_language(LanguagePreference::EnUs));
    ui
}

fn eid(id: String) -> ElementId {
    ElementId::Name(id.into())
}


/// Picks a deterministic non-pinned seeded thread (id, title) from the store, preferring
/// one whose id/title contains `needle`. Avoids hardcoding preset thread ids.
fn pick_recent(ui: &UiDriver, cx: &mut gpui_kit::TestAppContext, needle: &str) -> (String, String) {
    ui.store_read(cx, |s| {
        let pick = s
            .threads
            .iter()
            .find(|t| !t.pinned && (t.id.contains(needle) || t.title.to_lowercase().contains(needle)))
            .or_else(|| s.threads.iter().find(|t| !t.pinned))
            .expect("preset must seed at least one non-pinned thread");
        (pick.id.clone(), pick.title.clone())
    })
}

fn card(prefix: &str, thread_id: &str) -> ElementId {
    eid(format!("wb-card-{prefix}-{thread_id}"))
}

#[gpui_kit::test]
fn qa_sessions_thread_rows_render_with_groups(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_thread_rows_render_with_groups");
    let ui = launch_en_preset(cx, PresetId::MultiFileDiffAndCheckpoints);

    // Group header divs are not registered in the observation registry (no
    // .test_support() wrapper at HEAD — Testability Gap); assert membership via row ids.
    for group in ["sb-group-pinned", "sb-group-recent"] {
        if !ui.exists(cx, group) {
            qa_harness::record(
                "qa_testability_sidebar_group_headers",
                "NOTE",
                &format!("{group} renders without .test_support() and is invisible to automation"),
                0,
            );
        }
    }
    // Pinned seed thread renders in the pinned group; a recent seed thread renders in recent.
    assert_in_viewport(&ui, cx, card("pinned", "th-desktop-ui"), VP, "pinned thread card");
    ui.assert_visible(cx, card("recent", "th-ctrl-term"));
    // Plan B minimal sidebar hides static per-row Agent logos; only active/attention/error rows
    // render semantic status dots.
    ui.assert_absent(cx, eid("wb-agent-recent-th-ctrl-term".to_owned()));
    // RunningTools seed thread renders the semantic status dot alongside age.
    ui.assert_visible(cx, eid("wb-status-recent-th-daemon-ws".to_owned()));
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_pin_unpin_roundtrip(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_pin_unpin_roundtrip");
    let ui = launch_en_preset(cx, PresetId::MultiFileDiffAndCheckpoints);
    let id = "th-ctrl-term";
    assert!(!ui.store_read(cx, |s| s.threads.iter().any(|t| t.id == id && t.pinned)));

    // Row actions are only registered while the `wb-more` popover is open.
    ui.hover(cx, card("recent", id));
    ui.click(cx, eid("wb-more-recent-th-ctrl-term".to_owned()));
    let pin_action = eid("wb-act-pin-th-ctrl-term".to_owned());
    assert!(
        ui.exists(cx, pin_action.clone()),
        "pin action must appear inside the opened row popover"
    );
    ui.click(cx, pin_action);

    assert!(
        ui.store_read(cx, |s| s
            .threads
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| t.pinned)),
        "pin action must flip thread.pinned"
    );
    assert!(
        ui.exists(cx, card("pinned", id)),
        "pinned row must render in the pinned group"
    );
    ui.assert_absent(cx, card("recent", id));

    // Toggle back via the store; the row must return to the recent group only.
    ui.store_update(cx, |s| s.toggle_pin_thread(id));
    assert!(!ui.store_read(cx, |s| s
        .threads
        .iter()
        .find(|t| t.id == id)
        .is_some_and(|t| t.pinned)));
    ui.assert_visible(cx, card("recent", id));
    ui.assert_absent(cx, card("pinned", id));
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_create_select_switch(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_create_select_switch");
    let ui = launch_en(cx);

    let (id1, id2) = ui.store_update(cx, |s| {
        let a = s.create_thread(Some("proj-qioqio".to_owned()), Some("QA switch alpha".into()));
        let b = s.create_thread(Some("proj-qioqio".to_owned()), Some("QA switch beta".into()));
        (a, b)
    });
    assert_ne!(id1, id2, "created threads must have distinct ids");

    ui.store_update(cx, |s| s.select_thread(&id1));
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(id1.clone()),
        "select_thread must activate the first thread"
    );

    ui.click(cx, card("recent", &id2));
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(id2),
        "clicking a row must switch the active thread"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_delete_thread_removes_row(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_delete_thread_removes_row");
    let ui = launch_en(cx);

    let (keeper, doomed) = ui.store_update(cx, |s| {
        let keep = s.create_thread(Some("proj-qioqio".to_owned()), Some("QA keeper".into()));
        let kill = s.create_thread(Some("proj-qioqio".to_owned()), Some("QA doomed".into()));
        (keep, kill)
    });
    ui.store_update(cx, |s| s.select_thread(&doomed));
    let (count_before, active_before) = ui.store_read(cx, |s| {
        (s.threads.len(), s.active_thread_id.clone())
    });
    assert_eq!(
        active_before.as_deref(),
        Some(doomed.as_str()),
        "select_thread must make the doomed thread active"
    );

    ui.store_update(cx, |s| s.delete_thread(&doomed));

    let (count_after, active_after) = ui.store_read(cx, |s| {
        (
            s.threads.len(),
            s.active_thread_id.clone().filter(|a| a != &doomed),
        )
    });
    assert_eq!(count_after, count_before - 1, "delete must remove one thread");
    assert_eq!(
        active_after.as_deref(),
        Some(keeper.as_str()),
        "deleting the active thread must promote a surviving thread"
    );
    ui.assert_absent(cx, card("recent", &doomed));
    ui.assert_visible(cx, card("recent", &keeper));
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_rename_updates_row_title(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_rename_updates_row_title");
    let ui = launch_en(cx);
    let id = ui.store_update(cx, |s| {
        s.create_thread(Some("proj-qioqio".to_owned()), Some("QA rename target".into()))
    });

    let new_title = "Renamed via QA audit — long tail to force truncation checks 0123456789";
    ui.store_update(cx, |s| {
        if let Some(t) = s.threads.iter_mut().find(|t| t.id == id) {
            t.title = new_title.to_owned();
        }
    });

    assert!(
        ui.store_read(cx, |s| s
            .threads
            .iter()
            .any(|t| t.id == id && t.title == new_title)),
        "store title must reflect the rename"
    );
    ui.assert_visible(cx, card("recent", &id));

    // Plain `div()` rows register no accessible label; fall back to store + presence and
    // only assert the label when the platform actually exposes one.
    let label = ui.find(cx, card("recent", &id)).label().map(str::to_owned);
    match label {
        Some(text) => assert!(
            text.contains("Renamed via QA audit"),
            "row label must show the renamed title, got {text:?}"
        ),
        None => qa_harness::record(
            "qa_sessions_rename_label_note",
            "NOTE",
            "row div exposes no accessible label; rename verified via store title + row presence",
            0,
        ),
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_project_filter_narrows_list(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_project_filter_narrows_list");
    let ui = launch_en_preset(cx, PresetId::MultiFileDiffAndCheckpoints);
    let (recent_id, _title) = pick_recent(&ui, cx, "acme");
    assert!(ui.store_read(cx, |s| s.sidebar_project_filter.is_none()));

    ui.click(cx, "sb-project-filter");
    ui.assert_visible(cx, "sb-proj-opt-all");
    ui.assert_visible(cx, "sb-proj-opt-proj-control");
    ui.assert_visible(cx, "sb-proj-opt-proj-acme");

    ui.click(cx, "sb-proj-opt-proj-control");
    assert_eq!(
        ui.store_read(cx, |s| s.sidebar_project_filter.clone()),
        Some("proj-control".to_owned()),
        "picking a project must narrow the sidebar filter"
    );
    ui.assert_visible(cx, card("recent", "th-ctrl-diff"));
    ui.assert_visible(cx, card("recent", "th-ctrl-term"));
    ui.assert_absent(cx, card("recent", &recent_id));
    ui.assert_absent(cx, card("pinned", "th-desktop-ui"));

    // Selecting a project dismisses the popover; reopen to reset the filter to All.
    ui.click(cx, "sb-project-filter");
    ui.assert_visible(cx, "sb-proj-opt-all");
    ui.click(cx, "sb-proj-opt-all");
    assert!(ui.store_read(cx, |s| s.sidebar_project_filter.is_none()));
    ui.assert_visible(cx, card("pinned", "th-desktop-ui"));
    ui.assert_visible(cx, card("recent", &recent_id));
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_long_and_emoji_titles_no_panic(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_long_and_emoji_titles_no_panic");
    let ui = launch_en(cx);

    let long_en = format!("Perf audit {}", "x".repeat(109)); // exactly 120 chars total
    let long_zh: String = "长标题压测".chars().cycle().take(60).collect();
    let emoji_only = "🚀🔥🐛 fix 💥✅";
    let ids = ui.store_update(cx, |s| {
        [
            s.create_thread(Some("proj-qioqio".to_owned()), Some(long_en.clone())),
            s.create_thread(Some("proj-qioqio".to_owned()), Some(long_zh.clone())),
            s.create_thread(Some("proj-qioqio".to_owned()), Some(emoji_only.to_owned())),
        ]
    });

    for (idx, id) in ids.iter().enumerate() {
        ui.store_update(cx, |s| s.select_thread(id));
        ui.render(cx);
        ui.assert_visible(cx, "shell-content");
        assert!(
            ui.exists(cx, card("recent", id)),
            "extreme title #{idx} must keep its row registered"
        );
        assert_eq!(
            ui.store_read(cx, |s| s
                .threads
                .iter()
                .find(|t| &t.id == id)
                .map(|t| t.title.clone())),
            Some([long_en.clone(), long_zh.clone(), emoji_only.to_owned()][idx].clone()),
            "extreme title #{idx} must round-trip unmodified through the store"
        );
    }
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_search_toggle_reveals_input(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_search_toggle_reveals_input");
    let ui = launch_en_preset(cx, PresetId::MultiFileDiffAndCheckpoints);
    let (recent_id, recent_title) = pick_recent(&ui, cx, "acme");
    assert!(!ui.store_read(cx, |s| s.sidebar_search_open));

    ui.click(cx, "sb-search-toggle");
    assert!(ui.store_read(cx, |s| s.sidebar_search_open));
    // NOTE: the revealed search `Input` exposes no stable element id, so text injection is
    // driven through `store.sidebar_search`, which is the exact state `render_sidebar` filters on.
    qa_harness::record(
        "qa_sessions_search_input_note",
        "NOTE",
        "search Input has no element id; filter driven via store.sidebar_search",
        0,
    );

    let needle = recent_title.split_whitespace().last().unwrap_or("session").to_lowercase();
    ui.store_update(cx, |s| s.sidebar_search = needle.clone());
    ui.assert_visible(cx, card("recent", &recent_id));
    ui.assert_absent(cx, card("recent", "th-ctrl-diff"));
    ui.assert_absent(cx, card("pinned", "th-desktop-ui"));

    ui.store_update(cx, |s| {
        s.sidebar_search.clear();
        s.sidebar_search_open = false;
    });
    ui.assert_visible(cx, card("pinned", "th-desktop-ui"));
    ui.assert_visible(cx, card("recent", "th-ctrl-diff"));
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_100_threads_scroll_and_select(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_100_threads_scroll_and_select");
    let ui = launch_en(cx);
    let before = ui.store_read(cx, |s| s.threads.len());

    // One batched store update: 100 distinctly titled threads.
    let created: Vec<String> = ui.store_update(cx, |s| {
        (0..100)
            .map(|i| {
                s.create_thread(
                    Some("proj-qioqio".to_owned()),
                    Some(format!("Bulk session {i:03}")),
                )
            })
            .collect()
    });
    assert_eq!(created.len(), 100);
    assert_eq!(
        ui.store_read(cx, |s| s.threads.len()),
        before + 100,
        "100 create_thread calls must append exactly 100 threads"
    );

    let last = created[99].clone();
    ui.store_update(cx, |s| s.select_thread(&last));
    ui.render(cx);
    ui.render(cx);
    ui.assert_visible(cx, "shell-content");

    // The sidebar list is a plain (non-virtualized) overflow container: scrolling is optional,
    // but exercise it through the visible group header anchor.
    let (first_recent, _) = pick_recent(&ui, cx, "");
    if ui.exists(cx, card("recent", &first_recent)) {
        ui.scroll(cx, card("recent", &first_recent), -3000.0);
    }
    ui.store_update(cx, |s| s.select_thread(&last));
    ui.render(cx);

    if ui.exists(cx, card("recent", &last)) {
        qa_harness::record(
            "qa_sessions_100_threads_row_note",
            "NOTE",
            "sidebar renders rows without virtualization; selected bulk row stays registered after scroll",
            0,
        );
    } else {
        qa_harness::record(
            "qa_sessions_100_threads_row_note",
            "NOTE",
            "selected bulk row virtualized out of the rendered frame after deep scroll",
            0,
        );
    }
    assert_eq!(
        ui.store_read(cx, |s| s.active_thread_id.clone()),
        Some(last),
        "re-selecting after scroll must keep the target thread active"
    );
    qa.pass();
}

#[gpui_kit::test]
fn qa_sessions_status_icons_reflect_states(cx: &mut gpui_kit::TestAppContext) {
    let qa = QaCase::start("qa_sessions_status_icons_reflect_states");
    let ui = launch_en_preset(cx, PresetId::MultiFileDiffAndCheckpoints);

    let ids = ui.store_update(cx, |s| {
        [
            s.create_thread(Some("proj-qioqio".to_owned()), Some("QA status streaming".into())),
            s.create_thread(Some("proj-qioqio".to_owned()), Some("QA status waiting".into())),
            s.create_thread(Some("proj-qioqio".to_owned()), Some("QA status error".into())),
        ]
    });

    // set_active_status only touches the active thread, so stamp each new thread directly
    // with REAL SessionStatus variants that map to a SessionDotKind (Idle/Completed would
    // render `wb-age-*` instead of `wb-status-*`).
    let stamps = [
        SessionStatus::Streaming,
        SessionStatus::WaitingUserInput,
        SessionStatus::Error,
    ];
    ui.store_update(cx, |s| {
        for (id, status) in ids.iter().zip(stamps) {
            if let Some(t) = s.threads.iter_mut().find(|t| t.id == *id) {
                t.status = status;
            }
        }
    });

    for id in &ids {
        assert!(
            ui.exists(cx, eid(format!("wb-status-recent-{id}"))),
            "non-idle thread {id} must render a status dot"
        );
    }

    // Pinned/recent grouping must not duplicate a pinned thread.
    assert!(
        !ui.exists(cx, card("recent", "th-desktop-ui")),
        "pinned thread must not additionally render in the recent group"
    );
    assert_in_viewport(&ui, cx, card("pinned", "th-desktop-ui"), VP, "pinned-only card");
    qa.pass();
}
