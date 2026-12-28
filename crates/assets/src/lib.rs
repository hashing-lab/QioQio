//! `qioqio-assets`: local-first, 100% domain-agnostic 3-layer scoped Asset Space core.
//!
//! Provides isolated `Global`, `Project`, and `Session` stores backed by SQLite WAL + Contentless
//! FTS5, SHA-256 deduplicated blobs, directed `AssetLink` coverage matrices, and a hard
//! Rust-enforced promotion/export boundary for `Sensitivity::Secret` assets.

pub mod error;
pub mod model;
pub mod store;
pub mod structured;

#[cfg(test)]
mod structured_tests;
#[cfg(test)]
mod tests;

pub use error::{AssetError, AssetResult};
pub use model::{
    AssetDetail, AssetGraphDirection, AssetGraphNode, AssetGraphQuery, AssetGraphResult,
    AssetKind, AssetLink, AssetMatrixMissingPair, AssetMatrixQuery, AssetMatrixResult,
    AssetMatrixRow, AssetMatrixSummary, AssetPageResult, AssetPathQuery, AssetPathResult,
    AssetQuery, AssetRecord, AssetScope, AssetScopeFacets, AssetSearchHit, AssetSortOrder,
    AssetSpacePaths, AssetStoreConfig, DEFAULT_MAX_BLOB_BYTES, FactCloudExportRecord,
    LinkAssetInput, LinkState, NewAssetInput, Sensitivity, StorageMode, UpdateAssetInput,
    UpsertMatchPolicy, UpsertResult,
};
pub use store::schema::{normalize_for_fts, sanitize_fts5_query};
pub use store::{AssetStore, DB_SCHEMA_VERSION};
pub use structured::{
    EdgeMappingSpec, NodeMappingSpec, StructuredFormat, StructuredImportReport,
    StructuredImportSpec, StructuredTable, export_records_csv, export_records_jsonl,
    parse_csv_records, parse_json_or_jsonl_records, parse_structured_file,
    parse_structured_str,
};
