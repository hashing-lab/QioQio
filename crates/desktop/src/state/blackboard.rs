//! Unified Blackboard persistence & snapshot bridge for `qioqio-desktop`.
//!
//! Reads and mutates real `M04` `BlackboardStore` files (`SqliteWalStore` and `JsonlGitStore`)
//! with consistent `<session_dir>`-first path resolution, graceful fallback parsing for legacy
//! flat-JSONL files, and full projection of `Core/Working/Archive` entries, `IntentClaim` leases,
//! `AttemptRecord` / `DeliverableRecord` ledgers, `FrontierMatrix` cells, governance metadata,
//! and causal DAG nodes/edges.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    InMemoryBlackboardStore, IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    ATTEMPT_KEY_PREFIX, AttemptRecord, Blackboard, BlackboardDagEdge, BlackboardDagNode,
    DELIVERABLE_KEY_PREFIX, DeliverableRecord, JsonlGitConfig, JsonlGitStore, SqliteWalStore,
    TASK_PLAN_BLACKBOARD_KEY, build_blackboard_snapshot, export_dag_html,
};
use qioqio_plugins::m14_frontier_ledger::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, FRONTIER_CELL_PREFIX, FrontierCell,
    FrontierCellState, FrontierSummary, PREFIX_DAMPING_KEY_PREFIX, PrefixDampingRecord,
};
use serde_json::Value;
use tokio::runtime::Runtime;

use crate::i18n::{Locale, tr};

/// Storage backend actually backing a loaded Blackboard snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardBackendKind {
    #[default]
    None,
    SqliteWal,
    JsonlGit,
    LegacyJsonl,
}

impl BlackboardBackendKind {
    #[must_use]
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::None => "No Store",
            Self::SqliteWal => "SQLite WAL",
            Self::JsonlGit => "JSONL-Git",
            Self::LegacyJsonl => "JSONL (Legacy)",
        }
    }
}

/// Complete, UI-ready snapshot of a thread/workspace Blackboard.
#[derive(Clone, Debug, Default)]
pub struct BlackboardSnapshot {
    pub backend: BlackboardBackendKind,
    pub store_path: Option<PathBuf>,
    pub entries: Vec<BlackboardEntry>,
    pub intents: Vec<IntentClaim>,
    pub attempts: Vec<AttemptRecord>,
    pub deliverables: Vec<DeliverableRecord>,
    pub frontier_cells: Vec<FrontierCell>,
    pub frontier_summary: FrontierSummary,
    pub prefix_damping: Vec<PrefixDampingRecord>,
    pub asset_leases: Vec<AssetLeaseRecord>,
    pub dag_nodes: Vec<BlackboardDagNode>,
    pub dag_edges: Vec<BlackboardDagEdge>,
    pub load_error: Option<String>,
}

