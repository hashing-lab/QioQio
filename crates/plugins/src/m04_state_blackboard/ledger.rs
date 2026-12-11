use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, EventEnvelope, EventId, EventLog, EventPayload,
    fnv1a_hex,
};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::types::{
    ATTEMPT_KEY_PREFIX, AttemptGateDecision, AttemptRecord, AttemptStatus, AttemptWriteOutcome,
    AttemptWriteRequest, BlackboardLedgerOptions, EvidenceGrade, FactWriteOutcome,
    LEDGER_QUERY_TOP_K,
};

#[derive(Clone, Debug)]
pub struct VerifiedEvidenceSnapshot {
    pub event_id: String,
    pub command_snapshot: Option<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub is_error: bool,
    pub should_downgrade: bool,
}

pub(crate) fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    let mut prev_dash = false;
    for ch in raw.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_owned()
    } else {
        out
    }
}

pub(crate) fn truncate_inline(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}...")
}

fn format_tool_call_snapshot(tool_name: &str, arguments: &Value) -> String {
    if let Some(cmd) = arguments.get("command").and_then(Value::as_str) {
        return truncate_inline(cmd, 240);
    }
    if let Some(program) = arguments.get("program").and_then(Value::as_str) {
        let args_str = arguments
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let joined = if args_str.is_empty() {
            program.to_owned()
        } else {
            format!("{program} {args_str}")
        };
        return truncate_inline(&joined, 240);
    }
    let args_json = serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_owned());
    truncate_inline(&format!("{tool_name}({args_json})"), 240)
}

fn find_paired_tool_call<'a>(
    events: &'a [EventEnvelope],
    call_id: &qioqio_core::ToolCallId,
) -> Option<(&'a str, &'a Value)> {
    events.iter().rev().find_map(|ev| match &ev.payload {
        EventPayload::ToolCall {
            call_id: cid,
            tool_name,
            arguments,
        } if cid == call_id => Some((tool_name.as_str(), arguments)),
        _ => None,
    })
}

fn find_paired_tool_result<'a>(
    events: &'a [EventEnvelope],
    call_id: &qioqio_core::ToolCallId,
) -> Option<&'a qioqio_core::ToolOutput> {
    events.iter().rev().find_map(|ev| match &ev.payload {
        EventPayload::ToolResult {
            call_id: cid,
            output,
            ..
        } if cid == call_id => Some(output),
        _ => None,
    })
}

pub async fn verify_evidence_event(
    event_log: &dyn EventLog,
    evidence_event_id: &str,
) -> CoreResult<VerifiedEvidenceSnapshot> {
    let trimmed = evidence_event_id.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Blackboard(
            "evidence_event_id must not be empty".to_owned(),
        ));
    }
    let all_opt;
    let ev = match event_log.get(&EventId::from_string(trimmed)).await? {
        Some(found) => {
            all_opt = None;
            found
        }
        None => {
            let all = event_log.all_events().await?;
            let found = all
                .iter()
                .rev()
                .find(|e| {
                    matches!(
                        &e.payload,
                        EventPayload::ToolResult { call_id, .. } if call_id.as_str() == trimmed
                    )
                })
                .cloned()
                .ok_or_else(|| {
                    CoreError::NotFound(format!(
                        "evidence_event_id '{trimmed}' not found in event log"
                    ))
                })?;
            all_opt = Some(all);
            found
        }
    };

    match &ev.payload {
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => {
            let all = match all_opt {
                Some(v) => v,
                None => event_log.all_events().await?,
            };
            let command_snapshot = find_paired_tool_call(&all, call_id)
                .map(|(tn, args)| format_tool_call_snapshot(tn, args))
                .or_else(|| Some(tool_name.clone()));
            let exit_code = output
                .metadata
                .get("exit_code")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            let timed_out = output
                .metadata
                .get("timed_out")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let should_downgrade = timed_out || output.is_error || exit_code.is_some_and(|c| c != 0);
            Ok(VerifiedEvidenceSnapshot {
                event_id: trimmed.to_owned(),
                command_snapshot,
                exit_code,
                timed_out,
                is_error: output.is_error,
                should_downgrade,
            })
        }
        EventPayload::ToolCall {
            call_id,
            tool_name,
            arguments,
        } => {
            let all = event_log.all_events().await?;
            let command_snapshot = Some(format_tool_call_snapshot(tool_name, arguments));
            if let Some(output) = find_paired_tool_result(&all, call_id) {
                let exit_code = output
                    .metadata
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok());
                let timed_out = output
                    .metadata
                    .get("timed_out")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let should_downgrade =
                    timed_out || output.is_error || exit_code.is_some_and(|c| c != 0);
                Ok(VerifiedEvidenceSnapshot {
                    event_id: trimmed.to_owned(),
                    command_snapshot,
                    exit_code,
                    timed_out,
                    is_error: output.is_error,
                    should_downgrade,
                })
            } else {
                Ok(VerifiedEvidenceSnapshot {
                    event_id: trimmed.to_owned(),
                    command_snapshot,
                    exit_code: None,
                    timed_out: false,
                    is_error: true,
                    should_downgrade: true,
                })
            }
        }
        EventPayload::VerificationResult {
            verifier,
            passed,
            summary,
            ..
        } => Ok(VerifiedEvidenceSnapshot {
            event_id: trimmed.to_owned(),
            command_snapshot: Some(truncate_inline(&format!("verifier:{verifier}: {summary}"), 240)),
            exit_code: Some(if *passed { 0 } else { 1 }),
            timed_out: false,
            is_error: !*passed,
            should_downgrade: !*passed,
        }),
        EventPayload::ExternalAgentOutput {
            executor_id,
            content,
            ..
        } => Ok(VerifiedEvidenceSnapshot {
            event_id: trimmed.to_owned(),
            command_snapshot: Some(truncate_inline(&format!("{executor_id}: {content}"), 240)),
            exit_code: None,
            timed_out: false,
            is_error: false,
            should_downgrade: false,
        }),
        other => Err(CoreError::Blackboard(format!(
            "event '{trimmed}' has non-execution payload {:?}",
            other
        ))),
    }
}

