mod ui_harness;
use gpui_kit::{AppContext as _, TestAppContext, px};
use qioqio_desktop::state::ResearchSubTab;
use ui_harness::UiDriver;

#[gpui_kit::test]
fn citation_reveals_source_and_scrolls_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let sources = dir.path().join(".qioqio/research").join(tid).join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    for i in 1..=40 {
        let title = if i % 2 == 0 { "Even source" } else { "Odd source" };
        std::fs::write(sources.join(format!("{i:02}.meta.json")),
            format!(r#"{{"source_id":"paper-{i}","title":"{title} {i}"}}"#)).unwrap();
    }
    ui.store_update(cx, |s| s.open_research_panel(Some(ResearchSubTab::Sources)));
    ui.click(cx, "research-source-search");
    ui.input(cx, "odd");
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "odd");
    ui.store_update(cx, |s| s.open_research_source(38));
    ui.render(cx);
    let viewport = ui.bounds(cx, "research-sources-scroll");
    let card = ui.bounds(cx, "research-source-card-38");
    assert!(card.top() >= viewport.top() - px(2.) && card.top() < viewport.bottom());
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "");
    ui.click(cx, "research-source-search");
    ui.input(cx, "even");
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "even");
    ui.store_update(cx, |s| s.open_research_source(30));
    let viewport = ui.bounds(cx, "research-sources-scroll");
    let card = ui.bounds(cx, "research-source-card-30");
    assert!(card.top() >= viewport.top() - px(2.) && card.top() < viewport.bottom());
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "even");
    ui.scroll(cx, "research-sources-scroll", 700.);
    ui.render(cx);
    assert_ne!(ui.bounds(cx, "research-source-card-30"), card);
    ui.store_update(cx, |s| s.open_research_source(30));
    assert_eq!(ui.bounds(cx, "research-source-card-30"), card);
}

