use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::{InteractiveElementExt as _, Tabs};
use gpui_kit::component::scroll::ScrollableMask;
use crate::ui::panel_tabs::{close_button, panel_tab, tab_edge_fades};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{RightDockTab, TimelineItem};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::state::app_state::child_threads::{ChildKey, is_delegation};
use crate::state::app_state::right_tabs::DockItem;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{ControlSize, icon_button};

pub(super) fn render_tab_strip(
    app: &Entity<AppState>,
    palette: &DesktopPalette,
    scroll: &ScrollHandle,
    add_focus: &FocusHandle,
    toggle_focus: &FocusHandle,
    show_dev: bool,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let items = store.dock_items().iter().filter(|item| {
        show_dev || **item != DockItem::Tool(RightDockTab::DevPanel)
    }).cloned().collect::<Vec<_>>();
    let inspected_member = store
        .active_room_inspector()
        .map(|(_, member, _)| (member.id.clone(), member.handle.clone(), member.display_name.clone()));
    let selected = store.selected_dock_item();
    let menu_state = app.clone();
    let menu_scroll = scroll.clone();
    let add_focus = add_focus.clone();
    let add_label = tr(locale, "Open a tab", "打开标签页");
    let add = icon_button(
        "dock-add-tab",
        IconName::Plus,
        ControlSize::Compact,
        palette,
    )
    .track_focus(&add_focus)
    .accessibility_label(add_label)
    .tooltip(add_label)
    .on_click(move |ev, window, cx| {
        // The menu restores focus to the control that opened it.
        add_focus.focus(window, cx);
        let menu = build_menu(
            &menu_state,
            &menu_scroll,
            menu_state.read(cx).store.is_dev_mode(),
            cx,
        );
        open_context_menu(&menu_state, ev.position(), menu, window, cx);
    });
    // A manually reopened empty dock still needs an entry point for new tabs.
    if items.is_empty() && inspected_member.is_none() {
        return div().min_w_0().child(add).into_any_element();
    }

    let total_tabs = items.len() + usize::from(inspected_member.is_some());
    let mut tabs = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let (label, icon) = item_label(item, store, locale);
            let is_selected = inspected_member.is_none() && selected == Some(item);
            let select_state = app.clone();
            let select_item = item.clone();
            let close_state = app.clone();
            let close_item = item.clone();
            let toggle_focus = toggle_focus.clone();
            let full_title = match item {
                DockItem::File(path) => path.clone(),
                DockItem::Web(tab_id) => store
                    .web_tabs
                    .get(tab_id)
                    .map(|t| {
                        if t.url.trim().is_empty() {
                            t.display_title().to_owned()
                        } else {
                            format!("{} — {}", t.display_title(), t.url)
                        }
                    })
                    .unwrap_or_else(|| label.clone()),
                _ => label.clone(),
            };
            let web_has_unread_errors = matches!(item, DockItem::Web(tab_id) if store.web_tabs.get(tab_id).is_some_and(|t| t.unread_error_count > 0));
            let close_label = match locale {
                Locale::ZhCn => format!("关闭「{full_title}」"),
                Locale::EnUs => format!("Close {full_title}"),
            };
            let dismiss = move |window: &mut gpui_kit::Window, cx: &mut App| {
                cx.stop_propagation();
                let collapsed = close_state.update(cx, |s, cx| {
                    let was_open = s.store.right_dock_open;
                    s.store.close_dock_item(&close_item);
                    cx.notify();
                    was_open && !s.store.right_dock_open
                });
                if collapsed {
                    toggle_focus.focus(window, cx);
                }
            };
            let dismiss_middle = dismiss.clone();
            let close = close_button(
                ElementId::Name(format!("dock-tab-close-{}", item.id()).into()),
                close_label, palette, cx,
            )
            .on_click(move |_, window, cx| {
                dismiss(window, cx);
            });
            let tab = panel_tab(ElementId::Name(format!("dock-tab-{}", item.id()).into()), is_selected, palette, cx)
                .accessibility_label(full_title.clone())
                .set_position(index + 1, total_tabs)
                // Leave room for the fixed add/expand actions at the minimum dock width.
                .max_w(px(if matches!(item, DockItem::Child(_)) { 138. } else { 184. }))
                .on_mouse_down(gpui_kit::MouseButton::Middle, move |_, window, cx| {
                    dismiss_middle(window, cx);
                })
                .on_click(move |_, _, cx| activate(&select_state, &select_item, cx))
                .child(match item {
                    DockItem::File(path) => crate::ui::file_icons::render_file_type_icon(
                        path,
                        palette.controls.icon_sm,
                        palette,
                    ),
                    _ => Icon::new(icon)
                        .size(palette.controls.icon_sm)
                        .flex_shrink_0()
                        .into_any_element(),
                })
                .child(div().min_w_0().truncate().child(label))
                .when(web_has_unread_errors, |row| {
                    row.child(div().size(px(6.0)).flex_shrink_0().rounded_full().bg(palette.danger))
                })
                .child(close);
            if matches!(item, DockItem::File(_) | DockItem::Child(_) | DockItem::Web(_)) {
                tab.tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
            } else {
                tab
            }
        })
        .collect::<Vec<_>>();

    if let Some((_mid, handle, display_name)) = inspected_member {
        let full_title = format!("@{handle} · {display_name}");
        let label = format!("@{handle}");
        let close_label = match locale {
            Locale::ZhCn => format!("关闭「@{handle}」"),
            Locale::EnUs => format!("Close @{handle}"),
        };
        let close_state = app.clone();
        let toggle_focus_close = toggle_focus.clone();
        let dismiss = move |window: &mut gpui_kit::Window, cx: &mut App| {
            cx.stop_propagation();
            let collapsed = close_state.update(cx, |s, cx| {
                s.store.close_room_member_inspector();
                if let Some(prev) = s.store.selected_dock_item().cloned() {
                    s.store.activate_dock_item(prev);
                    cx.notify();
                    false
                } else {
                    s.store.right_dock_open = false;
                    cx.notify();
                    true
                }
            });
            if collapsed {
                toggle_focus_close.focus(window, cx);
            }
        };
        let dismiss_middle = dismiss.clone();
        let close =
            close_button("dock-tab-close-room-member".into(), close_label, palette, cx)
                .on_click(move |_, window, cx| dismiss(window, cx));
        let tab = panel_tab("dock-tab-room-member".into(), true, palette, cx)
            .accessibility_label(full_title.clone())
            .set_position(total_tabs, total_tabs)
            .max_w(px(156.))
            .on_mouse_down(gpui_kit::MouseButton::Middle, move |_, window, cx| {
                dismiss_middle(window, cx);
            })
            .child(
                Icon::new(IconName::Users)
                    .size(palette.controls.icon_sm)
                    .flex_shrink_0(),
            )
            .child(div().min_w_0().truncate().child(label))
            .child(close)
            .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx));
        tabs.push(tab);
    }

    h_flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .child(
            Tabs::new("dock-tab-strip")
                .relative()
                .min_w_0()
                .max_w(px(640.))
                .overflow_hidden()
                .child(
                    h_flex()
                        .id("dock-tabs-scroll")
                        .min_w_0()
                        .gap_1()
                        .overflow_x_scroll()
                        .lock_scroll_axis()
                        .track_scroll(scroll)
                        .children(tabs),
                )
                // A normal mouse wheel scrolls wide tab lists horizontally.
                .child(tab_edge_fades(scroll, palette.bg_sidebar))
                .child(ScrollableMask::vertical_wheel(scroll)),
        )
        .child(div().flex_shrink_0().child(add))
        .into_any_element()
}

