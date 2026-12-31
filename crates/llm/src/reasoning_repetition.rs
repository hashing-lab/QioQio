//! Streaming, domain-agnostic structural repetition detector for `PureReasoning` streams.
//!
//! Masks numeric tokens and short inline literals into normalized structural skeletons and tracks
//! a bounded sliding window of completed segments. Once `warmup_chars` of pure reasoning have
//! elapsed without emitting any substantive text or tool call, repetitive numeric enumeration or
//! multi-line iterative simulation triggers early salvage without relying on any domain-specific
//! vocabulary or keyword lists.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

/// Pure-reasoning character warmup before repetition detection can fire (`0` disables detector).
pub const DEFAULT_REPETITION_WARMUP_CHARS: usize = 6_000;
/// Bounded sliding window of recent non-trivial segments inspected for repetition.
pub const DEFAULT_REPETITION_WINDOW_SEGMENTS: usize = 24;
/// Minimum occurrences of the same numeric-bearing skeleton inside the window to trigger.
pub const DEFAULT_REPETITION_MIN_SINGLE_REPEATS: usize = 8;
/// Minimum numeric-bearing segments required before the low-uniqueness ratio rule evaluates.
pub const DEFAULT_REPETITION_MIN_NUMERIC_SEGMENTS: usize = 12;
/// Maximum percentage (`0..=100`) of unique numeric skeletons allowed in a full window before
/// flagging multi-line alternating simulation loops.
pub const DEFAULT_REPETITION_MAX_UNIQUE_RATIO_PCT: u8 = 35;

const MIN_SEGMENT_CHARS: usize = 10;
const MIN_PROSE_SKELETON_CHARS: usize = 12;
const MAX_PROSE_UNIQUE_RATIO_PCT: usize = 25;
const INLINE_COMMA_SPLIT_THRESHOLD: usize = 120;
const MAX_PENDING_SEGMENT_CHARS: usize = 512;
const MAX_SKELETON_CHARS: usize = 96;

/// Typed configuration for [`ReasoningRepetitionDetector`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepetitionDetectorConfig {
    /// Minimum cumulative pure-reasoning chars before repetition detection activates (`0` disables).
    pub warmup_chars: usize,
    pub window_segments: usize,
    pub min_single_skeleton_repeats: usize,
    pub min_numeric_segments_for_ratio: usize,
    pub max_unique_ratio_pct: u8,
}

impl Default for RepetitionDetectorConfig {
    fn default() -> Self {
        Self {
            warmup_chars: DEFAULT_REPETITION_WARMUP_CHARS,
            window_segments: DEFAULT_REPETITION_WINDOW_SEGMENTS,
            min_single_skeleton_repeats: DEFAULT_REPETITION_MIN_SINGLE_REPEATS,
            min_numeric_segments_for_ratio: DEFAULT_REPETITION_MIN_NUMERIC_SEGMENTS,
            max_unique_ratio_pct: DEFAULT_REPETITION_MAX_UNIQUE_RATIO_PCT,
        }
    }
}

impl RepetitionDetectorConfig {
    pub fn disabled() -> Self {
        Self {
            warmup_chars: 0,
            ..Self::default()
        }
    }

