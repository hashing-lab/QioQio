//! Pure-Rust GPUI Blackboard Visualization Dock Panel (`M04 State Blackboard`).
//!
//! Renders a cohesive, restrained multi-view inspector for the active thread/workspace
//! Blackboard store (`SQLite WAL` or `JSONL-Git`):
//! - **State**: Active Intent lease locks with live TTL, tiered `Core / Working / Archive`
//!   entries, live search & layer/kind filtering, syntax-highlighted JSON expansion, and
//!   full CRUD / layer promotion.
//! - **Ledger**: Deliverables (`Verified` / `Pending` / `Rejected`) & Attempt records
//!   (`HardClosed` / `ScopedTried` / `EnvError` / `ReopenCandidate`) with clickable
//!   `evidence_event_id` jumps into the Event Tree.
//! - **Matrix**: Pure-GPUI 2-D `FrontierMatrix` coverage heatmap + 3-strike circuit breaker
//!   badges + inline Cell Inspector + Asset Lease & Isomorphic Damping governance strip.
//! - **DAG**: Interactive causal lineage explorer (3-column flow in expanded wide view,
//!   tiered view in narrow dock) with upstream/downstream highlight + one-click HTML export.

mod composer_and_locks;
mod frontier_view;
mod ledger_view;
mod lineage_view;
mod state_view;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Window, div, px,
};
use qioqio_core::{BlackboardEntryKind, BlackboardLayer};

use crate::i18n::{Locale, tr};
use crate::state::{AppState, BlackboardBackendKind, BlackboardSnapshot, BlackboardSubTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, icon_button, segmented_control,
};

/// Input handles owned by `DesktopShell` and passed into the Blackboard panel.
#[derive(Clone, Copy)]
pub struct BlackboardInputs<'a> {
    pub key_input: &'a Entity<InputState>,
    pub value_input: &'a Entity<InputState>,
    pub search_input: &'a Entity<InputState>,
}

