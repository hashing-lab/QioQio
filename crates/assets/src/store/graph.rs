//! Deterministic BFS multi-hop subgraph and shortest-path queries over `assets` & `asset_links`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use rusqlite::{Connection, params};

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetGraphDirection, AssetGraphNode, AssetGraphQuery, AssetGraphResult, AssetKind, AssetLink,
    AssetMatrixSummary, AssetPathQuery, AssetPathResult, AssetRecord, LinkState,
};

use super::schema::{ASSET_SELECT_COLS, load_asset_by_id, map_asset_row, map_link_row};

const MAX_GRAPH_DEPTH: usize = 8;
const MAX_GRAPH_NODES: usize = 512;
const MAX_PATH_DEPTH: usize = 12;

fn load_filtered_links(
    conn: &Connection,
    rels: &[String],
    states: &[LinkState],
    exclude_states: &[LinkState],
) -> AssetResult<Vec<AssetLink>> {
    let mut stmt = conn.prepare(
        "SELECT id, src_id, rel, dst_id, state, evidence_asset_id, note, updated_at
         FROM asset_links
         ORDER BY src_id ASC, rel ASC, dst_id ASC",
    )?;
    let rel_filter: BTreeSet<String> = rels
        .iter()
        .map(|r| r.trim().to_owned())
        .filter(|r| !r.is_empty())
        .collect();
    let mut out = Vec::new();
    for row in stmt.query_map([], map_link_row)? {
        let link = row?;
        if !rel_filter.is_empty() && !rel_filter.contains(&link.rel) {
            continue;
        }
        if !states.is_empty() && !states.contains(&link.state) {
            continue;
        }
        if exclude_states.contains(&link.state) {
            continue;
        }
        out.push(link);
    }
    Ok(out)
}

fn load_all_assets(conn: &Connection, kind: Option<AssetKind>) -> AssetResult<Vec<AssetRecord>> {
    let mut out = Vec::new();
    if let Some(k) = kind {
        let sql = format!(
            "SELECT {ASSET_SELECT_COLS} FROM assets WHERE kind = ?1 ORDER BY updated_at DESC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        for row in stmt.query_map(params![k.as_str()], map_asset_row)? {
            out.push(row?);
        }
    } else {
        let sql = format!("SELECT {ASSET_SELECT_COLS} FROM assets ORDER BY updated_at DESC, id ASC");
        let mut stmt = conn.prepare(&sql)?;
        for row in stmt.query_map([], map_asset_row)? {
            out.push(row?);
        }
    }
    Ok(out)
}

type AdjacencyMap<'a> = HashMap<&'a str, Vec<&'a AssetLink>>;

fn build_adjacency(links: &[AssetLink]) -> (AdjacencyMap<'_>, AdjacencyMap<'_>) {
    let mut out_adj: AdjacencyMap<'_> = HashMap::new();
    let mut in_adj: AdjacencyMap<'_> = HashMap::new();
    for link in links {
        out_adj.entry(link.src_id.as_str()).or_default().push(link);
        in_adj.entry(link.dst_id.as_str()).or_default().push(link);
    }
    (out_adj, in_adj)
}

fn neighbor_steps<'a>(
    node_id: &str,
    direction: AssetGraphDirection,
    out_adj: &AdjacencyMap<'a>,
    in_adj: &AdjacencyMap<'a>,
) -> Vec<(&'a str, &'a AssetLink)> {
    let mut steps = Vec::new();
    if matches!(direction, AssetGraphDirection::Outbound | AssetGraphDirection::Both)
        && let Some(edges) = out_adj.get(node_id)
    {
        for e in edges {
            steps.push((e.dst_id.as_str(), *e));
        }
    }
    if matches!(direction, AssetGraphDirection::Inbound | AssetGraphDirection::Both)
        && let Some(edges) = in_adj.get(node_id)
    {
        for e in edges {
            steps.push((e.src_id.as_str(), *e));
        }
    }
    steps
}

