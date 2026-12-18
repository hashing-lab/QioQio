//! Transactional SQLite WAL + Contentless FTS5 storage layer for `qioqio-facts`.

pub(crate) mod graph;
pub(crate) mod query;
pub(crate) mod revise;
pub(crate) mod schema;
pub(crate) mod scorecard;
pub(crate) mod write;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use rusqlite::Connection;

use crate::dto::{
    CatalogSummary, FactDetail, FactGraphResult, FactQuery, FactSearchResponse, FactStoreStats,
    FeedbackOutcome, NewAliasInput, NewEdgeInput, NewFactInput, ReviseFactOutcome,
    ReviseFactRequest,
};
use crate::error::{FactError, FactResult};
use crate::model::{
    ContributorStats, EntityAlias, FactRecord, RelationEdge, RelationKind,
};
use crate::scoring::{NoopReranker, SearchReranker};

pub use schema::{DB_SCHEMA_VERSION, PACK_SCHEMA_VERSION};

/// Thread-safe local OpenFact store backed by a single SQLite WAL database + Contentless FTS5.
#[derive(Clone)]
pub struct FactStore {
    db_path: Option<PathBuf>,
    conn: Arc<StdMutex<Connection>>,
    reranker: Arc<dyn SearchReranker>,
}

impl std::fmt::Debug for FactStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FactStore")
            .field("db_path", &self.db_path)
            .finish()
    }
}

