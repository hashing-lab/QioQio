//! Minimal dual-hairline multi-line composer view, downward-expanding `/` and
//! `@` completion drawer, and terminal event routing directly bound to
//! [`crate::ui_core::ComposerCore`].

use iocraft::prelude::*;

use crate::ui_core::{
    ComposerCore, PasteExpandError, PopupKind, PopupMenuModel, VimMode, wrap_visual_lines,
};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PILL, ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED, COLOR_TEXT, COLOR_WARN,
    POPUP_BG, POPUP_SELECTED_BG, PROMPT_GLYPH, hairline, sanitize_terminal_text,
};

/// Maximum completion candidates visible simultaneously in the downward drawer.
pub const MAX_POPUP_VISIBLE: usize = 6;

/// Action emitted by the composer key/paste router to the parent frontend loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerKeyOutcome {
    /// No state change relevant to the controller.
    None,
    /// Buffer or popup changed; redraw.
    Handled,
    /// A large paste was folded into a capsule; register with `UiController`.
    PasteFolded { label: String, raw_text: String },
    /// Submit `display_raw` (capsule labels kept intact for `UiController` expansion).
    Submit { display_raw: String },
    /// Cancel the running turn (`Ctrl+C` or `Esc` while busy).
    CancelTurn,
    /// Toggle `Ctrl+O` recent tool detail expansion.
    ToggleExpandTool,
    /// Copy last fenced code block / assistant reply via OSC 52 (`Ctrl+Y`).
    CopyLastCode,
    /// Cycle interaction mode via `Shift+Tab` (`/mode next`).
    CycleMode,
    /// Idle `Ctrl+C` on an empty buffer (caller implements double-press exit).
    CtrlCIdleEmpty,
    /// Exit the interactive session (`Ctrl+D` on empty buffer).
    Quit,
    /// Open external `$VISUAL`/`$EDITOR` to compose a multi-line prompt (`Ctrl+G`).
    OpenExternalEditor,
    /// Local warning hint (e.g. orphaned/ambiguous paste capsule label).
    LocalHint(String),
}

/// Routes a single `iocraft::TerminalEvent` through [`ComposerCore`].
pub fn handle_composer_terminal_event(
    composer: &mut ComposerCore,
    event: &TerminalEvent,
    is_busy: bool,
) -> ComposerKeyOutcome {
    match event {
        TerminalEvent::BracketedPaste(raw) => {
            if let Some(label) = composer.insert_paste(raw) {
                return ComposerKeyOutcome::PasteFolded {
                    label,
                    raw_text: raw.replace("\r\n", "\n").replace('\r', "\n"),
                };
            }
            ComposerKeyOutcome::Handled
        }
        TerminalEvent::Key(key) if key.kind != KeyEventKind::Release => {
            handle_composer_key(composer, key, is_busy)
        }
        _ => ComposerKeyOutcome::None,
    }
}