pub async fn load_attempts(store: &dyn BlackboardStore) -> CoreResult<Vec<AttemptRecord>> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: Some(ATTEMPT_KEY_PREFIX.to_owned()),
            top_k: LEDGER_QUERY_TOP_K,
        })
        .await?;
    let mut attempts = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Ok(rec) = serde_json::from_value::<AttemptRecord>(entry.value) {
            attempts.push(rec);
        }
    }
    Ok(attempts)
}

pub async fn check_attempt_gate(
    store: &dyn BlackboardStore,
    target: &str,
    vector: &str,
    input_scope_hash: &str,
) -> CoreResult<AttemptGateDecision> {
    let attempts = load_attempts(store).await?;
    for rec in attempts {
        if rec.target != target || rec.vector != vector || rec.status != AttemptStatus::Active {
            continue;
        }
        match rec.grade {
            EvidenceGrade::HardClosed => {
                return Ok(AttemptGateDecision {
                    allowed: false,
                    blocking_attempt_id: Some(rec.id),
                    blocking_grade: Some(EvidenceGrade::HardClosed),
                    reason: Some(format!(
                        "blocked by HardClosed evidence on ({target}, {vector})"
                    )),
                });
            }
            EvidenceGrade::ScopedTried if rec.input_scope.hash == input_scope_hash => {
                return Ok(AttemptGateDecision {
                    allowed: false,
                    blocking_attempt_id: Some(rec.id),
                    blocking_grade: Some(EvidenceGrade::ScopedTried),
                    reason: Some(format!(
                        "deduplicated active ScopedTried attempt on ({target}, {vector}) with identical input_scope hash '{input_scope_hash}'"
                    )),
                });
            }
            EvidenceGrade::ScopedTried | EvidenceGrade::EnvError => {}
        }
    }
    Ok(AttemptGateDecision {
        allowed: true,
        blocking_attempt_id: None,
        blocking_grade: None,
        reason: None,
    })
}

