use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, IntentClaim, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use super::slots::{
    BlackboardSlotKind, SlotWriteRequest, archive_superseded_entry, write_slot_entry,
};
use super::store_sqlite::{str_to_kind, str_to_layer};
use super::types::clamp_intent_lease_secs;

fn parse_layer_opt(val: Option<&str>) -> CoreResult<Option<BlackboardLayer>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_layer(s).map(Some),
    }
}

fn parse_kind_opt(val: Option<&str>) -> CoreResult<Option<BlackboardEntryKind>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_kind(s).map(Some),
    }
}

pub(crate) fn parse_from_facts(args: &Value) -> Vec<String> {
    args.get("from_facts")
        .or_else(|| args.get("value").and_then(|v| v.get("from_facts")))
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

pub(crate) async fn exec_bb_read(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_read", "missing required string 'key'"))?;
    match store.read(key).await? {
        Some(entry) => Ok(ToolOutput::ok(serde_json::to_string_pretty(&entry)?)
            .with_metadata("found", json!(true))
            .with_metadata("version", json!(entry.version))),
        None => Ok(ToolOutput::ok(json!({"found": false, "key": key}).to_string())
            .with_metadata("found", json!(false))),
    }
}

pub(crate) async fn exec_bb_write(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<(String, BlackboardLayer)>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_write", "missing required string 'key'"))?;
    let supersede_key = args
        .get("supersede_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(slot_raw) = args.get("slot").and_then(Value::as_str) {
        let slot = BlackboardSlotKind::parse(slot_raw)?;
        let value = args.get("value").cloned().unwrap_or(Value::Null);
        let critical = args
            .get("critical")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let outcome = write_slot_entry(
            store,
            SlotWriteRequest {
                slot,
                key: key.to_owned(),
                value,
                supersede_key,
                critical,
                author: author.clone(),
            },
        )
        .await?;
        let layer = slot.default_layer();
        let storage_key = outcome.record.storage_key.clone();
        let mut out = ToolOutput::ok(
            json!({
                "slot": slot.as_str(),
                "key": outcome.record.key,
                "storage_key": storage_key,
                "layer": layer,
                "version": outcome.version,
                "archived_superseded_key": outcome.archived_superseded_key,
            })
            .to_string(),
        )
        .with_metadata("version", json!(outcome.version));
        if let Some(archived) = outcome.archived_superseded_key {
            out = out.with_metadata("archived_superseded_key", json!(archived));
        }
        return Ok((out, Some((storage_key, layer))));
    }

    let layer = args
        .get("layer")
        .and_then(Value::as_str)
        .map(str_to_layer)
        .transpose()?
        .unwrap_or(BlackboardLayer::Working);
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(str_to_kind)
        .transpose()?
        .unwrap_or(BlackboardEntryKind::Finding);
    let mut value = args.get("value").cloned().unwrap_or(Value::Null);
    let from_facts = parse_from_facts(args);
    let target = args.get("target").and_then(Value::as_str);

    if let Value::Object(ref mut map) = value {
        if !from_facts.is_empty() && !map.contains_key("from_facts") {
            map.insert("from_facts".to_owned(), json!(from_facts));
        }
        if let Some(t) = target
            && !map.contains_key("target")
        {
            map.insert("target".to_owned(), json!(t));
        }
    }

    let archived_superseded = if let Some(old_key) = supersede_key.as_deref() {
        archive_superseded_entry(store, old_key, None, key, author).await?
    } else {
        None
    };

    let entry = BlackboardEntry::new(key, layer, kind, value, author.clone());
    let version = store.write(entry).await?;
    let mut out = ToolOutput::ok(
        json!({
            "key": key,
            "layer": layer,
            "kind": kind,
            "version": version,
            "archived_superseded_key": archived_superseded,
        })
        .to_string(),
    )
    .with_metadata("version", json!(version));
    if let Some(archived) = archived_superseded {
        out = out.with_metadata("archived_superseded_key", json!(archived));
    }
    Ok((out, Some((key.to_owned(), layer))))
}

pub(crate) async fn exec_bb_delete(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_delete", "missing required string 'key'"))?;
    let deleted = store.delete(key, author).await?;
    let out = ToolOutput::ok(json!({"key": key, "deleted": deleted}).to_string())
        .with_metadata("deleted", json!(deleted));
    Ok((out, deleted.then(|| key.to_owned())))
}

pub(crate) async fn exec_bb_list(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let layer = parse_layer_opt(args.get("layer").and_then(Value::as_str))?;
    let kind = parse_kind_opt(args.get("kind").and_then(Value::as_str))?;
    let prefix = args
        .get("prefix")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let top_k = args
        .get("top_k")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(32)
        .clamp(1, 256);

    let entries = store
        .list(BlackboardQuery {
            layer,
            kind,
            prefix,
            top_k,
        })
        .await?;
    let intents = if args
        .get("include_intents")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        store.list_intents().await?
    } else {
        Vec::new()
    };

    let payload = json!({
        "count": entries.len(),
        "entries": entries,
        "intents": intents,
    });
    Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
}

