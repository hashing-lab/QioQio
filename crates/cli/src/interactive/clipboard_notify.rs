use std::time::Duration;

use base64::Engine as _;

use crate::interactive::history::{TranscriptEntry, TranscriptKind};

/// Default elapsed turn duration threshold (`15_000ms`) for idle bell + OSC 9 notifications.
pub const DEFAULT_IDLE_NOTIFY_MS: u64 = 15_000;

/// Resolves the idle notification threshold, honoring `QIOQIO_IDLE_NOTIFY_MS` if set.
pub fn idle_notify_threshold() -> Duration {
    std::env::var("QIOQIO_IDLE_NOTIFY_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(DEFAULT_IDLE_NOTIFY_MS))
}

/// Returns `true` when `bell_on_idle` is enabled and `elapsed` meets or exceeds the threshold.
pub fn should_notify_idle(elapsed: Duration, bell_on_idle: bool) -> bool {
    bell_on_idle && elapsed >= idle_notify_threshold()
}

/// Formats a terminal BEL (`\x07`) + OSC 9 desktop notification sequence with control chars sanitized.
pub fn format_osc9_and_bell(title: &str, body: &str) -> String {
    let sanitize = |s: &str| -> String {
        s.chars()
            .filter(|c| !matches!(c, '\x07' | '\x1b' | '\r' | '\n'))
            .collect()
    };
    let clean_title = sanitize(title);
    let clean_body = sanitize(body);
    if clean_title.is_empty() {
        format!("\x07\x1b]9;{clean_body}\x07")
    } else if clean_body.is_empty() {
        format!("\x07\x1b]9;{clean_title}\x07")
    } else {
        format!("\x07\x1b]9;{clean_title}: {body}\x07", body = clean_body)
    }
}

/// Encodes UTF-8 `text` as an OSC 52 terminal clipboard write sequence (`\x1b]52;c;<base64>\x07`).
pub fn encode_osc52(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// Extracts the last Markdown fenced code block from `markdown` (stripping fence markers and the
/// single trailing newline before the closing fence).
pub fn extract_last_fenced_code_block(markdown: &str) -> Option<String> {
    let normalized = markdown.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut in_fence = false;
    let mut fence_marker: &'static str = "```";
    let mut buf: Vec<&str> = Vec::new();
    let mut last_block: Option<String> = None;

    for line in lines {
        let trimmed = line.trim_start();
        if !in_fence {
            if trimmed.starts_with("```") {
                in_fence = true;
                fence_marker = "```";
                buf.clear();
            } else if trimmed.starts_with("~~~") {
                in_fence = true;
                fence_marker = "~~~";
                buf.clear();
            }
        } else if trimmed.starts_with(fence_marker)
            && trimmed[fence_marker.len()..].trim().is_empty()
        {
            in_fence = false;
            let content = buf.join("\n");
            if !content.is_empty() {
                last_block = Some(content);
            }
            buf.clear();
        } else {
            buf.push(line);
        }
    }

    last_block
}

/// Extracts the last fenced code block from recent assistant replies, falling back to the latest
/// non-empty assistant reply text when no fenced code block exists.
pub fn extract_last_code_or_reply<'a>(
    entries: impl DoubleEndedIterator<Item = &'a TranscriptEntry>,
) -> Option<String> {
    let assistant_entries: Vec<&TranscriptEntry> = entries
        .filter(|e| matches!(e.kind, TranscriptKind::Assistant { .. }) && !e.content.trim().is_empty())
        .collect();

    for entry in assistant_entries.iter().rev() {
        if let Some(code) = extract_last_fenced_code_block(&entry.content) {
            return Some(code);
        }
    }

    assistant_entries
        .last()
        .map(|entry| entry.content.trim().to_owned())
}
