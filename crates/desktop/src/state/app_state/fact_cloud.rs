//! Live state & native SQLite operations for the full-page pure-Rust GPUI
//! OpenFact Local Fact Cloud Explorer (`PrimaryMode::FactCloud`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use qioqio_facts::{
    CompositeRedactor, DefaultPackRedactor, ExportOptions, ExportReport, FactDetail, FactRecord,
    FactStore, FactUiSnapshot, LifecycleState, OriginRef, PackFormat, ReviseAction,
    ReviseFactRequest, export_pack,
};
use qioqio_plugins::m10_safety_guard::Redactor;
use qioqio_profiles::QioqioHome;

use crate::domain::{ModuleScope, RightDockTab, ToastLevel};
use crate::i18n::{Locale, tr};

use super::{DesktopStore, PrimaryMode};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FactCloudTab {
    #[default]
    Board,
    Tree,
    Graph,
    Curations,
    Scorecard,
}

impl FactCloudTab {
    pub const ALL: [Self; 5] = [
        Self::Board,
        Self::Tree,
        Self::Graph,
        Self::Curations,
        Self::Scorecard,
    ];

    pub fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Board => tr(locale, "Facts Board", "事实看板"),
            Self::Tree => tr(locale, "Surface Tree", "路径树"),
            Self::Graph => tr(locale, "Relation Graph", "关系图谱"),
            Self::Curations => tr(locale, "Curations & Aliases", "审计与别名"),
            Self::Scorecard => tr(locale, "Scorecard & Export", "记分卡与导出"),
        }
    }

    pub fn short_label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Board => tr(locale, "Board", "看板"),
            Self::Tree => tr(locale, "Tree", "路径"),
            Self::Graph => tr(locale, "Graph", "图谱"),
            Self::Curations => tr(locale, "Log", "审计"),
            Self::Scorecard => tr(locale, "Export", "导出"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum GraphDragState {
    #[default]
    Idle,
    Pan {
        start_mouse: (f32, f32),
        orig_pan: (f32, f32),
    },
    Node {
        node_id: String,
        start_mouse: (f32, f32),
        orig_offset: (f32, f32),
        moved: bool,
    },
}

#[derive(Clone, Debug)]
pub struct FactCloudExplorerState {
    pub tab: FactCloudTab,
    pub search_query: String,
    pub selected_vault: Option<String>,
    pub target_version: String,
    pub include_staged: bool,
    pub include_refuted: bool,
    pub tree_prefix: String,
    pub graph_relation_filter: Option<String>,
    pub graph_pan: (f32, f32),
    pub graph_zoom: f32,
    pub graph_node_offsets: HashMap<String, (f32, f32)>,
    pub graph_drag: GraphDragState,
    pub graph_hovered_node: Option<String>,
    pub selected_fact_id: Option<String>,
    pub selected_detail: Option<FactDetail>,
    pub snapshot: Option<FactUiSnapshot>,
    pub remote_host: Option<String>,
    pub facts_dir: Option<PathBuf>,
    pub facts_dir_override: Option<PathBuf>,
    pub store_initialized: bool,
    pub last_error: Option<String>,
    pub dry_run_report: Option<ExportReport>,
    pub last_export_path: Option<String>,
    pub include_internal_export: bool,
    pub include_private_export: bool,
}

impl Default for FactCloudExplorerState {
    fn default() -> Self {
        Self {
            tab: FactCloudTab::Board,
            search_query: String::new(),
            selected_vault: None,
            target_version: String::new(),
            include_staged: true,
            include_refuted: false,
            tree_prefix: String::new(),
            graph_relation_filter: None,
            graph_pan: (32.0, 28.0),
            graph_zoom: 1.0,
            graph_node_offsets: HashMap::new(),
            graph_drag: GraphDragState::Idle,
            graph_hovered_node: None,
            selected_fact_id: None,
            selected_detail: None,
            snapshot: None,
            remote_host: None,
            facts_dir: None,
            facts_dir_override: None,
            store_initialized: false,
            last_error: None,
            dry_run_report: None,
            last_export_path: None,
            include_internal_export: false,
            include_private_export: false,
        }
    }
}

impl FactCloudExplorerState {
    pub fn reset_graph_layout(&mut self) {
        self.graph_node_offsets.clear();
        self.graph_pan = (32.0, 28.0);
        self.graph_zoom = 1.0;
        self.graph_drag = GraphDragState::Idle;
    }

    pub fn filtered_facts(&self) -> Vec<&FactRecord> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let q = self.search_query.trim().to_ascii_lowercase();
        let tokens: Vec<&str> = q.split_whitespace().collect();
        snap.facts
            .iter()
            .filter(|f| {
                if let Some(v) = self.selected_vault.as_deref()
                    && f.vault != v
                {
                    return false;
                }
                if !self.include_staged && f.lifecycle == LifecycleState::Staged {
                    return false;
                }
                if !self.include_refuted
                    && f.verification_status == qioqio_facts::VerificationStatus::Refuted
                {
                    return false;
                }
                if tokens.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {} {} {} {}",
                    f.title,
                    f.claim,
                    f.surface,
                    f.vault,
                    f.scope.subject,
                    f.scope.component,
                    f.untested_gap.as_deref().unwrap_or_default(),
                    f.tags.join(" ")
                )
                .to_ascii_lowercase();
                tokens.iter().all(|tok| hay.contains(tok))
            })
            .collect()
    }

    /// Computes upstream + downstream node IDs connected to `anchor_id` for causal chain highlight.
    pub fn causal_chain_nodes(&self, anchor_id: &str) -> HashSet<String> {
        let mut set = HashSet::new();
        set.insert(anchor_id.to_owned());
        let Some(snap) = self.snapshot.as_ref() else {
            return set;
        };
        let mut changed = true;
        let mut hops = 0;
        while changed && hops < 4 {
            changed = false;
            hops += 1;
            for e in &snap.edges {
                if set.contains(&e.from_id) && set.insert(e.to_id.clone()) {
                    changed = true;
                }
                if set.contains(&e.to_id) && set.insert(e.from_id.clone()) {
                    changed = true;
                }
            }
        }
        set
    }
}

