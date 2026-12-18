use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Helper macro for forward-compatible open string enums that serialize cleanly as
/// lowercase snake_case strings and preserve unknown variants in `Custom(String)`.
macro_rules! open_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident => $wire:literal,
            )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $(
                $(#[$vmeta])*
                $variant,
            )+
            Custom(String),
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $wire,)+
                    Self::Custom(s) => s.as_str(),
                }
            }

            pub fn parse_open(raw: &str) -> Self {
                let norm = raw.trim().to_ascii_lowercase();
                match norm.as_str() {
                    $($wire => Self::$variant,)+
                    _ => Self::Custom(norm),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                Ok(Self::parse_open(&raw))
            }
        }
    };
}

open_enum! {
    /// 100% domain-agnostic empirical fact taxonomy.
    pub enum FactKind {
        /// Stable external property of a system, component, or protocol.
        Invariant => "invariant",
        /// Empirical behavior observation or measurement under a stated scope.
        Observation => "observation",
        /// Reproducible causal mechanism, defect pattern, or capability primitive.
        Mechanism => "mechanism",
        /// Bounded negative finding (must carry `closure_proof`, `tested_scope`, `untested_gap`).
        NegativeFinding => "negative_finding",
        /// Unverified but falsifiable research hypothesis.
        Hypothesis => "hypothesis",
        /// External boundary, constraint, mitigation, or prerequisite limit.
        Constraint => "constraint",
    }
}

open_enum! {
    /// Universal directed relation edge kind connecting facts and/or entities.
    pub enum RelationKind {
        Requires => "requires",
        Enables => "enables",
        Reaches => "reaches",
        Contradicts => "contradicts",
        Supersedes => "supersedes",
        DerivedFrom => "derived_from",
        RelatedTo => "related_to",
    }
}

open_enum! {
    /// Lightweight evidence provenance category (no large binary blobs stored inline).
    pub enum EvidenceKind {
        DeterministicCheck => "deterministic_check",
        RuntimeTrace => "runtime_trace",
        StaticCitation => "static_citation",
        ReproductionRun => "reproduction_run",
        ExternalDoc => "external_doc",
        HumanReview => "human_review",
    }
}

open_enum! {
    /// Append-only audit operation recorded in `curation_log`.
    pub enum CurationKind {
        Create => "create",
        Revise => "revise",
        Verify => "verify",
        Reproduce => "reproduce",
        Challenge => "challenge",
        Dispute => "dispute",
        Refute => "refute",
        Retract => "retract",
        Supersede => "supersede",
        Merge => "merge",
        Promote => "promote",
        Archive => "archive",
        Reopen => "reopen",
        Import => "import",
        Harvest => "harvest",
        Feedback => "feedback",
    }
}

/// Six orthogonal, domain-agnostic system analysis aspects (aligned with M14 `AnalysisAspect`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisAspect {
    #[default]
    StructureAndSurface,
    StateAndIdentity,
    DataflowAndInput,
    ComputationAndTransform,
    RuntimeAndTrace,
    DependencyAndPivot,
}

impl AnalysisAspect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StructureAndSurface => "structure_and_surface",
            Self::StateAndIdentity => "state_and_identity",
            Self::DataflowAndInput => "dataflow_and_input",
            Self::ComputationAndTransform => "computation_and_transform",
            Self::RuntimeAndTrace => "runtime_and_trace",
            Self::DependencyAndPivot => "dependency_and_pivot",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "state_and_identity" => Self::StateAndIdentity,
            "dataflow_and_input" => Self::DataflowAndInput,
            "computation_and_transform" => Self::ComputationAndTransform,
            "runtime_and_trace" => Self::RuntimeAndTrace,
            "dependency_and_pivot" => Self::DependencyAndPivot,
            _ => Self::StructureAndSurface,
        }
    }
}

/// Epistemic testability dimension (decoupled from verification & dispute state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Testability {
    #[default]
    TestableNow,
    TestableConditionally,
    ClaimReportOnly,
}

impl Testability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TestableNow => "testable_now",
            Self::TestableConditionally => "testable_conditionally",
            Self::ClaimReportOnly => "claim_report_only",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "testable_conditionally" => Self::TestableConditionally,
            "claim_report_only" => Self::ClaimReportOnly,
            _ => Self::TestableNow,
        }
    }
}

/// Verification status gated deterministically by host epistemic rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    #[default]
    Hypothesis,
    Observed,
    Verified,
    IndependentlyReproduced,
    Refuted,
    Superseded,
}

