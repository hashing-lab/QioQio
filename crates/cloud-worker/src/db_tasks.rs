use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::{constant_time_eq, generate_token, sha256_str};
use crate::db::{
    CloudWorkerStore, TASK_SELECT_COLS, row_to_artifact, row_to_kv, row_to_lease, row_to_task,
};
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::guard::{check_antigravity_json, check_antigravity_str, validate_enqueue_task_request};
use crate::types::{
    ArtifactDirection, ArtifactRecord, ArtifactStatus, CloudTaskSummaryRow, CollectTaskResponse,
    EnqueueTaskRequest, LeaseRecord, MAX_LEASE_SECS, MIN_LEASE_SECS, TaskDetailResponse,
    TaskKvRecord, TaskRecord, TaskStatus, TransferOp, TransferTicketRecord, UNTRUSTED_PROVENANCE,
    WorkerRecord, now_unix_ms,
};

/// Result of claiming the next task for a worker.
#[derive(Clone, Debug)]
pub struct ClaimedTask {
    pub task: TaskRecord,
    pub lease: LeaseRecord,
    pub input_artifacts: Vec<(ArtifactRecord, TransferTicketRecord, String)>,
}

/// Result of `heartbeat_task`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeartbeatOutcome {
    pub task_id: String,
    pub lease_expires_at_ms: u64,
    pub cancelled: bool,
}

/// Result of `submit_task`.
#[derive(Clone, Debug)]
pub struct SubmitOutcome {
    pub already_completed: bool,
    pub task: TaskRecord,
    pub verified_artifacts: Vec<ArtifactRecord>,
    pub kv_entries: Vec<TaskKvRecord>,
}

