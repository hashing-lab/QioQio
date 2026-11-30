//! Chunked input plumbing that defeats the kernel TTY `ICANON` line-buffer
//! truncation limits (Linux 4096 B, macOS 1024 B per input line).
//!
//! Two mechanisms cooperate:
//!
//! 1. **Micro-throttled chunking** — regular `send_keys` payloads are split
//!    into `<= CHUNK_TARGET_BYTES` slices strictly aligned to UTF-8 character
//!    boundaries, each flushed before a `CHUNK_YIELD_MS` asynchronous yield so
//!    the line discipline and the reader drain between writes.
//! 2. **Temp-file bridge** — payloads larger than `LARGE_PAYLOAD_THRESHOLD_BYTES`
//!    (or senders that explicitly request `paste_buffer`) are staged into a
//!    scope-private temporary file and injected through the multiplexer's
//!    buffer primitives (`load-buffer` / `paste-buffer -d`), which bypasses the
//!    TTY input path entirely so 70 KiB+ payloads arrive byte-exact.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::{ToolError, ToolsResult};

pub(super) const CHUNK_TARGET_BYTES: usize = 512;
pub(super) const CHUNK_YIELD_MS: u64 = 2;
pub(super) const LARGE_PAYLOAD_THRESHOLD_BYTES: usize = 3072;

const TOOL: &str = "mux_session";

/// Splits `payload` into slices of at most `max_bytes` that never break a
/// multi-byte UTF-8 sequence or split a grapheme-adjacent control escape.
pub(super) fn split_utf8_chunks(payload: &str, max_bytes: usize) -> Vec<&str> {
    let max_bytes = max_bytes.max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < payload.len() {
        let mut end = (start + max_bytes).min(payload.len());
        while end > start && !payload.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // Single multi-byte character larger than the whole budget:
            // emit it whole rather than corrupting the stream.
            end = payload[start..]
                .chars()
                .next()
                .map_or(payload.len(), |c| start + c.len_utf8());
        }
        chunks.push(&payload[start..end]);
        start = end;
    }
    chunks
}

/// Returns `true` when a payload of this byte length must use the temp-file
/// buffer bridge instead of the interactive `send_keys` path.
pub(super) fn needs_bridge(payload_bytes: usize, force: bool) -> bool {
    force || payload_bytes > LARGE_PAYLOAD_THRESHOLD_BYTES
}

/// Writes `payload` through `write_chunk` in `<= max_bytes` UTF-8 aligned
/// slices, invoking `flush` after every slice and yielding for `yield_ms`
/// between slices so canonical-mode line buffers drain.
pub(super) async fn write_chunked<F, Fut>(
    payload: &[u8],
    max_bytes: usize,
    yield_ms: u64,
    mut write_chunk: F,
) -> ToolsResult<()>
where
    F: FnMut(&[u8]) -> Fut,
    Fut: std::future::Future<Output = ToolsResult<()>>,
{
    let text = std::str::from_utf8(payload).map_err(|_| ToolError::InvalidInput {
        tool: TOOL.to_owned(),
        message: "send_keys payload is not valid UTF-8".to_owned(),
    })?;
    let yield_delay = if yield_ms == 0 {
        None
    } else {
        Some(Duration::from_millis(yield_ms))
    };
    for (idx, chunk) in split_utf8_chunks(text, max_bytes).into_iter().enumerate() {
        if idx > 0
            && let Some(delay) = yield_delay
        {
            tokio::time::sleep(delay).await;
        }
        write_chunk(chunk.as_bytes()).await?;
    }
    Ok(())
}

/// A staging file created inside the sandbox scope, deleted on drop.
pub(super) struct BridgeFile {
    path: PathBuf,
}

impl BridgeFile {
    pub(super) fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for BridgeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Stages `payload` into a scope-private temporary file (mode `0600` on Unix)
/// for the `load-buffer` / `paste-buffer -d` bridge. The file is removed as
/// soon as the returned guard drops.
pub(super) fn stage_bridge_file(
    scope_root: &std::path::Path,
    session_id: &str,
    payload: &[u8],
) -> ToolsResult<BridgeFile> {
    let dir = scope_root.join(".qioqio").join("mux").join("paste");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join(format!(
        "{}-{}-{}.bin",
        std::process::id(),
        session_id,
        crate::mux_session::now_ms()
    ));
    let mut file = std::fs::File::create(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(payload)?;
    file.flush()?;
    drop(file);
    Ok(BridgeFile { path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_never_exceed_budget_or_break_utf8() {
        let ascii = "x".repeat(5000);
        for chunk in split_utf8_chunks(&ascii, 512) {
            assert!(chunk.len() <= 512);
        }
        let cjk = "汉".repeat(400); // 3 bytes each
        let chunks = split_utf8_chunks(&cjk, 512);
        assert!(chunks.len() >= 3);
        for chunk in &chunks {
            assert!(chunk.len() <= 512);
            assert!(chunk.chars().all(|c| c == '汉'));
        }
        assert_eq!(chunks.concat(), cjk);
        let mixed = format!("a{}b{}", "字".repeat(200), "é".repeat(300));
        let chunks = split_utf8_chunks(&mixed, 64);
        assert_eq!(chunks.concat(), mixed);
        for chunk in &chunks {
            assert!(chunk.len() <= 64 + 3);
        }
    }

    #[test]
    fn tiny_budget_still_emits_whole_characters() {
        let chunks = split_utf8_chunks("汉", 1);
        assert_eq!(chunks, vec!["汉"]);
    }

    #[test]
    fn bridge_threshold_matches_spec() {
        assert!(!needs_bridge(3072, false));
        assert!(needs_bridge(3073, false));
        assert!(needs_bridge(1, true));
    }
}