fn summarize_edges(edges: &[AssetLink]) -> AssetMatrixSummary {
    let mut summary = AssetMatrixSummary::default();
    for edge in edges {
        summary.total_links += 1;
        match edge.state {
            LinkState::Discovered => summary.discovered += 1,
            LinkState::Untested => summary.untested += 1,
            LinkState::Verified => summary.verified += 1,
            LinkState::Failed => summary.failed += 1,
            LinkState::Obsolete => summary.obsolete += 1,
        }
    }
    summary
}

fn compute_topological_depths(
    node_ids: &[String],
    edges: &[AssetLink],
) -> BTreeMap<String, usize> {
    let mut in_deg: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out_adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for id in node_ids {
        in_deg.insert(id.as_str(), 0);
    }
    for e in edges {
        if e.src_id == e.dst_id {
            continue;
        }
        if in_deg.contains_key(e.src_id.as_str()) && in_deg.contains_key(e.dst_id.as_str()) {
            *in_deg.entry(e.dst_id.as_str()).or_insert(0) += 1;
            out_adj
                .entry(e.src_id.as_str())
                .or_default()
                .push(e.dst_id.as_str());
        }
    }

    let mut depths: BTreeMap<String, usize> = BTreeMap::new();
    let mut queue: VecDeque<(&str, usize)> = VecDeque::new();
    for (&id, &deg) in &in_deg {
        if deg == 0 {
            depths.insert(id.to_owned(), 0);
            queue.push_back((id, 0));
        }
    }

    fn run_topo_bfs<'a>(
        q: &mut VecDeque<(&'a str, usize)>,
        depths: &mut BTreeMap<String, usize>,
        out_adj: &HashMap<&'a str, Vec<&'a str>>,
    ) {
        while let Some((cur, d)) = q.pop_front() {
            if let Some(nexts) = out_adj.get(cur) {
                for &nxt in nexts {
                    if !depths.contains_key(nxt) {
                        depths.insert(nxt.to_owned(), d + 1);
                        q.push_back((nxt, d + 1));
                    }
                }
            }
        }
    }

    run_topo_bfs(&mut queue, &mut depths, &out_adj);

    // Handle pure-cycle components deterministically by seeding minimal in-degree unvisited nodes first.
    let mut cycle_candidates: Vec<&String> = node_ids.iter().collect();
    cycle_candidates.sort_by_key(|id| (in_deg.get(id.as_str()).copied().unwrap_or(0), id.as_str()));
    for id in cycle_candidates {
        if !depths.contains_key(id.as_str()) {
            depths.insert(id.clone(), 0);
            queue.push_back((id.as_str(), 0));
            run_topo_bfs(&mut queue, &mut depths, &out_adj);
        }
    }

    depths
}

fn to_graph_node(
    rec: &AssetRecord,
    depth: usize,
    in_degree: usize,
    out_degree: usize,
) -> AssetGraphNode {
    AssetGraphNode {
        id: rec.id.clone(),
        title: rec.title.clone(),
        kind: rec.kind,
        status: rec.status.clone(),
        sensitivity: rec.sensitivity,
        tags: rec.tags.clone(),
        depth,
        in_degree,
        out_degree,
    }
}

