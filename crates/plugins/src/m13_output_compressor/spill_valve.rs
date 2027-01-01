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

use std::borrow::Cow;

pub const DEFAULT_PASSTHROUGH_MAX_BYTES: usize = 16_384;
pub const DEFAULT_MAX_LINE_BYTES: usize = 4_000;
pub const VALVE_HEAD_LINES: usize = 80;
pub const VALVE_TAIL_LINES: usize = 40;
const VALVE_MINIFIED_HEAD_CHARS: usize = 1_500;
const VALVE_MINIFIED_TAIL_CHARS: usize = 600;

/// Losslessly normalizes terminal display artifacts on non-binary PTY output:
/// 1. Strips ANSI CSI (`ESC [ ... <0x40..=0x7e>`) and bounded OSC (`ESC ] ... (BEL | ESC \)`) sequences.
/// 2. Preserves `\r\n` verbatim while collapsing bare `\r` progress-bar overwrites on a line to
///    the final non-empty rendered frame (preventing hundreds of overwritten progress frames
///    from tripping `max_line_bytes` spills or inflating tokens).
///
/// Fast-path returns `Cow::Borrowed(raw)` with zero allocation when neither `\x1b` nor bare `\r`
/// appears in `raw`.
fn has_bare_cr(s: &str) -> bool {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return true;
        }
    }
    false
}

pub fn normalize_terminal_display(raw: &str) -> Cow<'_, str> {
    let has_esc = raw.contains('\x1b');
    let has_cr = has_bare_cr(raw);
    if !has_esc && !has_cr {
        return Cow::Borrowed(raw);
    }

    // Pass 1: strip ANSI CSI / OSC escape sequences while preserving valid UTF-8.
    let bytes = raw.as_bytes();
    let mut no_ansi = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut chunk_start = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i > chunk_start {
                no_ansi.push_str(&raw[chunk_start..i]);
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                // CSI sequence: ESC [ <ASCII params/intermediates 0x20..=0x3f>* <final 0x40..=0x7e>
                let mut j = i + 2;
                while j < bytes.len() && bytes[j] < 0x80 && !(0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                i = if j < bytes.len() && (0x40..=0x7e).contains(&bytes[j]) {
                    j + 1
                } else {
                    j
                };
                chunk_start = i;
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                // Bounded OSC sequence: ESC ] ... (BEL 0x07 | ST ESC \), never crossing `\n` or 512B
                // so a stray/unterminated `ESC ]` cannot swallow subsequent stdout.
                let mut j = i + 2;
                let max_j = (i + 2 + 512).min(bytes.len());
                let mut terminated = false;
                while j < max_j && bytes[j] != b'\n' {
                    if bytes[j] == 0x07 {
                        j += 1;
                        terminated = true;
                        break;
                    }
                    if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                        j += 2;
                        terminated = true;
                        break;
                    }
                    j += 1;
                }
                i = if terminated { j } else { i + 2 };
                chunk_start = i;
                continue;
            } else if i + 2 < bytes.len()
                && matches!(bytes[i + 1], b'(' | b')' | b'*' | b'+')
                && bytes[i + 2] < 0x80
            {
                // Charset designation: ESC ( B etc. (strictly ASCII)
                i += 3;
                chunk_start = i;
                continue;
            } else if i + 1 < bytes.len() && bytes[i + 1] < 0x80 {
                // Other 2-byte ASCII ESC sequence (e.g., ESC =, ESC >, ESC M)
                i += 2;
                chunk_start = i;
                continue;
            } else {
                // Bare trailing/non-ASCII ESC byte
                i += 1;
                chunk_start = i;
                continue;
            }
        }
        i += 1;
    }
    if chunk_start < raw.len() {
        no_ansi.push_str(&raw[chunk_start..]);
    }

    if !has_bare_cr(&no_ansi) {
        return Cow::Owned(no_ansi);
    }

    // Pass 2: preserve `\r\n` verbatim while collapsing bare `\r` progress-bar overwrites per line.
    let mut out = String::with_capacity(no_ansi.len());
    let mut segs = no_ansi.split('\n').peekable();
    let mut first = true;
    while let Some(raw_line) = segs.next() {
        if !first {
            out.push('\n');
        }
        first = false;
        let has_following_nl = segs.peek().is_some();
        let (line, had_crlf) = if has_following_nl {
            match raw_line.strip_suffix('\r') {
                Some(stripped) => (stripped, true),
                None => (raw_line, false),
            }
        } else {
            (raw_line, false)
        };
        if !line.contains('\r') {
            out.push_str(raw_line);
        } else {
            let rendered = line
                .rsplit('\r')
                .find(|seg| !seg.trim().is_empty())
                .unwrap_or("");
            out.push_str(rendered);
            if had_crlf {
                out.push('\r');
            }
        }
    }
    Cow::Owned(out)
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

/// Passively inspects purely physical properties of `raw` (binary bytes, single-line length)
/// with zero mutation and zero domain-specific keyword/HTML/API sniffing.
pub fn detect_structural_hint(raw: &str) -> String {
    detect_structural_hint_with_limit(raw, DEFAULT_MAX_LINE_BYTES)
}

