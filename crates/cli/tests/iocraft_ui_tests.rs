//! Offline `iocraft` component snapshot & state-machine tests (no physical TTY needed).
//!
//! Covers:
//! 1. Pure copy-safe fenced Rust code blocks (`syntect` ANSI highlighting + zero
//!    left-border characters) & structured red/green `FileDiffBlock` rendering.
//! 2. Tool-call summary dot (`●`) + 6-line preview + `+N lines` folding and
//!    `ComposerCore` bracketed paste capsule pill rendering.
//! 3. Tiered HITL approval card focus & 2-stage confirmation state machine
//!    (`Standard` 1x Enter -> AllowOnce; `HighRisk` 1x Enter -> Deny, Allow ->
//!    Stage 2 Cancel -> Deny, Stage 2 Confirm -> Allow).
//! 4. Zero `ratatui` dependency residual scan across `Cargo.toml` and `crates/`.
//! 5. Live streaming region, floating `/` & `@` popups, and elastic single-line HUD.

use std::path::PathBuf;
use std::sync::Arc;

use iocraft::prelude::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, TerminalEvent};
use qioqio_cli::ui_core::{
    ApprovalDecision, ApprovalPrompt, ApprovalTier, ComposerCore, DiffHunk, DiffLine, DiffLineKind,
    FileCompleter, SandboxBadge, SemanticBlock, TokenBudgetStatus, ToolCallStatus, TurnPhase,
    UiViewSnapshot, truncate_preview,
};
use qioqio_cli::ui_iocraft::approval_view::{
    ApprovalCardState, ApprovalStage, render_approval_card,
};
use qioqio_cli::ui_iocraft::blocks::{
    ActiveToolEntry, LiveStreamView, TOOL_PREVIEW_VISIBLE_LINES, render_live_stream_element,
    render_semantic_block,
};
use qioqio_cli::ui_iocraft::composer_view::{
    ComposerKeyOutcome, handle_composer_terminal_event, render_composer_element,
};
use qioqio_cli::ui_iocraft::hud::render_hud_bar;
use qioqio_cli::ui_iocraft::theme::{render_element_to_ansi, render_element_to_plain};

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(KeyEventKind::Press, code)
}

fn press_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    let mut ev = KeyEvent::new(KeyEventKind::Press, code);
    ev.modifiers = modifiers;
    ev
}

// ============================================================================
// Test 1: Pure copy-safe Rust code block + syntect highlighting + FileDiffBlock
// ============================================================================

#[test]
fn test_1_markdown_rust_code_block_copy_clean_and_file_diff_renders() {
    let md_block = SemanticBlock::AssistantMarkdownBlock {
        markdown_raw: "\
# Summary

Here is the updated `fn verify_sig` helper:

```rust
pub fn verify_sig(msg: &[u8]) -> bool {
    let ok = !msg.is_empty();
    ok
}
```
"
        .to_owned(),
    };

    let mut el_plain = render_semantic_block(&md_block, 100, false);
    let plain = render_element_to_plain(&mut el_plain, 100);
    assert!(!plain.trim().is_empty(), "rendered markdown must be non-empty");
    assert!(plain.contains("rust"), "language badge missing:\n{plain}");
    assert!(
        plain.contains("pub fn verify_sig(msg: &[u8]) -> bool {"),
        "rust signature missing:\n{plain}"
    );

    // Every source code line must be 100% free of box borders or left-bar glyphs
    // so drag-select copy yields directly compilable Rust source!
    let forbidden_copy_glyphs = ['▎', '│', '┌', '┐', '└', '┘', '╭', '╮', '╰', '╯', '║'];
    for line in plain.lines() {
        if line.contains("pub fn verify_sig")
            || line.contains("let ok = !msg.is_empty();")
            || line.trim() == "ok"
        {
            for g in forbidden_copy_glyphs {
                assert!(
                    !line.contains(g),
                    "code line must not contain copy-polluting glyph {g:?}: {line:?}"
                );
            }
        }
    }

    // ANSI output must carry real syntect RGB escape codes (`\x1b[38;2;...`).
    let mut el_ansi = render_semantic_block(&md_block, 100, false);
    let ansi = render_element_to_ansi(&mut el_ansi, 100);
    assert!(
        ansi.contains("\x1b[38;2;"),
        "expected syntect 24-bit syntax highlight SGR codes in ANSI output:\n{ansi:?}"
    );

    // Structured FileDiffBlock rendering with additions/deletions + red/green lines.
    let diff_block = SemanticBlock::FileDiffBlock {
        file_path: "crates/llm/src/lib.rs".to_owned(),
        additions: 2,
        deletions: 1,
        hunks: vec![DiffHunk {
            header: "@@ -10,3 +10,4 @@".to_owned(),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    text: "fn connect() {".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Removed,
                    text: "    let retries = 1;".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "    let retries = 3;".to_owned(),
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "    tracing::debug!(retries);".to_owned(),
                },
            ],
        }],
    };
    let mut diff_plain_el = render_semantic_block(&diff_block, 100, false);
    let diff_plain = render_element_to_plain(&mut diff_plain_el, 100);
    assert!(diff_plain.contains("crates/llm/src/lib.rs"), "{diff_plain}");
    assert!(diff_plain.contains("+2") && diff_plain.contains("-1"), "{diff_plain}");
    assert!(diff_plain.contains("-     let retries = 1;"), "{diff_plain}");
    assert!(diff_plain.contains("+     let retries = 3;"), "{diff_plain}");

    let mut diff_ansi_el = render_semantic_block(&diff_block, 100, false);
    let diff_ansi = render_element_to_ansi(&mut diff_ansi_el, 100);
    assert!(
        diff_ansi.contains("\x1b[48;2;"),
        "expected soft red/green background tint ANSI codes in diff:\n{diff_ansi:?}"
    );
}

