use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Response, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::mcp_tools::{McpDispatcher, jsonrpc_error};
use crate::transfer::{HttpBoxBody, StreamBytesBody, full_body};
use crate::types::WorkerRecord;

const MAX_SESSIONS: usize = 256;

#[derive(Clone)]
struct StreamableSession {
    worker_id: String,
    sse_tx: Option<mpsc::Sender<Bytes>>,
}

#[derive(Clone)]
struct LegacySseSession {
    worker_id: String,
    tx: mpsc::Sender<Bytes>,
}

#[derive(Default)]
struct SessionsState {
    streamable_order: VecDeque<String>,
    streamable: BTreeMap<String, StreamableSession>,
    legacy_order: VecDeque<String>,
    legacy: BTreeMap<String, LegacySseSession>,
}

impl SessionsState {
    fn create_streamable(&mut self, worker_id: String) -> String {
        while self.streamable.len() >= MAX_SESSIONS {
            if let Some(old) = self.streamable_order.pop_front() {
                self.streamable.remove(&old);
            } else {
                break;
            }
        }
        let sid = format!("cw-mcp-{}", Uuid::new_v4().simple());
        self.streamable_order.push_back(sid.clone());
        self.streamable.insert(
            sid.clone(),
            StreamableSession {
                worker_id,
                sse_tx: None,
            },
        );
        sid
    }

    fn validate_streamable(
        &self,
        sid: &str,
        worker_id: &str,
    ) -> Result<(), (StatusCode, &'static str)> {
        let Some(sess) = self.streamable.get(sid) else {
            return Err((StatusCode::NOT_FOUND, "unknown or expired Mcp-Session-Id"));
        };
        if sess.worker_id != worker_id {
            return Err((
                StatusCode::FORBIDDEN,
                "Mcp-Session-Id belongs to a different worker",
            ));
        }
        Ok(())
    }

    fn attach_streamable_sse(
        &mut self,
        sid: &str,
        worker_id: &str,
        tx: mpsc::Sender<Bytes>,
    ) -> Result<(), (StatusCode, &'static str)> {
        let Some(sess) = self.streamable.get_mut(sid) else {
            return Err((StatusCode::NOT_FOUND, "unknown or expired Mcp-Session-Id"));
        };
        if sess.worker_id != worker_id {
            return Err((
                StatusCode::FORBIDDEN,
                "Mcp-Session-Id belongs to a different worker",
            ));
        }
        sess.sse_tx = Some(tx);
        Ok(())
    }

    fn remove_streamable(&mut self, sid: &str, worker_id: &str) -> Result<(), (StatusCode, &'static str)> {
        let Some(sess) = self.streamable.get(sid) else {
            return Err((StatusCode::NOT_FOUND, "unknown or expired Mcp-Session-Id"));
        };
        if sess.worker_id != worker_id {
            return Err((
                StatusCode::FORBIDDEN,
                "Mcp-Session-Id belongs to a different worker",
            ));
        }
        self.streamable_order.retain(|id| id != sid);
        self.streamable.remove(sid);
        Ok(())
    }

    fn create_legacy(&mut self, worker_id: String, tx: mpsc::Sender<Bytes>) -> String {
        while self.legacy.len() >= MAX_SESSIONS {
            if let Some(old) = self.legacy_order.pop_front() {
                self.legacy.remove(&old);
            } else {
                break;
            }
        }
        let sid = format!("cw-sse-{}", Uuid::new_v4().simple());
        self.legacy_order.push_back(sid.clone());
        self.legacy
            .insert(sid.clone(), LegacySseSession { worker_id, tx });
        sid
    }

    fn get_legacy_sender(
        &self,
        sid: &str,
        worker_id: &str,
    ) -> Result<mpsc::Sender<Bytes>, (StatusCode, &'static str)> {
        let Some(sess) = self.legacy.get(sid) else {
            return Err((StatusCode::NOT_FOUND, "unknown or expired SSE sessionId"));
        };
        if sess.worker_id != worker_id {
            return Err((
                StatusCode::FORBIDDEN,
                "SSE sessionId belongs to a different worker",
            ));
        }
        Ok(sess.tx.clone())
    }
}

