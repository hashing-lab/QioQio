//! Transactional SQLite WAL + Contentless FTS5 storage layer for `qioqio-assets`.

pub(crate) mod blobs;
pub(crate) mod graph;
pub(crate) mod query;
pub(crate) mod schema;
pub(crate) mod write;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use rusqlite::Connection;

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetDetail, AssetGraphQuery, AssetGraphResult, AssetKind, AssetLink, AssetMatrixQuery,
    AssetMatrixResult, AssetPageResult, AssetPathQuery, AssetPathResult, AssetQuery, AssetRecord,
    AssetScope, AssetScopeFacets, AssetSearchHit, AssetSpacePaths, AssetStoreConfig,
    FactCloudExportRecord, LinkAssetInput, NewAssetInput, UpdateAssetInput, UpsertMatchPolicy,
    UpsertResult,
};
use crate::structured::{StructuredImportReport, StructuredImportSpec, StructuredTable};

pub use schema::DB_SCHEMA_VERSION;

/// Thread-safe, scope-isolated Asset Space store backed by SQLite WAL + Contentless FTS5
/// and SHA-256 content-addressed blobs under `<root_dir>/blobs/<aa>/<sha256>`.
#[derive(Clone)]
pub struct AssetStore {
    scope: AssetScope,
    root_dir: Option<PathBuf>,
    db_path: Option<PathBuf>,
    config: AssetStoreConfig,
    conn: Arc<StdMutex<Connection>>,
}

impl std::fmt::Debug for AssetStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetStore")
            .field("scope", &self.scope)
            .field("root_dir", &self.root_dir)
            .field("db_path", &self.db_path)
            .finish()
    }
}

impl AssetStore {
    /// Opens or initializes an isolated Asset Space store at `<root_dir>/assets.db`.
    pub fn open(root_dir: impl AsRef<Path>, scope: AssetScope) -> AssetResult<Self> {
        Self::open_with_config(root_dir, scope, AssetStoreConfig::default())
    }

    /// Opens or initializes an isolated Asset Space store with custom capacity/path limits.
    pub fn open_with_config(
        root_dir: impl AsRef<Path>,
        scope: AssetScope,
        config: AssetStoreConfig,
    ) -> AssetResult<Self> {
        let root = root_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(AssetSpacePaths::blobs_dir(&root))?;
        let db_path = AssetSpacePaths::db_path(&root);
        let mut conn = Connection::open(&db_path)?;
        schema::init_and_migrate(&mut conn, Some(&db_path))?;
        Ok(Self {
            scope,
            root_dir: Some(root),
            db_path: Some(db_path),
            config,
            conn: Arc::new(StdMutex::new(conn)),
        })
    }

    /// Opens an in-memory SQLite store (suitable for inline/metadata tests without disk blobs).
    pub fn open_in_memory(scope: AssetScope) -> AssetResult<Self> {
        Self::open_in_memory_with_config(scope, AssetStoreConfig::default())
    }

    /// Opens an in-memory SQLite store with custom config.
    pub fn open_in_memory_with_config(
        scope: AssetScope,
        config: AssetStoreConfig,
    ) -> AssetResult<Self> {
        let mut conn = Connection::open_in_memory()?;
        schema::init_and_migrate(&mut conn, None)?;
        Ok(Self {
            scope,
            root_dir: None,
            db_path: None,
            config,
            conn: Arc::new(StdMutex::new(conn)),
        })
    }

    pub fn scope(&self) -> AssetScope {
        self.scope
    }