// ============================================================================
// Test 2: Tool-call 50-line folding (`●` + `+N lines`) & paste capsule rendering
// ============================================================================

#[test]
fn test_2_tool_call_50_lines_folds_cleanly_and_composer_renders_paste_capsule() {
    let fifty_lines = (1..=50)
        .map(|i| format!("cargo test line {i:02}: ok"))
        .collect::<Vec<_>>()
        .join("\n");
    let (preview_lines, hidden_line_count) = truncate_preview(&fifty_lines);
    let tool_block = SemanticBlock::ToolCallBlock {
        call_id: "call_50".to_owned(),
        tool_name: "read".to_owned(),
        concise_title: "Read crates/llm/src/lib.rs".to_owned(),
        status: ToolCallStatus::Success,
        elapsed_ms: Some(145),
        preview_lines,
        hidden_line_count,
        is_error: false,
    };

    let mut el = render_semantic_block(&tool_block, 100, false);
    let plain = render_element_to_plain(&mut el, 100);

    // Summary line with `● Read(crates/llm/src/lib.rs)` and elapsed duration.
    assert!(
        plain.contains("● Read(crates/llm/src/lib.rs)"),
        "expected ● summary header:\n{plain}"
    );
    assert!(plain.contains("145ms"), "expected duration:\n{plain}");

    // At most TOOL_PREVIEW_VISIBLE_LINES (6) preview lines + folded `+44 lines` hint.
    assert!(plain.contains("cargo test line 01: ok"), "{plain}");
    assert!(plain.contains("cargo test line 06: ok"), "{plain}");
    assert!(
        !plain.contains("cargo test line 07: ok"),
        "line 7 must be folded behind +N lines:\n{plain}"
    );
    let expected_hidden = 50 - TOOL_PREVIEW_VISIBLE_LINES;
    assert!(
        plain.contains(&format!("+{expected_hidden} lines")),
        "expected +{expected_hidden} lines fold hint:\n{plain}"
    );

    // Bracketed paste into ComposerCore folds into a pill capsule and renders cleanly.
    let mut composer = ComposerCore::new();
    composer.insert_str("Fix this error: ");
    let outcome = handle_composer_terminal_event(
        &mut composer,
        &TerminalEvent::BracketedPaste(fifty_lines),
        false,
    );
    let label = match outcome {
        ComposerKeyOutcome::PasteFolded { label, .. } => label,
        other => panic!("expected PasteFolded, got {other:?}"),
    };
    assert!(label.contains("50 lines"), "unexpected pill label: {label}");

    let mut comp_el = render_composer_element(&composer, 100, None, false);
    let comp_plain = render_element_to_plain(&mut comp_el, 100);
    assert!(comp_plain.contains("❯ "), "missing prompt chevron:\n{comp_plain}");
    assert!(
        comp_plain.contains(&label),
        "composer must display folded paste capsule {label:?}:\n{comp_plain}"
    );
    // Must not dump raw 50-line payload into the composer box.
    assert!(
        !comp_plain.contains("cargo test line 25: ok"),
        "raw paste payload must not flood composer:\n{comp_plain}"
    );
}

// ============================================================================
// Test 3: Tiered HITL approval focus & 2-stage HighRisk confirmation state machine
// ============================================================================

#[test]
fn test_3_tiered_approval_focus_and_high_risk_two_stage_confirm() {
    // 3a. Standard tier: default focus = AllowOnce -> single Enter produces AllowOnce.
    let std_prompt = ApprovalPrompt {
        id: 1,
        tier: ApprovalTier::Standard,
        tool_name: "write".to_owned(),
        target: "src/config.rs".to_owned(),
        reason: "write outside default workspace".to_owned(),
        session_scope_label: "write for the rest of this session".to_owned(),
    };
    let mut std_card = ApprovalCardState::new(std_prompt);
    let mut std_el = render_approval_card(&std_card, 96);
    let std_rendered = render_element_to_plain(&mut std_el, 96);
    assert!(std_rendered.contains("src/config.rs"), "{std_rendered}");
    assert!(std_rendered.contains("Allow once"), "{std_rendered}");
    assert_eq!(
        std_card.handle_key(&press(KeyCode::Enter)),
        Some(ApprovalDecision::AllowOnce),
        "Standard tier single Enter must immediately AllowOnce"
    );

    // 3b. HighRisk tier: default focus = Deny -> single blind Enter produces Deny.
    let hr_prompt = ApprovalPrompt {
        id: 2,
        tier: ApprovalTier::HighRisk,
        tool_name: "bash_pty".to_owned(),
        target: "rm -rf /important".to_owned(),
        reason: "destructive recursive deletion".to_owned(),
        session_scope_label: "bash_pty for the rest of this session".to_owned(),
    };
    let mut hr_blind = ApprovalCardState::new(hr_prompt.clone());
    let mut hr_el = render_approval_card(&hr_blind, 96);
    let hr_rendered = render_element_to_plain(&mut hr_el, 96);
    assert!(hr_rendered.contains("HIGH-RISK OPERATION"), "{hr_rendered}");
    assert_eq!(
        hr_blind.handle_key(&press(KeyCode::Enter)),
        Some(ApprovalDecision::Deny),
        "HighRisk tier single blind Enter must fail-closed to Deny"
    );

    // 3c. HighRisk tier: switch to AllowOnce -> enters Stage 2 -> default Enter cancels to Deny.
    let mut hr_cancel = ApprovalCardState::new(hr_prompt.clone());
    assert_eq!(hr_cancel.handle_key(&press(KeyCode::Char('1'))), None);
    assert_eq!(hr_cancel.handle_key(&press(KeyCode::Enter)), None);
    assert!(
        matches!(
            hr_cancel.stage,
            ApprovalStage::HighRiskConfirm {
                pending: ApprovalDecision::AllowOnce,
                confirm_focused: false
            }
        ),
        "selecting AllowOnce on HighRisk must enter Stage 2 with Cancel focused"
    );
    let mut stage2_el = render_approval_card(&hr_cancel, 96);
    let stage2_rendered = render_element_to_plain(&mut stage2_el, 96);
    assert!(stage2_rendered.contains("Cancel"), "{stage2_rendered}");
    assert!(stage2_rendered.contains("Confirm Allow once"), "{stage2_rendered}");
    assert_eq!(
        hr_cancel.handle_key(&press(KeyCode::Enter)),
        Some(ApprovalDecision::Deny),
        "Stage 2 default Enter on [Cancel] must still resolve to Deny"
    );

    // 3d. HighRisk tier: Stage 1 AllowSession -> Stage 2 toggle to [Confirm] -> Enter allows!
    let mut hr_confirm = ApprovalCardState::new(hr_prompt);
    assert_eq!(hr_confirm.handle_key(&press(KeyCode::Char('2'))), None);
    assert_eq!(hr_confirm.handle_key(&press(KeyCode::Enter)), None);
    assert!(matches!(
        hr_confirm.stage,
        ApprovalStage::HighRiskConfirm {
            pending: ApprovalDecision::AllowSession,
            confirm_focused: false
        }
    ));
    // Move focus to [Confirm Allow for session] and press Enter.
    assert_eq!(hr_confirm.handle_key(&press(KeyCode::Right)), None);
    assert_eq!(
        hr_confirm.handle_key(&press(KeyCode::Enter)),
        Some(ApprovalDecision::AllowSession),
        "Stage 2 explicit Confirm must emit AllowSession"
    );
}

