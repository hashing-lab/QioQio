//! Bounded BFS traversal across `relation_edges` with AND-prerequisite hyperedge grouping.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{Connection, params};

use crate::dto::{AndPrerequisiteGroup, FactGraphResult};
use crate::error::FactResult;
use crate::model::{FactRecord, RelationEdge, RelationKind};

use super::schema::{FACT_SELECT_COLS, load_fact_by_id, map_edge_row, map_fact_row};

pub(crate) fn traverse_graph(
    conn: &Connection,
    anchor: &str,
    vaults: &[String],
    depth: usize,
    relation_filter: &[RelationKind],
) -> FactResult<FactGraphResult> {
    let max_depth = depth.clamp(1, 4);
    let anchor_clean = anchor.trim();

    let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
    let mut visited_ids: BTreeSet<String> = BTreeSet::new();
    let mut collected_nodes: BTreeMap<String, FactRecord> = BTreeMap::new();
    let mut collected_edges: BTreeMap<String, RelationEdge> = BTreeMap::new();

    // Resolve anchor: either an exact fact_id OR a surface/prefix matching one or more facts.
    if let Some(fact) = load_fact_by_id(conn, anchor_clean)? {
        if vaults.is_empty() || vaults.iter().any(|v| v == &fact.vault) {
            visited_ids.insert(fact.id.clone());
            frontier.push_back((fact.id.clone(), 0));
            collected_nodes.insert(fact.id.clone(), fact);
        }
    } else {
        // Seed both as raw entity anchor and any facts whose surface matches the anchor prefix.
        visited_ids.insert(anchor_clean.to_owned());
        frontier.push_back((anchor_clean.to_owned(), 0));

        let sql = format!(
            "SELECT {FACT_SELECT_COLS} FROM facts
             WHERE LOWER(surface) LIKE LOWER(?1)
             ORDER BY updated_at DESC LIMIT 20"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![format!("{anchor_clean}%")], map_fact_row)?;
        for r in rows {
            let f = r?;
            if !vaults.is_empty() && !vaults.iter().any(|v| v == &f.vault) {
                continue;
            }
            if visited_ids.insert(f.id.clone()) {
                frontier.push_back((f.id.clone(), 0));
                collected_nodes.insert(f.id.clone(), f);
            }
        }
    }

    while let Some((node_id, cur_depth)) = frontier.pop_front() {
        if cur_depth >= max_depth {
            continue;
        }
        let mut stmt = conn.prepare(
            "SELECT id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
                    group_key, evidence_id, constraint_keys_json, status, note, properties_json,
                    origin_key, created_at, updated_at
             FROM relation_edges
             WHERE status != 'retired' AND (from_id = ?1 OR to_id = ?1)",
        )?;
        let edges = stmt
            .query_map(params![node_id], map_edge_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        for edge in edges {
            if !vaults.is_empty() && !vaults.iter().any(|v| v == &edge.vault) {
                continue;
            }
            if !relation_filter.is_empty() && !relation_filter.contains(&edge.relation_kind) {
                continue;
            }
            let neighbor = if edge.from_id == node_id {
                edge.to_id.clone()
            } else {
                edge.from_id.clone()
            };
            collected_edges.insert(edge.id.clone(), edge);
            if visited_ids.insert(neighbor.clone()) {
                if let Some(nf) = load_fact_by_id(conn, &neighbor)?
                    && (vaults.is_empty() || vaults.iter().any(|v| v == &nf.vault))
                {
                    collected_nodes.insert(nf.id.clone(), nf);
                }
                frontier.push_back((neighbor, cur_depth + 1));
            }
        }
    }

    // Group composite AND-gate prerequisites sharing `(to_id, group_key)`.
    let mut group_map: BTreeMap<(String, String), (Vec<String>, Vec<String>)> = BTreeMap::new();
    for edge in collected_edges.values() {
        if let Some(gk) = &edge.group_key {
            let entry = group_map
                .entry((edge.to_id.clone(), gk.clone()))
                .or_default();
            entry.0.push(edge.id.clone());
            if !entry.1.contains(&edge.from_id) {
                entry.1.push(edge.from_id.clone());
            }
        }
    }
    let and_groups = group_map
        .into_iter()
        .map(|((to_id, group_key), (edge_ids, from_ids))| AndPrerequisiteGroup {
            to_id,
            group_key,
            edge_ids,
            from_ids,
        })
        .collect();

    Ok(FactGraphResult {
        anchor: anchor_clean.to_owned(),
        depth: max_depth,
        nodes: collected_nodes.into_values().collect(),
        edges: collected_edges.into_values().collect(),
        and_groups,
    })
}
