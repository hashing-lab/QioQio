use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, TitleBar, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::RightDockTab;
use crate::state::AppState;
use crate::theme::T3Palette;
use crate::ui::sidebar::project_folder_icon;

/// Ultra-clean Mac T3 Code 48px unified top bar (Images 3–7):
/// Left: `[Folder] Project / Thread`
/// Right: 4 uncluttered icon controls (Git/Diff, Bottom Terminal, Right Surface, Dev Panel)
pub fn render_chat_header(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let sidebar_open = store.sidebar_open;
    let right_dock_open = store.right_dock_open;
    let diff_open = right_dock_open && store.right_dock_tab == RightDockTab::Diff;
    let dev_open = right_dock_open && store.right_dock_tab == RightDockTab::DevPanel;
    let terminal_open = store.terminal_open;

    let project_name = store
        .active_project()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "qioqio-harness".into());
    let (thread_title, diff_add, diff_del) = store
        .active_thread()
        .map(|t| (t.title.clone(), t.diff_added, t.diff_removed))
        .unwrap_or_else(|| ("New thread".to_string(), 0, 0));

    let st_sb = app_state.clone();
    let st_new_in_proj = app_state.clone();
    let st_diff = app_state.clone();
    let st_term = app_state.clone();
    let st_right = app_state.clone();
    let st_dev = app_state.clone();

    TitleBar::new()
        .h(px(48.0))
        .bg(palette.bg_titlebar)
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .h_full()
                .px_3()
                .pr_2()
                .items_center()
                .justify_between()
                .gap_3()
                // Left: Sidebar open (if hidden) + `[Monogram] Project / Thread`
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .when(!sidebar_open, |this| {
                            this.child(
                                Button::new("hdr-open-sb")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(LucideIcon::PanelLeftOpen))
                                    .tooltip("Show Sidebar (Ctrl+B)")
                                    .on_click(move |_, _, cx| {
                                        st_sb.update(cx, |s, cx| {
                                            s.store.sidebar_open = true;
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                        .child(
                            h_flex()
                                .id("hdr-project-crumb")
                                .cursor_pointer()
                                .items_center()
                                .gap_1p5()
                                .px_1()
                                .py_0p5()
                                .rounded_md()
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_new_in_proj.update(cx, |s, cx| {
                                        s.store.create_thread(None, None);
                                        cx.notify();
                                    });
                                })
                                .child(project_folder_icon(false, palette))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.text_muted)
                                        .child(project_name),
                                ),
                        )
                        .child(div().text_xs().text_color(palette.text_muted).child("/"))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .truncate()
                                .child(thread_title),
                        ),
                )
                // Right: Minimal 4-icon toolbar matching Mac T3 Code (Images 3–7)
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            h_flex()
                                .id("hdr-diff-toggle")
                                .cursor_pointer()
                                .h(px(30.0))
                                .min_w(px(32.0))
                                .px_2()
                                .rounded_md()
                                .items_center()
                                .justify_center()
                                .gap_1p5()
                                .bg(if diff_open {
                                    palette.bg_row_active
                                } else {
                                    gpui_kit::transparent_black()
                                })
                                .hover(|s| s.bg(palette.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    st_diff.update(cx, |s, cx| {
                                        s.store.toggle_right_dock(RightDockTab::Diff);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Diff)
                                        .size(px(14.0))
                                        .text_color(if diff_open {
                                            palette.text_primary
                                        } else {
                                            palette.text_muted
                                        }),
                                )
                                .when(diff_add > 0 || diff_del > 0, |this| {
                                    this.child(
                                        h_flex()
                                            .gap_1()
                                            .text_size(px(11.0))
                                            .child(
                                                div()
                                                    .text_color(palette.diff_add_fg)
                                                    .child(format!("+{diff_add}")),
                                            )
                                            .child(
                                                div()
                                                    .text_color(palette.diff_del_fg)
                                                    .child(format!("-{diff_del}")),
                                            ),
                                    )
                                }),
                        )
                        .child(
                            Button::new("hdr-term")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::PanelBottom))
                                .tooltip("Toggle Terminal Drawer (Ctrl+J)")
                                .when(terminal_open, |b| b.bg(palette.bg_row_active))
                                .on_click(move |_, _, cx| {
                                    st_term.update(cx, |s, cx| {
                                        s.store.terminal_open = !s.store.terminal_open;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("hdr-surface")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::PanelRight))
                                .tooltip("Toggle Right Surface (Open a surface)")
                                .when(right_dock_open, |b| b.bg(palette.bg_row_active))
                                .on_click(move |_, _, cx| {
                                    st_right.update(cx, |s, cx| {
                                        if s.store.right_dock_open {
                                            s.store.right_dock_open = false;
                                        } else {
                                            s.store.right_dock_open = true;
                                            s.store.right_dock_tab = RightDockTab::SurfacePicker;
                                        }
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("hdr-dev")
                                .ghost()
                                .small()
                                .icon(Icon::new(LucideIcon::Bug))
                                .tooltip("Developer Mock Panel (Ctrl+Shift+D)")
                                .when(dev_open, |b| {
                                    b.bg(palette.warning_soft).text_color(palette.warning)
                                })
                                .on_click(move |_, _, cx| {
                                    st_dev.update(cx, |s, cx| {
                                        s.store.toggle_right_dock(RightDockTab::DevPanel);
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
}
