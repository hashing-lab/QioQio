use std::fs;
use std::io::{self, BufRead, Read};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;

use super::{LINE_HASH_LEN, build_object_schema, resolve_workspace_path};

const DEFAULT_READ_LIMIT: usize = 200;
const MAX_READ_LIMIT: usize = 2000;

/// Longest prefix of a single line that `read` keeps; the rest of the line is dropped.
const MAX_READ_LINE_BYTES: usize = 16 * 1024;
/// Total formatted byte ceiling for a single `read` call (at least one line is always emitted).
const MAX_READ_OUTPUT_BYTES: usize = 32 * 1024;
/// Files up to this size are walked to EOF for exact `total_lines`; larger files stop scanning
/// immediately once the requested window is full and at least one trailing line is confirmed.
const EXACT_LINE_COUNT_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
// Same constants as `qioqio_core::fnv1a_hex`, folded incrementally below.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// One logical line streamed by `read`; the kept bytes live in the caller's buffer.
struct StreamedLine {
    /// `true` when the line was longer than [`MAX_READ_LINE_BYTES`] and was cut.
    capped: bool,
    /// FNV-1a of the *whole* line (line ending excluded) for stable line-identity tracking.
    /// long line by the same hash `read` shows.
    hash: String,
}

fn fnv1a_fold(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Folds `bytes` into the line hash, deferring a `\r` until it is known not to start a `\r\n`
/// ending. Returns the index of the `\n` that ended the line, if `bytes` contains it.
fn fold_line_bytes(hash: &mut u64, pending_cr: &mut bool, bytes: &[u8]) -> Option<usize> {
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            return Some(i);
        }
        if *pending_cr {
            *hash = fnv1a_fold(*hash, b"\r");
        }
        *pending_cr = b == b'\r';
        if !*pending_cr {
            *hash = fnv1a_fold(*hash, &[b]);
        }
    }
    None
}

/// Reads one `\n`-terminated logical line into `buf` (line ending stripped), keeping at most
/// [`MAX_READ_LINE_BYTES`] of it; the rest of an over-long line only feeds the hash and is
/// discarded in bounded chunks. Returns `Ok(None)` at end of file.
fn read_bounded_line<R: io::BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> io::Result<Option<StreamedLine>> {
    buf.clear();
    let kept = reader
        .by_ref()
        .take(MAX_READ_LINE_BYTES as u64)
        .read_until(b'\n', buf)?;
    if kept == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if buf.len() == MAX_READ_LINE_BYTES
        && buf.last() == Some(&b'\r')
        && reader.fill_buf()?.first() == Some(&b'\n')
    {
        // A `\r\n` ending straddled the cap.
        reader.consume(1);
        buf.pop();
    }
    let mut hash = FNV_OFFSET_BASIS;
    let mut pending_cr = false;
    fold_line_bytes(&mut hash, &mut pending_cr, buf);
    let mut capped = false;
    if buf.len() == MAX_READ_LINE_BYTES {
        // The line may run past the cap: drain it using fill_buf/consume so bytes
        // belonging to subsequent lines are never discarded from BufReader.
        let mut extra = 0usize;
        loop {
            let avail = reader.fill_buf()?;
            if avail.is_empty() {
                break;
            }
            let was_pending_cr = pending_cr;
            match fold_line_bytes(&mut hash, &mut pending_cr, avail) {
                // A `\r\n` ending (possibly split across chunks) is not content.
                Some(lf) => {
                    let eol_cr = (lf > 0 && avail[lf - 1] == b'\r') || (lf == 0 && was_pending_cr);
                    extra = extra.saturating_add(lf).saturating_sub(usize::from(eol_cr));
                    reader.consume(lf + 1);
                    break;
                }
                None => {
                    let consumed = avail.len();
                    extra = extra.saturating_add(consumed);
                    reader.consume(consumed);
                }
            }
        }
        capped = extra > 0;
    }
    if pending_cr {
        hash = fnv1a_fold(hash, b"\r");
    }
    let hash = format!("{hash:016x}");
    Ok(Some(StreamedLine {
        capped,
        hash: hash[..LINE_HASH_LEN].to_owned(),
    }))
}

// ============================================================================
// ReadTool
// ============================================================================

#[derive(Debug, Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadTool;