// ============================================================================
// Test 4: Zero `ratatui` dependency residual scan across workspace manifests & crates/
// ============================================================================

#[test]
fn test_4_zero_ratatui_residual_dependencies_in_workspace() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");

    // 1. Root Cargo.toml must not declare ratatui.
    let root_toml =
        std::fs::read_to_string(workspace_root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(
        !root_toml.contains("ratatui"),
        "root Cargo.toml must not contain ratatui"
    );

    // 2. Every crate Cargo.toml under crates/ must not depend on ratatui.
    let crates_dir = workspace_root.join("crates");
    for entry in std::fs::read_dir(&crates_dir).expect("read crates/") {
        let crate_path = entry.expect("dir entry").path();
        let cargo_toml = crate_path.join("Cargo.toml");
        if cargo_toml.is_file() {
            let content = std::fs::read_to_string(&cargo_toml).expect("read crate Cargo.toml");
            assert!(
                !content.contains("ratatui"),
                "{} must not depend on ratatui",
                cargo_toml.display()
            );
        }
    }

    // 3. No production `.rs` source under crates/*/src/ may import `ratatui`.
    let mut stack = vec![crates_dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let src = std::fs::read_to_string(&path).expect("read source");
                assert!(
                    !src.contains("use ratatui") && !src.contains("ratatui::"),
                    "production source {} still imports ratatui",
                    path.display()
                );
            }
        }
    }
}

// ============================================================================
// Test 5: Live stream spinner, floating `/` & `@` popup, and elastic single-line HUD
// ============================================================================

struct StubFiles(Vec<String>);

impl FileCompleter for StubFiles {
    fn list_relative_files(&self) -> Vec<String> {
        self.0.clone()
    }
}

