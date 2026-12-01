//! Red-team regression suite: hostile Unicode / extreme terminal widths must never
//! panic the `ui_iocraft` inline renderer or the `ComposerCore` state machine.

use qioqio_cli::ui_core::{
    ApprovalPrompt, ApprovalTier, ComposerCore, DiffHunk, DiffLine, DiffLineKind, NoticeLevel,
    SandboxBadge, SemanticBlock, ToolCallStatus, TurnPhase, UiViewSnapshot,
};
use qioqio_cli::ui_iocraft::approval_view::{ApprovalCardState, render_approval_card};
use qioqio_cli::ui_iocraft::blocks::{
    ActiveToolEntry, LiveStreamView, render_live_stream_element, render_semantic_block,
};
use qioqio_cli::ui_iocraft::composer_view::render_composer_element;
use qioqio_cli::ui_iocraft::hud::render_hud_bar;
use qioqio_cli::ui_iocraft::theme::{
    render_element_to_ansi, render_element_to_plain, sanitize_terminal_text,
};

const FAMILY: &str = "👨‍👩‍👧‍👦";
const CJK: &str = "中文测试全角字符ＡＢＣ１２３，。！？";
const GRAPHEME_CLUSTER: &str =
    "🇨🇳🇺🇸❤️e\u{301}\u{308}\u{1112}\u{1161}\u{11ab}ภาษาไทยक़्षि\u{200d}\u{fe0f}";
const CONTROL: &str = "a\0b\x07c\x1b[31md\x7fe\u{85}f\u{2028}g\u{2029}h\u{202e}i\tk";

const WIDTHS: &[usize] = &[1, 2, 5, 10, 20, 40, 80, 120];

fn hostile() -> String {
    format!("{FAMILY}|{CJK}|{GRAPHEME_CLUSTER}|{CONTROL}")
}

#[test]
fn sanitize_strips_control_and_ansi_without_corrupting_utf8() {
    let clean = sanitize_terminal_text(&hostile());
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\0'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\u{202e}'));
    assert!(clean.contains("中文测试"));
    assert!(clean.contains(FAMILY));
}

#[test]
fn semantic_blocks_survive_hostile_unicode_across_extreme_widths() {
    let h = hostile();
    let blocks = vec![
        SemanticBlock::UserPromptBlock {
            display_text: format!("{h}\nsecond {CJK}"),
            pasted_summaries: vec!["[Pasted text #1 · 52 lines]".to_owned()],
        },
        SemanticBlock::ThinkingBlock {
            content: h.clone(),
            elapsed_ms: Some(3_100),
            collapsed_by_default: false,
        },
        SemanticBlock::ToolCallBlock {
            call_id: "c1".to_owned(),
            tool_name: "bash_pty".to_owned(),
            concise_title: format!("Bash {h}"),
            status: ToolCallStatus::Error,
            elapsed_ms: Some(420),
            preview_lines: vec![h.clone(); 10],
            hidden_line_count: 25,
            is_error: true,
        },
        SemanticBlock::FileDiffBlock {
            file_path: format!("src/{CJK}.rs"),
            additions: 1,
            deletions: 1,
            hunks: vec![DiffHunk {
                header: "@@ -1,1 +1,1 @@".to_owned(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        text: h.clone(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: format!("let x = \"{CJK}\";"),
                    },
                ],
            }],
        },
        SemanticBlock::AssistantMarkdownBlock {
            markdown_raw: format!("# {h}\n\n- item `{CJK}`\n\n```rust\nfn f() {{ /* {CJK} */ }}\n```\n"),
        },
        SemanticBlock::SystemNoticeBlock {
            level: NoticeLevel::Warn,
            message: h,
        },
    ];

    for w in WIDTHS {
        for block in &blocks {
            let mut el = render_semantic_block(block, *w, false);
            let plain = render_element_to_plain(&mut el, *w);
            assert!(!plain.contains('\u{FFFD}'), "split UTF-8 at width {w}: {plain}");
            let mut el2 = render_semantic_block(block, *w, true);
            let _ = render_element_to_ansi(&mut el2, *w);
        }
    }
}

#[test]
fn live_stream_composer_approval_and_hud_survive_hostile_unicode_and_narrow_widths() {
    let h = hostile();
    let live = LiveStreamView {
        turn_phase: TurnPhase::Thinking,
        spinner_tick: 7,
        thinking_elapsed_ms: 2400,
        thinking_text: format!("{h}\nline 2 {CJK}"),
        streaming_markdown: format!("## {CJK}\n{h}"),
        active_tools: vec![ActiveToolEntry {
            call_id: "t1".to_owned(),
            tool_name: "read".to_owned(),
            concise_title: format!("Read {CJK}"),
        }],
        last_tool_block: None,
        expand_last_tool: false,
        ..LiveStreamView::default()
    };
    let mut composer = ComposerCore::new();
    composer.insert_str(&h);
    composer.insert_char('/');

    let card = ApprovalCardState::new(ApprovalPrompt {
        id: 1,
        tier: ApprovalTier::HighRisk,
        tool_name: "bash_pty".to_owned(),
        target: h.clone(),
        reason: h.clone(),
        session_scope_label: "bash_pty".to_owned(),
    });
    let snap = UiViewSnapshot {
        model_id: format!("provider/{CJK}"),
        reasoning_effort: Some("high".to_owned()),
        context_usage_pct: Some(88.5),
        sandbox_badge: SandboxBadge::Strict,
        sandbox_backend: Some("os".to_owned()),
        ..UiViewSnapshot::default()
    };

    for w in WIDTHS {
        let mut live_el = render_live_stream_element(&live, *w);
        assert!(!render_element_to_plain(&mut live_el, *w).contains('\u{FFFD}'));
        let mut comp_el = render_composer_element(&composer, *w, Some(&h), true);
        assert!(!render_element_to_plain(&mut comp_el, *w).contains('\u{FFFD}'));
        let mut app_el = render_approval_card(&card, *w);
        assert!(!render_element_to_plain(&mut app_el, *w).contains('\u{FFFD}'));
        let mut hud_el = render_hud_bar(&snap, *w);
        assert!(!render_element_to_plain(&mut hud_el, *w).contains('\u{FFFD}'));
    }
}
