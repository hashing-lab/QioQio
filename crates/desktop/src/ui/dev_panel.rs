use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, Selectable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, RenderOnce, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};

use crate::domain::*;
use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::http_client::MockHttpMode;
use crate::state::{AppState, AssetGraphSubView, AssetViewMode};
use crate::theme::{DesktopPalette, apply_desktop_theme_resolved};
use crate::ui::controls::{ControlSize, ControlTone, action_button};

mod component_preview;
mod layout_tab;
mod showcases;
use layout_tab::render_layout_tab;
use showcases::{
    render_feature_showcases_section, render_modal_effects_section, render_scenario_and_dock_section,
};
pub use component_preview::ComponentPreview;

pub fn render_dev_panel(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let active_tab = store.dev_panel_tab;
    let locale = store.active_locale();
    let system_is_dark = matches!(
        window.appearance(),
        gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
    );

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        // Sub-navigation tabs
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .px_2()
                .py_1p5()
                .gap_1()
                .border_b_1()
                .border_color(palette.border_subtle)
                .children(DevPanelTab::ALL.into_iter().map(|tab| {
                    let selected = tab == active_tab;
                    let st = app_state.clone();
                    action_button(
                        ElementId::Name(format!("dev-tab-{}", tab.label()).into()),
                        tab.label_for(locale),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                        .selected(selected)
                        .toggled(selected)
                        .on_click(move |_, _, cx| {
                            st.update(cx, |s, cx| {
                                s.store.dev_panel_tab = tab;
                                if tab == DevPanelTab::Inspectors {
                                    s.store.refresh_db_stats();
                                }
                                cx.notify();
                            });
                        })
                })),
        )
        // Scrollable Tab Body
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .min_w_0()
                .p_3()
                .gap_3()
                .overflow_y_scrollbar()
                .id("dev-panel-body-scroll")
                .child(DevTabBody {
                    tab: active_tab,
                    content: match active_tab {
                        DevPanelTab::Presets => render_presets_tab(app_state, palette, cx).into_any_element(),
                        DevPanelTab::State => render_state_tab(app_state, palette, cx).into_any_element(),
                        DevPanelTab::Inject => render_inject_tab(app_state, palette, cx).into_any_element(),
                        DevPanelTab::Layout => {
                            render_layout_tab(app_state, palette, system_is_dark, cx)
                                .into_any_element()
                        }
                        DevPanelTab::Components => ComponentPreview { palette: *palette, locale }.into_any_element(),
                        DevPanelTab::Inspectors => {
                            render_inspectors_tab(app_state, palette, cx).into_any_element()
                        }
                    },
                }),
        )
}

/// Keep the scroll owner and the sub-navigation outside the animated subtree.
#[derive(IntoElement)]
struct DevTabBody {
    tab: DevPanelTab,
    content: AnyElement,
}

impl RenderOnce for DevTabBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tab = self.tab;
        // This state only lives while the panel is mounted. On first mount
        // the dock owns the entrance. Retain the local fade across redraws.
        let state = window.use_keyed_state("dev-tab-motion", cx, |_, _| {
            std::cell::Cell::new((tab, false))
        });
        let previous = state.read(cx).get();
        let local = !cx.reduce_motion() && (previous.1 || previous.0 != tab);
        state.read(cx).set((tab, local));
        let body = v_flex().w_full().min_w_0().flex_shrink_0().child(self.content);
        if !local {
            return body.into_any_element();
        }
        body.with_animation(
            ElementId::Name(format!("dev-tab-fade-{tab:?}").into()),
            crate::ui::motion::navigation_fade(false),
            |body, delta| body.opacity(crate::ui::motion::incoming_opacity(delta)),
        ).into_any_element()
    }
}

fn section_title(text: &str, palette: &DesktopPalette) -> gpui_kit::Div {
    div()
        .text_size(palette.fs(10.0))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(palette.text_muted)
        .child(text.to_string())
}

