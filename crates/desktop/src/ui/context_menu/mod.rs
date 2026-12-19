//! Unified native GPUI floating context menu system for QioQio Desktop.
//!
//! Replaces `gpui-kit`'s coarse default `PopupMenu` with a single cohesive floating bubble design
//! shared across all right-click menus, cascading submenus, and text-input edit menus:
//! - Concentric `12px` outer radius / `5px` padding / `7px` hover pill radius
//! - Calibrated light & dark 1px rim + dual-layer GPUI elevation shadow
//! - `1px` inset hairline separators (`mx_2()`)
//! - Semantic icon hierarchy (`text_secondary`, `accent`, `danger` + soft red hover)
//! - Cascading submenus with hover bridge, auto left-flip, and full keyboard navigation
//!   (`↑` / `↓` / `→` / `←` / `Enter` / `Esc`)

use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{
    Copy as InputCopy, Cut as InputCut, Input, InputState, Paste as InputPaste,
    SelectAll as InputSelectAll, Textarea, TextareaState,
};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::{App, Entity, FocusHandle, Focusable as _, Pixels, Point, ScrollHandle, SharedString, Window};

use crate::i18n::tr;
use crate::state::AppState;

mod overlay;
pub use overlay::render_active_context_menu_overlay;

/// Shared callback type for context menu item selection.
pub type ContextMenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// Semantic tone for a context menu action row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuTone {
    Default,
    Accent,
    Danger,
}

/// One entry inside a unified [`ActiveContextMenu`].
pub enum ContextMenuEntry {
    Item {
        id: SharedString,
        label: SharedString,
        icon: Option<LucideIcon>,
        shortcut: Option<SharedString>,
        tone: ContextMenuTone,
        disabled: bool,
        checked: bool,
        on_select: ContextMenuAction,
    },
    Submenu {
        id: SharedString,
        label: SharedString,
        icon: Option<LucideIcon>,
        disabled: bool,
        entries: Vec<ContextMenuEntry>,
    },
    Separator,
    Header(SharedString),
}

impl ContextMenuEntry {
    #[must_use]
    pub fn is_selectable(&self) -> bool {
        matches!(
            self,
            Self::Item {
                disabled: false,
                ..
            } | Self::Submenu {
                disabled: false,
                ..
            }
        )
    }
}

/// Live transient context menu state stored on `DesktopStore` and rendered by `DesktopShell`.
pub struct ActiveContextMenu {
    pub menu_id: SharedString,
    pub generation: u64,
    pub position: Point<Pixels>,
    pub entries: Vec<ContextMenuEntry>,
    pub selected_index: Option<usize>,
    pub open_submenu_index: Option<usize>,
    pub submenu_selected_index: Option<usize>,
    pub focus_handle: FocusHandle,
    pub restore_focus: Option<FocusHandle>,
    scroll: Option<ScrollHandle>,
}

/// Ergonomic builder for constructing unified QioQio context menus.
pub struct ContextMenuBuilder {
    menu_id: SharedString,
    entries: Vec<ContextMenuEntry>,
}

impl ContextMenuBuilder {
    #[must_use]
    pub fn new(menu_id: impl Into<SharedString>) -> Self {
        Self {
            menu_id: menu_id.into(),
            entries: Vec::new(),
        }
    }

    #[must_use]
    pub fn header(mut self, title: impl Into<SharedString>) -> Self {
        self.entries.push(ContextMenuEntry::Header(title.into()));
        self
    }