impl BlackboardSnapshot {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.intents.is_empty()
    }

    #[must_use]
    pub fn is_internal_key(key: &str) -> bool {
        key.starts_with(FRONTIER_CELL_PREFIX)
            || key.starts_with(ATTEMPT_KEY_PREFIX)
            || key.starts_with(DELIVERABLE_KEY_PREFIX)
            || key.starts_with(ASSET_LEASE_KEY_PREFIX)
            || key.starts_with(PREFIX_DAMPING_KEY_PREFIX)
            || key == TASK_PLAN_BLACKBOARD_KEY
    }

    #[must_use]
    pub fn internal_entry_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| Self::is_internal_key(&e.key))
            .count()
    }

    #[must_use]
    pub fn layer_counts(&self, include_internal: bool) -> (usize, usize, usize) {
        let mut core = 0;
        let mut working = 0;
        let mut archive = 0;
        for entry in &self.entries {
            if !include_internal && Self::is_internal_key(&entry.key) {
                continue;
            }
            match entry.layer {
                BlackboardLayer::Core => core += 1,
                BlackboardLayer::Working => working += 1,
                BlackboardLayer::Archive => archive += 1,
            }
        }
        (core, working, archive)
    }

    #[must_use]
    pub fn has_ledger_data(&self) -> bool {
        !self.attempts.is_empty() || !self.deliverables.is_empty()
    }

    #[must_use]
    pub fn has_frontier_data(&self) -> bool {
        !self.frontier_cells.is_empty()
            || !self.prefix_damping.is_empty()
            || !self.asset_leases.is_empty()
    }

    #[must_use]
    pub fn lineage_nodes(&self) -> Vec<&BlackboardDagNode> {
        self.dag_nodes
            .iter()
            .filter(|n| {
                !n.id.starts_with(FRONTIER_CELL_PREFIX)
                    && !n.id.starts_with(ASSET_LEASE_KEY_PREFIX)
                    && !n.id.starts_with(PREFIX_DAMPING_KEY_PREFIX)
                    && n.id != TASK_PLAN_BLACKBOARD_KEY
            })
            .collect()
    }

    #[must_use]
    pub fn has_lineage_data(&self) -> bool {
        !self.lineage_nodes().is_empty()
    }

    #[must_use]
    pub fn active_asset_count(&self) -> usize {
        self.asset_leases
            .iter()
            .filter(|a| a.status == AssetStatus::Active)
            .count()
    }

    #[must_use]
    pub fn stale_asset_count(&self) -> usize {
        self.asset_leases
            .iter()
            .filter(|a| a.status == AssetStatus::Stale)
            .count()
    }

    #[must_use]
    pub fn damped_prefix_count(&self) -> usize {
        self.prefix_damping.iter().filter(|p| p.damped).count()
    }

    /// Unique sorted `(surfaces, dimensions)` axes for the 2-D `FrontierMatrix` grid.
    #[must_use]
    pub fn frontier_axes(&self) -> (Vec<String>, Vec<String>) {
        let mut surfaces = BTreeSet::new();
        let mut dims = BTreeSet::new();
        for cell in &self.frontier_cells {
            surfaces.insert(cell.surface_key.clone());
            dims.insert(cell.dimension.clone());
        }
        (surfaces.into_iter().collect(), dims.into_iter().collect())
    }

    #[must_use]
    pub fn find_frontier_cell(&self, surface: &str, dimension: &str) -> Option<&FrontierCell> {
        self.frontier_cells
            .iter()
            .find(|c| c.surface_key == surface && c.dimension == dimension)
    }

    /// Builds a `qioqio_plugins::m04_state_blackboard::Blackboard` value suitable for
    /// [`export_dag_html`].
    #[must_use]
    pub fn to_plugin_blackboard(&self) -> Blackboard {
        Blackboard {
            entries: self.entries.clone(),
            intents: self.intents.clone(),
            attempts: self.attempts.clone(),
            deliverables: self.deliverables.clone(),
            nodes: self.dag_nodes.clone(),
            edges: self.dag_edges.clone(),
        }
    }
}

/// Active sub-view inside the Desktop Blackboard dock panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardSubTab {
    #[default]
    State,
    Ledger,
    Frontier,
    Lineage,
}

impl BlackboardSubTab {
    pub const ALL: [Self; 4] = [Self::State, Self::Ledger, Self::Frontier, Self::Lineage];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::State => 0,
            Self::Ledger => 1,
            Self::Frontier => 2,
            Self::Lineage => 3,
        }
    }

    #[must_use]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Ledger,
            2 => Self::Frontier,
            3 => Self::Lineage,
            _ => Self::State,
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::State => tr(locale, "State", "状态"),
            Self::Ledger => tr(locale, "Ledger", "账本"),
            Self::Frontier => tr(locale, "Matrix", "矩阵"),
            Self::Lineage => tr(locale, "DAG", "因果"),
        }
    }
}

/// Layer filter chips in the `State` view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardLayerFilter {
    #[default]
    All,
    Core,
    Working,
    Archive,
}

impl BlackboardLayerFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Core, Self::Working, Self::Archive];

    #[must_use]
    pub const fn matches(self, layer: BlackboardLayer) -> bool {
        match self {
            Self::All => true,
            Self::Core => matches!(layer, BlackboardLayer::Core),
            Self::Working => matches!(layer, BlackboardLayer::Working),
            Self::Archive => matches!(layer, BlackboardLayer::Archive),
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::All => tr(locale, "All", "全部"),
            Self::Core => "Core",
            Self::Working => "Working",
            Self::Archive => "Archive",
        }
    }
}

/// Entry kind filter chips in the `State` view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardKindFilter {
    #[default]
    All,
    Fact,
    Finding,
    Hint,
    Intent,
}

impl BlackboardKindFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Fact,
        Self::Finding,
        Self::Hint,
        Self::Intent,
    ];

    #[must_use]
    pub const fn matches(self, kind: BlackboardEntryKind) -> bool {
        match self {
            Self::All => true,
            Self::Fact => matches!(kind, BlackboardEntryKind::Fact),
            Self::Finding => matches!(kind, BlackboardEntryKind::Finding),
            Self::Hint => matches!(kind, BlackboardEntryKind::Hint),
            Self::Intent => matches!(kind, BlackboardEntryKind::Intent),
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::All => tr(locale, "All kinds", "全部类型"),
            Self::Fact => "Fact",
            Self::Finding => "Finding",
            Self::Hint => "Hint",
            Self::Intent => "Intent",
        }
    }
}

