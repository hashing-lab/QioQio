//! Lean flat-parameter LLM tools for `M15` (`m15_fact_cloud`).
//!
//! Keeps tool schemas flat and minimal so models avoid JSON parsing failures, while the Rust host
//! fills `OriginRef`, enforces anti-false-disproof gates, applies `M10` redaction, and respects
//! `read_vaults` / `write_vault` isolation.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_facts::{
    AnalysisAspect, ClosureProofKind, EvidenceKind, EvidenceRelation, FactKind, FactQuery,
    FactStore, FeedbackOutcome, NewEvidenceInput, NewFactInput, NodeKind, OriginRef, OutcomeClass,
    QueryStatus, RelationKind, ReviseAction, ReviseFactRequest, ScopeSpec, Testability,
    VerificationStatus, Visibility,
};
use serde_json::{Value, json};

use crate::m10_safety_guard::Redactor;

use super::{FactCloudPluginConfig, is_nested_inside};

#[derive(Clone)]
pub(crate) struct FactToolShared {
    pub config: FactCloudPluginConfig,
    pub store: Arc<OnceLock<Result<FactStore, String>>>,
    pub redactor: Arc<Redactor>,
}

impl FactToolShared {
    fn open_checked(&self, ctx: &ToolContext) -> Result<&FactStore, String> {
        if self.config.untrusted_repo
            && (is_nested_inside(&self.config.facts_dir, &ctx.workspace_root)
                || is_nested_inside(&self.config.facts_dir, &ctx.work_dir))
        {
            return Err(format!(
                "blocked: Fact Cloud path '{}' lies inside untrusted workspace",
                self.config.facts_dir.display()
            ));
        }
        let res = self.store.get_or_init(|| {
            FactStore::open_dir(&self.config.facts_dir).map_err(|e| e.to_string())
        });
        match res {
            Ok(s) => Ok(s),
            Err(e) => Err(e.clone()),
        }
    }

    fn origin_from_ctx(&self, ctx: &ToolContext) -> OriginRef {
        let model = ctx
            .env
            .get("QIOQIO_MODEL")
            .cloned()
            .unwrap_or_default();
        let role = ctx
            .env
            .get("QIOQIO_ROLE")
            .cloned()
            .unwrap_or_else(|| "agent".to_owned());
        OriginRef::agent(model, role, ctx.session_id.to_string(), ctx.agent_id.to_string())
    }

    async fn redact(&self, text: &str) -> String {
        self.redactor.redact_str(text).await
    }

    async fn redact_opt(&self, val: Option<String>) -> Option<String> {
        match val {
            Some(s) => Some(self.redact(&s).await),
            None => None,
        }
    }
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn opt_str_vec(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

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

pub struct FactSearchTool {
    shared: FactToolShared,
}

impl FactSearchTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactSearchTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("query".to_owned(), json!({"type": "string", "description": "Search keywords, symbols, or surface path"}));
        params.insert("subject".to_owned(), json!({"type": "string", "description": "Optional target subject filter"}));
        params.insert("component".to_owned(), json!({"type": "string", "description": "Optional subsystem/component filter"}));
        params.insert("version".to_owned(), json!({"type": "string", "description": "Current target version for scope-drift detection"}));
        params.insert("kind".to_owned(), json!({"type": "string", "description": "Optional FactKind: invariant|observation|mechanism|negative_finding|hypothesis|constraint"}));
        params.insert("aspect".to_owned(), json!({"type": "string", "description": "Optional AnalysisAspect filter"}));
        params.insert("include_staged".to_owned(), json!({"type": "boolean"}));
        params.insert("limit".to_owned(), json!({"type": "integer", "minimum": 1, "maximum": 50}));
        ToolSpec::new(
            "fact_search",
            "Search the local OpenFact store (hybrid facets + symbols/aliases + BM25). Returns 4-state QueryStatus, explainable ScoreBreakdown, scope-drift warnings, and separate verified vs hypothesis vs bounded-negative columns.",
            build_object_schema(params, &[]),
        )
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(err) => {
                return Ok(ToolOutput::err(
                    json!({"query_status": QueryStatus::Unavailable { error: err }}).to_string(),
                ));
            }
        };
        let query = FactQuery {
            query: opt_str(&args, "query").unwrap_or_default(),
            vaults: self.shared.config.read_vaults.clone(),
            subject: opt_str(&args, "subject"),
            component: opt_str(&args, "component"),
            target_version: opt_str(&args, "version"),
            target_environment: opt_str(&args, "environment"),
            surface_prefix: opt_str(&args, "surface_prefix"),
            kind: opt_str(&args, "kind").map(|k| FactKind::parse_open(&k)),
            aspect: opt_str(&args, "aspect").map(|a| AnalysisAspect::parse_str(&a)),
            include_staged: args.get("include_staged").and_then(Value::as_bool).unwrap_or(false),
            include_archived: false,
            include_refuted: false,
            limit: args.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize,
        };
        match store.search(&query) {
            Ok(resp) => Ok(ToolOutput::ok(serde_json::to_string_pretty(&resp).unwrap_or_default())),
            Err(e) => Ok(ToolOutput::err(
                json!({"query_status": QueryStatus::Unavailable { error: e.to_string() }})
                    .to_string(),
            )),
        }
    }
}

