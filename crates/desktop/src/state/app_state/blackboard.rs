//! `DesktopStore` state & actions for the Blackboard visualization dock (`M04`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use qioqio_core::{BlackboardEntryKind, BlackboardLayer};
use qioqio_plugins::m04_state_blackboard::{ATTEMPT_KEY_PREFIX, DELIVERABLE_KEY_PREFIX};
use qioqio_plugins::m14_frontier_ledger::FRONTIER_CELL_PREFIX;

use crate::domain::{ModuleScope, RightDockTab, ToastLevel};
use crate::i18n::{Locale, tr};
use crate::state::blackboard::{
    BlackboardBackendKind, BlackboardKindFilter, BlackboardLayerFilter, BlackboardSnapshot,
    BlackboardSubTab, delete_blackboard_entry, export_blackboard_dag_html_file,
    load_blackboard_snapshot, move_blackboard_entry_layer, release_blackboard_intent,
    resolve_existing_blackboard_store, write_blackboard_entry,
};

/// Effective runtime activation state of the Shared Blackboard for a thread.
///
/// Both `M04` (`m04_state_blackboard`) and `M14` (`m14_frontier_ledger`, physically isolated
/// successor to M04) drive the shared Blackboard store and `qioqio-blackboard` MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlackboardActivation {
    M14Active,
    M04Active,
    /// Neither M04 nor M14 is declared in the profile/overrides, yet a live store with entries exists.
    StoreActive,
    Standby,
}

impl BlackboardActivation {
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Standby)
    }

    #[must_use]
    pub const fn status_label(self, locale: Locale) -> &'static str {
        match self {
            Self::M14Active => tr(locale, "M14 Active", "M14 已启用"),
            Self::M04Active => tr(locale, "M04 Active", "M04 已启用"),
            Self::StoreActive => tr(locale, "Blackboard Active", "黑板已启用"),
            Self::Standby => tr(locale, "M04 Standby", "M04 未启用"),
        }
    }
}

use super::DesktopStore;

#[derive(Clone, Debug)]
struct CachedBlackboard {
    workdir: Option<PathBuf>,
    session_dir: Option<PathBuf>,
    generation: u64,
    snapshot: BlackboardSnapshot,
}

/// UI state for the dedicated Blackboard dock panel (filters, selection, inline composer,
/// live mutation counter, and cached snapshot invalidation).
#[derive(Clone, Debug)]
pub struct BlackboardUiState {
    pub sub_tab: BlackboardSubTab,
    pub layer_filter: BlackboardLayerFilter,
    pub kind_filter: BlackboardKindFilter,
    pub search_query: String,
    pub show_internal_keys: bool,
    pub expanded_key: Option<String>,
    pub highlighted_key: Option<String>,
    pub editing_key: Option<String>,
    pub composer_open: bool,
    pub draft_layer: BlackboardLayer,
    pub draft_kind: BlackboardEntryKind,
    pub selected_frontier_cell: Option<(String, String)>,
    pub selected_lineage_node_id: Option<String>,
    pub unread_mutations: usize,
    pub mutation_seq: u64,
    cache: Arc<Mutex<Option<CachedBlackboard>>>,
}

impl Default for BlackboardUiState {
    fn default() -> Self {
        Self {
            sub_tab: BlackboardSubTab::State,
            layer_filter: BlackboardLayerFilter::All,
            kind_filter: BlackboardKindFilter::All,
            search_query: String::new(),
            show_internal_keys: false,
            expanded_key: None,
            highlighted_key: None,
            editing_key: None,
            composer_open: false,
            draft_layer: BlackboardLayer::Working,
            draft_kind: BlackboardEntryKind::Fact,
            selected_frontier_cell: None,
            selected_lineage_node_id: None,
            unread_mutations: 0,
            mutation_seq: 0,
            cache: Arc::new(Mutex::new(None)),
        }
    }
}

