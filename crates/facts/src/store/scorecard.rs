//! Outcome-grounded contributor scorecard & store-wide health statistics.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};

use crate::dto::FactStoreStats;
use crate::error::FactResult;
use crate::model::{ContributorStats, OriginRef};

use super::schema::{DB_SCHEMA_VERSION, PACK_SCHEMA_VERSION};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StatBump {
    pub facts_created: i64,
    pub verified_count: i64,
    pub reproduced_count: i64,
    pub reuse_hits: i64,
    pub downstream_yield: i64,
    pub breakthroughs: i64,
    pub contradicted_rejects: i64,
    pub misdirection_events: i64,
}

pub(crate) fn bump_contributor_stat(
    conn: &Connection,
    origin: &OriginRef,
    bump: StatBump,
    now: &str,
) -> FactResult<()> {
    let key = origin.origin_key.trim();
    if key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO contributor_stats(
            origin_key, model, role, facts_created, verified_count, reproduced_count,
            reuse_hits, downstream_yield, breakthroughs, contradicted_rejects, misdirection_events,
            updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        ON CONFLICT(origin_key) DO UPDATE SET
            model = CASE WHEN excluded.model != '' THEN excluded.model ELSE contributor_stats.model END,
            role  = CASE WHEN excluded.role  != '' THEN excluded.role  ELSE contributor_stats.role  END,
            facts_created        = MAX(0, contributor_stats.facts_created        + excluded.facts_created),
            verified_count       = MAX(0, contributor_stats.verified_count       + excluded.verified_count),
            reproduced_count     = MAX(0, contributor_stats.reproduced_count     + excluded.reproduced_count),
            reuse_hits           = MAX(0, contributor_stats.reuse_hits           + excluded.reuse_hits),
            downstream_yield     = MAX(0, contributor_stats.downstream_yield     + excluded.downstream_yield),
            breakthroughs        = MAX(0, contributor_stats.breakthroughs        + excluded.breakthroughs),
            contradicted_rejects = MAX(0, contributor_stats.contradicted_rejects + excluded.contradicted_rejects),
            misdirection_events  = MAX(0, contributor_stats.misdirection_events  + excluded.misdirection_events),
            updated_at           = excluded.updated_at",
        params![
            key,
            origin.model.trim(),
            origin.role.trim(),
            bump.facts_created.max(0),
            bump.verified_count.max(0),
            bump.reproduced_count.max(0),
            bump.reuse_hits.max(0),
            bump.downstream_yield.max(0),
            bump.breakthroughs.max(0),
            bump.contradicted_rejects.max(0),
            bump.misdirection_events.max(0),
            now,
        ],
    )?;
    Ok(())
}

pub(crate) fn list_contributor_stats(conn: &Connection) -> FactResult<Vec<ContributorStats>> {
    let mut stmt = conn.prepare(
        "SELECT origin_key, model, role, facts_created, verified_count, reproduced_count,
                reuse_hits, downstream_yield, breakthroughs, contradicted_rejects,
                misdirection_events, updated_at
         FROM contributor_stats
         ORDER BY downstream_yield DESC, verified_count DESC, origin_key ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let created = r.get::<_, i64>(3)?.max(0) as u64;
        let verified = r.get::<_, i64>(4)?.max(0) as u64;
        let reproduced = r.get::<_, i64>(5)?.max(0) as u64;
        let reuse = r.get::<_, i64>(6)?.max(0) as u64;
        let yield_cnt = r.get::<_, i64>(7)?.max(0) as u64;
        let bt = r.get::<_, i64>(8)?.max(0) as u64;
        let rejects = r.get::<_, i64>(9)?.max(0) as u64;
        let mis = r.get::<_, i64>(10)?.max(0) as u64;

        let l1 = (created > 0).then(|| round3(verified.min(created) as f64 / created as f64));
        let l2_denom = created + 2 * rejects;
        let l2 = (l2_denom > 0).then(|| round3(created as f64 / l2_denom as f64));
        let l3 = (reuse > 0).then(|| {
            let raw = (yield_cnt as f64 + 1.5 * bt as f64 - 0.75 * mis as f64) / reuse as f64;
            round3(raw.clamp(-1.0, 2.0))
        });

        Ok(ContributorStats {
            origin_key: r.get(0)?,
            model: r.get(1)?,
            role: r.get(2)?,
            facts_created: created,
            verified_count: verified,
            reproduced_count: reproduced,
            reuse_hits: reuse,
            downstream_yield: yield_cnt,
            breakthroughs: bt,
            contradicted_rejects: rejects,
            misdirection_events: mis,
            l1_non_redundancy: l1,
            l2_grounding: l2,
            l3_outcome_lift: l3,
            updated_at: r.get(11)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn store_stats(
    conn: &Connection,
    vault_filter: Option<&str>,
) -> FactResult<FactStoreStats> {
    let db_schema_version = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'db_schema_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(DB_SCHEMA_VERSION);
    let pack_schema_version = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'pack_schema_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| PACK_SCHEMA_VERSION.to_owned());
    let ledger_version = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'ledger_version'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let mut stats = FactStoreStats {
        db_schema_version,
        pack_schema_version,
        ledger_version,
        ..Default::default()
    };

    let vf = vault_filter.map(str::trim).filter(|s| !s.is_empty());
    let mut stmt = if vf.is_some() {
        conn.prepare(
            "SELECT vault, kind, verification_status, lifecycle, dispute_state
             FROM facts WHERE vault = ?1",
        )?
    } else {
        conn.prepare(
            "SELECT vault, kind, verification_status, lifecycle, dispute_state FROM facts",
        )?
    };
    let mut rows = if let Some(v) = vf {
        stmt.query(params![v])?
    } else {
        stmt.query([])?
    };

    while let Some(row) = rows.next()? {
        let vault: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let status: String = row.get(2)?;
        let life: String = row.get(3)?;
        let dispute: String = row.get(4)?;
        stats.total_facts += 1;
        *stats.by_vault.entry(vault).or_insert(0) += 1;
        *stats.by_kind.entry(kind).or_insert(0) += 1;
        *stats.by_verification_status.entry(status).or_insert(0) += 1;
        *stats.by_lifecycle.entry(life).or_insert(0) += 1;
        if dispute == "contested" {
            stats.contested_count += 1;
        }
    }

    stats.total_evidence = count_table(conn, "evidence_refs", vf, Some("fact_id IN (SELECT id FROM facts WHERE vault = ?1)"))?;
    stats.total_edges = count_table(conn, "relation_edges", vf, Some("vault = ?1"))?;
    stats.total_aliases = count_table(conn, "entity_aliases", vf, Some("vault = ?1"))?;
    stats.total_curations = count_table(conn, "curation_log", vf, Some("vault = ?1"))?;

    // Keep map keys deterministically ordered (already BTreeMap).
    let _ = BTreeMap::<String, usize>::new();
    Ok(stats)
}

fn count_table(
    conn: &Connection,
    table: &str,
    vault_filter: Option<&str>,
    where_clause: Option<&str>,
) -> FactResult<usize> {
    let n: i64 = match (vault_filter, where_clause) {
        (Some(v), Some(wc)) => {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE {wc}");
            conn.query_row(&sql, params![v], |r| r.get(0))?
        }
        _ => {
            let sql = format!("SELECT COUNT(*) FROM {table}");
            conn.query_row(&sql, [], |r| r.get(0))?
        }
    };
    Ok(n.max(0) as usize)
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
