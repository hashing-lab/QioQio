//! SQLite WAL DDL v1, migration framework, Contentless FTS5 maintenance, and row mappers.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;

use crate::error::{FactError, FactResult};
use crate::model::{
    AnalysisAspect, ClosureProofKind, CurationEvent, CurationKind, DisputeState, EdgeFidelity,
    EdgeStatus, EntityAlias, EntityMutability, EvidenceKind, EvidenceRef, EvidenceRelation,
    FactKind, FactRecord, LifecycleState, NodeKind, OriginRef, RelationEdge, RelationKind,
    ScopeSpec, Testability, VerificationStatus, Visibility,
};
use crate::surface::normalize_for_fts;

/// Current local SQLite physical schema version (decoupled from pack interchange version).
pub const DB_SCHEMA_VERSION: u32 = 1;
/// Current OpenFact Pack interchange format version (`major.minor`).
pub const PACK_SCHEMA_VERSION: &str = "1.0";

const DDL_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS facts (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT,
    id                  TEXT NOT NULL UNIQUE,
    vault               TEXT NOT NULL DEFAULT 'global',
    visibility          TEXT NOT NULL DEFAULT 'private',
    kind                TEXT NOT NULL,
    title               TEXT NOT NULL,
    claim               TEXT NOT NULL,
    excerpt             TEXT,
    surface             TEXT NOT NULL DEFAULT '',
    surface_root        TEXT NOT NULL DEFAULT '',
    dimension           TEXT NOT NULL DEFAULT 'structure_and_surface',
    sub_anchors_json    TEXT NOT NULL DEFAULT '[]',
    scope_subject       TEXT NOT NULL DEFAULT '',
    scope_component     TEXT NOT NULL DEFAULT '',
    scope_version_range TEXT NOT NULL DEFAULT '',
    scope_environment   TEXT NOT NULL DEFAULT '',
    scope_json          TEXT NOT NULL DEFAULT '{}',
    testability         TEXT NOT NULL DEFAULT 'testable_now',
    verification_status TEXT NOT NULL DEFAULT 'hypothesis',
    dispute_state       TEXT NOT NULL DEFAULT 'none',
    lifecycle           TEXT NOT NULL DEFAULT 'active',
    closure_proof       TEXT,
    tested_scope        TEXT,
    untested_gap        TEXT,
    wait_condition      TEXT,
    merged_into         TEXT REFERENCES facts(id),
    skill_refs_json     TEXT NOT NULL DEFAULT '[]',
    tags_json           TEXT NOT NULL DEFAULT '[]',
    origin_key          TEXT NOT NULL,
    origin_json         TEXT NOT NULL,
    source_bundle_id    TEXT,
    revision            INTEGER NOT NULL DEFAULT 1,
    content_sha256      TEXT NOT NULL,
    reuse_count         INTEGER NOT NULL DEFAULT 0,
    positive_yield_cnt  INTEGER NOT NULL DEFAULT 0,
    misdirection_cnt    INTEGER NOT NULL DEFAULT 0,
    last_used_at        TEXT,
    ext_json            TEXT NOT NULL DEFAULT '{}',
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_facts_vault_vis   ON facts(vault, visibility, lifecycle);
CREATE INDEX IF NOT EXISTS idx_facts_surface     ON facts(surface_root, surface, dimension);
CREATE INDEX IF NOT EXISTS idx_facts_scope       ON facts(scope_subject, scope_component);
CREATE INDEX IF NOT EXISTS idx_facts_status_kind ON facts(kind, verification_status, dispute_state);
CREATE INDEX IF NOT EXISTS idx_facts_updated     ON facts(updated_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts USING fts5(
    title,
    claim,
    surface,
    sub_anchors,
    scope_text,
    tags,
    excerpt,
    tested_scope,
    untested_gap,
    content='',
    contentless_delete=1,
    tokenize = 'unicode61 tokenchars ''_:/.-@'''
);

CREATE TABLE IF NOT EXISTS evidence_refs (
    id                   TEXT PRIMARY KEY,
    fact_id              TEXT NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    relation             TEXT NOT NULL DEFAULT 'supports',
    evidence_kind        TEXT NOT NULL,
    locator              TEXT NOT NULL,
    content_sha256       TEXT,
    summary              TEXT NOT NULL,
    upstream_lineage_key TEXT NOT NULL,
    origin_key           TEXT NOT NULL,
    origin_json          TEXT NOT NULL,
    retired              INTEGER NOT NULL DEFAULT 0,
    ext_json             TEXT NOT NULL DEFAULT '{}',
    recorded_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_evidence_fact ON evidence_refs(fact_id, relation, retired);

CREATE TABLE IF NOT EXISTS relation_edges (
    id                   TEXT PRIMARY KEY,
    vault                TEXT NOT NULL,
    from_kind            TEXT NOT NULL DEFAULT 'fact',
    from_id              TEXT NOT NULL,
    to_kind              TEXT NOT NULL DEFAULT 'fact',
    to_id                TEXT NOT NULL,
    relation_kind        TEXT NOT NULL,
    fidelity             TEXT NOT NULL DEFAULT 'direct',
    group_key            TEXT,
    evidence_id          TEXT REFERENCES evidence_refs(id),
    constraint_keys_json TEXT NOT NULL DEFAULT '[]',
    status               TEXT NOT NULL DEFAULT 'active',
    note                 TEXT NOT NULL DEFAULT '',
    properties_json      TEXT NOT NULL DEFAULT '{}',
    origin_key           TEXT NOT NULL,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_edges_from  ON relation_edges(from_id, status);
CREATE INDEX IF NOT EXISTS idx_edges_to    ON relation_edges(to_id, status);
CREATE INDEX IF NOT EXISTS idx_edges_group ON relation_edges(to_id, group_key) WHERE group_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS entity_aliases (
    id                TEXT PRIMARY KEY,
    vault             TEXT NOT NULL,
    supersedes_prefix TEXT NOT NULL,
    active_prefix     TEXT NOT NULL,
    entity_kind       TEXT NOT NULL DEFAULT 'component',
    mutability        TEXT NOT NULL DEFAULT 'stable',
    fingerprint_json  TEXT NOT NULL DEFAULT '{}',
    reason            TEXT NOT NULL DEFAULT '',
    ledger_version    INTEGER NOT NULL DEFAULT 0,
    ext_json          TEXT NOT NULL DEFAULT '{}',
    updated_at        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_aliases_vault ON entity_aliases(vault, supersedes_prefix, active_prefix);

CREATE TABLE IF NOT EXISTS curation_log (
    id          TEXT PRIMARY KEY,
    vault       TEXT NOT NULL,
    fact_id     TEXT,
    kind        TEXT NOT NULL,
    from_rev    INTEGER,
    to_rev      INTEGER,
    actor       TEXT NOT NULL,
    reason      TEXT NOT NULL,
    diff_json   TEXT NOT NULL DEFAULT '{}',
    recorded_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_curation_fact ON curation_log(fact_id, recorded_at DESC);
CREATE INDEX IF NOT EXISTS idx_curation_time ON curation_log(recorded_at DESC);

CREATE TABLE IF NOT EXISTS contributor_stats (
    origin_key           TEXT PRIMARY KEY,
    model                TEXT NOT NULL DEFAULT '',
    role                 TEXT NOT NULL DEFAULT '',
    facts_created        INTEGER NOT NULL DEFAULT 0,
    verified_count       INTEGER NOT NULL DEFAULT 0,
    reproduced_count     INTEGER NOT NULL DEFAULT 0,
    reuse_hits           INTEGER NOT NULL DEFAULT 0,
    downstream_yield     INTEGER NOT NULL DEFAULT 0,
    breakthroughs        INTEGER NOT NULL DEFAULT 0,
    contradicted_rejects INTEGER NOT NULL DEFAULT 0,
    misdirection_events  INTEGER NOT NULL DEFAULT 0,
    updated_at           TEXT NOT NULL
);
"#;

pub(crate) fn init_and_migrate(conn: &Connection, db_path: Option<&Path>) -> FactResult<()> {
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )?;

    let has_meta: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_meta')",
        [],
        |r| r.get(0),
    )?;

    if !has_meta {
        conn.execute_batch(DDL_V1)?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('db_schema_version', ?1)",
            params![DB_SCHEMA_VERSION.to_string()],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('pack_schema_version', ?1)",
            params![PACK_SCHEMA_VERSION],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_meta(key, value) VALUES ('ledger_version', '0')",
            [],
        )?;
        return Ok(());
    }

    let current_ver: u32 = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'db_schema_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    if current_ver > DB_SCHEMA_VERSION {
        return Err(FactError::Storage(format!(
            "database schema version {} is newer than supported version {}; upgrade qioqio-facts",
            current_ver, DB_SCHEMA_VERSION
        )));
    }

    if current_ver < DB_SCHEMA_VERSION {
        if let Some(path) = db_path
            && path.exists()
        {
            let bak = path.with_extension(format!("db.bak-v{current_ver}"));
            if !bak.exists() {
                let _ = std::fs::copy(path, &bak);
            }
        }
        conn.execute_batch(DDL_V1)?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('db_schema_version', ?1)",
            params![DB_SCHEMA_VERSION.to_string()],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('pack_schema_version', ?1)",
            params![PACK_SCHEMA_VERSION],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_meta(key, value) VALUES ('ledger_version', '0')",
            [],
        )?;
    }

    Ok(())
}

/// Inserts or replaces a fact's normalized tokens inside Contentless FTS5 (`rowid = fact.seq`).
pub(crate) fn upsert_fts_row(conn: &Connection, fact: &FactRecord) -> FactResult<()> {
    conn.execute("DELETE FROM facts_fts WHERE rowid = ?1", params![fact.seq])?;
    let sub_anchors_raw = fact.sub_anchors.join(" ");
    let mut scope_parts = vec![
        fact.scope.subject.as_str(),
        fact.scope.component.as_str(),
        fact.scope.version_range.as_str(),
        fact.scope.environment.as_str(),
    ];
    let preconds_joined = fact.scope.preconditions.join(" ");
    scope_parts.push(&preconds_joined);
    let attrs_joined = fact
        .scope
        .attributes
        .iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join(" ");
    scope_parts.push(&attrs_joined);
    let scope_text = scope_parts.join(" ");
    let tags_raw = fact.tags.join(" ");

    conn.execute(
        "INSERT INTO facts_fts(
            rowid, title, claim, surface, sub_anchors, scope_text, tags, excerpt, tested_scope, untested_gap
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            fact.seq,
            normalize_for_fts(&fact.title),
            normalize_for_fts(&fact.claim),
            normalize_for_fts(&fact.surface),
            normalize_for_fts(&sub_anchors_raw),
            normalize_for_fts(&scope_text),
            normalize_for_fts(&tags_raw),
            normalize_for_fts(fact.excerpt.as_deref().unwrap_or("")),
            normalize_for_fts(fact.tested_scope.as_deref().unwrap_or("")),
            normalize_for_fts(fact.untested_gap.as_deref().unwrap_or("")),
        ],
    )?;
    Ok(())
}