pub(crate) fn query_graph(
    conn: &Connection,
    query: &AssetGraphQuery,
) -> AssetResult<AssetGraphResult> {
    let max_depth = if query.max_depth == 0 {
        3
    } else {
        query.max_depth.min(MAX_GRAPH_DEPTH)
    };
    let max_nodes = if query.max_nodes == 0 {
        64
    } else {
        query.max_nodes.min(MAX_GRAPH_NODES)
    };

    let rels: Vec<String> = query
        .rel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_owned()])
        .unwrap_or_default();
    let all_links = load_filtered_links(conn, &rels, &query.states, &query.exclude_states)?;
    let (out_adj, in_adj) = build_adjacency(&all_links);

    let mut truncated = false;
    let (kept_records, depths, resolved_root): (
        BTreeMap<String, AssetRecord>,
        BTreeMap<String, usize>,
        Option<String>,
    ) = if let Some(raw_root) = query
        .root_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let root_rec = load_asset_by_id(conn, raw_root)?
            .ok_or_else(|| AssetError::NotFound(raw_root.to_owned()))?;
        let root_id = root_rec.id.clone();

        let mut records: BTreeMap<String, AssetRecord> = BTreeMap::new();
        let mut depths: BTreeMap<String, usize> = BTreeMap::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        records.insert(root_id.clone(), root_rec);
        depths.insert(root_id.clone(), 0);
        seen.insert(root_id.clone());
        queue.push_back((root_id.clone(), 0));

        while let Some((cur_id, depth)) = queue.pop_front() {
            if depth >= max_depth {
                for (nxt, _) in neighbor_steps(&cur_id, query.direction, &out_adj, &in_adj) {
                    if seen.contains(nxt) {
                        continue;
                    }
                    let matches_kind = match query.kind {
                        None => true,
                        Some(k) => load_asset_by_id(conn, nxt)?.is_some_and(|r| r.kind == k),
                    };
                    if matches_kind {
                        truncated = true;
                        break;
                    }
                }
                continue;
            }
            for (nxt_id, _edge) in neighbor_steps(&cur_id, query.direction, &out_adj, &in_adj) {
                if !seen.insert(nxt_id.to_owned()) {
                    continue;
                }
                if let Some(rec) = load_asset_by_id(conn, nxt_id)? {
                    if let Some(kind_filter) = query.kind
                        && rec.kind != kind_filter
                    {
                        continue;
                    }
                    if records.len() >= max_nodes {
                        truncated = true;
                        continue;
                    }
                    depths.insert(rec.id.clone(), depth + 1);
                    queue.push_back((rec.id.clone(), depth + 1));
                    records.insert(rec.id.clone(), rec);
                }
            }
        }
        (records, depths, Some(root_id))
    } else {
        let mut all_assets = load_all_assets(conn, query.kind)?;
        let connected_ids: BTreeSet<&str> = all_links
            .iter()
            .flat_map(|l| [l.src_id.as_str(), l.dst_id.as_str()])
            .collect();
        // Prioritize connected nodes first so graph views stay focused on linked topology.
        all_assets.sort_by(|a, b| {
            let ac = connected_ids.contains(a.id.as_str());
            let bc = connected_ids.contains(b.id.as_str());
            bc.cmp(&ac)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        if all_assets.len() > max_nodes {
            truncated = true;
            all_assets.truncate(max_nodes);
        }
        let mut records: BTreeMap<String, AssetRecord> = BTreeMap::new();
        for rec in all_assets {
            records.insert(rec.id.clone(), rec);
        }
        let kept_edges_tmp: Vec<AssetLink> = all_links
            .iter()
            .filter(|e| {
                records.contains_key(e.src_id.as_str()) && records.contains_key(e.dst_id.as_str())
            })
            .cloned()
            .collect();
        let node_ids: Vec<String> = records.keys().cloned().collect();
        let depths = compute_topological_depths(&node_ids, &kept_edges_tmp);
        (records, depths, None)
    };

    let edges: Vec<AssetLink> = all_links
        .into_iter()
        .filter(|e| {
            kept_records.contains_key(e.src_id.as_str())
                && kept_records.contains_key(e.dst_id.as_str())
        })
        .collect();

    let mut in_deg: HashMap<&str, usize> = HashMap::new();
    let mut out_deg: HashMap<&str, usize> = HashMap::new();
    for e in &edges {
        *out_deg.entry(e.src_id.as_str()).or_insert(0) += 1;
        *in_deg.entry(e.dst_id.as_str()).or_insert(0) += 1;
    }

    let mut nodes: Vec<AssetGraphNode> = kept_records
        .values()
        .map(|rec| {
            to_graph_node(
                rec,
                depths.get(rec.id.as_str()).copied().unwrap_or(0),
                in_deg.get(rec.id.as_str()).copied().unwrap_or(0),
                out_deg.get(rec.id.as_str()).copied().unwrap_or(0),
            )
        })
        .collect();
    nodes.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });

    let summary = summarize_edges(&edges);
    Ok(AssetGraphResult {
        root_id: resolved_root,
        nodes,
        edges,
        truncated,
        summary,
    })
}

