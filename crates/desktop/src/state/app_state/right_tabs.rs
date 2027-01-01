//! Right-dock documents scoped to their owning conversation. Open tabs are
//! session UI state; a child tab is not a runtime capability.
use super::child_threads::ChildKey;
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DockItem {
    Tool(RightDockTab),
    File(String),
    Web(crate::domain::WebTabId),
    Child(ChildKey),
}

impl DockItem {
    pub(crate) fn id(&self) -> String {
        match self {
            Self::File(path) => format!("file-{path}"),
            Self::Web(tab_id) => format!("web-{tab_id}"),
            Self::Child(key) => format!("child-{}-{}", key.turn, key.call),
            Self::Tool(tab) => match tab {
                RightDockTab::Files => "files",
                RightDockTab::Diff => "diff",
                RightDockTab::Blackboard => "blackboard",
                RightDockTab::FactCloud => "fact-cloud",
                RightDockTab::Research => "research",
                RightDockTab::SessionTree => "tree",
                RightDockTab::Web => "web",
                RightDockTab::DevPanel => "dev",
                _ => "picker",
            }
            .into(),
        }
    }
}

#[derive(Default)]
struct FileTabView {
    source: bool,
    source_scroll: gpui_kit::ScrollHandle,
    rendered_scroll: gpui_kit::ScrollHandle,
    highlighted_lines: Vec<std::ops::RangeInclusive<usize>>,
    pending_scroll_line: Option<(usize, u64)>,
}

#[derive(Default)]
struct TabDeck {
    items: Vec<DockItem>,
    active: Option<DockItem>,
    file_expanded: bool,
    file_views: HashMap<String, FileTabView>,
    scroll_gen_seq: u64,
}

impl TabDeck {
    fn select(&mut self, item: DockItem) {
        if !self.items.contains(&item) {
            if let DockItem::File(path) = &item {
                self.file_views.entry(path.clone()).or_default();
            }
            self.items.push(item.clone());
        }
        self.active = Some(item);
        self.file_expanded = false;
    }

    fn close(&mut self, item: &DockItem) -> bool {
        let Some(index) = self.items.iter().position(|current| current == item) else {
            return false;
        };
        self.items.remove(index);
        if let DockItem::File(path) = item {
            self.file_views.remove(path);
        }
        if self.active.as_ref() != Some(item) {
            return false;
        }
        self.file_expanded = false;
        self.active = self.items.get(index).or_else(|| self.items.last()).cloned();
        true
    }
}

#[derive(Default)]
pub(crate) struct RightTabs(
    HashMap<Option<ThreadId>, TabDeck>,
    // Only the visible file is cached. Switching back through a tab reloads
    // the current workspace file and never resurrects another thread's bytes.
    pub(super) Option<crate::ui::composer::attachments::AttachmentPreviewData>,
);

impl DesktopStore {
    pub(crate) fn dock_items(&self) -> &[DockItem] {
        self.right_tabs
            .0
            .get(&self.active_thread_id)
            .map_or(&[], |d| &d.items)
    }

    pub(crate) fn selected_dock_item(&self) -> Option<&DockItem> {
        self.right_tabs
            .0
            .get(&self.active_thread_id)?
            .active
            .as_ref()
    }

    // Only an actual document or image can replace the conversation. The
    // file browser and missing/unsupported-file notices stay in the sidebar.
    pub(crate) fn file_preview_expansion(&self) -> Option<bool> {
        use crate::ui::composer::attachments::AttachmentPreviewData::{Image, Text};
        let deck = self.right_tabs.0.get(&self.active_thread_id)?;
        if self.right_dock_tab == RightDockTab::Files
            && matches!(deck.active, Some(DockItem::File(_)))
            && matches!(self.file_preview_data(), Some(Text { .. } | Image { .. }))
        {
            Some(deck.file_expanded)
        } else {
            None
        }
    }

    pub(crate) fn set_file_preview_expanded(&mut self, expanded: bool) {
        if let Some(deck) = self.right_tabs.0.get_mut(&self.active_thread_id) {
            deck.file_expanded = expanded;
        }
    }

    pub(crate) fn dock_file_prefers_source(&self, path: &str) -> bool {
        self.right_tabs.0.get(&self.active_thread_id)
            .and_then(|deck| deck.file_views.get(path))
            .is_some_and(|view| view.source)
    }

    pub(crate) fn set_dock_file_prefers_source(&mut self, path: &str, source: bool) {
        let Some(deck) = self.right_tabs.0.get_mut(&self.active_thread_id) else {
            return;
        };
        if !matches!(deck.active.as_ref(), Some(DockItem::File(active)) if active == path) {
            return;
        }
        if let Some(view) = deck.file_views.get_mut(path) {
            view.source = source;
        }
    }