pub(crate) async fn exec_bb_claim(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
    default_lease_secs: u64,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_claim", "missing required string 'key'"))?;
    let lease_secs = clamp_intent_lease_secs(
        args.get("lease_secs")
            .and_then(Value::as_u64)
            .unwrap_or(default_lease_secs),
    );
    let from_facts = parse_from_facts(args);
    let note = match (
        args.get("note").and_then(Value::as_str),
        from_facts.is_empty(),
    ) {
        (Some(n), true) => Some(n.to_owned()),
        (Some(n), false) => Some(format!("{n} [from_facts: {}]", from_facts.join(", "))),
        (None, false) => Some(format!("[from_facts: {}]", from_facts.join(", "))),
        (None, true) => None,
    };

    let claimed = store
        .claim_intent(IntentClaim::new(key, agent_id.clone(), lease_secs, note))
        .await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "claimed": claimed, "lease_secs": lease_secs})
            .to_string(),
    )
    .with_metadata("claimed", json!(claimed));
    Ok((out, claimed.then(|| key.to_owned())))
}

pub(crate) async fn exec_bb_release(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_release", "missing required string 'key'"))?;
    let released = store.release_intent(key, agent_id).await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "released": released}).to_string(),
    )
    .with_metadata("released", json!(released));
    Ok((out, released.then(|| key.to_owned())))
}

pub(crate) struct BbReadTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReadTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_read", "Read a single entry from the shared blackboard.", s)
            .with_read_only(true)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_read(self.store.as_ref(), &args).await
    }
}

pub(crate) struct BbWriteTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbWriteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "slot": {
                    "type": "string",
                    "enum": ["constraints", "interface_contracts", "accepted_decisions", "open_conflicts", "artifacts"],
                    "description": "Structured semantic slot for keyed collaborative blackboard entries."
                },
                "supersede_key": {
                    "type": "string",
                    "description": "Optional prior key to archive as Superseded when writing this updated slot/entry."
                },
                "critical": {
                    "type": "boolean",
                    "description": "Mark an open_conflicts slot as critical so M07 stop gate blocks until resolved."
                },
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "target": {"type": "string"},
                "from_facts": {"type": "array", "items": {"type": "string"}},
                "value": {}
            }),
        );
        s.insert("required".to_owned(), json!(["key", "value"]));
        ToolSpec::new("bb_write", "Write or update a blackboard entry.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_write(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

pub(crate) struct BbDeleteTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbDeleteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_delete", "Delete an entry from the shared blackboard.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_delete(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

pub(crate) struct BbListTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbListTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "prefix": {"type": "string"},
                "top_k": {"type": "integer", "minimum": 1, "maximum": 256},
                "include_intents": {"type": "boolean"}
            }),
        );
        ToolSpec::new(
            "bb_list",
            "List bounded top-k entries from the shared blackboard.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_list(self.store.as_ref(), &args).await
    }
}

pub(crate) struct BbClaimTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) default_lease_secs: u64,
}

#[async_trait]
impl Tool for BbClaimTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "lease_secs": {"type": "integer", "minimum": 0},
                "note": {"type": "string"},
                "from_facts": {"type": "array", "items": {"type": "string"}}
            }),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_claim",
            "Atomically claim an intent lock on a shared blackboard key.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(
            exec_bb_claim(self.store.as_ref(), &args, &ctx.agent_id, self.default_lease_secs)
                .await?
                .0,
        )
    }
}

pub(crate) struct BbReleaseTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReleaseTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_release",
            "Release an owned intent lock on the shared blackboard.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_release(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}
