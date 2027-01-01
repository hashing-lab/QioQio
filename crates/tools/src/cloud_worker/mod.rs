//! Domain-agnostic asynchronous tools for delegating long-running tasks to a remote
//! or local Cloud Web Worker broker (`qioqio-cloud-worker`).
//!
//! Exposes 4 tools:
//! - `cloud_worker_enqueue`
//! - `cloud_worker_status`
//! - `cloud_worker_collect` (frames returned text with `wrap_untrusted_source` and stores
//!   downloaded artifacts strictly outside the workspace in an isolated directory)
//! - `cloud_worker_cancel`

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_cloud_worker::{
    ArtifactDirection, ArtifactStatus, CloudWorkerClient, DEFAULT_MAX_ARTIFACT_BYTES,
    EnqueueTaskRequest, OnCompleteMissionSpec, UNTRUSTED_PROVENANCE, sanitize_artifact_filename,
    validate_enqueue_task_request,
};
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec};
use serde_json::{Value, json};

use crate::fs_tools::resolve_workspace_path;
use crate::web::wrap_untrusted_source;

/// Configuration for the 4 `cloud_worker_*` local agent tools.
#[derive(Clone, Debug)]
pub struct CloudWorkerToolsConfig {
    pub broker_url: String,
    pub admin_token: String,
    /// Isolated base directory outside any workspace for downloaded worker artifacts.
    pub isolated_artifacts_dir: PathBuf,
    pub max_attach_bytes: u64,
}

/// Maximum raw attachment size compatible with the broker's 32 MiB JSON body limit
/// after base64 expansion (~4/3x overhead plus JSON envelope).
const MAX_JSON_BASE64_ATTACH_BYTES: u64 = 20 * 1024 * 1024;

impl Default for CloudWorkerToolsConfig {
    fn default() -> Self {
        Self {
            broker_url: "http://127.0.0.1:18086".to_owned(),
            admin_token: String::new(),
            isolated_artifacts_dir: std::env::temp_dir().join("qioqio-cloud-worker-artifacts"),
            max_attach_bytes: DEFAULT_MAX_ARTIFACT_BYTES.min(MAX_JSON_BASE64_ATTACH_BYTES),
        }
    }
}

impl CloudWorkerToolsConfig {
    fn build_client(&self, ctx: &ToolContext) -> Result<CloudWorkerClient, String> {
        let token = if !self.admin_token.trim().is_empty() {
            self.admin_token.trim().to_owned()
        } else if let Some(env_tok) = ctx
            .env
            .get("QIOQIO_CLOUD_WORKER_ADMIN_TOKEN")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env_tok.to_owned()
        } else {
            return Err(
                "cloud_worker tools require a configured admin_token or QIOQIO_CLOUD_WORKER_ADMIN_TOKEN"
                    .to_owned(),
            );
        };
        let url = ctx
            .env
            .get("QIOQIO_CLOUD_WORKER_URL")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.broker_url);
        CloudWorkerClient::new(url, token).map_err(|e| e.to_string())
    }

    fn resolve_isolated_task_dir(&self, ctx: &ToolContext, task_id: &str) -> PathBuf {
        let safe_tid = task_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect::<String>();
        let safe_tid = if safe_tid.is_empty() {
            "task".to_owned()
        } else {
            safe_tid
        };

        let candidate = if !self.isolated_artifacts_dir.as_os_str().is_empty() {
            self.isolated_artifacts_dir.clone()
        } else if let Some(home) = ctx
            .env
            .get("QIOQIO_HOME")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            PathBuf::from(home).join("cloud-workers")
        } else {
            std::env::temp_dir().join("qioqio-cloud-worker-artifacts")
        };

        let base = if is_inside_dir(&candidate, &ctx.workspace_root)
            || is_inside_dir(&candidate, &ctx.work_dir)
        {
            std::env::temp_dir().join("qioqio-cloud-worker-artifacts")
        } else {
            candidate
        };
        base.join(safe_tid).join("artifacts")
    }
}