/// Renders the full Blackboard dock surface (narrow sidebar dock OR expanded full-workspace review).
pub fn render_blackboard_panel(
    app_state: &Entity<AppState>,
    inputs: BlackboardInputs<'_>,
    expanded_wide: bool,
    palette: &DesktopPalette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let ui = store.blackboard_ui.clone();
    let m04_enabled = store.is_m04_blackboard_enabled_for_active_thread();
    let snapshot = store.active_blackboard_snapshot();

    let (core_count, working_count, _archive_count) = snapshot.layer_counts(ui.show_internal_keys);
    let locks_count = snapshot.intents.len();
    let ledger_count = snapshot.deliverables.len() + snapshot.attempts.len();
    let frontier_count = snapshot.frontier_cells.len();
    let dag_count = snapshot.lineage_nodes().len();

    let st_add = app_state.clone();
    let st_export = app_state.clone();
    let st_refresh = app_state.clone();
    let st_tab = app_state.clone();
    let key_in_clear = inputs.key_input.clone();
    let val_in_clear = inputs.value_input.clone();

    let seg_options: Vec<SegmentedOption> = BlackboardSubTab::ALL
        .into_iter()
        .map(|tab| {
            let count = match tab {
                BlackboardSubTab::State => core_count + working_count,
                BlackboardSubTab::Ledger => ledger_count,
                BlackboardSubTab::Frontier => frontier_count,
                BlackboardSubTab::Lineage => dag_count,
            };
            let base = tab.label_for(locale);
            let label = if count > 0 {
                format!("{base} {count}")
            } else {
                base.to_owned()
            };
            let icon = match tab {
                BlackboardSubTab::State => LucideIcon::Layers,
                BlackboardSubTab::Ledger => LucideIcon::CircleCheck,
                BlackboardSubTab::Frontier => LucideIcon::Activity,
                BlackboardSubTab::Lineage => LucideIcon::GitFork,
            };
            SegmentedOption {
                id: ElementId::Name(format!("bb-subtab-{tab:?}").into()),
                label: label.into(),
                icon: Some(icon),
            }
        })
        .collect();

    let show_m04_empty_hero =
        snapshot.is_empty() && snapshot.load_error.is_none() && !ui.composer_open;

    v_flex()
        .id("bb-panel-root")
        .test_support()
        .size_full()
        .min_h_0()
        .min_w_0()
        .bg(palette.bg_sidebar)
        // Top header + KPI + segmented switcher (pinned above scroll area)
        .child(
            v_flex()
                .flex_shrink_0()
                .px_3p5()
                .pt_3()
                .pb_2p5()
                .gap_2p5()
                .border_b_1()
                .border_color(palette.border_subtle)
                // Row 1: Title + backend/status pills + quick actions
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(26.0))
                                        .h(px(26.0))
                                        .flex_shrink_0()
                                        .rounded_md()
                                        .bg(if m04_enabled {
                                            palette.accent_soft
                                        } else {
                                            palette.bg_surface
                                        })
                                        .border_1()
                                        .border_color(if m04_enabled {
                                            palette.accent.opacity(0.28)
                                        } else {
                                            palette.border_subtle
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            Icon::new(LucideIcon::Database)
                                                .size(palette.icon(13.5))
                                                .text_color(if m04_enabled {
                                                    palette.accent
                                                } else {
                                                    palette.text_muted
                                                }),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.sm)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .truncate()
                                                        .child(tr(
                                                            locale,
                                                            "Blackboard",
                                                            "共享黑板",
                                                        )),
                                                )
                                                .when(
                                                    snapshot.backend != BlackboardBackendKind::None,
                                                    |row| {
                                                        row.child(render_soft_pill(
                                                            snapshot.backend.badge_label(),
                                                            palette.bg_surface,
                                                            palette.text_muted,
                                                            palette.border_subtle,
                                                            palette,
                                                        ))
                                                    },
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.micro)
                                                .text_color(if m04_enabled {
                                                    palette.success
                                                } else {
                                                    palette.text_muted
                                                })
                                                .truncate()
                                                .child(if m04_enabled {
                                                    tr(locale, "M04 Active", "M04 已启用")
                                                } else {
                                                    tr(locale, "M04 Standby", "M04 未启用")
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    action_button(
                                        "bb-new-entry-btn",
                                        tr(locale, "New", "新建"),
                                        if ui.composer_open {
                                            ControlTone::Primary
                                        } else {
                                            ControlTone::Secondary
                                        },
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Plus))
                                    .on_click(move |_, window, cx| {
                                        let opening = !st_add
                                            .read(cx)
                                            .store
                                            .blackboard_ui
                                            .composer_open;
                                        if opening {
                                            key_in_clear.update(cx, |i, cx| {
                                                i.set_value("", window, cx);
                                            });
                                            val_in_clear.update(cx, |i, cx| {
                                                i.set_value("", window, cx);
                                            });
                                        }
                                        st_add.update(cx, |s, cx| {
                                            s.store.blackboard_ui.composer_open = opening;
                                            s.store.blackboard_ui.editing_key = None;
                                            if opening {
                                                s.store.blackboard_ui.sub_tab =
                                                    BlackboardSubTab::State;
                                            }
                                            cx.notify();
                                        });
                                    }),
                                )
                                .when(!snapshot.is_empty(), |row| {
                                    row.child(
                                        icon_button(
                                            "bb-export-dag-btn",
                                            LucideIcon::Globe,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .tooltip(tr(
                                            locale,
                                            "Export Causal DAG HTML",
                                            "导出黑板因果图 HTML",
                                        ))
                                        .on_click(move |_, _, cx| {
                                            st_export.update(cx, |s, cx| {
                                                s.store.export_blackboard_dag_and_open(true);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    icon_button(
                                        "bb-refresh-btn",
                                        LucideIcon::RefreshCw,
                                        ControlSize::Compact,
                                        palette,
                                    )
                                    .tooltip(tr(
                                        locale,
                                        "Reload Blackboard store",
                                        "重新加载黑板存储",
                                    ))
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, |s, cx| {
                                            s.store.refresh_blackboard_snapshot();
                                            cx.notify();
                                        });
                                    }),
                                ),
                        ),
                )
                // Row 2: Compact KPI summary strip (only when store has data)
                .when(!snapshot.is_empty(), |hdr| {
                    hdr.child(render_kpi_strip(
                        &snapshot,
                        core_count,
                        working_count,
                        locks_count,
                        locale,
                        palette,
                    ))
                })
                // Row 3: Progressive 4-tab segmented control
                .child(segmented_control(
                    "bb-subtab",
                    seg_options,
                    ui.sub_tab.index(),
                    ControlSize::Compact,
                    palette,
                    move |idx, _, cx| {
                        st_tab.update(cx, |s, cx| {
                            s.store.blackboard_ui.sub_tab = BlackboardSubTab::from_index(idx);
                            cx.notify();
                        });
                    },
                )),
        )
        // Error banner if store failed to open
        .when_some(snapshot.load_error.clone(), |col, err| {
            col.child(
                h_flex()
                    .mx_3p5()
                    .mt_2p5()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .bg(palette.danger_soft)
                    .border_1()
                    .border_color(palette.danger.opacity(0.28))
                    .child(
                        Icon::new(LucideIcon::TriangleAlert)
                            .size(palette.icon(13.5))
                            .text_color(palette.danger),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.danger)
                            .child(err),
                    ),
            )
        })
        // Scrollable body
        .child(
            v_flex()
                .id("bb-body-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .p_3p5()
                .gap_3()
                .child(if show_m04_empty_hero {
                    render_empty_hero(app_state, m04_enabled, locale, palette).into_any_element()
                } else {
                    match ui.sub_tab {
                        BlackboardSubTab::State => state_view::render_state_view(
                            app_state,
                            &snapshot,
                            &ui,
                            inputs,
                            expanded_wide,
                            locale,
                            palette,
                        ),
                        BlackboardSubTab::Ledger => ledger_view::render_ledger_view(
                            app_state,
                            &snapshot,
                            expanded_wide,
                            locale,
                            palette,
                        ),
                        BlackboardSubTab::Frontier => frontier_view::render_frontier_view(
                            app_state,
                            &snapshot,
                            &ui,
                            expanded_wide,
                            locale,
                            palette,
                        ),
                        BlackboardSubTab::Lineage => lineage_view::render_lineage_view(
                            app_state,
                            &snapshot,
                            &ui,
                            expanded_wide,
                            locale,
                            palette,
                        ),
                    }
                }),
        )
}

fn render_kpi_strip(
    snapshot: &BlackboardSnapshot,
    core_count: usize,
    working_count: usize,
    locks_count: usize,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let verified_delivs = snapshot
        .deliverables
        .iter()
        .filter(|d| d.status == qioqio_plugins::m04_state_blackboard::DeliverableStatus::Verified)
        .count();
    let coverage_pct = if snapshot.frontier_summary.total > 0 {
        Some(
            (snapshot.frontier_summary.covered * 100)
                .checked_div(snapshot.frontier_summary.total)
                .unwrap_or(0),
        )
    } else {
        None
    };

    h_flex()
        .w_full()
        .gap_1p5()
        .child(render_kpi_tile(
            "Core",
            format!("{core_count}"),
            palette.accent,
            palette.accent_soft,
            palette,
        ))
        .child(render_kpi_tile(
            "Working",
            format!("{working_count}"),
            palette.text_secondary,
            palette.bg_surface,
            palette,
        ))
        .child(render_kpi_tile(
            tr(locale, "Locks", "租约锁"),
            format!("{locks_count}"),
            if locks_count > 0 {
                palette.warning
            } else {
                palette.text_muted
            },
            if locks_count > 0 {
                palette.warning_soft
            } else {
                palette.bg_surface
            },
            palette,
        ))
        .when_some(coverage_pct, |row, pct| {
            row.child(render_kpi_tile(
                tr(locale, "Coverage", "覆盖率"),
                format!("{pct}%"),
                if pct >= 80 {
                    palette.success
                } else {
                    palette.purple
                },
                if pct >= 80 {
                    palette.success_soft
                } else {
                    palette.purple_soft
                },
                palette,
            ))
        })
        .when(coverage_pct.is_none() && !snapshot.deliverables.is_empty(), |row| {
            row.child(render_kpi_tile(
                tr(locale, "Verified", "已核验"),
                format!("{verified_delivs}/{}", snapshot.deliverables.len()),
                palette.success,
                palette.success_soft,
                palette,
            ))
        })
        .into_any_element()
}

fn render_kpi_tile(
    label: &str,
    value: String,
    fg: Hsla,
    bg: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(palette.border_subtle)
        .items_center()
        .justify_between()
        .gap_1()
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .truncate()
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(value),
        )
        .into_any_element()
}

