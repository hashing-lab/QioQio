use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v070_curate_slash_dry_run_preview_confirm_force() {
    let dir = TestDir::new("v070_curate_cli");
    let workdir = dir.path().to_path_buf();
    write_skill(&workdir, "rotten-skill", &skill_md("rotten-skill", "Rotten", "rotten", "", "# ROTTEN\n"));
    seed_stats(&dir, &[("rotten-skill", 6, 1, 0)]);
    let stats_path = dir.qioqio_home().join(SKILL_STATS_FILE);
    let (ctrl, _rx) = spawn(&dir, &workdir, load_profile(&dir, DEFAULT_EVOLUTION, ""), None, false).await;
    let before = std::fs::read(&stats_path).unwrap();
    let bad = execute_slash_command(SlashCommand::Curate(Some("--bogus".to_owned())), &ctrl).await;
    assert!(bad.unwrap_err().to_string().contains("usage: /curate"));
    let SlashOutcome::Output(dry) = execute_slash_command(SlashCommand::Curate(Some("--dry-run".to_owned())), &ctrl).await.unwrap() else { panic!("expected dry-run output") };
    assert!(dry.contains("Dry-run: would merge 0, would archive 1") && dry.contains("rotten-skill"), "{dry}");
    assert_eq!(std::fs::read(&stats_path).unwrap(), before, "dry-run writes nothing");
    assert!(!workdir.join(".agents/skills/.archive").exists() && !workdir.join(".agents/skills/CURATOR_REPORT.md").exists());
    let out = execute_slash_command(SlashCommand::Curate(None), &ctrl).await.unwrap();
    let SlashOutcome::ConfirmCurate(plan) = out else { panic!("expected ConfirmCurate, got {out:?}") };
    assert_eq!(plan.archived_names(), vec!["rotten-skill".to_owned()]);
    let SlashOutcome::Output(done) = execute_slash_command(SlashCommand::ConfirmCurate(plan), &ctrl).await.unwrap() else { panic!("expected curate output") };
    assert!(done.contains("Curated: merged 0, archived 1") && done.contains("CURATOR_REPORT.md"), "{done}");
    let archive = workdir.join(".agents/skills/.archive");
    let stamps: Vec<String> = std::fs::read_dir(&archive).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!((stamps.len(), stamps[0].len()), (1, 15));
    assert!(archive.join(&stamps[0]).join("rotten-skill/SKILL.md").is_file() && !workdir.join(".agents/skills/rotten-skill").exists());
    let SlashOutcome::Output(forced) = execute_slash_command(SlashCommand::Curate(Some("--force".to_owned())), &ctrl).await.unwrap() else { panic!("expected force output") };
    assert!(forced.contains("no skills to inspect"), "the only skill was archived: {forced}");
    assert!(!stats(&dir).skills.contains_key("rotten-skill") && !stats(&dir).is_dirty());
    ctrl.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v070_idle_hint_prompt_daemon_idle_and_off_modes() {
    for (mode, expect_hint, expect_auto_apply) in [("prompt", true, false), ("daemon_idle", true, true), ("off", false, false)] {
        let dir = TestDir::new("v070_idle_mode");
        let workdir = dir.path().to_path_buf();
        write_skill(&workdir, "busy-skill", &skill_md("busy-skill", "Busy", "busy", "", "# BUSY\n"));
        seed_stats(&dir, &[("busy-skill", 9, 8, 10)]);
        let script = raw_script(&dir, vec![
            turn_tool("m1", "skill_load", json!({"name": "busy-skill"})), turn_text("done"),
            turn_tool("m2", "skill_load", json!({"name": "busy-skill"})), turn_text("again"),
        ]);
        let (ctrl, mut rx) = spawn(&dir, &workdir, load_profile(&dir, &format!("auto_curate_mode = \"{mode}\"\n"), ""), Some(script), false).await;
        ctrl.submit_input("work").await.unwrap();
        let evs = collect_until_idle(&mut rx).await;
        assert_eq!(tool_hits(&evs, "skill_load", |o| !o.is_error), 1, "{mode}");
        let shown = hints(&evs);
        assert_eq!(shown.len(), usize::from(expect_hint), "{mode}: {evs:?}");
        if expect_hint {
            assert!(shown[0].contains("/curate") && shown[0].contains("busy-skill") && shown[0].contains("/curate --force"), "{}", shown[0]);
        }
        // daemon_idle now closes the loop: the idle checkpoint applies the
        // reversible curator automatically (report written, dirty bit cleared);
        // prompt keeps idle checks non-destructive.
        assert_eq!(
            evs.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("Curated:"))),
            expect_auto_apply,
            "{mode}"
        );
        assert_eq!(
            workdir.join(".agents/skills/CURATOR_REPORT.md").is_file(),
            expect_auto_apply,
            "{mode}: only daemon_idle writes the reversible report at idle"
        );
        // busy-skill is healthy (8/9 wins): the auto-apply archives nothing.
        assert!(workdir.join(".agents/skills/busy-skill/SKILL.md").is_file(), "{mode}");
        assert!(!workdir.join(".agents/skills/.archive").exists(), "{mode}: healthy skill untouched");
        let after = stats(&dir);
        assert_eq!((after.skills["busy-skill"].uses, after.skills["busy-skill"].verified_wins), (10, 9), "seeded 9/8 + one verified activation");
        assert_eq!(after.is_dirty(), !expect_auto_apply, "{mode}: auto-apply clears the dirty bit");
        // Running /curate clears the hint and the dirty bit; the next below-threshold turn stays silent.
        if expect_hint && !expect_auto_apply {
            let _ = execute_slash_command(SlashCommand::Curate(Some("--force".to_owned())), &ctrl).await.unwrap();
            assert!(!stats(&dir).is_dirty());
        }
        ctrl.submit_input("more").await.unwrap();
        let evs = collect_until_idle(&mut rx).await;
        assert!(hints(&evs).is_empty(), "{mode}: {evs:?}");
        ctrl.shutdown().await.unwrap();
    }
}

