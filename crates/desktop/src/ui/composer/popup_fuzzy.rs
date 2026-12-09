use std::ops::Range;

use crate::state::ComposerPopupKind;

/// Result of detecting an active autocomplete trigger token at the end of the composer input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetectedPopupTrigger {
    pub kind: ComposerPopupKind,
    pub query: String,
    pub token_range: Range<usize>,
}

/// Result of scoring a Codex-style subsequence fuzzy match with UTF-8 safe byte highlight ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FuzzyMatch {
    pub score: i32,
    pub ranges: Vec<Range<usize>>,
}

/// Detects an active `@`, `/`, `$`, or `#` trigger at the end of `text`.
///
/// Trailing whitespace immediately dismisses the popup so pressing Space exits autocomplete,
/// and `/` only triggers when starting at byte 0 so paths like `/etc/hosts` mid-sentence never popup.
pub(crate) fn detect_composer_popup_trigger(text: &str) -> Option<DetectedPopupTrigger> {
    if text.is_empty() || text.chars().last().is_some_and(char::is_whitespace) {
        return None;
    }

    let start = text
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    let token = &text[start..];
    let token_range = start..text.len();

    if start == 0
        && let Some(query) = token.strip_prefix('/')
    {
        return Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::SlashCommand,
            query: query.to_owned(),
            token_range,
        });
    }
    if let Some(query) = token.strip_prefix('@') {
        return Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::MentionFile,
            query: query.to_owned(),
            token_range,
        });
    }
    if let Some(query) = token.strip_prefix('$') {
        return Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::Skill,
            query: query.to_owned(),
            token_range,
        });
    }
    if let Some(query) = token.strip_prefix('#') {
        return Some(DetectedPopupTrigger {
            kind: ComposerPopupKind::PullRequest,
            query: query.to_owned(),
            token_range,
        });
    }
    None
}