fn render_empty_hero(
    app_state: &Entity<AppState>,
    m04_enabled: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let st_enable = app_state.clone();
    let st_new = app_state.clone();

    v_flex()
        .id("bb-empty-hero")
        .test_support()
        .w_full()
        .py_8()
        .px_4()
        .items_center()
        .justify_center()
        .gap_3()
        .rounded_xl()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .w(px(44.0))
                .h(px(44.0))
                .rounded_xl()
                .bg(palette.accent_soft)
                .border_1()
                .border_color(palette.accent.opacity(0.24))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(LucideIcon::Database)
                        .size(palette.icon(20.0))
                        .text_color(palette.accent),
                ),
        )
        .child(
            v_flex()
                .items_center()
                .gap_1()
                .max_w(px(300.0))
                .child(
                    div()
                        .text_center()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(if m04_enabled {
                            tr(
                                locale,
                                "Blackboard is ready",
                                "共享黑板已就绪",
                            )
                        } else {
                            tr(
                                locale,
                                "M04 State Blackboard is off",
                                "当前会话未启用 M04 状态黑板",
                            )
                        }),
                )
                .child(
                    div()
                        .text_center()
                        .text_size(palette.fonts.xs)
                        .line_height(gpui_kit::relative(1.5))
                        .text_color(palette.text_muted)
                        .child(if m04_enabled {
                            tr(
                                locale,
                                "Verified facts, multi-agent intent locks, evidence ledgers, and coverage matrices written during turns appear here in real time.",
                                "智能体在协作过程中写入的核心事实、意图租约锁、证据账本与覆盖矩阵将实时呈现在此处。",
                            )
                        } else {
                            tr(
                                locale,
                                "Enable M04 in this session to persist shared facts, coordinate subagents with lease locks, and track verified evidence.",
                                "启用 M04 后，可持久共享跨轮事实、通过租约锁协调多智能体，并追踪证据账本与覆盖矩阵。",
                            )
                        }),
                ),
        )
        .child(
            h_flex()
                .pt_1()
                .gap_2()
                .flex_wrap()
                .justify_center()
                .when(!m04_enabled, |row| {
                    row.child(
                        action_button(
                            "bb-enable-m04-btn",
                            tr(locale, "Enable M04 in Session", "为当前会话启用 M04"),
                            ControlTone::Primary,
                            ControlSize::Default,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Sparkles))
                        .on_click(move |_, _, cx| {
                            st_enable.update(cx, |s, cx| {
                                s.store.enable_m04_for_active_thread();
                                cx.notify();
                            });
                        }),
                    )
                })
                .child(
                    action_button(
                        "bb-empty-create-btn",
                        tr(locale, "Add First Entry", "手动新建记录"),
                        if m04_enabled {
                            ControlTone::Primary
                        } else {
                            ControlTone::Secondary
                        },
                        ControlSize::Default,
                        palette,
                    )
                    .icon(Icon::new(LucideIcon::Plus))
                    .on_click(move |_, _, cx| {
                        st_new.update(cx, |s, cx| {
                            s.store.blackboard_ui.composer_open = true;
                            s.store.blackboard_ui.sub_tab = BlackboardSubTab::State;
                            cx.notify();
                        });
                    }),
                ),
        )
}

