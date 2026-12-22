//! Live state & native SQLite operations for the 3-layer pure-Rust GPUI
//! Asset Space Explorer (`PrimaryMode::Assets`) and Composer `@asset` mentions.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use qioqio_assets::{
    AssetDetail, AssetGraphQuery, AssetGraphResult, AssetKind, AssetLink, AssetMatrixQuery,
    AssetMatrixResult, AssetPathQuery, AssetPathResult, AssetQuery, AssetRecord, AssetScope,
    AssetSpacePaths, AssetStore, LinkAssetInput, LinkState, NewAssetInput, Sensitivity,
    StorageMode, UpdateAssetInput,
};

use crate::domain::{ToastLevel, is_image_path};
use crate::i18n::{Locale, tr};
use crate::infra::git::resolve_existing_dir;

use super::fact_cloud::GraphDragState;
use super::{DesktopStore, PrimaryMode};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssetViewMode {
    #[default]
    Card,
    List,
    Graph,
}

impl AssetViewMode {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Card => tr(locale, "Card", "卡片"),
            Self::List => tr(locale, "List", "列表"),
            Self::Graph => tr(locale, "Graph", "图谱"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssetGraphSubView {
    #[default]
    Topology,
    Matrix,
}

impl AssetGraphSubView {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Topology => tr(locale, "Topology", "拓扑"),
            Self::Matrix => tr(locale, "Matrix", "矩阵"),
        }
    }
}

pub const ASSET_GRAPH_NODE_W: f32 = 192.0;
pub const ASSET_GRAPH_NODE_H: f32 = 72.0;
pub const ASSET_GRAPH_COL_GAP: f32 = 120.0;
pub const ASSET_GRAPH_ROW_GAP: f32 = 38.0;
pub const ASSET_GRAPH_ORIGIN_X: f32 = 16.0;
pub const ASSET_GRAPH_ORIGIN_Y: f32 = 38.0;

/// Files strictly larger than 10 MiB trigger an explicit Copy vs Link confirmation modal on import.
pub const ASSET_LARGE_FILE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingLargeAssetImport {
    pub scope: AssetScope,
    pub files: Vec<(PathBuf, u64)>,
}

#[derive(Clone, Debug)]
pub struct AssetSpaceState {
    pub scope: AssetScope,
    pub kind_filter: Option<AssetKind>,
    pub view_mode: AssetViewMode,
    pub graph_subview: AssetGraphSubView,
    pub graph_pan: (f32, f32),
    pub graph_zoom: f32,
    pub graph_viewport_size: (f32, f32),
    pub graph_auto_fit_pending: bool,
    pub graph_user_transformed: bool,
    pub graph_rel_bar_open: bool,
    pub graph_node_offsets: HashMap<String, (f32, f32)>,
    pub graph_drag: GraphDragState,
    pub graph_hovered_node: Option<String>,
    pub graph_selected_link_id: Option<String>,
    pub graph_state_filter: Option<LinkState>,
    pub graph_rel_filter: Option<String>,
    pub search_query: String,
    pub search_sync_gen: u64,
    pub creating_asset_open: bool,
    pub pending_large_import: Option<PendingLargeAssetImport>,
    pub link_draft_open: bool,
    pub link_draft_src_id: Option<String>,
    pub items: Vec<AssetRecord>,
    pub graph_snapshot: Option<AssetGraphResult>,
    pub matrix_snapshot: Option<AssetMatrixResult>,
    pub path_source_id: Option<String>,
    pub path_result: Option<AssetPathResult>,
    pub selected_asset_id: Option<String>,
    pub selected_detail: Option<AssetDetail>,
    pub selected_asset_ids: HashSet<String>,
    pub selection_anchor_id: Option<String>,
    pub editing_asset_id: Option<String>,
    pub global_dir_override: Option<PathBuf>,
    pub project_dir_override: Option<PathBuf>,
    pub session_dir_override: Option<PathBuf>,
    pub last_error: Option<String>,
}

impl Default for AssetSpaceState {
    fn default() -> Self {
        Self {
            scope: AssetScope::Global,
            kind_filter: None,
            view_mode: AssetViewMode::Card,
            graph_subview: AssetGraphSubView::Topology,
            graph_pan: (32.0, 36.0),
            graph_zoom: 1.0,
            graph_viewport_size: (760.0, 420.0),
            graph_auto_fit_pending: true,
            graph_user_transformed: false,
            graph_rel_bar_open: false,
            graph_node_offsets: HashMap::new(),
            graph_drag: GraphDragState::Idle,
            graph_hovered_node: None,
            graph_selected_link_id: None,
            graph_state_filter: None,
            graph_rel_filter: None,
            search_query: String::new(),
            search_sync_gen: 0,
            creating_asset_open: false,
            pending_large_import: None,
            link_draft_open: false,
            link_draft_src_id: None,
            items: Vec::new(),
            graph_snapshot: None,
            matrix_snapshot: None,
            path_source_id: None,
            path_result: None,
            selected_asset_id: None,
            selected_detail: None,
            selected_asset_ids: HashSet::new(),
            selection_anchor_id: None,
            editing_asset_id: None,
            global_dir_override: None,
            project_dir_override: None,
            session_dir_override: None,
            last_error: None,
        }
    }
}

impl AssetSpaceState {
    pub fn reset_graph_layout(&mut self) {
        self.graph_node_offsets.clear();
        self.graph_pan = (16.0, 24.0);
        self.graph_zoom = 1.0;
        self.graph_auto_fit_pending = false;
        self.graph_user_transformed = true;
        self.graph_drag = GraphDragState::Idle;
        self.graph_selected_link_id = None;
    }

