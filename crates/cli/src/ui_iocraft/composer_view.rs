//! Minimal dual-hairline multi-line composer view, floating `/` and `@`
//! completion popup, and terminal event routing directly bound to
//! [`crate::ui_core::ComposerCore`].

use iocraft::prelude::*;

use crate::ui_core::{ComposerCore, PasteExpandError, PopupKind, PopupMenuModel};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PILL, ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED, COLOR_TEXT, COLOR_WARN,
    POPUP_BG, POPUP_SELECTED_BG, PROMPT_GLYPH, hairline, sanitize_terminal_text,
};

/// Maximum completion candidates visible simultaneously in the floating popup.
const MAX_POPUP_VISIBLE: usize = 8;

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

    if ctrl {
        return match key.code {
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
            KeyCode::Char('o') | KeyCode::Char('O') => ComposerKeyOutcome::ToggleExpandTool,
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

    match key.code {
        KeyCode::Esc => {
            if composer.popup().is_some() {
                composer.dismiss_popup();
                ComposerKeyOutcome::Handled
            } else if is_busy {
                ComposerKeyOutcome::CancelTurn
            } else if !composer.text().is_empty() {
                clear_composer(composer);
                ComposerKeyOutcome::Handled
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::BackTab => {
            if !is_busy && composer.popup().is_none() {
                ComposerKeyOutcome::CycleMode
            } else {
                ComposerKeyOutcome::None
            }
        }
        KeyCode::Tab => {
            if composer.popup_commit() {
                ComposerKeyOutcome::Handled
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

/// Renders the floating `/` or `@` completion menu directly above the composer.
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

    let header_title = match popup.kind {
        PopupKind::Slash => "Commands (Tab/Enter select · Esc close)",
        PopupKind::File => "Workspace files (Tab/Enter select · Esc close)",
    };

    let mut rows: Vec<AnyElement<'static>> = Vec::with_capacity(window_end - window_start + 1);
    rows.push(
        element! {
            View(padding_left: 1, padding_right: 1) {
                Text(content: header_title, color: COLOR_MUTED, weight: Weight::Light)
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

/// Renders the minimal dual-hairline composer bound to [`ComposerCore`],
/// including any active floating completion popup above it.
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

    let text = composer.text();
    let lines: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.split('\n').collect()
    };

    let mut input_rows: Vec<AnyElement<'static>> = Vec::with_capacity(lines.len());
    for (row_idx, line) in lines.iter().enumerate() {
        let mut spans = Vec::new();
        if row_idx == 0 {
            spans.push(
                MixedTextContent::new(PROMPT_GLYPH)
                    .color(if is_busy { COLOR_MUTED } else { ACCENT_PRIMARY })
                    .weight(Weight::Bold),
            );
        } else {
            spans.push(MixedTextContent::new("  ").color(COLOR_DIM));
        }

        if text.is_empty() && row_idx == 0 {
            let placeholder = if is_busy {
                "Working… (Esc / Ctrl+C to cancel)"
            } else {
                "Ask anything, / for commands, @ for files (Shift+Enter newline)"
            };
            spans.push(MixedTextContent::new(" ").invert());
            spans.push(MixedTextContent::new(placeholder).color(COLOR_DIM));
        } else {
            let is_cursor_row = row_idx == cur_row;
            spans.extend(render_line_with_pills_and_cursor(line, is_cursor_row, cur_col));
        }

        input_rows.push(
            element! {
                MixedText(contents: spans, wrap: TextWrap::Wrap)
            }
            .into_any(),
        );
    }

    let hint_el = local_hint.map(|hint| {
        element! {
            Text(content: sanitize_terminal_text(hint), color: COLOR_WARN)
        }
        .into_any()
    });

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            #(popup_el)
            Text(content: rule.clone(), color: COLOR_DIM)
            View(flex_direction: FlexDirection::Column) {
                #(input_rows)
            }
            #(hint_el)
            Text(content: rule, color: COLOR_DIM)
        }
    }
    .into_any()
}

fn render_line_with_pills_and_cursor(
    line: &str,
    is_cursor_row: bool,
    cur_col: usize,
) -> Vec<MixedTextContent> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        if is_cursor_row && i == cur_col {
            out.push(MixedTextContent::new(chars[i].to_string()).invert());
            i += 1;
            continue;
        }
        // Highlight `[Pasted text #...]` pills inline.
        let remaining: String = chars[i..].iter().collect();
        if remaining.starts_with("[Pasted text #")
            && let Some(end_rel) = remaining.find(']')
        {
            let pill_str = &remaining[..=end_rel];
            let pill_len = pill_str.chars().count();
            if !is_cursor_row || cur_col < i || cur_col >= i + pill_len {
                out.push(
                    MixedTextContent::new(pill_str)
                        .color(ACCENT_PILL)
                        .weight(Weight::Bold),
                );
                i += pill_len;
                continue;
            }
        }
        out.push(MixedTextContent::new(chars[i].to_string()).color(COLOR_TEXT));
        i += 1;
    }

    if is_cursor_row && cur_col >= chars.len() {
        out.push(MixedTextContent::new(" ").invert());
    }
    if out.is_empty() {
        out.push(MixedTextContent::new(""));
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{cut}…")
}
