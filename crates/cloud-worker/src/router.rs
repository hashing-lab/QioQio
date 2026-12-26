use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use serde::Serialize;
use serde_json::json;

use crate::auth::{extract_bearer_token, redact_uri_tokens, verify_token_hash};
use crate::db::CloudWorkerStore;
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::guard::check_antigravity_headers;
use crate::mcp::McpTransportState;
use crate::mcp_tools::McpDispatcher;
use crate::transfer::{
    HttpBoxBody, full_body, handle_admin_artifact_download, handle_ticket_download,
    handle_ticket_upload, write_input_artifact_bytes,
};
use crate::types::{
    AttachInputBase64Request, CreateWorkerRequest, CreatedWorkerResponse, EnqueueTaskRequest,
    OnCompleteMissionHook, WorkerRecord,
};

const MAX_JSON_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Shared HTTP router state for `qioqio-cloud-worker`.
#[derive(Clone)]
pub struct CloudWorkerRouter {
    store: CloudWorkerStore,
    admin_token_sha256: String,
    public_base_url: String,
    mcp: McpTransportState,
}

impl CloudWorkerRouter {
    #[must_use]
    pub fn new(
        store: CloudWorkerStore,
        admin_token_sha256: String,
        public_base_url: String,
        heartbeat_interval: Duration,
        mission_hook: Option<Arc<dyn OnCompleteMissionHook>>,
    ) -> Self {
        let base = public_base_url.trim_end_matches('/').to_owned();
        let dispatcher = McpDispatcher::new(store.clone(), base.clone(), mission_hook);
        let mcp = McpTransportState::new(dispatcher, heartbeat_interval);
        Self {
            store,
            admin_token_sha256,
            public_base_url: base,
            mcp,
        }
    }

    #[must_use]
    pub fn store(&self) -> &CloudWorkerStore {
        &self.store
    }

    pub async fn handle(&self, req: Request<Incoming>) -> Result<Response<HttpBoxBody>, Infallible> {
        let method = req.method().clone();
        let path = req.uri().path().to_owned();
        let query = req.uri().query().map(str::to_owned);
        let safe_uri = redact_uri_tokens(&req.uri().to_string());

        tracing::debug!(method = %method, uri = %safe_uri, "cloud-worker request");

        if let Err(err) = check_antigravity_headers(req.headers()) {
            return Ok(error_response(&err));
        }

        // Minimal unauthenticated health check (leaks zero version/queue/worker metadata).
        if method == Method::GET && path == "/health" {
            return Ok(json_ok_bytes(StatusCode::OK, Bytes::from_static(b"{\"ok\":true}")));
        }

        // Ticketed artifact download/upload routes.
        if let Some(ticket_id) = path.strip_prefix("/artifacts/download/") {
            if method != Method::GET {
                return Ok(method_not_allowed());
            }
            if ticket_id.is_empty() || ticket_id.contains('/') {
                return Ok(error_response(&CloudWorkerError::NotFound(
                    "invalid ticket id".to_owned(),
                )));
            }
            return Ok(
                match handle_ticket_download(&self.store, ticket_id, req.headers(), query.as_deref())
                    .await
                {
                    Ok(resp) => resp,
                    Err(err) => error_response(&err),
                },
            );
        }

        if let Some(ticket_id) = path.strip_prefix("/artifacts/upload/") {
            if method != Method::PUT {
                return Ok(method_not_allowed());
            }
            if ticket_id.is_empty() || ticket_id.contains('/') {
                return Ok(error_response(&CloudWorkerError::NotFound(
                    "invalid ticket id".to_owned(),
                )));
            }
            return Ok(
                match handle_ticket_upload(&self.store, ticket_id, req, query.as_deref()).await {
                    Ok(artifact) => json_serialize_response(StatusCode::OK, &artifact),
                    Err(err) => error_response(&err),
                },
            );
        }

        // Optional path-token MCP routes: /w/{worker_token}/{mcp,sse,messages}
        if let Some(rest) = path.strip_prefix("/w/") {
            return Ok(self
                .handle_path_token_mcp(rest, method, query.as_deref(), req)
                .await);
        }

        // Standard Bearer-authenticated MCP routes.
        if matches!(path.as_str(), "/mcp" | "/sse" | "/messages") {
            let worker = match self.authenticate_worker_bearer(req.headers()) {
                Ok(w) => w,
                Err(err) => return Ok(error_response(&err)),
            };
            return Ok(self
                .dispatch_mcp_route(&path, None, method, query.as_deref(), &worker, req)
                .await);
        }

        // Admin API (/admin/v1/*) strictly authenticated by admin_token.
        if let Some(admin_subpath) = path.strip_prefix("/admin/v1") {
            if let Err(err) = self.authenticate_admin(req.headers()) {
                return Ok(error_response(&err));
            }
            return Ok(self
                .handle_admin(admin_subpath, method, query.as_deref(), req)
                .await);
        }

        Ok(error_response(&CloudWorkerError::NotFound(format!(
            "unknown route: {safe_uri}"
        ))))
    }