pub fn resolve_desktop_facts_dir() -> PathBuf {
    if let Some(env_p) = std::env::var_os("QIOQIO_FACTS_DIR")
        && !env_p.is_empty()
    {
        return PathBuf::from(env_p);
    }
    QioqioHome::facts_dir(&QioqioHome::resolve(None))
}

/// Checks whether a target version drifts outside `fact.scope.version_range`.
pub fn fact_version_drift_warning(fact: &FactRecord, target_version: &str) -> Option<String> {
    let tv = target_version.trim();
    let vr = fact.scope.version_range.trim();
    if tv.is_empty() || vr.is_empty() {
        return None;
    }
    let tv_low = tv.to_ascii_lowercase();
    let vr_low = vr.to_ascii_lowercase();
    if vr_low.contains(&tv_low) {
        return None;
    }
    if let Some((lo, hi)) = vr_low.split_once("..") {
        let lo = lo.trim();
        let hi = hi.trim();
        if !lo.is_empty() && !hi.is_empty() && tv_low.as_str() >= lo && tv_low.as_str() <= hi {
            return None;
        }
    }
    Some(format!("[SCOPE DRIFT] target {tv} vs range {vr}"))
}

impl DesktopStore {
    pub fn open_fact_cloud_explorer(&mut self, timeline_scroll_y: f32) {
        self.refresh_fact_cloud_snapshot();
        if self.primary_mode != PrimaryMode::FactCloud {
            self.navigate_to_mode(PrimaryMode::FactCloud, timeline_scroll_y, false);
        }
    }

    /// Opens the Fact Cloud right-dock tab inside the workspace (side-by-side with chat)
    /// and refreshes the live local snapshot.
    pub fn open_fact_cloud_dock(&mut self) {
        self.primary_mode = PrimaryMode::Workspace;
        self.set_file_preview_expanded(false);
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.research_expanded = false;
        self.child_review_expanded = false;
        self.web_expanded = false;
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::FactCloud;
        self.refresh_fact_cloud_snapshot();
    }

    /// Returns whether `m15_fact_cloud` is currently enabled for the active thread (or global scope).
    #[must_use]
    pub fn is_fact_cloud_enabled_for_active_thread(&self) -> bool {
        let modules = match self.active_thread_id.as_deref() {
            Some(tid) => self.resolve_modules_for_context(ModuleScope::Session, None, Some(tid)),
            None => self.resolve_modules_for_context(ModuleScope::Global, None, None),
        };
        modules
            .iter()
            .any(|m| m.spec.id == "m15_fact_cloud" && m.effective)
    }

    pub fn close_fact_cloud_explorer(&mut self) {
        if self.primary_mode == PrimaryMode::FactCloud && self.navigate_page_back().is_none() {
            self.primary_mode = PrimaryMode::Workspace;
        }
    }

    pub fn refresh_fact_cloud_snapshot(&mut self) {
        if let Some((host, _)) = self.active_remote_ssh_target() {
            if self.fact_cloud.remote_host.as_deref() != Some(host.as_str()) {
                self.fact_cloud.remote_host = Some(host);
                self.fact_cloud.facts_dir = None;
                self.fact_cloud.store_initialized = false;
                self.fact_cloud.snapshot = None;
                self.fact_cloud.selected_fact_id = None;
                self.fact_cloud.selected_detail = None;
                self.fact_cloud.last_error = None;
            }
            return;
        }
        if self.fact_cloud.remote_host.take().is_some() {
            self.fact_cloud.selected_fact_id = None;
            self.fact_cloud.selected_detail = None;
        }
        let dir = self
            .fact_cloud
            .facts_dir_override
            .clone()
            .unwrap_or_else(resolve_desktop_facts_dir);
        let db_path = dir.join("facts.db");
        self.fact_cloud.facts_dir = Some(dir.clone());
        if !db_path.exists() {
            self.fact_cloud.store_initialized = false;
            self.fact_cloud.snapshot = None;
            self.fact_cloud.selected_detail = None;
            self.fact_cloud.last_error = None;
            return;
        }
        match FactStore::open_dir(&dir).and_then(|s| s.ui_snapshot(250)) {
            Ok(snap) => {
                self.fact_cloud.store_initialized = true;
                self.fact_cloud.last_error = None;
                let keep_id = self.fact_cloud.selected_fact_id.clone();
                self.fact_cloud.snapshot = Some(snap);
                if let Some(fid) = keep_id {
                    self.select_fact_cloud_fact(Some(fid));
                }
            }
            Err(err) => {
                self.fact_cloud.last_error = Some(err.to_string());
            }
        }
    }