pub fn detect_structural_hint_with_limit(raw: &str, max_line_bytes: usize) -> String {
    let sample_end = raw.floor_char_boundary(raw.len().min(65_536));
    let sample = &raw[..sample_end];

    let mut hints: Vec<&'static str> = Vec::new();
    if contains_binary_garbage(sample) {
        hints.push("binary");
    }
    let line_limit = if max_line_bytes == 0 {
        DEFAULT_MAX_LINE_BYTES
    } else {
        max_line_bytes
    };
    if raw.lines().any(|l| l.len() > line_limit) {
        hints.push("minified/long-line");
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

/// Returns `true` when `raw` contains embedded NUL/control bytes (so it spills losslessly),
/// yet its ANSI-stripped content is predominantly printable text (e.g., wire-protocol error
/// tracebacks, `/proc/*/cmdline`, or C-string debug output) where escaping control bytes
/// yields a safe, high-signal preview instead of blind omission.
fn is_mostly_printable_with_sparse_controls(raw: &str) -> bool {
    let sample_end = raw.floor_char_boundary(raw.len().min(4096));
    let normalized = normalize_terminal_display(&raw[..sample_end]);
    let s = normalized.as_ref();
    if s.is_empty() {
        return false;
    }
    let mut total_chars = 0usize;
    let mut printable_chars = 0usize;
    let mut ctrl_bytes = 0usize;
    for ch in s.chars() {
        total_chars += 1;
        if !ch.is_control() || matches!(ch, '\t' | '\n' | '\r') {
            printable_chars += 1;
        } else {
            ctrl_bytes += 1;
        }
    }
    total_chars > 0
        && printable_chars.saturating_mul(100) >= total_chars.saturating_mul(85)
        && ctrl_bytes.saturating_mul(10) <= total_chars
}

fn escape_sparse_control_chars(raw: &str) -> String {
    let normalized = normalize_terminal_display(raw);
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        if !ch.is_control() || matches!(ch, '\t' | '\n' | '\r') {
            out.push(ch);
        } else if (ch as u32) <= 0xFF {
            out.push_str(&format!("\\x{:02x}", ch as u32));
        } else {
            out.push_str(&format!("\\u{{{:x}}}", ch as u32));
        }
    }
    out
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
    if contains_binary_garbage(raw) {
        if is_mostly_printable_with_sparse_controls(raw) {
            let escaped = escape_sparse_control_chars(raw);
            let inner =
                render_lossless_head_tail_with_lines(&escaped, max_line_bytes, head_lines, tail_lines);
            return format!(
                "[note: embedded NUL/control bytes escaped for preview; raw bytes preserved in spill file]\n{inner}"
            );
        }
        return format!(
            "[binary/non-text output omitted ({} bytes); inspect spill file with appropriate binary/file tools]",
            raw.len()
        );
    }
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
        const MAX_INLINE_VALVE_CHARS: usize = 16 * 1024;
        if raw.len() <= MAX_INLINE_VALVE_CHARS {
            return raw.to_owned();
        }
        let h: String = raw.chars().take(VALVE_MINIFIED_HEAD_CHARS).collect();
        let t: String = raw
            .chars()
            .rev()
            .take(VALVE_MINIFIED_TAIL_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let omitted = raw.chars().count().saturating_sub(VALVE_MINIFIED_HEAD_CHARS + VALVE_MINIFIED_TAIL_CHARS);
        return format!(
            "{h}\n... [{omitted} chars omitted; inspect spill via read/rg] ...\n{t}"
        );
    }
    let head = lines[..head_keep].join("\n");
    let tail = lines[lines.len() - tail_keep..].join("\n");
    let omitted = lines.len().saturating_sub(head_keep + tail_keep);
    format!("{head}\n... [{omitted} lines omitted] ...\n{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_terminal_display_strips_ansi_and_collapses_cr_progress_bars() {
        assert!(matches!(
            normalize_terminal_display("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\nplain\n"),
            Cow::Borrowed(_)
        ));
        let raw = "\x1b[32mHTTP/1.1 200 OK\x1b[0m\r\nServer: test\r\n\r\n10%\r50%\r100% done\r\x1b]0;title\x07\n中文\x1b(中文";
        let cleaned = normalize_terminal_display(raw);
        assert_eq!(
            cleaned.as_ref(),
            "HTTP/1.1 200 OK\r\nServer: test\r\n\r\n100% done\r\n中文中文"
        );
        // Trailing bare `\r` without `\n` collapses cleanly without leaving a stray `\r`.
        assert_eq!(normalize_terminal_display("10%\r50%\r").as_ref(), "50%");
        // Unterminated OSC must NOT swallow stdout past newline.
        assert_eq!(
            normalize_terminal_display("head\x1b]unterminated\nkeep_me").as_ref(),
            "headunterminated\nkeep_me"
        );
    }

    #[test]
    fn sparse_nul_printable_traceback_renders_escaped_preview_while_true_binary_omits() {
        let traceback = "Traceback (most recent call last):\r\n  File \x1b[35m\"pg.py\"\x1b[0m, line 20\r\nException: SFATAL\x00VFATAL\x00Minvalid startup packet layout\x00\x00\r\n";
        assert!(contains_binary_garbage(traceback));
        let preview = render_lossless_head_tail(traceback, DEFAULT_MAX_LINE_BYTES);
        assert!(preview.contains("Minvalid startup packet layout"), "got: {preview}");
        assert!(preview.contains("\\x00"), "got: {preview}");
        assert!(!preview.contains("binary/non-text output omitted"));

        // True binary payload (dense NUL + control bytes) still gets omitted cleanly.
        let binary = "\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x03\x00\x01\x00\x00\x00\x04\x05\x06\x07\x08\x0b\x0c\x0e\x0f\x10\x11\x12\x13\x14";
        let bin_preview = render_lossless_head_tail(binary, DEFAULT_MAX_LINE_BYTES);
        assert!(bin_preview.contains("binary/non-text output omitted"), "got: {bin_preview}");
    }
}