impl VerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hypothesis => "hypothesis",
            Self::Observed => "observed",
            Self::Verified => "verified",
            Self::IndependentlyReproduced => "independently_reproduced",
            Self::Refuted => "refuted",
            Self::Superseded => "superseded",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "observed" => Self::Observed,
            "verified" => Self::Verified,
            "independently_reproduced" => Self::IndependentlyReproduced,
            "refuted" => Self::Refuted,
            "superseded" => Self::Superseded,
            _ => Self::Hypothesis,
        }
    }

    pub fn is_verified_tier(self) -> bool {
        matches!(self, Self::Verified | Self::IndependentlyReproduced)
    }
}

/// Dispute status allowing competing claims and evidence to coexist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisputeState {
    #[default]
    None,
    Contested,
    Resolved,
}

impl DisputeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Contested => "contested",
            Self::Resolved => "resolved",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "contested" => Self::Contested,
            "resolved" => Self::Resolved,
            _ => Self::None,
        }
    }
}

/// Lifecycle state strictly decoupled from truth/evidence support (age != truth).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    #[default]
    Active,
    Staged,
    LowPriority,
    Archived,
}

impl LifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Staged => "staged",
            Self::LowPriority => "low_priority",
            Self::Archived => "archived",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "staged" => Self::Staged,
            "low_priority" => Self::LowPriority,
            "archived" => Self::Archived,
            _ => Self::Active,
        }
    }
}

/// Anti-false-disproof closure proof grade (aligned with M14 `ClosureProofKind`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureProofKind {
    #[default]
    BoundedSample,
    StructuralAbsence,
    ExhaustiveDomain,
    ContradictedByInvariant,
}

impl ClosureProofKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BoundedSample => "bounded_sample",
            Self::StructuralAbsence => "structural_absence",
            Self::ExhaustiveDomain => "exhaustive_domain",
            Self::ContradictedByInvariant => "contradicted_by_invariant",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "structural_absence" => Self::StructuralAbsence,
            "exhaustive_domain" => Self::ExhaustiveDomain,
            "contradicted_by_invariant" => Self::ContradictedByInvariant,
            _ => Self::BoundedSample,
        }
    }
}

/// Observation outcome classification preventing transport/tooling errors from creating negative facts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeClass {
    #[default]
    TargetBehavior,
    EnvError,
    Inconclusive,
}

/// Visibility & export ceiling (defaults to `Private` to protect sensitive local research).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Private,
    Internal,
    Shareable,
}

impl Visibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Internal => "internal",
            Self::Shareable => "shareable",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "internal" => Self::Internal,
            "shareable" => Self::Shareable,
            _ => Self::Private,
        }
    }
}

/// Relation of an `EvidenceRef` to its parent fact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceRelation {
    #[default]
    Supports,
    Refutes,
    Qualifies,
}

impl EvidenceRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supports => "supports",
            Self::Refutes => "refutes",
            Self::Qualifies => "qualifies",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "refutes" => Self::Refutes,
            "qualifies" => Self::Qualifies,
            _ => Self::Supports,
        }
    }
}

/// Node type referenced by a `RelationEdge`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    #[default]
    Fact,
    Entity,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Entity => "entity",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "entity" => Self::Entity,
            _ => Self::Fact,
        }
    }
}

/// Channel / dependency fidelity (domain-agnostic generalization of topology fidelity).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeFidelity {
    #[default]
    Direct,
    StatefulBidirectional,
    StatelessForward,
    IndirectHint,
}

impl EdgeFidelity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::StatefulBidirectional => "stateful_bidirectional",
            Self::StatelessForward => "stateless_forward",
            Self::IndirectHint => "indirect_hint",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stateful_bidirectional" => Self::StatefulBidirectional,
            "stateless_forward" => Self::StatelessForward,
            "indirect_hint" => Self::IndirectHint,
            _ => Self::Direct,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeStatus {
    #[default]
    Active,
    Stale,
    Retired,
}

impl EdgeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stale => "stale",
            Self::Retired => "retired",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stale" => Self::Stale,
            "retired" => Self::Retired,
            _ => Self::Active,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityMutability {
    #[default]
    Stable,
    Volatile,
}

impl EntityMutability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Volatile => "volatile",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "volatile" => Self::Volatile,
            _ => Self::Stable,
        }
    }
}

/// Domain-agnostic applicability scope specification.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeSpec {
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub version_range: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub preconditions: Vec<String>,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
}