    #[must_use]
    pub fn separator(mut self) -> Self {
        if !self.entries.is_empty()
            && !matches!(self.entries.last(), Some(ContextMenuEntry::Separator))
        {
            self.entries.push(ContextMenuEntry::Separator);
        }
        self
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn item_full(
        mut self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: Option<LucideIcon>,
        shortcut: Option<SharedString>,
        tone: ContextMenuTone,
        disabled: bool,
        checked: bool,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.entries.push(ContextMenuEntry::Item {
            id: id.into(),
            label: label.into(),
            icon,
            shortcut,
            tone,
            disabled,
            checked,
            on_select: Rc::new(on_select),
        });
        self
    }

    #[must_use]
    pub fn item(
        self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: Option<LucideIcon>,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.item_full(
            id,
            label,
            icon,
            None,
            ContextMenuTone::Default,
            false,
            false,
            on_select,
        )
    }

    #[must_use]
    pub fn item_with_shortcut(
        self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: Option<LucideIcon>,
        shortcut: impl Into<SharedString>,
        disabled: bool,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.item_full(
            id,
            label,
            icon,
            Some(shortcut.into()),
            ContextMenuTone::Default,
            disabled,
            false,
            on_select,
        )
    }

    #[must_use]
    pub fn danger_item(
        self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: Option<LucideIcon>,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.item_full(
            id,
            label,
            icon,
            None,
            ContextMenuTone::Danger,
            false,
            false,
            on_select,
        )
    }

    #[must_use]
    pub fn submenu(
        mut self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: Option<LucideIcon>,
        build: impl FnOnce(Self) -> Self,
    ) -> Self {
        let sub_id: SharedString = id.into();
        let (_, entries) = build(Self::new(sub_id.clone())).finish();
        if !entries.is_empty() {
            self.entries.push(ContextMenuEntry::Submenu {
                id: sub_id,
                label: label.into(),
                icon,
                disabled: false,
                entries,
            });
        }
        self
    }

    #[must_use]
    pub fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }

    fn finish(mut self) -> (SharedString, Vec<ContextMenuEntry>) {
        while matches!(self.entries.last(), Some(ContextMenuEntry::Separator)) {
            self.entries.pop();
        }
        (self.menu_id, self.entries)
    }
}

/// Platform-appropriate compact shortcut label (`⌘C` on macOS, `Ctrl+C` on Linux/Windows).
#[must_use]
pub fn platform_shortcut(mac: &'static str, other: &'static str) -> SharedString {
    if cfg!(target_os = "macos") {
        mac.into()
    } else {
        other.into()
    }
}

/// Opens a unified floating context menu anchored at `position` (window coordinates), focusing the
/// menu's own `FocusHandle` synchronously so text inputs preserve their selection highlight.
pub fn open_context_menu(
    app_state: &Entity<AppState>,
    position: Point<Pixels>,
    builder: ContextMenuBuilder,
    window: &mut Window,
    cx: &mut App,
) {
    let (menu_id, entries) = builder.finish();
    if entries.is_empty() {
        return;
    }
    let restore_focus = window.focused(cx);
    let focus_handle = cx.focus_handle();
    focus_handle.focus(window, cx);

    app_state.update(cx, |s, cx| {
        let next_gen = s
            .store
            .active_context_menu
            .as_ref()
            .map_or(1, |m| m.generation.wrapping_add(1));
        let scroll = (menu_id.as_ref() == "dock-add").then(ScrollHandle::new);
        s.store.active_context_menu = Some(ActiveContextMenu {
            menu_id,
            scroll,
            generation: next_gen,
            position,
            entries,
            selected_index: None,
            open_submenu_index: None,
            submenu_selected_index: None,
            focus_handle,
            restore_focus,
        });
        cx.notify();
    });
}

/// Closes any open context menu and restores focus if it still lives on the menu.
pub fn dismiss_context_menu(app_state: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let restore = app_state.update(cx, |s, cx| {
        let prev = s.store.active_context_menu.take();
        if prev.is_some() {
            cx.notify();
        }
        prev.and_then(|m| {
            let menu_was_focused = m.focus_handle.is_focused(window);
            menu_was_focused.then_some(m.restore_focus).flatten()
        })
    });
    if let Some(handle) = restore {
        handle.focus(window, cx);
    }
}

fn next_selectable_index(
    entries: &[ContextMenuEntry],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let selectable: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(ix, entry)| entry.is_selectable().then_some(ix))
        .collect();
    if selectable.is_empty() {
        return None;
    }
    Some(match current {
        None => {
            if delta >= 0 {
                selectable[0]
            } else {
                *selectable.last().unwrap_or(&selectable[0])
            }
        }
        Some(cur) => match selectable.iter().position(|&ix| ix == cur) {
            Some(p) => {
                let len = selectable.len() as isize;
                let target = (p as isize + delta).rem_euclid(len) as usize;
                selectable[target]
            }
            None => selectable[0],
        },
    })
}