/// Dual-transport MCP server state (Streamable HTTP + Legacy SSE).
#[derive(Clone)]
pub struct McpTransportState {
    dispatcher: McpDispatcher,
    sessions: Arc<Mutex<SessionsState>>,
    heartbeat_interval: Duration,
}

impl McpTransportState {
    #[must_use]
    pub fn new(dispatcher: McpDispatcher, heartbeat_interval: Duration) -> Self {
        Self {
            dispatcher,
            sessions: Arc::new(Mutex::new(SessionsState::default())),
            heartbeat_interval,
        }
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, SessionsState> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Handles `POST /mcp` (Streamable HTTP).
    pub async fn handle_streamable_post(
        &self,
        worker: &WorkerRecord,
        headers: &HeaderMap,
        body_bytes: &[u8],
    ) -> Response<HttpBoxBody> {
        let incoming_sid = headers
            .get("Mcp-Session-Id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let payload: Value = match serde_json::from_slice(body_bytes) {
            Ok(v) => v,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    incoming_sid.as_deref(),
                    &jsonrpc_error(Value::Null, -32700, &format!("invalid JSON: {err}")),
                );
            }
        };

        let method = payload
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("");

        let session_id = if let Some(sid) = incoming_sid {
            let check = self
                .lock_sessions()
                .validate_streamable(&sid, &worker.worker_id);
            if let Err((status, msg)) = check {
                return json_response(
                    status,
                    Some(&sid),
                    &jsonrpc_error(
                        payload.get("id").cloned().unwrap_or(Value::Null),
                        -32001,
                        msg,
                    ),
                );
            }
            sid
        } else if method == "initialize" {
            self.lock_sessions()
                .create_streamable(worker.worker_id.clone())
        } else {
            // Allow stateless JSON-RPC POST when already authenticated by worker_token,
            // issuing a fresh session id in the response header.
            self.lock_sessions()
                .create_streamable(worker.worker_id.clone())
        };

