//! The workspace's dock tabs, expansion control, and docked surfaces.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Window,
    px,
};

use crate::domain::RightDockTab;
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::blackboard::{BlackboardInputs, render_blackboard_panel};
use crate::ui::controls::{ControlSize, icon_button};
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::motion;

use super::DesktopShell;
use super::session_tree::render_session_tree_panel;

pub(super) struct RightDockFrame {
    pub(super) right_dock_tab: RightDockTab,
    pub(super) show_dev_tools: bool,
    pub(super) diff_review_expanded: bool,
    pub(super) blackboard_expanded: bool,
    pub(super) locale: Locale,
}

impl DesktopShell {
    pub(super) fn render_right_dock(
        &self,
        frame: RightDockFrame,
        palette: &DesktopPalette,
        window: &mut Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let RightDockFrame {
            right_dock_tab,
            show_dev_tools,
            diff_review_expanded,
            blackboard_expanded,
            locale,
        } = frame;
        let st_dock_close = self.app_state.clone();
        let st_diff_review = self.app_state.clone();
        let st_bb_review = self.app_state.clone();

        v_flex()
            .id("ws-right-dock")
            .size_full()
            .test_support()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(if right_dock_tab == RightDockTab::ChildConversation {
                palette.bg_canvas
            } else {
                palette.bg_sidebar
            })
            .border_l_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .h(px(41.0))
                    .pl_2()
                    .pr_2()
                    .items_center()
                    .justify_between()
                    .bg(palette.bg_sidebar)
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(super::right_tabs::render_tab_strip(
                        &self.app_state,
                        palette,
                        &self.right_tabs_scroll,
                        show_dev_tools,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_shrink_0()
                            .when(right_dock_tab == RightDockTab::Diff, |row| {
                                let label = if diff_review_expanded {
                                    tr(locale, "Return to split view (Esc)", "返回分栏（Esc）")
                                } else {
                                    tr(locale, "Expand diff review", "展开审查")
                                };
                                row.child(
                                    icon_button(
                                        "dock-diff-review-toggle",
                                        if diff_review_expanded {
                                            LucideIcon::Minimize2
                                        } else {
                                            LucideIcon::Maximize2
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(label)
                                    .tooltip(label)
                                    .on_click(
                                        move |_, _, cx| {
                                            st_diff_review.update(cx, |s, cx| {
                                                s.store.diff_review_expanded =
                                                    !s.store.diff_review_expanded;
                                                cx.notify();
                                            });
                                        },
                                    ),
                                )
                            })
                            .when(right_dock_tab == RightDockTab::Blackboard, |row| {
                                let label = if blackboard_expanded {
                                    tr(locale, "Return to split view (Esc)", "返回分栏（Esc）")
                                } else {
                                    tr(
                                        locale,
                                        "Expand Blackboard workspace",
                                        "宽屏展开黑板（矩阵/因果图）",
                                    )
                                };
                                row.child(
                                    icon_button(
                                        "dock-bb-expand-toggle",
                                        if blackboard_expanded {
                                            LucideIcon::Minimize2
                                        } else {
                                            LucideIcon::Maximize2
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .accessibility_label(label)
                                    .tooltip(label)
                                    .on_click(
                                        move |_, _, cx| {
                                            st_bb_review.update(cx, |s, cx| {
                                                s.store.blackboard_expanded =
                                                    !s.store.blackboard_expanded;
                                                cx.notify();
                                            });
                                        },
                                    ),
                                )
                            })
                            .child(gpui_kit::div().h_4().w(px(1.)).bg(palette.border_subtle))
                            .child(
                                icon_button(
                                    "dock-close",
                                    LucideIcon::X,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .accessibility_label(tr(
                                    locale,
                                    "Close right sidebar",
                                    "关闭右侧栏",
                                ))
                                .tooltip(tr(locale, "Close right sidebar", "关闭右侧栏"))
                                .on_click(move |_, _, cx| {
                                    st_dock_close.update(cx, |s, cx| {
                                        s.store.right_dock_open = false;
                                        s.store.diff_review_expanded = false;
                                        s.store.blackboard_expanded = false;
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(motion::animate_drawer_right(
                        match right_dock_tab {
                            RightDockTab::ChildConversation => self
                                .child_page
                                .as_ref()
                                .filter(|page| {
                                    self.app_state.read(cx).store.active_child() == Some(&page.key)
                                })
                                .map(|page| {
                                    page.render(&self.app_state, palette, window, cx)
                                        .into_any_element()
                                })
                                .unwrap_or_else(|| gpui_kit::div().into_any_element()),
                            RightDockTab::SurfacePicker => v_flex()
                                .id("dock-empty")
                                .test_support()
                                .p_4()
                                .text_size(palette.fonts.sm)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Use + to open a tab.", "点击「＋」打开标签页。"))
                                .into_any_element(),
                            RightDockTab::Files => render_file_tree_panel(
                                &self.app_state,
                                &self.file_tree_search_input,
                                &self.composer_input,
                                palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::Diff => render_diff_panel(
                                &self.app_state,
                                &self.diff_filter_input,
                                &self.diff_review_note_input,
                                &self.composer_input,
                                palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::Blackboard => render_blackboard_panel(
                                &self.app_state,
                                BlackboardInputs {
                                    key_input: &self.blackboard_note_input,
                                    value_input: &self.blackboard_value_input,
                                    search_input: &self.blackboard_search_input,
                                },
                                blackboard_expanded,
                                palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::SessionTree => {
                                render_session_tree_panel(&self.app_state, palette, cx)
                                    .into_any_element()
                            }
                            RightDockTab::DevPanel => {
                                render_dev_panel(&self.app_state, palette, window, cx)
                                    .into_any_element()
                            }
                        },
                        ElementId::Name(format!("anim-dock-{right_dock_tab:?}").into()),
                    )),
            )
    }
}