#[gpui_kit::test]
fn clicking_report_markdown_citation_reveals_its_late_source(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, point};

    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let research = dir.path().join(".qioqio/research").join(tid);
    let sources = research.join("sources");
    std::fs::create_dir_all(&sources).unwrap();
    std::fs::write(research.join("report.md"), "[38]\n").unwrap();
    for i in 1..=40 {
        std::fs::write(sources.join(format!("{i:02}.meta.json")),
            format!(r#"{{"source_id":"paper-{i}","title":"Source {i}"}}"#)).unwrap();
    }
    ui.store_update(cx, |s| s.open_research_panel(Some(ResearchSubTab::Report)));
    ui.assert_visible(cx, ("research-report-prose", 0usize));
    assert_eq!(ui.store_read(cx, |s| s.research_ui.sub_tab), ResearchSubTab::Report);
    cx.update_window(ui.handle.into(), |_, window, cx| {
        // The fixture's only glyphs are the link "[38]". Click within, not
        // at the center of the full-width prose block.
        window.click_at(("research-report-prose", 0usize), point(px(10.), px(10.)), cx);
        window.render_frame(cx);
    }).unwrap();
    assert_eq!(ui.store_read(cx, |s| s.research_ui.sub_tab), ResearchSubTab::Sources);
    assert_eq!(ui.store_read(cx, |s| s.research_ui.highlighted_source_index), Some(38));
    let viewport = ui.bounds(cx, "research-sources-scroll");
    let card = ui.bounds(cx, "research-source-card-38");
    assert!(card.top() >= viewport.top() - px(2.) && card.top() < viewport.bottom());
}

#[gpui_kit::test]
fn research_views_do_not_inherit_another_threads_report_or_filters(cx: &mut TestAppContext) {
    use qioqio_desktop::state::CitationVerificationStatus;

    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    let a = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let research = dir.path().join(".qioqio/research").join(&a);
    std::fs::create_dir_all(research.join("sources")).unwrap();
    std::fs::write(research.join("report.md"), "# A only\n").unwrap();
    std::fs::write(research.join("sources/a.meta.json"), r#"{"source_id":"a","title":"A source"}"#).unwrap();
    ui.store_update(cx, |s| s.open_research_panel(Some(ResearchSubTab::Report)));
    ui.assert_visible(cx, ("research-report-prose", 0usize));
    ui.store_update(cx, |s| s.open_research_source(1));
    ui.assert_visible(cx, "research-source-card-1");
    ui.click(cx, "research-source-search");
    ui.input(cx, "a source");
    ui.store_update(cx, |s| s.research_ui.status_filter = Some(CitationVerificationStatus::Unverified));
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "a source");
    let b = ui.store_update(cx, |s| {
        let project = s.active_thread().unwrap().project_id.clone();
        let b = s.create_thread(Some(project), Some("B without research".into()));
        s.select_thread(&b);
        s.open_research_panel(None);
        b
    });
    assert_eq!(ui.store_read(cx, |s| s.research_ui.sub_tab), ResearchSubTab::Plan);
    assert!(ui.store_read(cx, |s| s.research_ui.status_filter.is_none()
        && s.research_ui.highlighted_source_index.is_none()));
    ui.click(cx, "research-subtab-report");
    ui.assert_absent(cx, ("research-report-prose", 0usize));
    assert!(ui.store_read(cx, |s| !s.active_research_snapshot().has_report()));
    ui.click(cx, "research-subtab-sources");
    ui.assert_absent(cx, "research-source-card-1");
    ui.click(cx, "research-source-search");
    ui.input(cx, "B");
    assert_eq!(ui.store_read(cx, |s| s.research_ui.search_query.clone()), "B");
    assert_eq!(ui.store_read(cx, |s| s.active_thread_id.clone()), Some(b));
    ui.store_update(cx, |s| s.select_thread(&a));
    assert_eq!(ui.store_read(cx, |s| s.research_ui.sub_tab), ResearchSubTab::Plan);
    assert!(ui.store_read(cx, |s| s.research_ui.search_query.is_empty()));
    ui.click(cx, "research-subtab-report");
    ui.assert_visible(cx, ("research-report-prose", 0usize));
    ui.click(cx, "research-subtab-sources");
    ui.assert_visible(cx, "research-source-card-1");
    assert!(ui.store_read(cx, |s| s.research_ui.highlighted_source_index.is_none()));
}

#[gpui_kit::test]
fn copy_report_preserves_markdown(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let ui = UiDriver::launch_live_workdir(cx, dir.path());
    let tid = ui.store_read(cx, |s| s.active_thread_id.clone()).unwrap();
    let research = dir.path().join(".qioqio/research").join(tid);
    std::fs::create_dir_all(&research).unwrap();
    let md = "# 研究结果\n\n**Summary** [1]  \n第二行\n\n```text\n  example\n```\n";
    std::fs::write(research.join("report.md"), md).unwrap();
    ui.store_update(cx, |s| s.open_research_panel(Some(ResearchSubTab::Report)));
    ui.click(cx, "research-report-copy-btn");
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(md)
    );
}

#[gpui_kit::test]
fn research_entry_uses_slash_and_keeps_question_unsent(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ResearchTier;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.assert_absent(cx, "cmp-research-btn");
    ui.assert_absent(cx, "empty-quick-research-deep");
    ui.assert_absent(cx, "empty-quick-research-fast");
    ui.focus_composer(cx);
    ui.input(cx, "/deep-research");
    ui.press(cx, "enter");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
    assert!(ui.composer_text(cx).is_empty());

    ui.input(cx, "/quick-re");
    ui.assert_visible(cx, "sc-/quick-research");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "sc-/quick-research");
    assert_eq!(ui.composer_text(cx), "/quick-re");
    ui.set_composer_text(cx, "");
    ui.input(cx, "/quick-res");
    ui.assert_visible(cx, "sc-/quick-research");
    ui.press(cx, "tab");
    assert_eq!(ui.composer_text(cx).trim_end(), "/quick-research");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));

    ui.set_composer_text(cx, "");
    ui.input(cx, "/quick-research");
    ui.click(cx, "sc-/quick-research");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Fast);

    ui.set_composer_text(cx, "/deep-research 研究这个问题");
    ui.press(cx, "enter");
    assert_eq!(ui.composer_text(cx), "研究这个问题");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));

    ui.set_composer_text(cx, "/research-off");
    ui.press(cx, "enter");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Off);
}