/// Renders a single-tab focused header title when a right-dock pane is expanded fullscreen,
/// hiding sibling tabs and the `+` launcher so fullscreen strictly focuses the active tab.
pub(super) fn render_focused_tab_header(
    app: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let (label, icon) = if let Some((_, member, _)) = store.active_room_inspector() {
        (format!("@{}", member.handle), IconName::Users)
    } else if let Some(item) = store.selected_dock_item() {
        item_label(item, store, locale)
    } else {
        (tr(locale, "Expanded view", "全屏视图").to_owned(), IconName::Maximize2)
    };
    h_flex()
        .id("dock-focused-tab-header")
        .min_w_0()
        .items_center()
        .gap_1p5()
        .px_1p5()
        .text_size(palette.fonts.sm)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(palette.text_primary)
        .child(
            Icon::new(icon)
                .size(palette.controls.icon_sm)
                .text_color(palette.text_secondary)
                .flex_shrink_0(),
        )
        .child(div().min_w_0().truncate().child(label))
        .into_any_element()
}

fn activate(app: &Entity<AppState>, item: &DockItem, cx: &mut App) {
    app.update(cx, |s, cx| {
        s.store.selected_room_inspector = None;
        match item {
            DockItem::File(path) => {
                let lines = s.store.dock_file_highlight_lines(path).to_vec();
                s.open_file_preview_live(path, &lines, cx);
                return;
            }
            DockItem::Tool(RightDockTab::Files | RightDockTab::Diff) => {
                s.store.activate_dock_item(item.clone());
                s.refresh_live_git_diff(cx);
            }
            DockItem::Tool(
                RightDockTab::Blackboard | RightDockTab::Research | RightDockTab::SessionTree,
            ) => {
                s.store.activate_dock_item(item.clone());
                s.refresh_local_blackboard(cx);
            }
            DockItem::Tool(RightDockTab::FactCloud) => {
                s.store.activate_dock_item(item.clone());
                s.refresh_fact_cloud_live(cx);
            }
            _ => {
                s.store.activate_dock_item(item.clone());
            }
        }
        cx.notify();
    });
}

