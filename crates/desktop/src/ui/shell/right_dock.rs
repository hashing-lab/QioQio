//! The workspace's dock tabs, expansion control, and docked surfaces.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, px,
};

use crate::domain::RightDockTab;
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::blackboard::{BlackboardInputs, render_blackboard_panel};
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};
use crate::ui::dev_panel::render_dev_panel;
use crate::ui::diff_panel::render_diff_panel;
use crate::ui::file_tree_panel::render_file_tree_panel;
use crate::ui::motion;
use crate::ui::research_panel::render_research_panel;
use crate::ui::web_panel::{WebPanelInputs, render_web_panel};
use crate::ui::workspace_views::render_fact_cloud_dock_view;

use super::DesktopShell;
use super::session_tree::render_session_tree_panel;

pub(super) struct RightDockFrame {
    pub(super) right_dock_tab: RightDockTab,
    pub(super) show_dev_tools: bool,
    pub(super) file_preview: Option<bool>,
    pub(super) diff_review_expanded: bool,
    pub(super) blackboard_expanded: bool,
    pub(super) fact_cloud_expanded: bool,
    pub(super) child_review_expanded: bool,
    pub(super) research_expanded: bool,
    pub(super) web_expanded: bool,
    pub(super) occluded: bool,
    pub(super) locale: Locale,
}