pub(crate) async fn record_attempt_with_options(
    store: &dyn BlackboardStore,
    event_log: Option<&dyn EventLog>,
    options: &BlackboardLedgerOptions,
    ledger_mutex: &AsyncMutex<()>,
    req: AttemptWriteRequest,
) -> CoreResult<AttemptWriteOutcome> {
    if req.target.trim().is_empty() || req.vector.trim().is_empty() {
        return Err(CoreError::Blackboard(
            "attempt target and vector must not be empty".to_owned(),
        ));
    }

    let snapshot = if options.enforce_evidence_events {
        let log = event_log.ok_or_else(|| {
            CoreError::Blackboard("event_log is required to verify evidence_event_id".to_owned())
        })?;
        Some(verify_evidence_event(log, &req.evidence_event_id).await?)
    } else if let Some(log) = event_log
        && !req.evidence_event_id.trim().is_empty()
    {
        verify_evidence_event(log, &req.evidence_event_id).await.ok()
    } else {
        None
    };

    let (effective_grade, downgraded_to_env_error) = match &snapshot {
        Some(snap) if options.auto_downgrade_env_error && snap.should_downgrade => (
            EvidenceGrade::EnvError,
            req.requested_grade != EvidenceGrade::EnvError,
        ),
        _ => (req.requested_grade, false),
    };

    let now = Utc::now();
    let id = req.id.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        let digest = fnv1a_hex(
            format!(
                "{}|{}|{}|{}",
                req.target, req.vector, req.input_scope.hash, req.evidence_event_id
            )
            .as_bytes(),
        );
        format!(
            "att-{}-{}-{}",
            slugify(&req.target),
            slugify(&req.vector),
            &digest[..8]
        )
    });

    let record = AttemptRecord {
        id: id.clone(),
        target: req.target.clone(),
        vector: req.vector.clone(),
        input_scope: req.input_scope,
        grade: effective_grade,
        status: AttemptStatus::Active,
        evidence_event_id: req.evidence_event_id,
        command_snapshot: snapshot.as_ref().and_then(|s| s.command_snapshot.clone()),
        exit_code: snapshot.as_ref().and_then(|s| s.exit_code),
        from_facts: req.from_facts,
        note: req.note,
        reopened_by_fact: None,
        author: req.author.clone(),
        created_at: now,
        updated_at: now,
    };

    let _guard = ledger_mutex.lock().await;
    let gate = check_attempt_gate(
        store,
        &record.target,
        &record.vector,
        &record.input_scope.hash,
    )
    .await?;
    if !gate.allowed {
        return Ok(AttemptWriteOutcome {
            recorded: false,
            deduplicated_or_blocked: true,
            downgraded_to_env_error,
            record,
            block_reason: gate.reason,
        });
    }
    if record.grade == EvidenceGrade::ScopedTried
        && !record.input_scope.summary.trim().is_empty()
    {
        let dup = super::frontier::FrontierMatrix::check_scope_duplicate(
            store,
            &record.target,
            &record.vector,
            &record.input_scope.summary,
        )
        .await?;
        if dup.is_duplicate {
            return Ok(AttemptWriteOutcome {
                recorded: false,
                deduplicated_or_blocked: true,
                downgraded_to_env_error,
                record,
                block_reason: dup.advisory,
            });
        }
    }

    let key = format!("{ATTEMPT_KEY_PREFIX}{id}");
    let entry = BlackboardEntry::new(
        key,
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        serde_json::to_value(&record)?,
        req.author,
    );
    store.write(entry).await?;

    Ok(AttemptWriteOutcome {
        recorded: true,
        deduplicated_or_blocked: false,
        downgraded_to_env_error,
        record,
        block_reason: None,
    })
}

pub(crate) async fn reopen_scoped_for_target(
    store: &dyn BlackboardStore,
    target: &str,
    fact_key: &str,
    author: &AgentId,
) -> CoreResult<Vec<String>> {
    let attempts = load_attempts(store).await?;
    let mut reopened_ids = Vec::new();
    let now = Utc::now();
    for mut rec in attempts {
        if rec.target == target
            && rec.grade == EvidenceGrade::ScopedTried
            && rec.status == AttemptStatus::Active
        {
            rec.status = AttemptStatus::ReopenCandidate;
            rec.reopened_by_fact = Some(fact_key.to_owned());
            rec.updated_at = now;
            let key = format!("{ATTEMPT_KEY_PREFIX}{}", rec.id);
            let entry = BlackboardEntry::new(
                key,
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&rec)?,
                author.clone(),
            );
            store.write(entry).await?;
            reopened_ids.push(rec.id);
        }
    }
    Ok(reopened_ids)
}

pub(crate) struct FactWriteInput<'a> {
    pub(crate) key: &'a str,
    pub(crate) target: Option<&'a str>,
    pub(crate) value: Value,
    pub(crate) from_facts: Vec<String>,
    pub(crate) author: AgentId,
}

pub(crate) async fn record_fact_inner(
    store: &dyn BlackboardStore,
    options: &BlackboardLedgerOptions,
    ledger_mutex: &AsyncMutex<()>,
    input: FactWriteInput<'_>,
) -> CoreResult<FactWriteOutcome> {
    if input.key.trim().is_empty() {
        return Err(CoreError::Blackboard(
            "fact key must not be empty".to_owned(),
        ));
    }

    let enriched_value = match input.value {
        Value::Object(mut map) => {
            if let Some(t) = input.target
                && !map.contains_key("target")
            {
                map.insert("target".to_owned(), json!(t));
            }
            if !input.from_facts.is_empty() && !map.contains_key("from_facts") {
                map.insert("from_facts".to_owned(), json!(input.from_facts));
            }
            Value::Object(map)
        }
        other => {
            if input.target.is_some() || !input.from_facts.is_empty() {
                let mut obj = serde_json::Map::new();
                obj.insert("value".to_owned(), other);
                if let Some(t) = input.target {
                    obj.insert("target".to_owned(), json!(t));
                }
                if !input.from_facts.is_empty() {
                    obj.insert("from_facts".to_owned(), json!(input.from_facts));
                }
                Value::Object(obj)
            } else {
                other
            }
        }
    };

    let _guard = ledger_mutex.lock().await;
    let entry = BlackboardEntry::new(
        input.key,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        enriched_value,
        input.author.clone(),
    );
    let version = store.write(entry).await?;

    let reopened_attempt_ids = if options.reopen_scoped_on_new_fact
        && let Some(t) = input.target.map(str::trim).filter(|s| !s.is_empty())
    {
        reopen_scoped_for_target(store, t, input.key, &input.author).await?
    } else {
        Vec::new()
    };

    Ok(FactWriteOutcome {
        key: input.key.to_owned(),
        version,
        reopened_attempt_ids,
    })
}
