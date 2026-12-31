use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::infra::logging::TracingRingBuffer;
use crate::infra::service::LocalSkillInfo;
use crate::state::DesktopStore;

#[test]
fn detect_trigger_handles_all_four_prefixes_and_trailing_space_dismiss() {
    assert_eq!(detect_composer_popup_trigger(""), None);
    assert_eq!(detect_composer_popup_trigger("hello world"), None);

    // Slash only at start of input, dismissed on space
    assert_eq!(
        detect_composer_popup_trigger("/"),
        Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::SlashCommand,
            query: String::new(),
            token_range: 0..1,
        })
    );
    assert_eq!(
        detect_composer_popup_trigger("/cm"),
        Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::SlashCommand,
            query: "cm".to_owned(),
            token_range: 0..3,
        })
    );
    assert_eq!(detect_composer_popup_trigger("/compare "), None);
    assert_eq!(detect_composer_popup_trigger("inspect /etc/hosts"), None);

    // @ mentions mid-sentence, dismissed on trailing space, ignores email addresses
    assert_eq!(
        detect_composer_popup_trigger("review @sh"),
        Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::MentionFile,
            query: "sh".to_owned(),
            token_range: 7..10,
        })
    );
    assert_eq!(detect_composer_popup_trigger("review @sh "), None);
    assert_eq!(detect_composer_popup_trigger("send to alice@example.com"), None);

    // $ skills and # refs after newline or space
    assert_eq!(
        detect_composer_popup_trigger("line1\n$sca"),
        Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::Skill,
            query: "sca".to_owned(),
            token_range: 6..10,
        })
    );
    assert_eq!(
        detect_composer_popup_trigger("compare #a1b2"),
        Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::PullRequest,
            query: "a1b2".to_owned(),
            token_range: 8..13,
        })
    );
}

#[test]
fn fuzzy_match_scores_boundaries_and_consecutive_runs_optimally() {
    // Subsequence across path segments
    let m = fuzzy_match_scored("crates/desktop/src/ui/shell.rs", "csrs").expect("should match");
    assert!(!m.ranges.is_empty());
    for r in &m.ranges {
        assert!("crates/desktop/src/ui/shell.rs".is_char_boundary(r.start));
        assert!("crates/desktop/src/ui/shell.rs".is_char_boundary(r.end));
    }

    // Optimal alignment picks `pop` inside `popups.rs` rather than scattered letters in `desktop`/`composer`
    let path = "crates/desktop/src/ui/composer/popups.rs";
    let pop = fuzzy_match_scored(path, "pop").expect("should match pop");
    let pop_start = path.find("popups").unwrap();
    assert_eq!(pop.ranges, vec![pop_start..(pop_start + 3)]);

    // Prefix / exact match beats scattered subsequence
    let compact = fuzzy_match_scored("compact", "cmp").expect("compact");
    let compare = fuzzy_match_scored("compare", "cmp").expect("compare");
    let commit = fuzzy_match_scored("commit", "cmp");
    assert!(commit.is_none());
    assert!(compact.score > 0 && compare.score > 0);

    let exact_act = fuzzy_match_scored("act", "act").expect("exact");
    let compact_act = fuzzy_match_scored("compact", "act").expect("suffix");
    assert!(exact_act.score > compact_act.score);

    // UTF-8 / CJK safety
    let zh = "压缩当前对话上下文窗口占用";
    let zh_m = fuzzy_match_scored(zh, "压缩窗口").expect("cjk fuzzy");
    assert_eq!(zh_m.ranges.len(), 2);
    assert_eq!(&zh[zh_m.ranges[0].clone()], "压缩");
    assert_eq!(&zh[zh_m.ranges[1].clone()], "窗口");
}