fn is_inside_dir(candidate: &Path, root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut cur = candidate;
    let mut tail = Vec::new();
    let base = loop {
        if let Ok(canon) = std::fs::canonicalize(cur) {
            break canon;
        }
        let Some(name) = cur.file_name() else {
            return candidate.starts_with(&canon_root);
        };
        tail.push(name);
        let Some(parent) = cur.parent() else {
            return candidate.starts_with(&canon_root);
        };
        cur = parent;
    };
    let mut resolved = base;
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    resolved.starts_with(&canon_root)
}

/// Non-blocking tool to enqueue a Cloud Web Worker task with optional workspace attachments.
pub struct CloudWorkerEnqueueTool {
    config: CloudWorkerToolsConfig,
}

impl CloudWorkerEnqueueTool {
    #[must_use]
    pub fn new(config: CloudWorkerToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for CloudWorkerEnqueueTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "title": { "type": "string", "description": "Short task title." },
                "kind": { "type": "string", "description": "Domain-agnostic task kind (default: 'research')." },
                "prompt": { "type": "string", "description": "Explicit self-contained instructions for the cloud worker." },
                "context": { "type": "object", "description": "Explicit structured input payload (must not contain local secrets)." },
                "worker_id": { "type": "string", "description": "Optional target worker_id; omit for tag-based claim." },
                "required_tags": { "type": "array", "items": { "type": "string" } },
                "priority": { "type": "integer", "description": "Task priority (higher claimed first, default 50)." },
                "attach_paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional workspace-relative files to attach as read-only input artifacts."
                },
                "on_complete_enqueue_mission": {
                    "type": "object",
                    "description": "Optional downstream Mission Queue spec to trigger when this cloud task submits."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["prompt"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "cloud_worker_enqueue",
            "Enqueues an asynchronous task on the Cloud Web Worker broker and optionally attaches bounded workspace input files. Returns task_id immediately without blocking.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["cloud_worker".to_owned(), "async".to_owned()])
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if prompt.is_empty() {
            return Ok(ToolOutput::err("cloud_worker_enqueue requires non-empty 'prompt'"));
        }

        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("research")
            .to_owned();
        let payload = args.get("context").cloned().unwrap_or_else(|| json!({}));
        let target_worker_id = args
            .get("worker_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let required_tags: Vec<String> = args
            .get("required_tags")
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
        let priority = args
            .get("priority")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(50);

        let on_complete_enqueue_mission: Option<OnCompleteMissionSpec> =
            match args.get("on_complete_enqueue_mission") {
                Some(v) if !v.is_null() => match serde_json::from_value(v.clone()) {
                    Ok(spec) => Some(spec),
                    Err(err) => {
                        return Ok(ToolOutput::err(format!(
                            "invalid on_complete_enqueue_mission spec: {err}"
                        )));
                    }
                },
                _ => None,
            };

        let attach_paths: Vec<String> = args
            .get("attach_paths")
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

        let mut resolved_attachments: Vec<(String, Vec<u8>)> = Vec::with_capacity(attach_paths.len());
        for raw_path in &attach_paths {
            let resolved = match resolve_workspace_path(
                "cloud_worker_enqueue",
                raw_path,
                ctx,
                false,
                false,
            ) {
                Ok(p) => p,
                Err(err) => return Ok(ToolOutput::err(err.to_string())),
            };
            let meta = match tokio::fs::metadata(&resolved).await {
                Ok(m) => m,
                Err(err) => {
                    return Ok(ToolOutput::err(format!(
                        "failed to stat attachment '{raw_path}': {err}"
                    )));
                }
            };
            if !meta.is_file() {
                return Ok(ToolOutput::err(format!(
                    "attachment '{raw_path}' is not a regular file"
                )));
            }
            if meta.len() > self.config.max_attach_bytes {
                return Ok(ToolOutput::err(format!(
                    "attachment '{raw_path}' ({} bytes) exceeds max_attach_bytes ({})",
                    meta.len(),
                    self.config.max_attach_bytes
                )));
            }
            let bytes = match tokio::fs::read(&resolved).await {
                Ok(b) => b,
                Err(err) => {
                    return Ok(ToolOutput::err(format!(
                        "failed to read attachment '{raw_path}': {err}"
                    )));
                }
            };
            let fname = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment.bin");
            let safe_name = match sanitize_artifact_filename(fname) {
                Ok(s) => s,
                Err(err) => return Ok(ToolOutput::err(err.to_string())),
            };
            resolved_attachments.push((safe_name, bytes));
        }

        let req = EnqueueTaskRequest {
            title,
            kind,
            prompt: prompt.to_owned(),
            payload,
            target_worker_id,
            required_tags,
            priority,
            max_attempts: 3,
            on_complete_enqueue_mission,
        };
        if let Err(err) = validate_enqueue_task_request(&req) {
            return Ok(ToolOutput::err(err.to_string()));
        }

        let client = match self.config.build_client(ctx) {
            Ok(c) => c,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let task = match client.enqueue_task(&req).await {
            Ok(t) => t,
            Err(err) => return Ok(ToolOutput::err(format!("enqueue failed: {err}"))),
        };

        let mut attached = Vec::new();
        for (fname, bytes) in resolved_attachments {
            match client
                .attach_input_bytes(&task.task_id, &fname, None, &bytes)
                .await
            {
                Ok(art) => attached.push(art),
                Err(err) => {
                    let _ = client.cancel_task(&task.task_id).await;
                    return Ok(ToolOutput::err(format!(
                        "task '{}' cancelled because attaching '{}' failed: {err}",
                        task.task_id, fname
                    )));
                }
            }
        }

        let out = json!({
            "task_id": task.task_id,
            "status": task.status.as_str(),
            "attached_artifacts": attached,
        });
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&out).unwrap_or_default())
            .with_metadata("task_id", json!(task.task_id))
            .with_metadata("status", json!(task.status.as_str())))
    }
}

