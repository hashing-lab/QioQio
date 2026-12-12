use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use crate::state::sidebar_selection::SidebarSelection;

/// One snapshot per rendered sidebar. Register only the rows actually constructed,
/// in paint order; handlers share that exact snapshot, not a second sorted list.
#[derive(Clone)]
pub(super) struct SidebarRows {
    order: Rc<RefCell<Vec<String>>>,
    selected: Rc<HashSet<String>>,
}

impl SidebarRows {
    pub(super) fn new(selection: &SidebarSelection) -> Self {
        Self {
            order: Rc::default(),
            selected: Rc::new(selection.selected().clone()),
        }
    }

    pub(super) fn register(&self, id: &str) -> bool {
        self.order.borrow_mut().push(id.to_owned());
        self.selected.contains(id)
    }

    pub(super) fn order(&self) -> std::cell::Ref<'_, Vec<String>> {
        self.order.borrow()
    }
}
