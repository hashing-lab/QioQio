use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{
    AnalysisAspect, ClosureProofKind, CurationEvent, DisputeState, EdgeFidelity, EdgeStatus,
    EntityAlias, EntityMutability, EvidenceKind, EvidenceRef, EvidenceRelation, FactKind,
    FactRecord, LifecycleState, NodeKind, OriginRef, OutcomeClass, RelationEdge, RelationKind,
    ScopeSpec, Testability, VerificationStatus, Visibility,
};

/// Input for creating a new evidence reference.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewEvidenceInput {
    #[serde(default)]
    pub relation: EvidenceRelation,
    pub evidence_kind: EvidenceKind,
    pub locator: String,
    #[serde(default)]
    pub content_sha256: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub upstream_lineage_key: Option<String>,
    #[serde(default)]
    pub ext: BTreeMap<String, Value>,
}

/// Input for recording a new fact (lean surface; host applies epistemic defaults & gates).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewFactInput {
    pub vault: String,
    #[serde(default)]
    pub visibility: Visibility,
    pub kind: FactKind,
    pub title: String,
    pub claim: String,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub surface: String,
    #[serde(default)]
    pub dimension: AnalysisAspect,
    #[serde(default)]
    pub sub_anchors: Vec<String>,
    #[serde(default)]
    pub scope: ScopeSpec,
    #[serde(default)]
    pub testability: Testability,
    #[serde(default)]
    pub requested_status: Option<VerificationStatus>,
    #[serde(default)]
    pub lifecycle: Option<LifecycleState>,
    #[serde(default)]
    pub closure_proof: Option<ClosureProofKind>,
    #[serde(default)]
    pub tested_scope: Option<String>,
    #[serde(default)]
    pub untested_gap: Option<String>,
    #[serde(default)]
    pub outcome_class: OutcomeClass,
    #[serde(default)]
    pub wait_condition: Option<String>,
    #[serde(default)]
    pub skill_refs: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub origin: OriginRef,
    #[serde(default)]
    pub evidence: Vec<NewEvidenceInput>,
    /// True only when the host deterministically verified the cited evidence (e.g. M07 / human CLI).
    #[serde(default)]
    pub host_verified_evidence: bool,
    #[serde(default)]
    pub source_bundle_id: Option<String>,
    #[serde(default)]
    pub ext: BTreeMap<String, Value>,
}

/// Input for adding a directed relation edge (supports AND-groups via `group_key`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewEdgeInput {
    pub vault: String,
    #[serde(default)]
    pub from_kind: NodeKind,
    pub from_id: String,
    #[serde(default)]
    pub to_kind: NodeKind,
    pub to_id: String,
    pub relation_kind: RelationKind,
    #[serde(default)]
    pub fidelity: EdgeFidelity,
    #[serde(default)]
    pub group_key: Option<String>,
    #[serde(default)]
    pub evidence_id: Option<String>,
    #[serde(default)]
    pub constraint_keys: Vec<String>,
    #[serde(default)]
    pub status: EdgeStatus,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    pub origin_key: String,
}

/// Input for upserting an entity/prefix alias overlay.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewAliasInput {
    pub vault: String,
    pub supersedes_prefix: String,
    pub active_prefix: String,
    #[serde(default = "default_entity_kind")]
    pub entity_kind: String,
    #[serde(default)]
    pub mutability: EntityMutability,
    #[serde(default)]
    pub fingerprint: BTreeMap<String, Value>,
    #[serde(default)]
    pub reason: String,
}

fn default_entity_kind() -> String {
    "component".to_owned()
}

/// Structured mutation actions for revising, challenging, verifying, or promoting an existing fact.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ReviseAction {
    UpdateClaim {
        new_claim: String,
        #[serde(default)]
        new_title: Option<String>,
        #[serde(default)]
        new_scope: Option<ScopeSpec>,
        #[serde(default)]
        new_untested_gap: Option<String>,
    },
    AddEvidence {
        evidence: NewEvidenceInput,
        #[serde(default)]
        host_verified: bool,
    },
    Challenge {
        evidence: NewEvidenceInput,
        #[serde(default)]
        host_verified: bool,
        #[serde(default)]
        same_scope_override: bool,
        /// Optional vault for cross-vault staged challenge when caller cannot mutate target vault.
        #[serde(default)]
        challenger_write_vault: Option<String>,
    },
    Verify {
        #[serde(default)]
        evidence: Option<NewEvidenceInput>,
    },
    Refute {
        #[serde(default)]
        evidence: Option<NewEvidenceInput>,
    },
    Retract,
    Supersede {
        replacement_fact_id: String,
    },
    Promote {
        target_vault: String,
        #[serde(default)]
        visibility: Option<Visibility>,
    },
    ApproveStaged {
        #[serde(default)]
        mark_verified: bool,
    },
    LinkEdge {
        to_id: String,
        #[serde(default)]
        to_kind: NodeKind,
        relation_kind: RelationKind,
        #[serde(default)]
        fidelity: EdgeFidelity,
        #[serde(default)]
        group_key: Option<String>,
        #[serde(default)]
        note: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviseFactRequest {
    pub fact_id: String,
    pub actor: OriginRef,
    pub reason: String,
    /// Optional write-vault authorization boundary (enforces cross-vault challenge firewall).
    #[serde(default)]
    pub authorized_write_vault: Option<String>,
    pub action: ReviseAction,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviseFactOutcome {
    pub fact: FactRecord,
    pub event: CurationEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_fact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_edge_id: Option<String>,
    #[serde(default)]
    pub cross_vault_staged: bool,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Lightweight downstream outcome feedback (never alters truth status directly).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackOutcome {
    HelpfulYield,
    Breakthrough,
    ScopeDrift,
    Misdirection,
}

/// Four-state query status envelope (OpenFact §6: never conflate no-match, partial, and failure).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum QueryStatus {
    Found,
    NoMatch,
    PartialIndex { note: String },
    Unavailable { error: String },
}

/// Search parameters for hybrid fact retrieval.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FactQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub vaults: Vec<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub component: Option<String>,
    #[serde(default)]
    pub target_version: Option<String>,
    #[serde(default)]
    pub target_environment: Option<String>,
    #[serde(default)]
    pub surface_prefix: Option<String>,
    #[serde(default)]
    pub kind: Option<FactKind>,
    #[serde(default)]
    pub aspect: Option<AnalysisAspect>,
    #[serde(default)]
    pub include_staged: bool,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub include_refuted: bool,
    #[serde(default = "default_query_limit")]
    pub limit: usize,
}

fn default_query_limit() -> usize {
    20
}

/// Explainable additive components of retrieval rank score (NOT objective truth probability).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AdditiveBreakdown {
    pub lexical_bm25: f64,
    pub surface_anchor_match: f64,
    pub scope_match: f64,
    pub evidence_tier_bonus: f64,
    pub reuse_yield_bonus: f64,
}