    fn authenticate_admin(&self, headers: &HeaderMap) -> CloudWorkerResult<()> {
        let token = extract_bearer_token(headers).ok_or_else(|| {
            CloudWorkerError::Unauthorized("missing admin Bearer token".to_owned())
        })?;
        if !verify_token_hash(token, &self.admin_token_sha256) {
            return Err(CloudWorkerError::Unauthorized(
                "invalid admin token".to_owned(),
            ));
        }
        Ok(())
    }

    fn authenticate_worker_bearer(&self, headers: &HeaderMap) -> CloudWorkerResult<WorkerRecord> {
        let token = extract_bearer_token(headers).ok_or_else(|| {
            CloudWorkerError::Unauthorized("missing worker Bearer token".to_owned())
        })?;
        self.store.authenticate_worker(token, false)
    }

    async fn handle_path_token_mcp(
        &self,
        rest: &str,
        method: Method,
        query: Option<&str>,
        req: Request<Incoming>,
    ) -> Response<HttpBoxBody> {
        let Some((raw_token, suffix)) = rest.split_once('/') else {
            return error_response(&CloudWorkerError::NotFound("invalid /w/ route".to_owned()));
        };
        let subpath = format!("/{suffix}");
        if !matches!(subpath.as_str(), "/mcp" | "/sse" | "/messages") {
            return error_response(&CloudWorkerError::NotFound(
                "unknown /w/ MCP endpoint".to_owned(),
            ));
        }
        let worker = match self.store.authenticate_worker(raw_token, true) {
            Ok(w) => w,
            Err(err) => return error_response(&err),
        };
        self.dispatch_mcp_route(&subpath, Some(raw_token), method, query, &worker, req)
            .await
    }

    async fn dispatch_mcp_route(
        &self,
        subpath: &str,
        path_token: Option<&str>,
        method: Method,
        query: Option<&str>,
        worker: &WorkerRecord,
        req: Request<Incoming>,
    ) -> Response<HttpBoxBody> {
        match (subpath, method) {
            ("/mcp", Method::POST) => {
                let (parts, body) = req.into_parts();
                let bytes = match read_bounded_body(body, MAX_JSON_BODY_BYTES).await {
                    Ok(b) => b,
                    Err(err) => return error_response(&err),
                };
                self.mcp
                    .handle_streamable_post(worker, &parts.headers, &bytes)
                    .await
            }
            ("/mcp", Method::GET) => self.mcp.handle_streamable_get(worker, req.headers()),
            ("/mcp", Method::DELETE) => self.mcp.handle_streamable_delete(worker, req.headers()),
            ("/sse", Method::GET) => {
                let msg_base = match path_token {
                    Some(tok) => format!("/w/{tok}/messages"),
                    None => "/messages".to_owned(),
                };
                self.mcp.handle_legacy_sse(worker, &msg_base)
            }
            ("/messages", Method::POST) => {
                let body = req.into_body();
                let bytes = match read_bounded_body(body, MAX_JSON_BODY_BYTES).await {
                    Ok(b) => b,
                    Err(err) => return error_response(&err),
                };
                self.mcp.handle_legacy_messages(worker, query, &bytes).await
            }
            _ => method_not_allowed(),
        }
    }

