//! Offline unit tests for [`crate::ui_core::composer_core`].

use super::composer_core::*;

#[test]
fn paste_folding_thresholds_and_expansion() {
    let mut composer = ComposerCore::new();
    // Small paste inserts raw.
    assert_eq!(composer.insert_paste("tiny"), None);
    // 50-line paste folds.
    let big = (0..50).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    let label = composer.insert_paste(&big).expect("folded");
    assert_eq!(label, "[Pasted text #1 · 50 lines]");
    // The raw "tiny" stays in the buffer ahead of the capsule; submit
    // expands the capsule losslessly around it.
    assert_eq!(composer.text(), format!("tiny{label}"));
    let expanded = composer.expand_for_submit().expect("submit");
    assert_eq!(expanded, format!("tiny{big}"));
    assert!(composer.text().is_empty());
    assert_eq!(composer.history_len(), 1);
}

#[test]
fn slash_completion_flow() {
    let mut composer = ComposerCore::new();
    for ch in "/mo".chars() {
        composer.insert_char(ch);
    }
    let popup = composer.popup().expect("slash popup");
    assert_eq!(popup.kind, PopupKind::Slash);
    assert!(popup.items.iter().any(|i| i.title == "/model"));
    assert!(popup.items.iter().any(|i| i.title == "/mouse"));
    // Popup opens with the first match selected; next/prev must move and
    // wrap back so the committed command matches the highlighted entry.
    assert_eq!(popup.selected_item().map(|i| i.title.as_str()), Some("/model"));
    assert!(composer.popup_next());
    assert!(composer.popup_prev());
    assert!(composer.popup_commit());
    assert!(composer.text().starts_with("/model "));
}

#[test]
fn at_token_backspace_removes_block() {
    let mut composer = ComposerCore::new();
    composer.insert_str("see @src/main.rs now");
    // Park the cursor right after the `@src/main.rs` block: block-delete
    // only fires when the cursor directly trails the `@token`.
    for _ in 0..4 {
        assert!(composer.move_left());
    }
    assert!(composer.backspace()); // deletes the whole @block at once
    assert_eq!(composer.text(), "see  now");
}

#[test]
fn history_ring_preserves_draft() {
    let mut composer = ComposerCore::new();
    composer.insert_str("first");
    assert_eq!(composer.expand_for_submit().as_deref(), Ok("first"));
    composer.insert_str("draft");
    assert!(composer.history_prev());
    assert_eq!(composer.text(), "first");
    assert!(composer.history_next());
    assert_eq!(composer.text(), "draft");
}

#[test]
fn cursor_moves_refresh_or_close_stale_popup() {
    let mut composer = ComposerCore::new();
    for ch in "/mo".chars() {
        composer.insert_char(ch);
    }
    assert!(composer.popup().is_some());
    // Moving off the slash prefix recomputes: the popup must not survive
    // as a stale catalog over an unrelated cursor position.
    composer.move_home();
    assert!(composer.popup().is_none());
    // Walking back into the word keeps a valid (recomputed) popup, and
    // committing from it replaces the command word exactly once.
    composer.move_to_end();
    assert!(composer.popup().is_some());
    assert!(composer.popup_commit());
    // The command word was replaced exactly once — no "/model mode" style
    // stale-prefix corruption.
    assert_eq!(composer.text(), "/model ");
}

#[test]
fn popup_commit_without_live_popup_is_noop() {
    let mut composer = ComposerCore::new();
    composer.insert_str("plain text");
    // No popup open: commit must refuse instead of splicing anything.
    assert!(!composer.popup_commit());
    assert_eq!(composer.text(), "plain text");
}

#[test]
fn file_popup_commit_requires_at_token_context() {
    struct FixedFiles(&'static [&'static str]);
    impl FileCompleter for FixedFiles {
        fn list_relative_files(&self) -> Vec<String> {
            self.0.iter().map(&ToString::to_string).collect()
        }
    }
    let mut composer =
        ComposerCore::new().with_file_completer(std::sync::Arc::new(FixedFiles(&["Cargo.toml"])));
    composer.insert_str("check @Carg");
    assert!(composer.popup().is_some());
    // Move the cursor away from the @token: the refreshed popup closes, and a
    // commit must never splice the candidate into unrelated text — the
    // historical corruption produced "check @Cargo.toml@Carg".
    for _ in 0..6 {
        composer.move_left();
    }
    assert!(composer.popup().is_none(), "popup closes once the cursor leaves the @token");
    assert!(!composer.popup_commit());
    assert_eq!(composer.text(), "check @Carg");
}

#[test]
fn expand_refuses_edited_and_duplicated_capsule_labels() {
    let mut composer = ComposerCore::new();
    let big = (0..6).map(|i| format!("x{i}")).collect::<Vec<_>>().join("\n");
    let label = composer.insert_paste(&big).expect("folds");
    // Editing inside the label orphans it: payload would be lost.
    for _ in 0..3 {
        composer.move_left();
    }
    composer.insert_char('Z');
    assert_eq!(composer.expand_for_submit(), Err(PasteExpandError::OrphanedLabel));
    // Composer state survives the refusal (still foldable, still dirty).
    assert!(composer.text().contains("linZes"));
    // Reset by removing the edit and duplicating the label instead.
    composer.backspace();
    assert_eq!(composer.expand_for_submit().unwrap(), big);
    // Second scenario: a manual duplicate of the label makes the anchor
    // ambiguous.
    let mut dup = ComposerCore::new();
    let l2 = dup.insert_paste(&big).expect("folds");
    let _ = label;
    dup.move_to_end();
    dup.insert_str(&format!(" {l2}"));
    assert_eq!(dup.expand_for_submit(), Err(PasteExpandError::AmbiguousLabel));
}

#[test]
fn move_home_goes_to_line_start() {
    let mut composer = ComposerCore::new();
    composer.insert_str("first\nsecond third");
    composer.move_to_end();
    // Home lands on the current line's start (legacy TUI semantics).
    assert!(composer.move_home());
    assert_eq!(composer.cursor(), "first\n".len());
    // Home again at the line start is a no-op (not a buffer-start jump).
    assert!(!composer.move_home());
    assert_eq!(composer.cursor(), "first\n".len());
}

