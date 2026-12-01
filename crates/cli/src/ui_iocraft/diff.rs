//! Structured red/green diff block renderer (`FileDiffBlock`).
//!
//! Renders zero-box file diffs with a clean file header (`+additions` / `-deletions`),
//! aligned old/new line numbers, and soft green/red row backgrounds.

use iocraft::prelude::*;

use crate::ui_core::{DiffHunk, DiffLineKind};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS, COLOR_TEXT, DIFF_ADD_BG,
    DIFF_DEL_BG, sanitize_terminal_text,
};

/// Extracts `(old_start, new_start)` line numbers from a hunk header such as
/// `@@ -12,3 +12,5 @@`, `@@ replace L3-L5 @@`, or `@@ full write @@`.
fn parse_hunk_starts(header: &str) -> (usize, usize) {
    let body = header
        .trim_start_matches("@@")
        .trim()
        .trim_end_matches("@@")
        .trim();
    let mut old_start: Option<usize> = None;
    let mut new_start: Option<usize> = None;
    for token in body.split_whitespace() {
        if let Some(rest) = token.strip_prefix('-') {
            let num = rest.split(',').next().unwrap_or(rest);
            if let Ok(n) = num.parse::<usize>() {
                old_start = Some(n);
            }
        } else if let Some(rest) = token.strip_prefix('+') {
            let num = rest.split(',').next().unwrap_or(rest);
            if let Ok(n) = num.parse::<usize>() {
                new_start = Some(n);
            }
        } else if let Some(rest) = token.strip_prefix('L') {
            let num = rest.split('-').next().unwrap_or(rest);
            if let Ok(n) = num.parse::<usize>() {
                old_start.get_or_insert(n);
                new_start.get_or_insert(n);
            }
        }
    }
    (old_start.unwrap_or(1), new_start.unwrap_or(1))
}

/// Renders a `SemanticBlock::FileDiffBlock` as a clean, copy-friendly Flexbox element.
pub fn render_file_diff_element(
    file_path: &str,
    additions: usize,
    deletions: usize,
    hunks: &[DiffHunk],
    _max_width: usize,
) -> AnyElement<'static> {
    let clean_path = sanitize_terminal_text(file_path);

    let header_spans = vec![
        MixedTextContent::new("  ").color(COLOR_DIM),
        MixedTextContent::new(clean_path)
            .color(ACCENT_CODE)
            .weight(Weight::Bold),
        MixedTextContent::new("  "),
        MixedTextContent::new(format!("+{additions}"))
            .color(COLOR_SUCCESS)
            .weight(Weight::Bold),
        MixedTextContent::new(" "),
        MixedTextContent::new(format!("-{deletions}"))
            .color(COLOR_ERROR)
            .weight(Weight::Bold),
    ];

    let mut rows: Vec<AnyElement<'static>> = Vec::new();

    for hunk in hunks {
        let clean_header = sanitize_terminal_text(&hunk.header);
        rows.push(
            element! {
                View(padding_left: 2) {
                    Text(content: clean_header, color: COLOR_MUTED, weight: Weight::Light)
                }
            }
            .into_any(),
        );

        let (mut old_ln, mut new_ln) = parse_hunk_starts(&hunk.header);
        for line in &hunk.lines {
            let clean_text = sanitize_terminal_text(&line.text);
            match line.kind {
                DiffLineKind::Added => {
                    let gutter = format!("     {:>4} + ", new_ln);
                    new_ln = new_ln.saturating_add(1);
                    rows.push(
                        element! {
                            View(background_color: DIFF_ADD_BG, padding_left: 1, padding_right: 1) {
                                MixedText(
                                    wrap: TextWrap::Wrap,
                                    contents: vec![
                                        MixedTextContent::new(gutter).color(COLOR_SUCCESS),
                                        MixedTextContent::new(clean_text).color(COLOR_TEXT),
                                    ]
                                )
                            }
                        }
                        .into_any(),
                    );
                }
                DiffLineKind::Removed => {
                    let gutter = format!("{:>4}      - ", old_ln);
                    old_ln = old_ln.saturating_add(1);
                    rows.push(
                        element! {
                            View(background_color: DIFF_DEL_BG, padding_left: 1, padding_right: 1) {
                                MixedText(
                                    wrap: TextWrap::Wrap,
                                    contents: vec![
                                        MixedTextContent::new(gutter).color(COLOR_ERROR),
                                        MixedTextContent::new(clean_text).color(COLOR_MUTED),
                                    ]
                                )
                            }
                        }
                        .into_any(),
                    );
                }
                DiffLineKind::Context => {
                    let gutter = format!("{:>4} {:>4}   ", old_ln, new_ln);
                    old_ln = old_ln.saturating_add(1);
                    new_ln = new_ln.saturating_add(1);
                    rows.push(
                        element! {
                            View(padding_left: 1, padding_right: 1) {
                                MixedText(
                                    wrap: TextWrap::Wrap,
                                    contents: vec![
                                        MixedTextContent::new(gutter).color(COLOR_DIM),
                                        MixedTextContent::new(clean_text).color(COLOR_MUTED),
                                    ]
                                )
                            }
                        }
                        .into_any(),
                    );
                }
            }
        }
    }

    element! {
        View(flex_direction: FlexDirection::Column, margin_bottom: 1) {
            MixedText(contents: header_spans)
            #(rows)
        }
    }
    .into_any()
}
