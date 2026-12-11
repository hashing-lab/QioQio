use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntryKind, BlackboardLayer, BlackboardStore, CoreError, CoreResult,
    EventLog, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;

use super::dag_html::export_dag_html;
use super::deliverables::{build_blackboard_snapshot, record_deliverable_inner};
use super::frontier::{FrontierMatrix, is_credential_or_pivot_fact};
use super::governance::supersede_entries;
use super::ledger::{
    FactWriteInput, record_attempt_with_options, record_fact_inner, reopen_scoped_for_target,
};
use super::store_sqlite::str_to_kind;
use super::tools::{exec_bb_write, parse_from_facts};
use super::types::{
    ATTEMPT_KEY_PREFIX, AttemptWriteRequest, BlackboardLedgerOptions, DELIVERABLE_KEY_PREFIX,
    DeliverableWriteRequest, EvidenceGrade, InputScope,
};

pub(crate) async fn exec_bb_write_with_ledger(
    store: &dyn BlackboardStore,
    event_log: &dyn EventLog,
    options: &BlackboardLedgerOptions,
    ledger_mutex: &AsyncMutex<()>,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<(String, BlackboardLayer)>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_write", "missing required string 'key'"))?;
    let record_type = args.get("record_type").and_then(Value::as_str);

    if record_type == Some("attempt")
        || key.starts_with(ATTEMPT_KEY_PREFIX)
        || (args.get("vector").is_some() && args.get("evidence_event_id").is_some())
    {
        let req = parse_attempt_request_from_args(args, Some(key), author.clone())?;
        let outcome =
            record_attempt_with_options(store, Some(event_log), options, ledger_mutex, req).await?;
        let rendered = serde_json::to_string_pretty(&outcome)?;
        if outcome.deduplicated_or_blocked {
            return Ok((
                ToolOutput::err(rendered).with_metadata("blocked", json!(true)),
                None,
            ));
        }
        return Ok((
            ToolOutput::ok(rendered)
                .with_metadata("attempt_id", json!(outcome.record.id))
                .with_metadata("grade", json!(outcome.record.grade)),
            Some((
                format!("{ATTEMPT_KEY_PREFIX}{}", outcome.record.id),
                BlackboardLayer::Working,
            )),
        ));
    }

    if record_type == Some("deliverable") || key.starts_with(DELIVERABLE_KEY_PREFIX) {
        let req = parse_deliverable_request_from_args(args, Some(key), author.clone())?;
        let (rec, dedup) = record_deliverable_inner(store, ledger_mutex, req).await?;
        let rendered = serde_json::to_string_pretty(&json!({
            "deliverable": rec,
            "deduplicated": dedup,
        }))?;
        return Ok((
            ToolOutput::ok(rendered)
                .with_metadata("deliverable_id", json!(rec.id))
                .with_metadata("deduplicated", json!(dedup)),
            Some((
                format!("{DELIVERABLE_KEY_PREFIX}{}", rec.id),
                BlackboardLayer::Core,
            )),
        ));
    }

    let (mut out, mutation) = exec_bb_write(store, args, author).await?;
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(str_to_kind)
        .transpose()?
        .unwrap_or(BlackboardEntryKind::Finding);
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .or_else(|| {
            args.get("value")
                .and_then(|v| v.get("target"))
                .and_then(Value::as_str)
        });
    let supersedes: Vec<String> = args
        .get("supersedes")
        .or_else(|| args.get("value").and_then(|v| v.get("supersedes")))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let evidence_ev_id = args
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .or_else(|| {
            args.get("value")
                .and_then(|v| v.get("evidence_event_id"))
                .and_then(Value::as_str)
        });
    if !supersedes.is_empty() {
        let invalidated =
            supersede_entries(store, &supersedes, key, evidence_ev_id, author).await?;
        if !invalidated.is_empty() {
            out = out.with_metadata("superseded_stale_ids", json!(invalidated));
        }
    }
    if kind == BlackboardEntryKind::Fact && options.reopen_scoped_on_new_fact {
        let val = args.get("value").cloned().unwrap_or(Value::Null);
        let cred_or_pivot = is_credential_or_pivot_fact(key, &val);
        let _guard = ledger_mutex.lock().await;
        if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
            let reopened = reopen_scoped_for_target(store, t, key, author).await?;
            if !reopened.is_empty() {
                out = out.with_metadata("reopened_attempt_ids", json!(reopened));
            }
        }
        let reopened_frontier =
            FrontierMatrix::reopen_on_verified_fact(store, key, target, cred_or_pivot, author)
                .await?;
        if !reopened_frontier.is_empty() {
            out = out.with_metadata("reopened_frontier_cells", json!(reopened_frontier));
        }
    }
    Ok((out, mutation))
}