/// Resolves an existing blackboard store file in `<session_dir>`-first order, matching
/// `qioqio-harness` CLI wiring (`blackboard.sqlite` or `blackboard.jsonl`).
#[must_use]
pub fn resolve_existing_blackboard_store(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> Option<(BlackboardBackendKind, PathBuf)> {
    let mut candidates: Vec<(BlackboardBackendKind, PathBuf)> = Vec::new();
    if let Some(sd) = session_dir {
        candidates.push((BlackboardBackendKind::SqliteWal, sd.join("blackboard.sqlite")));
        candidates.push((
            BlackboardBackendKind::SqliteWal,
            sd.join("blackboard").join("blackboard.sqlite"),
        ));
        candidates.push((BlackboardBackendKind::JsonlGit, sd.join("blackboard.jsonl")));
    }
    if let Some(wd) = workdir {
        candidates.push((
            BlackboardBackendKind::SqliteWal,
            wd.join(".qioqio").join("blackboard.sqlite"),
        ));
        candidates.push((
            BlackboardBackendKind::JsonlGit,
            wd.join(".qioqio").join("blackboard.jsonl"),
        ));
        candidates.push((
            BlackboardBackendKind::JsonlGit,
            wd.join(".qioqio").join("blackboard").join("entries.jsonl"),
        ));
    }
    candidates.into_iter().find(|(_, p)| p.is_file())
}

/// Resolves the authoritative target store path for writes:
/// reuses an existing store file if present, otherwise creates `<session_dir>/blackboard.jsonl`
/// (falling back to `<workdir>/.qioqio/blackboard.jsonl` when no session directory exists).
pub fn resolve_writable_blackboard_store(
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> Result<(BlackboardBackendKind, PathBuf), String> {
    if let Some(existing) = resolve_existing_blackboard_store(workdir, session_dir) {
        return Ok(existing);
    }
    if let Some(sd) = session_dir {
        return Ok((BlackboardBackendKind::JsonlGit, sd.join("blackboard.jsonl")));
    }
    if let Some(wd) = workdir {
        return Ok((
            BlackboardBackendKind::JsonlGit,
            wd.join(".qioqio").join("blackboard.jsonl"),
        ));
    }
    Err("No active session or workspace directory for Blackboard".to_owned())
}

fn open_real_store(
    backend: BlackboardBackendKind,
    path: &Path,
) -> Result<Arc<dyn BlackboardStore>, String> {
    match backend {
        BlackboardBackendKind::SqliteWal => SqliteWalStore::open(path)
            .map(|s| Arc::new(s) as Arc<dyn BlackboardStore>)
            .map_err(|e| format!("open sqlite blackboard {}: {e}", path.display())),
        BlackboardBackendKind::JsonlGit | BlackboardBackendKind::LegacyJsonl => {
            JsonlGitStore::open(JsonlGitConfig::new(path))
                .map(|s| Arc::new(s) as Arc<dyn BlackboardStore>)
                .map_err(|e| format!("open jsonl blackboard {}: {e}", path.display()))
        }
        BlackboardBackendKind::None => Err("no blackboard store configured".to_owned()),
    }
}

fn parse_layer_str(raw: &str) -> BlackboardLayer {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" | "semantic" => BlackboardLayer::Core,
        "archive" => BlackboardLayer::Archive,
        _ => BlackboardLayer::Working,
    }
}

fn parse_kind_str(raw: &str) -> BlackboardEntryKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fact" => BlackboardEntryKind::Fact,
        "intent" => BlackboardEntryKind::Intent,
        "hint" => BlackboardEntryKind::Hint,
        _ => BlackboardEntryKind::Finding,
    }
}

