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
    assert!(wide_txt.contains("claude-sonnet-4"));
    assert!(wide_txt.contains("effort:high"));
    assert!(wide_txt.contains("ctx 42%"));
    assert!(wide_txt.contains("🛡 guard(os)"));
    assert!(wide_txt.contains("[?/help]"));
    assert_eq!(wide_txt.lines().count(), 1);

    let mut narrow_hud = render_hud_bar(&snap, 36);
    let narrow_txt = render_element_to_plain(&mut narrow_hud, 36);
    assert_eq!(narrow_txt.lines().count(), 1, "narrow HUD must not wrap:\n{narrow_txt}");
    assert!(narrow_txt.contains("🛡 guard"), "{narrow_txt}");
}