#[test]
fn v070_iocraft_curate_and_patch_confirm_cards_render_and_confirm() {
    use iocraft::prelude::{KeyCode, KeyEvent, KeyEventKind};
    use qioqio_cli::ui_core::{ConfirmKind, ConfirmPrompt};
    use qioqio_cli::ui_iocraft::approval_view::{ConfirmCardState, render_confirm_card};
    use qioqio_cli::ui_iocraft::theme::render_element_to_plain;

    let plan = CuratorPlan {
        generated_at: "2026-11-29T00:00:00.000Z".to_owned(), archive_stamp: "20261129-000000".to_owned(),
        keeps: BTreeMap::from([("pinned-skill".to_owned(), KeepReason::Pinned)]),
        archives: vec![], merges: vec![], skipped: BTreeMap::new(),
        report_md: "# Curator Report\nREPORT_BODY_SENTINEL\n".to_owned(),
    };
    let patch = PendingSkillPatch {
        skill_name: "fix-build".to_owned(), target_path: PathBuf::from("/ws/.agents/skills/fix-build/SKILL.md"),
        original_markdown: "a\n".to_owned(), patched_markdown: "a\nb\n".to_owned(),
        diff_preview: "--- a/x\n+++ b/x\n@@ -1,1 +1,2 @@\n a\n+b\n".to_owned(), sanitized_count: 2,
    };
    let key = |code: KeyCode| KeyEvent::new(KeyEventKind::Press, code);

    let curate_preview = format_curate_preview_plain(&plan, Locale::EnUs);
    let mut curate_card = ConfirmCardState::new(ConfirmPrompt {
        id: 1,
        kind: ConfirmKind::Curate,
        preview: curate_preview,
    });
    let mut curate_el = render_confirm_card(&curate_card, 110);
    let rendered = render_element_to_plain(&mut curate_el, 110);
    assert!(rendered.contains("Execute curate plan?") && rendered.contains("REPORT_BODY_SENTINEL"), "{rendered}");
    assert_eq!(curate_card.handle_key(&key(KeyCode::Esc)), Some(false));
    assert_eq!(curate_card.handle_key(&key(KeyCode::Char('y'))), Some(true));

    let patch_preview = format_skill_patch_preview_plain(&patch, Locale::EnUs);
    let mut patch_card = ConfirmCardState::new(ConfirmPrompt {
        id: 2,
        kind: ConfirmKind::SkillPatch,
        preview: patch_preview,
    });
    let mut patch_el = render_confirm_card(&patch_card, 110);
    let rendered_patch = render_element_to_plain(&mut patch_el, 110);
    assert!(rendered_patch.contains("Install skill patch?") && rendered_patch.contains("+b"), "{rendered_patch}");
    assert_eq!(patch_card.handle_key(&key(KeyCode::Char('n'))), Some(false));
    assert_eq!(patch_card.handle_key(&key(KeyCode::Char('y'))), Some(true));

    let plain = format_curate_preview_plain(&plan, Locale::ZhCn);
    assert!(plain.contains("馆长巡检计划") && plain.contains("执行（可逆归档）") && plain.contains("REPORT_BODY_SENTINEL"), "{plain}");
    let patch_plain = format_skill_patch_preview_plain(&patch, Locale::ZhCn);
    assert!(patch_plain.contains("+b") && patch_plain.contains("不可信仓库") && patch_plain.contains("修补原技能"), "{patch_plain}");
}