impl BlackboardUiState {
    pub fn invalidate(&mut self) {
        self.mutation_seq = self.mutation_seq.saturating_add(1);
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    pub fn clear_unread(&mut self) {
        self.unread_mutations = 0;
    }

    pub fn reset_thread_transient(&mut self) {
        self.expanded_key = None;
        self.highlighted_key = None;
        self.editing_key = None;
        self.composer_open = false;
        self.selected_frontier_cell = None;
        self.selected_lineage_node_id = None;
        self.unread_mutations = 0;
        self.invalidate();
    }
}

impl DesktopStore {
    /// Returns the cached `BlackboardSnapshot` for the active thread/workspace, reloading from
    /// disk (`blackboard.sqlite` / `blackboard.jsonl`) only when thread paths or `mutation_seq`
    /// change.
    #[must_use]
    pub fn active_blackboard_snapshot(&self) -> BlackboardSnapshot {
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        let seq = self.blackboard_ui.mutation_seq;
        if let Ok(guard) = self.blackboard_ui.cache.lock()
            && let Some(ref cached) = *guard
            && cached.generation == seq
            && cached.workdir == wd
            && cached.session_dir == sd
        {
            return cached.snapshot.clone();
        }
        let snapshot = load_blackboard_snapshot(&self.runtime, wd.as_deref(), sd.as_deref());
        if let Ok(mut guard) = self.blackboard_ui.cache.lock() {
            *guard = Some(CachedBlackboard {
                workdir: wd,
                session_dir: sd,
                generation: seq,
                snapshot: snapshot.clone(),
            });
        }
        snapshot
    }

    /// Forces the next render to reload `blackboard.sqlite` / `blackboard.jsonl` from disk.
    pub fn refresh_blackboard_snapshot(&mut self) {
        self.blackboard_ui.invalidate();
    }

    /// Records a real-time blackboard mutation emitted by `EventPayload::BlackboardMutation`
    /// or a completed `bb_*` tool call so the panel refreshes immediately.
    pub fn record_blackboard_mutation(&mut self, thread_id: &str, key: Option<String>) {
        if self.active_thread_id.as_deref() != Some(thread_id) {
            return;
        }
        self.blackboard_ui.invalidate();
        self.research_ui.invalidate();
        let is_research_report_key = key.as_deref().is_some_and(|k| {
            k == "research/meta" || k == "research/verification" || k.starts_with("frontier/")
        });
        if let Some(k) = key.filter(|s| !s.trim().is_empty()) {
            self.blackboard_ui.highlighted_key = Some(k);
        }
        let viewing_blackboard =
            self.right_dock_open && self.right_dock_tab == RightDockTab::Blackboard;
        if !viewing_blackboard {
            self.blackboard_ui.unread_mutations =
                self.blackboard_ui.unread_mutations.saturating_add(1);
        }
        if is_research_report_key {
            self.maybe_auto_open_deep_research_report(thread_id);
        }
    }

    /// Opens the Blackboard right-dock tab (clearing unread count & refreshing snapshot).
    pub fn open_blackboard_panel(&mut self) {
        self.diff_review_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::Blackboard;
        self.blackboard_ui.clear_unread();
        self.blackboard_ui.invalidate();
    }

    /// Opens the Blackboard panel and focuses a specific key (e.g. from a chat `bb_*` tool card
    /// or `from_facts` chip).
    pub fn open_blackboard_at_key(&mut self, key: Option<&str>) {
        self.open_blackboard_panel();
        let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        self.blackboard_ui.highlighted_key = Some(k.to_owned());
        if k.starts_with(ATTEMPT_KEY_PREFIX) || k.starts_with(DELIVERABLE_KEY_PREFIX) {
            self.blackboard_ui.sub_tab = BlackboardSubTab::Ledger;
        } else if k.starts_with(FRONTIER_CELL_PREFIX) {
            self.blackboard_ui.sub_tab = BlackboardSubTab::Frontier;
        } else {
            self.blackboard_ui.sub_tab = BlackboardSubTab::State;
            self.blackboard_ui.layer_filter = BlackboardLayerFilter::All;
            self.blackboard_ui.kind_filter = BlackboardKindFilter::All;
            self.blackboard_ui.expanded_key = Some(k.to_owned());
            if BlackboardSnapshot::is_internal_key(k) {
                self.blackboard_ui.show_internal_keys = true;
            }
        }
    }