    /// Fits all graph nodes (preserving any custom drag offsets) into `graph_viewport_size`.
    pub fn fit_graph_layout(&mut self) {
        self.graph_drag = GraphDragState::Idle;
        self.graph_user_transformed = false;
        let Some(graph) = self.graph_snapshot.as_ref() else {
            self.graph_pan = (16.0, 24.0);
            self.graph_zoom = 1.0;
            return;
        };
        if graph.nodes.is_empty() {
            self.graph_pan = (16.0, 24.0);
            self.graph_zoom = 1.0;
            return;
        }
        let mut by_col: BTreeMap<usize, Vec<&qioqio_assets::AssetGraphNode>> = BTreeMap::new();
        for node in &graph.nodes {
            by_col.entry(node.depth).or_default().push(node);
        }
        let max_rows = by_col.values().map(Vec::len).max().unwrap_or(1);
        let total_h = max_rows as f32 * (ASSET_GRAPH_NODE_H + ASSET_GRAPH_ROW_GAP)
            - ASSET_GRAPH_ROW_GAP;
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (col_idx, (_depth, col_nodes)) in by_col.into_iter().enumerate() {
            let col_x = ASSET_GRAPH_ORIGIN_X
                + col_idx as f32 * (ASSET_GRAPH_NODE_W + ASSET_GRAPH_COL_GAP);
            let col_h = col_nodes.len() as f32 * (ASSET_GRAPH_NODE_H + ASSET_GRAPH_ROW_GAP)
                - ASSET_GRAPH_ROW_GAP;
            let y_pad = ((total_h - col_h) * 0.5).max(0.0);
            // Include band header space
            min_x = min_x.min(col_x - 14.0);
            min_y = min_y.min(ASSET_GRAPH_ORIGIN_Y - 26.0);
            max_x = max_x.max(col_x + ASSET_GRAPH_NODE_W + 14.0);
            max_y = max_y.max(ASSET_GRAPH_ORIGIN_Y - 26.0 + (total_h + 36.0).max(ASSET_GRAPH_NODE_H + 40.0));
            for (row_idx, node) in col_nodes.into_iter().enumerate() {
                let (dx, dy) = self.graph_node_offsets.get(&node.id).copied().unwrap_or((0.0, 0.0));
                let x = col_x + dx;
                let y = ASSET_GRAPH_ORIGIN_Y + y_pad + row_idx as f32 * (ASSET_GRAPH_NODE_H + ASSET_GRAPH_ROW_GAP) + dy;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + ASSET_GRAPH_NODE_W);
                max_y = max_y.max(y + ASSET_GRAPH_NODE_H);
            }
        }
        let world_w = (max_x - min_x).max(ASSET_GRAPH_NODE_W);
        let world_h = (max_y - min_y).max(ASSET_GRAPH_NODE_H);
        let vw = self.graph_viewport_size.0.max(260.0);
        let vh = self.graph_viewport_size.1.max(200.0);
        let margin = 20.0;
        let zx = (vw - margin * 2.0).max(120.0) / world_w;
        let zy = (vh - margin * 2.0).max(120.0) / world_h;
        let next_zoom = zx.min(zy).clamp(0.45, 1.25);
        self.graph_zoom = next_zoom;
        let fitted_w = world_w * next_zoom;
        let fitted_h = world_h * next_zoom;
        let offset_x = ((vw - fitted_w) * 0.5).max(margin);
        let offset_y = ((vh - fitted_h) * 0.5).max(margin);
        self.graph_pan = (offset_x - min_x * next_zoom, offset_y - min_y * next_zoom);
    }

    /// Zooms the 2D topology canvas around `anchor_local` (relative to canvas viewport origin).
    pub fn zoom_graph_at(&mut self, factor: f32, anchor_local: (f32, f32)) {
        let old_zoom = self.graph_zoom.clamp(0.45, 1.85);
        let new_zoom = (old_zoom * factor).clamp(0.45, 1.85);
        if (new_zoom - old_zoom).abs() < 1e-4 {
            return;
        }
        let wx = (anchor_local.0 - self.graph_pan.0) / old_zoom;
        let wy = (anchor_local.1 - self.graph_pan.1) / old_zoom;
        self.graph_zoom = new_zoom;
        self.graph_user_transformed = true;
        self.graph_pan = (
            anchor_local.0 - wx * new_zoom,
            anchor_local.1 - wy * new_zoom,
        );
    }

    /// Zooms the 2D topology canvas by an additive `delta` anchored at the viewport center.
    pub fn zoom_graph_center(&mut self, delta: f32) {
        let old_zoom = self.graph_zoom.clamp(0.45, 1.85);
        let target_zoom = (old_zoom + delta).clamp(0.45, 1.85);
        let anchor = (
            self.graph_viewport_size.0.max(280.0) * 0.5,
            self.graph_viewport_size.1.max(240.0) * 0.5,
        );
        self.zoom_graph_at(target_zoom / old_zoom, anchor);
    }

    /// Computes upstream and downstream connected nodes from `anchor_id` for live hover highlighting.
    #[must_use]
    pub fn connected_neighborhood(&self, anchor_id: &str) -> HashSet<String> {
        let mut visited = HashSet::new();
        visited.insert(anchor_id.to_owned());
        let Some(graph) = self.graph_snapshot.as_ref() else {
            return visited;
        };
        let mut queue = VecDeque::new();
        queue.push_back(anchor_id.to_owned());
        while let Some(cur) = queue.pop_front() {
            for e in &graph.edges {
                if let Some(st) = self.graph_state_filter
                    && e.state != st
                {
                    continue;
                }
                if let Some(rf) = self.graph_rel_filter.as_deref()
                    && e.rel != rf
                {
                    continue;
                }
                if e.src_id == cur && visited.insert(e.dst_id.clone()) {
                    queue.push_back(e.dst_id.clone());
                } else if e.dst_id == cur && visited.insert(e.src_id.clone()) {
                    queue.push_back(e.src_id.clone());
                }
            }
        }
        visited
    }
}