#[gpui_kit::test]
fn research_slash_enter_waits_for_composer_ime_to_commit(cx: &mut TestAppContext) {
    use gpui_kit::{EntityInputHandler as _, test::TestWindowExt as _};
    use qioqio_desktop::domain::ResearchTier;

    let ui = UiDriver::launch_empty_thread(cx);
    ui.focus_composer(cx);
    let slash = "/deep-research";
    ui.input(cx, slash);
    ui.assert_visible(cx, "sc-/deep-research");
    let start = slash.encode_utf16().count();
    let preedit = " 问";
    let marked = start..start + preedit.encode_utf16().count();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).composer_input();
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(
                Some(start..start), preedit, Some(2..2), window, cx,
            );
            assert_eq!(input.marked_text_range(window, cx), Some(marked.clone()));
        });
        window.render_frame(cx);
    })
    .expect("start simulated composer preedit");

    ui.assert_visible(cx, "sc-/deep-research");
    ui.press(cx, "enter");
    assert_eq!(ui.composer_text(cx), format!("{slash}{preedit}"));
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Off);
    ui.assert_absent(cx, "cmp-capability-research");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));

    let question = "问题草稿🙂";
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let input = ui.shell.read(cx).composer_input();
        input.update(cx, |input, cx| {
            assert_eq!(input.marked_text_range(window, cx), Some(marked.clone()));
            input.replace_text_in_range(Some(marked), &format!(" {question}"), window, cx);
            assert!(input.marked_text_range(window, cx).is_none());
        });
        window.render_frame(cx);
    })
    .expect("commit simulated Chinese input");
    ui.press(cx, "enter");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
    assert_eq!(ui.composer_text(cx), question);
    ui.assert_visible(cx, "cmp-capability-research");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn research_slash_tiers_stay_in_their_own_unsent_conversations(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ResearchTier;

    let ui = UiDriver::launch_empty_thread(cx);
    let first = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let assert_mode = |cx: &mut TestAppContext, tier| {
        assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), tier);
        assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
        ui.assert_absent(cx, "cmp-research-btn");
        ui.assert_absent(cx, "empty-quick-research-deep");
        ui.assert_absent(cx, "empty-quick-research-fast");
    };

    assert_mode(cx, ResearchTier::Off);
    ui.focus_composer(cx);
    ui.input(cx, "/deep-research");
    ui.press(cx, "enter");
    assert_mode(cx, ResearchTier::Deep);
    ui.set_composer_text(cx, "深入研究草稿🙂");

    ui.store_update(cx, |s| s.create_thread(None, Some("Other research fixture".into())));
    let second = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_ne!(first, second);
    assert_mode(cx, ResearchTier::Off);
    assert!(ui.composer_text(cx).is_empty());
    ui.focus_composer(cx);
    ui.input(cx, "/quick-research");
    ui.press(cx, "enter");
    assert_mode(cx, ResearchTier::Fast);
    ui.set_composer_text(cx, "快速研究草稿🌿");

    ui.store_update(cx, |s| s.select_thread(&first));
    assert_mode(cx, ResearchTier::Deep);
    assert_eq!(ui.composer_text(cx), "深入研究草稿🙂");
    ui.store_update(cx, |s| s.select_thread(&second));
    assert_mode(cx, ResearchTier::Fast);
    assert_eq!(ui.composer_text(cx), "快速研究草稿🌿");
}

#[gpui_kit::test]
fn research_prethread_slash_choice_transfers_once_without_starting_turn(cx: &mut TestAppContext) {
    use qioqio_desktop::domain::ResearchTier;
    use qioqio_desktop::state::PrimaryMode;

    let ui = UiDriver::launch(cx);
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Workspace;
        s.active_thread_id = None;
    });
    assert!(ui.store_read(cx, |s| s.active_thread_id.is_none()));
    ui.focus_composer(cx);
    ui.input(cx, "/deep-research");
    ui.press(cx, "enter");
    assert!(ui.store_read(cx, |s| s.active_thread_id.is_none()));
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);

    ui.store_update(cx, |s| s.create_thread(None, Some("First research fixture".into())));
    let first = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
    ui.store_update(cx, |s| s.create_thread(None, Some("Second research fixture".into())));
    assert_ne!(ui.store_read(cx, |s| s.active_thread_id.clone().unwrap()), first);
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Off);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));

    ui.store_update(cx, |s| s.select_thread(&first));
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Deep);
}