    /// Jumps from a Blackboard `evidence_event_id` directly to the Event Tree panel and focuses
    /// that exact event card.
    pub fn jump_to_event_from_blackboard(&mut self, event_id: &str) {
        let trimmed = event_id.trim();
        if trimmed.is_empty() {
            return;
        }
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.diff_review_expanded = false;
        self.research_expanded = false;
        self.focused_event_id = Some(trimmed.to_owned());
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::SessionTree;
    }

    /// Resolves the effective Blackboard activation state for the active thread.
    ///
    /// Recognizes `m14_frontier_ledger` (which supersedes `m04_state_blackboard` on audit/cyber/
    /// deep-research scenarios), `m04_state_blackboard`, and any already-populated session/workspace
    /// blackboard store (e.g. written by ACP agents via `qioqio-blackboard` MCP).
    #[must_use]
    pub fn active_blackboard_activation(&self) -> BlackboardActivation {
        let modules = match self.active_thread_id.as_deref() {
            Some(tid) => self.resolve_modules_for_context(ModuleScope::Session, None, Some(tid)),
            None => self.resolve_modules_for_context(ModuleScope::Global, None, None),
        };
        if modules
            .iter()
            .any(|m| m.spec.id == "m14_frontier_ledger" && m.effective)
        {
            return BlackboardActivation::M14Active;
        }
        if modules
            .iter()
            .any(|m| m.spec.id == "m04_state_blackboard" && m.effective)
        {
            return BlackboardActivation::M04Active;
        }
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        if resolve_existing_blackboard_store(wd.as_deref(), sd.as_deref()).is_some() {
            let snap = self.active_blackboard_snapshot();
            if snap.backend != BlackboardBackendKind::None && !snap.is_empty() {
                return BlackboardActivation::StoreActive;
            }
        }
        BlackboardActivation::Standby
    }

    /// Returns whether Blackboard (`M04`, `M14`, or an active populated store) is enabled for the
    /// active thread.
    #[must_use]
    pub fn is_m04_blackboard_enabled_for_active_thread(&self) -> bool {
        self.active_blackboard_activation().is_active()
    }

    /// Enables `m04_state_blackboard` for the active thread (or global scope if no thread exists).
    pub fn enable_m04_for_active_thread(&mut self) {
        let locale = self.active_locale();
        if let Some(tid) = self.active_thread_id.clone() {
            self.set_module_override_value(
                ModuleScope::Session,
                None,
                Some(&tid),
                "m04_state_blackboard",
                Some(true),
            );
        } else {
            self.set_module_override_value(
                ModuleScope::Global,
                None,
                None,
                "m04_state_blackboard",
                Some(true),
            );
        }
        self.push_toast(
            ToastLevel::Success,
            tr(
                locale,
                "Enabled M04 State Blackboard",
                "已为当前会话启用 M04 状态黑板",
            ),
            Some(
                tr(
                    locale,
                    "Applies to the next agent turn automatically.",
                    "将在下一轮智能体运行时自动生效。",
                )
                .to_owned(),
            ),
        );
    }