/// daemon_idle closed loop, integration: a gate-due idle checkpoint must
/// automatically archive a rotten skill REVERSIBLY (verbatim move under
/// `.archive/<stamp>/`), clear the dirty bit, and write CURATOR_REPORT.md —
/// while a pinned twin stays locked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v070_daemon_idle_auto_apply_archives_reversibly_and_respects_pinned_lock() {
    let dir = TestDir::new("v070_idle_autoapply");
    let workdir = dir.path().to_path_buf();
    write_skill(&workdir, "rotten-idle", &skill_md("rotten-idle", "Rotten", "rotten", "", "# ROTTEN\n"));
    write_skill(&workdir, "pinned-idle", &skill_md("pinned-idle", "Pinned twin", "pinned", "\npinned: true", "# PINNED\n"));
    // Gate-due: mutations dirty + dual threshold exceeded; rotten has 6 uses / 1 win.
    seed_stats(&dir, &[("rotten-idle", 6, 1, 12), ("pinned-idle", 9, 8, 12)]);
    let script = raw_script(&dir, vec![
        turn_tool("m1", "skill_load", json!({"name": "pinned-idle"})), turn_text("done"),
    ]);
    let (ctrl, mut rx) = spawn(
        &dir,
        &workdir,
        load_profile(&dir, &format!("auto_curate_mode = \"daemon_idle\"\n{DEFAULT_EVOLUTION}"), ""),
        Some(script),
        false,
    )
    .await;
    ctrl.submit_input("work").await.unwrap();
    let evs = collect_until_idle(&mut rx).await;
    let notice = evs
        .iter()
        .find_map(|e| match e {
            ControllerEvent::SystemNotice(s) if s.contains("Curated:") => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("daemon_idle idle checkpoint must auto-apply; events: {evs:?}"));
    assert!(notice.contains("archived 1") && notice.contains("CURATOR_REPORT.md"), "{notice}");
    // Reversible: the skill moved verbatim under a timestamped archive stamp.
    let archive = workdir.join(".agents/skills/.archive");
    let stamps: Vec<_> = std::fs::read_dir(&archive)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(stamps.len(), 1, "exactly one archive stamp");
    assert!(stamps[0].join("rotten-idle/SKILL.md").is_file(), "verbatim archive copy");
    assert!(!workdir.join(".agents/skills/rotten-idle").exists());
    // Pinned twin is read-only-locked even in auto mode.
    assert!(workdir.join(".agents/skills/pinned-idle/SKILL.md").is_file());
    assert!(workdir.join(".agents/skills/CURATOR_REPORT.md").is_file());
    let after = stats(&dir);
    assert!(!after.is_dirty(), "auto-apply consumes the dirty bit");
    assert!(!after.skills.contains_key("rotten-idle"), "archived skill leaves the ledger");
    ctrl.shutdown().await.unwrap();
}