fn build_menu(app: &Entity<AppState>, scroll: &ScrollHandle, show_dev: bool, cx: &App) -> ContextMenuBuilder {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let mut menu = ContextMenuBuilder::new("dock-add");
    for tab in [
        RightDockTab::Files,
        RightDockTab::Diff,
        RightDockTab::Blackboard,
        RightDockTab::FactCloud,
        RightDockTab::Research,
        RightDockTab::SessionTree,
        RightDockTab::DevPanel,
    ] {
        if tab == RightDockTab::DevPanel && !show_dev {
            continue;
        }
        let item = DockItem::Tool(tab);
        let (label, icon) = item_label(&item, store, locale);
        let state = app.clone();
        menu = menu.item(
            format!("dock-add-{}", item.id()),
            label,
            Some(icon),
            move |_, cx| {
                activate(&state, &item, cx);
            },
        );
    }
    let st_new_web = app.clone();
    menu = menu.item(
        "dock-add-new-web-tab",
        tr(locale, "New Web Tab", "新建网页标签"),
        Some(IconName::Globe),
        move |_, cx| {
            st_new_web.update(cx, |s, cx| {
                s.store.selected_room_inspector = None;
                s.store.create_blank_web_tab();
                cx.notify();
            });
        },
    );
    let preview_tabs = store
        .dock_items()
        .iter()
        .filter(|item| matches!(item, DockItem::File(_)))
        .cloned()
        .collect::<Vec<_>>();
    if !preview_tabs.is_empty() {
        menu = menu
            .separator()
            .header(tr(locale, "Open previews", "已打开的文件预览"));
        for item in preview_tabs {
            let (label, icon) = item_label(&item, store, locale);
            let state = app.clone();
            let scroll = scroll.clone();
            menu = menu.item(
                format!("dock-add-{}", item.id()),
                label,
                Some(icon),
                move |_, cx| {
                    activate(&state, &item, cx);
                    // Explicitly revealing an already-selected preview does not
                    // change selection identity, so frame sync will not scroll it.
                    let store = &state.read(cx).store;
                    if let Some(index) = store.dock_items().iter()
                        .filter(|item| show_dev || **item != DockItem::Tool(RightDockTab::DevPanel))
                        .position(|tab| tab == &item)
                    {
                        scroll.scroll_to_item(index);
                    }
                },
            );
        }
    }
    if let Some(parent) = store.active_thread_id.as_deref() {
        let children = store
            .active_timeline()
            .iter()
            .rev()
            .flat_map(|entry| match entry {
                TimelineItem::AssistantTurn { id, work_log, .. } => Some((id, work_log)),
                _ => None,
            })
            .flat_map(|(turn, work_log)| {
                work_log
                    .iter()
                    .filter(|entry| is_delegation(entry))
                    .map(move |entry| DockItem::Child(ChildKey::new(parent, turn, &entry.id)))
            })
            .take(30)
            .collect::<Vec<_>>();
        if !children.is_empty() {
            menu = menu
                .separator()
                .header(tr(locale, "Child conversations", "子会话"));
            for item in children {
                let (label, icon) = item_label(&item, store, locale);
                let state = app.clone();
                menu = menu.item(
                    format!("dock-add-{}", item.id()),
                    label,
                    Some(icon),
                    move |_, cx| {
                        activate(&state, &item, cx);
                    },
                );
            }
        }
    }
    if let Some(participants) = store
        .active_thread()
        .map(crate::domain::Thread::room_participants)
        .filter(|ps| ps.len() > 1)
    {
        menu = menu
            .separator()
            .header(tr(locale, "Room members", "房间成员"));
        for member in participants {
            let state = app.clone();
            let mid = member.id.clone();
            menu = menu.item(
                format!("dock-add-room-member-{mid}"),
                format!("@{} · {}", member.handle, member.display_name),
                Some(IconName::Users),
                move |_, cx| {
                    state.update(cx, |s, cx| {
                        s.store.open_room_member_inspector(&mid);
                        cx.notify();
                    });
                },
            );
        }
    }
    menu
}