/// Shared soft tinted pill badge (`fonts.micro`, subtle 1px border, zero overflow).
pub(super) fn render_soft_pill(
    label: impl Into<SharedString>,
    bg: Hsla,
    fg: Hsla,
    border: Hsla,
    palette: &DesktopPalette,
) -> AnyElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py(px(1.5))
        .rounded_sm()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label.into())
        .into_any_element()
}

pub(super) fn layer_visual(
    layer: BlackboardLayer,
    palette: &DesktopPalette,
) -> (&'static str, Hsla, Hsla) {
    match layer {
        BlackboardLayer::Core => ("Core", palette.accent, palette.accent_soft),
        BlackboardLayer::Working => ("Working", palette.text_secondary, palette.bg_surface_elevated),
        BlackboardLayer::Archive => ("Archive", palette.text_muted, palette.bg_surface),
    }
}

pub(super) fn kind_visual(
    kind: BlackboardEntryKind,
    palette: &DesktopPalette,
) -> (&'static str, Hsla, Hsla) {
    match kind {
        BlackboardEntryKind::Fact => ("Fact", palette.accent, palette.accent_soft),
        BlackboardEntryKind::Finding => ("Finding", palette.success, palette.success_soft),
        BlackboardEntryKind::Hint => ("Hint", palette.warning, palette.warning_soft),
        BlackboardEntryKind::Intent => ("Intent", palette.purple, palette.purple_soft),
    }
}

pub(super) fn render_subtab_empty_card(
    icon: LucideIcon,
    title: &str,
    body: &str,
    palette: &DesktopPalette,
) -> AnyElement {
    v_flex()
        .w_full()
        .py_6()
        .px_4()
        .items_center()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            Icon::new(icon)
                .size(palette.icon(18.0))
                .text_color(palette.text_muted),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child(title.to_owned()),
        )
        .child(
            div()
                .max_w(px(300.0))
                .text_center()
                .text_size(palette.fonts.xs)
                .line_height(gpui_kit::relative(1.45))
                .text_color(palette.text_muted)
                .child(body.to_owned()),
        )
        .into_any_element()
}
