use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::ButtonRounded;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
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
    show_dev: bool,
    cx: &App,
) -> AnyElement {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let items = store.dock_items().iter().filter(|item| {
        show_dev || **item != DockItem::Tool(RightDockTab::DevPanel)
    }).cloned().collect::<Vec<_>>();
    let selected = store
        .selected_dock_item()
        .and_then(|active| items.iter().position(|x| x == active));
    let menu_state = app.clone();
    let add_label = tr(locale, "Open a tab", "打开标签页");
    // Match GPUI Kit’s small segmented tab fill: tray radius minus its 2 px inset.
    let inner_radius = (cx.theme().radius - px(2.)).max(px(0.));
    let add = icon_button(
        "dock-add-tab",
        IconName::Plus,
        ControlSize::Compact,
        palette,
    )
    .rounded(ButtonRounded::Size(inner_radius))
    .accessibility_label(add_label)
    .tooltip(add_label)
    .on_click(move |ev, window, cx| {
        let menu = build_menu(&menu_state, menu_state.read(cx).store.is_dev_mode(), cx);
        open_context_menu(&menu_state, ev.position(), menu, window, cx);
    });
    // An empty dock intentionally keeps the add button available.
    if items.is_empty() {
        return div().flex_1().min_w_0().child(add).into_any_element();
    }

    let tabs = items
        .iter()
        .map(|item| {
            let (label, _) = item_label(item, store, locale);
            let close_state = app.clone();
            let close_item = item.clone();
            let close_label = match locale {
                Locale::ZhCn => format!("关闭「{label}」"),
                Locale::EnUs => format!("Close {label}"),
            };
            let close = icon_button(
                ElementId::Name(format!("dock-tab-close-{}", item.id()).into()),
                IconName::X,
                ControlSize::Compact,
                palette,
            )
            .rounded(ButtonRounded::Size(inner_radius))
            .w(px(18.))
            .h(px(22.))
            .flex_shrink_0()
            .icon(Icon::new(IconName::X).size(palette.icon(11.)))
            .accessibility_label(close_label.clone())
            .tooltip(close_label)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                close_state.update(cx, |s, cx| {
                    s.store.close_dock_item(&close_item);
                    cx.notify();
                });
            });
            let full_title = label.clone();
            Tab::new()
                .aria_label(label.clone())
                .tooltip(move |window, cx| Tooltip::new(full_title.clone()).build(window, cx))
                // GPUI's suffix is a separate slot after the padded label.
                // Keep text and close in one intrinsic-width row instead.
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            div()
                                .id(ElementId::Name(format!("dock-tab-{}", item.id()).into()))
                                .min_w_0()
                                .max_w(px(88.))
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(label)
                                .test_support(),
                        )
                        .child(close),
                )
        })
        .collect::<Vec<_>>();

    let selected_state = app.clone();
    let tab_limit = px(128.);
    let group_limit = tab_limit * items.len().min(4) as f32 + px(8.);
    let mut bar = TabBar::new("dock-tab-strip")
        .small()
        .segmented()
        .min_w_0()
        .flex_1()
        .max_w(group_limit)
        .max_width(tab_limit)
        .track_scroll(scroll)
        .children(tabs)
        .on_click(move |index, _, cx| {
            if let Some(item) = items.get(*index) {
                activate(&selected_state, item, cx);
            }
        });
    if let Some(index) = selected {
        bar = bar.selected_index(index);
    }
    h_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .justify_between()
        .child(bar)
        .child(div().flex_shrink_0().pl_1().child(add))
        .into_any_element()
}

fn activate(app: &Entity<AppState>, item: &DockItem, cx: &mut App) {
    app.update(cx, |s, cx| {
        s.store.activate_dock_item(item.clone());
        match item {
            DockItem::Tool(RightDockTab::Files | RightDockTab::Diff) => s.refresh_live_git_diff(cx),
            DockItem::Tool(RightDockTab::Blackboard | RightDockTab::SessionTree) => {
                s.refresh_local_blackboard(cx)
            }
            _ => {}
        }
        cx.notify();
    });
}

fn build_menu(app: &Entity<AppState>, show_dev: bool, cx: &App) -> ContextMenuBuilder {
    let store = &app.read(cx).store;
    let locale = store.active_locale();
    let mut menu = ContextMenuBuilder::new("dock-add");
    for tab in [
        RightDockTab::Files,
        RightDockTab::Diff,
        RightDockTab::Blackboard,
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
    menu
}

fn item_label(
    item: &DockItem,
    store: &crate::state::DesktopStore,
    locale: Locale,
) -> (String, IconName) {
    match item {
        DockItem::File(path) => (
            std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_owned(),
            IconName::FileText,
        ),
        DockItem::Child(key) => (
            key.entry(store)
                .map(|entry| entry.target.trim())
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