    pub(crate) fn dock_file_source_scroll(&self, path: &str) -> Option<gpui_kit::ScrollHandle> {
        let deck = self.right_tabs.0.get(&self.active_thread_id)?;
        Some(deck.file_views.get(path)?.source_scroll.clone())
    }

    pub(crate) fn dock_file_rendered_scroll(&self, path: &str) -> Option<gpui_kit::ScrollHandle> {
        let deck = self.right_tabs.0.get(&self.active_thread_id)?;
        Some(deck.file_views.get(path)?.rendered_scroll.clone())
    }

    pub(crate) fn dock_file_highlight_lines(
        &self,
        path: &str,
    ) -> Vec<std::ops::RangeInclusive<usize>> {
        self.right_tabs
            .0
            .get(&self.active_thread_id)
            .and_then(|deck| deck.file_views.get(path))
            .map(|view| view.highlighted_lines.clone())
            .unwrap_or_default()
    }

    pub(crate) fn dock_file_scroll_target(&self, path: &str) -> Option<(usize, u64)> {
        self.right_tabs
            .0
            .get(&self.active_thread_id)?
            .file_views
            .get(path)?
            .pending_scroll_line
    }

    pub(crate) fn set_dock_file_highlight_lines(
        &mut self,
        path: &str,
        ranges: Vec<std::ops::RangeInclusive<usize>>,
    ) {
        let Some(deck) = self.right_tabs.0.get_mut(&self.active_thread_id) else {
            return;
        };
        let next_gen = if ranges.is_empty() {
            None
        } else {
            deck.scroll_gen_seq = deck.scroll_gen_seq.wrapping_add(1).max(1);
            ranges.first().map(|r| (*r.start(), deck.scroll_gen_seq))
        };
        if let Some(view) = deck.file_views.get_mut(path) {
            view.highlighted_lines = ranges;
            view.pending_scroll_line = next_gen;
        }
    }

    pub(crate) fn trigger_dock_file_scroll_to_highlight(&mut self, path: &str) {
        let Some(deck) = self.right_tabs.0.get_mut(&self.active_thread_id) else {
            return;
        };
        let Some(first_line) = deck
            .file_views
            .get(path)
            .and_then(|view| view.highlighted_lines.first().map(|r| *r.start()))
        else {
            return;
        };
        deck.scroll_gen_seq = deck.scroll_gen_seq.wrapping_add(1).max(1);
        let scroll_gen = deck.scroll_gen_seq;
        if let Some(view) = deck.file_views.get_mut(path) {
            view.pending_scroll_line = Some((first_line, scroll_gen));
        }
    }

    fn current_dock_item(&self) -> Option<DockItem> {
        match self.right_dock_tab {
            RightDockTab::DevPanel if !self.is_dev_mode() => None,
            RightDockTab::SurfacePicker => None,
            RightDockTab::ChildConversation => self.selected_child().cloned().map(DockItem::Child),
            RightDockTab::Files => Some(
                self.file_tree_preview_path
                    .clone()
                    .map_or(DockItem::Tool(RightDockTab::Files), DockItem::File),
            ),
            RightDockTab::Web => Some(
                self.active_web_tab_id_for_active_thread()
                    .map_or(DockItem::Tool(RightDockTab::Web), DockItem::Web),
            ),
            tab => Some(DockItem::Tool(tab)),
        }
    }

    pub(crate) fn sync_dock_tabs(&mut self) -> bool {
        if !self.right_dock_open || self.primary_mode != PrimaryMode::Workspace {
            return false;
        }
        let Some(item) = self.current_dock_item() else {
            return false;
        };
        if self.selected_dock_item() == Some(&item) {
            return false;
        }
        self.remember_dock_item(item);
        true
    }

    pub(crate) fn remember_dock_item(&mut self, item: DockItem) {
        self.right_tabs
            .0
            .entry(self.active_thread_id.clone())
            .or_default()
            .select(item);
    }

    pub(crate) fn activate_dock_item(&mut self, item: DockItem) {
        if item == DockItem::Tool(RightDockTab::DevPanel) && !self.is_dev_mode() {
            return;
        }
        match item.clone() {
            DockItem::Child(key) => {
                if self.active_thread_id.as_deref() == Some(key.parent.as_str()) {
                    self.open_child(&key.turn, &key.call);
                }
                return;
            }
            DockItem::File(path) => {
                self.load_file_tree_preview(&path);
                self.right_dock_tab = RightDockTab::Files;
            }
            DockItem::Web(ref tab_id) => {
                self.activate_web_tab_in_store(tab_id);
                self.right_dock_tab = RightDockTab::Web;
                self.file_tree_preview_path = None;
                self.file_tree_preview_content = None;
                self.right_tabs.1 = None;
            }
            DockItem::Tool(tab) => {
                self.right_dock_tab = tab;
                self.file_tree_preview_path = None;
                self.file_tree_preview_content = None;
                self.right_tabs.1 = None;
                if tab == RightDockTab::Blackboard {
                    self.blackboard_ui.clear_unread();
                    self.blackboard_ui.invalidate();
                } else if tab == RightDockTab::FactCloud {
                    self.refresh_fact_cloud_snapshot();
                } else if tab == RightDockTab::Research {
                    self.research_ui.invalidate();
                }
            }
        }
        self.remember_dock_item(item);
        self.selected_room_inspector = None;
        self.child_review_expanded = false;
        self.right_dock_open = true;
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        self.web_expanded = false;
    }