    pub fn is_enabled(self) -> bool {
        self.warmup_chars > 0 && self.window_segments > 0 && self.min_single_skeleton_repeats > 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Word(String),
    Num,
    NumSeq,
    Quoted,
    Punct(char),
    Space,
}

/// Converts a raw reasoning segment into `(structural_skeleton, has_numeric_token)`.
/// Returns `None` for trivially short or empty segments.
pub(crate) fn skeletonize_segment(raw: &str) -> Option<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.chars().count() < MIN_SEGMENT_CHARS {
        return None;
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut tokens: Vec<Tok> = Vec::with_capacity(chars.len() / 2);
    let mut i = 0usize;
    let mut has_numeric = false;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            if !matches!(tokens.last(), Some(Tok::Space) | None) {
                tokens.push(Tok::Space);
            }
            i += 1;
            continue;
        }
        // Collapse 1-2 char quoted literals (`'a'`, `'8'`, `","`) so per-row character printouts
        // share one structural skeleton.
        if (ch == '\'' || ch == '"') && i + 2 < chars.len() {
            let mut close = None;
            for offset in 2..=3 {
                if i + offset < chars.len() && chars[i + offset] == ch {
                    close = Some(i + offset);
                    break;
                }
            }
            if let Some(end_idx) = close {
                tokens.push(Tok::Quoted);
                i = end_idx + 1;
                continue;
            }
        }
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            let mut word_has_digit = false;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                if chars[i].is_ascii_digit() {
                    word_has_digit = true;
                }
                i += 1;
            }
            if word_has_digit {
                has_numeric = true;
                tokens.push(Tok::Num);
            } else {
                let word: String = chars[start..i]
                    .iter()
                    .map(char::to_ascii_lowercase)
                    .collect();
                tokens.push(Tok::Word(word));
            }
            continue;
        }
        tokens.push(Tok::Punct(ch));
        i += 1;
    }

    // Fold 1-2 char pure ASCII tokens directly sandwiched between numeric tokens (e.g., short
    // fixed-width alphanumeric entries inside a numeric vector) into `Tok::Num`.
    fn non_space_prev(toks: &[Tok], idx: usize) -> Option<&Tok> {
        toks[..idx].iter().rev().find(|t| !matches!(t, Tok::Space))
    }
    fn non_space_next(toks: &[Tok], idx: usize) -> Option<&Tok> {
        toks[idx + 1..].iter().find(|t| !matches!(t, Tok::Space))
    }
    let mut folded = tokens.clone();
    for idx in 0..tokens.len() {
        if let Tok::Word(w) = &tokens[idx]
            && w.len() <= 2
            && w.is_ascii()
            && matches!(non_space_prev(&tokens, idx), Some(Tok::Num))
            && matches!(non_space_next(&tokens, idx), Some(Tok::Num))
        {
            folded[idx] = Tok::Num;
            has_numeric = true;
        }
    }

    // Collapse consecutive numeric runs separated only by spaces or commas into `Tok::NumSeq`.
    let mut collapsed: Vec<Tok> = Vec::with_capacity(folded.len());
    let mut idx = 0usize;
    while idx < folded.len() {
        if matches!(folded[idx], Tok::Num) {
            let mut end = idx + 1;
            let mut count = 1usize;
            while end < folded.len() {
                let mut probe = end;
                while probe < folded.len()
                    && matches!(folded[probe], Tok::Space | Tok::Punct(','))
                {
                    probe += 1;
                }
                if probe < folded.len() && matches!(folded[probe], Tok::Num) {
                    count += 1;
                    end = probe + 1;
                } else {
                    break;
                }
            }
            if count >= 2 {
                collapsed.push(Tok::NumSeq);
            } else {
                collapsed.push(Tok::Num);
            }
            idx = end;
        } else {
            collapsed.push(folded[idx].clone());
            idx += 1;
        }
    }

    let mut out = String::new();
    for tok in collapsed {
        match tok {
            Tok::Word(w) => out.push_str(&w),
            Tok::Num => out.push('#'),
            Tok::NumSeq => out.push_str("#*"),
            Tok::Quoted => out.push('_'),
            Tok::Punct(p) => out.push(p),
            Tok::Space => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
        }
        if out.chars().count() >= MAX_SKELETON_CHARS {
            break;
        }
    }
    let skeleton = out.trim().to_owned();
    if skeleton.len() < 4 {
        return None;
    }
    Some((skeleton, has_numeric))
}

/// Bounded streaming detector for repetitive numeric enumeration / manual state simulation.
pub(crate) struct ReasoningRepetitionDetector {
    config: RepetitionDetectorConfig,
    pending: String,
    pending_chars: usize,
    window: VecDeque<(String, bool)>,
}

impl ReasoningRepetitionDetector {
    pub(crate) fn new(config: RepetitionDetectorConfig) -> Self {
        let cap = config.window_segments.min(128);
        Self {
            config,
            pending: String::new(),
            pending_chars: 0,
            window: VecDeque::with_capacity(cap),
        }
    }

    /// Consumes a streaming reasoning delta and returns `true` when repetitive simulation is
    /// detected after `config.warmup_chars`.
    pub(crate) fn push(&mut self, delta: &str, total_reasoning_chars: usize) -> bool {
        if !self.config.is_enabled() {
            return false;
        }
        for ch in delta.chars() {
            let should_flush = ch == '\n'
                || ch == ';'
                || (ch == ',' && self.pending_chars >= INLINE_COMMA_SPLIT_THRESHOLD)
                || self.pending_chars >= MAX_PENDING_SEGMENT_CHARS;
            if should_flush {
                if self.flush_pending(total_reasoning_chars) {
                    return true;
                }
                if !matches!(ch, '\n' | ';' | ',') {
                    self.pending.push(ch);
                    self.pending_chars += 1;
                }
            } else {
                self.pending.push(ch);
                self.pending_chars += 1;
            }
        }
        false
    }

