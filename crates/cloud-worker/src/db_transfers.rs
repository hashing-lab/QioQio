use rusqlite::{OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::auth::{generate_token, sha256_str, verify_token_hash};
use crate::db::{CloudWorkerStore, row_to_artifact, row_to_ticket};
use crate::db_tasks::{fetch_task_tx, validate_active_lease_tx};
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::guard::{check_antigravity_str, sanitize_artifact_filename};
use crate::types::{
    ArtifactDirection, ArtifactRecord, ArtifactStatus, TransferOp, TransferTicketRecord,
    UNTRUSTED_PROVENANCE, now_unix_ms,
};

/// Result of `init_output_artifact_upload`.
#[derive(Clone, Debug)]
pub struct InitUploadOutcome {
    pub artifact: ArtifactRecord,
    pub ticket: TransferTicketRecord,
    pub raw_ticket_token: String,
}

impl CloudWorkerStore {
    /// Registers a ready input artifact for `task_id` (caller writes bytes to `artifact_abs_path`).
    pub fn register_input_artifact(
        &self,
        task_id: &str,
        raw_filename: &str,
        content_type: Option<&str>,
        sha256_hex: &str,
        byte_len: u64,
    ) -> CloudWorkerResult<ArtifactRecord> {
        let safe_name = sanitize_artifact_filename(raw_filename)?;
        let ct = content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream");
        check_antigravity_str("artifact.content_type", ct)?;

        if byte_len > self.max_artifact_bytes {
            return Err(CloudWorkerError::PayloadTooLarge(format!(
                "input artifact '{safe_name}' ({byte_len} bytes) exceeds max_artifact_bytes ({})",
                self.max_artifact_bytes
            )));
        }

        let artifact_id = format!("cwa_{}", Uuid::new_v4().simple());
        let rel_path = format!("{task_id}/input/{artifact_id}_{safe_name}");
        let now_ms = now_unix_ms();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = fetch_task_tx(&tx, task_id)?;
        let existing_total: i64 = tx.query_row(
            "SELECT COALESCE(SUM(byte_len), 0) FROM artifacts WHERE task_id = ?1",
            params![task_id],
            |r| r.get(0),
        )?;
        let existing_u64 = u64::try_from(existing_total).unwrap_or(0);
        if existing_u64.saturating_add(byte_len) > self.max_task_artifact_bytes {
            return Err(CloudWorkerError::PayloadTooLarge(format!(
                "task '{task_id}' total artifact bytes would exceed max_task_artifact_bytes ({})",
                self.max_task_artifact_bytes
            )));
        }

        tx.execute(
            "INSERT INTO artifacts (
                artifact_id, task_id, name, direction, provenance, content_type,
                sha256_hex, byte_len, storage_rel_path, status, created_at_ms
            ) VALUES (?1, ?2, ?3, 'input', ?4, ?5, ?6, ?7, ?8, 'ready', ?9)",
            params![
                artifact_id,
                task_id,
                safe_name,
                UNTRUSTED_PROVENANCE,
                ct,
                sha256_hex.to_ascii_lowercase(),
                byte_len as i64,
                rel_path,
                now_ms as i64,
            ],
        )?;
        let record = tx.query_row(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts WHERE artifact_id = ?1",
            params![artifact_id],
            row_to_artifact,
        )?;
        tx.commit()?;
        Ok(record)
    }

    /// Initializes a single-use upload ticket for an output artifact produced by the leased worker.
    #[allow(clippy::too_many_arguments)]
    pub fn init_output_artifact_upload(
        &self,
        worker_id: &str,
        task_id: &str,
        claim_token: &str,
        raw_filename: &str,
        size_bytes: u64,
        expected_sha256: &str,
        content_type: Option<&str>,
        now_ms: u64,
    ) -> CloudWorkerResult<InitUploadOutcome> {
        let safe_name = sanitize_artifact_filename(raw_filename)?;
        let sha_norm = expected_sha256.trim().to_ascii_lowercase();
        if sha_norm.len() != 64 || !sha_norm.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CloudWorkerError::InvalidInput(
                "expected sha256 must be a 64-character hex string".to_owned(),
            ));
        }
        let ct = content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream");
        check_antigravity_str("artifact.content_type", ct)?;

        if size_bytes > self.max_artifact_bytes {
            return Err(CloudWorkerError::PayloadTooLarge(format!(
                "requested size_bytes ({size_bytes}) exceeds max_artifact_bytes ({})",
                self.max_artifact_bytes
            )));
        }

        let max_bytes = if size_bytes == 0 {
            self.max_artifact_bytes
        } else {
            size_bytes.min(self.max_artifact_bytes)
        };

        let artifact_id = format!("cwa_{}", Uuid::new_v4().simple());
        let rel_path = format!("{task_id}/output/{artifact_id}_{safe_name}");
        let ticket_id = format!("cwk_{}", Uuid::new_v4().simple());
        let raw_ticket_token = generate_token("qqt_");
        let token_hash = sha256_str(&raw_ticket_token);
        let expires_at_ms = now_ms.saturating_add(self.ticket_ttl_secs * 1000);

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = validate_active_lease_tx(&tx, task_id, worker_id, claim_token, now_ms)?;

        let existing_total: i64 = tx.query_row(
            "SELECT COALESCE(SUM(byte_len), 0) FROM artifacts WHERE task_id = ?1",
            params![task_id],
            |r| r.get(0),
        )?;
        let existing_u64 = u64::try_from(existing_total).unwrap_or(0);
        let remaining_quota = self.max_task_artifact_bytes.saturating_sub(existing_u64);
        let reserve_bytes = if size_bytes == 0 {
            self.max_artifact_bytes.min(remaining_quota)
        } else {
            size_bytes
        };
        if reserve_bytes == 0 || existing_u64.saturating_add(reserve_bytes) > self.max_task_artifact_bytes {
            return Err(CloudWorkerError::PayloadTooLarge(format!(
                "task '{task_id}' total artifact bytes would exceed max_task_artifact_bytes ({})",
                self.max_task_artifact_bytes
            )));
        }
        let max_bytes = max_bytes.min(remaining_quota);

        tx.execute(
            "UPDATE tasks SET status = 'running', updated_at_ms = ?2 WHERE task_id = ?1 AND status = 'claimed'",
            params![task_id, now_ms as i64],
        )?;

        tx.execute(
            "INSERT INTO artifacts (
                artifact_id, task_id, name, direction, provenance, content_type,
                sha256_hex, byte_len, storage_rel_path, status, created_at_ms
            ) VALUES (?1, ?2, ?3, 'output', ?4, ?5, ?6, ?7, ?8, 'pending_upload', ?9)",
            params![
                artifact_id,
                task_id,
                safe_name,
                UNTRUSTED_PROVENANCE,
                ct,
                sha_norm,
                size_bytes as i64,
                rel_path,
                now_ms as i64,
            ],
        )?;

        tx.execute(
            "INSERT INTO transfer_tickets (
                ticket_id, token_hash, artifact_id, task_id, worker_id,
                op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, 'upload', ?6, ?7, ?8, NULL)",
            params![
                ticket_id,
                token_hash,
                artifact_id,
                task_id,
                worker_id,
                sha_norm,
                max_bytes as i64,
                expires_at_ms as i64,
            ],
        )?;

        let artifact = tx.query_row(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts WHERE artifact_id = ?1",
            params![artifact_id],
            row_to_artifact,
        )?;
        let ticket = tx.query_row(
            "SELECT ticket_id, token_hash, artifact_id, task_id, worker_id,
                    op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
             FROM transfer_tickets WHERE ticket_id = ?1",
            params![ticket_id],
            row_to_ticket,
        )?;
        tx.commit()?;

        Ok(InitUploadOutcome {
            artifact,
            ticket,
            raw_ticket_token,
        })
    }

    /// Fetches an artifact metadata record by ID.
    pub fn get_artifact(&self, artifact_id: &str) -> CloudWorkerResult<ArtifactRecord> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts WHERE artifact_id = ?1",
            params![artifact_id],
            row_to_artifact,
        )
        .optional()?
        .ok_or_else(|| CloudWorkerError::NotFound(format!("artifact '{artifact_id}' not found")))
    }

    /// Authenticates a transfer ticket and returns `(TransferTicketRecord, ArtifactRecord)`.
    pub fn authenticate_ticket(
        &self,
        ticket_id: &str,
        raw_secret: &str,
        expected_op: TransferOp,
        now_ms: u64,
    ) -> CloudWorkerResult<(TransferTicketRecord, ArtifactRecord)> {
        let conn = self.lock_conn();
        let ticket = conn
            .query_row(
                "SELECT ticket_id, token_hash, artifact_id, task_id, worker_id,
                        op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
                 FROM transfer_tickets WHERE ticket_id = ?1",
                params![ticket_id],
                row_to_ticket,
            )
            .optional()?
            .ok_or_else(|| {
                CloudWorkerError::Unauthorized("invalid transfer ticket".to_owned())
            })?;

        if !verify_token_hash(raw_secret, &ticket.token_hash) {
            return Err(CloudWorkerError::Unauthorized(
                "invalid transfer ticket secret".to_owned(),
            ));
        }
        if ticket.op != expected_op {
            return Err(CloudWorkerError::Forbidden(format!(
                "ticket operation '{}' cannot be used for '{}'",
                ticket.op.as_str(),
                expected_op.as_str()
            )));
        }
        if ticket.expires_at_ms <= now_ms {
            return Err(CloudWorkerError::Unauthorized(
                "transfer ticket expired".to_owned(),
            ));
        }
        if expected_op == TransferOp::Upload && ticket.used_at_ms.is_some() {
            return Err(CloudWorkerError::Conflict(
                "upload ticket has already been used".to_owned(),
            ));
        }

        let artifact = conn
            .query_row(
                "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                        sha256_hex, byte_len, storage_rel_path, status, created_at_ms
                 FROM artifacts WHERE artifact_id = ?1",
                params![ticket.artifact_id],
                row_to_artifact,
            )
            .optional()?
            .ok_or_else(|| {
                CloudWorkerError::NotFound(format!("artifact '{}' missing", ticket.artifact_id))
            })?;

        if expected_op == TransferOp::Download
            && (artifact.direction != ArtifactDirection::Input
                || artifact.status != ArtifactStatus::Ready)
        {
            return Err(CloudWorkerError::NotFound(
                "downloadable artifact is not ready".to_owned(),
            ));
        }

        Ok((ticket, artifact))
    }

    /// Atomically reserves a single-use upload ticket (`used_at_ms = now_ms`) inside `BEGIN IMMEDIATE`
    /// before moving the verified temp file into its final artifact path.
    pub fn claim_upload_ticket_for_commit(
        &self,
        ticket_id: &str,
        now_ms: u64,
    ) -> CloudWorkerResult<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ticket = tx
            .query_row(
                "SELECT ticket_id, token_hash, artifact_id, task_id, worker_id,
                        op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
                 FROM transfer_tickets WHERE ticket_id = ?1",
                params![ticket_id],
                row_to_ticket,
            )
            .optional()?
            .ok_or_else(|| CloudWorkerError::NotFound("transfer ticket disappeared".to_owned()))?;

        if ticket.used_at_ms.is_some() {
            return Err(CloudWorkerError::Conflict(
                "upload ticket already consumed".to_owned(),
            ));
        }
        if ticket.expires_at_ms <= now_ms {
            return Err(CloudWorkerError::Unauthorized(
                "upload ticket expired before commit".to_owned(),
            ));
        }

        let updated = tx.execute(
            "UPDATE transfer_tickets SET used_at_ms = ?2 WHERE ticket_id = ?1 AND used_at_ms IS NULL",
            params![ticket_id, now_ms as i64],
        )?;
        if updated == 0 {
            return Err(CloudWorkerError::Conflict(
                "upload ticket already consumed".to_owned(),
            ));
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks a claimed output artifact `ready` after its verified file is atomically in place.
    pub fn finalize_uploaded_artifact(
        &self,
        artifact_id: &str,
        actual_sha256: &str,
        actual_bytes: u64,
    ) -> CloudWorkerResult<ArtifactRecord> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE artifacts
             SET status = 'ready',
                 provenance = ?2,
                 sha256_hex = ?3,
                 byte_len = ?4
             WHERE artifact_id = ?1",
            params![
                artifact_id,
                UNTRUSTED_PROVENANCE,
                actual_sha256.to_ascii_lowercase(),
                actual_bytes as i64,
            ],
        )?;
        let updated = tx.query_row(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts WHERE artifact_id = ?1",
            params![artifact_id],
            row_to_artifact,
        )?;
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically commits a single-use upload ticket inside `BEGIN IMMEDIATE`.
    pub fn complete_upload_ticket(
        &self,
        ticket_id: &str,
        artifact_id: &str,
        actual_sha256: &str,
        actual_bytes: u64,
        now_ms: u64,
    ) -> CloudWorkerResult<ArtifactRecord> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ticket = tx
            .query_row(
                "SELECT ticket_id, token_hash, artifact_id, task_id, worker_id,
                        op, expected_sha256, max_bytes, expires_at_ms, used_at_ms
                 FROM transfer_tickets WHERE ticket_id = ?1",
                params![ticket_id],
                row_to_ticket,
            )
            .optional()?
            .ok_or_else(|| CloudWorkerError::NotFound("transfer ticket disappeared".to_owned()))?;

        if ticket.used_at_ms.is_some() {
            return Err(CloudWorkerError::Conflict(
                "upload ticket already consumed".to_owned(),
            ));
        }
        if ticket.expires_at_ms <= now_ms {
            return Err(CloudWorkerError::Unauthorized(
                "upload ticket expired before commit".to_owned(),
            ));
        }

        tx.execute(
            "UPDATE transfer_tickets SET used_at_ms = ?2 WHERE ticket_id = ?1 AND used_at_ms IS NULL",
            params![ticket_id, now_ms as i64],
        )?;
        tx.execute(
            "UPDATE artifacts
             SET status = 'ready',
                 provenance = ?2,
                 sha256_hex = ?3,
                 byte_len = ?4
             WHERE artifact_id = ?1",
            params![
                artifact_id,
                UNTRUSTED_PROVENANCE,
                actual_sha256.to_ascii_lowercase(),
                actual_bytes as i64,
            ],
        )?;
        let updated = tx.query_row(
            "SELECT artifact_id, task_id, name, direction, provenance, content_type,
                    sha256_hex, byte_len, storage_rel_path, status, created_at_ms
             FROM artifacts WHERE artifact_id = ?1",
            params![artifact_id],
            row_to_artifact,
        )?;
        tx.commit()?;
        Ok(updated)
    }
}