fn infer_asset_kind_from_path(path: &Path) -> AssetKind {
    let path_str = path.display().to_string();
    if is_image_path(&path_str) {
        return AssetKind::Image;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown" | "txt" | "pdf" | "rst" | "adoc" | "html" | "htm" | "doc" | "docx" | "rtf") => {
            AssetKind::Document
        }
        _ => AssetKind::File,
    }
}

fn infer_mime_type_from_path(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" | "rst" => "text/plain",
        "json" => "application/json",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        _ => return None,
    };
    Some(mime.to_owned())
}

impl DesktopStore {
    pub fn open_assets_explorer(&mut self, timeline_scroll_y: f32) {
        self.refresh_assets_snapshot();
        if self.primary_mode != PrimaryMode::Assets {
            self.navigate_to_mode(PrimaryMode::Assets, timeline_scroll_y, false);
        }
    }

    pub fn close_assets_explorer(&mut self) {
        if self.primary_mode == PrimaryMode::Assets && self.navigate_page_back().is_none() {
            self.primary_mode = PrimaryMode::Workspace;
        }
    }

    pub fn reset_assets_transient_selection(&mut self) {
        self.assets.selected_asset_id = None;
        self.assets.selected_detail = None;
        self.assets.selected_asset_ids.clear();
        self.assets.selection_anchor_id = None;
        self.assets.editing_asset_id = None;
        self.assets.creating_asset_open = false;
        self.assets.pending_large_import = None;
        self.assets.link_draft_open = false;
        self.assets.link_draft_src_id = None;
        self.assets.path_source_id = None;
        self.assets.path_result = None;
        self.assets.graph_hovered_node = None;
        self.assets.graph_selected_link_id = None;
        self.assets.graph_drag = GraphDragState::Idle;
        self.assets.graph_node_offsets.clear();
        self.assets.last_error = None;
    }

    pub fn set_assets_scope(&mut self, scope: AssetScope) {
        if self.assets.scope != scope {
            self.assets.scope = scope;
            self.reset_assets_transient_selection();
            self.assets.graph_state_filter = None;
            self.assets.graph_rel_filter = None;
            self.assets.reset_graph_layout();
            self.assets.graph_auto_fit_pending = true;
        }
        self.refresh_assets_snapshot();
    }

    pub fn set_assets_kind_filter(&mut self, kind: Option<AssetKind>) {
        self.assets.kind_filter = kind;
        self.refresh_assets_snapshot();
    }

    pub fn set_assets_view_mode(&mut self, mode: AssetViewMode) {
        let entering_graph = self.assets.view_mode != AssetViewMode::Graph && mode == AssetViewMode::Graph;
        self.assets.view_mode = mode;
        if mode == AssetViewMode::Graph && self.assets.graph_snapshot.is_none() {
            self.refresh_assets_snapshot();
        }
        if entering_graph && self.assets.graph_node_offsets.is_empty() {
            self.assets.graph_auto_fit_pending = true;
            self.assets.fit_graph_layout();
        }
    }

    pub fn set_assets_graph_subview(&mut self, subview: AssetGraphSubView) {
        let entering_topology = self.assets.graph_subview != AssetGraphSubView::Topology
            && subview == AssetGraphSubView::Topology;
        self.assets.graph_subview = subview;
        if entering_topology && self.assets.graph_node_offsets.is_empty() {
            self.assets.graph_auto_fit_pending = true;
        }
    }

    pub fn set_assets_path_source(&mut self, asset_id: Option<String>) {
        self.assets.path_source_id = asset_id;
        self.recompute_assets_path();
    }

    pub fn set_assets_graph_state_filter(&mut self, state: Option<LinkState>) {
        self.assets.graph_state_filter = state;
        self.recompute_assets_path();
    }

    pub fn set_assets_graph_rel_filter(&mut self, rel: Option<String>) {
        self.assets.graph_rel_filter = rel;
        self.recompute_assets_path();
    }