    /// Writes or updates a structured Blackboard entry using real `SqliteWalStore`/`JsonlGitStore`.
    pub fn save_blackboard_entry(
        &mut self,
        key: &str,
        value: &str,
        layer: BlackboardLayer,
        kind: BlackboardEntryKind,
    ) -> bool {
        let locale = self.active_locale();
        let clean_key = key.trim();
        if clean_key.is_empty() {
            self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Key cannot be empty", "键名不能为空"),
                None,
            );
            return false;
        }
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match write_blackboard_entry(
            &self.runtime,
            wd.as_deref(),
            sd.as_deref(),
            clean_key,
            layer,
            kind,
            value,
            "user",
        ) {
            Ok((_, ver)) => {
                self.blackboard_ui.composer_open = false;
                self.blackboard_ui.editing_key = None;
                self.blackboard_ui.highlighted_key = Some(clean_key.to_owned());
                self.blackboard_ui.expanded_key = Some(clean_key.to_owned());
                self.blackboard_ui.invalidate();
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "{}: {clean_key} (v{ver})",
                        tr(locale, "Blackboard saved", "已写入黑板")
                    ),
                    None,
                );
                true
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Blackboard write failed", "黑板写入失败"),
                    Some(err),
                );
                false
            }
        }
    }

    /// Deletes an entry from the active Blackboard store.
    pub fn remove_blackboard_entry(&mut self, key: &str) -> bool {
        let locale = self.active_locale();
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match delete_blackboard_entry(&self.runtime, wd.as_deref(), sd.as_deref(), key, "user") {
            Ok(true) => {
                if self.blackboard_ui.expanded_key.as_deref() == Some(key) {
                    self.blackboard_ui.expanded_key = None;
                }
                if self.blackboard_ui.editing_key.as_deref() == Some(key) {
                    self.blackboard_ui.editing_key = None;
                }
                self.blackboard_ui.invalidate();
                self.push_toast(
                    ToastLevel::Info,
                    format!(
                        "{}: {key}",
                        tr(locale, "Removed blackboard entry", "已删除黑板条目")
                    ),
                    None,
                );
                true
            }
            Ok(false) => false,
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Blackboard delete failed", "黑板删除失败"),
                    Some(err),
                );
                false
            }
        }
    }

    /// Promotes or moves an entry to another Blackboard layer (`Core` / `Working` / `Archive`).
    pub fn move_blackboard_entry(&mut self, key: &str, new_layer: BlackboardLayer) -> bool {
        let locale = self.active_locale();
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match move_blackboard_entry_layer(
            &self.runtime,
            wd.as_deref(),
            sd.as_deref(),
            key,
            new_layer,
            "user",
        ) {
            Ok(ver) => {
                self.blackboard_ui.highlighted_key = Some(key.to_owned());
                self.blackboard_ui.invalidate();
                let layer_name = match new_layer {
                    BlackboardLayer::Core => "Core",
                    BlackboardLayer::Working => "Working",
                    BlackboardLayer::Archive => "Archive",
                };
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "{}: {key} → {layer_name} (v{ver})",
                        tr(locale, "Moved layer", "已切换层级")
                    ),
                    None,
                );
                true
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Layer move failed", "层级切换失败"),
                    Some(err),
                );
                false
            }
        }
    }

    /// Releases an active Intent lease lock.
    pub fn release_blackboard_lock(&mut self, key: &str, owner: &str) -> bool {
        let locale = self.active_locale();
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match release_blackboard_intent(&self.runtime, wd.as_deref(), sd.as_deref(), key, owner) {
            Ok(true) => {
                self.blackboard_ui.invalidate();
                self.push_toast(
                    ToastLevel::Info,
                    format!(
                        "{}: {key}",
                        tr(locale, "Released intent lock", "已释放意图租约锁")
                    ),
                    None,
                );
                true
            }
            Ok(false) => false,
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Release lock failed", "释放租约锁失败"),
                    Some(err),
                );
                false
            }
        }
    }

    /// Exports the interactive causal DAG HTML via `m04_state_blackboard::export_dag_html`
    /// and attempts to open it in the system browser (skipping external launch in headless tests).
    pub fn export_blackboard_dag_and_open(&mut self, open_in_browser: bool) -> Option<PathBuf> {
        let locale = self.active_locale();
        let snap = self.active_blackboard_snapshot();
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match export_blackboard_dag_html_file(&snap, wd.as_deref(), sd.as_deref()) {
            Ok(path) => {
                if open_in_browser {
                    let _ = open_file_in_system_browser(&path);
                }
                self.push_toast(
                    ToastLevel::Success,
                    tr(locale, "Exported Blackboard DAG HTML", "已导出黑板因果图 HTML"),
                    Some(path.display().to_string()),
                );
                Some(path)
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Export DAG HTML failed", "导出黑板因果图失败"),
                    Some(err),
                );
                None
            }
        }
    }
}

fn open_file_in_system_browser(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()?;
        Ok(())
    }
}