/// Read-only status polling tool for Cloud Web Worker tasks.
pub struct CloudWorkerStatusTool {
    config: CloudWorkerToolsConfig,
}

impl CloudWorkerStatusTool {
    #[must_use]
    pub fn new(config: CloudWorkerToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for CloudWorkerStatusTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "task_id": { "type": "string", "description": "Optional task_id for detailed status." },
                "status": { "type": "string", "description": "Optional status filter when listing tasks." }
            }),
        );
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "cloud_worker_status",
            "Polls Cloud Web Worker task status, lease progress, or lists queued/running/completed tasks.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["cloud_worker".to_owned(), "read_only".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let client = match self.config.build_client(ctx) {
            Ok(c) => c,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let task_id = args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(tid) = task_id {
            match client.get_task(tid).await {
                Ok(detail) => {
                    let progress_note_safe = detail
                        .task
                        .progress_note
                        .as_deref()
                        .map(|n| wrap_untrusted_source("cloud_web_worker", tid, n));
                    let summary = json!({
                        "task_id": detail.task.task_id,
                        "kind": detail.task.kind,
                        "status": detail.task.status.as_str(),
                        "provenance": detail.task.provenance,
                        "attempt": detail.task.attempt,
                        "progress_pct": detail.task.progress_pct,
                        "progress_note": progress_note_safe,
                        "worker_id": detail.active_lease.as_ref().map(|l| l.worker_id.clone()),
                        "lease_expires_at_ms": detail.active_lease.as_ref().map(|l| l.expires_at_ms),
                        "artifact_count": detail.artifacts.len(),
                        "kv_count": detail.kv_entries.len(),
                        "enqueued_mission_id": detail.task.enqueued_mission_id,
                    });
                    return Ok(ToolOutput::ok(
                        serde_json::to_string_pretty(&summary).unwrap_or_default(),
                    )
                    .with_metadata("task_id", json!(detail.task.task_id))
                    .with_metadata("status", json!(detail.task.status.as_str())));
                }
                Err(err) => return Ok(ToolOutput::err(format!("status query failed: {err}"))),
            }
        }

        let status_filter = args
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match client.list_tasks(status_filter).await {
            Ok(tasks) => {
                let rows: Vec<Value> = tasks
                    .iter()
                    .map(|t| {
                        json!({
                            "task_id": t.task_id,
                            "kind": t.kind,
                            "title": t.title,
                            "status": t.status.as_str(),
                            "provenance": t.provenance,
                            "progress_pct": t.progress_pct,
                            "enqueued_mission_id": t.enqueued_mission_id,
                        })
                    })
                    .collect();
                Ok(ToolOutput::ok(
                    serde_json::to_string_pretty(&json!({ "tasks": rows })).unwrap_or_default(),
                )
                .with_metadata("count", json!(rows.len())))
            }
            Err(err) => Ok(ToolOutput::err(format!("list tasks failed: {err}"))),
        }
    }
}