impl ReadTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "limit",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_READ_LIMIT,
                        "default": DEFAULT_READ_LIMIT,
                        "description": "Maximum number of lines to read."
                    }),
                ),
                (
                    "offset",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "default": 1,
                        "description": "1-based line number to start reading from."
                    }),
                ),
                (
                    "path",
                    json!({
                        "type": "string",
                        "description": "File path relative to working directory or inside workspace."
                    }),
                ),
            ],
            &["path"],
        );
        ToolSpec::new(
            "read",
            "Read a UTF-8 file with line numbers and FNV-1a line hashes (<line>:<hash>| <content>).",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["fs".to_owned(), "read".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }
        let parsed: ReadArgs = serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: e.to_string(),
        })?;
        let offset = parsed.offset.unwrap_or(1);
        let limit = parsed.limit.unwrap_or(DEFAULT_READ_LIMIT);
        if offset == 0 {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: "offset must be >= 1".to_owned(),
            }
            .into());
        }
        if limit == 0 || limit > MAX_READ_LIMIT {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: format!("limit must be between 1 and {MAX_READ_LIMIT}"),
            }
            .into());
        }

        let resolved = resolve_workspace_path("read", &parsed.path, ctx, false, false)?;
        let meta = fs::metadata(&resolved)?;
        if meta.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "read".to_owned(),
                message: format!("'{}' is a directory, not a file", parsed.path),
            }
            .into());
        }

        // Stream the file instead of `fs::read`: only the requested window is ever held in
        // memory, so a multi-GiB file or a pathological single line cannot OOM the harness.
        // Files <= 2 MiB walk to EOF for exact `total_lines`; larger files stop right after the
        // requested window (plus one lookahead line) to avoid multi-hundred-MB linear disk scans.
        let file_bytes = meta.len();
        let exact_line_count = file_bytes <= EXACT_LINE_COUNT_MAX_FILE_BYTES;
        let mut reader = io::BufReader::with_capacity(256 * 1024, fs::File::open(&resolved)?);
        let binary_err = || ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: format!("'{}' is not valid UTF-8 (binary file)", parsed.path),
        };
        let mut buf: Vec<u8> = Vec::new();
        let mut window: Vec<(usize, String, String, bool)> = Vec::new();
        let mut window_bytes: usize = 0;
        let mut byte_capped = false;
        let mut has_more_after_window = false;
        let mut early_stopped = false;
        let mut total_lines = 0usize;
        let window_end_exclusive = offset.saturating_add(limit);
        while let Some(StreamedLine { capped, hash }) = read_bounded_line(&mut reader, &mut buf)? {
            total_lines += 1;
            if total_lines >= offset && total_lines < window_end_exclusive && !byte_capped {
                let text = match std::str::from_utf8(&buf) {
                    Ok(text) => text,
                    // The per-line cap may have cut through a multi-byte char: keep the complete prefix.
                    Err(e) if capped && e.error_len().is_none() => {
                        std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or("")
                    }
                    Err(_) => return Err(binary_err().into()),
                };
                // Account for `<line_no>:<hash>| <line>\n` plus optional cap notice.
                let line_out_bytes = text.len() + LINE_HASH_LEN + 16 + if capped { 48 } else { 0 };
                if !window.is_empty()
                    && window_bytes.saturating_add(line_out_bytes) > MAX_READ_OUTPUT_BYTES
                {
                    byte_capped = true;
                    has_more_after_window = true;
                    if !exact_line_count {
                        early_stopped = true;
                        break;
                    }
                } else {
                    window_bytes = window_bytes.saturating_add(line_out_bytes);
                    window.push((total_lines, hash, text.to_owned(), capped));
                }
            } else {
                // Validate UTF-8 on lines outside the window only when doing full exact scan
                // (or for lines before offset) so binary files still fail fast.
                if total_lines < offset || exact_line_count {
                    match std::str::from_utf8(&buf) {
                        Ok(_) => {}
                        Err(e) if capped && e.error_len().is_none() => {}
                        Err(_) => return Err(binary_err().into()),
                    }
                }
                if total_lines >= window_end_exclusive || byte_capped {
                    has_more_after_window = true;
                    if !exact_line_count {
                        early_stopped = true;
                        break;
                    }
                }
            }
        }
        if total_lines == 0 {
            return Ok(ToolOutput::ok("[empty file: 0 lines]")
                .with_metadata("path", json!(resolved.display().to_string()))
                .with_metadata("total_lines", json!(0))
                .with_metadata("start_line", json!(0))
                .with_metadata("end_line", json!(0))
                .with_metadata("truncated", json!(false))
                .with_metadata("byte_capped", json!(false))
                .with_metadata("file_bytes", json!(file_bytes))
                .with_metadata("exact_total_lines", json!(true))
                .with_metadata("self_bounded", json!(true)));
        }

        if offset > total_lines {
            return Ok(ToolOutput::ok(format!(
                "[offset {offset} exceeds file length ({total_lines} lines)]"
            ))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(offset))
            .with_metadata("end_line", json!(total_lines))
            .with_metadata("truncated", json!(false))
            .with_metadata("byte_capped", json!(false))
            .with_metadata("file_bytes", json!(file_bytes))
            .with_metadata("exact_total_lines", json!(true))
            .with_metadata("self_bounded", json!(true)));
        }

        let start_idx = offset - 1;
        let end_idx = start_idx + window.len();
        let exact_total = !early_stopped;
        let truncated = has_more_after_window || end_idx < total_lines;
        let next_offset = truncated.then_some(end_idx + 1);

        let mut out_lines = Vec::with_capacity(window.len() + 1);
        for (line_no, hash, line, capped) in window {
            let line = if capped {
                format!("{line} …[line capped at {MAX_READ_LINE_BYTES} bytes]")
            } else {
                line
            };
            out_lines.push(format!("{line_no}:{hash}| {line}"));
        }
        if truncated {
            let next_off = end_idx + 1;
            let notice = if exact_total {
                if byte_capped {
                    format!(
                        "[truncated: showing lines {}..{} of {total_lines}; {MAX_READ_OUTPUT_BYTES}B output cap] Use read(path={:?}, offset={next_off}, limit={limit}) to continue or audited_rg to jump directly.",
                        start_idx + 1,
                        end_idx,
                        parsed.path,
                    )
                } else {
                    format!(
                        "[truncated: showing lines {}..{} of {total_lines}] Use read(path={:?}, offset={next_off}, limit={limit}) to continue or audited_rg to jump directly.",
                        start_idx + 1,
                        end_idx,
                        parsed.path,
                    )
                }
            } else {
                let cap_note = if byte_capped {
                    format!("; {MAX_READ_OUTPUT_BYTES}B output cap")
                } else {
                    String::new()
                };
                format!(
                    "[truncated: showing lines {}..{} of >{end_idx} ({file_bytes}B file){cap_note}] Use read(path={:?}, offset={next_off}, limit={limit}) to continue or audited_rg to jump directly.",
                    start_idx + 1,
                    end_idx,
                    parsed.path,
                )
            };
            out_lines.push(notice);
        }

        let mut output = ToolOutput::ok(out_lines.join("\n"))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(start_idx + 1))
            .with_metadata("end_line", json!(end_idx))
            .with_metadata("truncated", json!(truncated))
            .with_metadata("byte_capped", json!(byte_capped))
            .with_metadata("file_bytes", json!(file_bytes))
            .with_metadata("exact_total_lines", json!(exact_total))
            .with_metadata("self_bounded", json!(true));
        if let Some(next_off) = next_offset {
            output = output.with_metadata("next_offset", json!(next_off));
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};

    #[tokio::test]
    async fn read_long_line_does_not_drop_subsequent_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("long.txt");
        let long_line = "x".repeat(MAX_READ_LINE_BYTES + 1234);
        let content = format!("{long_line}\nLINE_TWO_MARKER\nLINE_THREE_MARKER\n");
        std::fs::write(&path, &content).expect("write");

        let tool = ReadTool;
        let ctx = ToolContext::new(SessionId::new(), AgentId::new(), dir.path().to_path_buf());
        let out = tool
            .execute(json!({ "path": "long.txt", "offset": 1, "limit": 10 }), &ctx)
            .await
            .expect("read");
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("LINE_TWO_MARKER"), "lost line 2:\n{}", out.content);
        assert!(out.content.contains("LINE_THREE_MARKER"), "lost line 3:\n{}", out.content);
        assert_eq!(out.metadata.get("total_lines").and_then(Value::as_u64), Some(3));
    }
}