pub(crate) fn find_shortest_path(
    conn: &Connection,
    query: &AssetPathQuery,
) -> AssetResult<AssetPathResult> {
    let src_rec = load_asset_by_id(conn, query.src_id.trim())?
        .ok_or_else(|| AssetError::NotFound(query.src_id.clone()))?;
    let dst_rec = load_asset_by_id(conn, query.dst_id.trim())?
        .ok_or_else(|| AssetError::NotFound(query.dst_id.clone()))?;

    let src_id = src_rec.id.clone();
    let dst_id = dst_rec.id.clone();
    if src_id == dst_id {
        return Ok(AssetPathResult {
            found: true,
            src_id: src_id.clone(),
            dst_id,
            hop_count: 0,
            nodes: vec![to_graph_node(&src_rec, 0, 0, 0)],
            steps: Vec::new(),
        });
    }

    let max_depth = if query.max_depth == 0 {
        6
    } else {
        query.max_depth.min(MAX_PATH_DEPTH)
    };
    let links = load_filtered_links(conn, &query.rels, &query.states, &query.exclude_states)?;
    let (out_adj, in_adj) = build_adjacency(&links);

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut parent: HashMap<String, (String, AssetLink)> = HashMap::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    visited.insert(src_id.clone());
    queue.push_back((src_id.clone(), 0));

    let mut reached = false;
    while let Some((cur_id, depth)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        for (nxt_id, edge) in neighbor_steps(&cur_id, query.direction, &out_adj, &in_adj) {
            if visited.contains(nxt_id) {
                continue;
            }
            visited.insert(nxt_id.to_owned());
            parent.insert(nxt_id.to_owned(), (cur_id.clone(), edge.clone()));
            if nxt_id == dst_id {
                reached = true;
                break;
            }
            queue.push_back((nxt_id.to_owned(), depth + 1));
        }
        if reached {
            break;
        }
    }

    if !reached {
        return Ok(AssetPathResult {
            found: false,
            src_id,
            dst_id,
            hop_count: 0,
            nodes: Vec::new(),
            steps: Vec::new(),
        });
    }

    let mut rev_node_ids = vec![dst_id.clone()];
    let mut rev_steps = Vec::new();
    let mut cur = dst_id.clone();
    while let Some((prev_id, edge)) = parent.get(&cur) {
        rev_steps.push(edge.clone());
        rev_node_ids.push(prev_id.clone());
        if prev_id == &src_id {
            break;
        }
        cur = prev_id.clone();
    }
    rev_node_ids.reverse();
    rev_steps.reverse();

    let mut in_deg: HashMap<&str, usize> = HashMap::new();
    let mut out_deg: HashMap<&str, usize> = HashMap::new();
    for e in &rev_steps {
        *out_deg.entry(e.src_id.as_str()).or_insert(0) += 1;
        *in_deg.entry(e.dst_id.as_str()).or_insert(0) += 1;
    }

    let mut nodes = Vec::with_capacity(rev_node_ids.len());
    for (hop, nid) in rev_node_ids.iter().enumerate() {
        let rec = load_asset_by_id(conn, nid)?
            .ok_or_else(|| AssetError::NotFound(nid.clone()))?;
        nodes.push(to_graph_node(
            &rec,
            hop,
            in_deg.get(nid.as_str()).copied().unwrap_or(0),
            out_deg.get(nid.as_str()).copied().unwrap_or(0),
        ));
    }

    Ok(AssetPathResult {
        found: true,
        src_id,
        dst_id,
        hop_count: rev_steps.len(),
        nodes,
        steps: rev_steps,
    })
}