impl DesktopShell {
    pub(super) fn render_right_dock(
        &mut self,
        frame: RightDockFrame,
        palette: &DesktopPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let RightDockFrame {
            right_dock_tab,
            show_dev_tools,
            file_preview,
            diff_review_expanded,
            blackboard_expanded,
            fact_cloud_expanded,
            child_review_expanded,
            research_expanded,
            web_expanded,
            occluded,
            locale,
        } = frame;
        let expansion = match right_dock_tab {
            RightDockTab::Files => file_preview.map(|expanded| {
                (
                    "dock-file-preview-toggle",
                    expanded,
                    tr(locale, "Open preview in main area", "在主区展开预览"),
                )
            }),
            RightDockTab::Diff => Some((
                "dock-diff-review-toggle",
                diff_review_expanded,
                tr(locale, "Expand diff review", "展开审查"),
            )),
            RightDockTab::Blackboard => Some((
                "dock-bb-expand-toggle",
                blackboard_expanded,
                tr(
                    locale,
                    "Expand Blackboard workspace",
                    "宽屏展开黑板（矩阵/因果图）",
                ),
            )),
            RightDockTab::FactCloud => Some((
                "dock-fc-expand-toggle",
                fact_cloud_expanded,
                tr(
                    locale,
                    "Expand Fact Cloud workspace",
                    "宽屏展开事实云（看板/图谱）",
                ),
            )),
            RightDockTab::ChildConversation => {
                let inspecting_room = self.app_state.read(cx).store.active_room_inspector().is_some();
                Some((
                    "dock-child-view-toggle",
                    child_review_expanded,
                    if inspecting_room {
                        tr(locale, "Expand member inspector", "展开成员检视器")
                    } else {
                        tr(locale, "Expand child conversation", "展开子会话")
                    },
                ))
            }
            RightDockTab::Research => Some((
                "dock-research-expand-toggle",
                research_expanded,
                tr(locale, "Expand research reader", "全宽阅读研究面板"),
            )),
            // `RightDockTab::Web` owns a dedicated single fullscreen button (`web-toolbar-expand`)
            // inside its own toolbar, so do not render a duplicate toggle in the dock tab strip.
            _ => None,
        };
        let hide_dock_header = right_dock_tab == RightDockTab::Web && web_expanded;
        let single_tab_focused = expansion.is_some_and(|(_, expanded, _)| expanded);
        let dock_round_bl =
            (single_tab_focused || hide_dock_header) && !self.app_state.read(cx).store.sidebar_open;

        crate::ui::controls::round_window_bottom_corners(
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
                .border_color(palette.border_subtle),
            dock_round_bl,
            true,
            window,
            cx,
        )
            .when(!hide_dock_header, |dock| {
                dock.child(
                    h_flex()
                        .h(palette.controls.default_h + px(12.))
                        .pl_2()
                        .pr_2()
                        .items_center()
                        .justify_between()
                        .bg(palette.bg_sidebar)
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(if single_tab_focused {
                            super::right_tabs::render_focused_tab_header(
                                &self.app_state,
                                palette,
                                cx,
                            )
                        } else {
                            super::right_tabs::render_tab_strip(
                                &self.app_state,
                                palette,
                                &self.right_tabs_scroll,
                                &self.right_dock_add_focus,
                                &self.right_dock_toggle_focus,
                                show_dev_tools,
                                cx,
                            )
                        })
                        .when_some(expansion, |header, (id, expanded, expand_label)| {
                            let (icon, label) = if expanded {
                                (
                                    LucideIcon::Minimize2,
                                    tr(locale, "Return to split view (Esc)", "返回分栏（Esc）"),
                                )
                            } else {
                                (LucideIcon::Maximize2, expand_label)
                            };
                            let state = self.app_state.clone();
                            let shell = self.focus_handle.clone();
                            let toggle = if right_dock_tab == RightDockTab::Files {
                                let caption = if expanded {
                                    tr(locale, "Split", "返回分栏")
                                } else {
                                    tr(locale, "Expand", "展开")
                                };
                                action_button(id, caption, ControlTone::Ghost, ControlSize::Compact, palette)
                                    .icon(Icon::new(icon).size(palette.controls.icon_sm))
                                    .px_1p5()
                            } else {
                                icon_button(id, icon, ControlSize::Compact, palette)
                            };
                            header.child(
                                h_flex().ml_2().flex_shrink_0().child(
                                    toggle
                                        .aria_expanded(expanded)
                                        .accessibility_label(label)
                                        .tooltip(label)
                                        .on_click(move |_, window, cx| {
                                            // Never leave focus in the now-hidden composer.
                                            shell.focus(window, cx);
                                            state.update(cx, |s, cx| {
                                                match right_dock_tab {
                                                    RightDockTab::Files => {
                                                        s.store.set_file_preview_expanded(!expanded)
                                                    }
                                                    RightDockTab::Diff => {
                                                        s.store.diff_review_expanded = !expanded
                                                    }
                                                    RightDockTab::Blackboard => {
                                                        s.store.blackboard_expanded = !expanded
                                                    }
                                                    RightDockTab::FactCloud => {
                                                        s.store.fact_cloud_expanded = !expanded
                                                    }
                                                    RightDockTab::ChildConversation => {
                                                        s.store.child_review_expanded = !expanded
                                                    }
                                                    RightDockTab::Research => {
                                                        s.store.research_expanded = !expanded
                                                    }
                                                    RightDockTab::Web => {
                                                        s.store.web_expanded = !expanded
                                                    }
                                                    _ => return,
                                                }
                                                cx.notify();
                                            });
                                        }),
                                ),
                            )
                        }),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(motion::animate_dock_pane(
                        match right_dock_tab {
                            RightDockTab::ChildConversation => {
                                if let Some(inspector) =
                                    crate::ui::room::render_room_member_inspector(
                                        &self.app_state,
                                        palette,
                                        window,
                                        cx,
                                    )
                                {
                                    inspector
                                } else {
                                    self.child_page
                                        .as_ref()
                                        .filter(|page| {
                                            self.app_state.read(cx).store.active_child()
                                                == Some(&page.key)
                                        })
                                        .map(|page| {
                                            page.render(&self.app_state, palette, window, cx)
                                                .into_any_element()
                                        })
                                        .unwrap_or_else(|| gpui_kit::div().into_any_element())
                                }
                            }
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
                            RightDockTab::FactCloud => render_fact_cloud_dock_view(
                                &self.app_state,
                                &self.fact_cloud_search_input,
                                &self.fact_cloud_version_input,
                                &self.composer_input,
                                fact_cloud_expanded,
                                palette,
                                cx,
                            ),
                            RightDockTab::Research => render_research_panel(
                                &self.app_state,
                                &self.research_search_input,
                                &self.research_sources_scroll,
                                research_expanded,
                                palette,
                                window,
                                cx,
                            )
                            .into_any_element(),
                            RightDockTab::SessionTree => {
                                render_session_tree_panel(&self.app_state, palette, cx)
                                    .into_any_element()
                            }
                            RightDockTab::Web => {
                                let (active_id, live_frame, png_bytes, effective_backend) = {
                                    let store = &self.app_state.read(cx).store;
                                    let tab = store.active_web_tab();
                                    (
                                        tab.map(|t| t.id.clone()),
                                        tab.and_then(|t| store.web_live_frame(&t.id).cloned()),
                                        tab.and_then(|t| t.last_snapshot_png.clone()),
                                        store.web_runtime.effective_backend_kind(),
                                    )
                                };
                                let cached_snapshot_image = active_id.as_deref().and_then(|id| {
                                    self.cached_web_snapshot_image(id, png_bytes.as_deref())
                                });
                                let shell_entity = cx.entity();
                                render_web_panel(
                                    WebPanelInputs {
                                        shell: &shell_entity,
                                        app_state: &self.app_state,
                                        address_input: &self.web_address_input,
                                        viewport_focus: &self.web_viewport_focus,
                                        viewport_bounds: &self.web_viewport_bounds,
                                        live_frame,
                                        cached_snapshot_image,
                                        effective_backend,
                                        occluded,
                                        web_expanded,
                                    },
                                    palette,
                                    locale,
                                    window,
                                    cx,
                                )
                                .into_any_element()
                            }
                            RightDockTab::DevPanel => {
                                render_dev_panel(&self.app_state, palette, window, cx)
                                    .into_any_element()
                            }
                        },
                        ElementId::Name(format!("anim-dock-{right_dock_tab:?}").into()),
                        cx.reduce_motion(),
                    )),
            )
    }
}