fn render_asset_showcase_section(
    app_state: &Entity<AppState>,
    id_prefix: &'static str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_topo = app_state.clone();
    let st_matrix = app_state.clone();
    let st_cards = app_state.clone();
    let st_exit = app_state.clone();

    v_flex()
        .gap_1p5()
        .child(section_title(
            tr(
                locale,
                "Asset space & graph showcase",
                "资产空间与图谱效果展示",
            ),
            palette,
        ))
        .child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-topology").into()),
                        tr(locale, "Asset topology & path", "资产拓扑图与最短路径"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::GitFork))
                    .on_click(move |_, _, cx| {
                        st_topo.update(cx, |s, cx| {
                            s.store.load_asset_graph_showcase(
                                qioqio_assets::AssetScope::Session,
                                AssetViewMode::Graph,
                                AssetGraphSubView::Topology,
                            );
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-matrix").into()),
                        tr(locale, "Coverage matrix", "关系矩阵与未测组合"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Layers))
                    .on_click(move |_, _, cx| {
                        st_matrix.update(cx, |s, cx| {
                            s.store.load_asset_graph_showcase(
                                qioqio_assets::AssetScope::Session,
                                AssetViewMode::Graph,
                                AssetGraphSubView::Matrix,
                            );
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-cards").into()),
                        tr(locale, "Cards & image preview", "资产卡片与图片预览"),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::LayoutGrid))
                    .on_click(move |_, _, cx| {
                        st_cards.update(cx, |s, cx| {
                            s.store.load_asset_graph_showcase(
                                qioqio_assets::AssetScope::Project,
                                AssetViewMode::Card,
                                AssetGraphSubView::Topology,
                            );
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        ElementId::Name(format!("{id_prefix}-exit").into()),
                        tr(locale, "Restore live assets", "还原真实资产路径"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_exit.update(cx, |s, cx| {
                            s.store.clear_asset_showcase_overrides();
                            cx.notify();
                        });
                    }),
                ),
        )
}

fn render_presets_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let current = store.current_preset;
    let quick_mock = store.dev_mock_mode;
    let st_showcase = app_state.clone();
    let st_clean = app_state.clone();
    let st_toggle_mock = app_state.clone();
    let st_toggle_row = app_state.clone();

    v_flex()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .child(
            h_flex()
                .id("dev-mock-chips-toggle")
                .cursor_pointer()
                .p_2p5()
                .gap_3()
                .items_center()
                .justify_between()
                .map(|surface| crate::ui::controls::style_surface_card(surface, palette))
                .on_click(move |_, _, cx| {
                    st_toggle_row.update(cx, |s, cx| {
                        s.store.dev_mock_mode = !s.store.dev_mock_mode;
                        s.store.prune_disabled_dev_dock();
                        cx.notify();
                    });
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(t(locale, UiText::DevQuickMockToggleLabel)),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(t(locale, UiText::DevQuickMockToggleDesc)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Switch::new("dev-mock-chips-switch")
                                .checked(quick_mock)
                                .on_change(move |v, _, cx| {
                                    let next = *v;
                                    st_toggle_mock.update(cx, |s, cx| {
                                        s.store.dev_mock_mode = next;
                                        s.store.prune_disabled_dev_dock();
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .test_support(),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    action_button(
                        "dev-load-mock-showcase",
                        t(locale, UiText::DevLoadShowcase),
                        ControlTone::Primary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        st_showcase.update(cx, |s, cx| {
                            s.store.load_mock_showcase();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    action_button(
                        "dev-reset-clean",
                        t(locale, UiText::DevResetClean),
                        ControlTone::Secondary,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                            st_clean.update(cx, |s, cx| {
                                s.store.reset_to_clean_workspace();
                                cx.notify();
                            });
                        }),
                ),
        )
        .child(render_asset_showcase_section(
            app_state,
            "dev-asset-showcase",
            palette,
            locale,
        ))
        .child(render_feature_showcases_section(
            app_state,
            "dev-feat-showcase",
            palette,
            locale,
        ))
        .child(section_title(t(locale, UiText::DevPresetsTitle), palette))
        .children(PresetId::ALL.into_iter().map(|preset| {
                    let active = preset == current;
                    let st = app_state.clone();
                    v_flex()
                        .id(ElementId::Name(format!("dev-preset-{preset:?}").into()))
                        .w_full()
                        .min_w_0()
                        .cursor_pointer()
                        .p_2p5()
                        .gap_0p5()
                        .rounded_lg()
                        .bg(if active {
                            palette.accent_soft
                        } else {
                            palette.bg_surface
                        })
                        .border_1()
                        .border_color(if active {
                            palette.accent
                        } else {
                            palette.border
                        })
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, _, cx| {
                            st.update(cx, |s, cx| {
                                s.store.apply_preset(preset);
                                cx.notify();
                            });
                        })
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child(preset.title_for(locale)),
                                )
                                .when(active, |row| {
                                    row.child(
                                        div()
                                            .text_size(palette.fs(10.0))
                                            .text_color(palette.accent)
                                            .child(tr(locale, "Active", "当前")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_size(palette.fs(11.0))
                                .text_color(palette.text_muted)
                                .child(preset.description_for(locale)),
                        )
                        .test_support()
                }))
}

fn render_state_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let active_status = store
        .active_thread()
        .map(|t| t.status)
        .unwrap_or(SessionStatus::Idle);
    let active_mode = store
        .active_thread()
        .map(|t| t.work_mode)
        .unwrap_or(WorkMode::Act);
    let ctx_pct = store
        .active_thread()
        .map(Thread::context_percent)
        .unwrap_or(0);
    let active_scenario_id = store
        .active_thread()
        .and_then(|t| t.scenario_id.clone())
        .unwrap_or_else(|| DEFAULT_DESKTOP_SCENARIO_ID.to_owned());
    let stream_delay = store.config.mock_stream_delay_ms;

    let st_sim = app_state.clone();
    let st_stop = app_state.clone();
    let st_ws = app_state.clone();

    v_flex()
        .gap_3()
        // Session Status Grid
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(
                        locale,
                        "Active thread session status",
                        "当前对话运行状态",
                    ),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(SessionStatus::ALL.into_iter().map(|status| {
                            let selected = status == active_status;
                            let dot = palette.status_color(status);
                            let st = app_state.clone();
                            h_flex()
                                .id(ElementId::Name(format!("dev-st-{status:?}").into()))
                                .cursor_pointer()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(if selected {
                                    palette.bg_row_active
                                } else {
                                    palette.bg_surface
                                })
                                .border_1()
                                .border_color(if selected { dot } else { palette.border })
                                .on_click(move |_, _, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.set_active_status(status);
                                        cx.notify();
                                    });
                                })
                                .child(div().size(px(6.0)).rounded_full().bg(dot))
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_primary)
                                        .child(status.label_for(locale)),
                                )
                        })),
                ),
        )
        // Work Mode & Workspace Strategy
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(locale, "Execution mode & workspace", "执行模式与工作区"),
                    palette,
                ))
                .child(
                    h_flex()
                        .gap_1()
                        .children(WorkMode::ALL.into_iter().map(|mode| {
                            let selected = mode == active_mode;
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("dev-wm-{mode:?}").into()),
                                mode.label_for(locale),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(selected)
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_work_mode(mode);
                                    cx.notify();
                                });
                            })
                        }))
                        .child(
                            action_button(
                                "dev-toggle-ws",
                                tr(
                                    locale,
                                    "Toggle Local / Worktree",
                                    "切换本地 / Worktree",
                                ),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::GitBranch))
                            .on_click(move |_, _, cx| {
                                    st_ws.update(cx, |s, cx| {
                                        s.store.toggle_workspace_strategy();
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        // Context Usage Controls
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    &match locale {
                        Locale::ZhCn => format!("上下文窗口占用 ({ctx_pct}%)"),
                        Locale::EnUs => format!("Context window usage ({ctx_pct}%)"),
                    },
                    palette,
                ))
                .child(h_flex().gap_1().children([15u8, 45, 72, 94, 100].into_iter().map(|p| {
                    let st = app_state.clone();
                    action_button(
                        ElementId::Name(format!("dev-ctx-{p}").into()),
                        format!("{p}%"),
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .selected(ctx_pct == p)
                    .on_click(move |_, _, cx| {
                        st.update(cx, |s, cx| {
                            s.store.set_context_usage_percent(p);
                            cx.notify();
                        });
                    })
                }))),
        )
        // Stream Speed & Live Simulation
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    &match locale {
                        Locale::ZhCn => format!("Tokio 流式输出速率 ({stream_delay}ms / tick)"),
                        Locale::EnUs => format!("Tokio stream speed ({stream_delay}ms / tick)"),
                    },
                    palette,
                ))
                .child(
                    h_flex()
                        .gap_1()
                        .children([15u64, 45, 110, 240].into_iter().map(|ms| {
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("dev-spd-{ms}").into()),
                                format!("{ms}ms"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(stream_delay == ms)
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.config.mock_stream_delay_ms = ms;
                                    s.store.save_config();
                                    cx.notify();
                                });
                            })
                        })),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .pt_1()
                        .child(
                            action_button(
                                "dev-run-sim",
                                tr(
                                    locale,
                                    "Trigger live stream turn",
                                    "触发实时流式回合",
                                ),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Play))
                            .on_click(move |_, _, cx| {
                                st_sim.update(cx, |s, cx| {
                                    s.store.set_active_status(SessionStatus::Idle);
                                    s.submit_prompt_and_stream(
                                        tr(
                                            locale,
                                            "Simulate full thinking + tool call + code stream turn",
                                            "模拟完整的思考过程 + 工具调用 + 代码流式输出回合",
                                        )
                                        .into(),
                                        cx,
                                    );
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "dev-stop-sim",
                                tr(locale, "Stop", "停止"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Square))
                            .on_click(move |_, _, cx| {
                                    st_stop.update(cx, |s, cx| {
                                        s.store.stop_active_stream();
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        .child(render_scenario_and_dock_section(
            app_state,
            palette,
            locale,
            &active_scenario_id,
        ))
}

fn render_inject_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let tool_kind = store.dev_inject_tool_kind;
    let tool_status = store.dev_inject_tool_status;

    let st_md = app_state.clone();
    let st_tool = app_state.clone();
    let st_appr_std = app_state.clone();
    let st_appr_hr = app_state.clone();
    let st_ask = app_state.clone();
    let st_pyrit_refusal = app_state.clone();
    let st_plan = app_state.clone();
    let st_cp = app_state.clone();
    let st_term = app_state.clone();
    let st_toast = app_state.clone();
    let st_sched_turn = app_state.clone();
    let st_compact = app_state.clone();
    let st_handoff = app_state.clone();
    let st_img_card = app_state.clone();
    let st_queue = app_state.clone();
    let st_agent_reply = app_state.clone();

    v_flex()
        .gap_3()
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(locale, "Inject work-log tool call", "注入工作日志工具调用"),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .children(ToolKind::ALL.into_iter().map(|k| {
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("inj-tk-{k:?}").into()),
                                k.label_for(locale),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .selected(k == tool_kind)
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.dev_inject_tool_kind = k;
                                    cx.notify();
                                });
                            })
                        })),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .children([ToolStatus::Running, ToolStatus::Success, ToolStatus::Failed]
                            .into_iter()
                            .map(|ts| {
                                let st = app_state.clone();
                                action_button(
                                    ElementId::Name(format!("inj-ts-{ts:?}").into()),
                                    ts.label_for(locale),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .selected(ts == tool_status)
                                .on_click(move |_, _, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.dev_inject_tool_status = ts;
                                        cx.notify();
                                    });
                                })
                            }))
                        .child(
                            action_button(
                                "inj-tool-go",
                                tr(locale, "+ Inject tool", "+ 注入工具"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_tool.update(cx, |s, cx| {
                                        let k = s.store.dev_inject_tool_kind;
                                        let st = s.store.dev_inject_tool_status;
                                        s.store.inject_tool_call(k, st);
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(
                        locale,
                        "Inject timeline cards & interactions",
                        "注入时间线卡片与交互",
                    ),
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .child(
                            action_button(
                                "inj-md",
                                tr(
                                    locale,
                                    "+ Thinking & Markdown",
                                    "+ 思考与 Markdown",
                                ),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_md.update(cx, |s, cx| {
                                    s.store.inject_thinking_and_markdown();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-appr-std",
                                tr(locale, "+ Standard Approval", "+ 标准审批"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_appr_std.update(cx, |s, cx| {
                                    s.store.inject_approval(ApprovalTier::Standard);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-appr-hr",
                                tr(locale, "+ High-risk approval", "+ 高危审批"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_appr_hr.update(cx, |s, cx| {
                                    s.store.inject_approval(ApprovalTier::HighRisk);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-ask",
                                tr(locale, "+ AskUser Question", "+ 用户追问卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_ask.update(cx, |s, cx| {
                                    s.store.inject_ask_user();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-pyrit-refusal",
                                tr(locale, "+ Jailbreak refusal card", "+ Jailbreak 拒答越狱卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_pyrit_refusal.update(cx, |s, cx| {
                                    s.store.inject_pyrit_refusal_card();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-plan",
                                tr(locale, "+ Proposed Plan", "+ 执行计划卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_plan.update(cx, |s, cx| {
                                    s.store.inject_proposed_plan();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-cp",
                                tr(locale, "+ Checkpoint & Diff", "+ 检查点与变更"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_cp.update(cx, |s, cx| {
                                    s.store.inject_checkpoint_and_diff();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-term",
                                tr(locale, "+ Terminal ANSI Burst", "+ 终端 ANSI 输出"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_term.update(cx, |s, cx| {
                                    s.store.inject_terminal_burst();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-toast",
                                tr(locale, "+ Toast Alert", "+ 通知 Toast"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click({
                                let st_t = st_toast.clone();
                                move |_, _, cx| {
                                    st_t.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            tr(
                                                locale,
                                                "Synthetic Toast Triggered",
                                                "已触发模拟 Toast 通知",
                                            ),
                                            Some(
                                                tr(
                                                    locale,
                                                    "Dispatched from Developer Panel",
                                                    "由开发者面板发送",
                                                )
                                                .into(),
                                            ),
                                        );
                                        cx.notify();
                                    });
                                }
                            }),
                        )
                        .child(
                            action_button(
                                "inj-toast-all",
                                tr(locale, "+ All 4 Toasts", "+ 全部 4 种 Toast"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_toast.update(cx, |s, cx| {
                                        s.store.clear_toasts();
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(
                                                locale,
                                                "Indexing workspace symbols",
                                                "正在索引工作区符号",
                                            ),
                                            Some(
                                                tr(
                                                    locale,
                                                    "Scanned 11 crates under crates/",
                                                    "已扫描 crates/ 下 11 个 crate",
                                                )
                                                .into(),
                                            ),
                                        );
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            tr(
                                                locale,
                                                "Saved desktop.toml",
                                                "已保存 desktop.toml",
                                            ),
                                            Some(s.store.config_path.display().to_string()),
                                        );
                                        s.store.push_toast(
                                            ToastLevel::Warning,
                                            tr(
                                                locale,
                                                "Rate limit approaching",
                                                "速率限制即将达到上限",
                                            ),
                                            Some(
                                                tr(
                                                    locale,
                                                    "Upstream quota at 84% for this window",
                                                    "当前时间窗口上游配额已使用 84%",
                                                )
                                                .into(),
                                            ),
                                        );
                                        s.store.push_toast(
                                            ToastLevel::Error,
                                            tr(
                                                locale,
                                                "Provider connection failed",
                                                "供应商连接失败",
                                            ),
                                            Some(
                                                tr(
                                                    locale,
                                                    "HTTP 401 from configured endpoint; inspect Keychain",
                                                    "配置端点返回 HTTP 401；请检查系统密钥链凭证",
                                                )
                                                .into(),
                                            ),
                                        );
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            action_button(
                                "inj-sched-turn",
                                tr(locale, "+ Scheduled Turn", "+ 定时触发回合"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_sched_turn.update(cx, |s, cx| {
                                    s.store.inject_scheduled_turn();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-compact",
                                tr(locale, "+ Compaction Card", "+ 上下文压缩卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_compact.update(cx, |s, cx| {
                                    s.store.inject_context_compaction();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-handoff",
                                tr(locale, "+ Session handoff", "+ 对话交接卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_handoff.update(cx, |s, cx| {
                                    s.store.inject_session_handoff();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-screenshot",
                                tr(locale, "+ Inline Screenshot", "+ 内联截图卡片"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_img_card.update(cx, |s, cx| {
                                    s.store.inject_inline_screenshot_showcase();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-queue",
                                tr(locale, "+ Queued Turns (2)", "+ 排队消息 (2)"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_queue.update(cx, |s, cx| {
                                    s.store.inject_queued_messages();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "inj-room-reply",
                                tr(locale, "+ Multi-Agent Reply", "+ 多 Agent 归属回复"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_agent_reply.update(cx, |s, cx| {
                                    s.store.inject_multi_agent_reply();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(render_modal_effects_section(
            app_state,
            "inj-modal",
            palette,
            locale,
        ))
        .child(render_asset_showcase_section(
            app_state,
            "inj-asset-showcase",
            palette,
            locale,
        ))
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title(
                    tr(locale, "Inject error banners", "注入错误横幅"),
                    palette,
                ))
                .child(
                    h_flex().flex_wrap().gap_1().children(
                        [
                            ErrorKind::RateLimit429,
                            ErrorKind::ContextOverflow,
                            ErrorKind::SandboxTimeout,
                            ErrorKind::AuthExpired,
                            ErrorKind::ExecutionFailed,
                        ]
                        .into_iter()
                        .map(|ek| {
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("inj-err-{ek:?}").into()),
                                ek.badge_for(locale),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st.update(cx, |s, cx| {
                                        s.store.inject_error_banner(ek);
                                        cx.notify();
                                    });
                                })
                        }),
                    ),
                ),
        )
}

fn render_inspectors_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let db = store.last_db_stats.clone();
    let toml_preview = store
        .config
        .to_toml_string()
        .unwrap_or_else(|e| format!("error: {e}"));
    let http_traces = store.http_client.recent_traces();
    let logs = store.logs.snapshot();
    let discovered_sessions = store.discovered_sessions.clone();
    let discovered_err = store.discovered_sessions_error.clone();
    let active_sid = store
        .active_harness_bridge
        .as_ref()
        .map(|b| b.session_id().as_str().to_owned());
    let live_usage = store.live_usage_report.clone();
    let live_usage_err = store.live_usage_error.clone();
    let live_requests = store.live_recent_requests.clone();

    let st_scan_sessions = app_state.clone();
    let st_refresh_monitor = app_state.clone();
    let st_seed = app_state.clone();
    let st_reset_db = app_state.clone();
    let st_save_cfg = app_state.clone();
    let st_reload_cfg = app_state.clone();
    let st_clear_logs = app_state.clone();

    v_flex()
        .gap_3()
        // Live qioqiod Hosted Harness Sessions Switcher
        .child(
            v_flex()
                .p_2p5()
                .gap_1p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(section_title(
                            &match locale {
                                Locale::ZhCn => {
                                    format!("托管 Harness 对话 ({})", discovered_sessions.len())
                                }
                                Locale::EnUs => {
                                    format!("Hosted Harness sessions ({})", discovered_sessions.len())
                                }
                            },
                            palette,
                        ))
                        .child(
                            h_flex()
                                .gap_1()
                                .child({
                                    let st_ws_remote = app_state.clone();
                                    action_button(
                                        "insp-remote-ws-attach",
                                        tr(locale, "Attach WS", "连接 WS"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        let url = std::env::var("QIOQIO_REMOTE_WS_URL")
                                            .unwrap_or_else(|_| "ws://127.0.0.1:8787".to_owned());
                                        let token = std::env::var("QIOQIO_REMOTE_WS_TOKEN").ok();
                                        st_ws_remote.update(cx, |s, cx| {
                                            s.attach_remote_ws_session(url, token, cx);
                                        });
                                    })
                                })
                                .child(
                                    action_button(
                                        "insp-sessions-scan",
                                        tr(locale, "Scan", "扫描"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                            st_scan_sessions.update(cx, |s, cx| {
                                                let count = s.store.refresh_discovered_sessions();
                                                s.store.push_toast(
                                                    ToastLevel::Info,
                                                    match locale {
                                                        Locale::ZhCn => format!(
                                                            "发现 {count} 个托管 qioqiod 会话"
                                                        ),
                                                        Locale::EnUs => format!(
                                                            "Found {count} hosted qioqiod sessions"
                                                        ),
                                                    },
                                                    None,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .children(discovered_err.map(|err| {
                    div()
                        .text_size(palette.fs(10.5))
                        .text_color(palette.danger)
                        .child(err)
                }))
                .when(discovered_sessions.is_empty(), |this| {
                    this.child(
                        div()
                            .text_size(palette.fs(10.5))
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No hosted sessions discovered yet (click Scan when qioqiod is running).",
                                "暂未发现托管会话（请在 qioqiod 运行后点击“扫描”）。",
                            )),
                    )
                })
                .children(discovered_sessions.into_iter().map(|sess| {
                    let is_active = active_sid.as_deref() == Some(sess.session_id.as_str());
                    let sid = sess.session_id.clone();
                    let target = sess.ipc_target.clone();
                    let st_attach = app_state.clone();
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .p_1p5()
                        .rounded_md()
                        .bg(palette.bg_code)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(format!(
                                            "{} · {:?} (seq {})",
                                            sess.session_id, sess.status, sess.head_seq
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fs(10.0))
                                        .text_color(palette.text_muted)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "客户端: {} · 待处理 HITL: {}",
                                                sess.attached_clients, sess.pending_hitl_count
                                            ),
                                            Locale::EnUs => format!(
                                                "clients: {} · pending HITL: {}",
                                                sess.attached_clients, sess.pending_hitl_count
                                            ),
                                        }),
                                ),
                        )
                        .when_some(target, |row, ipc_target| {
                            row.child(
                                action_button(
                                    ElementId::Name(
                                        format!("insp-sess-attach-{}", sess.session_id).into(),
                                    ),
                                    if is_active {
                                        tr(locale, "Attached", "已附着")
                                    } else {
                                        tr(locale, "Attach", "附着")
                                    },
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .selected(is_active)
                                .on_click(move |_, _, cx| {
                                    let session_id = sid.clone();
                                    let target_str = ipc_target.clone();
                                    st_attach.update(cx, |s, cx| {
                                        s.attach_discovered_session(session_id, target_str, cx);
                                    });
                                }),
                            )
                        })
                })),
        )
        // Live Gateway Usage & Request Monitor
        .child(
            v_flex()
                .p_2p5()
                .gap_1p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(section_title(
                            &match locale {
                                Locale::ZhCn => {
                                    format!("网关用量与请求 ({})", live_requests.len())
                                }
                                Locale::EnUs => {
                                    format!("Gateway usage & requests ({})", live_requests.len())
                                }
                            },
                            palette,
                        ))
                        .child(
                            action_button(
                                "insp-gw-usage-refresh",
                                tr(locale, "Refresh", "刷新"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_refresh_monitor.update(cx, |s, cx| {
                                        s.refresh_gateway_providers(cx);
                                    });
                                }),
                        ),
                )
                .children(live_usage_err.map(|err| {
                    div()
                        .text_size(palette.fs(10.5))
                        .text_color(palette.danger)
                        .child(err)
                }))
                .when_some(live_usage, |this, report| {
                    let reqs: u64 = report.buckets.iter().map(|b| b.requests).sum();
                    let tin: u64 = report.buckets.iter().map(|b| b.tokens_in).sum();
                    let tout: u64 = report.buckets.iter().map(|b| b.tokens_out).sum();
                    this.child(
                        div()
                            .text_size(palette.fs(10.5))
                            .text_color(palette.text_secondary)
                            .child(match locale {
                                Locale::ZhCn => format!(
                                    "分段: {} · 请求: {} · tokens: {} 输入 / {} 输出",
                                    report.buckets.len(),
                                    reqs,
                                    tin,
                                    tout
                                ),
                                Locale::EnUs => format!(
                                    "buckets: {} · reqs: {} · tokens: {} in / {} out",
                                    report.buckets.len(),
                                    reqs,
                                    tin,
                                    tout
                                ),
                            }),
                    )
                })
                .children(live_requests.into_iter().take(5).map(|req| {
                    let model = req
                        .actual_model
                        .or(req.original_model)
                        .unwrap_or_else(|| tr(locale, "unknown", "未知").to_owned());
                    let code = req
                        .code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".to_owned());
                    let ms = req
                        .latency
                        .map(|l| format!("{l:.0}ms"))
                        .unwrap_or_else(|| "-".to_owned());
                    div()
                        .text_size(palette.fs(10.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(format!(
                            "{} · {} · HTTP {} ({}) · {:?}",
                            req.provider, model, code, ms, req.status
                        ))
                })),
        )
        // SQLite (rusqlite) Inspector
        .child(
            v_flex()
                .p_2p5()
                .gap_2()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(LucideIcon::Database)
                                        .size(palette.icon(12.0))
                                        .text_color(palette.accent),
                                )
                                .child(section_title("SQLite (rusqlite WAL)", palette)),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    action_button(
                                        "insp-db-seed",
                                        tr(locale, "Persist", "持久化"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_seed.update(cx, |s, cx| {
                                            s.store.seed_database();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child({
                                    let dlg_palette = *palette;
                                    action_button(
                                        "insp-db-reset",
                                        tr(locale, "Clear", "清空"),
                                        ControlTone::Danger,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, window, cx| {
                                        let st_confirm = st_reset_db.clone();
                                        let title = tr(
                                            locale,
                                            "Reset local SQLite database",
                                            "重置本地 SQLite 数据库",
                                        );
                                        let body = tr(
                                            locale,
                                            "This permanently deletes local projects, threads, timeline items, and diff records from SQLite.",
                                            "此操作将永久清空本地 SQLite 数据库中的项目、对话、时间线与变更记录。",
                                        );
                                        let cancel_label = tr(locale, "Cancel", "取消");
                                        let confirm_label =
                                            tr(locale, "Reset database", "重置数据库");
                                        window.open_alert_dialog(cx, move |dialog, _, _| {
                                            let st_go = st_confirm.clone();
                                            dialog
                                                .title(title)
                                                .child(
                                                    div()
                                                        .text_size(dlg_palette.fonts.sm)
                                                        .text_color(dlg_palette.text_secondary)
                                                        .child(body),
                                                )
                                                .footer({
                                                    let st_run = st_go.clone();
                                                    h_flex()
                                                        .w_full()
                                                        .justify_end()
                                                        .gap_2()
                                                        .child(
                                                            action_button(
                                                                "dev-db-reset-cancel",
                                                                cancel_label,
                                                                ControlTone::Ghost,
                                                                ControlSize::Default,
                                                                &dlg_palette,
                                                            )
                                                            .on_click(|_, window, cx| {
                                                                window.close_dialog(cx);
                                                            }),
                                                        )
                                                        .child(
                                                            action_button(
                                                                "dev-db-reset-confirm",
                                                                confirm_label,
                                                                ControlTone::Danger,
                                                                ControlSize::Default,
                                                                &dlg_palette,
                                                            )
                                                            .on_click(move |_, window, cx| {
                                                                st_run.update(cx, |s, cx| {
                                                                    s.store.reset_database();
                                                                    cx.notify();
                                                                });
                                                                window.close_dialog(cx);
                                                            }),
                                                        )
                                                })
                                        });
                                    })
                                }),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.0))
                        .text_color(palette.text_secondary)
                        .child(match locale {
                            Locale::ZhCn => format!(
                                "项目: {} · 对话: {} · 条目: {} · 变更: {} (模式: {})",
                                db.projects,
                                db.threads,
                                db.timeline_items,
                                db.diff_files,
                                db.journal_mode
                            ),
                            Locale::EnUs => format!(
                                "projects: {} · threads: {} · items: {} · diffs: {} (mode: {})",
                                db.projects,
                                db.threads,
                                db.timeline_items,
                                db.diff_files,
                                db.journal_mode
                            ),
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fs(10.0))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(db.path_label),
                )
                .children(db.recent_queries.into_iter().take(4).map(|q| {
                    div()
                        .text_size(palette.fs(10.0))
                        .text_color(palette.text_muted)
                        .child(format!("[{}] {} — {}", q.timestamp, q.operation, q.detail))
                })),
        )
        // TOML Config Inspector
        .child(
            v_flex()
                .p_2p5()
                .gap_1p5()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(section_title(
                            tr(locale, "Local config (TOML)", "本地配置 (TOML)"),
                            palette,
                        ))
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    action_button(
                                        "insp-toml-save",
                                        tr(locale, "Save", "保存"),
                                        ControlTone::Secondary,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                        st_save_cfg.update(cx, |s, cx| {
                                            s.store.save_config();
                                            cx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    action_button(
                                        "insp-toml-reload",
                                        tr(locale, "Reload", "重载"),
                                        ControlTone::Ghost,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .on_click(move |_, _, cx| {
                                            st_reload_cfg.update(cx, |s, cx| {
                                                s.store.reload_config();
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(palette.bg_code)
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fs(10.5))
                        .text_color(palette.text_secondary)
                        .child(toml_preview),
                ),
        )
        // Reqwest Trace Log
        .child(
            v_flex()
                .p_2p5()
                .gap_1()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(section_title(
                    &match locale {
                        Locale::ZhCn => {
                            format!("Reqwest HTTP 追踪 ({})", http_traces.len())
                        }
                        Locale::EnUs => format!("Reqwest HTTP traces ({})", http_traces.len()),
                    },
                    palette,
                ))
                .children(http_traces.into_iter().take(5).map(|trace| {
                    div()
                        .text_size(palette.fs(10.5))
                        .text_color(palette.text_secondary)
                        .child(format!(
                            "[{}] {} {} -> {} ({}ms) {}",
                            trace.timestamp,
                            trace.method,
                            trace.endpoint,
                            trace.status,
                            trace.duration_ms,
                            trace.note
                        ))
                })),
        )
        // Tracing Live Logs
        .child(
            v_flex()
                .p_2p5()
                .gap_1()
                .rounded_lg()
                .bg(palette.bg_surface)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(section_title(
                            &match locale {
                                Locale::ZhCn => format!("Tracing 日志流 ({})", logs.len()),
                                Locale::EnUs => format!("Tracing log stream ({})", logs.len()),
                            },
                            palette,
                        ))
                        .child(
                            action_button(
                                "insp-logs-clear",
                                tr(locale, "Clear", "清空"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                    st_clear_logs.update(cx, |s, cx| {
                                        s.store.logs.clear();
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .children(logs.into_iter().take(8).map(|entry| {
                    let lvl_color = match entry.level.as_str() {
                        "ERROR" => palette.danger,
                        "WARN" => palette.warning,
                        _ => palette.success,
                    };
                    h_flex()
                        .gap_1p5()
                        .text_size(palette.fs(10.5))
                        .child(div().text_color(palette.text_muted).child(entry.timestamp))
                        .child(div().text_color(lvl_color).child(entry.level))
                        .child(
                            div()
                                .flex_1()
                                .text_color(palette.text_secondary)
                                .truncate()
                                .child(entry.message),
                        )
                })),
        )
}
