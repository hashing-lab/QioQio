use std::sync::Arc;

use serde_json::{Value, json};

use crate::db::CloudWorkerStore;
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::guard::check_antigravity_str;
use crate::types::{
    CompleteMissionEvent, OnCompleteMissionHook, UNTRUSTED_PROVENANCE, WorkerRecord, now_unix_ms,
};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Shared JSON-RPC 2.0 MCP dispatcher used by both Streamable HTTP and Legacy SSE transports.
#[derive(Clone)]
pub struct McpDispatcher {
    store: CloudWorkerStore,
    public_base_url: String,
    mission_hook: Option<Arc<dyn OnCompleteMissionHook>>,
}

impl McpDispatcher {
    #[must_use]
    pub fn new(
        store: CloudWorkerStore,
        public_base_url: String,
        mission_hook: Option<Arc<dyn OnCompleteMissionHook>>,
    ) -> Self {
        Self {
            store,
            public_base_url: public_base_url.trim_end_matches('/').to_owned(),
            mission_hook,
        }
    }

    #[must_use]
    pub fn tool_definitions() -> Vec<Value> {
        vec![
            json!({
                "name": "worker_whoami",
                "description": "Inspect authenticated worker identity, capability tags, pending task count, and server UTC time.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_claim",
                "description": "Atomically claim the highest-priority queued task matching this worker's capabilities.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "preferred_tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional preferred capability tags to prioritize."
                        },
                        "lease_secs": {
                            "type": "integer",
                            "minimum": 60,
                            "maximum": 3600,
                            "description": "Optional lease duration in seconds (default 900, max 3600)."
                        }
                    },
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_heartbeat",
                "description": "Renew lease, report progress, and check whether the task has been cancelled locally.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "progress_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                        "note": { "type": "string" },
                        "extend_lease_secs": { "type": "integer", "minimum": 60, "maximum": 3600 }
                    },
                    "required": ["task_id", "claim_token"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_kv_get",
                "description": "Read task-scoped working/archive KV entries for an actively leased task.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "key": { "type": "string", "description": "Optional key; omit to list all KV entries for this task." }
                    },
                    "required": ["task_id", "claim_token"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_kv_put",
                "description": "Write a task-scoped working/archive KV entry for an actively leased task.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "key": { "type": "string" },
                        "layer": { "type": "string", "enum": ["working", "archive"] },
                        "kind": { "type": "string", "enum": ["fact", "finding", "hint"] },
                        "value": {}
                    },
                    "required": ["task_id", "claim_token", "key", "value"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_artifact_upload_init",
                "description": "Request a short-lived single-use HTTPS PUT upload ticket for a large output artifact.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "filename": { "type": "string" },
                        "size_bytes": { "type": "integer", "minimum": 0 },
                        "sha256": { "type": "string", "description": "64-char hex SHA-256 of the file to upload." },
                        "content_type": { "type": "string" }
                    },
                    "required": ["task_id", "claim_token", "filename", "size_bytes", "sha256"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_submit",
                "description": "Idempotently submit final structured results and verified ready output artifact IDs.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "summary_markdown": { "type": "string" },
                        "structured_result": {},
                        "citations": { "type": "array", "items": {} },
                        "artifact_ids": { "type": "array", "items": { "type": "string" } }
                    },
                    "required": ["task_id", "claim_token", "summary_markdown"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "task_fail",
                "description": "Report an unrecoverable or retryable task failure.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "claim_token": { "type": "string" },
                        "reason": { "type": "string" },
                        "retryable": { "type": "boolean" }
                    },
                    "required": ["task_id", "claim_token", "reason"],
                    "additionalProperties": false
                }
            }),
        ]
    }

    /// Dispatches a JSON-RPC 2.0 request (returns `None` for notifications with no `id`).
    pub async fn dispatch_jsonrpc(&self, worker: &WorkerRecord, payload: Value) -> Option<Value> {
        let Some(obj) = payload.as_object() else {
            return Some(jsonrpc_error(
                Value::Null,
                -32600,
                "JSON-RPC payload must be an object",
            ));
        };

        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

        if id.is_none()
            || (matches!(id.as_ref(), Some(Value::Null)) && method.starts_with("notifications/"))
        {
            return None;
        }
        let req_id = id.unwrap_or(Value::Null);
        if method.is_empty() {
            return Some(jsonrpc_error(req_id, -32600, "missing JSON-RPC method"));
        }

        match method {
            "initialize" => Some(jsonrpc_ok(
                req_id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "qioqio-cloud-worker",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Use task_claim to lease queued work, task_heartbeat to renew and check cancellation, task_kv_* for task-scoped notes, task_artifact_upload_init + PUT for large files, and task_submit or task_fail to finish.",
                }),
            )),
            "ping" => Some(jsonrpc_ok(req_id, json!({}))),
            "tools/list" => Some(jsonrpc_ok(
                req_id,
                json!({ "tools": Self::tool_definitions() }),
            )),
            "tools/call" => {
                let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                    return Some(jsonrpc_error(req_id, -32602, "missing tool 'name'"));
                };
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match self.call_tool(worker, tool_name, args).await {
                    Ok(output) => {
                        let text = serde_json::to_string_pretty(&output).unwrap_or_default();
                        Some(jsonrpc_ok(
                            req_id,
                            json!({
                                "content": [{ "type": "text", "text": text }],
                                "structuredContent": output,
                                "isError": false,
                            }),
                        ))
                    }
                    Err(CloudWorkerError::InvalidInput(msg)) if msg.starts_with("unknown tool:") => {
                        Some(jsonrpc_error(req_id, -32602, &msg))
                    }
                    Err(err) => Some(jsonrpc_ok(
                        req_id,
                        json!({
                            "content": [{ "type": "text", "text": err.to_string() }],
                            "isError": true,
                        }),
                    )),
                }
            }
            other => Some(jsonrpc_error(
                req_id,
                -32601,
                &format!("method not found: {other}"),
            )),
        }
    }

    async fn call_tool(
        &self,
        worker: &WorkerRecord,
        tool_name: &str,
        args: Value,
    ) -> CloudWorkerResult<Value> {
        let now_ms = now_unix_ms();
        match tool_name {
            "worker_whoami" => {
                let pending_count = self.store.count_pending_for_worker(worker)?;
                Ok(json!({
                    "worker_id": worker.worker_id,
                    "name": worker.name,
                    "tags": worker.capabilities,
                    "pending_count": pending_count,
                    "server_time_utc": chrono::Utc::now().to_rfc3339(),
                }))
            }
            "task_claim" => {
                let preferred_tags: Vec<String> = args
                    .get("preferred_tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                for t in &preferred_tags {
                    check_antigravity_str("preferred_tags", t)?;
                }
                let lease_secs = args.get("lease_secs").and_then(Value::as_u64);
                let Some(claimed) =
                    self.store
                        .claim_next_task(worker, &preferred_tags, lease_secs, now_ms)?
                else {
                    return Ok(json!({ "task": null }));
                };

                let input_artifacts: Vec<Value> = claimed
                    .input_artifacts
                    .into_iter()
                    .map(|(art, ticket, secret)| {
                        let download_url = format!(
                            "{}/artifacts/download/{}?t={}",
                            self.public_base_url, ticket.ticket_id, secret
                        );
                        let expires_at = ms_to_rfc3339(ticket.expires_at_ms);
                        let curl_example = format!(
                            "curl -fL -H \"Authorization: Bearer {secret}\" \"{}/artifacts/download/{}\" -o \"{}\"",
                            self.public_base_url, ticket.ticket_id, art.name
                        );
                        json!({
                            "artifact_id": art.artifact_id,
                            "name": art.name,
                            "content_type": art.content_type,
                            "byte_len": art.byte_len,
                            "sha256": art.sha256_hex,
                            "download_url": download_url,
                            "download_token": secret,
                            "expires_at": expires_at,
                            "expires_at_ms": ticket.expires_at_ms,
                            "curl_example": curl_example,
                        })
                    })
                    .collect();

                Ok(json!({
                    "task": {
                        "task_id": claimed.task.task_id,
                        "kind": claimed.task.kind,
                        "title": claimed.task.title,
                        "prompt": claimed.task.prompt,
                        "context": claimed.task.payload,
                        "attempt": claimed.task.attempt,
                        "max_attempts": claimed.task.max_attempts,
                        "claim_token": claimed.lease.claim_token,
                        "lease_expires_at": ms_to_rfc3339(claimed.lease.expires_at_ms),
                        "lease_expires_at_ms": claimed.lease.expires_at_ms,
                        "input_artifacts": input_artifacts,
                    }
                }))
            }
            "task_heartbeat" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let progress_pct = args
                    .get("progress_pct")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let note = args.get("note").and_then(Value::as_str);
                let extend_lease_secs = args.get("extend_lease_secs").and_then(Value::as_u64);
                let out = self.store.heartbeat_task(
                    &worker.worker_id,
                    task_id,
                    claim_token,
                    progress_pct,
                    note,
                    extend_lease_secs,
                    now_ms,
                )?;
                Ok(json!({
                    "task_id": out.task_id,
                    "lease_expires_at": ms_to_rfc3339(out.lease_expires_at_ms),
                    "lease_expires_at_ms": out.lease_expires_at_ms,
                    "cancelled": out.cancelled,
                }))
            }
            "task_kv_get" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let key = args.get("key").and_then(Value::as_str);
                let entries =
                    self.store
                        .kv_get(&worker.worker_id, task_id, claim_token, key, now_ms)?;
                Ok(json!({
                    "task_id": task_id,
                    "provenance": UNTRUSTED_PROVENANCE,
                    "entries": entries,
                }))
            }
            "task_kv_put" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let key = required_str(&args, "key")?;
                let layer = args.get("layer").and_then(Value::as_str);
                let kind = args.get("kind").and_then(Value::as_str);
                let value = args.get("value").cloned().unwrap_or(Value::Null);
                let rec = self.store.kv_put(
                    &worker.worker_id,
                    task_id,
                    claim_token,
                    key,
                    layer,
                    kind,
                    &value,
                    now_ms,
                )?;
                Ok(json!({
                    "task_id": rec.task_id,
                    "key": rec.key,
                    "layer": rec.layer,
                    "kind": rec.kind,
                    "provenance": UNTRUSTED_PROVENANCE,
                    "updated_at_ms": rec.updated_at_ms,
                }))
            }
            "task_artifact_upload_init" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let filename = required_str(&args, "filename")?;
                let size_bytes = args.get("size_bytes").and_then(Value::as_u64).ok_or_else(|| {
                    CloudWorkerError::InvalidInput("missing integer 'size_bytes'".to_owned())
                })?;
                let sha256 = required_str(&args, "sha256")?;
                let content_type = args.get("content_type").and_then(Value::as_str);

                let init = self.store.init_output_artifact_upload(
                    &worker.worker_id,
                    task_id,
                    claim_token,
                    filename,
                    size_bytes,
                    sha256,
                    content_type,
                    now_ms,
                )?;
                let base_upload_url = format!(
                    "{}/artifacts/upload/{}",
                    self.public_base_url, init.ticket.ticket_id
                );
                let upload_url = format!("{base_upload_url}?t={}", init.raw_ticket_token);
                let curl_example = format!(
                    "curl -f -X PUT --data-binary \"@{}\" -H \"Authorization: Bearer {}\" \"{}\"",
                    init.artifact.name, init.raw_ticket_token, base_upload_url
                );
                Ok(json!({
                    "artifact_id": init.artifact.artifact_id,
                    "ticket_id": init.ticket.ticket_id,
                    "upload_url": upload_url,
                    "upload_token": init.raw_ticket_token,
                    "max_bytes": init.ticket.max_bytes,
                    "expires_at": ms_to_rfc3339(init.ticket.expires_at_ms),
                    "expires_at_ms": init.ticket.expires_at_ms,
                    "curl_example": curl_example,
                }))
            }
            "task_submit" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let summary_markdown = args
                    .get("summary_markdown")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CloudWorkerError::InvalidInput("missing string 'summary_markdown'".to_owned())
                    })?;
                let structured_result = args.get("structured_result").cloned();
                let citations: Vec<Value> = args
                    .get("citations")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let artifact_ids: Vec<String> = args
                    .get("artifact_ids")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();

                let outcome = self.store.submit_task(
                    &worker.worker_id,
                    task_id,
                    claim_token,
                    summary_markdown,
                    structured_result.clone(),
                    &citations,
                    &artifact_ids,
                    now_ms,
                )?;

                let mut enqueued_mission_id = outcome.task.enqueued_mission_id.clone();
                if !outcome.already_completed
                    && enqueued_mission_id.is_none()
                    && let Some(mission_spec) = outcome.task.on_complete_mission.clone()
                    && let Some(hook) = &self.mission_hook
                {
                    let event = CompleteMissionEvent {
                        task_id: outcome.task.task_id.clone(),
                        kind: outcome.task.kind.clone(),
                        worker_id: Some(worker.worker_id.clone()),
                        provenance: UNTRUSTED_PROVENANCE.to_owned(),
                        summary_markdown: summary_markdown.to_owned(),
                        structured_result,
                        citations,
                        artifacts: outcome.verified_artifacts.clone(),
                        kv_entries: outcome.kv_entries.clone(),
                        mission_spec,
                    };
                    match hook.on_complete_enqueue_mission(event).await {
                        Ok(Some(mid)) => {
                            let _ = self
                                .store
                                .record_enqueued_mission_id(&outcome.task.task_id, &mid);
                            enqueued_mission_id = Some(mid);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                task_id = %outcome.task.task_id,
                                error = %err,
                                "on_complete_enqueue_mission hook failed"
                            );
                        }
                    }
                }

                Ok(json!({
                    "task_id": outcome.task.task_id,
                    "status": outcome.task.status.as_str(),
                    "provenance": UNTRUSTED_PROVENANCE,
                    "already_completed": outcome.already_completed,
                    "verified_artifacts": outcome.verified_artifacts,
                    "enqueued_mission_id": enqueued_mission_id,
                }))
            }
            "task_fail" => {
                let task_id = required_str(&args, "task_id")?;
                let claim_token = required_str(&args, "claim_token")?;
                let reason = required_str(&args, "reason")?;
                let retryable = args
                    .get("retryable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let updated = self.store.fail_task(
                    &worker.worker_id,
                    task_id,
                    claim_token,
                    reason,
                    retryable,
                    now_ms,
                )?;
                Ok(json!({
                    "task_id": updated.task_id,
                    "status": updated.status.as_str(),
                    "attempt": updated.attempt,
                    "max_attempts": updated.max_attempts,
                }))
            }
            other => Err(CloudWorkerError::InvalidInput(format!(
                "unknown tool: {other}"
            ))),
        }
    }
}

fn required_str<'a>(args: &'a Value, key: &str) -> CloudWorkerResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CloudWorkerError::InvalidInput(format!("missing non-empty '{key}'")))
}

fn ms_to_rfc3339(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(0);
    let nanos = u32::try_from((ms % 1000) * 1_000_000).unwrap_or(0);
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default()
}

#[must_use]
pub fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

#[must_use]
pub fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}