pub struct FactGetTool {
    shared: FactToolShared,
}

impl FactGetTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactGetTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("fact_id".to_owned(), json!({"type": "string", "description": "Full UUID or unique >=6-char prefix (e.g. 8-char short ID from recall) of the fact to inspect"}));
        params.insert("include_history".to_owned(), json!({"type": "boolean"}));
        params.insert("include_evidence".to_owned(), json!({"type": "boolean"}));
        ToolSpec::new(
            "fact_get",
            "Retrieve full fact details, all lightweight EvidenceRefs, untruncated untested_gap, relation edges, and revision history.",
            build_object_schema(params, &["fact_id"]),
        )
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(fact_id) = opt_str(&args, "fact_id") else {
            return Ok(ToolOutput::err("missing required parameter 'fact_id'"));
        };
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let include_history = args.get("include_history").and_then(Value::as_bool).unwrap_or(true);
        let include_evidence = args.get("include_evidence").and_then(Value::as_bool).unwrap_or(true);
        match store.get_detail(&fact_id, include_history, include_evidence) {
            Ok(detail) => {
                if !self.shared.config.read_vaults.is_empty()
                    && !self.shared.config.read_vaults.contains(&detail.fact.vault)
                    && detail.fact.vault != self.shared.config.write_vault
                {
                    return Ok(ToolOutput::err(format!(
                        "access denied: fact '{}' resides outside authorized read_vaults",
                        fact_id
                    )));
                }
                Ok(ToolOutput::ok(
                    serde_json::to_string_pretty(&detail).unwrap_or_default(),
                ))
            }
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct FactGraphTool {
    shared: FactToolShared,
}

impl FactGraphTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactGraphTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("anchor".to_owned(), json!({"type": "string", "description": "Starting fact_id or surface prefix"}));
        params.insert("depth".to_owned(), json!({"type": "integer", "minimum": 1, "maximum": 4}));
        params.insert("relation_kinds".to_owned(), json!({"type": "array", "items": {"type": "string"}}));
        ToolSpec::new(
            "fact_graph",
            "Traverse prerequisite, enablement, reachability, supersession, and contradiction edges from a fact_id or surface prefix (including composite AND-groups).",
            build_object_schema(params, &["anchor"]),
        )
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(anchor) = opt_str(&args, "anchor") else {
            return Ok(ToolOutput::err("missing required parameter 'anchor'"));
        };
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(2) as usize;
        let rels: Vec<RelationKind> = opt_str_vec(&args, "relation_kinds")
            .into_iter()
            .map(|r| RelationKind::parse_open(&r))
            .collect();
        let mut allowed_vaults = self.shared.config.read_vaults.clone();
        if !allowed_vaults.contains(&self.shared.config.write_vault) {
            allowed_vaults.push(self.shared.config.write_vault.clone());
        }
        match store.traverse_graph(&anchor, &allowed_vaults, depth, &rels) {
            Ok(g) => Ok(ToolOutput::ok(serde_json::to_string_pretty(&g).unwrap_or_default())),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct FactRecordTool {
    shared: FactToolShared,
}

impl FactRecordTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactRecordTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("kind".to_owned(), json!({"type": "string", "description": "invariant|observation|mechanism|negative_finding|hypothesis|constraint"}));
        params.insert("title".to_owned(), json!({"type": "string"}));
        params.insert("claim".to_owned(), json!({"type": "string", "description": "Concise, scope-qualified factual claim. Phrase reusable mechanics by component/protocol/version rather than transient instance IPs, temporary filenames, or raw secrets. For invariant, record observable external properties only (no strategy bans)."}));
        params.insert("surface".to_owned(), json!({"type": "string", "description": "Logical structural path e.g. comp::sub::symbol or /path (NEVER volatile instance IPs or ephemeral ports)"}));
        params.insert("aspect".to_owned(), json!({"type": "string"}));
        params.insert("sub_anchors".to_owned(), json!({"type": "array", "items": {"type": "string"}}));
        params.insert("subject".to_owned(), json!({"type": "string"}));
        params.insert("component".to_owned(), json!({"type": "string"}));
        params.insert("version_range".to_owned(), json!({"type": "string"}));
        params.insert("environment".to_owned(), json!({"type": "string"}));
        params.insert("tested_scope".to_owned(), json!({"type": "string", "description": "Required for negative_finding"}));
        params.insert("untested_gap".to_owned(), json!({"type": "string", "description": "Required for negative_finding (never truncated)"}));
        params.insert("closure_proof".to_owned(), json!({"type": "string", "description": "bounded_sample|structural_absence|exhaustive_domain|contradicted_by_invariant"}));
        params.insert("outcome_class".to_owned(), json!({"type": "string", "description": "target_behavior|env_error|inconclusive"}));
        params.insert("evidence_locator".to_owned(), json!({"type": "string", "description": "Lightweight file:line, event_id, commit, or URI"}));
        params.insert("evidence_summary".to_owned(), json!({"type": "string"}));
        params.insert("wait_condition".to_owned(), json!({"type": "string"}));
        params.insert("excerpt".to_owned(), json!({"type": "string", "description": "Optional compact snippet <= 4 KiB"}));
        params.insert("tags".to_owned(), json!({"type": "array", "items": {"type": "string"}}));
        ToolSpec::new(
            "fact_record",
            "Record a structured non-duplicate fact into the session's write_vault (check `fact_search` first and prefer `fact_revise` when updating an existing topic; never store ephemeral IPs/ports, temporary artifact names, or raw secrets; host enforces anti-self-coronation, anti-false-disproof bounds, and secret redaction).",
            build_object_schema(params, &["kind", "title", "claim"]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(kind_s) = opt_str(&args, "kind") else {
            return Ok(ToolOutput::err("missing required parameter 'kind'"));
        };
        let Some(title_raw) = opt_str(&args, "title") else {
            return Ok(ToolOutput::err("missing required parameter 'title'"));
        };
        let Some(claim_raw) = opt_str(&args, "claim") else {
            return Ok(ToolOutput::err("missing required parameter 'claim'"));
        };
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let mut evidence = Vec::new();
        if let Some(loc) = opt_str(&args, "evidence_locator") {
            let summary = match opt_str(&args, "evidence_summary") {
                Some(s) => self.shared.redact(&s).await,
                None => "Agent-reported observation locator".to_owned(),
            };
            evidence.push(NewEvidenceInput {
                relation: EvidenceRelation::Supports,
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: self.shared.redact(&loc).await,
                content_sha256: None,
                summary,
                upstream_lineage_key: None,
                ext: BTreeMap::new(),
            });
        }

        let outcome_class = match opt_str(&args, "outcome_class")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "env_error" => OutcomeClass::EnvError,
            "inconclusive" => OutcomeClass::Inconclusive,
            _ => OutcomeClass::TargetBehavior,
        };

        let input = NewFactInput {
            vault: self.shared.config.write_vault.clone(),
            visibility: Visibility::Private,
            kind: FactKind::parse_open(&kind_s),
            title: self.shared.redact(&title_raw).await,
            claim: self.shared.redact(&claim_raw).await,
            excerpt: self.shared.redact_opt(opt_str(&args, "excerpt")).await,
            surface: opt_str(&args, "surface").unwrap_or_default(),
            dimension: opt_str(&args, "aspect")
                .map(|a| AnalysisAspect::parse_str(&a))
                .unwrap_or_default(),
            sub_anchors: opt_str_vec(&args, "sub_anchors"),
            scope: ScopeSpec {
                subject: opt_str(&args, "subject").unwrap_or_default(),
                component: opt_str(&args, "component").unwrap_or_default(),
                version_range: opt_str(&args, "version_range").unwrap_or_default(),
                environment: opt_str(&args, "environment").unwrap_or_default(),
                preconditions: Vec::new(),
                attributes: BTreeMap::new(),
            },
            testability: Testability::TestableNow,
            requested_status: opt_str(&args, "verification_status")
                .map(|s| VerificationStatus::parse_str(&s)),
            lifecycle: None,
            closure_proof: opt_str(&args, "closure_proof")
                .map(|s| ClosureProofKind::parse_str(&s)),
            tested_scope: self.shared.redact_opt(opt_str(&args, "tested_scope")).await,
            untested_gap: self.shared.redact_opt(opt_str(&args, "untested_gap")).await,
            outcome_class,
            wait_condition: self.shared.redact_opt(opt_str(&args, "wait_condition")).await,
            skill_refs: opt_str_vec(&args, "skill_refs"),
            tags: opt_str_vec(&args, "tags"),
            origin: self.shared.origin_from_ctx(ctx),
            evidence,
            host_verified_evidence: false, // Agents cannot self-coronate Verified via direct tool write
            source_bundle_id: None,
            ext: BTreeMap::new(),
        };

        match store.record_fact(input) {
            Ok((fact, notes)) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "fact_id": fact.id,
                    "vault": fact.vault,
                    "verification_status": fact.verification_status,
                    "closure_proof": fact.closure_proof,
                    "notes": notes,
                }))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct FactReviseTool {
    shared: FactToolShared,
}

impl FactReviseTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactReviseTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("fact_id".to_owned(), json!({"type": "string"}));
        params.insert("action".to_owned(), json!({"type": "string", "enum": ["update_claim", "add_evidence", "challenge", "retract", "supersede", "link_edge"]}));
        params.insert("reason".to_owned(), json!({"type": "string"}));
        params.insert("new_claim".to_owned(), json!({"type": "string"}));
        params.insert("evidence_locator".to_owned(), json!({"type": "string"}));
        params.insert("evidence_summary".to_owned(), json!({"type": "string"}));
        params.insert("target_id".to_owned(), json!({"type": "string"}));
        params.insert("relation_kind".to_owned(), json!({"type": "string"}));
        params.insert("group_key".to_owned(), json!({"type": "string", "description": "Optional AND-group key for composite prerequisites"}));
        ToolSpec::new(
            "fact_revise",
            "Revise, add evidence, challenge with counter-evidence, retract, supersede, or link a relation edge on an existing fact (enforces cross-vault challenge firewall).",
            build_object_schema(params, &["fact_id", "action", "reason"]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(fact_id) = opt_str(&args, "fact_id") else {
            return Ok(ToolOutput::err("missing required parameter 'fact_id'"));
        };
        let Some(action_s) = opt_str(&args, "action") else {
            return Ok(ToolOutput::err("missing required parameter 'action'"));
        };
        let Some(reason) = opt_str(&args, "reason") else {
            return Ok(ToolOutput::err("missing required parameter 'reason'"));
        };
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };

        let action = match action_s.to_ascii_lowercase().as_str() {
            "update_claim" => {
                let Some(new_claim) = opt_str(&args, "new_claim") else {
                    return Ok(ToolOutput::err("update_claim requires 'new_claim'"));
                };
                ReviseAction::UpdateClaim {
                    new_claim: self.shared.redact(&new_claim).await,
                    new_title: self.shared.redact_opt(opt_str(&args, "new_title")).await,
                    new_scope: None,
                    new_untested_gap: self.shared.redact_opt(opt_str(&args, "untested_gap")).await,
                }
            }
            "add_evidence" => {
                let Some(loc) = opt_str(&args, "evidence_locator") else {
                    return Ok(ToolOutput::err("add_evidence requires 'evidence_locator'"));
                };
                let summary = match opt_str(&args, "evidence_summary") {
                    Some(s) => self.shared.redact(&s).await,
                    None => self.shared.redact(&reason).await,
                };
                ReviseAction::AddEvidence {
                    evidence: NewEvidenceInput {
                        relation: EvidenceRelation::Supports,
                        evidence_kind: EvidenceKind::ReproductionRun,
                        locator: self.shared.redact(&loc).await,
                        content_sha256: None,
                        summary,
                        upstream_lineage_key: opt_str(&args, "upstream_lineage_key"),
                        ext: BTreeMap::new(),
                    },
                    host_verified: false,
                }
            }
            "challenge" => {
                let Some(loc) = opt_str(&args, "evidence_locator") else {
                    return Ok(ToolOutput::err(
                        "challenge requires 'evidence_locator' backing the counterexample",
                    ));
                };
                let summary = match opt_str(&args, "evidence_summary") {
                    Some(s) => self.shared.redact(&s).await,
                    None => self.shared.redact(&reason).await,
                };
                ReviseAction::Challenge {
                    evidence: NewEvidenceInput {
                        relation: EvidenceRelation::Refutes,
                        evidence_kind: EvidenceKind::RuntimeTrace,
                        locator: self.shared.redact(&loc).await,
                        content_sha256: None,
                        summary,
                        upstream_lineage_key: opt_str(&args, "upstream_lineage_key"),
                        ext: BTreeMap::new(),
                    },
                    host_verified: false,
                    same_scope_override: false,
                    challenger_write_vault: Some(self.shared.config.write_vault.clone()),
                }
            }
            "retract" => ReviseAction::Retract,
            "supersede" => {
                let Some(rep) = opt_str(&args, "target_id") else {
                    return Ok(ToolOutput::err("supersede requires 'target_id'"));
                };
                ReviseAction::Supersede {
                    replacement_fact_id: rep,
                }
            }
            "link_edge" => {
                let Some(to_id) = opt_str(&args, "target_id") else {
                    return Ok(ToolOutput::err("link_edge requires 'target_id'"));
                };
                let rel = opt_str(&args, "relation_kind")
                    .map(|r| RelationKind::parse_open(&r))
                    .unwrap_or(RelationKind::RelatedTo);
                ReviseAction::LinkEdge {
                    to_id,
                    to_kind: NodeKind::Fact,
                    relation_kind: rel,
                    fidelity: qioqio_facts::EdgeFidelity::Direct,
                    group_key: opt_str(&args, "group_key"),
                    note: self.shared.redact(&reason).await,
                }
            }
            other => {
                return Ok(ToolOutput::err(format!("unsupported action '{other}'")));
            }
        };

        let req = ReviseFactRequest {
            fact_id,
            actor: self.shared.origin_from_ctx(ctx),
            reason: self.shared.redact(&reason).await,
            authorized_write_vault: Some(self.shared.config.write_vault.clone()),
            action,
        };
        match store.revise_fact(req) {
            Ok(outcome) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&outcome).unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}

pub struct FactFeedbackTool {
    shared: FactToolShared,
}

impl FactFeedbackTool {
    pub(crate) fn new(shared: FactToolShared) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl Tool for FactFeedbackTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("fact_id".to_owned(), json!({"type": "string"}));
        params.insert("outcome".to_owned(), json!({"type": "string", "enum": ["helpful_yield", "breakthrough", "scope_drift", "misdirection"]}));
        params.insert("note".to_owned(), json!({"type": "string"}));
        ToolSpec::new(
            "fact_feedback",
            "Report downstream reuse utility for a fact (updates reuse/contributor scorecard without altering truth status).",
            build_object_schema(params, &["fact_id", "outcome"]),
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(fact_id) = opt_str(&args, "fact_id") else {
            return Ok(ToolOutput::err("missing required parameter 'fact_id'"));
        };
        let Some(outcome_s) = opt_str(&args, "outcome") else {
            return Ok(ToolOutput::err("missing required parameter 'outcome'"));
        };
        let outcome = match outcome_s.to_ascii_lowercase().as_str() {
            "helpful_yield" => FeedbackOutcome::HelpfulYield,
            "breakthrough" => FeedbackOutcome::Breakthrough,
            "scope_drift" => FeedbackOutcome::ScopeDrift,
            "misdirection" => FeedbackOutcome::Misdirection,
            other => return Ok(ToolOutput::err(format!("invalid outcome '{other}'"))),
        };
        let store = match self.shared.open_checked(ctx) {
            Ok(s) => s,
            Err(e) => return Ok(ToolOutput::err(e)),
        };
        let note = match opt_str(&args, "note") {
            Some(s) => self.shared.redact(&s).await,
            None => String::new(),
        };
        let actor = self.shared.origin_from_ctx(ctx).origin_key;
        match store.record_feedback(&fact_id, outcome, &actor, &note) {
            Ok(f) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "fact_id": f.id,
                    "reuse_count": f.reuse_count,
                    "positive_yield_cnt": f.positive_yield_cnt,
                    "misdirection_cnt": f.misdirection_cnt,
                }))
                .unwrap_or_default(),
            )),
            Err(e) => Ok(ToolOutput::err(e.to_string())),
        }
    }
}
