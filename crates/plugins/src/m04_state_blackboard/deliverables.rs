use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use chrono::Utc;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery, BlackboardStore,
    CoreError, CoreResult, EventLog, SandboxHandle, SandboxProvider, fnv1a_hex,
};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;

use crate::m07_deterministic_verifier::{VerifierCommand, run_verifier_command};

use super::ledger::{slugify, truncate_inline, verify_evidence_event};
use super::store_sqlite::kind_to_str;
use super::types::{
    ATTEMPT_KEY_PREFIX, AttemptRecord, AttemptStatus, Blackboard, BlackboardDagEdge,
    BlackboardDagNode, DELIVERABLE_KEY_PREFIX, DeliverableRecord, DeliverableStatus,
    DeliverableWriteRequest, LEDGER_QUERY_TOP_K,
};

#[derive(Default)]
pub(crate) struct CancelListeners {
    pub(crate) tokens: Vec<CancellationToken>,
    pub(crate) watches: Vec<watch::Sender<bool>>,
}

impl CancelListeners {
    pub(crate) fn fire_all(&self) {
        for token in &self.tokens {
            token.cancel();
        }
        for tx in &self.watches {
            let _ = tx.send(true);
        }
    }
}

pub async fn load_deliverables(store: &dyn BlackboardStore) -> CoreResult<Vec<DeliverableRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(DELIVERABLE_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut items = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Ok(rec) = serde_json::from_value::<DeliverableRecord>(entry.value) {
            items.push(rec);
        }
    }
    Ok(items)
}

pub(crate) async fn record_deliverable_inner(
    store: &dyn BlackboardStore,
    ledger_mutex: &AsyncMutex<()>,
    req: DeliverableWriteRequest,
) -> CoreResult<(DeliverableRecord, bool)> {
    if req.name.trim().is_empty() || req.value.trim().is_empty() {
        return Err(CoreError::Blackboard(
            "deliverable name and value must not be empty".to_owned(),
        ));
    }
    let kind = if req.kind.trim().is_empty() {
        "deliverable".to_owned()
    } else {
        req.kind.trim().to_owned()
    };
    let canonical = format!("{}|{}|{}", kind, req.name.trim(), req.value.trim());
    let value_hash = fnv1a_hex(canonical.as_bytes());
    let id = req
        .id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("deliv-{}-{}", slugify(&req.name), &value_hash[..8]));

    let _guard = ledger_mutex.lock().await;
    let existing = load_deliverables(store).await?;
    if let Some(found) = existing
        .into_iter()
        .find(|d| d.value_hash == value_hash || d.id == id)
    {
        return Ok((found, true));
    }

    let record = DeliverableRecord {
        id: id.clone(),
        name: req.name.trim().to_owned(),
        kind,
        value: req.value,
        value_hash,
        evidence_event_id: req.evidence_event_id,
        from_facts: req.from_facts,
        status: DeliverableStatus::Pending,
        verifier: None,
        verification_detail: None,
        author: req.author.clone(),
        recorded_at: Utc::now(),
        verified_at: None,
    };

    let key = format!("{DELIVERABLE_KEY_PREFIX}{id}");
    let entry = BlackboardEntry::new(
        key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Finding,
        serde_json::to_value(&record)?,
        req.author,
    );
    store.write(entry).await?;
    Ok((record, false))
}

/// Auto-verifies a `Pending` deliverable when the session `event_log` contains a real,
/// non-error, non-timed-out `ToolResult` witnessing it—either matching `evidence_event_id`
/// (by `EventId` or `call_id`) or containing the deliverable value verbatim (`len >= 8`).
/// Hallucinated deliverables not witnessed in any real tool output remain `Pending`.
pub(crate) async fn try_auto_verify_deliverable_from_event_log(
    store: &dyn BlackboardStore,
    event_log: &dyn EventLog,
    ledger_mutex: &AsyncMutex<()>,
    listeners: &Arc<StdMutex<CancelListeners>>,
    record: DeliverableRecord,
) -> CoreResult<DeliverableRecord> {
    if record.status == DeliverableStatus::Verified {
        return Ok(record);
    }
    if let Some(ev_id) = record.evidence_event_id.as_deref()
        && let Ok(snap) = verify_evidence_event(event_log, ev_id).await
        && !snap.should_downgrade
    {
        return finalize_deliverable_verification(
            store,
            ledger_mutex,
            listeners,
            &record.id,
            DeliverableVerdict {
                passed: true,
                verifier: "event_log".to_owned(),
                detail: snap
                    .command_snapshot
                    .unwrap_or_else(|| format!("event:{ev_id}")),
                evidence_event_id: Some(snap.event_id),
            },
        )
        .await;
    }

    let needle = record.value.trim();
    if needle.len() < 8 {
        return Ok(record);
    }
    let Ok(events) = event_log.all_events().await else {
        return Ok(record);
    };
    let witness = events.iter().rev().find_map(|ev| {
        if let qioqio_core::EventPayload::ToolResult {
            tool_name, output, ..
        } = &ev.payload
        {
            let timed_out = output
                .metadata
                .get("timed_out")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let exit_nonzero = output
                .metadata
                .get("exit_code")
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0);
            if !output.is_error
                && !timed_out
                && !exit_nonzero
                && output.content.contains(needle)
            {
                return Some((ev.id.as_str().to_owned(), tool_name.clone()));
            }
        }
        None
    });
    if let Some((ev_id, tool_name)) = witness {
        return finalize_deliverable_verification(
            store,
            ledger_mutex,
            listeners,
            &record.id,
            DeliverableVerdict {
                passed: true,
                verifier: "event_log_witness".to_owned(),
                detail: format!("witnessed in {tool_name} output ({ev_id})"),
                evidence_event_id: Some(ev_id),
            },
        )
        .await;
    }
    Ok(record)
}