/// Fallback parser for legacy flat JSONL files created by earlier Desktop versions
/// (`{"key":"...","owner":"...","status":"...","value":"..."}`) or mixed files containing
/// both `JsonlGitStore` tagged records and legacy flat rows.
fn parse_legacy_mixed_jsonl(
    path: &Path,
) -> Result<(Vec<BlackboardEntry>, Vec<IntentClaim>), String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read legacy blackboard {}: {e}", path.display()))?;
    let mut entries: BTreeMap<String, BlackboardEntry> = BTreeMap::new();
    let mut intents: BTreeMap<String, IntentClaim> = BTreeMap::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(op) = val.get("op").and_then(Value::as_str) {
            match op {
                "write" => {
                    if let Some(entry_val) = val.get("entry")
                        && let Ok(entry) = serde_json::from_value::<BlackboardEntry>(entry_val.clone())
                    {
                        entries.insert(entry.key.clone(), entry);
                    }
                }
                "delete" => {
                    if let Some(key) = val.get("key").and_then(Value::as_str) {
                        entries.remove(key);
                    }
                }
                "claim_intent" => {
                    if let Some(claim_val) = val.get("claim")
                        && let Ok(claim) = serde_json::from_value::<IntentClaim>(claim_val.clone())
                    {
                        intents.insert(claim.key.clone(), claim);
                    }
                }
                "release_intent" => {
                    if let Some(key) = val.get("key").and_then(Value::as_str) {
                        intents.remove(key);
                    }
                }
                _ => {}
            }
            continue;
        }
        let Some(key) = val.get("key").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let author = val
            .get("author")
            .or_else(|| val.get("owner"))
            .or_else(|| val.get("claimed_by"))
            .and_then(Value::as_str)
            .unwrap_or("shared");
        let layer = val
            .get("layer")
            .or_else(|| val.get("status"))
            .and_then(Value::as_str)
            .map_or(BlackboardLayer::Working, parse_layer_str);
        let kind = val
            .get("kind")
            .and_then(Value::as_str)
            .map_or(BlackboardEntryKind::Finding, parse_kind_str);
        let value = val
            .get("value")
            .or_else(|| val.get("content"))
            .cloned()
            .unwrap_or(Value::Null);
        let updated_at = val
            .get("updated_at")
            .or_else(|| val.get("ts"))
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map_or_else(Utc::now, |dt| dt.with_timezone(&Utc));
        let next_ver = entries.get(key).map_or(1, |prev| prev.version.saturating_add(1));
        entries.insert(
            key.to_owned(),
            BlackboardEntry {
                key: key.to_owned(),
                layer,
                kind,
                value,
                author: AgentId::from_string(author.to_owned()),
                updated_at,
                version: next_ver,
            },
        );
    }

    Ok((
        entries.into_values().collect(),
        intents.into_values().collect(),
    ))
}

fn summarize_frontier_cells(cells: &[FrontierCell]) -> FrontierSummary {
    let mut s = FrontierSummary {
        total: cells.len(),
        ..FrontierSummary::default()
    };
    for cell in cells {
        if cell.is_decoy_candidate {
            s.decoy_candidates += 1;
        }
        if cell.circuit_broken {
            s.circuit_broken += 1;
        }
        if cell.is_high_priority_remaining() {
            s.high_priority_remaining += 1;
        }
        if cell.is_expandable_scoped() {
            s.expandable_scoped_tried += 1;
        }
        if cell.state.is_covered() {
            s.covered += 1;
        }
        match &cell.state {
            FrontierCellState::Verified { .. } => s.verified += 1,
            FrontierCellState::HardClosed { .. } => s.hard_closed += 1,
            FrontierCellState::ScopedTried { .. } => s.scoped_tried += 1,
            FrontierCellState::Uncovered => {
                s.uncovered += 1;
                if cell.effective_trust() == qioqio_plugins::m14_frontier_ledger::FrontierTrust::Confirmed
                    && !cell.circuit_broken
                {
                    s.confirmed_uncovered += 1;
                }
            }
            FrontierCellState::InProgress { .. } => s.in_progress += 1,
            FrontierCellState::ReopenCandidate { .. } => s.reopen_candidates += 1,
            FrontierCellState::EnvError { .. } => {
                s.env_error += 1;
                if cell.state.is_env_error_exhausted() {
                    s.env_error_exhausted += 1;
                }
            }
        }
    }
    s
}

