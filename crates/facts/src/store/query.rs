//! 4-layer hybrid query engine (SQL facets + alias/surface expansion + Contentless FTS5 BM25
//! + explainable ScoreBreakdown) with strict 4-state QueryStatus and column separation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, params, params_from_iter};

use crate::dto::{
    CatalogSummary, FactDetail, FactQuery, FactSearchHit, FactSearchResponse, QueryStatus,
};
use crate::epistemic::count_independent_lineages;
use crate::error::{FactError, FactResult};
use crate::model::{
    DisputeState, EntityAlias, FactKind, FactRecord, LifecycleState, VerificationStatus,
};
use crate::scoring::{SearchReranker, compute_score_breakdown};
use crate::surface::{extract_query_plain_terms, sanitize_fts5_or_query, sanitize_fts5_query};

use super::schema::{
    FACT_SELECT_COLS, load_evidence_for_fact, load_fact_by_id, map_alias_row, map_curation_row,
    map_edge_row, map_fact_row,
};

const NEGATIVE_GUARDRAIL: &str = "NON-AUTHORITY: Bounded historical negative finding. Never auto-stop investigation or assume global absence; inspect tested_scope and untested_gap.";

pub(crate) fn search_facts(
    conn: &Connection,
    query: &FactQuery,
    reranker: &dyn SearchReranker,
) -> FactResult<FactSearchResponse> {
    let limit = if query.limit == 0 {
        20
    } else {
        query.limit.min(200)
    };
    let searched_vaults = resolve_searched_vaults(conn, &query.vaults)?;

    // Layer 2: expand aliases matching the query string or surface_prefix.
    let aliases = load_aliases_for_vaults(conn, &searched_vaults)?;
    let (expanded_terms, alias_targets) = expand_alias_terms(&aliases, query);

    // Layer 3: Contentless FTS5 weighted BM25 lookup.
    // Run relaxed OR BM25 directly so multi-word queries never collapse to 0 hits on a single
    // unindexed word, while tracking strict all-term AND rowids so exact matches always rank first.
    let mut fts_scores: HashMap<i64, f64> = HashMap::new();
    let mut exact_and_rowids: HashSet<i64> = HashSet::new();
    let mut fts_partial_note: Option<String> = None;

    let mut query_variants = Vec::new();
    if !query.query.trim().is_empty() {
        query_variants.push(query.query.trim().to_owned());
    }
    for term in &expanded_terms {
        if !query_variants.iter().any(|v| v.eq_ignore_ascii_case(term)) {
            query_variants.push(term.clone());
        }
    }

    // Column weights: title(4.0), claim(2.0), surface(4.5), sub_anchors(4.0), scope(3.0),
    // tags(2.5), excerpt(0.8), tested_scope(1.2), untested_gap(1.2)
    const FTS_BM25_SQL: &str = "
        SELECT rowid, bm25(facts_fts, 4.0, 2.0, 4.5, 4.0, 3.0, 2.5, 0.8, 1.2, 1.2) AS rank
        FROM facts_fts
        WHERE facts_fts MATCH ?1
        ORDER BY rank ASC
        LIMIT 250
    ";

    for qv in &query_variants {
        let Some(or_expr) = sanitize_fts5_or_query(qv) else {
            continue;
        };
        let plain_terms = extract_query_plain_terms(qv);
        match conn.prepare(FTS_BM25_SQL) {
            Ok(mut stmt) => {
                // Pass 1: Relaxed OR BM25 retrieval.
                match stmt.query_map(params![or_expr], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
                }) {
                    Ok(iter) => {
                        for item in iter.flatten() {
                            if plain_terms.len() <= 1 {
                                exact_and_rowids.insert(item.0);
                            }
                            fts_scores
                                .entry(item.0)
                                .and_modify(|cur| {
                                    if item.1 < *cur {
                                        *cur = item.1;
                                    }
                                })
                                .or_insert(item.1);
                        }
                    }
                    Err(e) => {
                        fts_partial_note = Some(format!(
                            "FTS5 query fallback activated ({e}); returned facet matches only"
                        ));
                    }
                }
                // Pass 2: Strict AND pass for multi-term queries to flag & boost full-coverage hits.
                if plain_terms.len() >= 2
                    && let Some(and_expr) = sanitize_fts5_query(qv)
                    && let Ok(iter) = stmt.query_map(params![and_expr], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
                    })
                {
                    for (rowid, rank) in iter.flatten() {
                        exact_and_rowids.insert(rowid);
                        let boosted = rank * 1.25;
                        fts_scores
                            .entry(rowid)
                            .and_modify(|cur| {
                                if boosted < *cur {
                                    *cur = boosted;
                                }
                            })
                            .or_insert(boosted);
                    }
                }
            }
            Err(e) => {
                fts_partial_note = Some(format!(
                    "FTS5 index unavailable ({e}); returned facet matches only"
                ));
            }
        }
    }

    // Layer 1: SQL structured facet filter over canonical `facts` table.
    let candidates = load_filtered_candidates(conn, query, &searched_vaults, &fts_scores, &alias_targets)?;
    let primary_terms = extract_query_plain_terms(&query.query);

    // Build explainable hits with term-coverage tracking for multi-word queries.
    let mut scored_hits: Vec<(FactSearchHit, usize, bool, bool)> = Vec::with_capacity(candidates.len());
    for fact in candidates {
        let raw_bm25 = fts_scores.get(&fact.seq).copied();
        let is_exact_and = exact_and_rowids.contains(&fact.seq);
        let alias_matched = alias_targets
            .iter()
            .any(|p| fact.surface.to_ascii_lowercase().starts_with(&p.to_ascii_lowercase()));

        // If the caller supplied a non-empty text query and neither FTS5 nor surface/alias/anchor
        // matched, skip unrelated rows.
        if !query.query.trim().is_empty() && raw_bm25.is_none() && !alias_matched {
            let q_low = query.query.trim().to_ascii_lowercase();
            let direct_hit = fact.surface.to_ascii_lowercase().contains(&q_low)
                || fact.title.to_ascii_lowercase().contains(&q_low)
                || fact
                    .sub_anchors
                    .iter()
                    .any(|a| a.to_ascii_lowercase().contains(&q_low));
            if !direct_hit {
                continue;
            }
        }

        let matched_terms = if primary_terms.len() >= 2 {
            count_matched_query_terms(&fact, &primary_terms)
        } else {
            primary_terms.len()
        };

        let evidence = load_evidence_for_fact(conn, &fact.id)?;
        let evidence_count = evidence.iter().filter(|e| !e.retired).count();
        let independent_lineages = count_independent_lineages(&evidence);
        let related_edges_preview = load_edge_previews(conn, &fact.id, 4)?;
        let (mut score_breakdown, scope_warning) =
            compute_score_breakdown(&fact, query, raw_bm25, alias_matched);
        if primary_terms.len() >= 2 && !is_exact_and {
            let coverage = (matched_terms as f64 / primary_terms.len() as f64).clamp(0.0, 1.0);
            apply_partial_coverage_scaling(&mut score_breakdown, coverage);
        }
        let guardrail = (fact.kind == FactKind::NegativeFinding).then(|| NEGATIVE_GUARDRAIL.to_owned());

        scored_hits.push((
            FactSearchHit {
                fact,
                evidence_count,
                independent_lineages,
                scope_warning,
                related_edges_preview,
                score_breakdown,
                guardrail,
            },
            matched_terms,
            is_exact_and,
            alias_matched,
        ));
    }

    // For long multi-word queries (>=3 terms), if at least one candidate matches >=2 terms,
    // prune incidental 1-term-only partial matches so noisy single-word hits don't clutter results.
    let has_multi_term_hit = primary_terms.len() >= 3
        && scored_hits
            .iter()
            .any(|(_, matched, is_exact, _)| *is_exact || *matched >= 2);
    let mut hits: Vec<FactSearchHit> = scored_hits
        .into_iter()
        .filter(|(_, matched, is_exact, alias_hit)| {
            !has_multi_term_hit || *is_exact || *alias_hit || *matched >= 2
        })
        .map(|(hit, _, _, _)| hit)
        .collect();

    hits.sort_by(|a, b| {
        b.score_breakdown
            .final_score
            .total_cmp(&a.score_breakdown.final_score)
            .then_with(|| b.fact.updated_at.cmp(&a.fact.updated_at))
            .then_with(|| a.fact.id.cmp(&b.fact.id))
    });
    reranker.rerank(query, &mut hits);
    hits.truncate(limit);

    let total_matched = hits.len();
    let mut verified_and_active = Vec::new();
    let mut hypotheses = Vec::new();
    let mut bounded_negative_findings = Vec::new();
    let mut contested_warnings = Vec::new();

    for hit in hits {
        if hit.fact.dispute_state == DisputeState::Contested {
            contested_warnings.push(format!(
                "[CONTESTED] {} ({}) has unresolved counter-evidence; inspect via fact_get before relying on it.",
                hit.fact.id, hit.fact.title
            ));
        }
        if hit.fact.kind == FactKind::NegativeFinding {
            bounded_negative_findings.push(hit);
        } else if hit.fact.kind == FactKind::Hypothesis
            || hit.fact.verification_status == VerificationStatus::Hypothesis
        {
            hypotheses.push(hit);
        } else {
            verified_and_active.push(hit);
        }
    }

    let query_status = if let Some(note) = fts_partial_note {
        QueryStatus::PartialIndex { note }
    } else if total_matched == 0 {
        QueryStatus::NoMatch
    } else {
        QueryStatus::Found
    };

    Ok(FactSearchResponse {
        query_status,
        searched_vaults,
        total_matched,
        verified_and_active,
        hypotheses,
        bounded_negative_findings,
        contested_warnings,
    })
}