fn item_label(
    item: &DockItem,
    store: &crate::state::DesktopStore,
    locale: Locale,
) -> (String, IconName) {
    match item {
        DockItem::File(path) => (file_preview_label(path, store.dock_items()), IconName::FileText),
        DockItem::Web(tab_id) => {
            let tab = store.web_tabs.get(tab_id);
            let title = tab.map_or_else(
                || tr(locale, "Web", "网页").to_owned(),
                |t| t.display_title().to_owned(),
            );
            let icon = if tab.is_some_and(|t| t.incognito) {
                IconName::EyeOff
            } else {
                IconName::Globe
            };
            (title, icon)
        }
        DockItem::Child(key) => (
            key.entry(store)
                .map(|entry| {
                    let target = entry.target.trim();
                    if !target.is_empty() {
                        target
                    } else {
                        entry.title.trim()
                    }
                })
                .filter(|s| !s.is_empty())
                .unwrap_or(tr(locale, "Child chat", "子会话"))
                .to_owned(),
            IconName::Workflow,
        ),
        DockItem::Tool(tab) => {
            let (label, icon) = match tab {
                RightDockTab::Files => (tr(locale, "Files", "文件"), IconName::FolderOpen),
                RightDockTab::Diff => (tr(locale, "Git changes", "Git 变更"), IconName::Diff),
                RightDockTab::Blackboard => (tr(locale, "Blackboard", "黑板"), IconName::Database),
                RightDockTab::FactCloud => (tr(locale, "Fact Cloud", "事实云"), IconName::Globe),
                RightDockTab::Research => (tr(locale, "Research", "研究"), IconName::BookOpen),
                RightDockTab::SessionTree => {
                    (tr(locale, "Event tree", "事件树"), IconName::GitBranch)
                }
                RightDockTab::DevPanel => {
                    (tr(locale, "Developer tools", "开发工具"), IconName::Bug)
                }
                _ => (tr(locale, "Panel", "面板"), IconName::PanelRight),
            };
            (label.into(), icon)
        }
    }
}

/// Keep most titles at the basename, but add just enough directory context
/// to distinguish files of the same name in the current conversation's dock.
fn file_preview_label(relative_path: &str, open: &[DockItem]) -> String {
    let path = Path::new(relative_path);
    let other_files = open.iter().filter_map(|item| match item {
        DockItem::File(other) if other != relative_path => Some(Path::new(other)),
        _ => None,
    });
    path.ancestors()
        .skip(1)
        .filter_map(|prefix| path.strip_prefix(prefix).ok())
        .find(|suffix| !other_files.clone().any(|other| other.ends_with(suffix)))
        .and_then(Path::to_str)
        .unwrap_or(relative_path)
        .to_owned()
}