pub(crate) async fn verify_deliverable_with_event_inner(
    store: &dyn BlackboardStore,
    event_log: &dyn EventLog,
    ledger_mutex: &AsyncMutex<()>,
    listeners: &Arc<StdMutex<CancelListeners>>,
    deliverable_id: &str,
    verification_event_id: &str,
) -> CoreResult<DeliverableRecord> {
    let snap = verify_evidence_event(event_log, verification_event_id).await?;
    let passed = !snap.should_downgrade;
    let detail = snap
        .command_snapshot
        .unwrap_or_else(|| format!("event:{verification_event_id}"));
    finalize_deliverable_verification(
        store,
        ledger_mutex,
        listeners,
        deliverable_id,
        DeliverableVerdict {
            passed,
            verifier: "event_log".to_owned(),
            detail,
            evidence_event_id: Some(verification_event_id.to_owned()),
        },
    )
    .await
}

pub(crate) struct CommandVerifyTarget<'a> {
    pub(crate) deliverable_id: &'a str,
    pub(crate) cmd: &'a VerifierCommand,
    pub(crate) work_dir: &'a Path,
    pub(crate) sandbox: Option<&'a Arc<dyn SandboxProvider>>,
    pub(crate) sandbox_handle: Option<&'a SandboxHandle>,
}

pub(crate) async fn verify_deliverable_with_command_inner(
    store: &dyn BlackboardStore,
    ledger_mutex: &AsyncMutex<()>,
    listeners: &Arc<StdMutex<CancelListeners>>,
    target: CommandVerifyTarget<'_>,
) -> CoreResult<DeliverableRecord> {
    let outcome = run_verifier_command(
        target.cmd,
        target.work_dir,
        target.sandbox,
        target.sandbox_handle,
    )
    .await;
    finalize_deliverable_verification(
        store,
        ledger_mutex,
        listeners,
        target.deliverable_id,
        DeliverableVerdict {
            passed: outcome.passed,
            verifier: target.cmd.name.clone(),
            detail: outcome.diagnostic,
            evidence_event_id: None,
        },
    )
    .await
}

struct DeliverableVerdict {
    passed: bool,
    verifier: String,
    detail: String,
    evidence_event_id: Option<String>,
}

async fn finalize_deliverable_verification(
    store: &dyn BlackboardStore,
    ledger_mutex: &AsyncMutex<()>,
    listeners: &Arc<StdMutex<CancelListeners>>,
    deliverable_id: &str,
    verdict: DeliverableVerdict,
) -> CoreResult<DeliverableRecord> {
    let key = if deliverable_id.starts_with(DELIVERABLE_KEY_PREFIX) {
        deliverable_id.to_owned()
    } else {
        format!("{DELIVERABLE_KEY_PREFIX}{deliverable_id}")
    };

    let _guard = ledger_mutex.lock().await;
    let entry = store
        .read(&key)
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("deliverable '{deliverable_id}' not found")))?;
    let mut rec: DeliverableRecord = serde_json::from_value(entry.value)?;
    rec.status = if verdict.passed {
        DeliverableStatus::Verified
    } else {
        DeliverableStatus::Rejected
    };
    rec.verifier = Some(verdict.verifier);
    rec.verification_detail = Some(verdict.detail);
    if let Some(eid) = verdict.evidence_event_id {
        rec.evidence_event_id = Some(eid);
    }
    if verdict.passed {
        rec.verified_at = Some(Utc::now());
    }

    let updated = BlackboardEntry::new(
        key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Finding,
        serde_json::to_value(&rec)?,
        rec.author.clone(),
    );
    store.write(updated).await?;

    if verdict.passed && let Ok(guard) = listeners.lock() {
        guard.fire_all();
    }

    Ok(rec)
}

