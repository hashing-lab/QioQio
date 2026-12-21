//! Live state & native SQLite operations for the 3-layer pure-Rust GPUI
//! Asset Space Explorer (`PrimaryMode::Assets`) and Composer `@asset` mentions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use qioqio_assets::{
    AssetDetail, AssetGraphQuery, AssetGraphResult, AssetKind, AssetMatrixQuery,
    AssetMatrixResult, AssetPathQuery, AssetPathResult, AssetQuery, AssetRecord, AssetScope,
    AssetSpacePaths, AssetStore, LinkState, NewAssetInput, Sensitivity, StorageMode,
    UpdateAssetInput,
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

#[derive(Clone, Debug)]
pub struct AssetSpaceState {
    pub scope: AssetScope,
    pub kind_filter: Option<AssetKind>,
    pub view_mode: AssetViewMode,
    pub graph_subview: AssetGraphSubView,
    pub graph_pan: (f32, f32),
    pub graph_zoom: f32,
    pub graph_node_offsets: HashMap<String, (f32, f32)>,
    pub graph_drag: GraphDragState,
    pub graph_hovered_node: Option<String>,
    pub graph_state_filter: Option<LinkState>,
    pub graph_rel_filter: Option<String>,
    pub search_query: String,
    pub search_sync_gen: u64,
    pub items: Vec<AssetRecord>,
    pub graph_snapshot: Option<AssetGraphResult>,
    pub matrix_snapshot: Option<AssetMatrixResult>,
    pub path_source_id: Option<String>,
    pub path_result: Option<AssetPathResult>,
    pub selected_asset_id: Option<String>,
    pub selected_detail: Option<AssetDetail>,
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
            graph_node_offsets: HashMap::new(),
            graph_drag: GraphDragState::Idle,
            graph_hovered_node: None,
            graph_state_filter: None,
            graph_rel_filter: None,
            search_query: String::new(),
            search_sync_gen: 0,
            items: Vec::new(),
            graph_snapshot: None,
            matrix_snapshot: None,
            path_source_id: None,
            path_result: None,
            selected_asset_id: None,
            selected_detail: None,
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
        self.graph_drag = GraphDragState::Idle;
    }

    /// Auto-fits zoom and pan so multi-layer topologies remain visible alongside the detail drawer.
    pub fn fit_graph_layout(&mut self) {
        self.graph_node_offsets.clear();
        self.graph_pan = (16.0, 24.0);
        self.graph_drag = GraphDragState::Idle;
        let layer_count = self
            .graph_snapshot
            .as_ref()
            .map(|g| {
                g.nodes
                    .iter()
                    .map(|n| n.depth)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            })
            .unwrap_or(1);
        self.graph_zoom = match layer_count {
            0..=2 => 1.0,
            3 => 0.78,
            4 => 0.68,
            _ => 0.58,
        };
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
        self.assets.editing_asset_id = None;
        self.assets.path_source_id = None;
        self.assets.path_result = None;
        self.assets.graph_hovered_node = None;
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
            self.assets.fit_graph_layout();
        }
    }

    pub fn set_assets_graph_subview(&mut self, subview: AssetGraphSubView) {
        self.assets.graph_subview = subview;
    }

    pub fn set_assets_path_source(&mut self, asset_id: Option<String>) {
        self.assets.path_source_id = asset_id;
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
        q.exclude_states = vec![LinkState::Failed, LinkState::Obsolete];
        self.assets.path_result = AssetStore::open(&dir, scope)
            .and_then(|store| store.shortest_path(&q))
            .ok();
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
                if self
                    .assets
                    .path_source_id
                    .as_deref()
                    .is_some_and(|src| !valid_ids.contains(src))
                {
                    self.assets.path_source_id = None;
                    self.assets.path_result = None;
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
                if let Some(id) = keep_id {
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
        }
        self.assets.selected_asset_id = asset_id.clone();
        let Some(id) = asset_id else {
            self.assets.selected_detail = None;
            self.assets.editing_asset_id = None;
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
        let locale = self.active_locale();
        let scope = self.assets.scope;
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
                self.assets.selected_asset_id = Some(record.id.clone());
                self.refresh_assets_snapshot();
                self.select_asset(Some(record.id.clone()));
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
        let title_hint = store
            .get(asset_id)
            .ok()
            .map(|r| r.title)
            .or_else(|| {
                self.assets
                    .items
                    .iter()
                    .find(|i| i.id == asset_id)
                    .map(|i| i.title.clone())
            });
        match store.delete(asset_id) {
            Ok(()) => {
                self.assets.last_error = None;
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
                self.push_toast(
                    ToastLevel::Info,
                    tr(locale, "Asset deleted", "已删除资产"),
                    title_hint,
                );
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::domain::ContextChipKind;
    use crate::infra::logging::TracingRingBuffer;
    use qioqio_assets::{LinkAssetInput, LinkState};

    fn test_store(temp: &tempfile::TempDir) -> DesktopStore {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
        let cfg_path = temp.path().join("desktop.toml");
        let db_path = temp.path().join("desktop.db");
        let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new());
        store.assets.global_dir_override = Some(temp.path().join("assets-global"));
        store.assets.project_dir_override = Some(temp.path().join("assets-project"));
        store.assets.session_dir_override = Some(temp.path().join("assets-session"));
        store
    }

    #[test]
    fn three_layer_dir_overrides_and_default_resolution() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);

        assert_eq!(
            store.resolved_asset_dir(AssetScope::Global),
            Some(temp.path().join("assets-global"))
        );
        assert_eq!(
            store.resolved_asset_dir(AssetScope::Project),
            Some(temp.path().join("assets-project"))
        );
        assert_eq!(
            store.resolved_asset_dir(AssetScope::Session),
            Some(temp.path().join("assets-session"))
        );

        // Clearing session override falls back to active thread's `<session_dir>/assets`
        store.assets.session_dir_override = None;
        let expected_session = store.active_thread_session_dir().map(|d| d.join("assets"));
        assert_eq!(store.resolved_asset_dir(AssetScope::Session), expected_session);
    }

    #[test]
    fn refresh_search_filter_and_clickable_link_selection() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);

        let global_dir = store.resolved_asset_dir(AssetScope::Global).unwrap();
        let asset_store = AssetStore::open(&global_dir, AssetScope::Global).unwrap();

        let mut doc = NewAssetInput::inline(AssetKind::Document, "API Contract", "GET /v1/health");
        doc.tags = vec!["api".to_owned(), "spec".to_owned()];
        let doc_rec = asset_store.put(doc).unwrap();

        let note = NewAssetInput::inline(AssetKind::Note, "Followup Note", "Verify schema");
        let note_rec = asset_store.put(note).unwrap();

        asset_store
            .link(LinkAssetInput {
                src_id: doc_rec.id.clone(),
                rel: "documents".to_owned(),
                dst_id: note_rec.id.clone(),
                state: LinkState::Verified,
                evidence_asset_id: None,
                note: "linked".to_owned(),
            })
            .unwrap();

        store.open_assets_explorer(0.0);
        assert_eq!(store.primary_mode, PrimaryMode::Assets);
        assert_eq!(store.assets.items.len(), 2);

        // Kind filter
        store.set_assets_kind_filter(Some(AssetKind::Document));
        assert_eq!(store.assets.items.len(), 1);
        assert_eq!(store.assets.items[0].id, doc_rec.id);

        // Search filter
        store.set_assets_kind_filter(None);
        store.set_assets_search_query("Followup");
        assert_eq!(store.assets.items.len(), 1);
        assert_eq!(store.assets.items[0].id, note_rec.id);

        // Clear search & select document, then follow outbound link to note
        store.set_assets_search_query("");
        store.select_asset(Some(doc_rec.id.clone()));
        let detail = store.assets.selected_detail.as_ref().expect("doc detail");
        assert_eq!(detail.outbound_links.len(), 1);
        let linked_target = detail.outbound_links[0].dst_id.clone();
        store.select_asset(Some(linked_target.clone()));
        assert_eq!(store.assets.selected_asset_id.as_deref(), Some(linked_target.as_str()));
        assert_eq!(
            store.assets.selected_detail.as_ref().map(|d| d.asset.title.as_str()),
            Some("Followup Note")
        );

        store.close_assets_explorer();
        assert_eq!(store.primary_mode, PrimaryMode::Workspace);
    }

    #[test]
    fn import_local_asset_managed_blob_and_external_ref() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);
        store.set_assets_scope(AssetScope::Session);

        let img_path = temp.path().join("diagram.png");
        std::fs::write(&img_path, b"\x89PNG\r\n\x1a\nfake-png").unwrap();
        let doc_path = temp.path().join("notes.md");
        std::fs::write(&doc_path, b"# Architecture Notes\nHello\n").unwrap();

        let blob_rec = store
            .import_local_asset(&img_path, StorageMode::ManagedBlob, Sensitivity::Normal)
            .expect("import managed_blob");
        assert_eq!(blob_rec.kind, AssetKind::Image);
        assert_eq!(blob_rec.storage_mode, StorageMode::ManagedBlob);
        assert_eq!(blob_rec.mime_type.as_deref(), Some("image/png"));
        let local_blob = store.selected_asset_local_path().expect("managed blob local path");
        assert!(local_blob.is_file());
        assert_ne!(local_blob, img_path);

        let ext_rec = store
            .import_local_asset(&doc_path, StorageMode::ExternalRef, Sensitivity::Secret)
            .expect("import external_ref");
        assert_eq!(ext_rec.kind, AssetKind::Document);
        assert_eq!(ext_rec.storage_mode, StorageMode::ExternalRef);
        assert_eq!(ext_rec.sensitivity, Sensitivity::Secret);
        let local_ext = store.selected_asset_local_path().expect("external_ref local path");
        assert_eq!(local_ext, std::fs::canonicalize(&doc_path).unwrap());
    }

    #[test]
    fn promote_selected_asset_blocks_secret_and_allows_normal() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);
        store.set_assets_scope(AssetScope::Session);

        let secret_file = temp.path().join("token.txt");
        std::fs::write(&secret_file, b"ephemeral-secret").unwrap();
        let secret_rec = store
            .import_local_asset(&secret_file, StorageMode::ManagedBlob, Sensitivity::Secret)
            .expect("import secret");

        let err = store
            .promote_selected_asset(AssetScope::Project)
            .expect_err("secret promotion must fail");
        assert!(err.contains("forbidden"));
        assert!(store.assets.last_error.as_deref().is_some_and(|e| e.contains("forbidden")));

        let proj_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
        assert!(
            !AssetSpacePaths::db_path(&proj_dir).exists(),
            "project DB must not even be created when secret promotion is blocked"
        );

        let normal_file = temp.path().join("report.md");
        std::fs::write(&normal_file, b"shareable finding").unwrap();
        let _normal_rec = store
            .import_local_asset(&normal_file, StorageMode::ManagedBlob, Sensitivity::Normal)
            .expect("import normal");

        let promoted = store
            .promote_selected_asset(AssetScope::Project)
            .expect("normal promotion succeeds");
        assert_eq!(promoted.scope, AssetScope::Project);
        assert_eq!(promoted.title, "report.md");
        assert!(store.assets.last_error.is_none());

        // Verify project store has promoted normal asset and NOT secret asset
        let proj_store = AssetStore::open(&proj_dir, AssetScope::Project).unwrap();
        let proj_items = proj_store.list(None, None, 20).unwrap();
        assert_eq!(proj_items.len(), 1);
        assert_eq!(proj_items[0].title, "report.md");
        assert!(proj_store.get(&secret_rec.id).is_err());
    }

    #[test]
    fn active_composer_asset_candidates_aggregates_three_scopes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = test_store(&temp);

        let global_dir = store.resolved_asset_dir(AssetScope::Global).unwrap();
        let proj_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
        let sess_dir = store.resolved_asset_dir(AssetScope::Session).unwrap();

        AssetStore::open(&global_dir, AssetScope::Global)
            .unwrap()
            .put(NewAssetInput::inline(AssetKind::Note, "Global Guideline", "g"))
            .unwrap();
        AssetStore::open(&proj_dir, AssetScope::Project)
            .unwrap()
            .put(NewAssetInput::inline(AssetKind::Document, "Project Spec", "p"))
            .unwrap();
        AssetStore::open(&sess_dir, AssetScope::Session)
            .unwrap()
            .put(NewAssetInput::inline(AssetKind::Snippet, "Session Snippet", "s"))
            .unwrap();

        let candidates = store.active_composer_asset_candidates();
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0].0, AssetScope::Session);
        assert_eq!(candidates[0].1.title, "Session Snippet");
        assert_eq!(candidates[1].0, AssetScope::Project);
        assert_eq!(candidates[1].1.title, "Project Spec");
        assert_eq!(candidates[2].0, AssetScope::Global);
        assert_eq!(candidates[2].1.title, "Global Guideline");
    }

    #[test]
    fn composer_asset_chip_attachment_and_submission_headers() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);
        store.set_assets_scope(AssetScope::Session);

        let img_path = temp.path().join("arch.png");
        std::fs::write(&img_path, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let img_rec = store
            .import_local_asset(&img_path, StorageMode::ManagedBlob, Sensitivity::Normal)
            .expect("import image");
        let img_local = store.selected_asset_local_path();
        assert!(img_local.is_some());

        let doc_path = temp.path().join("design.md");
        std::fs::write(&doc_path, b"# Design\n").unwrap();
        let doc_rec = store
            .import_local_asset(&doc_path, StorageMode::ExternalRef, Sensitivity::Normal)
            .expect("import doc");
        let doc_local = store.selected_asset_local_path();

        let second_img_path = temp.path().join("snapshot.png");
        std::fs::write(&second_img_path, b"\x89PNG\r\n\x1a\nother").unwrap();

        store.add_composer_asset_chip(&img_rec, img_local.as_deref());
        // Re-adding the same asset is deduplicated by detail path.
        store.add_composer_asset_chip(&img_rec, img_local.as_deref());
        store.add_composer_asset_chip(&doc_rec, doc_local.as_deref());
        // Also attach a distinct image-backed ContextChipKind::Asset explicitly to verify Asset image header branch.
        store.add_composer_chip(
            ContextChipKind::Asset,
            "snapshot.png",
            second_img_path.to_str().unwrap(),
        );
        assert_eq!(store.composer_chips.len(), 3);
        assert_eq!(store.composer_chips[0].kind, ContextChipKind::Image);
        assert_eq!(store.composer_chips[1].kind, ContextChipKind::Asset);
        assert_eq!(store.composer_chips[2].kind, ContextChipKind::Asset);

        let (tid, _turn_id, prompt) = store
            .submit_composer_text("Inspect these assets")
            .expect("submit composer");
        assert!(prompt.contains("Image arch.png ("));
        assert!(prompt.contains("@asset:design.md (session | document | "));
        assert!(prompt.contains("Image snapshot.png ("));

        // Ensure prepare_turn_for_thread_with_chips uses the same header rules.
        if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
            t.status = crate::domain::SessionStatus::Idle;
        }
        let queued_chips = vec![
            crate::domain::ContextChip {
                id: "c1".to_owned(),
                kind: ContextChipKind::Asset,
                label: "spec.md".to_owned(),
                detail: "global | document | a1 | path: /tmp/spec.md".to_owned(),
            },
            crate::domain::ContextChip {
                id: "c2".to_owned(),
                kind: ContextChipKind::Asset,
                label: "plot.png".to_owned(),
                detail: "/tmp/plot.png".to_owned(),
            },
        ];
        let (_, _, prep_prompt) = store
            .prepare_turn_for_thread_with_chips(&tid, "Follow up", queued_chips)
            .expect("prepare ok")
            .expect("dispatched");
        assert!(prep_prompt.contains("@asset:spec.md (global | document | a1 | path: /tmp/spec.md)"));
        assert!(prep_prompt.contains("Image plot.png (/tmp/plot.png)"));
    }

    #[test]
    fn project_asset_dir_stays_stable_and_env_vars_match_resolved_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut store = test_store(&temp);
        let repo = temp.path().join("fresh-repo");
        std::fs::create_dir_all(&repo).unwrap();

        // Clear overrides to exercise default path resolution.
        store.assets.global_dir_override = None;
        store.assets.project_dir_override = None;
        store.assets.session_dir_override = None;

        // Before `.qioqio/` exists, local repo must already resolve to `<repo>/.qioqio/assets`.
        let vars_before = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
        let proj_before = vars_before
            .iter()
            .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
            .map(|(_, v)| PathBuf::from(v))
            .expect("QIOQIO_ASSETS_PROJECT_DIR present");
        assert_eq!(proj_before, repo.join(".qioqio/assets"));
        // Must not force-enable m16 via QIOQIO_ASSET_SESSION_DIR when no override is set.
        assert!(
            !vars_before
                .iter()
                .any(|(k, _)| k == "QIOQIO_ASSET_SESSION_DIR")
        );

        // Creating `.qioqio/sessions/...` on the first turn must not change the resolved project dir.
        std::fs::create_dir_all(repo.join(".qioqio/sessions/desktop-t1")).unwrap();
        let vars_after = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
        let proj_after = vars_after
            .iter()
            .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
            .map(|(_, v)| PathBuf::from(v))
            .expect("QIOQIO_ASSETS_PROJECT_DIR present");
        assert_eq!(proj_after, proj_before);

        // Explicit overrides are propagated verbatim.
        let custom_global = temp.path().join("custom-global");
        let custom_proj = temp.path().join("custom-proj");
        store.assets.global_dir_override = Some(custom_global.clone());
        store.assets.project_dir_override = Some(custom_proj.clone());
        let vars_override = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
        assert!(vars_override.contains(&(
            "QIOQIO_ASSETS_GLOBAL_DIR".to_owned(),
            custom_global.display().to_string(),
        )));
        assert!(vars_override.contains(&(
            "QIOQIO_ASSETS_PROJECT_DIR".to_owned(),
            custom_proj.display().to_string(),
        )));

        // Active Dev Showcase temp sandbox overrides must NEVER leak into live harness env vars.
        let showcase_root = temp.path().join("qioqio-dev-asset-showcase-9999");
        store.assets.global_dir_override = Some(showcase_root.join("global"));
        store.assets.project_dir_override = Some(showcase_root.join("project"));
        store.assets.session_dir_override = Some(showcase_root.join("session"));
        assert!(store.is_asset_showcase_active());
        let vars_showcase = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
        assert!(
            !vars_showcase
                .iter()
                .any(|(k, _)| k == "QIOQIO_ASSET_SESSION_DIR"),
            "showcase sandbox must not export QIOQIO_ASSET_SESSION_DIR into live turns"
        );
        let proj_live = vars_showcase
            .iter()
            .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
            .map(|(_, v)| PathBuf::from(v))
            .expect("real project asset dir resolved during showcase");
        assert_eq!(proj_live, repo.join(".qioqio/assets"));
    }
}