impl CloudWorkerStore {
    /// Enqueues a new task in `queued` state after Antigravity policy validation.
    pub fn enqueue_task(&self, req: &EnqueueTaskRequest) -> CloudWorkerResult<TaskRecord> {
        if req.prompt.trim().is_empty() {
            return Err(CloudWorkerError::InvalidInput(
                "task prompt must not be empty".to_owned(),
            ));
        }
        validate_enqueue_task_request(req)?;

        let task_id = format!("cwt_{}", Uuid::new_v4().simple());
        let kind = if req.kind.trim().is_empty() {
            "research".to_owned()
        } else {
            req.kind.trim().to_owned()
        };
        let title = if req.title.trim().is_empty() {
            req.prompt.chars().take(72).collect()
        } else {
            req.title.trim().to_owned()
        };
        let req_tags_json = serde_json::to_string(&req.required_tags)?;
        let payload_json = serde_json::to_string(&if req.payload.is_null() {
            json!({})
        } else {
            req.payload.clone()
        })?;
        let on_complete_json = req
            .on_complete_enqueue_mission
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let max_attempts = req.max_attempts.max(1);
        let now_ms = now_unix_ms();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO tasks (
                task_id, kind, title, prompt, status, provenance, target_worker_id,
                required_tags_json, priority, attempt, max_attempts, progress_pct,
                payload_json, on_complete_mission_json, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, ?8, 0, ?9, 0, ?10, ?11, ?12, ?12)",
            params![
                task_id,
                kind,
                title,
                req.prompt,
                UNTRUSTED_PROVENANCE,
                req.target_worker_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                req_tags_json,
                req.priority,
                max_attempts,
                payload_json,
                on_complete_json,
                now_ms as i64,
            ],
        )?;
        let record = fetch_task_tx(&tx, &task_id)?;
        tx.commit()?;
        Ok(record)
    }

    /// Reaps expired leases (`expires_at_ms <= now_ms`), returning tasks to `queued` or `dead_letter`.
    pub fn reap_expired_leases(&self, now_ms: u64) -> CloudWorkerResult<usize> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = reap_expired_leases_tx(&tx, now_ms)?;
        tx.commit()?;
        Ok(count)
    }

    /// Atomically claims the highest-priority eligible `queued` task for `worker`.
    pub fn claim_next_task(
        &self,
        worker: &WorkerRecord,
        preferred_tags: &[String],
        lease_secs: Option<u64>,
        now_ms: u64,
    ) -> CloudWorkerResult<Option<ClaimedTask>> {
        let eff_lease_secs = lease_secs
            .unwrap_or(self.default_lease_secs)
            .clamp(MIN_LEASE_SECS, MAX_LEASE_SECS);
        let expires_at_ms = now_ms.saturating_add(eff_lease_secs * 1000);
        let ticket_expires_ms = now_ms.saturating_add(self.ticket_ttl_secs.max(eff_lease_secs) * 1000);

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = reap_expired_leases_tx(&tx, now_ms)?;

        tx.execute(
            "UPDATE workers SET last_seen_ms = ?2 WHERE worker_id = ?1",
            params![worker.worker_id, now_ms as i64],
        )?;

        let sql = format!(
            "SELECT {TASK_SELECT_COLS} FROM tasks
             WHERE status = 'queued'
             ORDER BY priority DESC, created_at_ms ASC"
        );
        let candidates: Vec<TaskRecord> = {
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_task)?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let chosen = candidates
            .into_iter()
            .filter(|t| {
                if let Some(target) = &t.target_worker_id
                    && target != &worker.worker_id
                {
                    return false;
                }
                t.required_tags
                    .iter()
                    .all(|tag| worker.capabilities.contains(tag))
            })
            .max_by_key(|t| {
                let tag_boost = if preferred_tags.is_empty() {
                    0i32
                } else {
                    t.required_tags
                        .iter()
                        .filter(|tag| preferred_tags.contains(tag))
                        .count() as i32
                };
                // Prioritize target match, preferred tag overlap, explicit priority, FIFO created_at_ms.
                let targeted = i32::from(t.target_worker_id.as_deref() == Some(&worker.worker_id));
                (targeted, tag_boost, t.priority, std::cmp::Reverse(t.created_at_ms))
            });

        let Some(task) = chosen else {
            tx.commit()?;
            return Ok(None);
        };

        let lease_id = format!("cwl_{}", Uuid::new_v4().simple());
        let claim_token = generate_token("cwc_");
        let next_attempt = task.attempt.saturating_add(1);

        tx.execute(
            "UPDATE tasks
             SET status = 'claimed',
                 attempt = ?2,
                 last_claimed_worker_id = ?3,
                 last_claim_token = ?4,
                 updated_at_ms = ?5
             WHERE task_id = ?1",
            params![
                task.task_id,
                next_attempt,
                worker.worker_id,
                claim_token,
                now_ms as i64,
            ],
        )?;
        tx.execute(
            "INSERT INTO leases (lease_id, task_id, worker_id, claim_token, expires_at_ms, heartbeat_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                lease_id,
                task.task_id,
                worker.worker_id,
                claim_token,
                expires_at_ms as i64,
                now_ms as i64,
            ],
        )?;

        let input_artifacts = mint_input_download_tickets_tx(
            &tx,
            &task.task_id,
            &worker.worker_id,
            ticket_expires_ms,
        )?;

        let updated_task = fetch_task_tx(&tx, &task.task_id)?;
        let lease = LeaseRecord {
            lease_id,
            task_id: task.task_id,
            worker_id: worker.worker_id.clone(),
            claim_token,
            expires_at_ms,
            heartbeat_at_ms: now_ms,
        };
        tx.commit()?;
        Ok(Some(ClaimedTask {
            task: updated_task,
            lease,
            input_artifacts,
        }))
    }

    /// Renews a task lease and reports progress or cancellation status.
    #[allow(clippy::too_many_arguments)]
    pub fn heartbeat_task(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        progress_pct: Option<u32>,
        note: Option<&str>,
        extend_lease_secs: Option<u64>,
        now_ms: u64,
    ) -> CloudWorkerResult<HeartbeatOutcome> {
        if let Some(note_str) = note {
            check_antigravity_str("heartbeat.note", note_str)?;
        }
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;
        let task = fetch_task_tx(&tx, task_id)?;
        if task.status == TaskStatus::Cancelled {
            tx.commit()?;
            return Ok(HeartbeatOutcome {
                task_id: task_id.to_owned(),
                lease_expires_at_ms: now_ms,
                cancelled: true,
            });
        }
        let new_expires_ms = match extend_lease_secs {
            Some(secs) => now_ms.saturating_add(secs.clamp(MIN_LEASE_SECS, MAX_LEASE_SECS) * 1000),
            None => lease
                .expires_at_ms
                .max(now_ms.saturating_add(self.default_lease_secs * 1000)),
        };
        let next_pct = progress_pct
            .map(|p| p.min(100))
            .unwrap_or(task.progress_pct);

        tx.execute(
            "UPDATE leases SET expires_at_ms = ?2, heartbeat_at_ms = ?3 WHERE task_id = ?1",
            params![task_id, new_expires_ms as i64, now_ms as i64],
        )?;
        tx.execute(
            "UPDATE tasks
             SET status = 'running',
                 progress_pct = ?2,
                 progress_note = COALESCE(?3, progress_note),
                 updated_at_ms = ?4
             WHERE task_id = ?1",
            params![task_id, next_pct, note, now_ms as i64],
        )?;
        tx.execute(
            "UPDATE workers SET last_seen_ms = ?2 WHERE worker_id = ?1",
            params![worker_id, now_ms as i64],
        )?;
        tx.commit()?;
        Ok(HeartbeatOutcome {
            task_id: task_id.to_owned(),
            lease_expires_at_ms: new_expires_ms,
            cancelled: false,
        })
    }

    /// Reads task-scoped KV entries (strictly verified against active lease).
    pub fn kv_get(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        key: Option<&str>,
        now_ms: u64,
    ) -> CloudWorkerResult<Vec<TaskKvRecord>> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;
        let entries = if let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = tx.prepare(
                "SELECT task_id, key, layer, kind, value_json, author_worker_id, updated_at_ms
                 FROM task_kv WHERE task_id = ?1 AND key = ?2",
            )?;
            let rows = stmt.query_map(params![task_id, k], row_to_kv)?;
            rows.collect::<Result<Vec<_>, _>>()?
        } else {
            let mut stmt = tx.prepare(
                "SELECT task_id, key, layer, kind, value_json, author_worker_id, updated_at_ms
                 FROM task_kv WHERE task_id = ?1 ORDER BY key ASC",
            )?;
            let rows = stmt.query_map(params![task_id], row_to_kv)?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        tx.commit()?;
        Ok(entries)
    }

    /// Writes a task-scoped KV entry (strictly verified against active lease + Antigravity guard).
    #[allow(clippy::too_many_arguments)]
    pub fn kv_put(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        key: &str,
        layer: Option<&str>,
        kind: Option<&str>,
        value: &Value,
        now_ms: u64,
    ) -> CloudWorkerResult<TaskKvRecord> {
        let key = key.trim();
        if key.is_empty() {
            return Err(CloudWorkerError::InvalidInput(
                "task_kv key must not be empty".to_owned(),
            ));
        }
        check_antigravity_str("task_kv.key", key)?;
        check_antigravity_json("task_kv.value", value)?;

        let layer = match layer.map(str::trim).unwrap_or("working") {
            "archive" => "archive",
            _ => "working",
        };
        let kind = match kind.map(str::trim).unwrap_or("finding") {
            "fact" => "fact",
            "hint" => "hint",
            _ => "finding",
        };
        let value_json = serde_json::to_string(value)?;

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;
        tx.execute(
            "INSERT INTO task_kv (task_id, key, layer, kind, value_json, author_worker_id, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(task_id, key) DO UPDATE SET
                layer = excluded.layer,
                kind = excluded.kind,
                value_json = excluded.value_json,
                author_worker_id = excluded.author_worker_id,
                updated_at_ms = excluded.updated_at_ms",
            params![task_id, key, layer, kind, value_json, worker_id, now_ms as i64],
        )?;
        tx.commit()?;
        Ok(TaskKvRecord {
            task_id: task_id.to_owned(),
            key: key.to_owned(),
            layer: layer.to_owned(),
            kind: kind.to_owned(),
            value: value.clone(),
            author_worker_id: worker_id.to_owned(),
            updated_at_ms: now_ms,
        })
    }

    /// Idempotently completes a leased task (`(task_id, claim_token)`), checking all referenced
    /// output artifacts are `ready` and enforcing `provenance = "untrusted"`.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_task(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        summary_markdown: &str,
        structured_result: Option<Value>,
        citations: &[Value],
        artifact_ids: &[String],
        now_ms: u64,
    ) -> CloudWorkerResult<SubmitOutcome> {
        check_antigravity_str("task_submit.summary_markdown", summary_markdown)?;
        if let Some(sr) = &structured_result {
            check_antigravity_json("task_submit.structured_result", sr)?;
        }
        for c in citations {
            check_antigravity_json("task_submit.citations", c)?;
        }

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (task, claimed_worker, claimed_tok) = fetch_task_with_claim_tx(&tx, task_id)?;

        // Idempotent replay check for same (task_id, claim_token).
        if task.status == TaskStatus::Completed {
            if claimed_worker.as_deref() == Some(worker_id)
                && claimed_tok
                    .as_deref()
                    .is_some_and(|tok| constant_time_eq(tok.as_bytes(), claim_token.as_bytes()))
            {
                let verified_artifacts = list_ready_output_artifacts_tx(&tx, task_id, artifact_ids)?;
                let kv_entries = list_task_kv_tx(&tx, task_id)?;
                tx.commit()?;
                return Ok(SubmitOutcome {
                    already_completed: true,
                    task,
                    verified_artifacts,
                    kv_entries,
                });
            }
            return Err(CloudWorkerError::Conflict(format!(
                "task '{task_id}' already completed under a different lease"
            )));
        }

        let _ = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;

        // Verify all referenced output artifacts are ready.
        let mut verified_artifacts = Vec::with_capacity(artifact_ids.len());
        for aid in artifact_ids {
            let art = tx
                .query_row(
                    "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                            sha256_hex, byte_len, storage_rel_path, status, created_at_ms
                     FROM artifacts WHERE artifact_id = ?1 AND task_id = ?2",
                    params![aid, task_id],
                    row_to_artifact,
                )
                .optional()?
                .ok_or_else(|| {
                    CloudWorkerError::NotFound(format!(
                        "artifact '{aid}' not found for task '{task_id}'"
                    ))
                })?;
            if art.direction != ArtifactDirection::Output {
                return Err(CloudWorkerError::InvalidInput(format!(
                    "artifact '{aid}' is not an output artifact"
                )));
            }
            if art.status != ArtifactStatus::Ready {
                return Err(CloudWorkerError::Conflict(format!(
                    "artifact '{aid}' upload not completed (status = {})",
                    art.status.as_str()
                )));
            }
            verified_artifacts.push(art);
        }

        let result_obj = json!({
            "provenance": UNTRUSTED_PROVENANCE,
            "worker_id": worker_id,
            "summary_markdown": summary_markdown,
            "structured_result": structured_result,
            "citations": citations,
            "artifact_ids": artifact_ids,
        });
        let result_json = serde_json::to_string(&result_obj)?;

        tx.execute(
            "UPDATE tasks
             SET status = 'completed',
                 provenance = ?2,
                 progress_pct = 100,
                 result_json = ?3,
                 updated_at_ms = ?4,
                 completed_at_ms = ?4
             WHERE task_id = ?1",
            params![task_id, UNTRUSTED_PROVENANCE, result_json, now_ms as i64],
        )?;
        tx.execute("DELETE FROM leases WHERE task_id = ?1", params![task_id])?;
        tx.execute(
            "UPDATE workers SET last_seen_ms = ?2 WHERE worker_id = ?1",
            params![worker_id, now_ms as i64],
        )?;

        let updated = fetch_task_tx(&tx, task_id)?;
        let kv_entries = list_task_kv_tx(&tx, task_id)?;
        tx.commit()?;

        Ok(SubmitOutcome {
            already_completed: false,
            task: updated,
            verified_artifacts,
            kv_entries,
        })
    }

    /// Idempotently records `enqueued_mission_id` after the downstream mission hook runs.
    pub fn record_enqueued_mission_id(
        &self,
        task_id: &str,
        mission_id: &str,
    ) -> CloudWorkerResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE tasks SET enqueued_mission_id = ?2
             WHERE task_id = ?1 AND enqueued_mission_id IS NULL",
            params![task_id, mission_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Worker reports a task failure (either requeuing if `retryable` and attempts remain, or `failed`).
    pub fn fail_task(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        reason: &str,
        retryable: bool,
        now_ms: u64,
    ) -> CloudWorkerResult<TaskRecord> {
        check_antigravity_str("task_fail.reason", reason)?;
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = fetch_task_tx(&tx, task_id)?;
        let _ = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;

        let next_status = if retryable && task.attempt < task.max_attempts {
            TaskStatus::Queued
        } else {
            TaskStatus::Failed
        };
        let completed_at = if next_status.is_terminal() {
            Some(now_ms as i64)
        } else {
            None
        };

        tx.execute(
            "UPDATE tasks
             SET status = ?2,
                 error_text = ?3,
                 updated_at_ms = ?4,
                 completed_at_ms = ?5
             WHERE task_id = ?1",
            params![
                task_id,
                next_status.as_str(),
                reason,
                now_ms as i64,
                completed_at,
            ],
        )?;
        tx.execute("DELETE FROM leases WHERE task_id = ?1", params![task_id])?;
        let updated = fetch_task_tx(&tx, task_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Cancels a queued or active task locally (worker detects on next heartbeat).
    pub fn cancel_task(&self, task_id: &str) -> CloudWorkerResult<TaskRecord> {
        let now_ms = now_unix_ms();
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = fetch_task_tx(&tx, task_id)?;
        if task.status.is_terminal() {
            tx.commit()?;
            return Ok(task);
        }
        tx.execute(
            "UPDATE tasks SET status = 'cancelled', updated_at_ms = ?2, completed_at_ms = ?2
             WHERE task_id = ?1",
            params![task_id, now_ms as i64],
        )?;
        tx.execute("DELETE FROM leases WHERE task_id = ?1", params![task_id])?;
        let updated = fetch_task_tx(&tx, task_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Lists tasks optionally filtered by status.
    pub fn list_tasks(&self, status_filter: Option<&str>) -> CloudWorkerResult<Vec<TaskRecord>> {
        let conn = self.lock_conn();
        let mut out = Vec::new();
        if let Some(status) = status_filter.map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!(
                "SELECT {TASK_SELECT_COLS} FROM tasks WHERE status = ?1 ORDER BY updated_at_ms DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![status], row_to_task)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks ORDER BY updated_at_ms DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_task)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Returns task detail (task, active lease, artifacts, KV entries).
    pub fn get_task_detail(&self, task_id: &str) -> CloudWorkerResult<TaskDetailResponse> {
        let conn = self.lock_conn();
        let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks WHERE task_id = ?1");
        let task = conn
            .query_row(&sql, params![task_id], row_to_task)
            .optional()?
            .ok_or_else(|| CloudWorkerError::NotFound(format!("task '{task_id}' not found")))?;
        let active_lease = conn
            .query_row(
                "SELECT lease_id, task_id, worker_id, claim_token, expires_at_ms, heartbeat_at_ms
                 FROM leases WHERE task_id = ?1",
                params![task_id],
                row_to_lease,
            )
            .optional()?;
        let artifacts = list_all_artifacts_conn(&conn, task_id)?;
        let kv_entries = list_task_kv_conn(&conn, task_id)?;
        Ok(TaskDetailResponse {
            task,
            active_lease,
            artifacts,
            kv_entries,
        })
    }

    /// Collects task results, forced `untrusted` provenance, artifacts, and KV entries.
    pub fn collect_task(&self, task_id: &str) -> CloudWorkerResult<CollectTaskResponse> {
        let detail = self.get_task_detail(task_id)?;
        let mut summary_markdown = String::new();
        let mut structured_result = None;
        let mut citations = Vec::new();
        let mut worker_id = detail.active_lease.as_ref().map(|l| l.worker_id.clone());

        if let Some(res) = &detail.task.result {
            summary_markdown = res
                .get("summary_markdown")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            structured_result = res.get("structured_result").cloned().filter(|v| !v.is_null());
            citations = res
                .get("citations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if worker_id.is_none() {
                worker_id = res
                    .get("worker_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        if worker_id.is_none() {
            let conn = self.lock_conn();
            worker_id = conn
                .query_row(
                    "SELECT last_claimed_worker_id FROM tasks WHERE task_id = ?1",
                    params![task_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
        }

        Ok(CollectTaskResponse {
            task: detail.task,
            worker_id,
            provenance: UNTRUSTED_PROVENANCE.to_owned(),
            summary_markdown,
            structured_result,
            citations,
            artifacts: detail.artifacts,
            kv_entries: detail.kv_entries,
        })
    }

    /// Builds summary rows suitable for `qioqio_daemon::protocol::MissionSummarySnapshot::cloud_tasks`.
    pub fn list_task_summaries(&self, limit: usize) -> CloudWorkerResult<Vec<CloudTaskSummaryRow>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT t.task_id, t.kind, t.status, COALESCE(l.worker_id, t.last_claimed_worker_id),
                    t.provenance, t.enqueued_mission_id,
                    (SELECT COUNT(*) FROM artifacts a WHERE a.task_id = t.task_id AND a.status = 'ready')
             FROM tasks t
             LEFT JOIN leases l ON l.task_id = t.task_id
             ORDER BY t.updated_at_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let raw_status: String = r.get(2)?;
            let status = TaskStatus::from_db(&raw_status).summary_status().to_owned();
            Ok(CloudTaskSummaryRow {
                task_id: r.get(0)?,
                kind: r.get(1)?,
                status,
                worker_id: r.get(3)?,
                provenance: Some(r.get::<_, String>(4)?),
                enqueued_mission_id: r.get(5)?,
                artifact_count: usize::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

pub(crate) fn fetch_task_tx(tx: &Transaction<'_>, task_id: &str) -> CloudWorkerResult<TaskRecord> {
    let sql = format!("SELECT {TASK_SELECT_COLS} FROM tasks WHERE task_id = ?1");
    tx.query_row(&sql, params![task_id], row_to_task)
        .optional()?
        .ok_or_else(|| CloudWorkerError::NotFound(format!("task '{task_id}' not found")))
}

fn fetch_task_with_claim_tx(
    tx: &Transaction<'_>,
    task_id: &str,
) -> CloudWorkerResult<(TaskRecord, Option<String>, Option<String>)> {
    let task = fetch_task_tx(tx, task_id)?;
    let (w, tok): (Option<String>, Option<String>) = tx.query_row(
        "SELECT last_claimed_worker_id, last_claim_token FROM tasks WHERE task_id = ?1",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((task, w, tok))
}

pub(crate) fn validate_active_lease_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    worker_id: &str,
    claim_token: &str,
    now_ms: u64,
) -> CloudWorkerResult<LeaseRecord> {
    let lease = tx
        .query_row(
            "SELECT lease_id, task_id, worker_id, claim_token, expires_at_ms, heartbeat_at_ms
             FROM leases WHERE task_id = ?1",
            params![task_id],
            row_to_lease,
        )
        .optional()?
        .ok_or_else(|| {
            CloudWorkerError::Unauthorized(format!("no active lease for task '{task_id}'"))
        })?;

    if lease.worker_id != worker_id
        || !constant_time_eq(lease.claim_token.as_bytes(), claim_token.as_bytes())
    {
        return Err(CloudWorkerError::Unauthorized(
            "claim_token or worker_id does not match active lease".to_owned(),
        ));
    }
    if lease.expires_at_ms <= now_ms {
        return Err(CloudWorkerError::Conflict(format!(
            "lease for task '{task_id}' expired"
        )));
    }
    let task = fetch_task_tx(tx, task_id)?;
    if !matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
        return Err(CloudWorkerError::Conflict(format!(
            "task '{task_id}' is in status '{}', not leased",
            task.status.as_str()
        )));
    }
    Ok(lease)
}

fn reap_expired_leases_tx(tx: &Transaction<'_>, now_ms: u64) -> CloudWorkerResult<usize> {
    let expired: Vec<(String, u32, u32)> = {
        let mut stmt = tx.prepare(
            "SELECT l.task_id, t.attempt, t.max_attempts
             FROM leases l
             JOIN tasks t ON t.task_id = l.task_id
             WHERE l.expires_at_ms <= ?1 AND t.status IN ('claimed', 'running')",
        )?;
        let rows = stmt.query_map(params![now_ms as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let count = expired.len();
    for (task_id, attempt, max_attempts) in expired {
        tx.execute("DELETE FROM leases WHERE task_id = ?1", params![task_id])?;
        if attempt < max_attempts {
            tx.execute(
                "UPDATE tasks SET status = 'queued', updated_at_ms = ?2 WHERE task_id = ?1",
                params![task_id, now_ms as i64],
            )?;
        } else {
            tx.execute(
                "UPDATE tasks
                 SET status = 'dead_letter',
                     error_text = 'lease expired after max_attempts',
                     updated_at_ms = ?2,
                     completed_at_ms = ?2
                 WHERE task_id = ?1",
                params![task_id, now_ms as i64],
            )?;
        }
    }
    Ok(count)
}

fn mint_input_download_tickets_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    worker_id: &str,
    expires_at_ms: u64,
) -> CloudWorkerResult<Vec<(ArtifactRecord, TransferTicketRecord, String)>> {
    let artifacts = {
        let mut stmt = tx.prepare(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts
             WHERE task_id = ?1 AND direction = 'input' AND status = 'ready'
             ORDER BY created_at_ms ASC",
        )?;
        let rows = stmt.query_map(params![task_id], row_to_artifact)?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut out = Vec::with_capacity(artifacts.len());
    for art in artifacts {
        let ticket_id = format!("cwk_{}", Uuid::new_v4().simple());
        let raw_secret = generate_token("qqt_");
        let token_hash = sha256_str(&raw_secret);
        tx.execute(
            "INSERT INTO transfer_tickets (
                ticket_id, token_hash, artifact_id, task_id, worker_id,
                op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, 'download', ?6, ?7, ?8, NULL)",
            params![
                ticket_id,
                token_hash,
                art.artifact_id,
                task_id,
                worker_id,
                art.sha256_hex,
                art.byte_len as i64,
                expires_at_ms as i64,
            ],
        )?;
        let ticket = TransferTicketRecord {
            ticket_id,
            token_hash,
            artifact_id: art.artifact_id.clone(),
            task_id: task_id.to_owned(),
            worker_id: worker_id.to_owned(),
            op: TransferOp::Download,
            expected_sha256: Some(art.sha256_hex.clone()),
            max_bytes: art.byte_len,
            expires_at_ms,
            used_at_ms: None,
        };
        out.push((art, ticket, raw_secret));
    }
    Ok(out)
}

fn list_ready_output_artifacts_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    artifact_ids: &[String],
) -> CloudWorkerResult<Vec<ArtifactRecord>> {
    let mut out = Vec::with_capacity(artifact_ids.len());
    for aid in artifact_ids {
        if let Some(art) = tx
            .query_row(
                "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                        sha256_hex, byte_len, storage_rel_path, status, created_at_ms
                 FROM artifacts WHERE artifact_id = ?1 AND task_id = ?2",
                params![aid, task_id],
                row_to_artifact,
            )
            .optional()?
        {
            out.push(art);
        }
    }
    Ok(out)
}

fn list_all_artifacts_conn(
    conn: &rusqlite::Connection,
    task_id: &str,
) -> CloudWorkerResult<Vec<ArtifactRecord>> {
    let mut stmt = conn.prepare(
        "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                sha256_hex, byte_len, storage_rel_path, status, created_at_ms
         FROM artifacts WHERE task_id = ?1 ORDER BY created_at_ms ASC",
    )?;
    let rows = stmt.query_map(params![task_id], row_to_artifact)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn list_task_kv_tx(tx: &Transaction<'_>, task_id: &str) -> CloudWorkerResult<Vec<TaskKvRecord>> {
    let mut stmt = tx.prepare(
        "SELECT task_id, key, layer, kind, value_json, author_worker_id, updated_at_ms
         FROM task_kv WHERE task_id = ?1 ORDER BY key ASC",
    )?;
    let rows = stmt.query_map(params![task_id], row_to_kv)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn list_task_kv_conn(
    conn: &rusqlite::Connection,
    task_id: &str,
) -> CloudWorkerResult<Vec<TaskKvRecord>> {
    let mut stmt = conn.prepare(
        "SELECT task_id, key, layer, kind, value_json, author_worker_id, updated_at_ms
         FROM task_kv WHERE task_id = ?1 ORDER BY key ASC",
    )?;
    let rows = stmt.query_map(params![task_id], row_to_kv)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}