fn extract_from_facts(val: &Value) -> Vec<String> {
    val.get("from_facts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub async fn build_blackboard_snapshot(store: &dyn BlackboardStore) -> CoreResult<Blackboard> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: None,
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let intents = store.list_intents().await?;

    let mut normal_entries = Vec::new();
    let mut attempts = Vec::new();
    let mut deliverables = Vec::new();
    let mut nodes = Vec::new();
    let mut known_node_ids = BTreeSet::new();

    for entry in entries {
        if entry.key.starts_with(ATTEMPT_KEY_PREFIX)
            && let Ok(att) = serde_json::from_value::<AttemptRecord>(entry.value.clone())
        {
            known_node_ids.insert(att.id.clone());
            nodes.push(BlackboardDagNode {
                id: att.id.clone(),
                label: format!("{} :: {}", att.target, att.vector),
                node_type: "attempt".to_owned(),
                layer: entry.layer,
                grade: Some(att.grade),
                status: Some(match att.status {
                    AttemptStatus::Active => "active".to_owned(),
                    AttemptStatus::ReopenCandidate => "reopen_candidate".to_owned(),
                }),
                from_facts: att.from_facts.clone(),
                target: Some(att.target.clone()),
                vector: Some(att.vector.clone()),
                input_scope: Some(att.input_scope.clone()),
                evidence_event_id: Some(att.evidence_event_id.clone()),
                command_snapshot: att.command_snapshot.clone(),
                exit_code: att.exit_code,
                summary: att
                    .note
                    .clone()
                    .unwrap_or_else(|| att.input_scope.summary.clone()),
            });
            attempts.push(att);
            continue;
        }
        if entry.key.starts_with(DELIVERABLE_KEY_PREFIX)
            && let Ok(deliv) = serde_json::from_value::<DeliverableRecord>(entry.value.clone())
        {
            known_node_ids.insert(deliv.id.clone());
            nodes.push(BlackboardDagNode {
                id: deliv.id.clone(),
                label: format!("{}: {}", deliv.kind, deliv.name),
                node_type: "deliverable".to_owned(),
                layer: entry.layer,
                grade: None,
                status: Some(match deliv.status {
                    DeliverableStatus::Pending => "pending".to_owned(),
                    DeliverableStatus::Verified => "verified".to_owned(),
                    DeliverableStatus::Rejected => "rejected".to_owned(),
                }),
                from_facts: deliv.from_facts.clone(),
                target: None,
                vector: None,
                input_scope: None,
                evidence_event_id: deliv.evidence_event_id.clone(),
                command_snapshot: deliv.verification_detail.clone(),
                exit_code: None,
                summary: {
                    let deliv_key = format!("{DELIVERABLE_KEY_PREFIX}{}", deliv.id);
                    if let Ok(parsed) = serde_json::from_str::<Value>(&deliv.value)
                        && super::extract_entry_summary_and_detail(&parsed).is_some()
                    {
                        super::project_value_for_prompt(&deliv_key, &parsed, 180)
                    } else {
                        truncate_inline(&super::sanitize_prompt_inline(&deliv.value), 180)
                    }
                },
            });
            deliverables.push(deliv);
            continue;
        }

        let from_facts = extract_from_facts(&entry.value);
        let target = entry
            .value
            .get("target")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let summary = super::project_value_for_prompt(&entry.key, &entry.value, 180);
        known_node_ids.insert(entry.key.clone());
        nodes.push(BlackboardDagNode {
            id: entry.key.clone(),
            label: entry.key.clone(),
            node_type: kind_to_str(entry.kind).to_owned(),
            layer: entry.layer,
            grade: None,
            status: None,
            from_facts,
            target,
            vector: None,
            input_scope: None,
            evidence_event_id: None,
            command_snapshot: None,
            exit_code: None,
            summary,
        });
        normal_entries.push(entry);
    }

    for intent in &intents {
        let node_id = format!("intent:{}", intent.key);
        if known_node_ids.insert(node_id.clone()) {
            nodes.push(BlackboardDagNode {
                id: node_id,
                label: intent.key.clone(),
                node_type: "intent".to_owned(),
                layer: BlackboardLayer::Working,
                grade: None,
                status: Some("locked".to_owned()),
                from_facts: Vec::new(),
                target: None,
                vector: None,
                input_scope: None,
                evidence_event_id: None,
                command_snapshot: None,
                exit_code: None,
                summary: intent
                    .note
                    .clone()
                    .unwrap_or_else(|| format!("owner={}", intent.owner.as_str())),
            });
        }
    }

    let mut edges = Vec::new();
    let mut edge_seen = BTreeSet::new();
    let _extra: BTreeMap<String, BlackboardDagNode> = BTreeMap::new();

    for node in &nodes {
        for src in &node.from_facts {
            let key = (src.clone(), node.id.clone(), "supports".to_owned());
            if edge_seen.insert(key) {
                edges.push(BlackboardDagEdge {
                    from: src.clone(),
                    to: node.id.clone(),
                    relation: "supports".to_owned(),
                });
            }
        }
    }
    for att in &attempts {
        if let Some(fact_key) = &att.reopened_by_fact {
            let key = (fact_key.clone(), att.id.clone(), "reopens".to_owned());
            if edge_seen.insert(key) {
                edges.push(BlackboardDagEdge {
                    from: fact_key.clone(),
                    to: att.id.clone(),
                    relation: "reopens".to_owned(),
                });
            }
        }
    }

    Ok(Blackboard {
        entries: normal_entries,
        intents,
        attempts,
        deliverables,
        nodes,
        edges,
    })
}
