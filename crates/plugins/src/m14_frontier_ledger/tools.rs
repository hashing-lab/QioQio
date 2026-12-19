//! Structured `M14` tools (`frontier_record_result`, `frontier_record_evidence`,
//! `frontier_register_invariant`) and argument parsers (zero free-text notes).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use super::dimensions::{SurfaceCanonicalizationMode, set_surface_canonicalization_mode};
use super::ledger::{
    EvidenceKind, EvidenceProvenance, EvidenceWriteInput, InvariantPriority, InvariantScope,
    MAX_PROTOCOL_INVARIANTS, ReopenScope, record_evidence_with_provenance,
    register_protocol_invariant_scoped,
};
use super::matrix::{FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind};
use super::policy::{ProbeDisposition, ScopeDescriptor};

fn build_object_schema(
    props: BTreeMap<String, Value>,
    required: &[&str],
) -> BTreeMap<String, Value> {
    let mut properties = serde_json::Map::new();
    for (k, v) in props {
        properties.insert(k, v);
    }
    let mut schema = BTreeMap::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_owned(), json!(required));
    }
    schema
}

/// Structured tool for recording cell outcomes without free-text notes.
pub struct FrontierRecordResultTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) strikes: u32,
    pub(crate) surface_canonicalization: SurfaceCanonicalizationMode,
}

#[async_trait]
impl Tool for FrontierRecordResultTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("surface_key".to_owned(), json!({"type": "string"}));
        params.insert("dimension".to_owned(), json!({"type": "string"}));
        params.insert(
            "outcome".to_owned(),
            json!({"type": "string", "enum": ["verified", "hard_closed", "scoped_tried", "env_error"]}),
        );
        params.insert(
            "disposition".to_owned(),
            json!({"type": "string", "enum": ["target_evaluated", "rejected_by_gateway", "malformed_invocation", "auth_required", "unreachable"]}),
        );
        params.insert(
            "scope".to_owned(),
            json!({"type": "string", "description": "Bounded scope fingerprint tested"}),
        );
        params.insert(
            "evidence_event_id".to_owned(),
            json!({"type": "string", "description": "Execution event or call_id backing this outcome"}),
        );
        params.insert("differential_signal".to_owned(), json!({"type": "boolean"}));
        params.insert("discovered_new_surfaces".to_owned(), json!({"type": "boolean"}));
        params.insert("expandable".to_owned(), json!({"type": "boolean"}));
        ToolSpec::new(
            "frontier_record_result",
            "Record a structured probe outcome on a (surface_key, dimension) cell in M14 FrontierMatrix.",
            build_object_schema(params, &[]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let update = parse_cell_update_args(&args, ctx.agent_id.clone(), None)?;
        if self.surface_canonicalization != SurfaceCanonicalizationMode::EndpointStructural {
            set_surface_canonicalization_mode(
                self.store.as_ref(),
                self.surface_canonicalization,
                &ctx.agent_id,
            )
            .await?;
        }
        let res = FrontierMatrix::record_cell_result(
            self.store.as_ref(),
            None,
            update,
            self.strikes,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }
}

/// Structured tool for recording strong evidence (`VerifiedFact | InterestingPrimitive | Deliverable`).
pub struct FrontierRecordEvidenceTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) enable_provenance_schema: bool,
}

#[async_trait]
impl Tool for FrontierRecordEvidenceTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "kind".to_owned(),
            json!({"type": "string", "enum": ["verified_fact", "interesting_primitive", "deliverable"]}),
        );
        params.insert("key".to_owned(), json!({"type": "string"}));
        params.insert("target_surface".to_owned(), json!({"type": "string"}));
        params.insert("value".to_owned(), json!({}));
        params.insert(
            "evidence_event_id".to_owned(),
            json!({"type": "string", "description": "Required execution event/call ID proving this evidence"}),
        );
        params.insert(
            "spill_path".to_owned(),
            json!({"type": "string", "description": "Optional M13 .spills/<id> path containing raw evidence"}),
        );
        params.insert(
            "supersedes".to_owned(),
            json!({"type": "array", "items": {"type": "string"}}),
        );
        if self.enable_provenance_schema {
            params.insert(
                "provenance".to_owned(),
                json!({
                    "type": "object",
                    "description": "Optional structured provenance metadata linking this evidence to its source locator, snapshot anchor, independence key, channel, excerpt, and corroborates/contradicts evidence links",
                    "properties": {
                        "source_locator": { "type": "string" },
                        "snapshot_locator": { "type": "string" },
                        "independence_key": { "type": "string" },
                        "channel": { "type": "string" },
                        "verbatim_excerpt": { "type": "string" },
                        "corroborates": { "type": "array", "items": { "type": "string" } },
                        "contradicts": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            );
        }
        ToolSpec::new(
            "frontier_record_evidence",
            "Record a verified objective evidence item bound to an execution evidence_event_id (auto-reopens matching ScopedTried cells).",
            build_object_schema(params, &[]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let (input, provenance) = parse_evidence_args_with_provenance(&args, ctx.agent_id.clone())?;
        let outcome =
            record_evidence_with_provenance(self.store.as_ref(), None, false, input, provenance)
                .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&outcome)?))
    }
}

/// Structured tool for registering scoped, prioritized cross-probe `ProtocolInvariant` rules.
pub struct FrontierRegisterInvariantTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) max_invariants: usize,
}