/// Moves keyboard selection (`delta = -1` for Up, `+1` for Down) across the active menu level
/// (submenu when a submenu item is focused, otherwise root menu).
pub fn move_context_menu_selection(
    app_state: &Entity<AppState>,
    delta: isize,
    cx: &mut App,
) -> bool {
    app_state.update(cx, |s, cx| {
        let Some(menu) = s.store.active_context_menu.as_mut() else {
            return false;
        };
        if let Some(sub_ix) = menu.open_submenu_index
            && menu.submenu_selected_index.is_some()
            && let Some(ContextMenuEntry::Submenu { entries, .. }) = menu.entries.get(sub_ix)
        {
            menu.submenu_selected_index =
                next_selectable_index(entries, menu.submenu_selected_index, delta);
            cx.notify();
            return true;
        }
        if let Some(next) = next_selectable_index(&menu.entries, menu.selected_index, delta) {
            menu.selected_index = Some(next);
            if let Some(scroll) = &menu.scroll {
                scroll.scroll_to_item(next);
            }
            if menu.open_submenu_index != Some(next) {
                menu.open_submenu_index = None;
                menu.submenu_selected_index = None;
            }
            cx.notify();
        }
        true
    })
}

/// Opens the submenu of the currently selected parent row (bound to `ArrowRight`).
pub fn open_selected_context_submenu(app_state: &Entity<AppState>, cx: &mut App) -> bool {
    app_state.update(cx, |s, cx| {
        let Some(menu) = s.store.active_context_menu.as_mut() else {
            return false;
        };
        let target_ix = menu.selected_index.or(menu.open_submenu_index);
        let Some(ix) = target_ix else {
            return false;
        };
        let Some(ContextMenuEntry::Submenu {
            disabled: false,
            entries,
            ..
        }) = menu.entries.get(ix)
        else {
            return false;
        };
        menu.open_submenu_index = Some(ix);
        menu.submenu_selected_index = next_selectable_index(entries, None, 1);
        cx.notify();
        true
    })
}

/// Closes any open submenu and returns keyboard focus to its parent row (bound to `ArrowLeft`).
pub fn close_context_submenu(app_state: &Entity<AppState>, cx: &mut App) -> bool {
    app_state.update(cx, |s, cx| {
        let Some(menu) = s.store.active_context_menu.as_mut() else {
            return false;
        };
        let Some(sub_ix) = menu.open_submenu_index.take() else {
            return false;
        };
        menu.submenu_selected_index = None;
        menu.selected_index = Some(sub_ix);
        cx.notify();
        true
    })
}

/// Activates the currently keyboard-selected item in the active context menu (or opens a selected
/// submenu when `Enter` is pressed on it).
pub fn activate_selected_context_menu_item(
    app_state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    enum Outcome {
        Run(ContextMenuAction, Option<FocusHandle>),
        OpenedSubmenu,
        None,
    }

    let outcome = app_state.update(cx, |s, cx| {
        let Some(menu) = s.store.active_context_menu.as_mut() else {
            return Outcome::None;
        };
        if let Some(sub_ix) = menu.open_submenu_index
            && let Some(child_ix) = menu.submenu_selected_index
            && let Some(ContextMenuEntry::Submenu { entries, .. }) = menu.entries.get(sub_ix)
            && let Some(ContextMenuEntry::Item {
                disabled: false,
                on_select,
                ..
            }) = entries.get(child_ix)
        {
            let cb = Rc::clone(on_select);
            let restore = s
                .store
                .active_context_menu
                .take()
                .and_then(|m| m.restore_focus);
            cx.notify();
            return Outcome::Run(cb, restore);
        }

        let Some(ix) = menu.selected_index else {
            return Outcome::None;
        };
        match menu.entries.get(ix) {
            Some(ContextMenuEntry::Item {
                disabled: false,
                on_select,
                ..
            }) => {
                let cb = Rc::clone(on_select);
                let restore = s
                    .store
                    .active_context_menu
                    .take()
                    .and_then(|m| m.restore_focus);
                cx.notify();
                Outcome::Run(cb, restore)
            }
            Some(ContextMenuEntry::Submenu {
                disabled: false,
                entries,
                ..
            }) => {
                menu.open_submenu_index = Some(ix);
                menu.submenu_selected_index = next_selectable_index(entries, None, 1);
                cx.notify();
                Outcome::OpenedSubmenu
            }
            _ => Outcome::None,
        }
    });

    match outcome {
        Outcome::Run(cb, restore) => {
            if let Some(handle) = restore {
                handle.focus(window, cx);
            }
            cb(window, cx);
            true
        }
        Outcome::OpenedSubmenu => true,
        Outcome::None => false,
    }
}