pub(crate) fn parse_attempt_request_from_args(
    args: &Value,
    fallback_key: Option<&str>,
    author: AgentId,
) -> CoreResult<AttemptWriteRequest> {
    let val = args.get("value").filter(|v| v.is_object()).unwrap_or(args);
    let target = val
        .get("target")
        .and_then(Value::as_str)
        .or_else(|| args.get("target").and_then(Value::as_str))
        .ok_or_else(|| CoreError::tool("bb_record_attempt", "missing string 'target'"))?
        .to_owned();
    let vector = val
        .get("vector")
        .and_then(Value::as_str)
        .or_else(|| args.get("vector").and_then(Value::as_str))
        .ok_or_else(|| CoreError::tool("bb_record_attempt", "missing string 'vector'"))?
        .to_owned();
    let evidence_event_id = val
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .or_else(|| args.get("evidence_event_id").and_then(Value::as_str))
        .ok_or_else(|| CoreError::tool("bb_record_attempt", "missing string 'evidence_event_id'"))?
        .to_owned();
    let requested_grade: EvidenceGrade = val
        .get("grade")
        .or_else(|| val.get("requested_grade"))
        .or_else(|| args.get("grade"))
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or(EvidenceGrade::ScopedTried);
    let input_scope: InputScope = match val.get("input_scope").or_else(|| args.get("input_scope")) {
        Some(raw) => serde_json::from_value::<InputScope>(raw.clone()).unwrap_or_else(|_| {
            let label = match raw {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            InputScope::from_items(&[label.as_str()], "agent_scope")
        }),
        None => InputScope::from_items(&[], "default"),
    };
    let from_facts = parse_from_facts(args);
    let note = val
        .get("note")
        .and_then(Value::as_str)
        .or_else(|| args.get("note").and_then(Value::as_str))
        .map(str::to_owned);
    let id = val
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            fallback_key
                .and_then(|k| k.strip_prefix(ATTEMPT_KEY_PREFIX))
                .map(str::to_owned)
        });

    Ok(AttemptWriteRequest {
        id,
        target,
        vector,
        input_scope,
        requested_grade,
        evidence_event_id,
        from_facts,
        note,
        author,
    })
}

pub(crate) fn parse_deliverable_request_from_args(
    args: &Value,
    fallback_key: Option<&str>,
    author: AgentId,
) -> CoreResult<DeliverableWriteRequest> {
    let val = args.get("value").filter(|v| v.is_object()).unwrap_or(args);
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| args.get("name").and_then(Value::as_str))
        .or(fallback_key)
        .ok_or_else(|| CoreError::tool("bb_record_deliverable", "missing string 'name'"))?
        .to_owned();
    let kind = val
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("deliverable")
        .to_owned();
    let value = val
        .get("value")
        .and_then(Value::as_str)
        .or_else(|| args.get("value").and_then(Value::as_str))
        .ok_or_else(|| CoreError::tool("bb_record_deliverable", "missing string 'value'"))?
        .to_owned();
    let evidence_event_id = val
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let from_facts = parse_from_facts(args);
    let id = val
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            fallback_key
                .and_then(|k| k.strip_prefix(DELIVERABLE_KEY_PREFIX))
                .map(str::to_owned)
        });

    Ok(DeliverableWriteRequest {
        id,
        name,
        kind,
        value,
        evidence_event_id,
        from_facts,
        author,
    })
}