#[test]
fn build_popup_items_ranks_basename_and_marks_slash_args() {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut store = DesktopStore::bootstrap(
        rt,
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.sqlite"),
        true,
        TracingRingBuffer::new(),
    );
    store.assets.global_dir_override = Some(tmp.path().join("empty_global_assets"));
    store.assets.project_dir_override = Some(tmp.path().join("empty_project_assets"));
    store.assets.session_dir_override = Some(tmp.path().join("empty_session_assets"));
    // Isolate slash catalog count from host-installed skills under ~/.claude/skills or ~/.agents/skills.
    store.local_skills.clear();
    store.workspace_files = vec![
        "crates/shell_utils/src/helper.rs".to_owned(),
        "crates/desktop/src/ui/shell.rs".to_owned(),
        "crates/desktop/src/ui/composer/popups.rs".to_owned(),
    ];

    // `@shell` ranks `shell.rs` first via basename boost and splits dir vs basename
    let files = build_popup_items(&store, ComposerPopupKind::MentionFile, "shell", Locale::ZhCn);
    assert_eq!(files.total_available, 3);
    assert_eq!(files.items[0].id, "mf-crates/desktop/src/ui/shell.rs");
    assert_eq!(files.items[0].primary, "shell.rs");
    assert_eq!(
        files.items[0].secondary.as_deref(),
        Some("crates/desktop/src/ui/")
    );
    assert_eq!(files.items[0].primary_highlights, vec![0..5]);

    // Cross-directory query highlights both directory and basename
    let cross = build_popup_items(&store, ComposerPopupKind::MentionFile, "uish", Locale::ZhCn);
    assert_eq!(cross.items[0].id, "mf-crates/desktop/src/ui/shell.rs");
    assert!(!cross.items[0].secondary_highlights.is_empty());
    assert!(!cross.items[0].primary_highlights.is_empty());

    // Slash commands: `/cm` matches compare, compact, commit and distinguishes arg-taking vs instant
    let cmds = build_popup_items(&store, ComposerPopupKind::SlashCommand, "cm", Locale::ZhCn);
    assert_eq!(cmds.total_available, 28);
    let ids: Vec<&str> = cmds.items.iter().map(|i| i.id.as_str()).collect();
    assert!(ids.contains(&"sc-/compare"));
    assert!(ids.contains(&"sc-/compact"));
    assert!(ids.contains(&"sc-/commit"));
    let bb_hits = build_popup_items(&store, ComposerPopupKind::SlashCommand, "bb", Locale::ZhCn);
    assert!(bb_hits.items.iter().any(|i| i.id == "sc-/bb"));
    for command in ["mode", "context", "scenario", "quick-research", "deep-research", "research-off"] {
        let hits = build_popup_items(&store, ComposerPopupKind::SlashCommand, command, Locale::ZhCn);
        assert!(hits.items.iter().any(|item| item.primary == format!("/{command}")));
    }

    for q in ["spawn", "subagent", "子代理"] {
        let hits = build_popup_items(&store, ComposerPopupKind::SlashCommand, q, Locale::ZhCn);
        assert!(hits.items.iter().all(|i| i.id != "sc-/spawn"));
    }

    let compare_item = cmds.items.iter().find(|i| i.id == "sc-/compare").unwrap();
    assert!(matches!(
        compare_item.commit,
        ComposerPopupCommit::SlashCommand { needs_arg: true, .. }
    ));
    let compact_item = cmds.items.iter().find(|i| i.id == "sc-/compact").unwrap();
    assert!(matches!(
        compact_item.commit,
        ComposerPopupCommit::SlashCommand {
            needs_arg: false,
            ..
        }
    ));

    // Skills fuzzy match
    store.local_skills = vec![LocalSkillInfo {
        name: "smart-contract-audit".to_owned(),
        description: "Audit Solidity contracts".to_owned(),
        path: PathBuf::from("skills/smart-contract-audit/SKILL.md"),
        source_label: "workspace".to_owned(),
    }];
    let skills = build_popup_items(&store, ComposerPopupKind::Skill, "sca", Locale::ZhCn);
    assert_eq!(skills.items.len(), 1);
    assert_eq!(skills.items[0].id, "sk-smart-contract-audit");
    assert_eq!(skills.items[0].badge.as_deref(), Some("workspace"));
    assert_eq!(skills.items[0].primary_highlights.len(), 3);
}

