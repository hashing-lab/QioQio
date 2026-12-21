use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use rusqlite::{Connection, params, params_from_iter};

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetDetail, AssetKind, AssetLink, AssetMatrixMissingPair, AssetMatrixQuery,
    AssetMatrixResult, AssetMatrixRow, AssetMatrixSummary, AssetQuery, AssetRecord, AssetSearchHit,
    LinkState,
};

use super::schema::{
    ASSET_SELECT_COLS, load_asset_by_id, map_asset_row, map_link_row, sanitize_fts5_query,
};

pub(crate) fn get_asset(conn: &Connection, asset_id: &str) -> AssetResult<AssetRecord> {
    load_asset_by_id(conn, asset_id.trim())?
        .ok_or_else(|| AssetError::NotFound(asset_id.to_owned()))
}

pub(crate) fn get_asset_detail(
    conn: &Connection,
    store_root: Option<&Path>,
    asset_id: &str,
) -> AssetResult<AssetDetail> {
    let asset = get_asset(conn, asset_id)?;
    let resolved_local_path = store_root.and_then(|root| asset.resolved_local_path(root));

    let mut out_stmt = conn.prepare(
        "SELECT id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at
         FROM asset_links WHERE src_id = ?1 ORDER BY updated_at DESC, rel ASC",
    )?;
    let outbound_links = out_stmt
        .query_map(params![asset.id], map_link_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut in_stmt = conn.prepare(
        "SELECT id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at
         FROM asset_links WHERE dst_id = ?1 ORDER BY updated_at DESC, rel ASC",
    )?;
    let inbound_links = in_stmt
        .query_map(params![asset.id], map_link_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(AssetDetail {
        asset,
        outbound_links,
        inbound_links,
        resolved_local_path,
    })
}

pub(crate) fn list_assets(
    conn: &Connection,
    kind: Option<AssetKind>,
    status: Option<&str>,
    limit: usize,
) -> AssetResult<Vec<AssetRecord>> {
    let lim = normalize_limit(limit);
    let mut clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if let Some(k) = kind {
        clauses.push("kind = ?".to_owned());
        values.push(k.as_str().to_owned());
    }
    if let Some(st) = status.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("status = ?".to_owned());
        values.push(st.to_owned());
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {ASSET_SELECT_COLS} FROM assets {where_sql} ORDER BY updated_at DESC, seq DESC LIMIT {lim}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), map_asset_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub(crate) fn search_asset_hits(
    conn: &Connection,
    query: &AssetQuery,
) -> AssetResult<Vec<AssetSearchHit>> {
    let lim = normalize_limit(query.limit);
    let raw_q = query.query.trim();

    if raw_q.is_empty() {
        let candidates = load_filtered_assets(conn, query, lim)?;
        let hits: Vec<AssetSearchHit> = candidates
            .into_iter()
            .map(|asset| AssetSearchHit {
                asset,
                bm25_rank: None,
            })
            .collect();
        return Ok(hits);
    }

    let mut fts_ranks: HashMap<i64, f64> = HashMap::new();
    if let Some(fts_expr) = sanitize_fts5_query(raw_q) {
        let fts_sql = "
            SELECT rowid, bm25(assets_fts, 4.0, 2.5, 3.0, 1.5, 2.0) AS rank
            FROM assets_fts
            WHERE assets_fts MATCH ?1
            ORDER BY rank ASC
            LIMIT 500
        ";
        let mut stmt = conn.prepare(fts_sql)?;
        let rows = stmt.query_map(params![fts_expr], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
        })?;
        for row in rows {
            let (seq, rank) = row?;
            fts_ranks
                .entry(seq)
                .and_modify(|cur| {
                    if rank < *cur {
                        *cur = rank;
                    }
                })
                .or_insert(rank);
        }
    } else {
        // Query had only non-token punctuation; fall back to case-insensitive substring scan.
        let candidates = load_filtered_assets(conn, query, 500)?;
        let q_low = raw_q.to_ascii_lowercase();
        let hits = candidates
            .into_iter()
            .filter(|a| {
                matches_tags(&a.tags, &query.tags)
                    && (a.title.to_ascii_lowercase().contains(&q_low)
                        || a.summary.to_ascii_lowercase().contains(&q_low)
                        || a.inline_text
                            .as_deref()
                            .is_some_and(|t| t.to_ascii_lowercase().contains(&q_low)))
            })
            .take(lim)
            .map(|asset| AssetSearchHit {
                asset,
                bm25_rank: None,
            })
            .collect();
        return Ok(hits);
    }

    if fts_ranks.is_empty() {
        return Ok(Vec::new());
    }

    let mut hits = Vec::with_capacity(fts_ranks.len());
    for (seq, rank) in fts_ranks {
        let sql = format!("SELECT {ASSET_SELECT_COLS} FROM assets WHERE seq = ?1");
        if let Ok(asset) = conn.query_row(&sql, params![seq], map_asset_row) {
            if let Some(k) = query.kind
                && asset.kind != k
            {
                continue;
            }
            if let Some(st) = query.status.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && asset.status != st
            {
                continue;
            }
            if let Some(sens) = query.sensitivity
                && asset.sensitivity != sens
            {
                continue;
            }
            if !matches_tags(&asset.tags, &query.tags) {
                continue;
            }
            hits.push(AssetSearchHit {
                asset,
                bm25_rank: Some(rank),
            });
        }
    }

    hits.sort_by(|a, b| {
        let ra = a.bm25_rank.unwrap_or(0.0);
        let rb = b.bm25_rank.unwrap_or(0.0);
        ra.total_cmp(&rb)
            .then_with(|| b.asset.updated_at.cmp(&a.asset.updated_at))
            .then_with(|| a.asset.id.cmp(&b.asset.id))
    });
    hits.truncate(lim);
    Ok(hits)
}

pub(crate) fn list_links_for_asset(
    conn: &Connection,
    asset_id: &str,
) -> AssetResult<Vec<AssetLink>> {
    let asset = get_asset(conn, asset_id)?;
    let mut stmt = conn.prepare(
        "SELECT id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at
         FROM asset_links
         WHERE src_id = ?1 OR dst_id = ?1
         ORDER BY updated_at DESC, rel ASC",
    )?;
    let rows = stmt.query_map(params![asset.id], map_link_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub(crate) fn query_matrix(
    conn: &Connection,
    query: &AssetMatrixQuery,
) -> AssetResult<AssetMatrixResult> {
    let mut clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if let Some(sk) = query.src_kind {
        clauses.push("src.kind = ?".to_owned());
        values.push(sk.as_str().to_owned());
    }
    if let Some(dk) = query.dst_kind {
        clauses.push("dst.kind = ?".to_owned());
        values.push(dk.as_str().to_owned());
    }
    if let Some(rel) = query.rel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("l.rel = ?".to_owned());
        values.push(rel.to_owned());
    }
    if let Some(state) = query.state {
        clauses.push("l.state = ?".to_owned());
        values.push(state.as_str().to_owned());
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };

    let sql = format!(
        "SELECT l.src_id, src.title, src.kind, l.rel, l.dst_id, dst.title, dst.kind,
                l.state, l.evidence_asset_id, l.note, l.updated_at
         FROM asset_links l
         JOIN assets src ON l.src_id = src.id
         JOIN assets dst ON l.dst_id = dst.id
         {where_sql}
         ORDER BY src.title ASC, l.rel ASC, dst.title ASC"
    );

    let mut stmt = conn.prepare(&sql)?;
    let row_iter = stmt.query_map(params_from_iter(values.iter()), |r| {
        let src_kind_raw: String = r.get(2)?;
        let dst_kind_raw: String = r.get(6)?;
        let state_raw: String = r.get(7)?;
        let src_kind = AssetKind::parse_strict(&src_kind_raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let dst_kind = AssetKind::parse_strict(&dst_kind_raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let state = LinkState::parse_strict(&state_raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
        })?;
        Ok(AssetMatrixRow {
            src_id: r.get(0)?,
            src_title: r.get(1)?,
            src_kind,
            rel: r.get(3)?,
            dst_id: r.get(4)?,
            dst_title: r.get(5)?,
            dst_kind,
            state,
            evidence_asset_id: r.get(8)?,
            note: r.get(9)?,
            updated_at: r.get(10)?,
        })
    })?;

    let mut rows = Vec::new();
    let mut summary = AssetMatrixSummary::default();
    for item in row_iter {
        let row = item?;
        summary.total_links += 1;
        match row.state {
            LinkState::Discovered => summary.discovered += 1,
            LinkState::Untested => summary.untested += 1,
            LinkState::Verified => summary.verified += 1,
            LinkState::Failed => summary.failed += 1,
            LinkState::Obsolete => summary.obsolete += 1,
        }
        rows.push(row);
    }

    let missing_pairs = if query.include_unlinked_pairs {
        compute_missing_pairs(conn, query)?
    } else {
        Vec::new()
    };

    Ok(AssetMatrixResult {
        rows,
        summary,
        missing_pairs,
    })
}

fn compute_missing_pairs(
    conn: &Connection,
    query: &AssetMatrixQuery,
) -> AssetResult<Vec<AssetMatrixMissingPair>> {
    let src_candidates = load_matrix_candidates(conn, query.src_kind)?;
    let dst_candidates = load_matrix_candidates(conn, query.dst_kind)?;
    if src_candidates.is_empty() || dst_candidates.is_empty() {
        return Ok(Vec::new());
    }

    let rel_filter = query.rel.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut linked_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    if let Some(rel) = rel_filter {
        let mut stmt = conn.prepare("SELECT src_id, dst_id FROM asset_links WHERE rel = ?1")?;
        let rows = stmt.query_map(params![rel], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in rows {
            linked_pairs.insert(r?);
        }
    } else {
        let mut stmt = conn.prepare("SELECT DISTINCT src_id, dst_id FROM asset_links")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in rows {
            linked_pairs.insert(r?);
        }
    }

    let rel_label = rel_filter.unwrap_or("").to_owned();
    let mut missing = Vec::new();
    for (src_id, src_title, src_kind) in &src_candidates {
        for (dst_id, dst_title, dst_kind) in &dst_candidates {
            if src_id == dst_id {
                continue;
            }
            if !linked_pairs.contains(&(src_id.clone(), dst_id.clone())) {
                missing.push(AssetMatrixMissingPair {
                    src_id: src_id.clone(),
                    src_title: src_title.clone(),
                    src_kind: *src_kind,
                    rel: rel_label.clone(),
                    dst_id: dst_id.clone(),
                    dst_title: dst_title.clone(),
                    dst_kind: *dst_kind,
                });
            }
        }
    }
    Ok(missing)
}

fn load_matrix_candidates(
    conn: &Connection,
    kind: Option<AssetKind>,
) -> AssetResult<Vec<(String, String, AssetKind)>> {
    let mut out = Vec::new();
    if let Some(k) = kind {
        let mut stmt = conn.prepare(
            "SELECT id, title, kind FROM assets WHERE kind = ?1 ORDER BY title ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![k.as_str()], |r| {
            let kind_raw: String = r.get(2)?;
            let parsed = AssetKind::parse_strict(&kind_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
            })?;
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, parsed))
        })?;
        for r in rows {
            out.push(r?);
        }
    } else {
        let mut stmt =
            conn.prepare("SELECT id, title, kind FROM assets ORDER BY title ASC, id ASC")?;
        let rows = stmt.query_map([], |r| {
            let kind_raw: String = r.get(2)?;
            let parsed = AssetKind::parse_strict(&kind_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
            })?;
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, parsed))
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    Ok(out)
}

