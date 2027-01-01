//! Pull-based Cloud Web Worker broker (`qioqio-cloud-worker`).
//!
//! Provides SQLite WAL task/lease/artifact/KV storage, SHA-256 token authentication,
//! Antigravity compliance guards, dual-transport MCP (`/mcp` Streamable HTTP + `/sse` Legacy SSE),
//! streaming SHA-256 ticketed artifact transfers, Admin API (`/admin/v1/*`), and `CloudWorkerClient`.

pub mod auth;
pub mod client;
pub mod db;
pub mod db_tasks;
pub mod db_transfers;
pub mod error;
pub mod guard;
pub mod mcp;
pub mod mcp_tools;
pub mod router;
pub mod transfer;
pub mod types;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use auth::{
    constant_time_eq, constant_time_hex_eq, generate_token, redact_uri_tokens, sha256_hex,
    sha256_str, token_prefix, verify_token_hash,
};
pub use client::CloudWorkerClient;
pub use db::CloudWorkerStore;
pub use db_tasks::{ClaimedTask, HeartbeatOutcome, SubmitOutcome};
pub use db_transfers::InitUploadOutcome;
pub use error::{CloudWorkerError, CloudWorkerResult};
pub use guard::{
    check_antigravity_headers, check_antigravity_json, check_antigravity_str, check_wakeup_url,
    sanitize_artifact_filename, validate_create_worker_request, validate_enqueue_task_request,
};
pub use router::CloudWorkerRouter;
pub use transfer::write_input_artifact_bytes;
pub use types::{
    ArtifactDirection, ArtifactRecord, ArtifactStatus, AttachInputBase64Request,
    CloudTaskSummaryRow, CollectTaskResponse, CompleteMissionEvent, CreateWorkerRequest,
    CreatedWorkerResponse, DEFAULT_LEASE_SECS, DEFAULT_MAX_ARTIFACT_BYTES,
    DEFAULT_MAX_TASK_ARTIFACT_BYTES, DEFAULT_TICKET_TTL_SECS, EnqueueTaskRequest, FnMissionHook,
    LeaseRecord, MAX_LEASE_SECS, MIN_LEASE_SECS, OnCompleteMissionHook, OnCompleteMissionSpec,
    TaskDetailResponse, TaskKvRecord, TaskRecord, TaskStatus, TransferOp, TransferTicketRecord,
    UNTRUSTED_PROVENANCE, WorkerRecord, WorkerStatus, WorkerWakeupConfig, now_unix_ms,
};

/// Default isolated local bind address for `qioqiod` embedded Cloud Worker Broker.
pub const DEFAULT_CLOUD_WORKER_BIND: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18086);

/// Configuration for [`CloudWorkerServer`] / [`bind_and_serve`].
#[derive(Clone, Debug)]
pub struct CloudWorkerConfig {
    pub bind_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub public_base_url: Option<String>,
    /// Pre-hashed SHA-256 hex digest of the Admin token (or provide `admin_token` below).
    pub admin_token_sha256: Option<String>,
    /// Raw admin token (used only to compute `admin_token_sha256` in memory; never stored in SQLite).
    pub admin_token: Option<String>,
    pub max_artifact_bytes: u64,
    pub max_task_artifact_bytes: u64,
    pub default_lease_secs: u64,
    pub ticket_ttl_secs: u64,
    pub heartbeat_interval: Duration,
}

impl CloudWorkerConfig {
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>, admin_token: impl Into<String>) -> Self {
        Self {
            bind_addr: DEFAULT_CLOUD_WORKER_BIND,
            data_dir: data_dir.into(),
            public_base_url: None,
            admin_token_sha256: None,
            admin_token: Some(admin_token.into()),
            max_artifact_bytes: DEFAULT_MAX_ARTIFACT_BYTES,
            max_task_artifact_bytes: DEFAULT_MAX_TASK_ARTIFACT_BYTES,
            default_lease_secs: DEFAULT_LEASE_SECS,
            ticket_ttl_secs: DEFAULT_TICKET_TTL_SECS,
            heartbeat_interval: Duration::from_secs(15),
        }
    }

    fn resolve_admin_sha256(&self) -> CloudWorkerResult<String> {
        if let Some(hash) = self
            .admin_token_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(hash.to_ascii_lowercase());
        }
        if let Some(raw) = self
            .admin_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(sha256_str(raw));
        }
        Err(CloudWorkerError::InvalidInput(
            "CloudWorkerConfig requires admin_token or admin_token_sha256".to_owned(),
        ))
    }
}

/// Builder/launcher for the Cloud Web Worker HTTP broker.
pub struct CloudWorkerServer;

/// Live handle to a running Cloud Web Worker HTTP server.
pub struct CloudWorkerHandle {
    local_addr: SocketAddr,
    public_base_url: String,
    store: CloudWorkerStore,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl CloudWorkerHandle {
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn public_base_url(&self) -> &str {
        &self.public_base_url
    }

    #[must_use]
    pub fn store(&self) -> &CloudWorkerStore {
        &self.store
    }

    /// Signals the accept loop to stop and waits for completion.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.await;
        }
    }

    /// Waits for the server task to finish (until shutdown or external abort).
    pub async fn wait(mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for CloudWorkerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// Opens the SQLite WAL store, binds the TCP listener, and spawns the HTTP/1.1 broker loop.
pub async fn bind_and_serve(
    config: CloudWorkerConfig,
    mission_hook: Option<Arc<dyn OnCompleteMissionHook>>,
) -> CloudWorkerResult<CloudWorkerHandle> {
    let admin_sha256 = config.resolve_admin_sha256()?;
    let mut store = CloudWorkerStore::open(&config.data_dir)?;
    store.max_artifact_bytes = config.max_artifact_bytes;
    store.max_task_artifact_bytes = config.max_task_artifact_bytes;
    store.default_lease_secs = config.default_lease_secs;
    store.ticket_ttl_secs = config.ticket_ttl_secs;

    let listener = TcpListener::bind(config.bind_addr).await?;
    let local_addr = listener.local_addr()?;
    let public_base_url = config
        .public_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| format!("http://{local_addr}"));

    let router = CloudWorkerRouter::new(
        store.clone(),
        admin_sha256,
        public_base_url.clone(),
        config.heartbeat_interval,
        mission_hook,
    );

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let join_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    break;
                }
                accept_res = listener.accept() => {
                    let (stream, _peer) = match accept_res {
                        Ok(pair) => pair,
                        Err(err) => {
                            tracing::warn!(error = %err, "cloud-worker transient accept error");
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            continue;
                        }
                    };
                    let svc_router = router.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let r = svc_router.clone();
                            async move { r.handle(req).await }
                        });
                        if let Err(err) = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .await
                        {
                            tracing::debug!(error = %err, "cloud-worker HTTP connection closed");
                        }
                    });
                }
            }
        }
    });

    Ok(CloudWorkerHandle {
        local_addr,
        public_base_url,
        store,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}