fn build_snapshot_from_blackboard(
    backend: BlackboardBackendKind,
    store_path: Option<PathBuf>,
    board: Blackboard,
) -> BlackboardSnapshot {
    let mut frontier_cells = Vec::new();
    let mut prefix_damping = Vec::new();
    let mut asset_leases = Vec::new();

    for entry in &board.entries {
        if entry.key.starts_with(FRONTIER_CELL_PREFIX) {
            if let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value.clone()) {
                frontier_cells.push(cell);
            }
        } else if entry.key.starts_with(PREFIX_DAMPING_KEY_PREFIX) {
            if let Ok(rec) = serde_json::from_value::<PrefixDampingRecord>(entry.value.clone()) {
                prefix_damping.push(rec);
            }
        } else if entry.key.starts_with(ASSET_LEASE_KEY_PREFIX)
            && let Ok(rec) = serde_json::from_value::<AssetLeaseRecord>(entry.value.clone())
        {
            asset_leases.push(rec);
        }
    }

    frontier_cells.sort_by(|a, b| {
        a.surface_key
            .cmp(&b.surface_key)
            .then_with(|| a.dimension.cmp(&b.dimension))
    });
    prefix_damping.sort_by(|a, b| {
        b.damped
            .cmp(&a.damped)
            .then_with(|| a.path_prefix.cmp(&b.path_prefix))
    });
    asset_leases.sort_by(|a, b| {
        (a.status != AssetStatus::Active)
            .cmp(&(b.status != AssetStatus::Active))
            .then_with(|| a.id.cmp(&b.id))
    });

    let frontier_summary = summarize_frontier_cells(&frontier_cells);
    BlackboardSnapshot {
        backend,
        store_path,
        entries: board.entries,
        intents: board.intents,
        attempts: board.attempts,
        deliverables: board.deliverables,
        frontier_cells,
        frontier_summary,
        prefix_damping,
        asset_leases,
        dag_nodes: board.nodes,
        dag_edges: board.edges,
        load_error: None,
    }
}

/// Maps a remote backend tag (`"sqlite_wal"`, `"jsonl_git"`, `"legacy_jsonl"`) to `BlackboardBackendKind`.
#[must_use]
pub fn backend_kind_from_remote_str(raw: &str) -> BlackboardBackendKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sqlite_wal" | "sqlite" => BlackboardBackendKind::SqliteWal,
        "jsonl_git" | "jsonl" => BlackboardBackendKind::JsonlGit,
        "legacy_jsonl" => BlackboardBackendKind::LegacyJsonl,
        _ => BlackboardBackendKind::None,
    }
}

/// Builds a full [`BlackboardSnapshot`] (including Frontier Matrix, Attempt/Deliverable Ledger,
/// Asset Leases, Prefix Damping, and Causal DAG) from in-memory entries & intents fetched over
/// Remote-SSH without touching the local filesystem.
#[must_use]
pub fn build_blackboard_snapshot_from_entries(
    rt: &Runtime,
    backend: BlackboardBackendKind,
    store_path: Option<PathBuf>,
    entries: Vec<BlackboardEntry>,
    intents: Vec<IntentClaim>,
) -> BlackboardSnapshot {
    if entries.is_empty() && intents.is_empty() {
        return BlackboardSnapshot {
            backend,
            store_path,
            ..BlackboardSnapshot::default()
        };
    }
    let mem = InMemoryBlackboardStore::new();
    let board_res = rt.block_on(async {
        for entry in entries {
            let _ = mem.write(entry).await;
        }
        for claim in intents {
            let _ = mem.claim_intent(claim).await;
        }
        build_blackboard_snapshot(&mem).await
    });
    match board_res {
        Ok(board) => build_snapshot_from_blackboard(backend, store_path, board),
        Err(err) => BlackboardSnapshot {
            backend,
            store_path,
            load_error: Some(err.to_string()),
            ..BlackboardSnapshot::default()
        },
    }
}

/// Builds a best-effort [`BlackboardSnapshot`] from lightweight `LocalBlackboard` summaries
/// pushed over `desktop-stdio` when a full remote RPC snapshot has not yet arrived.
#[must_use]
pub fn build_blackboard_snapshot_from_summaries(
    rt: &Runtime,
    summaries: &[crate::state::BlackboardEntrySummary],
) -> BlackboardSnapshot {
    if summaries.is_empty() {
        return BlackboardSnapshot::default();
    }
    let now = Utc::now();
    let entries: Vec<BlackboardEntry> = summaries
        .iter()
        .map(|s| BlackboardEntry {
            key: s.key.clone(),
            layer: parse_layer_str(&s.status),
            kind: s.kind.unwrap_or(BlackboardEntryKind::Finding),
            value: parse_blackboard_value_input(&s.preview),
            author: AgentId::from_string(s.owner.clone()),
            updated_at: now,
            version: 1,
        })
        .collect();
    build_blackboard_snapshot_from_entries(
        rt,
        BlackboardBackendKind::JsonlGit,
        None,
        entries,
        Vec::new(),
    )
}