#[gpui_kit::test]
fn research_and_local_skill_capabilities_are_removable_composer_blocks(cx: &mut TestAppContext) {
    use gpui_kit::ElementId;
    use qioqio_desktop::domain::{ContextChipKind, ResearchTier};
    use qioqio_desktop::infra::service::LocalSkillInfo;

    let ui = UiDriver::launch_empty_thread(cx);
    let first = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("SKILL.md");
    std::fs::write(&path, "# Synthetic skill").unwrap();
    let second_path = dir.path().join("review.md");
    std::fs::write(&second_path, "# Second synthetic skill").unwrap();
    ui.store_update(cx, |s| {
        s.local_skills.push(LocalSkillInfo {
            name: "review-fixture".into(),
            description: "Another synthetic capability".into(),
            source_label: "workspace".into(),
            path: second_path.clone(),
        });
        s.local_skills.push(LocalSkillInfo {
            name: "grill-fixture".into(),
            description: "Synthetic local capability".into(),
            source_label: "workspace".into(),
            path: path.clone(),
        });
        s.local_skills.push(LocalSkillInfo {
            name: "compare".into(),
            description: "Built-in name collision".into(),
            source_label: "workspace".into(),
            path: path.clone(),
        });
    });
    ui.assert_absent(cx, "cmp-capability-blocks");
    ui.focus_composer(cx);
    ui.input(cx, "/compare");
    ui.press(cx, "tab");
    assert_eq!(ui.composer_text(cx), "/compare ");
    ui.assert_absent(cx, "cmp-capability-blocks");
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
    ui.set_composer_text(cx, "");
    ui.input(cx, "/deep-research 想问的事🙂");
    ui.press(cx, "enter");
    ui.assert_visible(cx, "cmp-capability-research");
    assert!(ui.bounds(cx, "cmp-capability-research").bottom() <= ui.bounds(cx, "cmp-textarea-wrap").top());
    assert_eq!(ui.composer_text(cx), "想问的事🙂");
    ui.input(cx, "继续");
    assert_eq!(ui.composer_text(cx), "想问的事🙂继续");

    ui.set_composer_text(cx, "/grill-fixture 保留问题");
    ui.press(cx, "enter");
    assert_eq!(ui.composer_text(cx), "保留问题");
    let skill = ui.store_read(cx, |s| s.composer_chips[0].clone());
    assert_eq!(skill.kind, ContextChipKind::Skill);
    assert_eq!(skill.label, "$grill-fixture");
    let skill_id = ElementId::Name(format!("cmp-capability-skill-{}", skill.id).into());
    let remove = ElementId::Name(format!("cmp-capability-skill-remove-{}", skill.id).into());
    ui.assert_visible(cx, skill_id.clone());
    ui.set_composer_text(cx, "");
    ui.focus_composer(cx);
    ui.input(cx, "/grill-f");
    ui.click(cx, "sc-/grill-fixture");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 1);
    assert!(ui.composer_text(cx).is_empty());
    ui.focus_composer(cx);
    ui.input(cx, "$grill-f");
    ui.click(cx, "sk-grill-fixture");
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 1);
    assert!(ui.composer_text(cx).is_empty());
    ui.input(cx, "/review-fi");
    ui.press(cx, "enter");
    assert!(ui.composer_text(cx).is_empty());
    let second = ui.store_read(cx, |s| {
        assert_eq!(s.composer_chips.len(), 2);
        s.composer_chips.iter().find(|c| c.label == "$review-fixture").unwrap().clone()
    });
    let second_id = ElementId::Name(format!("cmp-capability-skill-{}", second.id).into());
    ui.assert_visible(cx, skill_id.clone());
    ui.assert_visible(cx, second_id.clone());
    ui.input(cx, "问题🙂");

    ui.store_update(cx, |s| s.create_thread(None, Some("Second fixture".into())));
    ui.assert_absent(cx, "cmp-capability-blocks");
    ui.store_update(cx, |s| s.select_thread(&first));
    ui.assert_visible(cx, "cmp-capability-research");
    ui.assert_visible(cx, skill_id.clone());
    assert_eq!(ui.composer_text(cx), "问题🙂");
    let skill_preview = ElementId::Name(format!("cmp-capability-skill-preview-{}", skill.id).into());
    ui.click(cx, skill_preview);
    ui.assert_visible(cx, "att-preview-document");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "att-preview-modal");

    ui.click(cx, remove);
    ui.assert_absent(cx, "att-preview-modal");
    ui.assert_absent(cx, skill_id);
    ui.assert_visible(cx, "cmp-capability-research");
    ui.assert_visible(cx, second_id.clone());
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.clone()), vec![second.clone()]);
    ui.click(cx, "cmp-capability-research-remove");
    ui.assert_visible(cx, second_id);
    ui.click(cx, ElementId::Name(format!("cmp-capability-skill-remove-{}", second.id).into()));
    assert!(ui.store_read(cx, |s| s.composer_chips.is_empty()));
    ui.assert_absent(cx, "cmp-capability-blocks");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier), ResearchTier::Off);
    assert_eq!(ui.composer_text(cx), "问题🙂");
    ui.input(cx, "继续");
    assert!(ui.composer_text(cx).contains("继续"));
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
}