    pub fn recompute_assets_path(&mut self) {
        let (Some(src), Some(dst)) = (
            self.assets.path_source_id.as_deref(),
            self.assets.selected_asset_id.as_deref(),
        ) else {
            self.assets.path_result = None;
            return;
        };
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            self.assets.path_result = None;
            return;
        };
        if !AssetSpacePaths::db_path(&dir).exists() {
            self.assets.path_result = None;
            return;
        }
        let mut q = AssetPathQuery::new(src, dst);
        if let Some(st) = self.assets.graph_state_filter {
            q.states = vec![st];
        } else {
            q.exclude_states = vec![LinkState::Failed, LinkState::Obsolete];
        }
        if let Some(ref rel) = self.assets.graph_rel_filter {
            q.rels = vec![rel.clone()];
        }
        self.assets.path_result = AssetStore::open(&dir, scope)
            .and_then(|store| store.shortest_path(&q))
            .ok();
    }

    #[must_use]
    pub fn asset_title_by_id(&self, asset_id: &str) -> Option<String> {
        if let Some(graph) = self.assets.graph_snapshot.as_ref()
            && let Some(node) = graph.nodes.iter().find(|n| n.id == asset_id)
        {
            return Some(node.title.clone());
        }
        if let Some(rec) = self.assets.items.iter().find(|r| r.id == asset_id) {
            return Some(rec.title.clone());
        }
        if let Some(detail) = self.assets.selected_detail.as_ref()
            && detail.asset.id == asset_id
        {
            return Some(detail.asset.title.clone());
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_inline_asset(
        &mut self,
        kind: AssetKind,
        title: String,
        summary: String,
        content: String,
        tags: Vec<String>,
        sensitivity: Sensitivity,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let trimmed_title = title.trim().to_owned();
        if trimmed_title.is_empty() {
            let msg = tr(locale, "Asset title cannot be empty", "资产标题不能为空").to_owned();
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Failed to create asset", "创建资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to create asset", "创建资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        let mut input = NewAssetInput::inline(kind, &trimmed_title, content);
        input.summary = summary.trim().to_owned();
        input.tags = tags;
        input.sensitivity = sensitivity;
        match AssetStore::open(&dir, scope).and_then(|store| store.put(input)) {
            Ok(record) => {
                self.assets.last_error = None;
                self.assets.creating_asset_open = false;
                self.assets.selected_asset_id = Some(record.id.clone());
                self.refresh_assets_snapshot();
                self.select_asset(Some(record.id.clone()));
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset created", "资产已创建"),
                    Some(record.title.clone()),
                );
                Ok(record)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to create asset", "创建资产失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    pub fn upsert_asset_link(
        &mut self,
        src_id: &str,
        rel: &str,
        dst_id: &str,
        state: LinkState,
        note: String,
    ) -> Result<AssetLink, String> {
        let locale = self.active_locale();
        let clean_rel = rel.trim();
        if clean_rel.is_empty() {
            let msg = tr(locale, "Relation label cannot be empty", "关系类型不能为空").to_owned();
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        }
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        let input = LinkAssetInput {
            src_id: src_id.to_owned(),
            rel: clean_rel.to_owned(),
            dst_id: dst_id.to_owned(),
            state,
            evidence_asset_id: None,
            note: note.trim().to_owned(),
        };
        match AssetStore::open(&dir, scope).and_then(|store| store.link(input)) {
            Ok(link) => {
                self.assets.last_error = None;
                self.assets.link_draft_open = false;
                self.assets.link_draft_src_id = None;
                self.refresh_assets_snapshot();
                self.recompute_assets_path();
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset link saved", "资产关联已保存"),
                    Some(format!("{} · {}", link.rel, link.state.as_str())),
                );
                Ok(link)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to save link", "保存关联失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    pub fn update_asset_link_state(
        &mut self,
        link_id: &str,
        next_state: LinkState,
    ) -> Result<AssetLink, String> {
        let existing = self
            .assets
            .graph_snapshot
            .as_ref()
            .and_then(|g| g.edges.iter().find(|e| e.id == link_id).cloned())
            .or_else(|| {
                self.assets.selected_detail.as_ref().and_then(|d| {
                    d.outbound_links
                        .iter()
                        .chain(d.inbound_links.iter())
                        .find(|e| e.id == link_id)
                        .cloned()
                })
            });
        let Some(link) = existing else {
            let msg = format!("asset link '{link_id}' not found in active snapshot");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        let updated =
            self.upsert_asset_link(&link.src_id, &link.rel, &link.dst_id, next_state, link.note)?;
        if self.assets.graph_selected_link_id.as_deref() == Some(link_id) {
            self.assets.graph_selected_link_id = Some(updated.id.clone());
        }
        Ok(updated)
    }

    pub fn delete_asset_link(&mut self, link_id: &str) -> Result<(), String> {
        let locale = self.active_locale();
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            return Err(msg);
        };
        match AssetStore::open(&dir, scope).and_then(|store| store.delete_link(link_id)) {
            Ok(()) => {
                self.assets.last_error = None;
                if self.assets.graph_selected_link_id.as_deref() == Some(link_id) {
                    self.assets.graph_selected_link_id = None;
                }
                self.refresh_assets_snapshot();
                self.recompute_assets_path();
                self.push_toast(
                    ToastLevel::Info,
                    tr(locale, "Asset link removed", "已删除资产关联"),
                    None,
                );
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to remove link", "删除关联失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    pub fn set_assets_search_query(&mut self, query: impl Into<String>) {
        self.assets.search_query = query.into();
        self.refresh_assets_snapshot();
    }

    #[must_use]
    pub fn resolved_asset_dir(&self, scope: AssetScope) -> Option<PathBuf> {
        match scope {
            AssetScope::Global => {
                if let Some(ref dir) = self.assets.global_dir_override {
                    return Some(dir.clone());
                }
            }
            AssetScope::Project => {
                if let Some(ref dir) = self.assets.project_dir_override {
                    return Some(dir.clone());
                }
            }
            AssetScope::Session => {
                if let Some(ref dir) = self.assets.session_dir_override {
                    return Some(dir.clone());
                }
            }
        }

        let active_proj = self.active_project();
        let project_root = active_proj
            .filter(|p| !p.is_remote())
            .and_then(|p| resolve_existing_dir(&p.root_path));
        let project_id = active_proj.map(|p| p.id.as_str());
        let session_dir = self.active_thread_session_dir();

        AssetSpacePaths::resolve(project_root.as_deref(), project_id, session_dir.as_deref())
            .ok()
            .and_then(|paths| paths.dir_for(scope).map(Path::to_path_buf))
    }

    #[must_use]
    pub fn is_asset_showcase_active(&self) -> bool {
        self.assets
            .session_dir_override
            .as_deref()
            .and_then(|p| p.to_str())
            .is_some_and(|s| s.contains("qioqio-dev-asset-showcase-"))
    }

    #[must_use]
    pub fn collect_asset_space_env_vars(
        &self,
        project_root: Option<&Path>,
        project_id: Option<&str>,
    ) -> Vec<(String, String)> {
        let mut vars = Vec::new();
        let resolved = AssetSpacePaths::resolve(project_root, project_id, None).ok();
        // Never leak the isolated Developer Showcase temp sandbox overrides into live turns.
        let ignore_overrides = self.is_asset_showcase_active();
        let global_override = (!ignore_overrides)
            .then_some(self.assets.global_dir_override.as_deref())
            .flatten();
        let project_override = (!ignore_overrides)
            .then_some(self.assets.project_dir_override.as_deref())
            .flatten();
        let session_override = (!ignore_overrides)
            .then_some(self.assets.session_dir_override.as_deref())
            .flatten();
        if let Some(global_dir) = global_override
            .or_else(|| resolved.as_ref().map(|p| p.global_dir.as_path()))
        {
            vars.push((
                "QIOQIO_ASSETS_GLOBAL_DIR".to_owned(),
                global_dir.display().to_string(),
            ));
        }
        if let Some(project_dir) = project_override
            .or_else(|| resolved.as_ref().and_then(|p| p.project_dir.as_deref()))
        {
            vars.push((
                "QIOQIO_ASSETS_PROJECT_DIR".to_owned(),
                project_dir.display().to_string(),
            ));
        }
        if let Some(session_dir) = session_override {
            vars.push((
                "QIOQIO_ASSET_SESSION_DIR".to_owned(),
                session_dir.display().to_string(),
            ));
        }
        vars
    }

    #[must_use]
    pub fn selected_asset_local_path(&self) -> Option<PathBuf> {
        let detail = self.assets.selected_detail.as_ref()?;
        if let Some(ref resolved) = detail.resolved_local_path {
            return Some(resolved.clone());
        }
        let root = self.resolved_asset_dir(detail.asset.scope)?;
        detail.asset.resolved_local_path(&root)
    }

    pub fn refresh_assets_snapshot(&mut self) {
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            self.assets.items.clear();
            self.assets.graph_snapshot = None;
            self.assets.matrix_snapshot = None;
            self.reset_assets_transient_selection();
            return;
        };
        if !AssetSpacePaths::db_path(&dir).exists() {
            self.assets.items.clear();
            self.assets.graph_snapshot = None;
            self.assets.matrix_snapshot = None;
            self.reset_assets_transient_selection();
            return;
        }
        let query = AssetQuery {
            query: self.assets.search_query.clone(),
            kind: self.assets.kind_filter,
            status: None,
            tags: Vec::new(),
            sensitivity: None,
            limit: 250,
        };
        let graph_query = AssetGraphQuery {
            kind: self.assets.kind_filter,
            ..Default::default()
        };
        let matrix_query = AssetMatrixQuery {
            src_kind: self.assets.kind_filter,
            dst_kind: self.assets.kind_filter,
            rel: None,
            state: None,
            include_unlinked_pairs: true,
        };
        match AssetStore::open(&dir, scope).and_then(|store| {
            let items = store.search(&query)?;
            let graph = store.graph(&graph_query)?;
            let matrix = store.matrix(&matrix_query)?;
            Ok((items, graph, matrix))
        }) {
            Ok((items, graph, matrix)) => {
                let valid_ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
                let valid_edge_ids: HashSet<&str> =
                    graph.edges.iter().map(|e| e.id.as_str()).collect();
                if self
                    .assets
                    .graph_selected_link_id
                    .as_deref()
                    .is_some_and(|lid| !valid_edge_ids.contains(lid))
                {
                    self.assets.graph_selected_link_id = None;
                }
                if self
                    .assets
                    .path_source_id
                    .as_deref()
                    .is_some_and(|src| !valid_ids.contains(src))
                {
                    self.assets.path_source_id = None;
                    self.assets.path_result = None;
                }
                let valid_item_ids: HashSet<&str> =
                    items.iter().map(|i| i.id.as_str()).collect();
                self.assets
                    .selected_asset_ids
                    .retain(|id| valid_item_ids.contains(id.as_str()));
                if self
                    .assets
                    .selection_anchor_id
                    .as_deref()
                    .is_some_and(|id| !valid_item_ids.contains(id))
                {
                    self.assets.selection_anchor_id = None;
                }
                let keep_id = self
                    .assets
                    .selected_asset_id
                    .clone()
                    .filter(|id| valid_ids.contains(id.as_str()));
                self.assets.items = items;
                self.assets.graph_snapshot = Some(graph);
                self.assets.matrix_snapshot = Some(matrix);
                self.assets.last_error = None;
                if self.assets.selected_asset_ids.len() > 1 {
                    self.assets.selected_asset_id = None;
                    self.assets.selected_detail = None;
                    self.assets.editing_asset_id = None;
                } else if let Some(id) = keep_id {
                    self.select_asset(Some(id));
                } else {
                    self.assets.selected_asset_id = None;
                    self.assets.selected_detail = None;
                    self.assets.editing_asset_id = None;
                    self.assets.path_result = None;
                }
            }
            Err(err) => {
                self.assets.items.clear();
                self.assets.graph_snapshot = None;
                self.assets.matrix_snapshot = None;
                self.assets.path_result = None;
                self.assets.selected_detail = None;
                self.assets.last_error = Some(err.to_string());
            }
        }
    }

    pub fn select_asset(&mut self, asset_id: Option<String>) {
        if self.assets.selected_asset_id != asset_id {
            self.assets.editing_asset_id = None;
            self.assets.link_draft_open = false;
            self.assets.link_draft_src_id = None;
        }
        self.assets.selected_asset_ids.clear();
        if let Some(ref id) = asset_id {
            self.assets.selection_anchor_id = Some(id.clone());
        } else {
            self.assets.selection_anchor_id = None;
        }
        self.assets.selected_asset_id = asset_id.clone();
        let Some(id) = asset_id else {
            self.assets.selected_detail = None;
            self.assets.editing_asset_id = None;
            self.assets.link_draft_open = false;
            self.assets.link_draft_src_id = None;
            self.assets.path_result = None;
            return;
        };
        let scope = self.assets.scope;
        let Some(dir) = self.resolved_asset_dir(scope) else {
            self.assets.selected_detail = None;
            return;
        };
        if !AssetSpacePaths::db_path(&dir).exists() {
            self.assets.selected_detail = None;
            return;
        }
        match AssetStore::open(&dir, scope).and_then(|store| store.get_detail(&id)) {
            Ok(detail) => {
                self.assets.selected_detail = Some(detail);
                self.assets.last_error = None;
                self.recompute_assets_path();
            }
            Err(err) => {
                self.assets.selected_detail = None;
                self.assets.path_result = None;
                self.assets.last_error = Some(err.to_string());
            }
        }
    }

    pub fn import_local_asset(
        &mut self,
        path: &Path,
        storage_mode: StorageMode,
        sensitivity: Sensitivity,
    ) -> Result<AssetRecord, String> {
        self.import_local_asset_in_scope(self.assets.scope, path, storage_mode, sensitivity)
    }

    pub fn import_local_asset_in_scope(
        &mut self,
        scope: AssetScope,
        path: &Path,
        storage_mode: StorageMode,
        sensitivity: Sensitivity,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset import failed", "资产导入失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };

        let kind = infer_asset_kind_from_path(path);
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("imported-asset")
            .to_owned();
        let mime_type = infer_mime_type_from_path(path);

        let mut input = match storage_mode {
            StorageMode::ManagedBlob => NewAssetInput::managed_blob_file(kind, &title, path),
            StorageMode::ExternalRef => NewAssetInput::external_ref(kind, &title, path),
            StorageMode::Inline => {
                let msg =
                    "import_local_asset requires ManagedBlob or ExternalRef storage mode".to_owned();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Asset import failed", "资产导入失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };
        input.mime_type = mime_type;
        input.sensitivity = sensitivity;

        match AssetStore::open(&dir, scope).and_then(|store| store.put(input)) {
            Ok(record) => {
                self.assets.last_error = None;
                if self.assets.scope == scope {
                    self.assets.selected_asset_id = Some(record.id.clone());
                    self.refresh_assets_snapshot();
                    self.select_asset(Some(record.id.clone()));
                }
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset imported", "资产已导入"),
                    Some(record.title.clone()),
                );
                Ok(record)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Asset import failed", "资产导入失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    /// Default import entry for Assets UI (file picker & drag-and-drop):
    /// - Files `<= 10 MiB` are imported immediately as managed copies (`StorageMode::ManagedBlob`).
    /// - Files `> 10 MiB` pause in `pending_large_import` so the user can choose Link (`ExternalRef`)
    ///   or Copy (`ManagedBlob`).
    pub fn import_local_assets_with_large_file_guard(&mut self, paths: Vec<PathBuf>) {
        let scope = self.assets.scope;
        let mut small_files = Vec::new();
        let mut large_files = Vec::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if size > ASSET_LARGE_FILE_THRESHOLD_BYTES {
                large_files.push((path, size));
            } else {
                small_files.push(path);
            }
        }
        for path in small_files {
            let _ = self.import_local_asset_in_scope(
                scope,
                &path,
                StorageMode::ManagedBlob,
                Sensitivity::Normal,
            );
        }
        if !large_files.is_empty() {
            match self.assets.pending_large_import.as_mut() {
                Some(pending) if pending.scope == scope => {
                    for (path, size) in large_files {
                        if !pending.files.iter().any(|(p, _)| p == &path) {
                            pending.files.push((path, size));
                        }
                    }
                }
                _ => {
                    self.assets.pending_large_import = Some(PendingLargeAssetImport {
                        scope,
                        files: large_files,
                    });
                }
            }
        }
    }

    pub fn resolve_pending_large_asset_import(&mut self, storage_mode: StorageMode) {
        let Some(pending) = self.assets.pending_large_import.take() else {
            return;
        };
        for (path, _) in pending.files {
            if path.is_file() {
                let _ = self.import_local_asset_in_scope(
                    pending.scope,
                    &path,
                    storage_mode,
                    Sensitivity::Normal,
                );
            }
        }
    }

    pub fn cancel_pending_large_asset_import(&mut self) {
        self.assets.pending_large_import = None;
    }

    pub fn start_editing_asset(&mut self, asset_id: &str) {
        if self.assets.selected_asset_id.as_deref() != Some(asset_id) {
            self.select_asset(Some(asset_id.to_owned()));
        }
        if self.assets.selected_detail.is_some() {
            self.assets.editing_asset_id = Some(asset_id.to_owned());
        }
    }

    pub fn cancel_editing_asset(&mut self) {
        self.assets.editing_asset_id = None;
    }

    pub fn delete_asset(&mut self, scope: AssetScope, asset_id: &str) -> Result<(), String> {
        self.delete_asset_with_options(scope, asset_id, false)
    }

    pub fn delete_asset_with_options(
        &mut self,
        scope: AssetScope,
        asset_id: &str,
        delete_source_file: bool,
    ) -> Result<(), String> {
        let locale = self.active_locale();
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to delete asset", "删除资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        if !AssetSpacePaths::db_path(&dir).exists() {
            let msg = format!("asset store not initialized for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to delete asset", "删除资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }
        let store = match AssetStore::open(&dir, scope) {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to delete asset", "删除资产失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };
        let existing = store.get(asset_id).ok();
        let title_hint = existing.as_ref().map(|r| r.title.clone()).or_else(|| {
            self.assets
                .items
                .iter()
                .find(|i| i.id == asset_id)
                .map(|i| i.title.clone())
        });
        let is_ext_ref = existing
            .as_ref()
            .is_some_and(|r| r.storage_mode == StorageMode::ExternalRef);
        let ext_path = existing
            .as_ref()
            .filter(|r| r.storage_mode == StorageMode::ExternalRef)
            .and_then(|r| r.external_path.as_deref())
            .map(PathBuf::from);
        match store.delete(asset_id) {
            Ok(()) => {
                let mut source_removal_note: Option<String> = None;
                let mut source_removal_err: Option<String> = None;
                if delete_source_file
                    && let Some(ref p) = ext_path
                {
                    match selection::remove_external_source_file(p) {
                        Ok(selection::ExternalFileRemoval::MovedToTrash) => {
                            source_removal_note = Some(
                                tr(locale, "Original file moved to Trash", "磁盘原文件已移入回收站")
                                    .to_owned(),
                            );
                        }
                        Ok(selection::ExternalFileRemoval::DeletedPermanently) => {
                            source_removal_note = Some(
                                tr(locale, "Original file deleted from disk", "磁盘原文件已删除")
                                    .to_owned(),
                            );
                        }
                        Ok(selection::ExternalFileRemoval::AlreadyMissing) => {}
                        Err(err) => {
                            source_removal_err = Some(err);
                        }
                    }
                }
                self.assets.last_error = source_removal_err.clone();
                self.assets.selected_asset_ids.remove(asset_id);
                if self.assets.selected_asset_id.as_deref() == Some(asset_id) {
                    self.assets.selected_asset_id = None;
                    self.assets.selected_detail = None;
                }
                if self.assets.editing_asset_id.as_deref() == Some(asset_id) {
                    self.assets.editing_asset_id = None;
                }
                if self.assets.path_source_id.as_deref() == Some(asset_id) {
                    self.assets.path_source_id = None;
                    self.assets.path_result = None;
                }
                self.assets.graph_node_offsets.remove(asset_id);
                self.refresh_assets_snapshot();
                let toast_title = if is_ext_ref && !delete_source_file {
                    tr(locale, "Asset link removed", "已移除资产引用")
                } else {
                    tr(locale, "Asset deleted", "已删除资产")
                };
                let toast_detail = match (title_hint, source_removal_err.or(source_removal_note)) {
                    (Some(t), Some(n)) => Some(format!("{t} · {n}")),
                    (Some(t), None) => Some(t),
                    (None, Some(n)) => Some(n),
                    (None, None) => None,
                };
                self.push_toast(ToastLevel::Info, toast_title, toast_detail);
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to delete asset", "删除资产失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_asset_metadata(
        &mut self,
        scope: AssetScope,
        asset_id: &str,
        title: String,
        summary: String,
        tags: Vec<String>,
        inline_text: Option<String>,
        mark_secret: bool,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let trimmed_title = title.trim().to_owned();
        if trimmed_title.is_empty() {
            let msg = tr(locale, "Asset title cannot be empty", "资产标题不能为空").to_owned();
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Failed to save asset", "保存资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }
        let Some(dir) = self.resolved_asset_dir(scope) else {
            let msg = format!("no asset directory available for scope '{scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Failed to save asset", "保存资产失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        let input = UpdateAssetInput {
            id: asset_id.to_owned(),
            title: Some(trimmed_title),
            summary: Some(summary),
            inline_text: inline_text.map(Some),
            mime_type: None,
            attrs_json: None,
            tags: Some(tags),
            status: None,
            sensitivity: mark_secret.then_some(Sensitivity::Secret),
        };
        match AssetStore::open(&dir, scope).and_then(|store| store.update(input)) {
            Ok(updated) => {
                self.assets.last_error = None;
                self.assets.editing_asset_id = None;
                self.refresh_assets_snapshot();
                if self.assets.scope == scope {
                    self.select_asset(Some(updated.id.clone()));
                }
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset updated", "资产已更新"),
                    Some(updated.title.clone()),
                );
                Ok(updated)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Failed to save asset", "保存资产失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    pub fn open_asset_externally(&mut self, path: &Path) {
        let locale = self.active_locale();
        if !path.exists() {
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Asset file not found on disk", "磁盘上未找到该资产文件"),
                Some(path.display().to_string()),
            );
            return;
        }
        #[cfg(target_os = "macos")]
        let res = std::process::Command::new("open").arg(path).spawn();
        #[cfg(target_os = "windows")]
        let res = std::process::Command::new("explorer").arg(path).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let res = std::process::Command::new("xdg-open").arg(path).spawn();
        match res {
            Ok(_) => self.push_toast(
                ToastLevel::Info,
                tr(locale, "Opened asset file", "已打开资产文件"),
                Some(path.display().to_string()),
            ),
            Err(_) => self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Could not launch system viewer", "无法调用系统应用打开"),
                Some(path.display().to_string()),
            ),
        }
    }

    pub fn reveal_asset_in_folder(&mut self, path: &Path) {
        let locale = self.active_locale();
        let target = if path.is_dir() {
            path.to_path_buf()
        } else if let Some(parent) = path.parent().filter(|p| p.exists()) {
            parent.to_path_buf()
        } else {
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Asset folder not found", "未找到资产所在目录"),
                Some(path.display().to_string()),
            );
            return;
        };
        #[cfg(target_os = "macos")]
        let res = std::process::Command::new("open").arg(&target).spawn();
        #[cfg(target_os = "windows")]
        let res = std::process::Command::new("explorer").arg(&target).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let res = std::process::Command::new("xdg-open").arg(&target).spawn();
        match res {
            Ok(_) => self.push_toast(
                ToastLevel::Info,
                tr(locale, "Opened containing folder", "已打开所在文件夹"),
                Some(target.display().to_string()),
            ),
            Err(_) => self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Folder path", "目录路径"),
                Some(target.display().to_string()),
            ),
        }
    }

    pub fn promote_selected_asset(&mut self, target_scope: AssetScope) -> Result<AssetRecord, String> {
        let locale = self.active_locale();
        let source_scope = self.assets.scope;
        let Some(asset_id) = self.assets.selected_asset_id.clone() else {
            let msg = "no asset selected for promotion".to_owned();
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        self.promote_asset_by_id(source_scope, &asset_id, target_scope)
    }

    pub fn promote_asset_by_id(
        &mut self,
        source_scope: AssetScope,
        asset_id: &str,
        target_scope: AssetScope,
    ) -> Result<AssetRecord, String> {
        let locale = self.active_locale();

        let Some(source_dir) = self.resolved_asset_dir(source_scope) else {
            let msg = format!("no asset directory available for source scope '{source_scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };
        if !AssetSpacePaths::db_path(&source_dir).exists() {
            let msg = format!("asset store not initialized for scope '{source_scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }

        let source_store = match AssetStore::open(&source_dir, source_scope) {
            Ok(store) => store,
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Asset promotion failed", "资产晋升失败"),
                    Some(msg.clone()),
                );
                return Err(msg);
            }
        };

        let asset = match self
            .assets
            .selected_detail
            .as_ref()
            .filter(|d| d.asset.scope == source_scope && d.asset.id == asset_id)
            .map(|d| d.asset.clone())
        {
            Some(record) => record,
            None => match source_store.get(asset_id) {
                Ok(record) => record,
                Err(err) => {
                    let msg = err.to_string();
                    self.assets.last_error = Some(msg.clone());
                    self.push_toast(
                        ToastLevel::Error,
                        tr(locale, "Asset promotion failed", "资产晋升失败"),
                        Some(msg.clone()),
                    );
                    return Err(msg);
                }
            },
        };

        // Hard UI/state-layer safety gate mirroring `AssetStore::promote_to`:
        // Secret assets are strictly confined to their owning scope and never promoted.
        if asset.sensitivity == Sensitivity::Secret {
            let msg = format!(
                "promotion of secret asset '{}' to '{}' is strictly forbidden",
                asset.id,
                target_scope.as_str()
            );
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(
                    locale,
                    "Cannot promote secret asset",
                    "禁止将敏感资产晋升到更高作用域",
                ),
                Some(msg.clone()),
            );
            return Err(msg);
        }

        if !source_scope.can_promote_to(target_scope) {
            let msg = format!(
                "cannot promote asset '{}' from scope '{}' to '{}'",
                asset.id, source_scope, target_scope
            );
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        }

        let Some(target_dir) = self.resolved_asset_dir(target_scope) else {
            let msg = format!("no asset directory available for target scope '{target_scope}'");
            self.assets.last_error = Some(msg.clone());
            self.push_toast(
                ToastLevel::Error,
                tr(locale, "Asset promotion failed", "资产晋升失败"),
                Some(msg.clone()),
            );
            return Err(msg);
        };

        let res = AssetStore::open(&target_dir, target_scope)
            .and_then(|target_store| source_store.promote_to(&asset.id, &target_store));
        match res {
            Ok(promoted) => {
                self.assets.last_error = None;
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Asset promoted", "资产已晋升"),
                    Some(format!("{} -> {target_scope}", promoted.title)),
                );
                Ok(promoted)
            }
            Err(err) => {
                let msg = err.to_string();
                self.assets.last_error = Some(msg.clone());
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Asset promotion failed", "资产晋升失败"),
                    Some(msg.clone()),
                );
                Err(msg)
            }
        }
    }

    #[must_use]
    pub fn active_composer_asset_candidates(&self) -> Vec<(AssetScope, AssetRecord)> {
        #[derive(Clone, PartialEq, Eq)]
        struct ScopeStamp {
            scope: AssetScope,
            dir: PathBuf,
            db_mtime: Option<SystemTime>,
            db_len: u64,
            wal_mtime: Option<SystemTime>,
            wal_len: u64,
        }
        struct CacheEntry {
            stamps: Vec<ScopeStamp>,
            candidates: Vec<(AssetScope, AssetRecord)>,
        }
        static CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();

        fn file_stamp(path: &Path) -> (Option<SystemTime>, u64) {
            match std::fs::metadata(path) {
                Ok(m) => (m.modified().ok(), m.len()),
                Err(_) => (None, 0),
            }
        }

        let mut stamps = Vec::with_capacity(3);
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        for scope in [AssetScope::Session, AssetScope::Project, AssetScope::Global] {
            let Some(dir) = self.resolved_asset_dir(scope) else {
                continue;
            };
            let canonical_or_raw = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if !seen_dirs.insert(canonical_or_raw) {
                continue;
            }
            let db_path = AssetSpacePaths::db_path(&dir);
            if !db_path.exists() {
                continue;
            }
            let wal_path = db_path.with_extension("db-wal");
            let (db_mtime, db_len) = file_stamp(&db_path);
            let (wal_mtime, wal_len) = file_stamp(&wal_path);
            stamps.push(ScopeStamp {
                scope,
                dir,
                db_mtime,
                db_len,
                wal_mtime,
                wal_len,
            });
        }

        let cache = CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock()
            && let Some(entry) = guard.as_ref()
            && entry.stamps == stamps
        {
            return entry.candidates.clone();
        }

        let mut out = Vec::new();
        for st in &stamps {
            if let Ok(store) = AssetStore::open(&st.dir, st.scope)
                && let Ok(records) = store.list(None, None, 100)
            {
                for rec in records {
                    out.push((st.scope, rec));
                }
            }
        }
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(CacheEntry {
                stamps,
                candidates: out.clone(),
            });
        }
        out
    }
}

#[path = "assets_selection.rs"]
mod selection;

#[cfg(test)]
#[path = "assets_tests.rs"]
mod tests;
