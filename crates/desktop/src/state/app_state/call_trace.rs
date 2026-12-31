use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::domain::{
    CallTraceDetailTab, CallTraceFilter, CallTraceViewMode, EVENTS_LOG_FILE_NAME, JsonViewMode,
    LLM_TRACE_FILE_NAME, RenderedTraceTurn, SessionCallTrace, ThreadId, ToastLevel,
    TraceDisplayOptions, TraceSearchIndex, build_rendered_trace_turns, load_session_call_trace,
    search_call_trace,
};
use crate::i18n::tr;
use crate::infra::service::AgentBackend;

use super::{DesktopStore, PrimaryMode};

/// Resolved filesystem & identity copy targets for a sidebar session right-click Copy submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadCopyTargets {
    pub project_path: Option<String>,
    pub session_path: PathBuf,
    pub log_path: PathBuf,
    pub trace_path: PathBuf,
    pub session_id: String,
    pub title: String,
}

/// Live UI state for the full-page Call Trace Inspector (`PrimaryMode::CallTrace`).
#[derive(Clone, Debug)]
pub struct TraceInspectorState {
    pub thread_id: ThreadId,
    pub trace: SessionCallTrace,
    /// Pre-computed chronological conversation turns with incremental delta deduplication.
    pub rendered_turns: Vec<RenderedTraceTurn>,
    pub view_mode: CallTraceViewMode,
    pub rail_visible: bool,
    pub filter: CallTraceFilter,
    pub selected_item_id: Option<String>,
    pub detail_tab: CallTraceDetailTab,
    pub system_prefix_expanded: bool,
    pub expanded_message_indices: HashSet<usize>,
    pub expanded_tool_names: HashSet<String>,
    pub expand_all_messages: bool,
    /// Shared JSON presentation preference (Code syntax highlight vs interactive collapsible Tree vs Dialogue).
    pub json_view_mode: JsonViewMode,
    /// Whether Code mode shows single-line compact JSON instead of 2-space pretty JSON.
    pub json_compact: bool,
    /// Per-node overrides relative to default expansion depth (`"<card_id>:<json_path>"`).
    pub json_tree_toggled_paths: HashSet<String>,
    /// Per-card Expand All / Collapse All overrides (`card_id -> expand`).
    pub json_tree_expand_overrides: HashMap<String, bool>,
    /// Long/multi-line string nodes currently expanded in Tree mode (`"<card_id>:<json_path>"`).
    pub json_expanded_strings: HashSet<String>,
    /// Auto-detected JSON cards that the user toggled back to raw text mode.
    pub smart_raw_cards: HashSet<String>,
    /// Inline full-trace search state.
    pub search_open: bool,
    pub search_query: String,
    pub search_index: TraceSearchIndex,
    pub active_hit_idx: usize,
    /// Per-block collapse overrides in Stream mode (relative to `all_blocks_collapsed`).
    pub toggled_blocks: HashSet<String>,
    pub all_blocks_collapsed: bool,
    /// Calls whose deduplicated `前文历史消息` pill is currently expanded in Stream mode.
    pub expanded_history_calls: HashSet<String>,
    /// Calls whose `System Prefix` pill is currently expanded in Stream mode.
    pub expanded_sys_prefix_calls: HashSet<String>,
    /// Display filter options & popover visibility.
    pub display_opts: TraceDisplayOptions,
    pub display_popover_open: bool,
    /// One-shot scroll target consumed by the Stream view after clicking rail or stepping search.
    pub pending_scroll_item_id: Option<String>,
}

