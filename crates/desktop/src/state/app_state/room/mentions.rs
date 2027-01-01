//! Room `@handle` / `@all` mention parsing and context chip formatting.

use super::ParsedRoomTargets;
use super::super::*;

pub(super) fn format_context_chip_header(chips: &[ContextChip]) -> String {
    if chips.is_empty() {
        return String::new();
    }
    let refs: Vec<String> = chips
        .iter()
        .map(|c| match c.kind {
            ContextChipKind::Image => {
                let clean = c.label.trim_start_matches('@');
                if c.detail.is_empty() || c.detail == clean {
                    format!("Image {clean}")
                } else {
                    format!("Image {clean} ({})", c.detail)
                }
            }
            ContextChipKind::Skill => {
                let name = c.label.trim_start_matches('$');
                format!("@skill:{name}")
            }
            ContextChipKind::Asset => {
                let clean = c.label.trim_start_matches('@');
                if !c.detail.is_empty() && is_image_path(&c.detail) {
                    format!("Image {clean} ({})", c.detail)
                } else if c.detail.is_empty() || c.detail == clean {
                    format!("@asset:{clean}")
                } else {
                    format!("@asset:{clean} ({})", c.detail)
                }
            }
            ContextChipKind::WebPage => {
                let clean = c.label.trim();
                if c.detail.is_empty() || c.detail == clean {
                    format!("[Web: {clean}]")
                } else if clean.is_empty() {
                    format!("@web ({})", c.detail)
                } else {
                    format!("[Web: {clean} ({})]", c.detail)
                }
            }
            _ => {
                let clean = c.label.trim_start_matches('@');
                if c.detail.is_empty() || c.detail == clean || c.detail == "Workspace file" {
                    format!("@{clean}")
                } else {
                    format!("@{clean} ({})", c.detail)
                }
            }
        })
        .collect();
    format!("[Attached context: {}]\n\n", refs.join(", "))
}


/// Pure parser extracting `@handle` and `@all` targets from user prompt text.
///
/// - Case-insensitive match against `participants` handles.
/// - Recognizes `@all` and `@everyone` as broadcasts covering every participant.
/// - Ignores mentions inside fenced code blocks (```` ``` ```` / `~~~`), closed inline backtick
///   spans, email addresses (`user@example.com`), and file paths (`@src/main.rs`).
#[must_use]
pub fn parse_room_mentions(text: &str, participants: &[RoomParticipant]) -> ParsedRoomTargets {
    let mut out = ParsedRoomTargets::default();
    let mut active_fence: Option<(char, usize)> = None;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len)) = active_fence {
            let count = trimmed.chars().take_while(|&c| c == fence_ch).count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                active_fence = None;
            }
            continue;
        }
        if let Some(first) = trimmed.chars().next()
            && (first == '`' || first == '~')
        {
            let count = trimmed.chars().take_while(|&c| c == first).count();
            // Per CommonMark, backtick fence info strings cannot contain backticks
            // (so single-line ```` ```@coder``` ```` stays inline code rather than an unclosed fence).
            let rest = &trimmed[count..];
            if count >= 3 && (first == '~' || !rest.contains('`')) {
                active_fence = Some((first, count));
                continue;
            }
        }

        scan_line_for_mentions(line, participants, &mut out);
    }

    if out.broadcast_all {
        out.member_ids = participants.iter().map(|p| p.id.clone()).collect();
        out.handles = participants.iter().map(|p| p.handle.clone()).collect();
    }
    out
}

fn scan_line_for_mentions(
    line: &str,
    participants: &[RoomParticipant],
    out: &mut ParsedRoomTargets,
) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        let (_, ch) = chars[idx];
        // Skip closed inline code spans matching exact opening backtick run length (`...`, ``...``).
        if ch == '`' {
            let mut open_len = 1usize;
            while idx + open_len < chars.len() && chars[idx + open_len].1 == '`' {
                open_len += 1;
            }
            let mut scan = idx + open_len;
            let mut closed_at: Option<usize> = None;
            while scan < chars.len() {
                if chars[scan].1 == '`' {
                    let mut run = 1usize;
                    while scan + run < chars.len() && chars[scan + run].1 == '`' {
                        run += 1;
                    }
                    if run == open_len {
                        closed_at = Some(scan + run);
                        break;
                    }
                    scan += run;
                } else {
                    scan += 1;
                }
            }
            if let Some(next_idx) = closed_at {
                idx = next_idx;
            } else {
                idx += open_len;
            }
            continue;
        }
        if ch != '@' {
            idx += 1;
            continue;
        }
        let prev_char = idx.checked_sub(1).map(|i| chars[i].1);
        let preceded_by_ident_or_email = prev_char.is_some_and(|p| {
            p.is_ascii_alphanumeric() || matches!(p, '_' | '.' | '+' | '%' | '-' | '/' | ':')
        });
        if preceded_by_ident_or_email {
            idx += 1;
            continue;
        }

        let start = idx + 1;
        let mut end = start;
        while end < chars.len() {
            let c = chars[end].1;
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                end += 1;
            } else {
                break;
            }
        }
        if end == start {
            idx += 1;
            continue;
        }

        // Ignore file path mentions (`@src/main.rs`) and domain/extension suffixes (`@foo.toml`).
        let next_char = chars.get(end).map(|(_, c)| *c);
        let next_next_char = chars.get(end + 1).map(|(_, c)| *c);
        let looks_like_path_or_domain = matches!(next_char, Some('/' | '\\'))
            || (next_char == Some('.') && next_next_char.is_some_and(|c| c.is_ascii_alphanumeric()));
        if looks_like_path_or_domain {
            idx = end;
            continue;
        }

        let start_byte = chars[start].0;
        let end_byte = chars.get(end).map_or(line.len(), |(b, _)| *b);
        let raw_token = &line[start_byte..end_byte];
        let lower = raw_token.to_ascii_lowercase();
        if matches!(lower.as_str(), "all" | "everyone") {
            out.broadcast_all = true;
        } else if let Some(member) = participants
            .iter()
            .find(|p| p.handle.eq_ignore_ascii_case(&lower))
            && !out.member_ids.iter().any(|id| id == &member.id)
        {
            out.member_ids.push(member.id.clone());
            out.handles.push(member.handle.clone());
        }
        idx = end;
    }
}

pub(super) fn task_label_slug(raw_text: &str) -> Option<String> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw_text.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 28 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