/// Codex-inspired DP subsequence fuzzy matcher (case-insensitive, UTF-8 / CJK safe).
///
/// Prefers exact matches, start-of-string prefixes, path/word boundary hits (`/` `_` `-` `.` `:`
/// and CamelCase), consecutive character runs, compact spans, and shorter candidates.
pub(crate) fn fuzzy_match_scored(haystack: &str, query: &str) -> Option<FuzzyMatch> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            ranges: Vec::new(),
        });
    }

    let query_chars: Vec<char> = trimmed
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect();
    if query_chars.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            ranges: Vec::new(),
        });
    }

    #[derive(Clone, Copy)]
    struct HayChar {
        start: usize,
        end: usize,
        orig: char,
        lower: char,
    }

    let hay: Vec<HayChar> = haystack
        .char_indices()
        .map(|(start, orig)| HayChar {
            start,
            end: start + orig.len_utf8(),
            orig,
            lower: orig.to_lowercase().next().unwrap_or(orig),
        })
        .collect();

    let m = query_chars.len();
    let n = hay.len();
    if m > n {
        return None;
    }

    // Fast O(n) subsequence pre-check to reject non-matches without allocating DP tables.
    let mut qi = 0usize;
    for hc in &hay {
        if hc.lower == query_chars[qi] {
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if qi < m {
        return None;
    }

    let mut boundary_bonus = vec![0i32; n];
    for j in 0..n {
        boundary_bonus[j] = if j == 0 {
            24
        } else {
            let prev = hay[j - 1].orig;
            if matches!(prev, '/' | '\\' | '_' | '-' | '.' | ':' | ' ') {
                24
            } else if prev.is_lowercase() && hay[j].orig.is_uppercase() {
                14
            } else {
                0
            }
        };
    }

    const NEG_INF: i32 = i32::MIN / 4;
    const PREFIX_START_BONUS: i32 = 30;
    const CONSECUTIVE_BONUS: i32 = 18;
    const GAP_PENALTY_PER_CHAR: i32 = 2;

    let mut dp = vec![NEG_INF; m * n];
    let mut prev_col = vec![usize::MAX; m * n];

    let q0 = query_chars[0];
    for j in 0..n {
        if hay[j].lower == q0 {
            let prefix = if j == 0 { PREFIX_START_BONUS } else { 0 };
            let lead_penalty = (j as i32) / 4;
            dp[j] = boundary_bonus[j] + prefix - lead_penalty;
        }
    }

    for (i, &qc) in query_chars.iter().enumerate().skip(1) {
        let prev_row = (i - 1) * n;
        let cur_row = i * n;
        let mut best_gap_key = NEG_INF;
        let mut best_gap_k = usize::MAX;

        for j in i..n {
            if j >= 2 {
                let k = j - 2;
                let prev_score = dp[prev_row + k];
                if prev_score > NEG_INF / 2 {
                    let key = prev_score + GAP_PENALTY_PER_CHAR * (k as i32);
                    if key > best_gap_key {
                        best_gap_key = key;
                        best_gap_k = k;
                    }
                }
            }

            if hay[j].lower != qc {
                continue;
            }

            let mut best = NEG_INF;
            let mut chosen_k = usize::MAX;

            let adj_prev = dp[prev_row + (j - 1)];
            if adj_prev > NEG_INF / 2 {
                let cand = adj_prev + CONSECUTIVE_BONUS + boundary_bonus[j];
                if cand > best {
                    best = cand;
                    chosen_k = j - 1;
                }
            }

            if best_gap_k != usize::MAX {
                let cand =
                    best_gap_key - GAP_PENALTY_PER_CHAR * ((j - 1) as i32) + boundary_bonus[j];
                if cand > best {
                    best = cand;
                    chosen_k = best_gap_k;
                }
            }

            dp[cur_row + j] = best;
            prev_col[cur_row + j] = chosen_k;
        }
    }

    let last_row = (m - 1) * n;
    let mut best_end_j = usize::MAX;
    let mut best_score = NEG_INF;
    for j in (m - 1)..n {
        if dp[last_row + j] > best_score {
            best_score = dp[last_row + j];
            best_end_j = j;
        }
    }
    if best_end_j == usize::MAX || best_score <= NEG_INF / 2 {
        return None;
    }

    let mut positions = vec![0usize; m];
    let mut cur_j = best_end_j;
    for i in (0..m).rev() {
        positions[i] = cur_j;
        if i > 0 {
            cur_j = prev_col[i * n + cur_j];
            if cur_j == usize::MAX {
                return None;
            }
        }
    }

    let mut ranges: Vec<Range<usize>> = Vec::with_capacity(m);
    for &pos in &positions {
        let r = hay[pos].start..hay[pos].end;
        if let Some(last) = ranges.last_mut()
            && last.end == r.start
        {
            last.end = r.end;
        } else {
            ranges.push(r);
        }
    }

    let exact_bonus = if m == n { 40 } else { 0 };
    let length_penalty = (n as i32) / 6;

    Some(FuzzyMatch {
        score: best_score + exact_bonus - length_penalty,
        ranges,
    })
}

/// Shifts highlight byte ranges by `offset` (used when highlighting after a leading `/` or `$`).
pub(crate) fn shift_ranges(ranges: Vec<Range<usize>>, offset: usize) -> Vec<Range<usize>> {
    ranges
        .into_iter()
        .map(|r| (r.start + offset)..(r.end + offset))
        .collect()
}

/// Splits full-path highlight byte ranges across `(dir_prefix, basename)` at `split_at`.
pub(crate) fn split_path_highlights(
    ranges: &[Range<usize>],
    split_at: usize,
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut dir_hl = Vec::new();
    let mut base_hl = Vec::new();
    for r in ranges {
        if r.end <= split_at {
            dir_hl.push(r.clone());
        } else if r.start >= split_at {
            base_hl.push((r.start - split_at)..(r.end - split_at));
        } else {
            dir_hl.push(r.start..split_at);
            base_hl.push(0..(r.end - split_at));
        }
    }
    (dir_hl, base_hl)
}