#[test]
fn strip_active_trigger_token_preserves_surrounding_prompt_text() {
    let cur = "请帮我检查 @crates/des";
    let trig = detect_composer_popup_trigger(cur).expect("trigger");
    let stripped = strip_active_trigger_token(cur, Some(&trig.token_range), '@');
    assert_eq!(stripped, "请帮我检查 ");
}

#[test]
fn room_at_mentions_group_members_first_and_keep_single_agent_invariance() {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut store = DesktopStore::bootstrap(
        rt,
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.sqlite"),
        true,
        TracingRingBuffer::new(),
    );
    store.assets.global_dir_override = Some(tmp.path().join("empty_global_assets"));
    store.assets.project_dir_override = Some(tmp.path().join("empty_project_assets"));
    store.assets.session_dir_override = Some(tmp.path().join("empty_session_assets"));
    // Isolate slash catalog count from host-installed skills under ~/.claude/skills or ~/.agents/skills.
    store.local_skills.clear();
    store.workspace_files = vec![
        "src/coder.rs".to_owned(),
        "src/reviewer.rs".to_owned(),
        "src/main.rs".to_owned(),
    ];

    // Single-agent thread: zero room member items; legacy file ordering preserved 100%.
    let single_tid = store.create_thread(None, Some("Single Agent".to_owned()));
    store.select_thread(&single_tid);
    let single_at = build_popup_items(&store, ComposerPopupKind::MentionFile, "", Locale::EnUs);
    assert_eq!(single_at.total_available, 3);
    assert!(single_at.items.iter().all(|i| !i.is_room_member));
    assert_eq!(single_at.items[0].id, "mf-src/coder.rs");

    // Multi-agent Room thread: Room Members (`@all` + `@handle`) grouped FIRST above files.
    let room_tid = store.create_thread(None, Some("Room Thread".to_owned()));
    store.select_thread(&room_tid);
    store
        .apply_team_preset(&room_tid, "dev-squad")
        .expect("apply dev-squad preset");

    let empty_q = build_popup_items(&store, ComposerPopupKind::MentionFile, "", Locale::EnUs);
    // 1 (@all) + 3 (lead, coder, reviewer) + 3 files = 7
    assert_eq!(empty_q.total_available, 7);
    assert_eq!(empty_q.items[0].id, "rm-all");
    assert!(empty_q.items[0].is_room_member);
    assert_eq!(empty_q.items[1].primary, "@lead");
    assert_eq!(empty_q.items[2].primary, "@coder");
    assert_eq!(empty_q.items[3].primary, "@reviewer");
    assert!(empty_q.items[0..4].iter().all(|i| i.is_room_member));
    assert!(empty_q.items[4..].iter().all(|i| !i.is_room_member));

    // Unified fuzzy query (`cod`) ranks `@coder` FIRST and groups all matched Room Members
    // strictly above matching workspace files (`src/coder.rs`).
    let fuzzy_q = build_popup_items(&store, ComposerPopupKind::MentionFile, "cod", Locale::EnUs);
    assert_eq!(fuzzy_q.items[0].primary, "@coder");
    assert!(fuzzy_q.items[0].is_room_member);
    assert_eq!(
        fuzzy_q.items[0].commit,
        ComposerPopupCommit::InsertRoomMention {
            mention: "@coder".to_owned(),
        }
    );
    let first_file_idx = fuzzy_q
        .items
        .iter()
        .position(|i| !i.is_room_member)
        .expect("matching workspace file");
    assert!(first_file_idx >= 1);
    assert!(fuzzy_q.items[..first_file_idx].iter().all(|i| i.is_room_member));
    assert!(fuzzy_q.items[first_file_idx..].iter().all(|i| !i.is_room_member));
    assert_eq!(fuzzy_q.items[first_file_idx].id, "mf-src/coder.rs");

    // Token replacement preserves surrounding prompt text cleanly.
    let draft = "Please ask @cod";
    let trig = detect_composer_popup_trigger(draft).expect("trigger");
    let replaced =
        replace_active_trigger_token(draft, Some(&trig.token_range), '@', "@coder ");
    assert_eq!(replaced, "Please ask @coder ");
}