impl FactStore {
    /// Opens or initializes `<db_path>` in SQLite WAL mode with Contentless FTS5.
    pub fn open(db_path: impl AsRef<Path>) -> FactResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path)?;
        schema::init_and_migrate(&conn, Some(&path))?;
        Ok(Self {
            db_path: Some(path),
            conn: Arc::new(StdMutex::new(conn)),
            reranker: Arc::new(NoopReranker),
        })
    }

    /// Opens `<dir>/facts.db` (standard directory convention for `$QIOQIO_HOME/facts`).
    pub fn open_dir(dir: impl AsRef<Path>) -> FactResult<Self> {
        Self::open(dir.as_ref().join("facts.db"))
    }

    /// Opens an isolated in-memory SQLite store for fast unit tests.
    pub fn open_in_memory() -> FactResult<Self> {
        let conn = Connection::open_in_memory()?;
        schema::init_and_migrate(&conn, None)?;
        Ok(Self {
            db_path: None,
            conn: Arc::new(StdMutex::new(conn)),
            reranker: Arc::new(NoopReranker),
        })
    }

    /// Attaches a custom post-retrieval reranker (extension point for future hybrid search).
    pub fn with_reranker(mut self, reranker: Arc<dyn SearchReranker>) -> Self {
        self.reranker = reranker;
        self
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub(crate) fn lock_conn(&self) -> FactResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| FactError::Storage("fact store mutex poisoned".to_owned()))
    }

    /// Records a new fact through the host epistemic & anti-false-disproof gate.
    pub fn record_fact(&self, input: NewFactInput) -> FactResult<(FactRecord, Vec<String>)> {
        let mut conn = self.lock_conn()?;
        write::record_fact(&mut conn, input)
    }

    /// Applies a structured revision, challenge, verification, promotion, or edge link.
    pub fn revise_fact(&self, req: ReviseFactRequest) -> FactResult<ReviseFactOutcome> {
        let mut conn = self.lock_conn()?;
        revise::revise_fact(&mut conn, req)
    }

    /// Inserts a directed relation edge (supporting AND-groups via `group_key`).
    pub fn add_edge(&self, input: NewEdgeInput) -> FactResult<RelationEdge> {
        let mut conn = self.lock_conn()?;
        write::add_edge(&mut conn, input)
    }

    /// Upserts a prefix/component alias overlay.
    pub fn upsert_alias(&self, input: NewAliasInput) -> FactResult<EntityAlias> {
        let mut conn = self.lock_conn()?;
        write::upsert_alias(&mut conn, input)
    }

    /// Records downstream reuse feedback without mutating truth verification status.
    pub fn record_feedback(
        &self,
        fact_id: &str,
        outcome: FeedbackOutcome,
        actor: &str,
        note: &str,
    ) -> FactResult<FactRecord> {
        let mut conn = self.lock_conn()?;
        write::record_feedback(&mut conn, fact_id, outcome, actor, note)
    }

    /// Executes 4-layer hybrid search (SQL facet + alias/surface + Contentless FTS5 BM25 + ScoreBreakdown).
    pub fn search(&self, query: &FactQuery) -> FactResult<FactSearchResponse> {
        let conn = self.lock_conn()?;
        query::search_facts(&conn, query, self.reranker.as_ref())
    }

    /// Loads full detail (fact + evidence + edges + audit history + matching aliases).
    pub fn get_detail(
        &self,
        fact_id: &str,
        include_history: bool,
        include_evidence: bool,
    ) -> FactResult<FactDetail> {
        let conn = self.lock_conn()?;
        query::get_fact_detail(&conn, fact_id, include_history, include_evidence)
    }

    /// Loads a single fact by ID.
    pub fn get_fact(&self, fact_id: &str) -> FactResult<FactRecord> {
        let conn = self.lock_conn()?;
        schema::load_fact_by_id(&conn, fact_id)?
            .ok_or_else(|| FactError::NotFound(fact_id.to_owned()))
    }

    /// Lists staged facts awaiting human or independent verification review.
    pub fn list_staged(&self, vaults: &[String], limit: usize) -> FactResult<Vec<FactRecord>> {
        let conn = self.lock_conn()?;
        query::list_staged_facts(&conn, vaults, limit)
    }

    /// Traverses the prerequisite / reachability / conflict graph from a fact ID or surface anchor.
    pub fn traverse_graph(
        &self,
        anchor: &str,
        vaults: &[String],
        depth: usize,
        relation_filter: &[RelationKind],
    ) -> FactResult<FactGraphResult> {
        let conn = self.lock_conn()?;
        graph::traverse_graph(&conn, anchor, vaults, depth, relation_filter)
    }

    /// Returns a compact cold-start catalog summary for KV-cache-safe `before_agent` injection.
    pub fn catalog_summary(
        &self,
        vaults: &[String],
        subject_hint: Option<&str>,
    ) -> FactResult<CatalogSummary> {
        let conn = self.lock_conn()?;
        query::catalog_summary(&conn, vaults, subject_hint)
    }

    /// Returns contributor outcome scorecards ranked by grounded utility.
    pub fn contributor_scorecard(&self) -> FactResult<Vec<ContributorStats>> {
        let conn = self.lock_conn()?;
        scorecard::list_contributor_stats(&conn)
    }

    /// Returns store-wide counts, versions, and breakdown metrics.
    pub fn stats(&self, vault_filter: Option<&str>) -> FactResult<FactStoreStats> {
        let conn = self.lock_conn()?;
        scorecard::store_stats(&conn, vault_filter)
    }

    /// Returns a bounded read-only UI snapshot (facts, edges, aliases, curations, scorecard, stats).
    pub fn ui_snapshot(&self, fact_limit: usize) -> FactResult<crate::dto::FactUiSnapshot> {
        let conn = self.lock_conn()?;
        query::ui_snapshot(&conn, fact_limit)
    }

    /// Rebuilds the derived Contentless FTS5 index losslessly from canonical `facts` rows.
    pub fn rebuild_fts(&self) -> FactResult<usize> {
        let mut conn = self.lock_conn()?;
        schema::rebuild_fts_from_facts(&mut conn)
    }

    /// Runs `VACUUM` safely (FTS5 keys off explicit `facts.seq`, never implicit rowid).
    pub fn vacuum(&self) -> FactResult<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }
}