#[test]
fn test_5_live_stream_floating_popups_and_elastic_hud() {
    // Live streaming view renders thinking pulse + spinner tool progress.
    let live = LiveStreamView {
        turn_phase: TurnPhase::Thinking,
        spinner_tick: 1,
        thinking_elapsed_ms: 2_400,
        thinking_text: "checking auth invariants\nverifying nonce".to_owned(),
        streaming_markdown: String::new(),
        active_tools: vec![ActiveToolEntry {
            call_id: "t1".to_owned(),
            tool_name: "bash_pty".to_owned(),
            concise_title: "Bash cargo test --workspace".to_owned(),
        }],
        last_tool_block: None,
        expand_last_tool: false,
        ..LiveStreamView::default()
    };
    let mut live_el = render_live_stream_element(&live, 100);
    let live_plain = render_element_to_plain(&mut live_el, 100);
    assert!(live_plain.contains("✻ Thinking... (2.4s)"), "{live_plain}");
    assert!(live_plain.contains("Bash(cargo test --workspace)"), "{live_plain}");

    // Floating `@` popup and Shift+Enter multiline composer.
    let mut composer = ComposerCore::new().with_file_completer(Arc::new(StubFiles(vec![
        "crates/cli/src/lib.rs".to_owned(),
        "crates/llm/src/lib.rs".to_owned(),
    ])));
    composer.insert_str("check @llm");
    assert!(composer.popup().is_some());
    let mut pop_el = render_composer_element(&composer, 90, None, false);
    let pop_plain = render_element_to_plain(&mut pop_el, 90);
    assert!(pop_plain.contains("crates/llm/src/lib.rs"), "{pop_plain}");

    // Tab commits `@` completion, Shift+Enter inserts newline without submitting.
    let _ = handle_composer_terminal_event(&mut composer, &TerminalEvent::Key(press(KeyCode::Tab)), false);
    assert_eq!(composer.text(), "check @crates/llm/src/lib.rs");
    let nl_out = handle_composer_terminal_event(
        &mut composer,
        &TerminalEvent::Key(press_mod(KeyCode::Enter, KeyModifiers::SHIFT)),
        false,
    );
    assert_eq!(nl_out, ComposerKeyOutcome::Handled);
    assert_eq!(composer.line_count(), 2);

    // HUD stays single-line across wide and narrow terminals.
    let snap = UiViewSnapshot {
        model_id: "claude-sonnet-4".to_owned(),
        reasoning_effort: Some("high".to_owned()),
        context_usage_pct: Some(42.0),
        token_budget_status: TokenBudgetStatus::Ok,
        sandbox_badge: SandboxBadge::Guard,
        sandbox_backend: Some("os".to_owned()),
        ..UiViewSnapshot::default()
    };
    let mut wide_hud = render_hud_bar(&snap, 110);
    let wide_txt = render_element_to_plain(&mut wide_hud, 110);
    assert!(wide_txt.contains("[claude-sonnet-4 (high)]"), "{wide_txt}");
    assert!(wide_txt.contains('█') && wide_txt.contains('░'), "{wide_txt}");
    assert!(wide_txt.contains("42%"), "{wide_txt}");
    assert!(wide_txt.contains("⏵ act"), "{wide_txt}");
    assert!(wide_txt.contains("🛡 guard(os)"), "{wide_txt}");
    assert_eq!(wide_txt.lines().count(), 1);

    let mut narrow_hud = render_hud_bar(&snap, 36);
    let narrow_txt = render_element_to_plain(&mut narrow_hud, 36);
    assert_eq!(narrow_txt.lines().count(), 1, "narrow HUD must not wrap:\n{narrow_txt}");
    assert!(narrow_txt.contains("🛡 guard"), "{narrow_txt}");
}

// ============================================================================
// Test 6: Bottom-anchored composer + upward `/` popup (max 6 rows) + /context
// ============================================================================