    fn flush_pending(&mut self, total_reasoning_chars: usize) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        let seg = std::mem::take(&mut self.pending);
        self.pending_chars = 0;
        let Some(entry) = skeletonize_segment(&seg) else {
            return false;
        };
        if self.window.len() == self.config.window_segments {
            self.window.pop_front();
        }
        self.window.push_back(entry);
        if total_reasoning_chars < self.config.warmup_chars {
            return false;
        }
        self.is_repetitive()
    }

    fn is_repetitive(&self) -> bool {
        let mut numeric_counts: HashMap<&str, usize> = HashMap::new();
        let mut prose_counts: HashMap<&str, usize> = HashMap::new();
        let mut numeric_total = 0usize;
        let mut prose_total = 0usize;
        for (skel, has_num) in &self.window {
            if *has_num {
                numeric_total += 1;
                let c = numeric_counts.entry(skel.as_str()).or_insert(0);
                *c += 1;
                if *c >= self.config.min_single_skeleton_repeats {
                    return true;
                }
            }
            if skel.chars().count() >= MIN_PROSE_SKELETON_CHARS {
                prose_total += 1;
                let c = prose_counts.entry(skel.as_str()).or_insert(0);
                *c += 1;
                if *c >= self.config.min_single_skeleton_repeats {
                    return true;
                }
            }
        }
        if self.window.len() >= self.config.window_segments && self.config.max_unique_ratio_pct > 0
        {
            if numeric_total >= self.config.min_numeric_segments_for_ratio {
                let unique = numeric_counts.len();
                if unique.saturating_mul(100)
                    <= numeric_total.saturating_mul(usize::from(self.config.max_unique_ratio_pct))
                {
                    return true;
                }
            }
            if prose_total >= self.config.min_numeric_segments_for_ratio {
                let unique = prose_counts.len();
                let prose_cap =
                    MAX_PROSE_UNIQUE_RATIO_PCT.min(usize::from(self.config.max_unique_ratio_pct));
                if unique.saturating_mul(100) <= prose_total.saturating_mul(prose_cap) {
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repetitive_numeric_rows_collapse_to_identical_skeleton_and_trigger_after_warmup() {
        let mut det = ReasoningRepetitionDetector::new(RepetitionDetectorConfig {
            warmup_chars: 100,
            window_segments: 24,
            min_single_skeleton_repeats: 8,
            min_numeric_segments_for_ratio: 12,
            max_unique_ratio_pct: 35,
        });
        let mut total = 0usize;
        let mut fired = false;
        for k in 0..12 {
            let line = format!("row {k}: 12 34 ab 56 78 -> val={}\n", k + 40);
            total += line.len();
            if det.push(&line, total) {
                fired = true;
                break;
            }
        }
        assert!(fired, "repetitive numeric rows must trigger early stop");
    }

    #[test]
    fn alternating_two_line_simulation_triggers_via_unique_ratio() {
        let mut det = ReasoningRepetitionDetector::new(RepetitionDetectorConfig {
            warmup_chars: 100,
            window_segments: 16,
            min_single_skeleton_repeats: 10,
            min_numeric_segments_for_ratio: 12,
            max_unique_ratio_pct: 35,
        });
        let mut total = 0usize;
        let mut fired = false;
        for step in 0..10 {
            let pair = format!(
                "case {step}: input = {} -> next = {}\ncheck {step}: diff = {} status = ok\n",
                step * 3 + 1,
                step * 5 + 2,
                step + 7
            );
            total += pair.len();
            if det.push(&pair, total) {
                fired = true;
                break;
            }
        }
        assert!(
            fired,
            "two-line alternating numeric simulation must trigger via unique ratio"
        );
    }

    #[test]
    fn normal_structured_reasoning_prose_does_not_false_trigger() {
        let mut det = ReasoningRepetitionDetector::new(RepetitionDetectorConfig {
            warmup_chars: 50,
            ..RepetitionDetectorConfig::default()
        });
        let prose = [
            "1. First check the entry module configuration and inspect startup flags.\n",
            "2. Next examine how the request router binds incoming paths to handlers.\n",
            "3. Verify whether middleware layer 2 validates session expiry cleanly.\n",
            "4. Compare the serialization schema in version 3 against the stored fixture.\n",
            "5. Trace the error handling branch when connection pool size reaches 16.\n",
            "6. Inspect cache eviction order when entry count crosses 128 items.\n",
            "7. Confirm retry backoff intervals stay bounded below 30 seconds.\n",
            "8. Review log redaction behavior for structured fields on exit code 1.\n",
            "9. Check thread pool shutdown coordination across 4 worker queues.\n",
            "10. Validate deterministic sorting order for merged result sets.\n",
        ];
        let mut total = 0usize;
        for _ in 0..3 {
            for (idx, line) in prose.iter().enumerate() {
                let unique_line = format!("round {idx} detail: {line}");
                total += unique_line.len();
                assert!(
                    !det.push(&unique_line, total),
                    "normal analytical prose must never false-trigger repetition detector"
                );
            }
        }
    }

    #[test]
    fn disabled_config_never_triggers() {
        let mut det = ReasoningRepetitionDetector::new(RepetitionDetectorConfig::disabled());
        let mut total = 0usize;
        for k in 0..30 {
            let line = format!("item {k}: 10 20 30 = {}\n", k + 1);
            total += line.len();
            assert!(!det.push(&line, total));
        }
    }

    #[test]
    fn repetitive_pure_prose_loops_without_digits_trigger_early_stop() {
        let mut det = ReasoningRepetitionDetector::new(RepetitionDetectorConfig {
            warmup_chars: 100,
            ..RepetitionDetectorConfig::default()
        });
        let mut total = 0usize;
        let mut fired = false;
        for _ in 0..12 {
            let chunk = "Actually, let me reconsider the plan carefully.\nMaking the tool call now.\n";
            total += chunk.len();
            if det.push(chunk, total) {
                fired = true;
                break;
            }
        }
        assert!(
            fired,
            "pure-prose repetition collapse without numeric tokens must trigger early stop"
        );
    }
}