impl TraceInspectorState {
    fn from_trace(thread_id: ThreadId, trace: SessionCallTrace) -> Self {
        let rendered_turns = build_rendered_trace_turns(&trace);
        let selected_item_id = pick_default_selection(&trace, CallTraceFilter::All);
        Self {
            thread_id,
            trace,
            rendered_turns,
            view_mode: CallTraceViewMode::Stream,
            rail_visible: true,
            filter: CallTraceFilter::All,
            selected_item_id,
            detail_tab: CallTraceDetailTab::Request,
            system_prefix_expanded: false,
            expanded_message_indices: HashSet::new(),
            expanded_tool_names: HashSet::new(),
            expand_all_messages: false,
            json_view_mode: JsonViewMode::Code,
            json_compact: false,
            json_tree_toggled_paths: HashSet::new(),
            json_tree_expand_overrides: HashMap::new(),
            json_expanded_strings: HashSet::new(),
            smart_raw_cards: HashSet::new(),
            search_open: false,
            search_query: String::new(),
            search_index: TraceSearchIndex::default(),
            active_hit_idx: 0,
            toggled_blocks: HashSet::new(),
            all_blocks_collapsed: false,
            expanded_history_calls: HashSet::new(),
            expanded_sys_prefix_calls: HashSet::new(),
            display_opts: TraceDisplayOptions::default(),
            display_popover_open: false,
            pending_scroll_item_id: None,
        }
    }

    #[must_use]
    pub fn is_block_collapsed(&self, block_key: &str) -> bool {
        if self.toggled_blocks.contains(block_key) {
            !self.all_blocks_collapsed
        } else {
            self.all_blocks_collapsed
        }
    }

    #[must_use]
    pub fn active_hit(&self) -> Option<&crate::domain::TraceSearchHit> {
        self.search_index.hits.get(self.active_hit_idx)
    }

    fn ensure_block_expanded(&mut self, block_key: &str) {
        if self.is_block_collapsed(block_key) {
            if self.all_blocks_collapsed {
                self.toggled_blocks.insert(block_key.to_owned());
            } else {
                self.toggled_blocks.remove(block_key);
            }
        }
    }

    fn clear_item_expansion_state(&mut self) {
        self.system_prefix_expanded = false;
        self.expanded_message_indices.clear();
        self.expanded_tool_names.clear();
        self.expand_all_messages = false;
        self.json_tree_toggled_paths.clear();
        self.json_tree_expand_overrides.clear();
        self.json_expanded_strings.clear();
        self.smart_raw_cards.clear();
    }

    fn sync_active_hit_visibility(&mut self) {
        let Some(hit) = self.search_index.hits.get(self.active_hit_idx).cloned() else {
            return;
        };
        self.selected_item_id = Some(hit.item_id.clone());
        self.pending_scroll_item_id = Some(hit.item_id.clone());
        self.ensure_block_expanded(&hit.block_key);
        if hit.in_history {
            self.expanded_history_calls.insert(hit.item_id.clone());
        }
        if hit.is_system_prefix {
            self.expanded_sys_prefix_calls.insert(hit.item_id.clone());
            self.system_prefix_expanded = true;
        }
        if self.view_mode == CallTraceViewMode::Detail {
            self.detail_tab = hit.detail_tab;
        }
    }
}

fn pick_default_selection(trace: &SessionCallTrace, filter: CallTraceFilter) -> Option<String> {
    // Prefer the most recent matching LLM call; fall back to the most recent matching item.
    trace
        .items
        .iter()
        .rev()
        .find(|i| i.matches_filter(filter) && i.is_llm())
        .or_else(|| trace.items.iter().rev().find(|i| i.matches_filter(filter)))
        .map(|i| i.id().to_owned())
}

impl DesktopStore {
    /// Resolves all copyable paths and identifiers for a thread (`项目路径 / 会话路径 / 日志路径 / 会话 ID / 轨迹路径`).
    #[must_use]
    pub fn thread_copy_targets(&self, tid: &str) -> ThreadCopyTargets {
        let thread = self.threads.iter().find(|t| t.id == tid);
        let project_path = thread
            .and_then(|th| self.projects.iter().find(|p| p.id == th.project_id))
            .map(|p| p.root_path.trim().to_owned())
            .filter(|s| !s.is_empty());
        let session_path = if self.remote_ssh_target_for_thread(tid).is_some() {
            self.remote_session_info
                .get(tid)
                .map(|info| PathBuf::from(info.session_dir.as_str()))
                .unwrap_or_else(|| PathBuf::from(format!("desktop-remote/sessions/{tid}")))
        } else {
            self.thread_session_dir(tid)
        };
        let log_path = session_path.join(EVENTS_LOG_FILE_NAME);
        let trace_path = session_path.join(LLM_TRACE_FILE_NAME);
        let title = thread
            .map(|th| th.title.clone())
            .unwrap_or_else(|| tid.to_owned());
        ThreadCopyTargets {
            project_path,
            session_path,
            log_path,
            trace_path,
            session_id: tid.to_owned(),
            title,
        }
    }