/// Loads the full Blackboard snapshot from real `SqliteWalStore` or `JsonlGitStore`,
/// falling back gracefully to legacy flat-JSONL parsing if needed.
#[must_use]
pub fn load_blackboard_snapshot(
    rt: &Runtime,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> BlackboardSnapshot {
    let Some((backend, path)) = resolve_existing_blackboard_store(workdir, session_dir) else {
        return BlackboardSnapshot::default();
    };

    match open_real_store(backend, &path) {
        Ok(store) => match rt.block_on(build_blackboard_snapshot(store.as_ref())) {
            Ok(board) => {
                if backend == BlackboardBackendKind::JsonlGit
                    && board.entries.is_empty()
                    && board.intents.is_empty()
                    && let Some(legacy) = try_load_legacy_jsonl_snapshot(rt, &path)
                {
                    return legacy;
                }
                build_snapshot_from_blackboard(backend, Some(path), board)
            }
            Err(err) => BlackboardSnapshot {
                backend,
                store_path: Some(path),
                load_error: Some(err.to_string()),
                ..BlackboardSnapshot::default()
            },
        },
        Err(open_err) if backend == BlackboardBackendKind::JsonlGit => {
            if let Some(legacy) = try_load_legacy_jsonl_snapshot(rt, &path) {
                legacy
            } else {
                BlackboardSnapshot {
                    backend,
                    store_path: Some(path),
                    load_error: Some(open_err),
                    ..BlackboardSnapshot::default()
                }
            }
        }
        Err(open_err) => BlackboardSnapshot {
            backend,
            store_path: Some(path),
            load_error: Some(open_err),
            ..BlackboardSnapshot::default()
        },
    }
}

fn try_load_legacy_jsonl_snapshot(rt: &Runtime, path: &Path) -> Option<BlackboardSnapshot> {
    let (entries, intents) = parse_legacy_mixed_jsonl(path).ok()?;
    if entries.is_empty() && intents.is_empty() {
        return None;
    }
    let mem = InMemoryBlackboardStore::new();
    let board_res = rt.block_on(async {
        for entry in entries {
            let _ = mem.write(entry).await;
        }
        for claim in intents {
            let _ = mem.claim_intent(claim).await;
        }
        build_blackboard_snapshot(&mem).await
    });
    Some(match board_res {
        Ok(board) => build_snapshot_from_blackboard(
            BlackboardBackendKind::LegacyJsonl,
            Some(path.to_path_buf()),
            board,
        ),
        Err(err) => BlackboardSnapshot {
            backend: BlackboardBackendKind::LegacyJsonl,
            store_path: Some(path.to_path_buf()),
            load_error: Some(err.to_string()),
            ..BlackboardSnapshot::default()
        },
    })
}

/// Parses a user-supplied value string as JSON when it looks like structured JSON
/// (object/array/boolean/number/null), otherwise preserves it as a UTF-8 JSON string.
#[must_use]
pub fn parse_blackboard_value_input(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::String(String::new());
    }
    let looks_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || matches!(trimmed, "true" | "false" | "null")
        || trimmed.parse::<i64>().is_ok()
        || trimmed.parse::<f64>().is_ok();
    if looks_json && let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return parsed;
    }
    Value::String(trimmed.to_owned())
}

/// Writes or updates an entry through the real `SqliteWalStore` or `JsonlGitStore`.
/// If the target file is a legacy flat JSONL file, migrates its existing records cleanly
/// into real `JsonlGitStore` format first so backend `M04` readers can open it without errors.
#[allow(clippy::too_many_arguments)]
pub fn write_blackboard_entry(
    rt: &Runtime,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    key: &str,
    layer: BlackboardLayer,
    kind: BlackboardEntryKind,
    value_raw: &str,
    author: &str,
) -> Result<(PathBuf, u64), String> {
    let clean_key = key.trim();
    if clean_key.is_empty() {
        return Err("Blackboard key cannot be empty".to_owned());
    }
    let (backend, path) = resolve_writable_blackboard_store(workdir, session_dir)?;
    let store = match open_real_store(backend, &path) {
        Ok(s) => {
            let needs_legacy_migration = backend == BlackboardBackendKind::JsonlGit
                && path.is_file()
                && rt
                    .block_on(build_blackboard_snapshot(s.as_ref()))
                    .is_ok_and(|b| b.entries.is_empty() && b.intents.is_empty())
                && parse_legacy_mixed_jsonl(&path)
                    .is_ok_and(|(entries, intents)| !entries.is_empty() || !intents.is_empty());
            if needs_legacy_migration {
                drop(s);
                migrate_legacy_jsonl_to_real_store(rt, &path)?
            } else {
                s
            }
        }
        Err(_) if backend == BlackboardBackendKind::JsonlGit && path.is_file() => {
            migrate_legacy_jsonl_to_real_store(rt, &path)?
        }
        Err(e) => return Err(e),
    };
    let value = parse_blackboard_value_input(value_raw);
    let entry = BlackboardEntry::new(
        clean_key.to_owned(),
        layer,
        kind,
        value,
        AgentId::from_string(author.to_owned()),
    );
    let ver = rt
        .block_on(store.write(entry))
        .map_err(|e| format!("blackboard write failed: {e}"))?;
    Ok((path, ver))
}

