use std::path::Path;
use std::sync::{Arc, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use rustls::RootCertStore;
use rustls_pki_types::ServerName;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;
use uuid::Uuid;

use crate::auth::{constant_time_hex_eq, hex_encode};
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::types::{
    ArtifactRecord, AttachInputBase64Request, CloudTaskSummaryRow, CollectTaskResponse,
    CreateWorkerRequest, CreatedWorkerResponse, EnqueueTaskRequest, TaskDetailResponse, TaskRecord,
    WorkerRecord,
};

static TLS_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

fn shared_tls_config() -> CloudWorkerResult<Arc<rustls::ClientConfig>> {
    if let Some(cfg) = TLS_CONFIG.get() {
        return Ok(Arc::clone(cfg));
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err(CloudWorkerError::Transport(
            "no native OS TLS root certificates found for https:// CloudWorkerClient".to_owned(),
        ));
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| CloudWorkerError::Transport(format!("rustls setup failed: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::clone(TLS_CONFIG.get_or_init(|| Arc::new(cfg))))
}

/// Async HTTP/HTTPS Admin API client for `qioqio-cloud-worker`, used by `qioqio-harness worker` CLI
/// and `crates/tools/src/cloud_worker/`.
#[derive(Clone)]
pub struct CloudWorkerClient {
    base_url: Url,
    admin_token: String,
}

impl std::fmt::Debug for CloudWorkerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudWorkerClient")
            .field("base_url", &self.base_url.as_str())
            .field("admin_token", &"<redacted>")
            .finish()
    }
}

impl CloudWorkerClient {
    pub fn new(
        base_url: impl AsRef<str>,
        admin_token: impl Into<String>,
    ) -> CloudWorkerResult<Self> {
        let raw = base_url.as_ref().trim().trim_end_matches('/');
        let parsed = Url::parse(raw)
            .map_err(|e| CloudWorkerError::InvalidInput(format!("invalid broker URL '{raw}': {e}")))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(CloudWorkerError::InvalidInput(format!(
                "broker URL must use http or https (got '{scheme}')"
            )));
        }
        if parsed.host_str().is_none() {
            return Err(CloudWorkerError::InvalidInput(
                "broker URL missing host".to_owned(),
            ));
        }
        Ok(Self {
            base_url: parsed,
            admin_token: admin_token.into(),
        })
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        self.base_url.as_str().trim_end_matches('/')
    }

    pub async fn health(&self) -> CloudWorkerResult<bool> {
        let (status, body) = self
            .send_raw(Method::GET, "/health", None, false)
            .await?;
        if status != StatusCode::OK {
            return Ok(false);
        }
        let val: serde_json::Value = serde_json::from_slice(&body)?;
        Ok(val.get("ok").and_then(serde_json::Value::as_bool) == Some(true))
    }

    pub async fn register_worker(
        &self,
        req: &CreateWorkerRequest,
    ) -> CloudWorkerResult<CreatedWorkerResponse> {
        self.post_json("/admin/v1/workers", req).await
    }

    pub async fn list_workers(&self) -> CloudWorkerResult<Vec<WorkerRecord>> {
        self.get_json("/admin/v1/workers").await
    }

    pub async fn revoke_worker(&self, worker_id: &str) -> CloudWorkerResult<WorkerRecord> {
        self.post_empty(&format!("/admin/v1/workers/{worker_id}/revoke"))
            .await
    }

    pub async fn rotate_worker_token(
        &self,
        worker_id: &str,
    ) -> CloudWorkerResult<CreatedWorkerResponse> {
        self.post_empty(&format!("/admin/v1/workers/{worker_id}/rotate-token"))
            .await
    }

    pub async fn enqueue_task(&self, req: &EnqueueTaskRequest) -> CloudWorkerResult<TaskRecord> {
        self.post_json("/admin/v1/tasks", req).await
    }

    pub async fn attach_input_bytes(
        &self,
        task_id: &str,
        filename: &str,
        content_type: Option<&str>,
        bytes: &[u8],
    ) -> CloudWorkerResult<ArtifactRecord> {
        let req = AttachInputBase64Request {
            filename: filename.to_owned(),
            content_base64: BASE64_STANDARD.encode(bytes),
            content_type: content_type.map(str::to_owned),
        };
        self.post_json(&format!("/admin/v1/tasks/{task_id}/artifacts/input"), &req)
            .await
    }

    pub async fn list_tasks(&self, status: Option<&str>) -> CloudWorkerResult<Vec<TaskRecord>> {
        let path = match status.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => format!("/admin/v1/tasks?status={s}"),
            None => "/admin/v1/tasks".to_owned(),
        };
        self.get_json(&path).await
    }

    pub async fn get_task(&self, task_id: &str) -> CloudWorkerResult<TaskDetailResponse> {
        self.get_json(&format!("/admin/v1/tasks/{task_id}")).await
    }

    pub async fn cancel_task(&self, task_id: &str) -> CloudWorkerResult<TaskRecord> {
        self.post_empty(&format!("/admin/v1/tasks/{task_id}/cancel"))
            .await
    }

    pub async fn collect_task(&self, task_id: &str) -> CloudWorkerResult<CollectTaskResponse> {
        self.get_json(&format!("/admin/v1/tasks/{task_id}/collect"))
            .await
    }

    pub async fn list_summary(
        &self,
        limit: Option<usize>,
    ) -> CloudWorkerResult<Vec<CloudTaskSummaryRow>> {
        let path = match limit {
            Some(n) => format!("/admin/v1/summary?limit={n}"),
            None => "/admin/v1/summary".to_owned(),
        };
        self.get_json(&path).await
    }

    /// Streams an artifact from `/admin/v1/artifacts/{artifact_id}/download` directly to `dest_path`,
    /// verifying SHA-256 against `expected_sha256` (if provided) before atomic rename.
    pub async fn download_artifact_to_file(
        &self,
        artifact_id: &str,
        dest_path: &Path,
        expected_sha256: Option<&str>,
    ) -> CloudWorkerResult<(u64, String)> {
        let path = format!("/admin/v1/artifacts/{artifact_id}/download");
        let resp = self.send_request(Method::GET, &path, None, true).await?;
        let status = resp.status();
        if !status.is_success() {
            let err_bytes = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| CloudWorkerError::Transport(e.to_string()))?
                .to_bytes();
            return Err(decode_http_error(status, &err_bytes));
        }

        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let tmp_name = format!(
            ".dl_{}_{}.tmp",
            artifact_id,
            Uuid::new_v4().simple()
        );
        let tmp_path = dest_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(tmp_name);

        let mut file = tokio::fs::File::create(&tmp_path).await?;
        let mut hasher = Sha256::new();
        let mut written: u64 = 0;

        let dl_res: CloudWorkerResult<()> = async {
            let mut body = resp.into_body();
            while let Some(frame_res) = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                body.frame(),
            )
            .await
            .map_err(|_| CloudWorkerError::Transport(format!("download '{artifact_id}' timed out")))?
            {
                let frame = frame_res.map_err(|e| CloudWorkerError::Transport(e.to_string()))?;
                if let Some(chunk) = frame.data_ref() {
                    hasher.update(chunk);
                    file.write_all(chunk).await?;
                    written = written.saturating_add(chunk.len() as u64);
                }
            }
            file.flush().await?;
            Ok(())
        }
        .await;
        drop(file);
        if let Err(err) = dl_res {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }

        let actual_sha = hex_encode(&hasher.finalize());
        if let Some(expected) = expected_sha256
            && !constant_time_hex_eq(&actual_sha, expected)
        {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CloudWorkerError::Unprocessable(format!(
                "downloaded artifact '{artifact_id}' sha256 mismatch: expected {expected}, got {actual_sha}"
            )));
        }

        if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }
        Ok((written, actual_sha))
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> CloudWorkerResult<T> {
        let (status, bytes) = self.send_raw(Method::GET, path, None, true).await?;
        if !status.is_success() {
            return Err(decode_http_error(status, &bytes));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> CloudWorkerResult<T> {
        let raw = serde_json::to_vec(body)?;
        let (status, bytes) = self
            .send_raw(Method::POST, path, Some(Bytes::from(raw)), true)
            .await?;
        if !status.is_success() {
            return Err(decode_http_error(status, &bytes));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> CloudWorkerResult<T> {
        let (status, bytes) = self
            .send_raw(Method::POST, path, Some(Bytes::new()), true)
            .await?;
        if !status.is_success() {
            return Err(decode_http_error(status, &bytes));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn send_raw(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Bytes>,
        with_admin_auth: bool,
    ) -> CloudWorkerResult<(StatusCode, Bytes)> {
        let resp = self
            .send_request(method, path_and_query, body, with_admin_auth)
            .await?;
        let status = resp.status();
        const MAX_JSON_RESP_BYTES: usize = 32 * 1024 * 1024;
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            http_body_util::Limited::new(resp.into_body(), MAX_JSON_RESP_BYTES).collect(),
        )
        .await
        .map_err(|_| CloudWorkerError::Transport("response body read timed out".to_owned()))?
        .map_err(|e| CloudWorkerError::Transport(e.to_string()))?
        .to_bytes();
        Ok((status, bytes))
    }

    async fn send_request(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Bytes>,
        with_admin_auth: bool,
    ) -> CloudWorkerResult<http::Response<hyper::body::Incoming>> {
        let host = self
            .base_url
            .host_str()
            .ok_or_else(|| CloudWorkerError::InvalidInput("missing host".to_owned()))?
            .to_owned();
        let port = self.base_url.port_or_known_default().unwrap_or(80);
        let addr = format!("{host}:{port}");
        let base_path = self.base_url.path().trim_end_matches('/');
        let uri_path = if base_path.is_empty() || base_path == "/" {
            path_and_query.to_owned()
        } else {
            format!("{base_path}{path_and_query}")
        };
        let host_header = if (self.base_url.scheme() == "http" && port == 80)
            || (self.base_url.scheme() == "https" && port == 443)
        {
            host.clone()
        } else {
            format!("{host}:{port}")
        };

        let mut builder = Request::builder()
            .method(method)
            .uri(uri_path)
            .header(http::header::HOST, host_header);
        if with_admin_auth && !self.admin_token.is_empty() {
            builder = builder.header(
                http::header::AUTHORIZATION,
                format!("Bearer {}", self.admin_token),
            );
        }
        if body.is_some() {
            builder = builder.header(http::header::CONTENT_TYPE, "application/json");
        }
        let req = builder
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|e| CloudWorkerError::Transport(e.to_string()))?;

        let req_timeout = std::time::Duration::from_secs(30);
        let tcp = tokio::time::timeout(req_timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| CloudWorkerError::Transport(format!("connect {addr} timed out")))?
            .map_err(|e| CloudWorkerError::Transport(format!("connect {addr}: {e}")))?;

        if self.base_url.scheme() == "https" {
            let tls_cfg = shared_tls_config()?;
            let connector = TlsConnector::from(tls_cfg);
            let server_name = ServerName::try_from(host.clone())
                .map_err(|e| CloudWorkerError::InvalidInput(format!("invalid TLS host '{host}': {e}")))?;
            let tls = tokio::time::timeout(req_timeout, connector.connect(server_name, tcp))
                .await
                .map_err(|_| CloudWorkerError::Transport(format!("TLS handshake {addr} timed out")))?
                .map_err(|e| CloudWorkerError::Transport(format!("TLS handshake {addr}: {e}")))?;
            let (mut sender, conn) = tokio::time::timeout(
                req_timeout,
                hyper::client::conn::http1::handshake(TokioIo::new(tls)),
            )
            .await
            .map_err(|_| CloudWorkerError::Transport("HTTP handshake timed out".to_owned()))?
            .map_err(|e| CloudWorkerError::Transport(format!("HTTP handshake: {e}")))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            tokio::time::timeout(req_timeout, sender.send_request(req))
                .await
                .map_err(|_| CloudWorkerError::Transport("send_request timed out".to_owned()))?
                .map_err(|e| CloudWorkerError::Transport(format!("send_request: {e}")))
        } else {
            let (mut sender, conn) = tokio::time::timeout(
                req_timeout,
                hyper::client::conn::http1::handshake(TokioIo::new(tcp)),
            )
            .await
            .map_err(|_| CloudWorkerError::Transport("HTTP handshake timed out".to_owned()))?
            .map_err(|e| CloudWorkerError::Transport(format!("HTTP handshake: {e}")))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            tokio::time::timeout(req_timeout, sender.send_request(req))
                .await
                .map_err(|_| CloudWorkerError::Transport("send_request timed out".to_owned()))?
                .map_err(|e| CloudWorkerError::Transport(format!("send_request: {e}")))
        }
    }
}

fn decode_http_error(status: StatusCode, body: &[u8]) -> CloudWorkerError {
    let msg = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(serde_json::Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).to_string());
    match status {
        StatusCode::UNAUTHORIZED => CloudWorkerError::Unauthorized(msg),
        StatusCode::FORBIDDEN => CloudWorkerError::Forbidden(msg),
        StatusCode::NOT_FOUND => CloudWorkerError::NotFound(msg),
        StatusCode::CONFLICT => CloudWorkerError::Conflict(msg),
        StatusCode::BAD_REQUEST => CloudWorkerError::InvalidInput(msg),
        StatusCode::PAYLOAD_TOO_LARGE => CloudWorkerError::PayloadTooLarge(msg),
        StatusCode::UNPROCESSABLE_ENTITY => CloudWorkerError::Unprocessable(msg),
        _ => CloudWorkerError::Transport(format!("HTTP {}: {msg}", status.as_u16())),
    }
}