#[test]
fn test_6_composer_slash_popup_expands_upward_bottom_anchored_and_max_6_rows() {
    use qioqio_cli::ui_core::{
        ContextInspectorData, ContextMcpGroup, ContextSegment, ContextSegmentKind, ContextToolRank,
    };
    use qioqio_cli::ui_iocraft::composer_view::MAX_POPUP_VISIBLE;
    use qioqio_cli::ui_iocraft::render_bottom_viewport;

    let find_line = |text: &str, needle: &str| -> usize {
        text.lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("expected {needle:?} in:\n{text}"))
    };

    // Compare empty, plain char 'a', and '/' (which triggers the slash completion popup).
    let empty_composer = ComposerCore::new();
    let mut char_composer = ComposerCore::new();
    char_composer.insert_char('a');
    assert!(char_composer.popup().is_none());

    let mut slash_composer = ComposerCore::new();
    slash_composer.insert_char('/');
    let popup = slash_composer.popup().expect("typing '/' must open slash popup");
    assert!(
        popup.items.len() > MAX_POPUP_VISIBLE,
        "slash command list should exceed MAX_POPUP_VISIBLE ({MAX_POPUP_VISIBLE}) to exercise scrolling"
    );

    let mut el_empty = render_composer_element(&empty_composer, 90, None, false);
    let mut el_char = render_composer_element(&char_composer, 90, None, false);
    let mut el_slash = render_composer_element(&slash_composer, 90, None, false);

    let plain_empty = render_element_to_plain(&mut el_empty, 90);
    let plain_char = render_element_to_plain(&mut el_char, 90);
    let plain_slash = render_element_to_plain(&mut el_slash, 90);

    let row_empty = find_line(&plain_empty, "❯ ");
    let row_char = find_line(&plain_char, "❯ ");
    let row_slash = find_line(&plain_slash, "❯ ");

    // Distance from composer bottom edge stays constant so input line stays anchored at terminal bottom.
    let bottom_offset = |text: &str, row: usize| text.lines().count() - 1 - row;
    assert_eq!(
        bottom_offset(&plain_empty, row_empty),
        bottom_offset(&plain_char, row_char),
        "empty -> single-char composer input row must keep constant bottom anchor:\n{plain_empty}\n{plain_char}"
    );
    assert_eq!(
        bottom_offset(&plain_char, row_char),
        bottom_offset(&plain_slash, row_slash),
        "typing '/' must keep composer input line permanently anchored at bottom:\n{plain_char}\n{plain_slash}"
    );

    // Popup header + candidates must open STRICTLY ABOVE the composer's top hairline.
    let hairline_rows: Vec<usize> = plain_slash
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| line.contains("────").then_some(idx))
        .collect();
    assert!(hairline_rows.len() >= 2, "expected top and bottom hairlines:\n{plain_slash}");
    let top_rule_row = hairline_rows[0];
    let bottom_rule_row = hairline_rows[1];
    let drawer_header_row = find_line(&plain_slash, "Commands");
    assert!(
        drawer_header_row < top_rule_row,
        "completion popup must expand strictly above the composer top hairline:\n{plain_slash}"
    );
    assert!(
        row_slash > top_rule_row && row_slash < bottom_rule_row,
        "input line must stay between top and bottom hairlines:\n{plain_slash}"
    );

    // At most MAX_POPUP_VISIBLE (6) candidate items rendered between popup header and top hairline.
    let popup_body_lines: Vec<&str> = plain_slash
        .lines()
        .take(top_rule_row)
        .skip(drawer_header_row + 1)
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(
        popup_body_lines.len(),
        MAX_POPUP_VISIBLE,
        "popup drawer must cap visible candidates at {MAX_POPUP_VISIBLE}:\n{plain_slash}"
    );

    // Full bottom viewport order: [live] -> [approval] -> [popup above] -> [composer] -> [HUD].
    let live = LiveStreamView {
        turn_phase: TurnPhase::Thinking,
        thinking_text: "inspecting context".to_owned(),
        ..LiveStreamView::default()
    };
    let approval = ApprovalCardState::new(ApprovalPrompt {
        id: 7,
        tier: ApprovalTier::Standard,
        tool_name: "write".to_owned(),
        target: "src/main.rs".to_owned(),
        reason: "confirm write".to_owned(),
        session_scope_label: "write for session".to_owned(),
    });
    let snap = UiViewSnapshot {
        model_id: "claude-sonnet-4".to_owned(),
        sandbox_badge: SandboxBadge::Guard,
        ..UiViewSnapshot::default()
    };
    let mut vp = render_bottom_viewport(
        &live,
        Some(&approval),
        None,
        None,
        &slash_composer,
        &snap,
        None,
        100,
    );
    let vp_plain = render_element_to_plain(&mut vp, 100);
    let live_row = find_line(&vp_plain, "Thinking...");
    let approval_row = find_line(&vp_plain, "src/main.rs");
    let popup_row = find_line(&vp_plain, "Commands");
    let comp_row = find_line(&vp_plain, "❯ ");
    let hud_row = find_line(&vp_plain, "[claude-sonnet-4]");
    assert!(
        live_row < approval_row
            && approval_row < popup_row
            && popup_row < comp_row
            && comp_row < hud_row,
        "viewport vertical order violated:\n{vp_plain}"
    );

    // ContextInspectorBlock renders 5-color ANSI bar and breakdown sections cleanly.
    let ctx_data = ContextInspectorData {
        model_id: "claude-sonnet-4-5".to_owned(),
        used_tokens: 42_810,
        window_tokens: 200_000,
        used_pct: 21.405,
        output_ceiling_tokens: 64_000,
        output_ceiling_source: "adaptive".to_owned(),
        free_headroom_tokens: 157_190,
        segments: vec![
            ContextSegment { kind: ContextSegmentKind::SystemRules, label: "System & Rules".to_owned(), tokens: 4_200, pct: 2.1 },
            ContextSegment { kind: ContextSegmentKind::ToolsMcp, label: "Tools & MCP".to_owned(), tokens: 8_610, pct: 4.305 },
            ContextSegment { kind: ContextSegmentKind::SkillsBlackboard, label: "Skills & Blackboard".to_owned(), tokens: 3_000, pct: 1.5 },
            ContextSegment { kind: ContextSegmentKind::MessagesIo, label: "Messages & Tool IO".to_owned(), tokens: 27_000, pct: 13.5 },
            ContextSegment { kind: ContextSegmentKind::FreeHeadroom, label: "Free Headroom".to_owned(), tokens: 157_190, pct: 78.595 },
        ],
        static_system_prefix_tokens: 3_100,
        project_rules_tokens: 1_100,
        prefix_cache_stable: true,
        visible_tool_count: 14,
        builtin_tools_tokens: 5_400,
        mcp_tools_tokens: 3_210,
        mcp_groups: vec![ContextMcpGroup {
            server: "github".to_owned(),
            status: "connected".to_owned(),
            tool_count: 4,
            tokens: 3_210,
        }],
        top_tools: vec![ContextToolRank {
            name: "bash_pty".to_owned(),
            server: None,
            tokens: 1_200,
        }],
        skill_index_tokens: 800,
        loaded_skills_tokens: 1_400,
        loaded_skills_count: 1,
        available_skills_count: 6,
        blackboard_projection_tokens: 800,
        blackboard_facts_count: 5,
        user_assistant_tokens: 15_000,
        tool_io_tokens: 12_000,
        spill_saved_bytes: 4096,
        compaction_message_count: 12,
        compaction_message_threshold: Some(40),
        autocompact_trigger_pct: 80,
        autocompact_trigger_tokens: 160_000,
        headroom_to_autocompact_tokens: 117_190,
        compaction_target_tokens: 4_000,
    };
    let ctx_block = SemanticBlock::ContextInspectorBlock(Box::new(ctx_data));
    let mut ctx_el_plain = render_semantic_block(&ctx_block, 100, false);
    let ctx_plain = render_element_to_plain(&mut ctx_el_plain, 100);
    assert!(ctx_plain.contains("42,810 / 200,000 tokens"), "{ctx_plain}");
    assert!(ctx_plain.contains("21.4%"), "{ctx_plain}");
    assert!(ctx_plain.contains("System & Rules"), "{ctx_plain}");
    assert!(ctx_plain.contains("Tools & MCP"), "{ctx_plain}");
    assert!(ctx_plain.contains("Skills & Blackboard"), "{ctx_plain}");
    assert!(ctx_plain.contains("Messages & Tool IO"), "{ctx_plain}");
    assert!(ctx_plain.contains("Free Headroom"), "{ctx_plain}");
    assert!(ctx_plain.contains("MCP github"), "{ctx_plain}");
    assert!(ctx_plain.contains("/compact [4000]"), "{ctx_plain}");
    assert!(ctx_plain.contains('█') && ctx_plain.contains('░'), "{ctx_plain}");

    let mut ctx_el_ansi = render_semantic_block(&ctx_block, 100, false);
    let ctx_ansi = render_element_to_ansi(&mut ctx_el_ansi, 100);
    assert!(ctx_ansi.contains("\x1b[38;2;"), "expected RGB ANSI colors:\n{ctx_ansi:?}");
}