fn migrate_legacy_jsonl_to_real_store(
    rt: &Runtime,
    path: &Path,
) -> Result<Arc<dyn BlackboardStore>, String> {
    let (entries, intents) = parse_legacy_mixed_jsonl(path)?;
    let tmp = path.with_extension("jsonl.migrating");
    let _ = std::fs::remove_file(&tmp);
    let migrated = JsonlGitStore::open(JsonlGitConfig::new(&tmp))
        .map_err(|e| format!("create migrated blackboard {}: {e}", tmp.display()))?;
    rt.block_on(async {
        for entry in entries {
            let _ = migrated.write(entry).await;
        }
        for claim in intents {
            let _ = migrated.claim_intent(claim).await;
        }
    });
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("replace legacy blackboard {}: {e}", path.display()))?;
    let reopened = JsonlGitStore::open(JsonlGitConfig::new(path))
        .map_err(|e| format!("reopen migrated blackboard {}: {e}", path.display()))?;
    Ok(Arc::new(reopened))
}

/// Deletes an entry from the active Blackboard store.
pub fn delete_blackboard_entry(
    rt: &Runtime,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    key: &str,
    author: &str,
) -> Result<bool, String> {
    let Some((backend, path)) = resolve_existing_blackboard_store(workdir, session_dir) else {
        return Ok(false);
    };
    let store = match open_real_store(backend, &path) {
        Ok(s) => {
            let needs_legacy_migration = backend == BlackboardBackendKind::JsonlGit
                && path.is_file()
                && rt
                    .block_on(build_blackboard_snapshot(s.as_ref()))
                    .is_ok_and(|b| b.entries.is_empty() && b.intents.is_empty())
                && parse_legacy_mixed_jsonl(&path)
                    .is_ok_and(|(entries, intents)| !entries.is_empty() || !intents.is_empty());
            if needs_legacy_migration {
                drop(s);
                migrate_legacy_jsonl_to_real_store(rt, &path)?
            } else {
                s
            }
        }
        Err(_) if backend == BlackboardBackendKind::JsonlGit && path.is_file() => {
            migrate_legacy_jsonl_to_real_store(rt, &path)?
        }
        Err(e) => return Err(e),
    };
    rt.block_on(store.delete(key, &AgentId::from_string(author.to_owned())))
        .map_err(|e| format!("blackboard delete failed: {e}"))
}

/// Moves an existing entry to a new layer (`Core` / `Working` / `Archive`) while preserving
/// its kind and structured JSON value.
pub fn move_blackboard_entry_layer(
    rt: &Runtime,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    key: &str,
    new_layer: BlackboardLayer,
    author: &str,
) -> Result<u64, String> {
    let Some((backend, path)) = resolve_existing_blackboard_store(workdir, session_dir) else {
        return Err("No active blackboard store found".to_owned());
    };
    let store = match open_real_store(backend, &path) {
        Ok(s) => {
            let needs_legacy_migration = backend == BlackboardBackendKind::JsonlGit
                && path.is_file()
                && rt
                    .block_on(build_blackboard_snapshot(s.as_ref()))
                    .is_ok_and(|b| b.entries.is_empty() && b.intents.is_empty())
                && parse_legacy_mixed_jsonl(&path)
                    .is_ok_and(|(entries, intents)| !entries.is_empty() || !intents.is_empty());
            if needs_legacy_migration {
                drop(s);
                migrate_legacy_jsonl_to_real_store(rt, &path)?
            } else {
                s
            }
        }
        Err(_) if backend == BlackboardBackendKind::JsonlGit && path.is_file() => {
            migrate_legacy_jsonl_to_real_store(rt, &path)?
        }
        Err(e) => return Err(e),
    };
    let existing = rt
        .block_on(store.read(key))
        .map_err(|e| format!("blackboard read failed: {e}"))?
        .ok_or_else(|| format!("Blackboard key '{key}' not found"))?;
    let updated = BlackboardEntry::new(
        existing.key,
        new_layer,
        existing.kind,
        existing.value,
        AgentId::from_string(author.to_owned()),
    );
    rt.block_on(store.write(updated))
        .map_err(|e| format!("blackboard move layer failed: {e}"))
}