/// Rebuilds the entire Contentless FTS5 index losslessly from canonical `facts` rows.
pub(crate) fn rebuild_fts_from_facts(conn: &mut Connection) -> FactResult<usize> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS facts_fts;
         CREATE VIRTUAL TABLE facts_fts USING fts5(
            title, claim, surface, sub_anchors, scope_text, tags, excerpt, tested_scope, untested_gap,
            content='',
            contentless_delete=1,
            tokenize = 'unicode61 tokenchars ''_:/.-@'''
         );",
    )?;
    let facts = load_all_facts(&tx)?;
    for fact in &facts {
        upsert_fts_row(&tx, fact)?;
    }
    tx.commit()?;
    Ok(facts.len())
}

pub(crate) const FACT_SELECT_COLS: &str = "
    seq, id, vault, visibility, kind, title, claim, excerpt,
    surface, surface_root, dimension, sub_anchors_json,
    scope_subject, scope_component, scope_version_range, scope_environment, scope_json,
    testability, verification_status, dispute_state, lifecycle,
    closure_proof, tested_scope, untested_gap, wait_condition, merged_into,
    skill_refs_json, tags_json, origin_key, origin_json, source_bundle_id,
    revision, content_sha256, reuse_count, positive_yield_cnt, misdirection_cnt,
    last_used_at, ext_json, created_at, updated_at