    pub fn root_dir(&self) -> Option<&Path> {
        self.root_dir.as_deref()
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn config(&self) -> &AssetStoreConfig {
        &self.config
    }

    fn lock_conn(&self) -> AssetResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| AssetError::Storage("asset store mutex poisoned".to_owned()))
    }

    /// Inserts a new asset (writing `managed_blob`, validating `external_ref`, or storing `inline`)
    /// and updates `assets_fts` in the same transaction.
    pub fn put(&self, input: NewAssetInput) -> AssetResult<AssetRecord> {
        let mut conn = self.lock_conn()?;
        write::put_asset(
            &mut conn,
            self.scope,
            self.root_dir.as_deref(),
            &self.config,
            input,
        )
    }

    /// Idempotently inserts or merges an asset according to `policy` (merging `attrs_json`,
    /// unioning `tags`, and never downgrading `Sensitivity::Secret`).
    pub fn upsert(
        &self,
        input: NewAssetInput,
        policy: &UpsertMatchPolicy,
    ) -> AssetResult<UpsertResult> {
        let mut conn = self.lock_conn()?;
        write::upsert_asset(
            &mut conn,
            self.scope,
            self.root_dir.as_deref(),
            &self.config,
            input,
            policy,
        )
    }

    /// Updates mutable metadata / kind / inline text / tags / attrs / status / sensitivity and FTS5 index.
    pub fn update(&self, input: UpdateAssetInput) -> AssetResult<AssetRecord> {
        let mut conn = self.lock_conn()?;
        write::update_asset(&mut conn, input)
    }

    /// Deletes an asset, its FTS5 entry, cascading `asset_links`, and any unreferenced managed blob.
    pub fn delete(&self, asset_id: &str) -> AssetResult<()> {
        let mut conn = self.lock_conn()?;
        write::delete_asset(&mut conn, self.root_dir.as_deref(), asset_id)
    }

    /// Upserts a directed `AssetLink` keyed by `(src_id, rel, dst_id)`.
    pub fn link(&self, input: LinkAssetInput) -> AssetResult<AssetLink> {
        let mut conn = self.lock_conn()?;
        write::upsert_link(&mut conn, input)
    }

    /// Deletes a single directed `AssetLink` by link ID.
    pub fn delete_link(&self, link_id: &str) -> AssetResult<()> {
        let mut conn = self.lock_conn()?;
        write::delete_link(&mut conn, link_id)
    }

    /// Promotes a `Sensitivity::Normal` asset to a broader scope store (`Session -> Project`,
    /// `Session -> Global`, `Project -> Global`). Unconditionally rejects `Sensitivity::Secret`
    /// with `AssetError::SecretPromotionForbidden` before touching destination DB or blobs.
    pub fn promote_to(&self, asset_id: &str, target: &AssetStore) -> AssetResult<AssetRecord> {
        write::promote_asset_to(self, asset_id, target)
    }

    /// Exports a `Sensitivity::Normal` asset as a decoupled `FactCloudExportRecord`.
    /// Unconditionally rejects `Sensitivity::Secret` with `AssetError::SecretPromotionForbidden`.
    pub fn export_for_fact_cloud(&self, asset_id: &str) -> AssetResult<FactCloudExportRecord> {
        write::export_for_fact_cloud(self, asset_id)
    }

    /// Fetches a single asset record by ID.
    pub fn get(&self, asset_id: &str) -> AssetResult<AssetRecord> {
        let conn = self.lock_conn()?;
        query::get_asset(&conn, asset_id)
    }

    /// Fetches full asset detail (record + outbound/inbound links + resolved local path).
    pub fn get_detail(&self, asset_id: &str) -> AssetResult<AssetDetail> {
        let conn = self.lock_conn()?;
        query::get_asset_detail(&conn, self.root_dir.as_deref(), asset_id)
    }

    /// Lists assets filtered optionally by kind and status, ordered by `updated_at DESC`.
    pub fn list(
        &self,
        kind: Option<AssetKind>,
        status: Option<&str>,
        limit: usize,
    ) -> AssetResult<Vec<AssetRecord>> {
        let conn = self.lock_conn()?;
        query::list_assets(&conn, kind, status, limit)
    }

    /// Searches assets via Contentless FTS5 + structured filters, returning matching records.
    pub fn search(&self, query_spec: &AssetQuery) -> AssetResult<Vec<AssetRecord>> {
        let hits = self.search_hits(query_spec)?;
        Ok(hits.into_iter().map(|h| h.asset).collect())
    }

    /// Searches assets via Contentless FTS5 + structured filters, including BM25 rank scores.
    pub fn search_hits(&self, query_spec: &AssetQuery) -> AssetResult<Vec<AssetSearchHit>> {
        let conn = self.lock_conn()?;
        query::search_asset_hits(&conn, query_spec)
    }

    /// Runs a paginated query returning matched records, total matching count, and top attribute keys.
    pub fn query_page(&self, query_spec: &AssetQuery) -> AssetResult<AssetPageResult> {
        let conn = self.lock_conn()?;
        query::query_page(&conn, query_spec)
    }

    /// Computes live scope facets (counts by kind, tags, entity subtypes, and top attribute keys).
    pub fn scope_facets(&self, include_archived: bool) -> AssetResult<AssetScopeFacets> {
        let conn = self.lock_conn()?;
        query::collect_scope_facets(&conn, include_archived)
    }

    /// Returns total asset count in this store (optionally excluding archived/obsolete rows).
    pub fn count(&self, include_archived: bool) -> AssetResult<usize> {
        let conn = self.lock_conn()?;
        query::count_assets(&conn, include_archived)
    }

    /// Batch-imports rows from a parsed CSV / JSON / JSONL table using declarative node & edge
    /// mapping rules with deterministic upsert deduplication.
    pub fn import_structured_table(
        &self,
        table: &StructuredTable,
        spec: &StructuredImportSpec,
    ) -> AssetResult<StructuredImportReport> {
        crate::structured::import_structured_table(self, table, spec)
    }

    /// Lists all outbound and inbound links involving `asset_id`.
    pub fn links(&self, asset_id: &str) -> AssetResult<Vec<AssetLink>> {
        let conn = self.lock_conn()?;
        query::list_links_for_asset(&conn, asset_id)
    }

    /// Queries the directed `AssetLink` coverage matrix with per-state summary counts and
    /// optional unlinked Cartesian pairs (`include_unlinked_pairs = true`).
    pub fn matrix(&self, query_spec: &AssetMatrixQuery) -> AssetResult<AssetMatrixResult> {
        let conn = self.lock_conn()?;
        query::query_matrix(&conn, query_spec)
    }

    /// Queries a bounded multi-hop subgraph (rooted at `root_id`) or full-store topology snapshot.
    pub fn graph(&self, query_spec: &AssetGraphQuery) -> AssetResult<AssetGraphResult> {
        let conn = self.lock_conn()?;
        graph::query_graph(&conn, query_spec)
    }

    /// Finds the deterministic shortest path between `src_id` and `dst_id` via BFS over `asset_links`.
    pub fn shortest_path(&self, query_spec: &AssetPathQuery) -> AssetResult<AssetPathResult> {
        let conn = self.lock_conn()?;
        graph::find_shortest_path(&conn, query_spec)
    }

    /// Rebuilds the Contentless FTS5 index losslessly from canonical `assets` rows.
    pub fn rebuild_fts(&self) -> AssetResult<usize> {
        let mut conn = self.lock_conn()?;
        schema::rebuild_fts_from_assets(&mut conn)
    }

    /// Checkpoints WAL and compacts SQLite storage.
    pub fn vacuum(&self) -> AssetResult<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    /// Resolves the local filesystem path for an asset inside this store.
    pub fn resolved_local_path(&self, asset: &AssetRecord) -> Option<PathBuf> {
        self.root_dir
            .as_deref()
            .and_then(|root| asset.resolved_local_path(root))
    }
}