    async fn handle_admin(
        &self,
        subpath: &str,
        method: Method,
        query: Option<&str>,
        req: Request<Incoming>,
    ) -> Response<HttpBoxBody> {
        match (subpath, method) {
            ("/workers", Method::GET) => match self.store.list_workers() {
                Ok(list) => json_serialize_response(StatusCode::OK, &list),
                Err(err) => error_response(&err),
            },
            ("/workers", Method::POST) => {
                let bytes = match read_bounded_body(req.into_body(), MAX_JSON_BODY_BYTES).await {
                    Ok(b) => b,
                    Err(err) => return error_response(&err),
                };
                let parsed: CreateWorkerRequest = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(err) => {
                        return error_response(&CloudWorkerError::InvalidInput(format!(
                            "invalid CreateWorkerRequest JSON: {err}"
                        )));
                    }
                };
                match self.store.register_worker(&parsed) {
                    Ok((worker, token)) => {
                        let resp = self.build_created_worker_response(worker, token);
                        json_serialize_response(StatusCode::CREATED, &resp)
                    }
                    Err(err) => error_response(&err),
                }
            }
            ("/tasks", Method::GET) => {
                let status_filter = extract_query_param(query, "status");
                match self.store.list_tasks(status_filter) {
                    Ok(tasks) => json_serialize_response(StatusCode::OK, &tasks),
                    Err(err) => error_response(&err),
                }
            }
            ("/tasks", Method::POST) => {
                let bytes = match read_bounded_body(req.into_body(), MAX_JSON_BODY_BYTES).await {
                    Ok(b) => b,
                    Err(err) => return error_response(&err),
                };
                let parsed: EnqueueTaskRequest = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(err) => {
                        return error_response(&CloudWorkerError::InvalidInput(format!(
                            "invalid EnqueueTaskRequest JSON: {err}"
                        )));
                    }
                };
                match self.store.enqueue_task(&parsed) {
                    Ok(task) => json_serialize_response(StatusCode::CREATED, &task),
                    Err(err) => error_response(&err),
                }
            }
            ("/summary", Method::GET) => {
                let limit = extract_query_param(query, "limit")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(50)
                    .clamp(1, 500);
                match self.store.list_task_summaries(limit) {
                    Ok(rows) => json_serialize_response(StatusCode::OK, &rows),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::POST) if p.starts_with("/workers/") && p.ends_with("/revoke") => {
                let wid = p
                    .trim_start_matches("/workers/")
                    .trim_end_matches("/revoke")
                    .trim_matches('/');
                if wid.is_empty() || wid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid worker_id".to_owned()));
                }
                match self.store.revoke_worker(wid) {
                    Ok(worker) => json_serialize_response(StatusCode::OK, &worker),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::POST) if p.starts_with("/workers/") && p.ends_with("/rotate-token") => {
                let wid = p
                    .trim_start_matches("/workers/")
                    .trim_end_matches("/rotate-token")
                    .trim_matches('/');
                if wid.is_empty() || wid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid worker_id".to_owned()));
                }
                match self.store.rotate_worker_token(wid) {
                    Ok((worker, token)) => {
                        let resp = self.build_created_worker_response(worker, token);
                        json_serialize_response(StatusCode::OK, &resp)
                    }
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::POST) if p.starts_with("/tasks/") && p.ends_with("/cancel") => {
                let tid = p
                    .trim_start_matches("/tasks/")
                    .trim_end_matches("/cancel")
                    .trim_matches('/');
                if tid.is_empty() || tid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid task_id".to_owned()));
                }
                match self.store.cancel_task(tid) {
                    Ok(task) => json_serialize_response(StatusCode::OK, &task),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::POST) if p.starts_with("/tasks/") && p.ends_with("/artifacts/input") => {
                let tid = p
                    .trim_start_matches("/tasks/")
                    .trim_end_matches("/artifacts/input")
                    .trim_matches('/');
                if tid.is_empty() || tid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid task_id".to_owned()));
                }
                let bytes = match read_bounded_body(req.into_body(), MAX_JSON_BODY_BYTES).await {
                    Ok(b) => b,
                    Err(err) => return error_response(&err),
                };
                let parsed: AttachInputBase64Request = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(err) => {
                        return error_response(&CloudWorkerError::InvalidInput(format!(
                            "invalid AttachInputBase64Request JSON: {err}"
                        )));
                    }
                };
                let decoded = match BASE64_STANDARD.decode(parsed.content_base64.trim()) {
                    Ok(b) => b,
                    Err(err) => {
                        return error_response(&CloudWorkerError::InvalidInput(format!(
                            "invalid base64 content: {err}"
                        )));
                    }
                };
                match write_input_artifact_bytes(
                    &self.store,
                    tid,
                    &parsed.filename,
                    parsed.content_type.as_deref(),
                    &decoded,
                )
                .await
                {
                    Ok(art) => json_serialize_response(StatusCode::CREATED, &art),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::GET) if p.starts_with("/tasks/") && p.ends_with("/collect") => {
                let tid = p
                    .trim_start_matches("/tasks/")
                    .trim_end_matches("/collect")
                    .trim_matches('/');
                if tid.is_empty() || tid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid task_id".to_owned()));
                }
                match self.store.collect_task(tid) {
                    Ok(collected) => json_serialize_response(StatusCode::OK, &collected),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::GET) if p.starts_with("/tasks/") => {
                let tid = p.trim_start_matches("/tasks/");
                if tid.is_empty() || tid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid task_id".to_owned()));
                }
                match self.store.get_task_detail(tid) {
                    Ok(detail) => json_serialize_response(StatusCode::OK, &detail),
                    Err(err) => error_response(&err),
                }
            }
            (p, Method::GET) if p.starts_with("/artifacts/") && p.ends_with("/download") => {
                let aid = p
                    .trim_start_matches("/artifacts/")
                    .trim_end_matches("/download")
                    .trim_matches('/');
                if aid.is_empty() || aid.contains('/') {
                    return error_response(&CloudWorkerError::NotFound("invalid artifact_id".to_owned()));
                }
                match handle_admin_artifact_download(&self.store, aid, req.headers()).await {
                    Ok(resp) => resp,
                    Err(err) => error_response(&err),
                }
            }
            _ => error_response(&CloudWorkerError::NotFound(format!(
                "unknown admin endpoint: {subpath}"
            ))),
        }
    }

    fn build_created_worker_response(
        &self,
        worker: WorkerRecord,
        worker_token: String,
    ) -> CreatedWorkerResponse {
        let mcp_url = format!("{}/mcp", self.public_base_url);
        let sse_url = format!("{}/sse", self.public_base_url);
        let (path_mcp_url, path_sse_url) = if worker.allow_path_token {
            (
                Some(format!("{}/w/{worker_token}/mcp", self.public_base_url)),
                Some(format!("{}/w/{worker_token}/sse", self.public_base_url)),
            )
        } else {
            (None, None)
        };
        CreatedWorkerResponse {
            worker,
            worker_token,
            mcp_url,
            sse_url,
            path_mcp_url,
            path_sse_url,
        }
    }
}