/// Headless `qioqio-harness curate` wiring: gate-gated plain run, `--dry-run`
/// zero-write, and `--force` reversible archive — offline, no controller.
#[test]
fn v070_headless_curate_command_gates_dry_run_and_force_round_trip() {
    use qioqio_cli::commands::CurateArgs;
    use qioqio_cli::wiring::curate_cmd::exec_curate_with_home;

    let dir = TestDir::new("v070_headless_curate");
    let workdir = dir.path().to_path_buf();
    write_skill(&workdir, "rotten-cli", &skill_md("rotten-cli", "Rotten", "rotten", "", "# ROTTEN\n"));
    seed_stats(&dir, &[("rotten-cli", 6, 1, 12)]);
    let stats_path = dir.qioqio_home().join(SKILL_STATS_FILE);
    let before = std::fs::read(&stats_path).unwrap();

    let args = |dry_run: bool, force: bool| CurateArgs {
        workdir: Some(workdir.clone()),
        dry_run,
        force,
        json: false,
    };
    let home = dir.qioqio_home();
    let run = |dry_run: bool, force: bool| {
        exec_curate_with_home(args(dry_run, force), Some(home.clone())).unwrap()
    };

    // --dry-run always reports and never writes (stats file byte-identical).
    let stats_before_dry = std::fs::read(&stats_path).unwrap();
    assert!(run(true, false));
    assert_eq!(std::fs::read(&stats_path).unwrap(), stats_before_dry);
    assert!(workdir.join(".agents/skills/rotten-cli/SKILL.md").is_file(), "dry-run keeps the skill");

    // A dirty book that was curated just now sits inside the 72h cooldown: a
    // plain run must skip without touching anything.
    let mut cooled = SkillStatsBook::load_or_default(&stats_path).unwrap();
    cooled.last_curated_epoch_ms = Some(now_epoch_ms());
    cooled.last_curated_at = Some(format_rfc3339_utc(now_epoch_ms()));
    cooled.last_curated_event_seq = cooled.verified_event_seq;
    cooled.save_atomic(&stats_path).unwrap();
    assert!(run(false, false));
    assert!(workdir.join(".agents/skills/rotten-cli/SKILL.md").is_file(), "cooldown skips the archive");

    // Restore the due-state ledger (dirty, no cooldown): the plain headless
    // run applies the reversible archive.
    std::fs::write(&stats_path, &before).unwrap();
    assert!(run(false, false));
    assert!(workdir.join(".agents/skills/CURATOR_REPORT.md").is_file());
    assert!(!workdir.join(".agents/skills/rotten-cli").exists(), "gate-due plain run archives");
    assert!(!stats(&dir).skills.contains_key("rotten-cli"));

    // --force bypasses the cooldown after the skill is restored again.
    let archive = workdir.join(".agents/skills/.archive");
    let mut stamped = std::fs::read_dir(&archive).unwrap().map(|e| e.unwrap().path());
    let stamp_dir = stamped.next().unwrap();
    let restored = workdir.join(".agents/skills/rotten-cli");
    std::fs::create_dir_all(&restored).unwrap();
    std::fs::rename(stamp_dir.join("rotten-cli/SKILL.md"), restored.join("SKILL.md")).unwrap();
    std::fs::write(&stats_path, &before).unwrap();
    std::fs::remove_dir_all(&archive).unwrap();
    assert!(run(false, true));
    assert!(!restored.exists(), "force archives past the cooldown");

    // Contradictory flags are rejected.
    assert!(exec_curate_with_home(args(true, true), Some(home.clone())).is_err());
}