fn load_filtered_assets(
    conn: &Connection,
    query: &AssetQuery,
    limit: usize,
) -> AssetResult<Vec<AssetRecord>> {
    let mut clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if let Some(k) = query.kind {
        clauses.push("kind = ?".to_owned());
        values.push(k.as_str().to_owned());
    }
    if let Some(st) = query.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("status = ?".to_owned());
        values.push(st.to_owned());
    }
    if let Some(sens) = query.sensitivity {
        clauses.push("sensitivity = ?".to_owned());
        values.push(sens.as_str().to_owned());
    }
    for req_tag in &query.tags {
        let trimmed = req_tag.trim();
        if !trimmed.is_empty() {
            clauses.push(
                "EXISTS (SELECT 1 FROM json_each(tags_json) WHERE lower(CAST(value AS TEXT)) = lower(?))"
                    .to_owned(),
            );
            values.push(trimmed.to_owned());
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {ASSET_SELECT_COLS} FROM assets {where_sql} ORDER BY updated_at DESC, seq DESC LIMIT {limit}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), map_asset_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn matches_tags(asset_tags: &[String], required_tags: &[String]) -> bool {
    if required_tags.is_empty() {
        return true;
    }
    required_tags.iter().all(|req| {
        let req_trim = req.trim();
        req_trim.is_empty()
            || asset_tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case(req_trim))
    })
}

fn normalize_limit(limit: usize) -> usize {
    if limit == 0 {
        20
    } else {
        limit.min(500)
    }
}
