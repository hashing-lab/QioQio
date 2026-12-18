//! `qioqio-facts`: local-first, 100% domain-agnostic OpenFact core engine.
//!
//! Decoupled from `qioqio-core` so it can power both `M15` (`m15_fact_cloud`) inside
//! `qioqio-harness`, standalone `fact-mcp` servers, and future OpenFact cloud sync adapters.

pub mod dto;
pub mod epistemic;
pub mod error;
pub mod harvest;
pub mod model;
pub mod pack;
pub mod scoring;
pub mod store;
pub mod surface;
pub mod sync;
pub mod sync_git;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_pack_harvest;

pub use dto::{
    AdditiveBreakdown, AndPrerequisiteGroup, CatalogSummary, FactDetail, FactGraphResult,
    FactQuery, FactSearchHit, FactSearchResponse, FactStoreStats, FactUiSnapshot, FeedbackOutcome,
    MultiplicativeBreakdown, NewAliasInput, NewEdgeInput, NewEvidenceInput, NewFactInput,
    QueryStatus, ReviseAction, ReviseFactOutcome, ReviseFactRequest, ScoreBreakdown,
};
pub use epistemic::{
    ChallengeDisposition, GatedFactDecision, MAX_EXCERPT_BYTES, compute_content_sha256,
    count_independent_lineages, enforce_record_gates, evaluate_challenge_transition, sha256_hex,
};
pub use error::{FactError, FactResult};
pub use harvest::{
    LegacyImportReport, M14HarvestOptions, M14HarvestReport, harvest_from_m14_blackboard,
    import_experience_cards_jsonl, import_markdown_note,
};
pub use model::{
    AnalysisAspect, ClosureProofKind, ContributorStats, CurationEvent, CurationKind, DisputeState,
    EdgeFidelity, EdgeStatus, EntityAlias, EntityMutability, EvidenceKind, EvidenceRef,
    EvidenceRelation, FactKind, FactRecord, LifecycleState, NodeKind, OriginRef, OutcomeClass,
    RelationEdge, RelationKind, ScopeSpec, Testability, VerificationStatus, Visibility,
};
pub use pack::{
    CompositeRedactor, DefaultPackRedactor, ExportMode, ExportOptions, ExportReport, ImportOptions,
    ImportReport, PackFormat, PackManifest, PackRecordCounts, PackRedactor, RedactionReport,
    export_pack, import_pack,
};
pub use scoring::{NoopReranker, SearchReranker, compute_score_breakdown, evaluate_scope_drift};
pub use store::{DB_SCHEMA_VERSION, FactStore, PACK_SCHEMA_VERSION};
pub use surface::{
    StructuralSurface, extract_surface_root, normalize_for_fts, parse_structural_path,
    sanitize_fts5_query,
};
pub use sync::{NoopRemoteSync, PullReceipt, PushReceipt, RemoteSync, RemoteTarget};
pub use sync_git::GitRemoteSync;
