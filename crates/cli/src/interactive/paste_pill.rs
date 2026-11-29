use crate::i18n::{Locale, TextKey, tr};

/// Single collapsed paste entry stored alongside the composer input buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastePill {
    pub display: String,
    pub raw_text: String,
}

/// Normalizes CRLF/CR line endings into `\n`.
pub fn normalize_paste(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

/// Returns `true` when normalized pasted text meets the pill threshold (`>= 5` lines or `>= 300` chars).
pub fn should_collapse_paste(normalized: &str) -> bool {
    normalized.split('\n').count() >= 5 || normalized.chars().count() >= 300
}

/// Formats the localized composer capsule `[📋 Pasted N lines · Backspace to remove]`.
pub fn format_pill_label(line_count: usize, locale: Locale) -> String {
    tr(locale, TextKey::PastePillLabelFmt).replace("{lines}", &line_count.to_string())
}

/// Inserts pasted text into `input`, collapsing to a pill when above threshold.
pub fn insert_pasted_text(
    input: &mut String,
    cursor_byte: &mut usize,
    pills: &mut Vec<PastePill>,
    raw_text: &str,
    locale: Locale,
) {
    let normalized = normalize_paste(raw_text);
    if !should_collapse_paste(&normalized) {
        let pos = (*cursor_byte).min(input.len());
        input.insert_str(pos, &normalized);
        *cursor_byte = pos + normalized.len();
        return;
    }

    let line_count = normalized.split('\n').count().max(1);
    let base_label = format_pill_label(line_count, locale);
    let mut display = base_label.clone();
    let mut suffix = 2usize;
    while pills.iter().any(|p| p.display == display) || input.contains(&display) {
        display = format!("{base_label} #{suffix}");
        suffix += 1;
    }

    let pos = (*cursor_byte).min(input.len());
    input.insert_str(pos, &display);
    *cursor_byte = pos + display.len();
    pills.push(PastePill {
        display,
        raw_text: normalized,
    });
}

/// Handles atomic Backspace deletion when the cursor is inside or immediately after a pill.
/// Returns `true` if a pill was deleted.
pub fn try_backspace_pill(
    input: &mut String,
    cursor_byte: &mut usize,
    pills: &mut Vec<PastePill>,
) -> bool {
    let cur = (*cursor_byte).min(input.len());
    if cur == 0 || pills.is_empty() {
        return false;
    }

    let mut matched: Option<(usize, usize, usize)> = None;
    for (pill_idx, pill) in pills.iter().enumerate() {
        let mut search_from = 0usize;
        while let Some(rel) = input[search_from..].find(&pill.display) {
            let start = search_from + rel;
            let end = start + pill.display.len();
            if cur > start && cur <= end {
                matched = Some((pill_idx, start, end));
                break;
            }
            search_from = end;
        }
        if matched.is_some() {
            break;
        }
    }

    if let Some((pill_idx, start, end)) = matched {
        input.drain(start..end);
        *cursor_byte = start;
        pills.remove(pill_idx);
        return true;
    }
    false
}

/// Expands all paste pills in `input` back to their full `raw_text` payloads and resets state.
pub fn take_expanded_text(
    input: &mut String,
    cursor_byte: &mut usize,
    pills: &mut Vec<PastePill>,
) -> String {
    let mut text = std::mem::take(input);
    *cursor_byte = 0;
    // Anchor every pill on the *un-expanded* buffer, then splice from the end so earlier offsets
    // stay valid. Searching the already-expanded text let a label occurring inside another
    // pill's payload hijack the replacement.
    let mut anchors: Vec<(usize, &PastePill)> = pills
        .iter()
        .filter_map(|pill| text.find(&pill.display).map(|pos| (pos, pill)))
        .collect();
    anchors.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
    for (pos, pill) in anchors {
        text.replace_range(pos..pos + pill.display.len(), &pill.raw_text);
    }
    pills.clear();
    text
}