#[gpui_kit::test]
fn research_many_capability_blocks_keep_composer_reachable(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, px, size};
    use qioqio_desktop::domain::{ContextChipKind, ResearchTier};

    cx.update(|cx| cx.set_reduce_motion(true));
    let viewport = size(px(1024.), px(680.));
    let ui = UiDriver::launch_with_size(cx, viewport);
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Capability layout fixture".into()));
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.set_active_research_tier(ResearchTier::Deep);
        for i in 0..10 {
            s.add_composer_chip(
                ContextChipKind::Skill,
                &format!("$fixture-{i}-{}", "long-capability-name-".repeat(6)),
                &format!("fixture-{i}"),
            );
        }
    });
    let draft = "第一行\n第二行\n第三行\n第四行\n第五行\n第六行\n未发🙂";
    ui.set_composer_text(cx, draft);
    let editor = ui.bounds(cx, "cmp-textarea-wrap");
    let send = ui.bounds(cx, "cmp-send-circle");
    let blocks = ui.bounds(cx, "cmp-capability-blocks");
    assert!(blocks.top() >= px(0.), "capability area starts outside viewport: {blocks:?}");
    assert!(editor.top() >= blocks.bottom() && send.bottom() <= viewport.height,
        "composer editor and footer must fit: {editor:?}, {send:?}");
    assert!(blocks.size.height <= viewport.height * 0.5,
        "capabilities should not dominate a compact workspace: {blocks:?}");
    let id = ui.store_read(cx, |s| s.composer_chips.last().unwrap().id.clone());
    ui.scroll(cx, "cmp-capability-blocks", -5_000.);
    let remove = ElementId::Name(format!("cmp-capability-skill-remove-{id}").into());
    let close = ui.bounds(cx, remove.clone());
    assert!(close.top() >= blocks.top() && close.bottom() <= blocks.bottom(), "last remove was clipped after scrolling");
    ui.click(cx, remove.clone());
    ui.assert_absent(cx, remove);
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 9);
    assert_eq!(ui.composer_text(cx), draft);
}

#[gpui_kit::test]
fn research_keyboard_reveals_clipped_capability_remove(cx: &mut TestAppContext) {
    use gpui_kit::{ElementId, px, size};
    use gpui_kit::test::TestWindowExt as _;
    use qioqio_desktop::domain::ContextChipKind;

    cx.update(|cx| cx.set_reduce_motion(true));
    let ui = UiDriver::launch_with_size(cx, size(px(1024.), px(680.)));
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Capability keyboard fixture".into()));
        for i in 0..10 {
            s.add_composer_chip(
                ContextChipKind::Skill,
                &format!("$fixture-{i}"),
                &format!("fixture-{i}"),
            );
        }
    });
    let draft = "待续🙂";
    ui.set_composer_text(cx, draft);
    let (first_id, id) = ui.store_read(cx, |s| {
        (
            s.composer_chips.first().unwrap().id.clone(),
            s.composer_chips.last().unwrap().id.clone(),
        )
    });
    let remove = ElementId::Name(format!("cmp-capability-skill-remove-{id}").into());
    let blocks = ui.bounds(cx, "cmp-capability-blocks");
    let before = ui.bounds(cx, remove.clone());
    assert!(before.bottom() > blocks.bottom());
    ui.hover(
        cx,
        ElementId::Name(format!("cmp-capability-skill-remove-{first_id}").into()),
    );
    assert_eq!(
        ui.bounds(cx, remove.clone()),
        before,
        "hover must not scroll the list"
    );
    let tab_to_last_remove = |cx: &mut TestAppContext| {
        // Start on the preceding button through GPUI's native traversal.
        // Shift+Tab itself is reserved for work mode / textarea editing.
        ui.focus_composer(cx);
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.focus_prev(cx);
            window.focus_prev(cx);
            window.render_frame(cx);
        }).expect("traverse to the penultimate remove button");
        ui.press(cx, "tab");
        cx.run_until_parked();
    };
    tab_to_last_remove(cx);
    let close = ui.bounds(cx, remove.clone());
    assert!(
        close.top() >= blocks.top() && close.bottom() <= blocks.bottom(),
        "Tab must reveal the focused last remove button: {close:?} in {blocks:?}"
    );
    // A mouse wheel can still scroll away from the focused item. Re-enter
    // via the keyboard before activating it, as a user would.
    ui.scroll(cx, "cmp-capability-blocks", 5_000.);
    assert!(ui.bounds(cx, remove.clone()).bottom() > blocks.bottom());
    tab_to_last_remove(cx);
    assert!(ui.bounds(cx, remove.clone()).bottom() <= blocks.bottom());
    ui.press(cx, "space");
    ui.assert_absent(cx, remove);
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.len()), 9);
    assert_eq!(ui.composer_text(cx), draft);
    ui.input(cx, "x");
    assert!(
        ui.composer_text(cx).contains('x'),
        "keyboard removal must return typing to the composer"
    );
}