fn count_matched_query_terms(fact: &FactRecord, terms: &[String]) -> usize {
    let mut hay = String::with_capacity(512);
    for part in [
        fact.title.as_str(),
        fact.claim.as_str(),
        fact.surface.as_str(),
        fact.scope.subject.as_str(),
        fact.scope.component.as_str(),
        fact.scope.version_range.as_str(),
        fact.scope.environment.as_str(),
        fact.excerpt.as_deref().unwrap_or(""),
        fact.tested_scope.as_deref().unwrap_or(""),
        fact.untested_gap.as_deref().unwrap_or(""),
    ] {
        if !part.is_empty() {
            hay.push(' ');
            hay.push_str(part);
        }
    }
    for s in fact.sub_anchors.iter().chain(fact.tags.iter()) {
        hay.push(' ');
        hay.push_str(s);
    }
    let hay_low = hay.to_ascii_lowercase();
    terms
        .iter()
        .filter(|t| !t.is_empty() && hay_low.contains(t.as_str()))
        .count()
}

fn apply_partial_coverage_scaling(
    breakdown: &mut crate::dto::ScoreBreakdown,
    coverage: f64,
) {
    let scale = 0.35 + 0.55 * coverage.clamp(0.0, 1.0);
    breakdown.additive.lexical_bm25 =
        ((breakdown.additive.lexical_bm25 * scale) * 1000.0).round() / 1000.0;
    let additive_sum = (breakdown.additive.lexical_bm25
        + breakdown.additive.surface_anchor_match
        + breakdown.additive.scope_match
        + breakdown.additive.evidence_tier_bonus
        + breakdown.additive.reuse_yield_bonus)
        .max(0.01);
    let mult = breakdown.multiplicative.scope_drift_factor
        * breakdown.multiplicative.dispute_factor
        * breakdown.multiplicative.lifecycle_factor;
    breakdown.final_score = ((additive_sum * mult) * 1000.0).round() / 1000.0;
}