// ============================================================================
// Test 7: Customized single-line HUD, Ctrl+O inline drawer, Shift+Tab draft keep
// ============================================================================

#[test]
fn test_7_hud_layout_ctrl_o_drawer_and_shift_tab_preserves_draft() {
    use qioqio_cli::ui_core::{
        ExpandableOutputEntry, ExpandableOutputKind, HudSubagentActivity, HudToolActivity,
        OutputDrawerState, WorkMode,
    };
    use qioqio_cli::ui_iocraft::drawer_view::{
        DrawerKeyOutcome, drawer_max_body_lines, handle_drawer_key,
    };
    use qioqio_cli::ui_iocraft::hud::render_hud_bar_with_drawer;
    use qioqio_cli::ui_iocraft::render_bottom_viewport_with_drawer;

    // 7a. claude-hud primary bar: [model] bar % | sandbox | mode | counts | timer.
    let default_snap = UiViewSnapshot {
        work_mode: WorkMode::Plan,
        model_id: "claude-sonnet-4".to_owned(),
        reasoning_effort: Some("medium".to_owned()),
        default_reasoning_effort: Some("medium".to_owned()),
        context_usage_pct: Some(72.0),
        sandbox_badge: SandboxBadge::Strict,
        mcp_server_count: 0,
        loaded_skills_count: 0,
        has_foldable_output: false,
        ..UiViewSnapshot::default()
    };
    let mut hud_plan = render_hud_bar(&default_snap, 110);
    let plain_plan = render_element_to_plain(&mut hud_plan, 110);
    assert_eq!(plain_plan.lines().count(), 1);
    assert!(plain_plan.contains("[claude-sonnet-4]"), "{plain_plan}");
    assert!(!plain_plan.contains("(medium)"), "default effort must be omitted:\n{plain_plan}");
    assert!(plain_plan.contains("███████░░░ 72%"), "{plain_plan}");
    assert!(plain_plan.contains("🔒 strict"), "{plain_plan}");
    assert!(plain_plan.contains("⏸ plan"), "{plain_plan}");
    assert!(!plain_plan.contains("MCP"), "zero MCP servers must be hidden:\n{plain_plan}");
    assert!(!plain_plan.contains("skill"), "zero skills must be hidden:\n{plain_plan}");
    assert!(!plain_plan.contains("^O "), "no foldable content hides ^O hint:\n{plain_plan}");

    // Multi-line claude-hud with counts, tool ribbon, subagent row, and todo completion.
    let rich_snap = UiViewSnapshot {
        work_mode: WorkMode::Auto,
        model_id: "claude-sonnet-4".to_owned(),
        reasoning_effort: Some("max".to_owned()),
        default_reasoning_effort: Some("medium".to_owned()),
        context_usage_pct: Some(85.0),
        sandbox_badge: SandboxBadge::Off,
        rules_count: 2,
        active_modules_count: 6,
        mcp_server_count: 2,
        loaded_skills_count: 3,
        session_elapsed_secs: 75,
        tool_activity: vec![
            HudToolActivity { name: "read".to_owned(), count: 2, running: 0, failed: 0 },
            HudToolActivity { name: "bash_pty".to_owned(), count: 1, running: 0, failed: 0 },
        ],
        subagent_activity: vec![HudSubagentActivity {
            call_id: "sub-1".to_owned(),
            name: "Explore".to_owned(),
            summary: "Inspect workspace structure".to_owned(),
            step: None,
            running: false,
            failed: false,
            elapsed_ms: Some(5_000),
        }],
        todo_progress: Some((5, 5)),
        has_foldable_output: true,
        ..UiViewSnapshot::default()
    };
    let mut hud_auto = render_hud_bar_with_drawer(&rich_snap, false, 130);
    let plain_auto = render_element_to_plain(&mut hud_auto, 130);
    assert_eq!(plain_auto.lines().count(), 4, "expected 4 claude-hud rows:\n{plain_auto}");
    assert!(plain_auto.contains("[claude-sonnet-4 (max)]"), "{plain_auto}");
    assert!(plain_auto.contains("85%"), "{plain_auto}");
    assert!(plain_auto.contains("⚠ off"), "{plain_auto}");
    assert!(plain_auto.contains("⏵⏵ auto"), "{plain_auto}");
    assert!(plain_auto.contains("2 rules"), "{plain_auto}");
    assert!(plain_auto.contains("2 MCPs"), "{plain_auto}");
    assert!(plain_auto.contains("3 skills"), "{plain_auto}");
    assert!(plain_auto.contains("6 mods"), "{plain_auto}");
    assert!(plain_auto.contains("⏱ 1m"), "{plain_auto}");
    assert!(plain_auto.contains("^O expand"), "{plain_auto}");
    assert!(plain_auto.contains("✓ read ×2 | ✓ bash_pty ×1"), "{plain_auto}");
    assert!(plain_auto.contains("✓ Explore: Inspect workspace structure (5.0s)"), "{plain_auto}");
    assert!(plain_auto.contains("✓ All todos complete (5/5)"), "{plain_auto}");

    let mut hud_open = render_hud_bar_with_drawer(&rich_snap, true, 130);
    let plain_open = render_element_to_plain(&mut hud_open, 130);
    assert!(plain_open.contains("^O close"), "{plain_open}");

    // 7b. Ctrl+O inline output drawer: open above composer, zero right borders,
    // PgUp/PgDn scroll, [ / ] entry switch, Ctrl+O / Esc close.
    let mut drawer = OutputDrawerState::new();
    let long_tool = (1..=30).map(|i| format!("output line {i:02}")).collect::<Vec<_>>().join("\n");
    drawer.push(ExpandableOutputEntry::new(
        "c1",
        ExpandableOutputKind::ToolCall,
        "Read crates/cli/src/lib.rs",
        long_tool,
        Some(42),
        false,
    ));
    drawer.push(ExpandableOutputEntry::new(
        "t1",
        ExpandableOutputKind::Thinking,
        "Thinking",
        "step 1: inspect hud\nstep 2: verify drawer",
        Some(120),
        false,
    ));

    let mut composer = ComposerCore::new();
    composer.insert_str("refactor auth module");
    for _ in 0..6 {
        composer.move_left();
    }
    let saved_cursor = composer.cursor();

    // Ctrl+O toggles drawer open without disturbing composer.
    assert_eq!(
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(press_mod(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            false,
        ),
        ComposerKeyOutcome::ToggleExpandTool
    );
    assert!(drawer.toggle());
    assert_eq!(drawer.selected_index(), 1);

    let body_cap = drawer_max_body_lines(40);
    assert!((6..=20).contains(&body_cap));

    // `[` switches to entry 1/2 (30-line tool output), PgDn scrolls, PgUp returns.
    assert_eq!(handle_drawer_key(&mut drawer, &press(KeyCode::Char('[')), body_cap), DrawerKeyOutcome::Handled);
    assert_eq!(drawer.selected_index(), 0);
    assert_eq!(handle_drawer_key(&mut drawer, &press(KeyCode::PageDown), body_cap), DrawerKeyOutcome::Handled);
    assert!(drawer.scroll_line() > 0);
    assert_eq!(handle_drawer_key(&mut drawer, &press(KeyCode::PageUp), body_cap), DrawerKeyOutcome::Handled);
    assert_eq!(drawer.scroll_line(), 0);

    // Render full bottom viewport with drawer open: drawer strictly above composer, zero right borders.
    let live = LiveStreamView::default();
    let mut vp = render_bottom_viewport_with_drawer(
        &live,
        Some(&drawer),
        None,
        None,
        None,
        &composer,
        &rich_snap,
        None,
        110,
        40,
    );
    let vp_plain = render_element_to_plain(&mut vp, 110);
    let drawer_row = vp_plain.lines().position(|l| l.contains("output line 01")).expect("drawer body");
    let comp_row = vp_plain.lines().position(|l| l.contains("❯ ")).expect("composer row");
    assert!(drawer_row < comp_row, "drawer must render above composer:\n{vp_plain}");
    assert!(vp_plain.contains("^O close"), "{vp_plain}");
    for line in vp_plain.lines().filter(|l| l.contains("output line")) {
        for wall in ['│', '┐', '┘', '╮', '╯'] {
            assert!(!line.contains(wall), "drawer body must have zero box borders: {line:?}");
        }
    }

    // `]` switches back to entry 2/2; `Esc` closes drawer.
    assert_eq!(handle_drawer_key(&mut drawer, &press(KeyCode::Char(']')), body_cap), DrawerKeyOutcome::Handled);
    assert_eq!(drawer.selected_index(), 1);
    assert_eq!(handle_drawer_key(&mut drawer, &press(KeyCode::Esc), body_cap), DrawerKeyOutcome::Closed);
    assert!(!drawer.is_open());

    // 7c. Shift+Tab (`BackTab` AND `Tab + SHIFT`) cycles mode without touching draft/cursor.
    assert_eq!(
        handle_composer_terminal_event(&mut composer, &TerminalEvent::Key(press(KeyCode::BackTab)), false),
        ComposerKeyOutcome::CycleMode
    );
    assert_eq!(composer.text(), "refactor auth module");
    assert_eq!(composer.cursor(), saved_cursor);

    assert_eq!(
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(press_mod(KeyCode::Tab, KeyModifiers::SHIFT)),
            false,
        ),
        ComposerKeyOutcome::CycleMode
    );
    assert_eq!(composer.text(), "refactor auth module");
    assert_eq!(composer.cursor(), saved_cursor);
}

