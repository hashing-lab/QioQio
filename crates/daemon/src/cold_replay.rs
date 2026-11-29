use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use qioqio_core::EventEnvelope;
use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};

use crate::error::{DaemonError, DaemonResult};

/// Streaming cold-replay reader for `<session_dir>/events.jsonl`.
///
/// Assigns 1-based monotonic sequence numbers (`1, 2, ...`) to each valid JSON line and returns
/// events matching `after_seq < seq <= up_to_seq`. Tolerates a single truncated trailing line.
pub async fn read_events_jsonl_range(
    path: &Path,
    after_seq: u64,
    up_to_seq: Option<u64>,
) -> DaemonResult<Vec<(u64, EventEnvelope)>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let file = tokio::fs::File::open(path).await?;
    let mut lines = AsyncBufReader::new(file).lines();
    let mut out = Vec::new();
    let mut seq = 0u64;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<EventEnvelope>(trimmed) {
            Ok(env) => {
                seq = seq.saturating_add(1);
                if up_to_seq.is_some_and(|max| seq > max) {
                    break;
                }
                if seq > after_seq {
                    out.push((seq, env));
                }
            }
            Err(err) => {
                if lines.next_line().await?.is_none() {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "ignoring truncated trailing line in events.jsonl during cold replay"
                    );
                    break;
                }
                return Err(DaemonError::Backend(format!(
                    "corrupt events.jsonl record at seq {} in {}: {err}",
                    seq.saturating_add(1),
                    path.display()
                )));
            }
        }
    }

    Ok(out)
}

/// Counts valid persisted `EventEnvelope` records in `events.jsonl` asynchronously.
pub async fn count_events_jsonl(path: &Path) -> DaemonResult<u64> {
    Ok(u64::try_from(read_events_jsonl_range(path, 0, None).await?.len()).unwrap_or(u64::MAX))
}

/// Fast synchronous count of valid `EventEnvelope` lines in `events.jsonl` (returns `0` if absent).
pub fn count_events_jsonl_sync(path: &Path) -> u64 {
    let Ok(file) = File::open(path) else {
        return 0;
    };
    let reader = BufReader::new(file);
    let mut count = 0u64;
    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_ok() {
            count = count.saturating_add(1);
        } else {
            break;
        }
    }
    count
}
