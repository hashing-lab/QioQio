use super::*;
use crate::domain::SidebarOrganizeMode;

pub(super) fn render_header(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let title = match store.config.sidebar_organize_mode {
        SidebarOrganizeMode::ChronologicalList => tr(locale, "Home", "主页"),
        SidebarOrganizeMode::ByProject => tr(locale, "Projects", "项目"),
    };
    let unified_top = use_unified_top_titlebar();
    let st_search_top = app_state.clone();
    let st_collapse = app_state.clone();
    let st_back = app_state.clone();
    let st_fwd = app_state.clone();
    let quick_search_open = store.command_palette_open;
    let can_back = store.can_navigate_back() || !store.page_nav_stack.is_empty();
    let can_fwd = store.can_navigate_forward();
    let search_tooltip = tr(locale, "Search QioQio", "搜索 QioQio");
    let collapse_tooltip = tr(locale, "Hide sidebar", "隐藏侧边栏");
    WindowDragHeader::new("sidebar-top-drag")
        .h(px(64.0))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .pl_4()
        .pr_2()
        .items_center()
        .justify_between()
        .child(
            inline_label(title, palette.fonts.lg, palette)
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary),
        )
        .child(
            h_flex()
                .items_center()
                .gap_0p5()
                .child(
                    row_icon_button(
                        "sb-search-toggle",
                        LucideIcon::Search,
                        ControlSize::Compact,
                        palette,
                        cx,
                    )
                    .accessibility_label(search_tooltip)
                    .tooltip(search_tooltip)
                    .when(quick_search_open, |b| b.bg(palette.bg_row_active))
                    .on_click(move |_, _, cx| {
                        st_search_top.update(cx, |s, cx| {
                            s.store.open_quick_search();
                            cx.notify();
                        });
                    }),
                )
                .when(!unified_top, |row| {
                    row.child(
                        icon_button(
                            "sb-nav-back",
                            LucideIcon::ArrowLeft,
                            ControlSize::Compact,
                            palette,
                        )
                        .disabled(!can_back)
                        .accessibility_label(tr(locale, "Previous thread", "上一条对话"))
                        .tooltip(tr(locale, "Previous thread", "上一条对话"))
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            st_back.update(cx, |s, cx| {
                                s.store.navigate_back();
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        icon_button(
                            "sb-nav-fwd",
                            LucideIcon::ArrowRight,
                            ControlSize::Compact,
                            palette,
                        )
                        .disabled(!can_fwd)
                        .accessibility_label(tr(locale, "Next thread", "下一条对话"))
                        .tooltip(tr(locale, "Next thread", "下一条对话"))
                        .text_color(palette.text_secondary)
                        .on_click(move |_, _, cx| {
                            st_fwd.update(cx, |s, cx| {
                                s.store.navigate_forward();
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        icon_button(
                            "sb-collapse",
                            LucideIcon::PanelLeft,
                            ControlSize::Compact,
                            palette,
                        )
                        .accessibility_label(collapse_tooltip)
                        .tooltip(collapse_tooltip)
                        .on_click(move |_, _, cx| {
                            st_collapse.update(cx, |s, cx| {
                                s.store.sidebar_open = false;
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
}