// ============================================================================
// Test 8: Ctrl+O drawer regression — Release/Repeat immunity, strict height,
//         and wrapped visual-line scrolling
// ============================================================================

#[test]
fn test_8_ctrl_o_drawer_no_release_flash_strict_height_and_wrapped_scroll() {
    use qioqio_cli::ui_core::{ExpandableOutputEntry, ExpandableOutputKind, OutputDrawerState};
    use qioqio_cli::ui_iocraft::drawer_view::{
        DrawerKeyOutcome, drawer_content_width, drawer_max_body_lines, handle_drawer_key_with_width,
    };
    use qioqio_cli::ui_iocraft::render_bottom_viewport_with_drawer;

    let key_with_kind = |code, modifiers, kind| {
        let mut ev = KeyEvent::new(kind, code);
        ev.modifiers = modifiers;
        ev
    };

    // Single logical line (zero newlines) of 1200 chars with ANSI escapes:
    // previously exploded TextWrap::Wrap past term_rows and had total_lines=1 (unscrollable).
    let long_single_line = (0..60)
        .map(|i| format!("\x1b[32mSEG{i:02}\x1b[0m_abcdefghijklmno "))
        .collect::<String>();
    let mut drawer = OutputDrawerState::new();
    drawer.push(ExpandableOutputEntry::new(
        "long-1",
        ExpandableOutputKind::ToolCall,
        "Bash very long command title ".repeat(5),
        long_single_line,
        Some(88),
        false,
    ));

    let live = LiveStreamView::default();
    let mut composer = ComposerCore::new();
    let snap = UiViewSnapshot {
        has_foldable_output: true,
        ..UiViewSnapshot::default()
    };
    let width = 80usize;
    let term_rows = 24usize;
    let body_cap = drawer_max_body_lines(term_rows);
    let content_w = drawer_content_width(width);

    let render_vp = |d: &OutputDrawerState, c: &ComposerCore| {
        let mut el = render_bottom_viewport_with_drawer(
            &live, Some(d), None, None, None, c, &snap, None, width, term_rows,
        );
        render_element_to_plain(&mut el, width)
    };

    let closed_before_rows = render_vp(&drawer, &composer).lines().count();

    // 1) Open on Press; Repeat & Release must NOT close or flash the drawer.
    assert_eq!(
        handle_composer_terminal_event(
            &mut composer,
            &TerminalEvent::Key(key_with_kind(KeyCode::Char('o'), KeyModifiers::CONTROL, KeyEventKind::Press)),
            false,
        ),
        ComposerKeyOutcome::ToggleExpandTool
    );
    assert!(drawer.toggle() && drawer.is_open());

    let repeat_ctrl_o = key_with_kind(KeyCode::Char('o'), KeyModifiers::CONTROL, KeyEventKind::Repeat);
    let release_ctrl_o = key_with_kind(KeyCode::Char('o'), KeyModifiers::CONTROL, KeyEventKind::Release);
    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &repeat_ctrl_o, body_cap, content_w),
        DrawerKeyOutcome::Handled
    );
    assert!(drawer.is_open(), "Repeat Ctrl+O must not close/flash drawer");
    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &release_ctrl_o, body_cap, content_w),
        DrawerKeyOutcome::PassThrough
    );
    assert!(drawer.is_open(), "Release Ctrl+O must not close/flash drawer");

    // 2) Rendered height stays strictly below term_rows even for 1200-char single-line output.
    let open_top_plain = render_vp(&drawer, &composer);
    let open_rows = open_top_plain.lines().count();
    assert!(
        open_rows < term_rows,
        "drawer viewport ({open_rows} rows) must stay strictly < term_rows ({term_rows}):\n{open_top_plain}"
    );
    assert!(open_top_plain.contains("SEG00"), "{open_top_plain}");

    // 3) Wrapped visual-line scrolling works via Down, PageDown, End, Home.
    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &press(KeyCode::Down), body_cap, content_w),
        DrawerKeyOutcome::Handled
    );
    assert_eq!(drawer.scroll_line(), 1);
    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &press(KeyCode::PageDown), body_cap, content_w),
        DrawerKeyOutcome::Handled
    );
    assert!(drawer.scroll_line() > 1);
    let scrolled_plain = render_vp(&drawer, &composer);
    assert_ne!(scrolled_plain, open_top_plain, "scrolling must update visible rows");
    assert!(scrolled_plain.lines().count() < term_rows);

    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &press(KeyCode::End), body_cap, content_w),
        DrawerKeyOutcome::Handled
    );
    assert!(render_vp(&drawer, &composer).contains("SEG59"));
    assert_eq!(
        handle_drawer_key_with_width(&mut drawer, &press(KeyCode::Home), body_cap, content_w),
        DrawerKeyOutcome::Handled
    );
    assert_eq!(drawer.scroll_line(), 0);

    // 4) Press Ctrl+O closes cleanly; subsequent Repeat/Release do NOT reopen; exact height restored.
    assert_eq!(
        handle_drawer_key_with_width(
            &mut drawer,
            &key_with_kind(KeyCode::Char('o'), KeyModifiers::CONTROL, KeyEventKind::Press),
            body_cap,
            content_w,
        ),
        DrawerKeyOutcome::Closed
    );
    assert!(!drawer.is_open());
    assert_eq!(
        handle_composer_terminal_event(&mut composer, &TerminalEvent::Key(repeat_ctrl_o), false),
        ComposerKeyOutcome::None
    );
    assert_eq!(
        handle_composer_terminal_event(&mut composer, &TerminalEvent::Key(release_ctrl_o), false),
        ComposerKeyOutcome::None
    );
    assert_eq!(render_vp(&drawer, &composer).lines().count(), closed_before_rows);

    // 5) Approval card with huge target/reason + multi-line HUD must NEVER explode
    //    height (which previously triggered iocraft ClearType::Purge + blank void).
    let huge_approval = ApprovalCardState::new(ApprovalPrompt {
        id: 99,
        tier: ApprovalTier::Standard,
        tool_name: "bash_pty".to_owned(),
        target: "cargo test --workspace --all-targets && ".repeat(12),
        reason: "Command requires operator confirmation. ".repeat(6),
        session_scope_label: "bash_pty for session".to_owned(),
    });
    let mut busy_snap = snap.clone();
    busy_snap.model_id = "glm-5.3-flash".to_owned();
    busy_snap.context_usage_pct = Some(32.0);
    busy_snap.tool_activity = vec![qioqio_cli::ui_core::HudToolActivity {
        name: "bash_pty".to_owned(), count: 6, running: 1, failed: 0,
    }];
    let mut vp_approval = render_bottom_viewport_with_drawer(
        &live, Some(&drawer), Some(&huge_approval), None, None, &composer, &busy_snap, None, 75, 20,
    );
    let app_plain = render_element_to_plain(&mut vp_approval, 75);
    assert!(app_plain.lines().count() < 20, "approval viewport overflowed 20 rows:\n{app_plain}");
    assert!(app_plain.lines().last().is_some_and(|l| l.contains("bash_pty")), "trailing blank:\n{app_plain}");
}