    /// Purge developer-only tabs from each thread when the last developer gate is disabled.
    pub(crate) fn prune_disabled_dev_dock(&mut self) {
        if self.is_dev_mode() {
            return;
        }
        let dev = DockItem::Tool(RightDockTab::DevPanel);
        for deck in self.right_tabs.0.values_mut() {
            deck.close(&dev);
        }
        if self.right_dock_tab == RightDockTab::DevPanel {
            let open = self.right_dock_open;
            self.restore_dock_item();
            self.right_dock_open = open && self.selected_dock_item().is_some();
        }
    }

    pub(crate) fn close_dock_item(&mut self, item: &DockItem) {
        if let DockItem::Web(tab_id) = item {
            self.cleanup_closed_web_tab(tab_id);
        }
        let Some(deck) = self.right_tabs.0.get_mut(&self.active_thread_id) else {
            return;
        };
        if !deck.close(item) {
            return;
        }
        self.restore_dock_item();
        if self.dock_items().is_empty() {
            self.right_dock_open = false;
        }
    }

    pub(super) fn seed_lazy_web_dock_item(&mut self, thread_id: &str, tab_id: &str) {
        let deck = self.right_tabs.0.entry(Some(thread_id.to_owned())).or_default();
        let item = DockItem::Web(tab_id.to_owned());
        if !deck.items.contains(&item) {
            deck.items.push(item.clone());
        }
        if deck.active.is_none() {
            deck.active = Some(item);
        }
    }

    pub(super) fn remove_dock_item_without_restoring(&mut self, thread_id: &str, item: &DockItem) -> bool {
        let Some(deck) = self.right_tabs.0.get_mut(&Some(thread_id.to_owned())) else {
            return false;
        };
        deck.close(item)
    }

    fn restore_dock_item(&mut self) {
        self.child_review_expanded = false;
        self.web_expanded = false;
        if let Some(item) = self.selected_dock_item().cloned() {
            self.activate_dock_item(item);
        } else {
            self.right_dock_tab = RightDockTab::SurfacePicker;
            self.file_tree_preview_path = None;
            self.file_tree_preview_content = None;
            self.right_tabs.1 = None;
            self.diff_review_expanded = false;
            self.blackboard_expanded = false;
            self.fact_cloud_expanded = false;
            self.research_expanded = false;
            self.web_expanded = false;
        }
    }

    pub(super) fn restore_thread_dock(&mut self) {
        self.child_review_expanded = false;
        self.web_expanded = false;
        let visible = self.right_dock_open;
        if self.right_tabs.0.contains_key(&self.active_thread_id) {
            if !visible
                && matches!(self.selected_dock_item(), Some(DockItem::Web(_)))
            {
                self.right_dock_tab = RightDockTab::Web;
                self.file_tree_preview_path = None;
                self.file_tree_preview_content = None;
                self.right_tabs.1 = None;
            } else {
                self.restore_dock_item();
            }
        } else {
            self.right_dock_tab = RightDockTab::Files;
            self.file_tree_preview_path = None;
            self.file_tree_preview_content = None;
            self.right_tabs.1 = None;
        }
        // An explicitly cleared tab deck stays folded when revisiting its thread.
        // The header can still reopen the picker deliberately.
        self.right_dock_open = visible && self.right_dock_tab != RightDockTab::SurfacePicker;
    }

    pub(super) fn forget_thread_dock(&mut self, id: &str) {
        self.right_tabs.0.remove(&Some(id.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_identity_deduplicates_and_closing_active_selects_a_neighbor() {
        let mut deck = TabDeck::default();
        let a = DockItem::Child(ChildKey::new("parent", "turn", "first"));
        let b = DockItem::Child(ChildKey::new("parent", "turn", "second"));
        let c = DockItem::File("README.md".into());
        for item in [&a, &b, &c, &b] {
            deck.select(item.clone());
        }
        assert_eq!(deck.items, vec![a.clone(), b.clone(), c.clone()]);
        assert!(!deck.close(&a));
        assert_eq!(deck.active.as_ref(), Some(&b));
        assert!(deck.close(&b));
        assert_eq!(deck.active.as_ref(), Some(&c));
        assert!(deck.close(&c));
        assert!(deck.active.is_none());
    }
}