/// Releases an active intent lease lock from the Blackboard store.
pub fn release_blackboard_intent(
    rt: &Runtime,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
    key: &str,
    owner: &str,
) -> Result<bool, String> {
    let Some((backend, path)) = resolve_existing_blackboard_store(workdir, session_dir) else {
        return Ok(false);
    };
    let store = open_real_store(backend, &path)?;
    rt.block_on(store.release_intent(key, &AgentId::from_string(owner.to_owned())))
        .map_err(|e| format!("release intent lock failed: {e}"))
}

/// Exports the interactive causal DAG HTML via `m04_state_blackboard::export_dag_html`
/// into `<session_dir>/blackboard-dag.html` (or workspace/temp fallback).
pub fn export_blackboard_dag_html_file(
    snapshot: &BlackboardSnapshot,
    workdir: Option<&Path>,
    session_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let dir = if let Some(sd) = session_dir {
        sd.to_path_buf()
    } else if let Some(wd) = workdir {
        wd.join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio-blackboard")
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create export dir {}: {e}", dir.display()))?;
    let out_path = dir.join("blackboard-dag.html");
    let html = export_dag_html(&snapshot.to_plugin_blackboard());
    std::fs::write(&out_path, html)
        .map_err(|e| format!("write {}: {e}", out_path.display()))?;
    Ok(out_path)
}

/// Formats a compact single-line human preview for any JSON blackboard value.
#[must_use]
pub fn format_blackboard_value_preview(value: &Value, max_chars: usize) -> String {
    let raw = match value {
        Value::String(s) => s.replace('\n', " ↵ "),
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(arr) => {
            if arr.is_empty() {
                "[]".to_owned()
            } else {
                serde_json::to_string(value).unwrap_or_else(|_| format!("[{} items]", arr.len()))
            }
        }
        Value::Object(map) => {
            if let Some(summary) = map
                .get("summary")
                .or_else(|| map.get("note"))
                .or_else(|| map.get("message"))
                .or_else(|| map.get("status"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let rest = map.len().saturating_sub(1);
                if rest > 0 {
                    format!("{summary}  (+{rest} fields)")
                } else {
                    summary.to_owned()
                }
            } else {
                serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
            }
        }
    };
    let mut chars = raw.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Pretty-prints a JSON value for the expanded Blackboard entry detail card.
#[must_use]
pub fn format_blackboard_value_pretty(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

/// Returns remaining lease seconds and remaining fraction `[0.0, 1.0]` for an `IntentClaim`.
#[must_use]
pub fn intent_remaining_ttl(claim: &IntentClaim, now: DateTime<Utc>) -> (i64, f32) {
    let elapsed = now
        .signed_duration_since(claim.acquired_at)
        .num_seconds()
        .max(0);
    let total = claim.lease_secs.min(i64::MAX as u64) as i64;
    let remaining = (total - elapsed).max(0);
    let ratio = if total <= 0 {
        0.0
    } else {
        (remaining as f32 / total as f32).clamp(0.0, 1.0)
    };
    (remaining, ratio)
}

/// Formats relative elapsed time concisely for blackboard cards (`just now`, `2m ago`, `3h ago`).
#[must_use]
pub fn format_relative_age(ts: DateTime<Utc>, now: DateTime<Utc>, locale: Locale) -> String {
    let secs = now.signed_duration_since(ts).num_seconds().max(0);
    if secs < 10 {
        return tr(locale, "just now", "刚刚").to_owned();
    }
    if secs < 60 {
        return match locale {
            Locale::EnUs => format!("{secs}s ago"),
            Locale::ZhCn => format!("{secs}秒前"),
        };
    }
    let mins = secs / 60;
    if mins < 60 {
        return match locale {
            Locale::EnUs => format!("{mins}m ago"),
            Locale::ZhCn => format!("{mins}分钟前"),
        };
    }
    let hours = mins / 60;
    if hours < 24 {
        return match locale {
            Locale::EnUs => format!("{hours}h ago"),
            Locale::ZhCn => format!("{hours}小时前"),
        };
    }
    let days = hours / 24;
    match locale {
        Locale::EnUs => format!("{days}d ago"),
        Locale::ZhCn => format!("{days}天前"),
    }
}

#[cfg(test)]
mod tests;
