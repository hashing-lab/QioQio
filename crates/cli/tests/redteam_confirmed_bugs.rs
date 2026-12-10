//! CONFIRMED-BUG reproductions for `qioqio-cli` (unconditional regression gates).
//!
//! Every test below asserts the **correct** behaviour against `ui_core`, `ui_iocraft`,
//! and file-picker helpers so any regression turns red immediately.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use iocraft::prelude::{KeyCode, KeyEvent, KeyEventKind};
use qioqio_cli::interactive::file_picker::{complete_at_file_token, expand_at_file_references};
use qioqio_cli::ui_core::{AskUserPrompt, ComposerCore, ConfirmKind, ConfirmPrompt};
use qioqio_cli::ui_iocraft::approval_view::{
    AskUserCardState, ConfirmCardState, render_confirm_card,
};
use qioqio_cli::ui_iocraft::theme::render_element_to_plain;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_redteam_cli_bugs_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(KeyEventKind::Press, code)
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-01: `/settings` NL diff confirm card must never panic on narrow/tiny widths
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_01_nl_diff_confirm_card_survives_narrow_geometries() {
    let state = ConfirmCardState::new(ConfirmPrompt {
        id: 1,
        kind: ConfirmKind::SettingsDiff,
        preview: "set reasoning effort high\n- effort: medium\n+ effort: high".to_owned(),
    });
    for w in [10usize, 20, 40, 80, 120] {
        let mut el = render_confirm_card(&state, w);
        let rendered = render_element_to_plain(&mut el, w);
        assert!(!rendered.trim().is_empty(), "empty confirm card at width {w}");
    }
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-02: `@file` completion panics after any multi-byte whitespace
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_02_file_token_completion_panics_after_multibyte_whitespace() {
    let scratch = Scratch::new("completion");
    std::fs::write(scratch.0.join("src.rs"), "fn main() {}\n").expect("seed file");
    let lines = [
        "note\u{00a0}@src".to_owned(),
        "note\u{3000}@src".to_owned(),
        "note\u{2028}@src".to_owned(),
    ];
    let mut panics = Vec::new();
    for line in &lines {
        let owned = line.clone();
        let dir = scratch.0.clone();
        let res = std::panic::catch_unwind(move || {
            complete_at_file_token(&dir, &owned, owned.len())
        });
        match res {
            Ok(Some((_start, matches))) => assert!(
                matches.iter().any(|(rel, _)| rel == "src.rs"),
                "completion must offer src.rs for {line:?}"
            ),
            Ok(None) => panics.push(format!("{line:?}: token not recognised")),
            Err(payload) => panics.push(format!(
                "{line:?}: {}",
                payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_default()
            )),
        }
    }
    assert!(
        panics.is_empty(),
        "RT-CLI-02 regression:\n{}",
        panics.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-03: ask_user default must never override the highlighted option
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_03_ask_user_default_option_does_not_override_highlighted_selection() {
    let mut card = AskUserCardState::new(AskUserPrompt {
        id: 1,
        question: "Deploy to production now?".to_owned(),
        options: vec!["yes".to_owned(), "no".to_owned()],
        default_option: Some("yes".to_owned()),
        high_risk: false,
    });
    assert_eq!(card.handle_key(&key(KeyCode::Down)), None);
    let resp = card.handle_key(&key(KeyCode::Enter));
    assert_eq!(resp, Some(Some("no".to_owned())));
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-04: paste-pill expansion must not mis-anchor when payload contains another pill label
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_04_paste_pill_expansion_does_not_mis_anchor_nested_labels() {
    let mut composer = ComposerCore::new();
    let b_label = "[Pasted text #2 · 5 lines]";
    let a_raw = format!("alpha\nbeta\ngamma\ndelta\n{b_label} tail");
    let label_a = composer.insert_paste(&a_raw).expect("fold A");
    let b_raw = vec!["B".repeat(79); 5].join("\n");
    let label_b = composer.insert_paste(&b_raw).expect("fold B");
    assert_ne!(label_a, label_b);

    let expanded = composer.expand_for_submit().expect("expand losslessly");
    assert_eq!(expanded, format!("{a_raw}{b_raw}"));
}

// ---------------------------------------------------------------------------------------------
// RT-CLI-05: `@file` must not drop non-ASCII files larger than 32 KiB
// ---------------------------------------------------------------------------------------------

#[test]
fn bug_cli_05_expand_at_file_references_drops_non_ascii_files_over_32kib() {
    let scratch = Scratch::new("attach");
    std::fs::write(scratch.0.join("big_zh.md"), "汉".repeat(14_000)).expect("seed CJK file");
    std::fs::write(scratch.0.join("small_zh.md"), "你好，世界".repeat(10)).expect("seed small CJK");
    std::fs::write(scratch.0.join("big_ascii.md"), "A".repeat(40_000)).expect("seed ASCII file");

    let small = expand_at_file_references(&scratch.0, "see @small_zh.md");
    assert!(small.contains("[Attached Workspace Files]"));
    let ascii = expand_at_file_references(&scratch.0, "see @big_ascii.md");
    assert!(ascii.contains("...[truncated]"));

    let big = expand_at_file_references(&scratch.0, "see @big_zh.md");
    assert!(
        big.contains("[Attached Workspace Files]") && big.contains("汉"),
        "RT-CLI-05 regression: {big:?}"
    );
}