";

pub(crate) fn map_fact_row(row: &Row<'_>) -> rusqlite::Result<FactRecord> {
    let sub_anchors_json: String = row.get(11)?;
    let scope_json: String = row.get(16)?;
    let mut scope: ScopeSpec = serde_json::from_str(&scope_json).unwrap_or_default();
    if scope.subject.is_empty() {
        scope.subject = row.get(12)?;
    }
    if scope.component.is_empty() {
        scope.component = row.get(13)?;
    }
    if scope.version_range.is_empty() {
        scope.version_range = row.get(14)?;
    }
    if scope.environment.is_empty() {
        scope.environment = row.get(15)?;
    }

    let skill_refs_json: String = row.get(26)?;
    let tags_json: String = row.get(27)?;
    let origin_key: String = row.get(28)?;
    let origin_json: String = row.get(29)?;
    let mut origin: OriginRef = serde_json::from_str(&origin_json).unwrap_or_default();
    if origin.origin_key.is_empty() {
        origin.origin_key = origin_key;
    }
    let ext_json: String = row.get(37)?;

    Ok(FactRecord {
        seq: row.get(0)?,
        id: row.get(1)?,
        vault: row.get(2)?,
        visibility: Visibility::parse_str(&row.get::<_, String>(3)?),
        kind: FactKind::parse_open(&row.get::<_, String>(4)?),
        title: row.get(5)?,
        claim: row.get(6)?,
        excerpt: row.get(7)?,
        surface: row.get(8)?,
        surface_root: row.get(9)?,
        dimension: AnalysisAspect::parse_str(&row.get::<_, String>(10)?),
        sub_anchors: serde_json::from_str(&sub_anchors_json).unwrap_or_default(),
        scope,
        testability: Testability::parse_str(&row.get::<_, String>(17)?),
        verification_status: VerificationStatus::parse_str(&row.get::<_, String>(18)?),
        dispute_state: DisputeState::parse_str(&row.get::<_, String>(19)?),
        lifecycle: LifecycleState::parse_str(&row.get::<_, String>(20)?),
        closure_proof: row
            .get::<_, Option<String>>(21)?
            .map(|s| ClosureProofKind::parse_str(&s)),
        tested_scope: row.get(22)?,
        untested_gap: row.get(23)?,
        wait_condition: row.get(24)?,
        merged_into: row.get(25)?,
        skill_refs: serde_json::from_str(&skill_refs_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        origin,
        source_bundle_id: row.get(30)?,
        revision: row.get::<_, i64>(31)?.max(1) as u64,
        content_sha256: row.get(32)?,
        reuse_count: row.get::<_, i64>(33)?.max(0) as u64,
        positive_yield_cnt: row.get::<_, i64>(34)?.max(0) as u64,
        misdirection_cnt: row.get::<_, i64>(35)?.max(0) as u64,
        last_used_at: row.get(36)?,
        ext: serde_json::from_str::<BTreeMap<String, Value>>(&ext_json).unwrap_or_default(),
        created_at: row.get(38)?,
        updated_at: row.get(39)?,
    })
}

pub(crate) fn load_fact_by_id(conn: &Connection, id: &str) -> FactResult<Option<FactRecord>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {FACT_SELECT_COLS} FROM facts WHERE id = ?1");
    if let Some(rec) = conn.query_row(&sql, params![trimmed], map_fact_row).optional()? {
        return Ok(Some(rec));
    }
    // Support unambiguous short-ID prefix lookup (e.g. 8-char compact display prefixes like
    // `60550c33` emitted by M15 recall) without ever matching LIKE wildcards or guessing on
    // collisions.
    if (6..36).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        let prefix_sql = format!("SELECT {FACT_SELECT_COLS} FROM facts WHERE id LIKE ?1 LIMIT 2");
        let pattern = format!("{trimmed}%");
        let mut stmt = conn.prepare(&prefix_sql)?;
        let mut matches = stmt
            .query_map(params![pattern], map_fact_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(matches.remove(0))),
            _ => Err(crate::FactError::Validation(format!(
                "ambiguous fact_id prefix '{trimmed}': matches multiple facts; pass a longer prefix or full UUID"
            ))),
        };
    }
    Ok(None)
}

