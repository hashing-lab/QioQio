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
    assert_eq!(cmds.total_available, 24);
    let ids: Vec<&str> = cmds.items.iter().map(|i| i.id.as_str()).collect();
    assert!(ids.contains(&"sc-/compare"));
    assert!(ids.contains(&"sc-/compact"));
    assert!(ids.contains(&"sc-/commit"));
    let bb_hits = build_popup_items(&store, ComposerPopupKind::SlashCommand, "bb", Locale::ZhCn);
    assert!(bb_hits.items.iter().any(|i| i.id == "sc-/bb"));
    for command in ["mode", "context", "scenario"] {
        let hits = build_popup_items(&store, ComposerPopupKind::SlashCommand, command, Locale::ZhCn);
        assert!(hits.items.iter().any(|item| item.primary == format!("/{command}")));
    }

    // `/spawn`, `/subagent`, and `/子代理` all surface `/spawn` with `<task>` arg hint (`needs_arg = true`)
    for q in ["spawn", "subagent", "子代理"] {
        let spawn_hits =
            build_popup_items(&store, ComposerPopupKind::SlashCommand, q, Locale::ZhCn);
        let spawn_item = spawn_hits
            .items
            .iter()
            .find(|i| i.id == "sc-/spawn")
            .unwrap_or_else(|| panic!("query '{q}' must match sc-/spawn"));
        assert_eq!(spawn_item.secondary.as_deref(), Some("<task>"));
        assert!(matches!(
            spawn_item.commit,
            ComposerPopupCommit::SlashCommand {
                needs_arg: true,
                ..
            }
        ));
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
