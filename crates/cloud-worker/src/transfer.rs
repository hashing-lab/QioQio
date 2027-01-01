use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Incoming;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::auth::{constant_time_hex_eq, extract_bearer_token, hex_encode};
use crate::db::CloudWorkerStore;
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::types::{ArtifactRecord, TransferOp, now_unix_ms};

pub type HttpBoxBody = BoxBody<Bytes, std::convert::Infallible>;

/// Streaming response body backed by a bounded `mpsc::Receiver<Bytes>`.
pub struct StreamBytesBody {
    rx: mpsc::Receiver<Bytes>,
}

impl StreamBytesBody {
    #[must_use]
    pub fn new(rx: mpsc::Receiver<Bytes>) -> Self {
        Self { rx }
    }
}

impl http_body::Body for StreamBytesBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.rx).poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[must_use]
pub fn full_body(bytes: impl Into<Bytes>) -> HttpBoxBody {
    Full::new(bytes.into()).boxed()
}

/// Resolves an artifact's isolated disk path safely inside `store.artifacts_root()`.
pub fn resolve_artifact_disk_path(
    store: &CloudWorkerStore,
    artifact: &ArtifactRecord,
) -> CloudWorkerResult<PathBuf> {
    if artifact.storage_rel_path.contains("..")
        || artifact.storage_rel_path.starts_with('/')
        || artifact.storage_rel_path.starts_with('\\')
    {
        return Err(CloudWorkerError::InvalidInput(
            "unsafe artifact storage_rel_path".to_owned(),
        ));
    }
    Ok(store.artifacts_root().join(&artifact.storage_rel_path))
}

/// Writes an input artifact from memory to isolated disk storage and registers it in SQLite.
pub async fn write_input_artifact_bytes(
    store: &CloudWorkerStore,
    task_id: &str,
    filename: &str,
    content_type: Option<&str>,
    bytes: &[u8],
) -> CloudWorkerResult<ArtifactRecord> {
    let sha_hex = hex_encode(&Sha256::digest(bytes));
    let safe_name = crate::sanitize_artifact_filename(filename)?;
    let rel_dir = store.artifacts_root().join(task_id).join("input");
    tokio::fs::create_dir_all(&rel_dir).await?;
    let tmp_path = store
        .tmp_root()
        .join(format!("in_{}_{safe_name}.tmp", Uuid::new_v4().simple()));
    tokio::fs::write(&tmp_path, bytes).await?;
    let artifact = match store.register_input_artifact(
        task_id,
        filename,
        content_type,
        &sha_hex,
        u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    ) {
        Ok(a) => a,
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }
    };
    let dest = match resolve_artifact_disk_path(store, &artifact) {
        Ok(d) => d,
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }
    };
    if let Some(parent) = dest.parent()
        && let Err(err) = tokio::fs::create_dir_all(parent).await
    {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }
    if let Err(err) = tokio::fs::rename(&tmp_path, &dest).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }
    Ok(artifact)
}

/// Extracts a ticket secret from `Authorization: Bearer <t>` or `?t=<t>`.
#[must_use]
pub fn extract_ticket_secret<'a>(headers: &'a HeaderMap, query: Option<&'a str>) -> Option<&'a str> {
    if let Some(tok) = extract_bearer_token(headers) {
        return Some(tok);
    }
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "t"
            && !v.trim().is_empty()
        {
            return Some(v.trim());
        }
    }
    None
}

/// Handles `GET /artifacts/download/{ticket_id}` (reusable within TTL, supports HTTP `Range`).
pub async fn handle_ticket_download(
    store: &CloudWorkerStore,
    ticket_id: &str,
    req_headers: &HeaderMap,
    query: Option<&str>,
) -> Result<Response<HttpBoxBody>, CloudWorkerError> {
    let secret = extract_ticket_secret(req_headers, query).ok_or_else(|| {
        CloudWorkerError::Unauthorized("missing ticket token (Bearer or ?t=)".to_owned())
    })?;
    let (_ticket, artifact) =
        store.authenticate_ticket(ticket_id, secret, TransferOp::Download, now_unix_ms())?;
    let disk_path = resolve_artifact_disk_path(store, &artifact)?;
    stream_artifact_file(&disk_path, &artifact, req_headers).await
}

