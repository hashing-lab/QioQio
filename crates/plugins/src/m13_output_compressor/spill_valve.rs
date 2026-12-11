//! Lossless physical spill valve ("dumb-pipe") for `M13` (`OutputCompressorPlugin`).
//!
//! Guarantees:
//! - Any printable, non-minified tool output `<= max_bytes` (default `16 KB`) with no single
//!   line exceeding `max_line_bytes` (default `4,000` bytes) passes through **100% byte-identical**
//!   (never mutating HTML comments, hidden inputs, inline scripts, or stack traces).
//! - Oversized, binary, or minified outputs spill 100% of raw bytes to `.qioqio/spills/` and
//!   return a lossless Head (`80` lines) + Tail (`40` lines) slice (or safe UTF-8 char slice for
//!   single-line minified blobs) plus the canonical `[Spill: <path> | <bytes>B | <lines>L | <hint>]`
//!   pointer parsed by `M05`.

use std::sync::OnceLock;

use regex::Regex;

pub const DEFAULT_PASSTHROUGH_MAX_BYTES: usize = 16_384;
pub const DEFAULT_MAX_LINE_BYTES: usize = 4_000;
pub const VALVE_HEAD_LINES: usize = 80;
pub const VALVE_TAIL_LINES: usize = 40;
const VALVE_MINIFIED_HEAD_CHARS: usize = 1_500;
const VALVE_MINIFIED_TAIL_CHARS: usize = 600;

fn re_api_literal() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"["'](/(?:api|v[0-9]+|graphql|admin|auth|internal|rpc)[A-Za-z0-9_./:?=&%-]*)["']"#)
            .expect("api literal re")
    })
}

/// Returns `true` when `raw` contains NUL bytes or a high ratio of non-printable control bytes
/// (excluding `\t`, `\n`, `\r`, and ANSI CSI ESC `0x1b`).
pub fn contains_binary_garbage(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let mut ctrl = 0usize;
    for &b in sample {
        if b == 0 {
            return true;
        }
        if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x1b) {
            ctrl += 1;
        }
    }
    ctrl.saturating_mul(20) > sample.len()
}

/// Returns `true` when `raw` exceeds physical safety limits and must be spilled losslessly.
pub fn needs_physical_spill(raw: &str, max_bytes: usize, max_line_bytes: usize) -> bool {
    if raw.len() > max_bytes {
        return true;
    }
    if contains_binary_garbage(raw) {
        return true;
    }
    if max_line_bytes > 0 && raw.lines().any(|l| l.len() > max_line_bytes) {
        return true;
    }
    false
}

/// Passively inspects `raw` (zero mutation) to build a compact structural hint for `[Spill: ...]`.
pub fn detect_structural_hint(raw: &str) -> String {
    let sample_end = raw.floor_char_boundary(raw.len().min(65_536));
    let sample = &raw[..sample_end];
    let lower = sample.to_ascii_lowercase();

    let mut hints: Vec<String> = Vec::new();
    if contains_binary_garbage(sample) {
        hints.push("binary".to_owned());
    }
    if raw.lines().any(|l| l.len() > DEFAULT_MAX_LINE_BYTES) {
        hints.push("minified/long-line".to_owned());
    }
    if lower.contains("<form") {
        hints.push("<form>".to_owned());
    }
    if lower.contains("<script") {
        hints.push("<script>".to_owned());
    }
    if lower.contains("type=\"hidden\"") || lower.contains("type='hidden'") {
        hints.push("hidden-input".to_owned());
    }
    let api_count = re_api_literal().find_iter(sample).take(25).count();
    if api_count > 0 {
        hints.push(format!("{api_count} api-path literals"));
    }

    if hints.is_empty() {
        "inspect via read/rg".to_owned()
    } else {
        hints.join(", ")
    }
}

fn head_chars(s: &str, count: usize) -> String {
    s.chars().take(count).collect()
}

fn tail_chars(s: &str, count: usize) -> String {
    let total = s.chars().count();
    if total <= count {
        return s.to_owned();
    }
    s.chars().skip(total - count).collect()
}

/// Renders a verbatim Head (`VALVE_HEAD_LINES`) + Tail (`VALVE_TAIL_LINES`) preview for multi-line spills,
/// or a safe UTF-8 head/tail char slice when a single minified line exceeds `max_line_bytes`.
pub fn render_lossless_head_tail(raw: &str, max_line_bytes: usize) -> String {
    render_lossless_head_tail_with_lines(raw, max_line_bytes, VALVE_HEAD_LINES, VALVE_TAIL_LINES)
}

/// Same as [`render_lossless_head_tail`], with scenario-configurable head/tail line counts.
pub fn render_lossless_head_tail_with_lines(
    raw: &str,
    max_line_bytes: usize,
    head_lines: usize,
    tail_lines: usize,
) -> String {
    let has_long_line = max_line_bytes > 0 && raw.lines().any(|l| l.len() > max_line_bytes);
    if has_long_line {
        let total_chars = raw.chars().count();
        if total_chars <= VALVE_MINIFIED_HEAD_CHARS + VALVE_MINIFIED_TAIL_CHARS {
            return raw.to_owned();
        }
        let h = head_chars(raw, VALVE_MINIFIED_HEAD_CHARS);
        let t = tail_chars(raw, VALVE_MINIFIED_TAIL_CHARS);
        let omitted = total_chars.saturating_sub(VALVE_MINIFIED_HEAD_CHARS + VALVE_MINIFIED_TAIL_CHARS);
        return format!(
            "{h}\n... [{omitted} chars omitted from minified/long line; inspect spill via read/rg] ...\n{t}"
        );
    }

    let head_keep = head_lines.max(1);
    let tail_keep = tail_lines.max(1);
    let lines: Vec<&str> = raw.lines().collect();
    if lines.len() <= head_keep + tail_keep {
        return raw.to_owned();
    }
    let head = lines[..head_keep].join("\n");
    let tail = lines[lines.len() - tail_keep..].join("\n");
    let omitted = lines.len().saturating_sub(head_keep + tail_keep);
    format!("{head}\n... [{omitted} lines omitted] ...\n{tail}")
}