fn handle_composer_key(
    composer: &mut ComposerCore,
    key: &KeyEvent,
    is_busy: bool,
) -> ComposerKeyOutcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Active Ctrl+R reverse incremental history search owns keystrokes until Enter/Esc.
    if composer.is_reverse_searching() {
        if ctrl && matches!(key.code, KeyCode::Char('r' | 'R')) {
            if key.kind == KeyEventKind::Press {
                composer.start_or_next_reverse_search();
            }
            return ComposerKeyOutcome::Handled;
        }
        if ctrl && matches!(key.code, KeyCode::Char('c' | 'C')) {
            composer.reverse_search_cancel();
            return ComposerKeyOutcome::Handled;
        }
        return match key.code {
            KeyCode::Enter => {
                composer.reverse_search_accept();
                ComposerKeyOutcome::Handled
            }
            KeyCode::Esc => {
                composer.reverse_search_cancel();
                ComposerKeyOutcome::Handled
            }
            KeyCode::Backspace => {
                composer.reverse_search_backspace();
                ComposerKeyOutcome::Handled
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                composer.reverse_search_push(ch);
                ComposerKeyOutcome::Handled
            }
            _ => ComposerKeyOutcome::Handled,
        };
    }

    if ctrl {
        return match key.code {
            KeyCode::Char('r') | KeyCode::Char('R') => {
                if key.kind == KeyEventKind::Press {
                    composer.start_or_next_reverse_search();
                    ComposerKeyOutcome::Handled
                } else {
                    ComposerKeyOutcome::None
                }
            }
            KeyCode::Char('g') | KeyCode::Char('G') => {
                if key.kind == KeyEventKind::Press {
                    ComposerKeyOutcome::OpenExternalEditor
                } else {
                    ComposerKeyOutcome::None
                }
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if is_busy {
                    ComposerKeyOutcome::CancelTurn
                } else if !composer.text().is_empty() {
                    clear_composer(composer);
                    ComposerKeyOutcome::Handled
                } else {
                    ComposerKeyOutcome::CtrlCIdleEmpty
                }
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                if composer.text().is_empty() {
                    ComposerKeyOutcome::Quit
                } else {
                    ComposerKeyOutcome::Handled
                }
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                if key.kind == KeyEventKind::Press {
                    ComposerKeyOutcome::ToggleExpandTool
                } else {
                    ComposerKeyOutcome::None
                }
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => ComposerKeyOutcome::CopyLastCode,
            KeyCode::Char('u') | KeyCode::Char('U') => {
                clear_composer(composer);
                ComposerKeyOutcome::Handled
            }
            KeyCode::Char('j') | KeyCode::Char('J') => {
                composer.newline();
                ComposerKeyOutcome::Handled
            }
            KeyCode::Left => {
                composer.move_word_left();
                ComposerKeyOutcome::Handled
            }
            KeyCode::Right => {
                composer.move_word_right();
                ComposerKeyOutcome::Handled
            }
            _ => ComposerKeyOutcome::None,
        };
    }

    if !ctrl && composer.vim_mode() == VimMode::Normal {
        return crate::ui_iocraft::vim_keys::handle_vim_normal_key(composer, key, is_busy);
    }

    match key.code {
        KeyCode::Esc => {
            if composer.popup().is_some() {
                composer.dismiss_popup();
                ComposerKeyOutcome::Handled
            } else if is_busy {
                ComposerKeyOutcome::CancelTurn
            } else if composer.vim_mode() == VimMode::Insert {
                composer.set_vim_normal();
                ComposerKeyOutcome::Handled
            } else if !composer.text().is_empty() {
                clear_composer(composer);
                ComposerKeyOutcome::Handled
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::BackTab => {
            if key.kind == KeyEventKind::Press {
                ComposerKeyOutcome::CycleMode
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::Tab => {
            if shift {
                if key.kind == KeyEventKind::Press {
                    ComposerKeyOutcome::CycleMode
                } else {
                    ComposerKeyOutcome::None
                }
            } else if composer.popup_commit() {
                ComposerKeyOutcome::Handled
            } else if is_busy && !composer.text().trim().is_empty() {
                let display_raw = composer.text().to_owned();
                match composer.expand_for_submit() {
                    Ok(_) => {
                        composer.enqueue_followup(display_raw);
                        ComposerKeyOutcome::Handled
                    }
                    Err(PasteExpandError::Blank) => ComposerKeyOutcome::None,
                    Err(PasteExpandError::OrphanedLabel) => ComposerKeyOutcome::LocalHint(
                        "Paste capsule label was edited; backspace the capsule and re-paste."
                            .to_owned(),
                    ),
                    Err(PasteExpandError::AmbiguousLabel) => ComposerKeyOutcome::LocalHint(
                        "Duplicate paste capsule label in prompt; keep each capsule unique."
                            .to_owned(),
                    ),
                }
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::Enter => {
            if shift || alt {
                composer.newline();
                return ComposerKeyOutcome::Handled;
            }
            // Trailing `\` continuation fallback for terminals without Shift+Enter.
            if composer.cursor() == composer.text().len() && composer.text().ends_with('\\') {
                composer.backspace();
                composer.newline();
                return ComposerKeyOutcome::Handled;
            }
            // If a completion popup is open, commit it unless the user already typed
            // the exact slash command (so `/quit<Enter>` submits immediately).
            if let Some(popup) = composer.popup() {
                let exact_slash = popup.kind == PopupKind::Slash
                    && popup
                        .selected_item()
                        .is_some_and(|item| item.title == composer.text().trim());
                if !exact_slash && composer.popup_commit() {
                    return ComposerKeyOutcome::Handled;
                }
            }
            let display_raw = composer.text().to_owned();
            match composer.expand_for_submit() {
                Ok(_) => ComposerKeyOutcome::Submit { display_raw },
                Err(PasteExpandError::Blank) => ComposerKeyOutcome::None,
                Err(PasteExpandError::OrphanedLabel) => ComposerKeyOutcome::LocalHint(
                    "Paste capsule label was edited; backspace the capsule and re-paste.".to_owned(),
                ),
                Err(PasteExpandError::AmbiguousLabel) => ComposerKeyOutcome::LocalHint(
                    "Duplicate paste capsule label in prompt; keep each capsule unique.".to_owned(),
                ),
            }
        }
        KeyCode::Up => {
            if alt && composer.text().is_empty() && composer.recall_last_followup_to_draft() {
                return ComposerKeyOutcome::Handled;
            }
            if composer.popup().is_some() {
                composer.popup_prev();
            } else if composer.cursor_row_col().0 == 0 {
                composer.history_prev();
            } else {
                composer.move_line_up();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Down => {
            if composer.popup().is_some() {
                composer.popup_next();
            } else if composer.cursor_row_col().0 + 1 >= composer.line_count() {
                composer.history_next();
            } else {
                composer.move_line_down();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Left => {
            if alt {
                composer.move_word_left();
            } else {
                composer.move_left();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Right => {
            if alt {
                composer.move_word_right();
            } else {
                composer.move_right();
            }
            ComposerKeyOutcome::Handled
        }
        KeyCode::Home => {
            composer.move_home();
            ComposerKeyOutcome::Handled
        }
        KeyCode::End => {
            composer.move_to_end();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Backspace => {
            composer.backspace();
            ComposerKeyOutcome::Handled
        }
        KeyCode::Char(ch) if !alt => {
            composer.insert_char(ch);
            ComposerKeyOutcome::Handled
        }
        _ => ComposerKeyOutcome::None,
    }
}

fn clear_composer(composer: &mut ComposerCore) {
    composer.move_to_end();
    while composer.backspace() {}
    composer.dismiss_popup();
}

/// Renders the downward-expanding `/` or `@` completion drawer directly beneath
/// the composer's bottom hairline (at most [`MAX_POPUP_VISIBLE`] rows visible,
/// with internal scrolling when more candidates exist).
pub fn render_popup_menu(popup: &PopupMenuModel, width: usize) -> AnyElement<'static> {
    let total = popup.items.len();
    if total == 0 {
        return element!(View).into_any();
    }
    let window_start = if popup.selected >= MAX_POPUP_VISIBLE {
        popup.selected + 1 - MAX_POPUP_VISIBLE
    } else {
        0
    };
    let window_end = (window_start + MAX_POPUP_VISIBLE).min(total);

    let base_title = match popup.kind {
        PopupKind::Slash => "Commands",
        PopupKind::File => "Workspace files",
    };
    let header_title = if total > MAX_POPUP_VISIBLE {
        format!(
            "{base_title} ({}-{window_end}/{total} · ↑/↓ scroll · Tab/Enter select · Esc close)",
            window_start + 1
        )
    } else {
        format!("{base_title} (Tab/Enter select · Esc close)")
    };
    let header_title = truncate_chars(&header_title, width.saturating_sub(2).max(12));

    let mut rows: Vec<AnyElement<'static>> = Vec::with_capacity(window_end - window_start + 1);
    rows.push(
        element! {
            View(padding_left: 1, padding_right: 1) {
                Text(content: header_title, color: COLOR_MUTED, weight: Weight::Light, wrap: TextWrap::NoWrap)
            }
        }
        .into_any(),
    );

    let max_desc = width.saturating_sub(28).max(16);
    for (offset, item) in popup.items[window_start..window_end].iter().enumerate() {
        let idx = window_start + offset;
        let selected = idx == popup.selected;
        let marker = if selected { "▸ " } else { "  " };
        let title = sanitize_terminal_text(&item.title);
        let desc = truncate_chars(&sanitize_terminal_text(&item.description), max_desc);
        let row_bg = if selected { POPUP_SELECTED_BG } else { POPUP_BG };
        let title_color = if selected { ACCENT_PRIMARY } else { ACCENT_CODE };

        let mut spans = vec![
            MixedTextContent::new(marker).color(ACCENT_PRIMARY),
            MixedTextContent::new(format!("{title:<18}")).color(title_color).weight(if selected {
                Weight::Bold
            } else {
                Weight::Normal
            }),
        ];
        if !desc.is_empty() {
            spans.push(MixedTextContent::new(" "));
            spans.push(MixedTextContent::new(desc).color(if selected {
                COLOR_TEXT
            } else {
                COLOR_MUTED
            }));
        }

        rows.push(
            element! {
                View(background_color: row_bg, padding_left: 1, padding_right: 1) {
                    MixedText(contents: spans, wrap: TextWrap::NoWrap)
                }
            }
            .into_any(),
        );
    }

    element! {
        View(
            flex_direction: FlexDirection::Column,
            background_color: POPUP_BG,
            width: width.max(10) as u32,
        ) {
            #(rows)
        }
    }
    .into_any()
}

/// Renders the bottom-anchored dual-hairline composer bound to [`ComposerCore`],
/// with any active `/` or `@` completion popup opening strictly **above** the
/// composer's top hairline so the input line stays permanently anchored at the
/// bottom of the terminal above the HUD.
pub fn render_composer_element(
    composer: &ComposerCore,
    width: usize,
    local_hint: Option<&str>,
    is_busy: bool,
) -> AnyElement<'static> {
    let w = width.max(12);
    let rule = hairline(w);
    let (cur_row, cur_col) = composer.cursor_row_col();

    let popup_el = composer
        .popup()
        .map(|popup| render_popup_menu(popup, w));
    let search_el = composer.reverse_search_view().map(|(q, hit, pos, total)| {
        let status = if total == 0 {
            "no match".to_owned()
        } else {
            format!("{pos}/{total}")
        };
        let preview = hit
            .map(|s| s.replace('\n', " ↵ "))
            .unwrap_or_else(|| "(no history match)".to_owned());
        let prefix = format!(" (reverse-i-search {status}) '{q}': ");
        let rem = w.saturating_sub(prefix.chars().count() + 18).max(8);
        let clipped = truncate_chars(&sanitize_terminal_text(&preview), rem);
        element! {
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(prefix).color(ACCENT_PRIMARY).weight(Weight::Bold),
                        MixedTextContent::new(clipped).color(COLOR_TEXT),
                        MixedTextContent::new("  [Enter/^R/Esc]").color(COLOR_DIM),
                    ],
                )
            }
        }
        .into_any()
    });
    let queue_el = (!composer.queued_followups().is_empty()).then(|| {
        let count = composer.queued_followups().len();
        let first = composer
            .queued_followups()
            .front()
            .map(|s| s.replace('\n', " ↵ "))
            .unwrap_or_default();
        let prefix = format!(" ⏳ Queued ({count}): ");
        let suffix = " · Alt+↑ edit";
        let budget = w.saturating_sub(prefix.chars().count() + suffix.chars().count()).max(8);
        let clipped = truncate_chars(&sanitize_terminal_text(&first), budget);
        element! {
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(prefix).color(ACCENT_CODE).weight(Weight::Bold),
                        MixedTextContent::new(clipped).color(COLOR_TEXT),
                        MixedTextContent::new(suffix).color(COLOR_DIM),
                    ],
                )
            }
        }
        .into_any()
    });

    let vim_badge = match composer.vim_mode() {
        VimMode::Normal => Some("[NORMAL] "),
        VimMode::Insert => Some("[INSERT] "),
        VimMode::Disabled => None,
    };
    let text = composer.text();
    let lines: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect()
    };

    let content_w = w.saturating_sub(2).max(10);
    let mut input_rows: Vec<AnyElement<'static>> = Vec::with_capacity(lines.len());
    if text.is_empty() {
        let raw_placeholder = if is_busy {
            "Working… (Tab queue follow-up · Esc / Ctrl+C cancel)"
        } else {
            "Ask anything, / for commands, @ for files (Shift+Enter newline · ^R history)"
        };
        let placeholder = truncate_chars(raw_placeholder, w.saturating_sub(14).max(8));
        let mut spans = vec![
            MixedTextContent::new(PROMPT_GLYPH)
                .color(if is_busy { COLOR_MUTED } else { ACCENT_PRIMARY })
                .weight(Weight::Bold),
        ];
        if let Some(badge) = vim_badge {
            spans.push(
                MixedTextContent::new(badge)
                    .color(if composer.vim_mode() == VimMode::Normal {
                        ACCENT_CODE
                    } else {
                        COLOR_DIM
                    })
                    .weight(Weight::Bold),
            );
        }
        spans.push(MixedTextContent::new(" ").invert());
        spans.push(MixedTextContent::new(placeholder).color(COLOR_DIM));
        input_rows.push(
            element! {
                View(width: w as u32) {
                    MixedText(contents: spans, wrap: TextWrap::NoWrap)
                }
            }
            .into_any(),
        );
    } else {
        // Pre-wrap every input line into visual rows of <= `content_w` cells with
        // `TextWrap::NoWrap` so `taffy` `MinContent` can never explode vertical height.
        let mut all_visual_rows: Vec<(bool, Vec<MixedTextContent>)> = Vec::new();
        for (row_idx, line) in lines.iter().enumerate() {
            let is_cursor_row = row_idx == cur_row;
            let chunks = render_wrapped_input_line(line, is_cursor_row, cur_col, content_w);
            for (chunk_idx, (has_cursor, body_spans)) in chunks.into_iter().enumerate() {
                let mut spans = Vec::with_capacity(body_spans.len() + 1);
                if row_idx == 0 && chunk_idx == 0 {
                    spans.push(
                        MixedTextContent::new(PROMPT_GLYPH)
                            .color(if is_busy { COLOR_MUTED } else { ACCENT_PRIMARY })
                            .weight(Weight::Bold),
                    );
                } else {
                    spans.push(MixedTextContent::new("  ").color(COLOR_DIM));
                }
                spans.extend(body_spans);
                all_visual_rows.push((has_cursor, spans));
            }
        }
        const MAX_COMPOSER_VISUAL_ROWS: usize = 8;
        let total_v = all_visual_rows.len();
        let (start, end) = if total_v <= MAX_COMPOSER_VISUAL_ROWS {
            (0, total_v)
        } else {
            let cur_v = all_visual_rows
                .iter()
                .position(|(has_cur, _)| *has_cur)
                .unwrap_or(total_v - 1);
            let s = cur_v
                .saturating_sub(MAX_COMPOSER_VISUAL_ROWS - 1)
                .min(total_v - MAX_COMPOSER_VISUAL_ROWS);
            (s, s + MAX_COMPOSER_VISUAL_ROWS)
        };
        for (_, spans) in all_visual_rows.into_iter().skip(start).take(end - start) {
            input_rows.push(
                element! {
                    View(width: w as u32) {
                        MixedText(contents: spans, wrap: TextWrap::NoWrap)
                    }
                }
                .into_any(),
            );
        }
    }

    let hint_rows: Vec<AnyElement<'static>> = local_hint
        .map(|hint| {
            wrap_visual_lines(hint, w)
                .into_iter()
                .take(2)
                .map(|line| {
                    element! {
                        View(width: w as u32) {
                            Text(content: line, color: COLOR_WARN, wrap: TextWrap::NoWrap)
                        }
                    }
                    .into_any()
                })
                .collect()
        })
        .unwrap_or_default();

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            #(popup_el)
            #(search_el)
            #(queue_el)
            Text(content: rule.clone(), color: COLOR_DIM, wrap: TextWrap::NoWrap)
            #(input_rows)
            #(hint_rows)
            Text(content: rule, color: COLOR_DIM, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

fn render_wrapped_input_line(
    line: &str,
    is_cursor_row: bool,
    cur_col: usize,
    content_w: usize,
) -> Vec<(bool, Vec<MixedTextContent>)> {
    let chars: Vec<char> = line.chars().collect();
    let cap = content_w.max(8);
    if chars.is_empty() {
        let spans = if is_cursor_row {
            vec![MixedTextContent::new(" ").invert()]
        } else {
            vec![MixedTextContent::new(" ")]
        };
        return vec![(is_cursor_row, spans)];
    }

    let mut is_pill = vec![false; chars.len()];
    let mut p = 0usize;
    while p < chars.len() {
        let rest: String = chars[p..].iter().collect();
        if rest.starts_with("[Pasted text #")
            && let Some(end_rel) = rest.find(']')
        {
            let pill_len = rest[..=end_rel].chars().count();
            for flag in &mut is_pill[p..p + pill_len] {
                *flag = true;
            }
            p += pill_len;
            continue;
        }
        p += 1;
    }

    let mut rows: Vec<(bool, Vec<MixedTextContent>)> = Vec::new();
    let mut cur_spans: Vec<MixedTextContent> = Vec::new();
    let mut cur_has_cursor = false;
    let mut col = 0usize;

    for (idx, &ch) in chars.iter().enumerate() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1).max(1);
        if col + cw > cap && !cur_spans.is_empty() {
            rows.push((cur_has_cursor, std::mem::take(&mut cur_spans)));
            cur_has_cursor = false;
            col = 0;
        }
        if is_cursor_row && idx == cur_col {
            cur_has_cursor = true;
            cur_spans.push(MixedTextContent::new(ch.to_string()).invert());
        } else if is_pill[idx] {
            cur_spans.push(
                MixedTextContent::new(ch.to_string())
                    .color(ACCENT_PILL)
                    .weight(Weight::Bold),
            );
        } else {
            cur_spans.push(MixedTextContent::new(ch.to_string()).color(COLOR_TEXT));
        }
        col += cw;
    }

    if is_cursor_row && cur_col >= chars.len() {
        if col + 1 > cap && !cur_spans.is_empty() {
            rows.push((cur_has_cursor, std::mem::take(&mut cur_spans)));
            cur_has_cursor = true;
            cur_spans.push(MixedTextContent::new(" ").invert());
        } else {
            cur_has_cursor = true;
            cur_spans.push(MixedTextContent::new(" ").invert());
        }
    }

    if !cur_spans.is_empty() {
        rows.push((cur_has_cursor, cur_spans));
    }
    rows
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}
