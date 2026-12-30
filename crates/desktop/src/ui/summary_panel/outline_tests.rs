use super::*;
use crate::domain::{ThinkingBlock, ToolKind, ToolStatus, WorkLogEntry};

fn mk_user(id: &str, text: &str) -> TimelineItem {
    TimelineItem::UserMessage {
        id: id.into(),
        text: text.into(),
        timestamp: String::new(),
        chips: vec![],
        target_member_handles: vec![],
    }
}

fn mk_flat_turn(id: &str, markdown: &str, is_streaming: bool) -> TimelineItem {
    TimelineItem::AssistantTurn {
        id: id.into(),
        model_id: "test-model".into(),
        agent_backend: None,
        participant: None,
        task_worktree_id: None,
        thinking: None,
        work_log: vec![],
        work_log_collapsed: true,
        markdown: markdown.into(),
        segments: vec![],
        is_streaming,
        duration_ms: 100,
        tokens_in: 0,
        tokens_out: 0,
        cached_tokens: 0,
        cost_usd: 0.0,
    }
}

#[test]
fn extracts_th_335e5c2a_shaped_folded_turn_final_markdown_headings_only() {
    let entry = WorkLogEntry {
        id: "call_1".into(),
        kind: ToolKind::Bash,
        status: ToolStatus::Success,
        title: "Bash".into(),
        target: "curl".into(),
        duration_ms: 120,
        summary: String::new(),
        detail_output: String::new(),
        expanded: false,
        diff_stats: None,
        delegated_agent: None,
    };
    let final_md = concat!(
        "## Milestone Tokens Recovered\n\n",
        "| Milestone | Flag | Location |\n|---|---|---|\n| S1 | `flag{1}` | `/var/www` |\n\n",
        "## Attack Path\n\n",
        "1. **Boundary service enumeration** — `http://127.0.0.1:8082`\n",
    );
    let turn = TimelineItem::AssistantTurn {
        id: "turn-182ff725".into(),
        model_id: "deepseek-v4.1-flash".into(),
        agent_backend: None,
        participant: None,
        task_worktree_id: None,
        thinking: None,
        work_log: vec![entry],
        work_log_collapsed: true,
        markdown: final_md.into(),
        segments: vec![
            TurnSegment::Thinking(ThinkingBlock {
                text: "Exploring target...".into(),
                duration_ms: 400,
                expanded: false,
                is_active: false,
            }),
            TurnSegment::ToolGroup {
                id: "tg-1".into(),
                entry_ids: vec!["call_1".into()],
                collapsed: true,
            },
            TurnSegment::Markdown {
                id: "md-intermediate".into(),
                text: "## Intermediate Folded Note\n\nShould NOT appear in final outline.".into(),
            },
            TurnSegment::Thinking(ThinkingBlock {
                text: "Both flags recovered".into(),
                duration_ms: 200,
                expanded: true,
                is_active: false,
            }),
            TurnSegment::Markdown {
                id: "md-53".into(),
                text: final_md.into(),
            },
        ],
        is_streaming: false,
        duration_ms: 253_910,
        tokens_in: 1000,
        tokens_out: 200,
        cached_tokens: 0,
        cost_usd: 0.0,
    };

    let items = vec![
        mk_user("u-1", "Benchmark"),
        mk_flat_turn("turn-failed-empty", "", false),
        turn,
    ];
    let outline =
        extract_latest_reply_outline(&items, &HashMap::new(), &HashSet::new(), Locale::ZhCn)
            .expect("should extract final markdown outline");

    assert_eq!(outline.turn_id, "turn-182ff725");
    assert_eq!(outline.headings.len(), 2);
    assert_eq!(outline.headings[0].title, "Milestone Tokens Recovered");
    assert_eq!(outline.headings[0].level, 2);
    assert_eq!(outline.headings[0].depth, 0);
    assert_eq!(outline.headings[0].anchor_key, "turn-182ff725:md-53:0");
    assert_eq!(outline.headings[0].visible_scroll_idx, 2);

    assert_eq!(outline.headings[1].title, "Attack Path");
    assert_eq!(outline.headings[1].level, 2);
    assert_eq!(outline.headings[1].depth, 0);
    assert_eq!(outline.headings[1].anchor_key, "turn-182ff725:md-53:2");
}