fn resolve_searched_vaults(conn: &Connection, requested: &[String]) -> FactResult<Vec<String>> {
    let clean: Vec<String> = requested
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if !clean.is_empty() {
        return Ok(clean);
    }
    let mut stmt = conn.prepare("SELECT DISTINCT vault FROM facts ORDER BY vault ASC")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_aliases_for_vaults(conn: &Connection, vaults: &[String]) -> FactResult<Vec<EntityAlias>> {
    if vaults.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; vaults.len()].join(",");
    let sql = format!(
        "SELECT id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
                fingerprint_json, reason, ledger_version, ext_json, updated_at
         FROM entity_aliases WHERE vault IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(vaults.iter()), map_alias_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn expand_alias_terms(aliases: &[EntityAlias], query: &FactQuery) -> (Vec<String>, Vec<String>) {
    let mut extra_terms = Vec::new();
    let mut active_prefixes = Vec::new();
    let q_low = query.query.trim().to_ascii_lowercase();
    let sp_low = query
        .surface_prefix
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    for al in aliases {
        let sup = al.supersedes_prefix.to_ascii_lowercase();
        let act = al.active_prefix.to_ascii_lowercase();
        let hit_old = (!q_low.is_empty() && (q_low.contains(&sup) || sup.contains(&q_low)))
            || (!sp_low.is_empty() && sp_low.starts_with(&sup));
        let hit_new = (!q_low.is_empty() && (q_low.contains(&act) || act.contains(&q_low)))
            || (!sp_low.is_empty() && sp_low.starts_with(&act));
        if hit_old {
            extra_terms.push(al.active_prefix.clone());
            active_prefixes.push(al.active_prefix.clone());
        } else if hit_new {
            extra_terms.push(al.supersedes_prefix.clone());
            active_prefixes.push(al.supersedes_prefix.clone());
        }
    }
    (extra_terms, active_prefixes)
}

fn load_filtered_candidates(
    conn: &Connection,
    query: &FactQuery,
    vaults: &[String],
    fts_scores: &HashMap<i64, f64>,
    alias_targets: &[String],
) -> FactResult<Vec<FactRecord>> {
    if !query.vaults.is_empty() && vaults.is_empty() {
        return Ok(Vec::new());
    }

    let mut clauses = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if !vaults.is_empty() {
        let ph = vec!["?"; vaults.len()].join(",");
        clauses.push(format!("vault IN ({ph})"));
        values.extend(vaults.iter().cloned());
    }

    let mut allowed_lifecycles = vec![
        LifecycleState::Active.as_str().to_owned(),
        LifecycleState::LowPriority.as_str().to_owned(),
    ];
    if query.include_staged {
        allowed_lifecycles.push(LifecycleState::Staged.as_str().to_owned());
    }
    if query.include_archived {
        allowed_lifecycles.push(LifecycleState::Archived.as_str().to_owned());
    }
    let lph = vec!["?"; allowed_lifecycles.len()].join(",");
    clauses.push(format!("lifecycle IN ({lph})"));
    values.extend(allowed_lifecycles);

    if !query.include_refuted {
        clauses.push("verification_status NOT IN ('refuted', 'superseded')".to_owned());
    }

    if let Some(sub) = query.subject.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("LOWER(scope_subject) = LOWER(?)".to_owned());
        values.push(sub.to_owned());
    }
    if let Some(comp) = query.component.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("LOWER(scope_component) LIKE LOWER(?)".to_owned());
        values.push(format!("%{comp}%"));
    }
    if let Some(kind) = &query.kind {
        clauses.push("kind = ?".to_owned());
        values.push(kind.as_str().to_owned());
    }
    if let Some(aspect) = query.aspect {
        clauses.push("dimension = ?".to_owned());
        values.push(aspect.as_str().to_owned());
    }
    if let Some(sp) = query
        .surface_prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if alias_targets.is_empty() {
            clauses.push("LOWER(surface) LIKE LOWER(?)".to_owned());
            values.push(format!("{sp}%"));
        } else {
            let mut ors = vec!["LOWER(surface) LIKE LOWER(?)".to_owned()];
            values.push(format!("{sp}%"));
            for alt in alias_targets {
                ors.push("LOWER(surface) LIKE LOWER(?)".to_owned());
                values.push(format!("{alt}%"));
            }
            clauses.push(format!("({})", ors.join(" OR ")));
        }
    }

    // If we have FTS hits and no alias fallback is needed, narrow the SQL scan to matched seqs +
    // recent rows only when the table is large; otherwise filter cleanly in SQL.
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {FACT_SELECT_COLS} FROM facts {where_sql} ORDER BY updated_at DESC LIMIT 500"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), map_fact_row)?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for r in rows {
        let rec = r?;
        if seen.insert(rec.seq) {
            out.push(rec);
        }
    }

    // Ensure high-ranked FTS hits older than the latest 500 rows are never dropped.
    if !fts_scores.is_empty() {
        let missing: Vec<i64> = fts_scores
            .keys()
            .copied()
            .filter(|seq| !seen.contains(seq))
            .collect();
        if !missing.is_empty() {
            for seq in missing {
                let s_sql = format!("SELECT {FACT_SELECT_COLS} FROM facts WHERE seq = ?1");
                if let Ok(rec) = conn.query_row(&s_sql, params![seq], map_fact_row) {
                    if !vaults.is_empty() && !vaults.iter().any(|v| v == &rec.vault) {
                        continue;
                    }
                    if !query.include_staged && rec.lifecycle == LifecycleState::Staged {
                        continue;
                    }
                    if !query.include_archived && rec.lifecycle == LifecycleState::Archived {
                        continue;
                    }
                    if !query.include_refuted
                        && matches!(
                            rec.verification_status,
                            VerificationStatus::Refuted | VerificationStatus::Superseded
                        )
                    {
                        continue;
                    }
                    if let Some(sub) = query.subject.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && !rec.scope.subject.eq_ignore_ascii_case(sub)
                    {
                        continue;
                    }
                    if let Some(kind) = &query.kind
                        && &rec.kind != kind
                    {
                        continue;
                    }
                    out.push(rec);
                }
            }
        }
    }

    Ok(out)
}