/// Explainable multiplicative factors of retrieval rank score.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MultiplicativeBreakdown {
    pub scope_drift_factor: f64,
    pub dispute_factor: f64,
    pub lifecycle_factor: f64,
}

impl Default for MultiplicativeBreakdown {
    fn default() -> Self {
        Self {
            scope_drift_factor: 1.0,
            dispute_factor: 1.0,
            lifecycle_factor: 1.0,
        }
    }
}

/// Explainable retrieval ranking breakdown (`retrieval_rank_only_not_truth_probability`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoreBreakdown {
    pub note: String,
    pub final_score: f64,
    pub additive: AdditiveBreakdown,
    pub multiplicative: MultiplicativeBreakdown,
}

/// Single search hit enriched with scope-drift warning, evidence count, and edge previews.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactSearchHit {
    pub fact: FactRecord,
    pub evidence_count: usize,
    pub independent_lineages: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_warning: Option<String>,
    #[serde(default)]
    pub related_edges_preview: Vec<String>,
    pub score_breakdown: ScoreBreakdown,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<String>,
}

/// Column-separated search response preventing unverified hypotheses & bounded negatives from
/// masquerading as confirmed global facts.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactSearchResponse {
    pub query_status: QueryStatus,
    pub searched_vaults: Vec<String>,
    pub total_matched: usize,
    pub verified_and_active: Vec<FactSearchHit>,
    pub hypotheses: Vec<FactSearchHit>,
    pub bounded_negative_findings: Vec<FactSearchHit>,
    pub contested_warnings: Vec<String>,
}

/// Full detail view returned by `fact_get`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactDetail {
    pub fact: FactRecord,
    pub evidence: Vec<EvidenceRef>,
    pub edges: Vec<RelationEdge>,
    pub history: Vec<CurationEvent>,
    pub aliases: Vec<EntityAlias>,
    pub independent_lineages: usize,
}

/// Subgraph traversal result returned by `fact_graph`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactGraphResult {
    pub anchor: String,
    pub depth: usize,
    pub nodes: Vec<FactRecord>,
    pub edges: Vec<RelationEdge>,
    /// Grouped AND-gate edges keyed by `(to_id, group_key)`.
    pub and_groups: Vec<AndPrerequisiteGroup>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AndPrerequisiteGroup {
    pub to_id: String,
    pub group_key: String,
    pub edge_ids: Vec<String>,
    pub from_ids: Vec<String>,
}

/// Compact session-start catalog summary (KV-cache-safe cold-start hint).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CatalogSummary {
    pub vaults: Vec<String>,
    pub total_active: usize,
    pub verified_invariants: usize,
    pub verified_mechanisms: usize,
    pub verified_observations: usize,
    pub verified_constraints: usize,
    pub hypotheses: usize,
    pub bounded_negative_findings: usize,
    pub contested: usize,
    pub staged: usize,
    pub top_subjects: Vec<String>,
}

/// Store-level statistics returned by `fact stats`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FactStoreStats {
    pub db_schema_version: u32,
    pub pack_schema_version: String,
    pub ledger_version: u64,
    pub total_facts: usize,
    pub total_evidence: usize,
    pub total_edges: usize,
    pub total_aliases: usize,
    pub total_curations: usize,
    pub by_vault: BTreeMap<String, usize>,
    pub by_kind: BTreeMap<String, usize>,
    pub by_verification_status: BTreeMap<String, usize>,
    pub by_lifecycle: BTreeMap<String, usize>,
    pub contested_count: usize,
}

/// Helper to check whether a hit should surface a contested warning banner.
pub fn is_contested(state: DisputeState) -> bool {
    state == DisputeState::Contested
}

/// Complete read-only UI snapshot powering both `qioqio-harness fact ui` and native GPUI views.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FactUiSnapshot {
    pub stats: FactStoreStats,
    pub facts: Vec<FactRecord>,
    pub edges: Vec<RelationEdge>,
    pub aliases: Vec<EntityAlias>,
    pub curations: Vec<CurationEvent>,
    pub scorecard: Vec<crate::model::ContributorStats>,
}