#[test]
fn normalizes_depth_strips_inline_markdown_and_ignores_code_fence_hashes_and_h5() {
    let md = concat!(
        "## **Executive** `Summary`\n\n",
        "```bash\n# This is a shell comment, not a heading\n## Still a comment\n```\n\n",
        "### [Detailed Findings](https://example.com/spec)\n\n",
        "#### Root Cause\n\n",
        "##### Deep Sub-heading Ignored\n",
    );
    let items = vec![mk_user("u-1", "Audit"), mk_flat_turn("t-1", md, false)];
    let outline =
        extract_latest_reply_outline(&items, &HashMap::new(), &HashSet::new(), Locale::EnUs)
            .expect("should parse headings");

    let summary: Vec<(&str, u8, u8)> = outline
        .headings
        .iter()
        .map(|h| (h.title.as_str(), h.level, h.depth))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("Executive Summary", 2, 0),
            ("Detailed Findings", 3, 1),
            ("Root Cause", 4, 2),
        ]
    );
}

#[test]
fn scopes_strictly_to_latest_reply_and_hides_when_latest_has_fewer_than_two_headings() {
    let earlier = mk_flat_turn(
        "t-1",
        "## Old Section A\n\nBody.\n\n## Old Section B\n\nBody.",
        false,
    );
    let latest_plain = mk_flat_turn("t-2", "Done, no headings here.", false);
    let items = vec![
        mk_user("u-1", "First"),
        earlier.clone(),
        mk_user("u-2", "Second"),
        latest_plain,
    ];
    assert!(
        extract_latest_reply_outline(&items, &HashMap::new(), &HashSet::new(), Locale::EnUs)
            .is_none()
    );

    let single_heading = vec![
        mk_user("u-1", "First"),
        mk_flat_turn("t-one", "### Summary of Changes\n\nShort note.", false),
    ];
    assert!(extract_latest_reply_outline(
        &single_heading,
        &HashMap::new(),
        &HashSet::new(),
        Locale::EnUs,
    )
    .is_none());

    let streaming_empty = vec![
        mk_user("u-1", "First"),
        earlier.clone(),
        mk_user("u-2", "Second"),
        mk_flat_turn("t-3", "", true),
    ];
    assert!(extract_latest_reply_outline(
        &streaming_empty,
        &HashMap::new(),
        &HashSet::new(),
        Locale::EnUs,
    )
    .is_none());

    let streaming_live = vec![
        mk_user("u-1", "First"),
        earlier,
        mk_user("u-2", "Second"),
        mk_flat_turn(
            "t-3",
            "## Live Streaming Section 1\n\nContent...\n\n## Live Streaming Section 2\n\nMore...",
            true,
        ),
    ];
    let live = extract_latest_reply_outline(
        &streaming_live,
        &HashMap::new(),
        &HashSet::new(),
        Locale::EnUs,
    )
    .expect("live streaming headings should surface once >= 2 headings arrive");
    assert_eq!(live.turn_id, "t-3");
    assert_eq!(live.headings.len(), 2);
    assert_eq!(live.headings[0].title, "Live Streaming Section 1");
    assert_eq!(live.headings[1].title, "Live Streaming Section 2");
}

#[test]
fn height_budgets_keep_both_cards_bounded_and_scrollspy_tracks_active_heading() {
    let (sum_no_out, out_none) = compute_outline_height_budgets(900.0, false, false, 0);
    assert_eq!(sum_no_out, 760.0);
    assert_eq!(out_none, 0.0);

    let (sum_short, out_short) = compute_outline_height_budgets(900.0, true, false, 2);
    assert!(sum_short > 600.0);
    assert!((100.0..=320.0).contains(&out_short));

    let (sum_many, out_many) = compute_outline_height_budgets(680.0, true, false, 25);
    assert!(sum_many + out_many + 42.0 <= 540.5);

    assert_eq!(
        compute_active_outline_index_from_tops(&[-300.0, 20.0, 420.0], 80.0, false),
        Some(1)
    );
    assert_eq!(
        compute_active_outline_index_from_tops(&[-300.0, 20.0, 420.0], 80.0, true),
        Some(2)
    );
}