#[gpui_kit::test]
fn research_scrolled_skill_label_preview_preserves_draft_and_block_position(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{ElementId, px, size};
    use qioqio_desktop::domain::{ContextChipKind, ResearchTier};

    cx.update(|cx| cx.set_reduce_motion(true));
    let viewport = size(px(1024.), px(680.));
    let ui = UiDriver::launch_with_size(cx, viewport);
    let fixtures = tempfile::tempdir().unwrap();
    let skill_file = fixtures.path().join("SKILL.md");
    std::fs::write(
        &skill_file,
        "# Sample design notes\n\nThis document is a display fixture.",
    )
    .unwrap();
    ui.store_update(cx, |s| {
        s.create_thread(None, Some("Capability preview fixture".into()));
        s.set_ui_font_size(qioqio_desktop::infra::config::UI_FONT_SIZE_MAX);
        s.set_active_research_tier(ResearchTier::Deep);
        for i in 0..7 {
            s.add_composer_chip(
                ContextChipKind::Skill,
                &format!("$fixture-{i}"),
                &format!("fixture-{i}"),
            );
        }
        s.add_composer_chip(
            ContextChipKind::Skill,
            "$design-notes",
            skill_file.to_str().unwrap(),
        );
    });
    let draft = "设计草稿🙂\n保留这段，不发送";
    ui.set_composer_text(cx, draft);
    ui.focus_composer(cx);
    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    let target = chips.last().unwrap();
    let preview = ElementId::Name(format!("cmp-capability-skill-preview-{}", target.id).into());
    let stack = ui.bounds(cx, "cmp-capability-blocks");
    assert!(ui.bounds(cx, preview.clone()).bottom() > stack.bottom());
    ui.scroll(cx, "cmp-capability-blocks", -5_000.);
    let scrolled = ui.bounds(cx, preview.clone());
    assert!(scrolled.top() >= stack.top() && scrolled.bottom() <= stack.bottom());
    ui.click(cx, preview.clone());
    ui.assert_visible(cx, "att-preview-document");
    ui.assert_visible(cx, "att-preview-close");
    assert_eq!(
        ui.store_read(cx, |s| s
            .attachment_preview
            .as_ref()
            .map(|p| p.chip.detail.clone())),
        Some(skill_file.to_str().unwrap().into())
    );
    ui.click(cx, "att-preview-close");
    ui.assert_absent(cx, "att-preview-modal");
    assert_eq!(ui.bounds(cx, preview), scrolled);
    assert_eq!(ui.store_read(cx, |s| s.composer_chips.clone()), chips);
    assert_eq!(
        ui.store_read(cx, qioqio_desktop::state::DesktopStore::active_research_tier),
        ResearchTier::Deep
    );
    assert_eq!(ui.composer_text(cx), draft);
    assert!(ui.store_read(cx, |s| s.active_timeline().is_empty()));
    assert!(ui.bounds(cx, "cmp-send-circle").bottom() <= viewport.height);
    ui.input(cx, "续写");
    assert!(
        ui.composer_text(cx).contains("续写"),
        "preview close must return typing to composer"
    );
}