async fn read_bounded_body(mut body: Incoming, max_bytes: usize) -> CloudWorkerResult<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|e| CloudWorkerError::Transport(e.to_string()))?;
        if let Some(chunk) = frame.data_ref() {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(CloudWorkerError::PayloadTooLarge(format!(
                    "request body exceeds max_bytes ({max_bytes})"
                )));
            }
            buf.extend_from_slice(chunk);
        }
    }
    Ok(buf)
}

fn json_ok_bytes(status: StatusCode, bytes: Bytes) -> Response<HttpBoxBody> {
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(full_body(bytes))
        .unwrap_or_else(|_| Response::new(full_body(Bytes::new())))
}

fn json_serialize_response<T: Serialize>(status: StatusCode, value: &T) -> Response<HttpBoxBody> {
    match serde_json::to_vec(value) {
        Ok(bytes) => json_ok_bytes(status, Bytes::from(bytes)),
        Err(err) => error_response(&CloudWorkerError::Json(err)),
    }
}

fn error_response(err: &CloudWorkerError) -> Response<HttpBoxBody> {
    let status = err.http_status();
    let payload = json!({
        "error": err.to_string(),
        "status": status.as_u16(),
    });
    json_serialize_response(status, &payload)
}

fn method_not_allowed() -> Response<HttpBoxBody> {
    let payload = json!({ "error": "method not allowed", "status": 405 });
    json_serialize_response(StatusCode::METHOD_NOT_ALLOWED, &payload)
}

fn extract_query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}