    pub fn select_fact_cloud_fact(&mut self, fact_id: Option<String>) {
        self.fact_cloud.selected_fact_id = fact_id.clone();
        let Some(fid) = fact_id else {
            self.fact_cloud.selected_detail = None;
            return;
        };
        let dir = self
            .fact_cloud
            .facts_dir
            .clone()
            .unwrap_or_else(resolve_desktop_facts_dir);
        if !dir.join("facts.db").exists() {
            self.fact_cloud.selected_detail = None;
            return;
        }
        match FactStore::open_dir(&dir).and_then(|s| s.get_detail(&fid, true, true)) {
            Ok(detail) => {
                self.fact_cloud.selected_detail = Some(detail);
                self.fact_cloud.last_error = None;
            }
            Err(err) => {
                self.fact_cloud.selected_detail = None;
                self.fact_cloud.last_error = Some(err.to_string());
            }
        }
    }

    pub fn curate_fact_cloud(&mut self, fact_id: &str, action: ReviseAction, reason: &str) {
        let dir = self
            .fact_cloud
            .facts_dir
            .clone()
            .unwrap_or_else(resolve_desktop_facts_dir);
        match FactStore::open_dir(&dir).and_then(|s| {
            s.revise_fact(ReviseFactRequest {
                fact_id: fact_id.to_owned(),
                actor: OriginRef::human("desktop_ui"),
                reason: reason.to_owned(),
                authorized_write_vault: None,
                action,
            })
        }) {
            Ok(_) => {
                self.refresh_fact_cloud_snapshot();
                self.select_fact_cloud_fact(Some(fact_id.to_owned()));
            }
            Err(err) => {
                self.fact_cloud.last_error = Some(err.to_string());
                self.push_toast(ToastLevel::Error, format!("Fact update failed: {err}"), None);
            }
        }
    }

    pub fn run_fact_cloud_export(&mut self, dry_run: bool) {
        let dir = self
            .fact_cloud
            .facts_dir
            .clone()
            .unwrap_or_else(resolve_desktop_facts_dir);
        if !dir.join("facts.db").exists() {
            return;
        }
        let m10 = Redactor::new(&[]);
        let redactor = CompositeRedactor {
            base: DefaultPackRedactor::strict(),
            extra: move |s: &str| m10.redact_str_sync(s),
        };
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
        let out_path = if dry_run {
            std::env::temp_dir().join("openfact_desktop_dry_run")
        } else {
            dir.join("exports")
                .join(format!("openfact-{stamp}.ofpack.tar.gz"))
        };
        let opts = ExportOptions {
            vaults: self.fact_cloud.selected_vault.iter().cloned().collect(),
            format: if dry_run {
                PackFormat::Dir
            } else {
                PackFormat::Archive
            },
            since: None,
            include_internal: self.fact_cloud.include_internal_export,
            include_private: self.fact_cloud.include_private_export,
            include_staged: false,
            dry_run,
            publisher: Some("qioqio-desktop".to_owned()),
            include_summary_md: !dry_run,
        };
        match FactStore::open_dir(&dir).and_then(|s| export_pack(&s, &out_path, &opts, &redactor)) {
            Ok(rep) => {
                let cnt = rep.manifest.record_counts.facts;
                let redacted = rep.manifest.redaction_report.fields_touched;
                self.fact_cloud.dry_run_report = Some(rep);
                self.fact_cloud.last_error = None;
                if !dry_run {
                    self.fact_cloud.last_export_path = Some(out_path.display().to_string());
                    self.push_toast(
                        ToastLevel::Success,
                        format!("Exported {cnt} facts ({redacted} fields redacted)"),
                        Some(out_path.display().to_string()),
                    );
                } else {
                    self.push_toast(
                        ToastLevel::Info,
                        format!("Dry-run: {cnt} shareable facts, {redacted} fields redacted"),
                        None,
                    );
                }
            }
            Err(err) => {
                self.fact_cloud.last_error = Some(err.to_string());
                self.push_toast(ToastLevel::Error, format!("Export failed: {err}"), None);
            }
        }
    }
}