    /// Applies an already-loaded `SessionCallTrace` (from local disk or Remote-SSH) into
    /// `trace_inspector`, optionally navigating into `PrimaryMode::CallTrace`.
    pub fn apply_loaded_call_trace(
        &mut self,
        thread_id: ThreadId,
        trace: SessionCallTrace,
        navigate_scroll_y: Option<f32>,
    ) {
        if let Some(scroll_y) = navigate_scroll_y {
            self.trace_inspector = Some(TraceInspectorState::from_trace(thread_id, trace));
            self.navigate_to_mode(PrimaryMode::CallTrace, scroll_y, false);
            return;
        }
        let (prev_sel, filter, query) = match self.trace_inspector.as_ref() {
            Some(cur) if cur.thread_id == thread_id => (
                cur.selected_item_id.clone(),
                cur.filter,
                cur.search_query.clone(),
            ),
            _ => {
                self.trace_inspector = Some(TraceInspectorState::from_trace(thread_id, trace));
                return;
            }
        };
        let rendered_turns = build_rendered_trace_turns(&trace);
        let search_index = search_call_trace(&rendered_turns, &query);
        let next_sel = prev_sel
            .filter(|id| {
                trace
                    .items
                    .iter()
                    .any(|i| i.id() == id && i.matches_filter(filter))
            })
            .or_else(|| pick_default_selection(&trace, filter));
        if let Some(ref mut state) = self.trace_inspector {
            state.trace = trace;
            state.rendered_turns = rendered_turns;
            state.search_index = search_index;
            if state.active_hit_idx >= state.search_index.total_hits() {
                state.active_hit_idx = 0;
            }
            state.selected_item_id = next_sel;
        }
    }

    /// Loads the session's LLM call trace from disk and enters the full-page `CallTrace` view.
    pub fn open_call_trace_for_thread(&mut self, thread_id: ThreadId, timeline_scroll_y: f32) {
        let session_dir = self.thread_session_dir(&thread_id);
        let is_acp = self.thread_agent_backend(&thread_id) != AgentBackend::Native;
        let trace = load_session_call_trace(&session_dir, is_acp);
        self.trace_inspector = Some(TraceInspectorState::from_trace(thread_id, trace));
        self.navigate_to_mode(PrimaryMode::CallTrace, timeline_scroll_y, false);
    }

    /// Reloads the active Call Trace Inspector from disk while preserving filter/mode/search.
    pub fn refresh_call_trace(&mut self) {
        let Some(ref current) = self.trace_inspector else {
            return;
        };
        let tid = current.thread_id.clone();
        let prev_sel = current.selected_item_id.clone();
        let filter = current.filter;
        let query = current.search_query.clone();
        let session_dir = self.thread_session_dir(&tid);
        let is_acp = self.thread_agent_backend(&tid) != AgentBackend::Native;
        let trace = load_session_call_trace(&session_dir, is_acp);
        let rendered_turns = build_rendered_trace_turns(&trace);
        let search_index = search_call_trace(&rendered_turns, &query);

        let next_sel = prev_sel
            .filter(|id| {
                trace
                    .items
                    .iter()
                    .any(|i| i.id() == id && i.matches_filter(filter))
            })
            .or_else(|| pick_default_selection(&trace, filter));

        if let Some(ref mut state) = self.trace_inspector {
            state.trace = trace;
            state.rendered_turns = rendered_turns;
            state.search_index = search_index;
            if state.active_hit_idx >= state.search_index.total_hits() {
                state.active_hit_idx = 0;
            }
            state.selected_item_id = next_sel;
        }
    }