pub(crate) struct BbRecordAttemptTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) options: BlackboardLedgerOptions,
    pub(crate) ledger_mutex: Arc<AsyncMutex<()>>,
}

#[async_trait]
impl Tool for BbRecordAttemptTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "target": {"type": "string"},
                "vector": {"type": "string"},
                "evidence_event_id": {"type": "string"},
                "grade": {"type": "string", "enum": ["hard_closed", "scoped_tried", "env_error"]},
                "input_scope": {"type": "object"},
                "from_facts": {"type": "array", "items": {"type": "string"}},
                "note": {"type": "string"}
            }),
        );
        s.insert(
            "required".to_owned(),
            json!(["target", "vector", "evidence_event_id"]),
        );
        ToolSpec::new(
            "bb_record_attempt",
            "Record a 3-grade attempt in the evidence ledger with event verification.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "evidence".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req = parse_attempt_request_from_args(&args, None, ctx.agent_id.clone())?;
        // No event log is bound to this tool, so never downgrade the operator's evidence policy:
        // with `enforce_evidence_events` (the default) an unverifiable attempt is refused.
        let outcome =
            record_attempt_with_options(self.store.as_ref(), None, &self.options, &self.ledger_mutex, req)
                .await?;
        let rendered = serde_json::to_string_pretty(&outcome)?;
        if outcome.deduplicated_or_blocked {
            Ok(ToolOutput::err(rendered))
        } else {
            Ok(ToolOutput::ok(rendered))
        }
    }
}

pub(crate) struct BbRecordFactTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) options: BlackboardLedgerOptions,
    pub(crate) ledger_mutex: Arc<AsyncMutex<()>>,
}

#[async_trait]
impl Tool for BbRecordFactTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "target": {"type": "string"},
                "value": {},
                "from_facts": {"type": "array", "items": {"type": "string"}}
            }),
        );
        s.insert("required".to_owned(), json!(["key", "value"]));
        ToolSpec::new(
            "bb_record_fact",
            "Record a fact and mark prior ScopedTried attempts for the target as ReopenCandidate.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "evidence".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("bb_record_fact", "missing string 'key'"))?;
        let target = args.get("target").and_then(Value::as_str);
        let value = args.get("value").cloned().unwrap_or(Value::Null);
        let from_facts = parse_from_facts(&args);
        let out = record_fact_inner(
            self.store.as_ref(),
            &self.options,
            &self.ledger_mutex,
            FactWriteInput {
                key,
                target,
                value,
                from_facts,
                author: ctx.agent_id.clone(),
            },
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&out)?))
    }
}

pub(crate) struct BbRecordDeliverableTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) ledger_mutex: Arc<AsyncMutex<()>>,
}

#[async_trait]
impl Tool for BbRecordDeliverableTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "name": {"type": "string"},
                "kind": {"type": "string"},
                "value": {"type": "string"},
                "evidence_event_id": {"type": "string"},
                "from_facts": {"type": "array", "items": {"type": "string"}}
            }),
        );
        s.insert("required".to_owned(), json!(["name", "value"]));
        ToolSpec::new(
            "bb_record_deliverable",
            "Idempotently record a deliverable or flag before reporting.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "deliverable".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req = parse_deliverable_request_from_args(&args, None, ctx.agent_id.clone())?;
        let (rec, dedup) =
            record_deliverable_inner(self.store.as_ref(), &self.ledger_mutex, req).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&json!({
            "deliverable": rec,
            "deduplicated": dedup,
        }))?))
    }
}

pub(crate) struct BbExportDagHtmlTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbExportDagHtmlTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({}));
        ToolSpec::new(
            "bb_export_dag_html",
            "Export the blackboard causal DAG and evidence ledger as a single-file dark HTML page.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["blackboard".to_owned(), "dag".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let board = build_blackboard_snapshot(self.store.as_ref()).await?;
        Ok(ToolOutput::ok(export_dag_html(&board)))
    }
}
