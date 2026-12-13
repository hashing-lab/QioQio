//! The workspace's dock tabs, expansion control, and docked surfaces.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, Selectable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Window,
    px,
};

use crate::domain::RightDockTab;
use crate::i18n::{Locale, UiText, t, tr};
use crate::theme::DesktopPalette;
use crate::ui::blackboard::{BlackboardInputs, render_blackboard_panel};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::motion;
use crate::ui::surface_picker::render_surface_picker;

use super::DesktopShell;
use super::session_tree::render_session_tree_panel;

pub(super) struct RightDockFrame {
    pub(super) right_dock_tab: RightDockTab,
    pub(super) show_dev_tools: bool,
    pub(super) diff_review_expanded: bool,
    pub(super) blackboard_expanded: bool,
    pub(super) blackboard_unread: usize,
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
            blackboard_unread,
            locale,
        } = frame;
        let has_child = self.app_state.read(cx).store.selected_child().is_some();
        let st_dock_child = self.app_state.clone();
        let st_dock_files = self.app_state.clone();
        let st_dock_diff = self.app_state.clone();
        let st_dock_bb = self.app_state.clone();
        let st_dock_tree = self.app_state.clone();
        let st_dock_dev = self.app_state.clone();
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
            .bg(palette.bg_sidebar)
            .border_l_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .h(px(38.0))
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .bg(palette.bg_sidebar)
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .when(has_child, |row| {
                                let label = tr(locale, "Child chat", "子会话");
                                row.child(
                                    action_button(
                                        "dock-tab-child",
                                        label,
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Workflow))
                                    .selected(right_dock_tab == RightDockTab::ChildConversation)
                                    .on_click(
                                        move |_, _, cx| {
                                            st_dock_child.update(cx, |s, cx| {
                                                s.store.right_dock_tab =
                                                    RightDockTab::ChildConversation;
                                                s.store.diff_review_expanded = false;
                                                s.store.blackboard_expanded = false;
                                                cx.notify();
                                            });
                                        },
                                    ),
                                )
                            })
                            .child(
                                dock_tab_button(
                                    "dock-tab-files",
                                    t(locale, UiText::HeaderFiles),
                                    LucideIcon::FolderOpen,
                                    has_child,
                                    palette,
                                )
                                .selected(right_dock_tab == RightDockTab::Files)
                                .on_click(move |_, _, cx| {
                                    st_dock_files.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::Files;
                                        s.store.diff_review_expanded = false;
                                        s.store.blackboard_expanded = false;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                dock_tab_button(
                                    "dock-tab-diff",
                                    t(locale, UiText::HeaderDiff),
                                    LucideIcon::Diff,
                                    has_child,
                                    palette,
                                )
                                .selected(right_dock_tab == RightDockTab::Diff)
                                .on_click(move |_, _, cx| {
                                    st_dock_diff.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::Diff;
                                        s.store.blackboard_expanded = false;
                                        s.refresh_live_git_diff(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                dock_tab_button(
                                    "dock-tab-blackboard",
                                    if blackboard_unread > 0 {
                                        format!(
                                            "{} · {blackboard_unread}",
                                            tr(locale, "Board", "黑板")
                                        )
                                    } else {
                                        tr(locale, "Board", "黑板").to_owned()
                                    },
                                    LucideIcon::Database,
                                    has_child,
                                    palette,
                                )
                                .selected(right_dock_tab == RightDockTab::Blackboard)
                                .on_click(move |_, _, cx| {
                                    st_dock_bb.update(cx, |s, cx| {
                                        s.store.open_blackboard_panel();
                                        s.refresh_local_blackboard(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                dock_tab_button(
                                    "dock-tab-tree",
                                    tr(locale, "Tree", "事件树"),
                                    LucideIcon::GitBranch,
                                    has_child,
                                    palette,
                                )
                                .selected(right_dock_tab == RightDockTab::SessionTree)
                                .on_click(move |_, _, cx| {
                                    st_dock_tree.update(cx, |s, cx| {
                                        s.store.right_dock_tab = RightDockTab::SessionTree;
                                        s.store.diff_review_expanded = false;
                                        s.store.blackboard_expanded = false;
                                        s.refresh_local_blackboard(cx);
                                        cx.notify();
                                    });
                                }),
                            )
                            .when(show_dev_tools, |row| {
                                row.child(
                                    dock_tab_button(
                                        "dock-tab-dev",
                                        t(locale, UiText::StatusDev),
                                        LucideIcon::Bug,
                                        has_child,
                                        palette,
                                    )
                                    .selected(right_dock_tab == RightDockTab::DevPanel)
                                    .on_click(
                                        move |_, _, cx| {
                                            st_dock_dev.update(cx, |s, cx| {
                                                s.store.right_dock_tab = RightDockTab::DevPanel;
                                                s.store.diff_review_expanded = false;
                                                s.store.blackboard_expanded = false;
                                                s.store.refresh_db_stats();
                                                cx.notify();
                                            });
                                        },
                                    ),
                                )
                            }),
                    )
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
                            RightDockTab::SurfacePicker => {
                                render_surface_picker(&self.app_state, palette, window, cx)
                                    .into_any_element()
                            }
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

fn dock_tab_button(
    id: &'static str,
    label: impl Into<gpui_kit::SharedString>,
    icon: LucideIcon,
    compact: bool,
    palette: &DesktopPalette,
) -> gpui_kit::component::button::Button {
    let label = label.into();
    if compact {
        icon_button(id, icon, ControlSize::Compact, palette)
            .accessibility_label(label.clone())
            .tooltip(label)
    } else {
        action_button(id, label, ControlTone::Ghost, ControlSize::Compact, palette)
            .icon(Icon::new(icon))
    }
}