    /// Leaves `PrimaryMode::CallTrace` back to the prior mode via `page_nav_stack` (or `Workspace`).
    pub fn close_call_trace(&mut self) {
        if self.primary_mode == PrimaryMode::CallTrace && self.navigate_page_back().is_none() {
            self.primary_mode = PrimaryMode::Workspace;
        }
    }

    pub fn set_call_trace_view_mode(&mut self, mode: CallTraceViewMode) {
        if let Some(ref mut state) = self.trace_inspector {
            state.view_mode = mode;
            state.display_popover_open = false;
        }
    }

    pub fn toggle_call_trace_rail(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.rail_visible = !state.rail_visible;
        }
    }

    pub fn select_call_trace_item(&mut self, item_id: String) {
        if let Some(ref mut state) = self.trace_inspector {
            state.selected_item_id = Some(item_id.clone());
            state.pending_scroll_item_id = Some(item_id);
            state.clear_item_expansion_state();
        }
    }

    /// Jumps from any turn in Conversation Stream directly into that call's Raw JSON inspector.
    pub fn jump_to_call_trace_raw_json(&mut self, item_id: String) {
        if let Some(ref mut state) = self.trace_inspector {
            state.selected_item_id = Some(item_id);
            state.view_mode = CallTraceViewMode::Detail;
            state.detail_tab = CallTraceDetailTab::RawJson;
            state.clear_item_expansion_state();
        }
    }

    pub fn set_call_trace_filter(&mut self, filter: CallTraceFilter) {
        if let Some(ref mut state) = self.trace_inspector {
            state.filter = filter;
            let keep = state.selected_item_id.as_deref().is_some_and(|id| {
                state
                    .trace
                    .items
                    .iter()
                    .any(|i| i.id() == id && i.matches_filter(filter))
            });
            if !keep {
                state.selected_item_id = pick_default_selection(&state.trace, filter);
                state.expanded_message_indices.clear();
                state.expanded_tool_names.clear();
            }
        }
    }

    pub fn set_call_trace_detail_tab(&mut self, tab: CallTraceDetailTab) {
        if let Some(ref mut state) = self.trace_inspector {
            state.detail_tab = tab;
        }
    }

    pub fn toggle_call_trace_system_prefix(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.system_prefix_expanded = !state.system_prefix_expanded;
        }
    }

    pub fn toggle_call_trace_message(&mut self, index: usize) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.expanded_message_indices.remove(&index)
        {
            state.expanded_message_indices.insert(index);
        }
    }

    pub fn toggle_call_trace_all_messages(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.expand_all_messages = !state.expand_all_messages;
            state.expanded_message_indices.clear();
        }
    }

    pub fn toggle_call_trace_tool(&mut self, tool_name: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.expanded_tool_names.remove(&tool_name)
        {
            state.expanded_tool_names.insert(tool_name);
        }
    }

    pub fn set_call_trace_json_mode(&mut self, mode: JsonViewMode) {
        if let Some(ref mut state) = self.trace_inspector {
            state.json_view_mode = mode;
        }
    }

    pub fn toggle_call_trace_json_compact(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.json_compact = !state.json_compact;
        }
    }

    pub fn toggle_call_trace_json_path(&mut self, node_key: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.json_tree_toggled_paths.remove(&node_key)
        {
            state.json_tree_toggled_paths.insert(node_key);
        }
    }

    pub fn set_call_trace_json_expand_all(&mut self, card_id: String, expand: bool) {
        if let Some(ref mut state) = self.trace_inspector {
            let prefix = format!("{card_id}:");
            state
                .json_tree_toggled_paths
                .retain(|k| !k.starts_with(&prefix));
            state.json_tree_expand_overrides.insert(card_id, expand);
        }
    }

    pub fn toggle_call_trace_json_string(&mut self, string_key: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.json_expanded_strings.remove(&string_key)
        {
            state.json_expanded_strings.insert(string_key);
        }
    }

    pub fn toggle_call_trace_smart_raw(&mut self, card_id: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.smart_raw_cards.remove(&card_id)
        {
            state.smart_raw_cards.insert(card_id);
        }
    }

    // ---- Call Trace V2: Search, Block Folding, Display Options & Folder Reveal ----

    pub fn open_call_trace_search(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.search_open = true;
            state.display_popover_open = false;
        }
    }

    pub fn close_call_trace_search(&mut self, clear_query: bool) {
        if let Some(ref mut state) = self.trace_inspector {
            state.search_open = false;
            if clear_query {
                state.search_query.clear();
                state.search_index = TraceSearchIndex::default();
                state.active_hit_idx = 0;
            }
        }
    }

    pub fn toggle_call_trace_search(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            if state.search_open {
                state.search_open = false;
            } else {
                state.search_open = true;
                state.display_popover_open = false;
            }
        }
    }

    pub fn set_call_trace_search_query(&mut self, query: String) {
        if let Some(ref mut state) = self.trace_inspector {
            if state.search_query == query {
                return;
            }
            state.search_query = query.clone();
            state.search_index = search_call_trace(&state.rendered_turns, &query);
            state.active_hit_idx = 0;
            state.sync_active_hit_visibility();
        }
    }

    pub fn step_call_trace_search_hit(&mut self, delta: isize) {
        if let Some(ref mut state) = self.trace_inspector {
            let total = state.search_index.total_hits();
            if total == 0 {
                return;
            }
            let next = (state.active_hit_idx as isize + delta).rem_euclid(total as isize) as usize;
            state.active_hit_idx = next;
            state.sync_active_hit_visibility();
        }
    }

    pub fn toggle_call_trace_block(&mut self, block_key: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.toggled_blocks.remove(&block_key)
        {
            state.toggled_blocks.insert(block_key);
        }
    }

    pub fn toggle_call_trace_all_blocks(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.all_blocks_collapsed = !state.all_blocks_collapsed;
            state.toggled_blocks.clear();
        }
    }

    pub fn toggle_call_trace_history(&mut self, call_id: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.expanded_history_calls.remove(&call_id)
        {
            state.expanded_history_calls.insert(call_id);
        }
    }

    pub fn toggle_call_trace_stream_sys_prefix(&mut self, call_id: String) {
        if let Some(ref mut state) = self.trace_inspector
            && !state.expanded_sys_prefix_calls.remove(&call_id)
        {
            state.expanded_sys_prefix_calls.insert(call_id);
        }
    }

    pub fn toggle_call_trace_display_popover(&mut self) {
        if let Some(ref mut state) = self.trace_inspector {
            state.display_popover_open = !state.display_popover_open;
        }
    }

    pub fn set_call_trace_display_opts(&mut self, opts: TraceDisplayOptions) {
        if let Some(ref mut state) = self.trace_inspector {
            state.display_opts = opts;
        }
    }

    pub fn take_call_trace_scroll_target(&mut self) -> Option<String> {
        self.trace_inspector
            .as_mut()
            .and_then(|s| s.pending_scroll_item_id.take())
    }

    /// Opens the session trace directory in the OS file manager (`open` / `xdg-open` / `explorer`).
    pub fn reveal_call_trace_dir(&mut self) {
        let Some((thread_id, dir)) = self.trace_inspector.as_ref().and_then(|s| {
            s.trace
                .trace_file_path
                .parent()
                .map(|p| (s.thread_id.clone(), p.to_path_buf()))
        }) else {
            return;
        };
        let locale = self.active_locale();
        if self.remote_ssh_target_for_thread(&thread_id).is_some() {
            self.push_toast(
                ToastLevel::Info,
                tr(
                    locale,
                    "Remote SSH trace folder (not on local disk)",
                    "远端 SSH 轨迹目录（位于远端主机）",
                ),
                Some(dir.display().to_string()),
            );
            return;
        }
        let target = if dir.exists() {
            dir.clone()
        } else if let Some(parent) = dir.parent().filter(|p| p.exists()) {
            parent.to_path_buf()
        } else {
            dir.clone()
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
                tr(locale, "Opened trace folder", "已打开轨迹目录"),
                Some(target.display().to_string()),
            ),
            Err(_) => self.push_toast(
                ToastLevel::Warning,
                tr(locale, "Trace folder path", "轨迹目录路径"),
                Some(target.display().to_string()),
            ),
        }
    }
}