#[async_trait]
impl Tool for FrontierRegisterInvariantTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("key".to_owned(), json!({"type": "string"}));
        params.insert(
            "rule".to_owned(),
            json!({"type": "string", "description": "Concise verified environment/protocol requirement (<= 120 chars)"}),
        );
        params.insert(
            "host".to_owned(),
            json!({"type": "string", "description": "Optional service host:port scoping this rule (omit for global)"}),
        );
        params.insert(
            "priority".to_owned(),
            json!({"type": "string", "enum": ["normal", "high", "critical"]}),
        );
        params.insert("evidence_event_id".to_owned(), json!({"type": "string"}));
        ToolSpec::new(
            "frontier_register_invariant",
            "Register a verified scoped ProtocolInvariant (<= 120 chars) injected into relevant cold probe slices.",
            build_object_schema(params, &["key", "rule"]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("frontier_register_invariant", "missing string 'key'"))?;
        let rule = args
            .get("rule")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("frontier_register_invariant", "missing string 'rule'"))?;
        let ev = args.get("evidence_event_id").and_then(Value::as_str);
        let scope = parse_invariant_scope(&args);
        let priority = parse_invariant_priority(&args);
        let inv = register_protocol_invariant_scoped(
            self.store.as_ref(),
            key,
            rule,
            scope,
            priority,
            ev,
            self.max_invariants.max(1).max(MAX_PROTOCOL_INVARIANTS),
            &ctx.agent_id,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&inv)?))
    }
}

pub(crate) fn parse_invariant_scope(args: &Value) -> InvariantScope {
    args.get("host")
        .and_then(Value::as_str)
        .map(InvariantScope::service_host)
        .or_else(|| {
            args.get("scope")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
        })
        .unwrap_or(InvariantScope::Global)
}

pub(crate) fn parse_invariant_priority(args: &Value) -> InvariantPriority {
    args.get("priority")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(InvariantPriority::Normal)
}

pub(crate) fn parse_cell_update_args(
    args: &Value,
    author: AgentId,
    fallback_ev: Option<&str>,
) -> CoreResult<FrontierCellUpdate> {
    let surface_key = args
        .get("surface_key")
        .or_else(|| args.get("uri"))
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'surface_key'"))?
        .to_owned();
    let dimension = args
        .get("dimension")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'dimension'"))?
        .to_owned();
    let outcome_raw = args
        .get("outcome")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'outcome'"))?;
    let outcome = match outcome_raw.trim().to_ascii_lowercase().as_str() {
        "verified" => FrontierUpdateKind::Verified,
        "hard_closed" => FrontierUpdateKind::HardClosed,
        "scoped_tried" => FrontierUpdateKind::ScopedTried,
        "env_error" => FrontierUpdateKind::EnvError,
        other => {
            return Err(CoreError::tool(
                "frontier_record_result",
                format!("invalid outcome '{other}'"),
            ));
        }
    };
    let evidence_event_id = args
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_ev)
        .unwrap_or("")
        .to_owned();
    Ok(FrontierCellUpdate {
        surface_key,
        dimension,
        outcome,
        scope: args
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_owned),
        scope_descriptor: args
            .get("scope_descriptor")
            .and_then(|v| serde_json::from_value::<ScopeDescriptor>(v.clone()).ok()),
        disposition: args
            .get("disposition")
            .and_then(|v| serde_json::from_value::<ProbeDisposition>(v.clone()).ok())
            .unwrap_or(ProbeDisposition::TargetEvaluated),
        evidence_event_id,
        linked_new_facts: args
            .get("linked_new_facts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        differential_signal: args
            .get("differential_signal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        discovered_new_surfaces: args
            .get("discovered_new_surfaces")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        expandable: args.get("expandable").and_then(Value::as_bool),
        closure_proof: args
            .get("closure_proof")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        untested_gap: args
            .get("untested_gap")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        deviation: args
            .get("deviation")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        author,
    })
}

pub(crate) fn parse_evidence_args_with_provenance(
    args: &Value,
    author: AgentId,
) -> CoreResult<(EvidenceWriteInput, Option<EvidenceProvenance>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_evidence", "missing string 'key'"))?
        .to_owned();
    let kind: EvidenceKind = args
        .get("kind")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(EvidenceKind::VerifiedFact);
    let evidence_event_id = args
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::tool(
                "frontier_record_evidence",
                "missing required string 'evidence_event_id'",
            )
        })?
        .to_owned();
    let supersedes = args
        .get("supersedes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let target_surface = args
        .get("target_surface")
        .or_else(|| args.get("target"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reopen_scope = args
        .get("reopen_scope")
        .and_then(|v| serde_json::from_value::<ReopenScope>(v.clone()).ok())
        .unwrap_or_else(|| {
            if target_surface.is_some() {
                ReopenScope::Target
            } else {
                ReopenScope::None
            }
        });
    let provenance = args
        .get("provenance")
        .and_then(|v| serde_json::from_value::<EvidenceProvenance>(v.clone()).ok())
        .and_then(EvidenceProvenance::sanitized);
    Ok((
        EvidenceWriteInput {
            kind,
            key,
            target_surface,
            value: args.get("value").cloned().unwrap_or(Value::Null),
            evidence_event_id,
            spill_path: args
                .get("spill_path")
                .and_then(Value::as_str)
                .map(str::to_owned),
            supersedes,
            reopen_scope,
            author,
        },
        provenance,
    ))
}