pub(crate) fn load_all_facts(conn: &Connection) -> FactResult<Vec<FactRecord>> {
    let sql = format!("SELECT {FACT_SELECT_COLS} FROM facts ORDER BY id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_fact_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub(crate) fn load_evidence_for_fact(
    conn: &Connection,
    fact_id: &str,
) -> FactResult<Vec<EvidenceRef>> {
    let mut stmt = conn.prepare(
        "SELECT id, fact_id, relation, evidence_kind, locator, content_sha256, summary,
                upstream_lineage_key, origin_key, origin_json, retired, ext_json, recorded_at
         FROM evidence_refs WHERE fact_id = ?1 ORDER BY recorded_at ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![fact_id], map_evidence_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub(crate) fn map_evidence_row(row: &Row<'_>) -> rusqlite::Result<EvidenceRef> {
    let origin_key: String = row.get(8)?;
    let origin_json: String = row.get(9)?;
    let mut origin: OriginRef = serde_json::from_str(&origin_json).unwrap_or_default();
    if origin.origin_key.is_empty() {
        origin.origin_key = origin_key;
    }
    let ext_json: String = row.get(11)?;
    Ok(EvidenceRef {
        id: row.get(0)?,
        fact_id: row.get(1)?,
        relation: EvidenceRelation::parse_str(&row.get::<_, String>(2)?),
        evidence_kind: EvidenceKind::parse_open(&row.get::<_, String>(3)?),
        locator: row.get(4)?,
        content_sha256: row.get(5)?,
        summary: row.get(6)?,
        upstream_lineage_key: row.get(7)?,
        origin,
        retired: row.get::<_, i64>(10)? != 0,
        ext: serde_json::from_str(&ext_json).unwrap_or_default(),
        recorded_at: row.get(12)?,
    })
}

pub(crate) fn map_edge_row(row: &Row<'_>) -> rusqlite::Result<RelationEdge> {
    let cons_json: String = row.get(10)?;
    let props_json: String = row.get(13)?;
    Ok(RelationEdge {
        id: row.get(0)?,
        vault: row.get(1)?,
        from_kind: NodeKind::parse_str(&row.get::<_, String>(2)?),
        from_id: row.get(3)?,
        to_kind: NodeKind::parse_str(&row.get::<_, String>(4)?),
        to_id: row.get(5)?,
        relation_kind: RelationKind::parse_open(&row.get::<_, String>(6)?),
        fidelity: EdgeFidelity::parse_str(&row.get::<_, String>(7)?),
        group_key: row.get(8)?,
        evidence_id: row.get(9)?,
        constraint_keys: serde_json::from_str(&cons_json).unwrap_or_default(),
        status: EdgeStatus::parse_str(&row.get::<_, String>(11)?),
        note: row.get(12)?,
        properties: serde_json::from_str(&props_json).unwrap_or_default(),
        origin_key: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

pub(crate) fn map_alias_row(row: &Row<'_>) -> rusqlite::Result<EntityAlias> {
    let fp_json: String = row.get(6)?;
    let ext_json: String = row.get(9)?;
    Ok(EntityAlias {
        id: row.get(0)?,
        vault: row.get(1)?,
        supersedes_prefix: row.get(2)?,
        active_prefix: row.get(3)?,
        entity_kind: row.get(4)?,
        mutability: EntityMutability::parse_str(&row.get::<_, String>(5)?),
        fingerprint: serde_json::from_str(&fp_json).unwrap_or_default(),
        reason: row.get(7)?,
        ledger_version: row.get::<_, i64>(8)?.max(0) as u64,
        ext: serde_json::from_str(&ext_json).unwrap_or_default(),
        updated_at: row.get(10)?,
    })
}

pub(crate) fn map_curation_row(row: &Row<'_>) -> rusqlite::Result<CurationEvent> {
    let diff_json: String = row.get(8)?;
    Ok(CurationEvent {
        id: row.get(0)?,
        vault: row.get(1)?,
        fact_id: row.get(2)?,
        kind: CurationKind::parse_open(&row.get::<_, String>(3)?),
        from_rev: row.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
        to_rev: row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
        actor: row.get(6)?,
        reason: row.get(7)?,
        diff: serde_json::from_str(&diff_json).unwrap_or(Value::Object(Default::default())),
        recorded_at: row.get(9)?,
    })
}