/// Handles Admin `GET /admin/v1/artifacts/{artifact_id}/download` (already admin-authenticated).
pub async fn handle_admin_artifact_download(
    store: &CloudWorkerStore,
    artifact_id: &str,
    req_headers: &HeaderMap,
) -> Result<Response<HttpBoxBody>, CloudWorkerError> {
    let artifact = store.get_artifact(artifact_id)?;
    let disk_path = resolve_artifact_disk_path(store, &artifact)?;
    stream_artifact_file(&disk_path, &artifact, req_headers).await
}

async fn stream_artifact_file(
    disk_path: &Path,
    artifact: &ArtifactRecord,
    req_headers: &HeaderMap,
) -> Result<Response<HttpBoxBody>, CloudWorkerError> {
    let mut file = tokio::fs::File::open(disk_path)
        .await
        .map_err(|_| CloudWorkerError::NotFound("artifact file missing on disk".to_owned()))?;
    let meta = file.metadata().await?;
    let total_len = meta.len();

    let (status, start, end) = if let Some(range_val) = req_headers.get(http::header::RANGE) {
        let range_str = range_val
            .to_str()
            .map_err(|_| CloudWorkerError::InvalidInput("invalid Range header".to_owned()))?;
        let (s, e) = parse_single_byte_range(range_str, total_len)?;
        (StatusCode::PARTIAL_CONTENT, s, e)
    } else if total_len == 0 {
        (StatusCode::OK, 0, 0)
    } else {
        (StatusCode::OK, 0, total_len - 1)
    };

    let content_len = if total_len == 0 { 0 } else { end - start + 1 };
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await?;
    }

    let (tx, rx) = mpsc::channel::<Bytes>(16);
    if content_len > 0 {
        tokio::spawn(async move {
            let mut remaining = content_len;
            let mut buf = vec![0u8; 64 * 1024];
            while remaining > 0 {
                let to_read = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
                match file.read(&mut buf[..to_read]).await {
                    Ok(0) => break,
                    Ok(n) => {
                        remaining -= n as u64;
                        if tx.send(Bytes::copy_from_slice(&buf[..n])).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    }

    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, artifact.content_type.as_str())
        .header(http::header::CONTENT_LENGTH, content_len.to_string())
        .header(http::header::ACCEPT_RANGES, "bytes")
        .header("X-Artifact-Sha256", artifact.sha256_hex.as_str())
        .header("X-Content-Type-Options", "nosniff")
        .header(
            http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", artifact.name),
        );

    if status == StatusCode::PARTIAL_CONTENT {
        let cr = format!("bytes {start}-{end}/{total_len}");
        if let Ok(hv) = HeaderValue::from_str(&cr) {
            builder = builder.header(http::header::CONTENT_RANGE, hv);
        }
    }

    builder
        .body(StreamBytesBody::new(rx).boxed())
        .map_err(|e| CloudWorkerError::Transport(e.to_string()))
}

fn parse_single_byte_range(header: &str, total_len: u64) -> CloudWorkerResult<(u64, u64)> {
    let spec = header
        .trim()
        .strip_prefix("bytes=")
        .ok_or_else(|| CloudWorkerError::InvalidInput("unsupported Range unit".to_owned()))?;
    if spec.contains(',') || total_len == 0 {
        return Err(CloudWorkerError::InvalidInput(
            "multi-range or empty-file Range is unsupported".to_owned(),
        ));
    }
    let (start_s, end_s) = spec
        .split_once('-')
        .ok_or_else(|| CloudWorkerError::InvalidInput("malformed Range header".to_owned()))?;

    let (start, end) = if start_s.is_empty() {
        let suffix: u64 = end_s
            .parse()
            .map_err(|_| CloudWorkerError::InvalidInput("invalid suffix Range".to_owned()))?;
        if suffix == 0 {
            return Err(CloudWorkerError::InvalidInput("zero suffix Range".to_owned()));
        }
        let s = total_len.saturating_sub(suffix);
        (s, total_len - 1)
    } else {
        let s: u64 = start_s
            .parse()
            .map_err(|_| CloudWorkerError::InvalidInput("invalid Range start".to_owned()))?;
        let e: u64 = if end_s.is_empty() {
            total_len - 1
        } else {
            end_s
                .parse::<u64>()
                .map_err(|_| CloudWorkerError::InvalidInput("invalid Range end".to_owned()))?
                .min(total_len - 1)
        };
        if s >= total_len || s > e {
            return Err(CloudWorkerError::InvalidInput(
                "Range start out of bounds".to_owned(),
            ));
        }
        (s, e)
    };
    Ok((start, end))
}

/// Handles `PUT /artifacts/upload/{ticket_id}`: single-use streaming SHA-256 verification,
/// size cap enforcement (`413`), SHA-256 mismatch (`422`), and atomic disk + DB commit.
pub async fn handle_ticket_upload(
    store: &CloudWorkerStore,
    ticket_id: &str,
    req: Request<Incoming>,
    query: Option<&str>,
) -> Result<ArtifactRecord, CloudWorkerError> {
    let secret = extract_ticket_secret(req.headers(), query)
        .ok_or_else(|| CloudWorkerError::Unauthorized("missing ticket token (Bearer or ?t=)".to_owned()))?
        .to_owned();

    let (ticket, artifact) =
        store.authenticate_ticket(ticket_id, &secret, TransferOp::Upload, now_unix_ms())?;

    let tmp_path = store
        .tmp_root()
        .join(format!("up_{}_{}.tmp", ticket_id, Uuid::new_v4().simple()));
    let mut tmp_file = tokio::fs::File::create(&tmp_path).await?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    let mut body = req.into_body();
    let stream_res: CloudWorkerResult<()> = async {
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|e| CloudWorkerError::Transport(e.to_string()))?;
            if let Some(chunk) = frame.data_ref() {
                total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                if total_bytes > ticket.max_bytes {
                    return Err(CloudWorkerError::PayloadTooLarge(format!(
                        "upload exceeded ticket max_bytes ({})",
                        ticket.max_bytes
                    )));
                }
                hasher.update(chunk);
                tmp_file.write_all(chunk).await?;
            }
        }
        tmp_file.flush().await?;
        Ok(())
    }
    .await;

    drop(tmp_file);
    if let Err(err) = stream_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    if artifact.byte_len > 0 && total_bytes != artifact.byte_len {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(CloudWorkerError::Unprocessable(format!(
            "uploaded byte_len ({total_bytes}) does not match declared size_bytes ({})",
            artifact.byte_len
        )));
    }

    let actual_sha256 = hex_encode(&hasher.finalize());
    if let Some(expected) = &ticket.expected_sha256
        && !constant_time_hex_eq(&actual_sha256, expected)
    {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(CloudWorkerError::Unprocessable(format!(
            "artifact sha256 mismatch: expected {expected}, got {actual_sha256}"
        )));
    }

    let dest_path = resolve_artifact_disk_path(store, &artifact)?;
    if let Some(parent) = dest_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    // Atomically consume the single-use ticket BEFORE touching `dest_path`, so any
    // concurrent replay cleans up only its own `tmp_path` and never overwrites or
    // deletes the winner's committed artifact.
    if let Err(err) = store.claim_upload_ticket_for_commit(&ticket.ticket_id, now_unix_ms()) {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    if let Err(err) = tokio::fs::rename(&tmp_path, &dest_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }

    store.finalize_uploaded_artifact(&artifact.artifact_id, &actual_sha256, total_bytes)
}
