use std::collections::HashSet;

/// In-memory sidebar selection. Opening a conversation and selecting a range are separate.
#[derive(Default)]
pub(crate) struct SidebarSelection {
    anchor: Option<String>,
    selected: HashSet<String>,
}

impl SidebarSelection {
    pub(crate) fn selected(&self) -> &HashSet<String> {
        &self.selected
    }

    pub(crate) fn clear_range(&mut self) -> bool {
        let had_selection = !self.selected.is_empty();
        self.selected.clear();
        had_selection
    }

    pub(crate) fn set_anchor(&mut self, id: &str) {
        self.anchor = Some(id.to_owned());
        self.clear_range();
    }

    pub(crate) fn select_range(
        &mut self,
        visible: &[String],
        current: Option<&str>,
        endpoint: &str,
    ) -> bool {
        let index_of = |id: &str| visible.iter().position(|row| row == id);
        let start = self
            .anchor
            .as_deref()
            .and_then(index_of)
            .or_else(|| current.and_then(index_of));
        let (Some(start), Some(end)) = (start, index_of(endpoint)) else {
            return false;
        };
        self.anchor = Some(visible[start].clone());
        self.selected = visible[start.min(end)..=start.max(end)]
            .iter()
            .cloned()
            .collect();
        true
    }

    /// Hidden/collapsed rows never become targets of an action on the visible list.
    pub(crate) fn context_targets(&mut self, visible: &[String], clicked: &str) -> Vec<String> {
        if self.selected.contains(clicked) {
            let visible_selection: Vec<_> = visible
                .iter()
                .filter(|id| self.selected.contains(*id))
                .cloned()
                .collect();
            if visible_selection.len() > 1 {
                return visible_selection;
            }
        }
        self.set_anchor(clicked);
        vec![clicked.to_owned()]
    }
}

#[cfg(test)]
mod tests {
    use super::SidebarSelection;

    #[test]
    fn ranges_use_visual_order_and_menus_ignore_hidden_rows() {
        let rows: Vec<_> = ["pinned", "b", "a", "archived"].map(str::to_owned).into();
        let mut selection = SidebarSelection::default();
        selection.set_anchor("a");
        assert!(selection.select_range(&rows, None, "pinned"));
        assert_eq!(selection.context_targets(&rows, "b"), ["pinned", "b", "a"]);
        let filtered: Vec<_> = ["pinned", "a", "archived"].map(str::to_owned).into();
        assert_eq!(
            selection.context_targets(&filtered, "pinned"),
            ["pinned", "a"]
        );
        assert_eq!(selection.context_targets(&rows, "archived"), ["archived"]);
        assert!(selection.selected().is_empty());
        assert!(selection.select_range(&rows, None, "a"));
        assert_eq!(selection.context_targets(&rows, "a"), ["a", "archived"]);
    }
}