/// Collects completed task results wrapped in `wrap_untrusted_source` and downloads output
/// artifacts to an isolated directory outside the workspace with SHA-256 verification.
pub struct CloudWorkerCollectTool {
    config: CloudWorkerToolsConfig,
}

impl CloudWorkerCollectTool {
    #[must_use]
    pub fn new(config: CloudWorkerToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for CloudWorkerCollectTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "task_id": { "type": "string", "description": "Task ID to collect results and artifacts from." },
                "download_artifacts": {
                    "type": "boolean",
                    "description": "Download ready output artifacts into isolated storage with SHA-256 verification (default: true)."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["task_id"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "cloud_worker_collect",
            "Collects results and output artifacts from a Cloud Web Worker task. Frames worker text as untrusted_source and saves artifacts strictly outside the workspace with SHA-256 checksums.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["cloud_worker".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let task_id = args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if task_id.is_empty() {
            return Ok(ToolOutput::err("cloud_worker_collect requires non-empty 'task_id'"));
        }
        let download_artifacts = args
            .get("download_artifacts")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let client = match self.config.build_client(ctx) {
            Ok(c) => c,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let collected = match client.collect_task(task_id).await {
            Ok(c) => c,
            Err(err) => return Ok(ToolOutput::err(format!("collect failed: {err}"))),
        };

        let isolated_dir = self.config.resolve_isolated_task_dir(ctx, task_id);
        let mut artifact_summaries = Vec::new();

        for art in &collected.artifacts {
            if art.direction != ArtifactDirection::Output || art.status != ArtifactStatus::Ready {
                continue;
            }
            let safe_id = sanitize_artifact_filename(&art.artifact_id)
                .unwrap_or_else(|_| "artifact".to_owned());
            let safe_name = sanitize_artifact_filename(&art.name)
                .unwrap_or_else(|_| "artifact.bin".to_owned());
            let dest_path = isolated_dir.join(format!("{safe_id}_{safe_name}"));
            let local_path_str = if download_artifacts {
                match client
                    .download_artifact_to_file(&art.artifact_id, &dest_path, Some(&art.sha256_hex))
                    .await
                {
                    Ok((_bytes, _sha)) => Some(dest_path.display().to_string()),
                    Err(err) => {
                        return Ok(ToolOutput::err(format!(
                            "failed downloading/verifying artifact '{}': {err}",
                            art.artifact_id
                        )));
                    }
                }
            } else {
                None
            };
            artifact_summaries.push(json!({
                "artifact_id": art.artifact_id,
                "name": safe_name,
                "byte_len": art.byte_len,
                "sha256": art.sha256_hex,
                "provenance": UNTRUSTED_PROVENANCE,
                "isolated_path": local_path_str,
            }));
        }

        let mut raw_untrusted = String::new();
        if !collected.summary_markdown.trim().is_empty() {
            raw_untrusted.push_str("=== Worker Summary ===\n");
            raw_untrusted.push_str(collected.summary_markdown.trim());
            raw_untrusted.push_str("\n\n");
        }
        if let Some(sr) = &collected.structured_result {
            raw_untrusted.push_str("=== Structured Result ===\n");
            raw_untrusted.push_str(&serde_json::to_string_pretty(sr).unwrap_or_default());
            raw_untrusted.push_str("\n\n");
        }
        if !collected.citations.is_empty() {
            raw_untrusted.push_str("=== Citations ===\n");
            raw_untrusted.push_str(&serde_json::to_string_pretty(&collected.citations).unwrap_or_default());
            raw_untrusted.push_str("\n\n");
        }
        if !collected.kv_entries.is_empty() {
            raw_untrusted.push_str("=== Task KV Entries ===\n");
            raw_untrusted.push_str(&serde_json::to_string_pretty(&collected.kv_entries).unwrap_or_default());
            raw_untrusted.push('\n');
        }

        let worker_label = collected.worker_id.as_deref().unwrap_or("unknown_worker");
        let framed = wrap_untrusted_source(
            "cloud_web_worker",
            worker_label,
            raw_untrusted.trim(),
        );

        let mut header = format!(
            "Task ID: {}\nStatus: {}\nWorker: {}\nProvenance: {}\n",
            collected.task.task_id,
            collected.task.status.as_str(),
            worker_label,
            UNTRUSTED_PROVENANCE,
        );
        if let Some(mid) = &collected.task.enqueued_mission_id {
            header.push_str(&format!("Enqueued Mission ID: {mid}\n"));
        }
        if !artifact_summaries.is_empty() {
            header.push_str(&format!(
                "Isolated Artifacts (stored outside workspace):\n{}\n",
                serde_json::to_string_pretty(&artifact_summaries).unwrap_or_default()
            ));
        }

        let body = format!("{header}\n{framed}");
        Ok(ToolOutput::ok(body)
            .with_metadata("task_id", json!(collected.task.task_id))
            .with_metadata("status", json!(collected.task.status.as_str()))
            .with_metadata("provenance", json!(UNTRUSTED_PROVENANCE))
            .with_metadata("isolated_artifacts", json!(artifact_summaries)))
    }
}

/// Cancels a queued or active Cloud Web Worker task.
pub struct CloudWorkerCancelTool {
    config: CloudWorkerToolsConfig,
}

impl CloudWorkerCancelTool {
    #[must_use]
    pub fn new(config: CloudWorkerToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for CloudWorkerCancelTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "task_id": { "type": "string", "description": "Task ID to cancel." }
            }),
        );
        schema.insert("required".to_owned(), json!(["task_id"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "cloud_worker_cancel",
            "Cancels a queued or running Cloud Web Worker task; leased workers observe cancellation on their next heartbeat.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["cloud_worker".to_owned()])
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let task_id = args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if task_id.is_empty() {
            return Ok(ToolOutput::err("cloud_worker_cancel requires non-empty 'task_id'"));
        }

        let client = match self.config.build_client(ctx) {
            Ok(c) => c,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        match client.cancel_task(task_id).await {
            Ok(task) => {
                let out = json!({
                    "task_id": task.task_id,
                    "status": task.status.as_str(),
                });
                Ok(ToolOutput::ok(
                    serde_json::to_string_pretty(&out).unwrap_or_default(),
                )
                .with_metadata("task_id", json!(task.task_id))
                .with_metadata("status", json!(task.status.as_str())))
            }
            Err(err) => Ok(ToolOutput::err(format!("cancel failed: {err}"))),
        }
    }
}

/// Registers all 4 Cloud Web Worker tools (`cloud_worker_enqueue`, `cloud_worker_status`,
/// `cloud_worker_collect`, `cloud_worker_cancel`).
pub fn register_cloud_worker_tools(
    registry: &mut ToolRegistry,
    config: CloudWorkerToolsConfig,
) -> CoreResult<()> {
    registry.register_builtin(Arc::new(CloudWorkerEnqueueTool::new(config.clone())))?;
    registry.register_builtin(Arc::new(CloudWorkerStatusTool::new(config.clone())))?;
    registry.register_builtin(Arc::new(CloudWorkerCollectTool::new(config.clone())))?;
    registry.register_builtin(Arc::new(CloudWorkerCancelTool::new(config)))?;
    Ok(())
}
