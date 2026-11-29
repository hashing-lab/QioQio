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
// Same constants as `qioqio_core::fnv1a_hex`, folded incrementally below.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// One logical line streamed by `read`; the kept bytes live in the caller's buffer.
struct StreamedLine {
    /// `true` when the line was longer than [`MAX_READ_LINE_BYTES`] and was cut.
    capped: bool,
    /// FNV-1a of the *whole* line (line ending excluded), so `hashline_edit` keeps addressing a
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
        // The line may run past the cap: drain it without ever buffering it.
        let mut extra = 0usize;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            let was_pending_cr = pending_cr;
            match fold_line_bytes(&mut hash, &mut pending_cr, &chunk[..n]) {
                // A `\r\n` ending (possibly split across chunks) is not content.
                Some(lf) => {
                    let eol_cr = (lf > 0 && chunk[lf - 1] == b'\r') || (lf == 0 && was_pending_cr);
                    extra = extra.saturating_add(lf).saturating_sub(usize::from(eol_cr));
                    break;
                }
                None => extra += n,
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
        // `total_lines` stays exact because every line is still walked.
        let mut reader = io::BufReader::with_capacity(256 * 1024, fs::File::open(&resolved)?);
        let binary_err = || ToolError::InvalidInput {
            tool: "read".to_owned(),
            message: format!("'{}' is not valid UTF-8 (binary file)", parsed.path),
        };
        let mut buf: Vec<u8> = Vec::new();
        let mut window: Vec<(usize, String, String, bool)> = Vec::new();
        let mut total_lines = 0usize;
        while let Some(StreamedLine { capped, hash }) = read_bounded_line(&mut reader, &mut buf)? {
            total_lines += 1;
            let text = match std::str::from_utf8(&buf) {
                Ok(text) => text,
                // The per-line cap may have cut through a multi-byte char: keep the complete prefix.
                Err(e) if capped && e.error_len().is_none() => {
                    std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or("")
                }
                Err(_) => return Err(binary_err().into()),
            };
            if total_lines >= offset && total_lines < offset.saturating_add(limit) {
                window.push((total_lines, hash, text.to_owned(), capped));
            }
        }
        if total_lines == 0 {
            return Ok(ToolOutput::ok("[empty file: 0 lines]")
                .with_metadata("path", json!(resolved.display().to_string()))
                .with_metadata("total_lines", json!(0))
                .with_metadata("start_line", json!(0))
                .with_metadata("end_line", json!(0))
                .with_metadata("truncated", json!(false)));
        }

        if offset > total_lines {
            return Ok(ToolOutput::ok(format!(
                "[offset {offset} exceeds file length ({total_lines} lines)]"
            ))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(offset))
            .with_metadata("end_line", json!(total_lines))
            .with_metadata("truncated", json!(false)));
        }

        let start_idx = offset - 1;
        let end_idx = start_idx + window.len();
        let truncated = end_idx < total_lines;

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
            out_lines.push(format!(
                "[truncated: showing lines {}..{} of {total_lines}]",
                start_idx + 1,
                end_idx
            ));
        }

        Ok(ToolOutput::ok(out_lines.join("\n"))
            .with_metadata("path", json!(resolved.display().to_string()))
            .with_metadata("total_lines", json!(total_lines))
            .with_metadata("start_line", json!(start_idx + 1))
            .with_metadata("end_line", json!(end_idx))
            .with_metadata("truncated", json!(truncated)))
    }
}