/// Helper for opening the unified localized edit context menu (`Cut / Copy / Paste | Select All`)
/// on any `Textarea` or `Input` while keeping text selection highlight intact.
#[allow(clippy::too_many_arguments)]
fn open_edit_menu_for_input(
    app_state: &Entity<AppState>,
    focus_handle: FocusHandle,
    editable: bool,
    copyable: bool,
    has_text: bool,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let locale = app_state.read(cx).store.active_locale();
    let fh_cut = focus_handle.clone();
    let fh_copy = focus_handle.clone();
    let fh_paste = focus_handle.clone();
    let fh_all = focus_handle;

    let menu = ContextMenuBuilder::new("input-edit-menu")
        .item_full(
            "edit-cut",
            tr(locale, "Cut", "剪切"),
            Some(LucideIcon::Scissors),
            Some(platform_shortcut("⌘X", "Ctrl+X")),
            ContextMenuTone::Default,
            !(editable && copyable),
            false,
            move |window, cx| {
                fh_cut.focus(window, cx);
                window.dispatch_action(Box::new(InputCut), cx);
            },
        )
        .item_full(
            "edit-copy",
            tr(locale, "Copy", "复制"),
            Some(LucideIcon::Copy),
            Some(platform_shortcut("⌘C", "Ctrl+C")),
            ContextMenuTone::Default,
            !copyable,
            false,
            move |window, cx| {
                fh_copy.focus(window, cx);
                window.dispatch_action(Box::new(InputCopy), cx);
            },
        )
        .item_full(
            "edit-paste",
            tr(locale, "Paste", "粘贴"),
            Some(LucideIcon::ClipboardPaste),
            Some(platform_shortcut("⌘V", "Ctrl+V")),
            ContextMenuTone::Default,
            !editable,
            false,
            move |window, cx| {
                fh_paste.focus(window, cx);
                window.dispatch_action(Box::new(InputPaste), cx);
            },
        )
        .separator()
        .item_full(
            "edit-select-all",
            tr(locale, "Select all", "全选"),
            Some(LucideIcon::Check),
            Some(platform_shortcut("⌘A", "Ctrl+A")),
            ContextMenuTone::Default,
            !has_text,
            false,
            move |window, cx| {
                fh_all.focus(window, cx);
                window.dispatch_action(Box::new(InputSelectAll), cx);
            },
        );

    open_context_menu(app_state, position, menu, window, cx);
}

/// Attaches the unified QioQio edit context menu to a multi-line [`Textarea`].
#[must_use]
pub fn with_textarea_edit_context_menu(
    textarea: Textarea,
    state: &Entity<TextareaState>,
    app_state: &Entity<AppState>,
) -> Textarea {
    let st_input = state.clone();
    let app = app_state.clone();
    textarea.context_menu(move |_native, window, cx| {
        let (focus_handle, editable, copyable, has_text) = {
            let guard = st_input.read(cx);
            let caps = guard.context_menu_capabilities();
            (
                guard.focus_handle(cx),
                !caps.is_disabled() && !caps.is_readonly(),
                caps.is_copyable(),
                !guard.value().is_empty(),
            )
        };
        open_edit_menu_for_input(
            &app,
            focus_handle,
            editable,
            copyable,
            has_text,
            window.mouse_position(),
            window,
            cx,
        );
        NativeMenu::new()
    })
}

/// Attaches the unified QioQio edit context menu to a single-line [`Input`].
#[must_use]
pub fn with_input_edit_context_menu(
    input: Input,
    state: &Entity<InputState>,
    app_state: &Entity<AppState>,
) -> Input {
    let st_input = state.clone();
    let app = app_state.clone();
    input.context_menu(move |_native, window, cx| {
        let (focus_handle, editable, copyable, has_text) = {
            let guard = st_input.read(cx);
            let caps = guard.context_menu_capabilities();
            (
                guard.focus_handle(cx),
                !caps.is_disabled() && !caps.is_readonly(),
                caps.is_copyable(),
                !guard.value().is_empty(),
            )
        };
        open_edit_menu_for_input(
            &app,
            focus_handle,
            editable,
            copyable,
            has_text,
            window.mouse_position(),
            window,
            cx,
        );
        NativeMenu::new()
    })
}