fn load_edge_previews(conn: &Connection, fact_id: &str, cap: usize) -> FactResult<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT from_id, to_id, relation_kind, group_key, note
         FROM relation_edges
         WHERE status = 'active' AND (from_id = ?1 OR to_id = ?1)
         ORDER BY updated_at DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![fact_id, cap as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (from_id, to_id, rel, grp, note) = r?;
        let grp_tag = grp.map(|g| format!("[AND:{g}] ")).unwrap_or_default();
        let line = if from_id == fact_id {
            format!("{grp_tag}{rel} -> {to_id}")
        } else {
            format!("{grp_tag}{from_id} -[{rel}]-> this")
        };
        if note.is_empty() {
            out.push(line);
        } else {
            let short: String = note.chars().take(72).collect();
            out.push(format!("{line} ({short})"));
        }
    }
    Ok(out)
}

pub(crate) fn get_fact_detail(
    conn: &Connection,
    fact_id: &str,
    include_history: bool,
    include_evidence: bool,
) -> FactResult<FactDetail> {
    let fact = load_fact_by_id(conn, fact_id)?
        .ok_or_else(|| FactError::NotFound(fact_id.to_owned()))?;
    let canonical_id = fact.id.as_str();
    let all_ev = load_evidence_for_fact(conn, canonical_id)?;
    let independent_lineages = count_independent_lineages(&all_ev);
    let evidence = if include_evidence { all_ev } else { Vec::new() };

    let mut edge_stmt = conn.prepare(
        "SELECT id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
                group_key, evidence_id, constraint_keys_json, status, note, properties_json,
                origin_key, created_at, updated_at
         FROM relation_edges WHERE from_id = ?1 OR to_id = ?1 ORDER BY updated_at DESC",
    )?;
    let edges = edge_stmt
        .query_map(params![canonical_id], map_edge_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let history = if include_history {
        let mut h_stmt = conn.prepare(
            "SELECT id, vault, fact_id, kind, from_rev, to_rev, actor, reason, diff_json, recorded_at
             FROM curation_log WHERE fact_id = ?1 ORDER BY recorded_at ASC, id ASC",
        )?;
        h_stmt
            .query_map(params![canonical_id], map_curation_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };

    let mut alias_stmt = conn.prepare(
        "SELECT id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
                fingerprint_json, reason, ledger_version, ext_json, updated_at
         FROM entity_aliases WHERE vault = ?1 ORDER BY updated_at DESC",
    )?;
    let aliases: Vec<EntityAlias> = alias_stmt
        .query_map(params![fact.vault], map_alias_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|a| {
            !fact.surface.is_empty()
                && (fact.surface.starts_with(&a.active_prefix)
                    || fact.surface.starts_with(&a.supersedes_prefix))
        })
        .collect();

    Ok(FactDetail {
        fact,
        evidence,
        edges,
        history,
        aliases,
        independent_lineages,
    })
}

pub(crate) fn list_staged_facts(
    conn: &Connection,
    vaults: &[String],
    limit: usize,
) -> FactResult<Vec<FactRecord>> {
    let lim = if limit == 0 { 50 } else { limit.min(500) };
    if vaults.is_empty() {
        let sql = format!(
            "SELECT {FACT_SELECT_COLS} FROM facts WHERE lifecycle = 'staged' ORDER BY updated_at DESC LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![lim as i64], map_fact_row)?;
        return Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    let ph = vec!["?"; vaults.len()].join(",");
    let sql = format!(
        "SELECT {FACT_SELECT_COLS} FROM facts WHERE lifecycle = 'staged' AND vault IN ({ph}) ORDER BY updated_at DESC LIMIT {lim}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(vaults.iter()), map_fact_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn catalog_summary(
    conn: &Connection,
    vaults: &[String],
    subject_hint: Option<&str>,
) -> FactResult<CatalogSummary> {
    let resolved = resolve_searched_vaults(conn, vaults)?;
    if resolved.is_empty() {
        return Ok(CatalogSummary::default());
    }
    let ph = vec!["?"; resolved.len()].join(",");
    let sql = format!(
        "SELECT kind, verification_status, dispute_state, lifecycle, scope_subject
         FROM facts WHERE vault IN ({ph})"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(resolved.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;

    let hint_low = subject_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut summary = CatalogSummary {
        vaults: resolved,
        ..Default::default()
    };
    let mut subject_counts: BTreeMap<String, usize> = BTreeMap::new();

    for row in rows {
        let (kind_s, status_s, dispute_s, life_s, subj) = row?;
        if let Some(ref h) = hint_low
            && !subj.is_empty()
            && !subj.to_ascii_lowercase().contains(h)
        {
            continue;
        }
        let life = LifecycleState::parse_str(&life_s);
        if life == LifecycleState::Archived {
            continue;
        }
        if life == LifecycleState::Staged {
            summary.staged += 1;
            continue;
        }
        let status = VerificationStatus::parse_str(&status_s);
        if matches!(status, VerificationStatus::Refuted | VerificationStatus::Superseded) {
            continue;
        }
        summary.total_active += 1;
        if !subj.trim().is_empty() {
            *subject_counts.entry(subj.trim().to_owned()).or_insert(0) += 1;
        }
        if DisputeState::parse_str(&dispute_s) == DisputeState::Contested {
            summary.contested += 1;
        }
        let kind = FactKind::parse_open(&kind_s);
        match kind {
            FactKind::NegativeFinding => summary.bounded_negative_findings += 1,
            FactKind::Hypothesis => summary.hypotheses += 1,
            FactKind::Invariant if status.is_verified_tier() => summary.verified_invariants += 1,
            FactKind::Mechanism if status.is_verified_tier() => summary.verified_mechanisms += 1,
            FactKind::Observation if status.is_verified_tier() => {
                summary.verified_observations += 1
            }
            FactKind::Constraint if status.is_verified_tier() => summary.verified_constraints += 1,
            _ if status == VerificationStatus::Hypothesis => summary.hypotheses += 1,
            _ => {}
        }
    }

    let mut ranked_subjects: Vec<(String, usize)> = subject_counts.into_iter().collect();
    ranked_subjects.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    summary.top_subjects = ranked_subjects
        .into_iter()
        .take(5)
        .map(|(s, _)| s)
        .collect();
    Ok(summary)
}

pub(crate) fn ui_snapshot(
    conn: &Connection,
    fact_limit: usize,
) -> FactResult<crate::dto::FactUiSnapshot> {
    let lim = if fact_limit == 0 {
        250
    } else {
        fact_limit.min(1000)
    };
    let stats = super::scorecard::store_stats(conn, None)?;
    let scorecard = super::scorecard::list_contributor_stats(conn)?;

    let f_sql = format!("SELECT {FACT_SELECT_COLS} FROM facts ORDER BY updated_at DESC LIMIT ?1");
    let mut f_stmt = conn.prepare(&f_sql)?;
    let facts = f_stmt
        .query_map(params![lim as i64], map_fact_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut e_stmt = conn.prepare(
        "SELECT id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
                group_key, evidence_id, constraint_keys_json, status, note, properties_json,
                origin_key, created_at, updated_at
         FROM relation_edges ORDER BY updated_at DESC LIMIT 400",
    )?;
    let edges = e_stmt
        .query_map([], map_edge_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut a_stmt = conn.prepare(
        "SELECT id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
                fingerprint_json, reason, ledger_version, ext_json, updated_at
         FROM entity_aliases ORDER BY updated_at DESC LIMIT 120",
    )?;
    let aliases = a_stmt
        .query_map([], map_alias_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut c_stmt = conn.prepare(
        "SELECT id, vault, fact_id, kind, from_rev, to_rev, actor, reason, diff_json, recorded_at
         FROM curation_log ORDER BY recorded_at DESC LIMIT 160",
    )?;
    let curations = c_stmt
        .query_map([], map_curation_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(crate::dto::FactUiSnapshot {
        stats,
        facts,
        edges,
        aliases,
        curations,
        scorecard,
    })
}