/// Grounded provenance describing which model/role/session/human produced a record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginRef {
    pub origin_key: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub is_human: bool,
}

impl OriginRef {
    pub fn human(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            origin_key: format!("human:{id}"),
            model: String::new(),
            role: "human".to_owned(),
            session_id: String::new(),
            agent_id: id,
            is_human: true,
        }
    }

    pub fn agent(
        model: impl Into<String>,
        role: impl Into<String>,
        session_id: impl Into<String>,
        agent_id: impl Into<String>,
    ) -> Self {
        let model = model.into();
        let role = role.into();
        let origin_key = match (model.is_empty(), role.is_empty()) {
            (false, false) => format!("{model}@{role}"),
            (false, true) => model.clone(),
            (true, false) => format!("agent@{role}"),
            (true, true) => "agent@default".to_owned(),
        };
        Self {
            origin_key,
            model,
            role,
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            is_human: false,
        }
    }
}

/// Canonical stored fact record in `facts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactRecord {
    #[serde(default)]
    pub seq: i64,
    pub id: String,
    pub vault: String,
    pub visibility: Visibility,
    pub kind: FactKind,
    pub title: String,
    pub claim: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub surface: String,
    #[serde(default)]
    pub surface_root: String,
    #[serde(default)]
    pub dimension: AnalysisAspect,
    #[serde(default)]
    pub sub_anchors: Vec<String>,
    #[serde(default)]
    pub scope: ScopeSpec,
    #[serde(default)]
    pub testability: Testability,
    #[serde(default)]
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub dispute_state: DisputeState,
    #[serde(default)]
    pub lifecycle: LifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closure_proof: Option<ClosureProofKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untested_gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    #[serde(default)]
    pub skill_refs: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub origin: OriginRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_bundle_id: Option<String>,
    pub revision: u64,
    pub content_sha256: String,
    #[serde(default)]
    pub reuse_count: u64,
    #[serde(default)]
    pub positive_yield_cnt: u64,
    #[serde(default)]
    pub misdirection_cnt: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ext: BTreeMap<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

/// Lightweight evidence reference attached to a fact (never embeds heavy binary payloads).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub id: String,
    pub fact_id: String,
    pub relation: EvidenceRelation,
    pub evidence_kind: EvidenceKind,
    pub locator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    pub summary: String,
    pub upstream_lineage_key: String,
    pub origin: OriginRef,
    #[serde(default)]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ext: BTreeMap<String, Value>,
    pub recorded_at: String,
}

/// Directed relation edge supporting prerequisite chains, AND-groups (`group_key`), and conflicts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationEdge {
    pub id: String,
    pub vault: String,
    pub from_kind: NodeKind,
    pub from_id: String,
    pub to_kind: NodeKind,
    pub to_id: String,
    pub relation_kind: RelationKind,
    pub fidelity: EdgeFidelity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    #[serde(default)]
    pub constraint_keys: Vec<String>,
    pub status: EdgeStatus,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, Value>,
    pub origin_key: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Canonical prefix/component alias overlay preserving clues across naming or version migrations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityAlias {
    pub id: String,
    pub vault: String,
    pub supersedes_prefix: String,
    pub active_prefix: String,
    pub entity_kind: String,
    pub mutability: EntityMutability,
    #[serde(default)]
    pub fingerprint: BTreeMap<String, Value>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub ledger_version: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ext: BTreeMap<String, Value>,
    pub updated_at: String,
}

/// Append-only audit entry in `curation_log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurationEvent {
    pub id: String,
    pub vault: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_id: Option<String>,
    pub kind: CurationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_rev: Option<u64>,
    pub actor: String,
    pub reason: String,
    #[serde(default)]
    pub diff: Value,
    pub recorded_at: String,
}

/// Outcome-grounded contributor scorecard (kept strictly decoupled from per-fact truth status).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContributorStats {
    pub origin_key: String,
    pub model: String,
    pub role: String,
    pub facts_created: u64,
    pub verified_count: u64,
    pub reproduced_count: u64,
    pub reuse_hits: u64,
    pub downstream_yield: u64,
    pub breakthroughs: u64,
    pub contradicted_rejects: u64,
    pub misdirection_events: u64,
    pub l1_non_redundancy: Option<f64>,
    pub l2_grounding: Option<f64>,
    pub l3_outcome_lift: Option<f64>,
    pub updated_at: String,
}
