//! Copy-clean inline `Ctrl+O` output inspection drawer rendered directly above
//! the composer (no alt-screen, no right-hand box borders).

use iocraft::prelude::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ui_core::{ExpandableOutputKind, OutputDrawerState};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PRIMARY, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS, COLOR_TEXT,
    DOT_GLYPH, THINKING_GLYPH, format_elapsed_ms, hairline, sanitize_terminal_text,
};

const DEFAULT_DRAWER_CONTENT_WIDTH: usize = 108;

/// Display-column width available to body lines inside the 2-column left-padded drawer.
pub fn drawer_content_width(width: usize) -> usize {
    width.max(24).saturating_sub(2).max(12)
}

/// Computes the capped visual body row height for the inline drawer:
/// strictly bounded below `term_rows` so inline redraws never exceed terminal height.
pub fn drawer_max_body_lines(term_rows: usize) -> usize {
    drawer_max_body_lines_with_overhead(term_rows, 0)
}

/// Computes the capped visual body row height while accounting for extra rows
/// currently occupied by multi-line composer drafts, completion popups, or live output.
pub fn drawer_max_body_lines_with_overhead(term_rows: usize, extra_viewport_rows: usize) -> usize {
    // Baseline bottom viewport rows outside drawer body:
    // drawer hairline + header (2) + single-line composer (3) + HUD (1) + safety margin (4).
    let reserved = 10usize.saturating_add(extra_viewport_rows);
    let safe_avail = term_rows.saturating_sub(reserved).max(2);
    let pct_cap = (term_rows.saturating_mul(40) / 100).max(2);
    pct_cap.min(safe_avail).min(18)
}

/// Action returned when routing a terminal key while the `Ctrl+O` drawer is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawerKeyOutcome {
    /// Key was not owned by the drawer.
    PassThrough,
    /// Drawer scrolled or switched entry; redraw.
    Handled,
    /// Drawer closed (`Ctrl+O` or `Esc`).
    Closed,
}

/// Routes drawer navigation/close keys using a default wrap width.
pub fn handle_drawer_key(
    drawer: &mut OutputDrawerState,
    key: &KeyEvent,
    body_lines: usize,
) -> DrawerKeyOutcome {
    handle_drawer_key_with_width(drawer, key, body_lines, DEFAULT_DRAWER_CONTENT_WIDTH)
}

/// Routes `Ctrl+O`, `Esc`, `Up`/`Down`, `PgUp`/`PgDn`, `Ctrl+U`/`Ctrl+D`,
/// `Home`/`End`, `[` and `]` against an open drawer using exact visual wrap width.
pub fn handle_drawer_key_with_width(
    drawer: &mut OutputDrawerState,
    key: &KeyEvent,
    body_lines: usize,
    content_width: usize,
) -> DrawerKeyOutcome {
    if !drawer.is_open() || key.kind == KeyEventKind::Release {
        return DrawerKeyOutcome::PassThrough;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let half_page = (body_lines / 2).max(1);

    if ctrl && matches!(key.code, KeyCode::Char('o') | KeyCode::Char('O')) {
        if key.kind == KeyEventKind::Press {
            drawer.close();
            return DrawerKeyOutcome::Closed;
        }
        // Swallow auto-repeat while holding Ctrl+O so the drawer never strobes.
        return DrawerKeyOutcome::Handled;
    }
    if ctrl {
        return match key.code {
            KeyCode::Char('u') | KeyCode::Char('U') => {
                drawer.scroll_up_wrapped(half_page, body_lines, content_width);
                DrawerKeyOutcome::Handled
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                drawer.scroll_down_wrapped(half_page, body_lines, content_width);
                DrawerKeyOutcome::Handled
            }
            KeyCode::Char('b') | KeyCode::Char('B') => {
                drawer.page_up_wrapped(body_lines, content_width);
                DrawerKeyOutcome::Handled
            }
            KeyCode::Char('f') | KeyCode::Char('F') => {
                drawer.page_down_wrapped(body_lines, content_width);
                DrawerKeyOutcome::Handled
            }
            _ => DrawerKeyOutcome::PassThrough,
        };
    }

    match key.code {
        KeyCode::Esc => {
            if key.kind == KeyEventKind::Press {
                drawer.close();
                DrawerKeyOutcome::Closed
            } else {
                DrawerKeyOutcome::Handled
            }
        }
        KeyCode::Up if !alt => {
            drawer.scroll_up_wrapped(1, body_lines, content_width);
            DrawerKeyOutcome::Handled
        }
        KeyCode::Down if !alt => {
            drawer.scroll_down_wrapped(1, body_lines, content_width);
            DrawerKeyOutcome::Handled
        }
        KeyCode::PageUp => {
            drawer.page_up_wrapped(body_lines, content_width);
            DrawerKeyOutcome::Handled
        }
        KeyCode::PageDown => {
            drawer.page_down_wrapped(body_lines, content_width);
            DrawerKeyOutcome::Handled
        }
        KeyCode::Home => {
            drawer.scroll_top();
            DrawerKeyOutcome::Handled
        }
        KeyCode::End => {
            drawer.scroll_bottom_wrapped(body_lines, content_width);
            DrawerKeyOutcome::Handled
        }
        KeyCode::Char('[') if !alt => {
            drawer.prev_entry();
            DrawerKeyOutcome::Handled
        }
        KeyCode::Char(']') if !alt => {
            drawer.next_entry();
            DrawerKeyOutcome::Handled
        }
        _ => DrawerKeyOutcome::PassThrough,
    }
}

/// Renders the copy-clean inline inspection drawer directly above the composer.
/// Contains **zero** right-hand border characters so drag-selecting lines copies
/// clean text without box-drawing pollution.
pub fn render_output_drawer(
    drawer: &OutputDrawerState,
    width: usize,
    term_rows: usize,
) -> Option<AnyElement<'static>> {
    render_output_drawer_with_overhead(drawer, width, term_rows, 0)
}