        match self.dispatcher.dispatch_jsonrpc(worker, payload).await {
            Some(reply) => json_response(StatusCode::OK, Some(&session_id), &reply),
            None => Response::builder()
                .status(StatusCode::ACCEPTED)
                .header("Mcp-Session-Id", session_id)
                .body(full_body(Bytes::new()))
                .unwrap_or_else(|_| Response::new(full_body(Bytes::new()))),
        }
    }

    /// Handles `GET /mcp` (Streamable HTTP SSE channel for server-initiated events/keepalive).
    pub fn handle_streamable_get(
        &self,
        worker: &WorkerRecord,
        headers: &HeaderMap,
    ) -> Response<HttpBoxBody> {
        let Some(sid) = headers
            .get("Mcp-Session-Id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return json_response(
                StatusCode::BAD_REQUEST,
                None,
                &json!({ "error": "missing Mcp-Session-Id header" }),
            );
        };

        let (tx, rx) = mpsc::channel::<Bytes>(32);
        {
            let mut guard = self.lock_sessions();
            if let Err((status, msg)) =
                guard.attach_streamable_sse(sid, &worker.worker_id, tx.clone())
            {
                return json_response(status, Some(sid), &json!({ "error": msg }));
            }
        }
        spawn_sse_keepalive(tx, self.heartbeat_interval);
        sse_response(rx, Some(sid))
    }

    /// Handles `DELETE /mcp` (Streamable HTTP session termination).
    pub fn handle_streamable_delete(
        &self,
        worker: &WorkerRecord,
        headers: &HeaderMap,
    ) -> Response<HttpBoxBody> {
        let Some(sid) = headers
            .get("Mcp-Session-Id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return json_response(
                StatusCode::BAD_REQUEST,
                None,
                &json!({ "error": "missing Mcp-Session-Id header" }),
            );
        };

        let res = self
            .lock_sessions()
            .remove_streamable(sid, &worker.worker_id);
        match res {
            Ok(()) => Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(full_body(Bytes::new()))
                .unwrap_or_else(|_| Response::new(full_body(Bytes::new()))),
            Err((status, msg)) => json_response(status, Some(sid), &json!({ "error": msg })),
        }
    }

    /// Handles `GET /sse` (or `/w/{token}/sse`) for Legacy SSE MCP clients.
    pub fn handle_legacy_sse(
        &self,
        worker: &WorkerRecord,
        messages_base_path: &str,
    ) -> Response<HttpBoxBody> {
        let (tx, rx) = mpsc::channel::<Bytes>(64);
        let sid = self
            .lock_sessions()
            .create_legacy(worker.worker_id.clone(), tx.clone());

        let endpoint_uri = format!("{messages_base_path}?sessionId={sid}");
        let init_event = Bytes::from(format!("event: endpoint\ndata: {endpoint_uri}\n\n"));
        let _ = tx.try_send(init_event);
        spawn_sse_keepalive(tx, self.heartbeat_interval);
        sse_response(rx, None)
    }

    /// Handles `POST /messages?sessionId=...` (or `?session_id=...`) for Legacy SSE MCP clients.
    pub async fn handle_legacy_messages(
        &self,
        worker: &WorkerRecord,
        query: Option<&str>,
        body_bytes: &[u8],
    ) -> Response<HttpBoxBody> {
        let Some(sid) = extract_query_param(query, "sessionId")
            .or_else(|| extract_query_param(query, "session_id"))
        else {
            return json_response(
                StatusCode::BAD_REQUEST,
                None,
                &jsonrpc_error(Value::Null, -32600, "missing sessionId query parameter"),
            );
        };

        let tx = match self
            .lock_sessions()
            .get_legacy_sender(sid, &worker.worker_id)
        {
            Ok(tx) => tx,
            Err((status, msg)) => {
                return json_response(status, None, &jsonrpc_error(Value::Null, -32001, msg));
            }
        };

        let payload: Value = match serde_json::from_slice(body_bytes) {
            Ok(v) => v,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    None,
                    &jsonrpc_error(Value::Null, -32700, &format!("invalid JSON: {err}")),
                );
            }
        };

        if let Some(reply) = self.dispatcher.dispatch_jsonrpc(worker, payload).await {
            let sse_frame = Bytes::from(format!("event: message\ndata: {reply}\n\n"));
            if tx.send(sse_frame).await.is_err() {
                return json_response(
                    StatusCode::GONE,
                    None,
                    &jsonrpc_error(Value::Null, -32001, "SSE stream closed"),
                );
            }
        }

        Response::builder()
            .status(StatusCode::ACCEPTED)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(full_body(Bytes::from_static(b"{\"accepted\":true}")))
            .unwrap_or_else(|_| Response::new(full_body(Bytes::new())))
    }
}

fn spawn_sse_keepalive(tx: mpsc::Sender<Bytes>, interval: Duration) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if tx.send(Bytes::from_static(b": ping\n\n")).await.is_err() {
                break;
            }
        }
    });
}

fn sse_response(rx: mpsc::Receiver<Bytes>, mcp_session_id: Option<&str>) -> Response<HttpBoxBody> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(http::header::CACHE_CONTROL, "no-cache")
        .header("X-Accel-Buffering", "no");
    if let Some(sid) = mcp_session_id {
        builder = builder.header("Mcp-Session-Id", sid);
    }
    builder
        .body(StreamBytesBody::new(rx).boxed())
        .unwrap_or_else(|_| Response::new(full_body(Bytes::new())))
}

fn json_response(
    status: StatusCode,
    mcp_session_id: Option<&str>,
    body: &Value,
) -> Response<HttpBoxBody> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(sid) = mcp_session_id
        && !sid.is_empty()
    {
        builder = builder.header("Mcp-Session-Id", sid);
    }
    builder
        .body(full_body(bytes))
        .unwrap_or_else(|_| Response::new(full_body(Bytes::new())))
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