/// Renders the copy-clean inline inspection drawer while capping height against
/// `extra_viewport_rows` so the total inline canvas always fits inside `term_rows`.
pub fn render_output_drawer_with_overhead(
    drawer: &OutputDrawerState,
    width: usize,
    term_rows: usize,
    extra_viewport_rows: usize,
) -> Option<AnyElement<'static>> {
    if !drawer.is_open() {
        return None;
    }
    let entry = drawer.active_entry()?;
    let w = width.max(24);
    let content_width = drawer_content_width(w);
    let body_cap = drawer_max_body_lines_with_overhead(term_rows, extra_viewport_rows);
    let (visible_lines, first_line, last_line, total_lines) =
        drawer.visible_window_wrapped(body_cap, content_width);

    let (glyph, glyph_color) = match entry.kind {
        ExpandableOutputKind::Thinking => (THINKING_GLYPH, ACCENT_CODE),
        ExpandableOutputKind::ToolCall if entry.is_error => (DOT_GLYPH, COLOR_ERROR),
        ExpandableOutputKind::ToolCall => (DOT_GLYPH, COLOR_SUCCESS),
    };

    let idx_label = format!("[{}/{}]", drawer.selected_index() + 1, drawer.len());
    let dur = entry
        .elapsed_ms
        .map(|ms| format!(" ({})", format_elapsed_ms(ms)))
        .unwrap_or_default();
    let range = format!(" · {first_line}-{last_line}/{total_lines}");
    let controls = " · ↑/↓ PgUp/PgDn · [/] · ^O/Esc";
    let fixed_width = UnicodeWidthStr::width(glyph)
        + 1
        + UnicodeWidthStr::width(idx_label.as_str())
        + 1
        + UnicodeWidthStr::width(dur.as_str())
        + UnicodeWidthStr::width(range.as_str())
        + UnicodeWidthStr::width(controls);
    let max_title_cols = w.saturating_sub(fixed_width).max(6);
    let raw_title = sanitize_terminal_text(&entry.title).replace('\n', " ");
    let title = truncate_display_width(&raw_title, max_title_cols);

    let header_spans = vec![
        MixedTextContent::new(format!("{glyph} ")).color(glyph_color),
        MixedTextContent::new(format!("{idx_label} "))
            .color(ACCENT_PRIMARY)
            .weight(Weight::Bold),
        MixedTextContent::new(title)
            .color(COLOR_TEXT)
            .weight(Weight::Bold),
        MixedTextContent::new(dur).color(COLOR_MUTED),
        MixedTextContent::new(range).color(ACCENT_CODE),
        MixedTextContent::new(controls).color(COLOR_DIM),
    ];

    let line_color = if entry.is_error { COLOR_ERROR } else { COLOR_TEXT };
    let body_rows: Vec<AnyElement<'static>> = visible_lines
        .into_iter()
        .map(|line| {
            let content = if line.is_empty() {
                " ".to_owned()
            } else {
                line
            };
            element! {
                View(padding_left: 2, width: w as u32) {
                    Text(
                        content: content,
                        color: line_color,
                        wrap: TextWrap::NoWrap,
                    )
                }
            }
            .into_any()
        })
        .collect();

    let rule = hairline(w);
    Some(
        element! {
            View(flex_direction: FlexDirection::Column, width: w as u32) {
                Text(content: rule, color: COLOR_DIM, wrap: TextWrap::NoWrap)
                MixedText(contents: header_spans, wrap: TextWrap::NoWrap)
                View(flex_direction: FlexDirection::Column) {
                    #(body_rows)
                }
            }
        }
        .into_any(),
    )
}

fn truncate_display_width(s: &str, max_cols: usize) -> String {
    if UnicodeWidthStr::width(s) <= max_cols {
        return s.to_owned();
    }
    if max_cols <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_cols - 1;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}
