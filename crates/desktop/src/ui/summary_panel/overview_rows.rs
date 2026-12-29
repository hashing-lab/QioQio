//! Rendering & click activation for Overview top navigation rows and record lists.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{RightDockTab, ThreadSummarySnapshot, ToolStatus};
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::inline_label;
use crate::ui::file_icons::render_file_type_icon;

use super::overview::{Destination, OverviewRecord, RecordKind, SummaryOverview};
use super::overview_modals::{
    SubagentInspectInfo, open_acp_plugins_dialog, open_background_job_dialog,
    open_records_see_all_dialog, open_subagent_detail_dialog,
};

/// Renders the unified full-width top navigation list (`Review`, `Files`, `Terminal`, `Plugins >`,
/// and `Research`) with active-pane highlight and click-again toggle semantics.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_top_nav_rows(
    app: &Entity<AppState>,
    snap: &ThreadSummarySnapshot,
    overview: &SummaryOverview,
    show_diff: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> Option<AnyElement> {
    let owner = overview.owner.as_ref()?;
    let any = show_diff
        || overview.files
        || overview.terminal
        || overview.show_blackboard
        || overview.show_fact_cloud
        || overview.show_plugins
        || overview.research_report
        || overview.research_sources > 0;
    if !any {
        return None;
    }

    let mut column = v_flex()
        .id("summary-overview-entries")
        .w_full()
        .min_w_0()
        .gap_0p5();

    if show_diff {
        let app_diff = app.clone();
        let owner_diff = owner.clone();
        let active = overview.diff_active;
        let files_label = (snap.diff_files > 0).then(|| match locale {
            Locale::EnUs => format!("{} files", snap.diff_files),
            Locale::ZhCn => format!("{} 文件", snap.diff_files),
        });
        column = column.child(
            nav_row_shell("summary-diff-row", active, palette)
                .on_click(move |_, _, cx| {
                    app_diff.update(cx, |s, cx| {
                        if s.store.active_thread_id.as_deref() != Some(owner_diff.as_str()) {
                            return;
                        }
                        if s.store.right_dock_open && s.store.right_dock_tab == RightDockTab::Diff {
                            s.store.right_dock_open = false;
                        } else {
                            s.store.summary_expand.narrow_overlay_expanded = false;
                            s.store.blackboard_expanded = false;
                            s.store.fact_cloud_expanded = false;
                            s.store.research_expanded = false;
                            s.store.right_dock_open = true;
                            s.store.right_dock_tab = RightDockTab::Diff;
                            s.refresh_live_git_diff(cx);
                        }
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::Diff)
                                .size(palette.icon(14.0))
                                .text_color(if active {
                                    palette.text_primary
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .child(
                            inline_label(
                                tr(locale, "Review", "审阅变更"),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary),
                        )
                        .when_some(files_label, |row, fl| {
                            row.child(
                                inline_label(fl, palette.fonts.micro, palette)
                                    .text_color(palette.text_muted),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_shrink_0()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.xs)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(
                            div()
                                .text_color(palette.diff_add_fg)
                                .child(format!("+{}", snap.diff_added)),
                        )
                        .child(
                            div()
                                .text_color(palette.diff_del_fg)
                                .child(format!("-{}", snap.diff_removed)),
                        ),
                )
                .test_support(),
        );
    }

    if overview.files {
        let app_files = app.clone();
        let owner_files = owner.clone();
        let active = overview.files_active;
        column = column.child(
            nav_row_shell("summary-overview-files", active, palette)
                .on_click(move |_, _, cx| {
                    app_files.update(cx, |state, cx| {
                        if state.store.active_thread_id.as_deref() != Some(owner_files.as_str()) {
                            return;
                        }
                        if state.store.right_dock_open
                            && state.store.right_dock_tab == RightDockTab::Files
                        {
                            state.store.right_dock_open = false;
                        } else {
                            show_files(state);
                            state.refresh_live_git_diff(cx);
                        }
                        cx.notify();
                    });
                })
                .child(nav_row_leading(
                    IconName::File,
                    tr(locale, "Files", "文件"),
                    active,
                    palette,
                ))
                .test_support(),
        );
    }

    if overview.terminal {
        let app_term = app.clone();
        let owner_term = owner.clone();
        let active = overview.terminal_active;
        column = column.child(
            nav_row_shell("summary-overview-terminal", active, palette)
                .on_click(move |_, _, cx| {
                    app_term.update(cx, |state, cx| {
                        if state.store.active_thread_id.as_deref() == Some(owner_term.as_str()) {
                            state.store.summary_expand.narrow_overlay_expanded = false;
                            state.store.toggle_terminal_drawer();
                            cx.notify();
                        }
                    });
                })
                .child(nav_row_leading(
                    IconName::Terminal,
                    tr(locale, "Terminal", "终端"),
                    active,
                    palette,
                ))
                .test_support(),
        );
    }

    if overview.show_blackboard {
        let app_bb = app.clone();
        let owner_bb = owner.clone();
        let active = overview.blackboard_active;
        let count_badge =
            (overview.blackboard_count > 0).then(|| overview.blackboard_count.to_string());
        column = column.child(
            nav_row_shell("summary-overview-blackboard", active, palette)
                .on_click(move |_, _, cx| {
                    app_bb.update(cx, |state, cx| {
                        if state.store.active_thread_id.as_deref() != Some(owner_bb.as_str()) {
                            return;
                        }
                        if state.store.right_dock_open
                            && state.store.right_dock_tab == RightDockTab::Blackboard
                        {
                            state.store.right_dock_open = false;
                            state.store.blackboard_expanded = false;
                        } else {
                            state.store.summary_expand.narrow_overlay_expanded = false;
                            state.store.open_blackboard_panel();
                            state.refresh_local_blackboard(cx);
                        }
                        cx.notify();
                    });
                })
                .child(nav_row_leading(
                    IconName::Database,
                    tr(locale, "Blackboard", "共享黑板"),
                    active,
                    palette,
                ))
                .when_some(count_badge, |row, cnt| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_full()
                            .bg(palette.bg_row_hover)
                            .child(
                                inline_label(cnt, palette.fonts.micro, palette)
                                    .text_color(palette.text_muted),
                            ),
                    )
                })
                .test_support(),
        );
    }

    if overview.show_fact_cloud {
        let app_fc = app.clone();
        let owner_fc = owner.clone();
        let active = overview.fact_cloud_active;
        let count_badge =
            (overview.fact_cloud_count > 0).then(|| overview.fact_cloud_count.to_string());
        column = column.child(
            nav_row_shell("summary-overview-fact-cloud", active, palette)
                .on_click(move |_, _, cx| {
                    app_fc.update(cx, |state, cx| {
                        if state.store.active_thread_id.as_deref() != Some(owner_fc.as_str()) {
                            return;
                        }
                        if state.store.right_dock_open
                            && state.store.right_dock_tab == RightDockTab::FactCloud
                        {
                            state.store.right_dock_open = false;
                            state.store.fact_cloud_expanded = false;
                        } else {
                            state.store.summary_expand.narrow_overlay_expanded = false;
                            state.store.open_fact_cloud_dock();
                        }
                        cx.notify();
                    });
                })
                .child(nav_row_leading(
                    IconName::Globe,
                    tr(locale, "Fact Cloud", "事实云"),
                    active,
                    palette,
                ))
                .when_some(count_badge, |row, cnt| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.0))
                            .rounded_full()
                            .bg(palette.bg_row_hover)
                            .child(
                                inline_label(cnt, palette.fonts.micro, palette)
                                    .text_color(palette.text_muted),
                            ),
                    )
                })
                .test_support(),
        );
    }

    if overview.show_plugins {
        let app_plug = app.clone();
        let owner_plug = owner.clone();
        let backend = overview.backend;
        let pal = *palette;
        let count_badge = (overview.plugins_count > 0).then(|| overview.plugins_count.to_string());
        column = column.child(
            nav_row_shell("summary-overview-plugins", false, palette)
                .on_click(move |_, window, cx| {
                    if app_plug.read(cx).store.active_thread_id.as_deref()
                        != Some(owner_plug.as_str())
                    {
                        return;
                    }
                    if backend == AgentBackend::Native {
                        app_plug.update(cx, |state, cx| {
                            state.store.summary_expand.narrow_overlay_expanded = false;
                            state
                                .store
                                .open_modules_popup_for_session(owner_plug.clone());
                            cx.notify();
                        });
                    } else {
                        open_acp_plugins_dialog(
                            &app_plug,
                            owner_plug.clone(),
                            backend,
                            locale,
                            pal,
                            window,
                            cx,
                        );
                    }
                })
                .child(nav_row_leading(
                    IconName::Puzzle,
                    tr(locale, "Plugins", "插件"),
                    false,
                    palette,
                ))
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .when_some(count_badge, |row, cnt| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(palette.bg_row_hover)
                                    .child(
                                        inline_label(cnt, palette.fonts.micro, palette)
                                            .text_color(palette.text_muted),
                                    ),
                            )
                        })
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .size(palette.icon(12.5))
                                .text_color(palette.text_muted),
                        ),
                )
                .test_support(),
        );
    }

    if overview.research_report || overview.research_sources > 0 {
        let app_res = app.clone();
        let owner_res = owner.clone();
        let open_report = overview.research_report;
        let label = if open_report {
            tr(locale, "Research Report", "研究报告").to_owned()
        } else {
            match locale {
                Locale::ZhCn => format!("研究来源 · {}", overview.research_sources),
                Locale::EnUs => format!("Research · {}", overview.research_sources),
            }
        };
        column = column.child(
            nav_row_shell("summary-overview-research", false, palette)
                .on_click(move |_, _, cx| {
                    app_res.update(cx, |state, cx| {
                        if state.store.active_thread_id.as_deref() == Some(owner_res.as_str()) {
                            state.store.summary_expand.narrow_overlay_expanded = false;
                            let target_sub = if open_report {
                                crate::state::ResearchSubTab::Report
                            } else {
                                crate::state::ResearchSubTab::Sources
                            };
                            state.store.open_research_panel(Some(target_sub));
                            cx.notify();
                        }
                    });
                })
                .child(nav_row_leading(
                    IconName::BookOpen,
                    label,
                    false,
                    palette,
                ))
                .test_support(),
        );
    }

    Some(column.test_support().into_any_element())
}

fn nav_row_shell(
    id: &'static str,
    active: bool,
    palette: &DesktopPalette,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hover_bg = if active {
        palette.bg_row_active
    } else {
        palette.bg_row_hover
    };
    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_2()
        .min_h(palette.controls.default_h)
        .rounded(palette.controls.radius_md)
        .items_center()
        .justify_between()
        .gap_2()
        .when(active, |row| row.bg(palette.bg_row_active))
        .hover(move |s| s.bg(hover_bg))
}

fn nav_row_leading(
    icon: IconName,
    label: impl Into<gpui_kit::SharedString>,
    active: bool,
    palette: &DesktopPalette,
) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(
            Icon::new(icon)
                .size(palette.icon(14.0))
                .text_color(if active {
                    palette.text_primary
                } else {
                    palette.text_secondary
                }),
        )
        .child(
            inline_label(label, palette.fonts.xs, palette)
                .truncate()
                .font_weight(if active {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::MEDIUM
                })
                .text_color(palette.text_primary),
        )
}

fn show_files(state: &mut AppState) {
    state.store.summary_expand.narrow_overlay_expanded = false;
    state.store.right_dock_open = true;
    state.store.right_dock_tab = RightDockTab::Files;
    state.store.diff_review_expanded = false;
    state.store.blackboard_expanded = false;
    state.store.fact_cloud_expanded = false;
    state.store.research_expanded = false;
}

#[allow(clippy::too_many_arguments)]
fn activate_record(
    app: &Entity<AppState>,
    owner: &str,
    title: &str,
    dest: &Destination,
    scroll: &ScrollHandle,
    locale: Locale,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    if app.read(cx).store.active_thread_id.as_deref() != Some(owner) {
        return;
    }
    match dest {
        Destination::Subagent {
            call,
            turn_id,
            index,
            status,
            tool_title,
            target,
            summary,
            detail,
            duration_ms,
        } => {
            if app.update(cx, |s, cx| {
                let opened = s.store.open_child(turn_id, call);
                if opened {
                    cx.notify();
                }
                opened
            }) {
                return;
            }
            open_subagent_detail_dialog(
                app,
                owner.to_owned(),
                SubagentInspectInfo {
                    title: title.to_owned(),
                    tool_title: tool_title.clone(),
                    target: target.clone(),
                    summary: summary.clone(),
                    detail: detail.clone(),
                    status: *status,
                    duration_ms: *duration_ms,
                    turn_id: turn_id.clone(),
                    raw_index: *index,
                },
                scroll.clone(),
                locale,
                palette,
                window,
                cx,
            );
        }
        Destination::Schedule { id, run_id, .. } => {
            app.update(cx, |state, cx| {
                if state
                    .store
                    .open_observed_schedule_run(id, run_id.as_deref())
                {
                    state.store.summary_expand.narrow_overlay_expanded = false;
                    state.refresh_schedules_from_daemon(cx);
                    cx.notify();
                }
            });
        }
        Destination::BackgroundJob { info } => {
            open_background_job_dialog(
                app,
                owner.to_owned(),
                info.clone(),
                scroll.clone(),
                locale,
                palette,
                window,
                cx,
            );
        }
        Destination::File { path, workspace } => {
            app.update(cx, |state, cx| {
                let lower = path.to_ascii_lowercase();
                if lower.ends_with(".md")
                    && (lower.contains(".qioqio/research/") || lower.ends_with("report.md"))
                    && state.store.active_research_snapshot().has_report()
                {
                    state.store.summary_expand.narrow_overlay_expanded = false;
                    state
                        .store
                        .open_research_panel(Some(crate::state::ResearchSubTab::Report));
                    cx.notify();
                    return;
                }
                let scoped = if workspace.is_dir() {
                    workspace
                        .canonicalize()
                        .ok()
                        .zip(workspace.join(path).canonicalize().ok())
                        .is_some_and(|(root, target)| target.starts_with(&root) && target.is_file())
                } else {
                    true
                };
                if scoped {
                    show_files(state);
                    state.store.open_file_tree_preview(path);
                    cx.notify();
                }
            });
        }
        Destination::PlanCard { id, index } => {
            let visible_idx = {
                let timeline = app.read(cx).store.active_timeline();
                let found = timeline
                    .get(*index)
                    .filter(|it| it.id() == id)
                    .map(|_| *index)
                    .or_else(|| timeline.iter().position(|it| it.id() == id));
                found.and_then(|i| {
                    crate::ui::messages_timeline::visible_timeline_index(timeline, i)
                })
            };
            super::jump_to_turn_action(app, scroll, visible_idx, id, cx);
        }
        Destination::ResearchReport => {
            app.update(cx, |state, cx| {
                state.store.summary_expand.narrow_overlay_expanded = false;
                state
                    .store
                    .open_research_panel(Some(crate::state::ResearchSubTab::Report));
                cx.notify();
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_record_row(
    app: &Entity<AppState>,
    owner: &str,
    record: &OverviewRecord,
    kind: RecordKind,
    scroll: &ScrollHandle,
    in_dialog: bool,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let id = ElementId::Name(format!("summary-{}-{}", kind.id(), record.id).into());
    let dest = record.destination.clone();
    let title_owned = record.title.clone();
    let state = app.clone();
    let owner_owned = owner.to_owned();
    let scroll_owned = scroll.clone();
    let pal = *palette;

    let leading: AnyElement = match &record.destination {
        Destination::Subagent { status, .. } => {
            let dot_color = match status {
                ToolStatus::Running => palette.status_running,
                ToolStatus::Success => palette.success,
                ToolStatus::Failed => palette.danger,
                ToolStatus::Cancelled | ToolStatus::Unconfirmed => palette.text_muted,
            };
            h_flex()
                .flex_shrink_0()
                .w(px(14.0))
                .items_center()
                .justify_center()
                .child(div().size(px(6.5)).rounded_full().bg(dot_color))
                .into_any_element()
        }
        Destination::Schedule { running, .. } => Icon::new(IconName::Timer)
            .size(palette.icon(13.5))
            .text_color(if *running {
                palette.status_running
            } else {
                palette.text_muted
            })
            .into_any_element(),
        Destination::BackgroundJob { info } => Icon::new(IconName::Terminal)
            .size(palette.icon(13.5))
            .text_color(if info.alive {
                palette.status_running
            } else if info.exit_code.is_some_and(|c| c != 0) {
                palette.danger
            } else {
                palette.text_muted
            })
            .into_any_element(),
        Destination::File { path, .. } => {
            render_file_type_icon(path, palette.icon(13.5), palette).into_any_element()
        }
        Destination::PlanCard { .. } => Icon::new(IconName::FileText)
            .size(palette.icon(13.5))
            .text_color(palette.accent)
            .into_any_element(),
        Destination::ResearchReport => Icon::new(IconName::BookOpen)
            .size(palette.icon(13.5))
            .text_color(palette.accent)
            .into_any_element(),
    };

    let trailing_meta: Option<(String, gpui_kit::Hsla)> = match &record.destination {
        Destination::Subagent { status, .. } => match status {
            ToolStatus::Running => Some((
                tr(locale, "Running", "运行中").to_owned(),
                palette.status_running,
            )),
            ToolStatus::Failed => Some((
                status.label_for(locale).to_owned(),
                palette.danger,
            )),
            ToolStatus::Cancelled | ToolStatus::Unconfirmed => Some((
                status.label_for(locale).to_owned(),
                palette.text_muted,
            )),
            _ => None,
        },
        Destination::Schedule { running, .. } => Some((
            if *running {
                tr(locale, "Running", "运行中").to_owned()
            } else {
                tr(locale, "Queued", "排队中").to_owned()
            },
            if *running {
                palette.status_running
            } else {
                palette.text_muted
            },
        )),
        Destination::BackgroundJob { info } => {
            if info.alive {
                Some((
                    tr(locale, "Running", "运行中").to_owned(),
                    palette.status_running,
                ))
            } else {
                info.exit_code.map(|code| {
                    (
                        format!("exit {code}"),
                        if code == 0 {
                            palette.text_muted
                        } else {
                            palette.danger
                        },
                    )
                })
            }
        }
        Destination::File { path, .. } if in_dialog && path != &record.title => {
            Some((path.clone(), palette.text_muted))
        }
        _ => None,
    };

    let tooltip_text = match &record.destination {
        Destination::File { path, .. } => Some(path.clone()),
        Destination::BackgroundJob { info } => Some(info.command.clone()),
        Destination::Subagent { status, .. } => {
            Some(format!("{} · {}", record.title, status.label_for(locale)))
        }
        _ => record.subtitle.clone(),
    };

    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded_md()
        .items_center()
        .justify_between()
        .gap_2()
        .hover(|s| s.bg(palette.bg_row_hover))
        .when_some(tooltip_text, |row, tip| {
            row.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .on_click(move |_, window, cx| {
            if in_dialog {
                window.close_dialog(cx);
            }
            activate_record(
                &state,
                &owner_owned,
                &title_owned,
                &dest,
                &scroll_owned,
                locale,
                pal,
                window,
                cx,
            );
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(leading)
                .child(
                    inline_label(record.title.clone(), palette.fonts.xs, palette)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(palette.text_primary),
                ),
        )
        .when_some(trailing_meta, |row, (meta, color)| {
            row.child(
                inline_label(meta, palette.fonts.micro, palette)
                    .flex_shrink_0()
                    .max_w(px(120.0))
                    .truncate()
                    .text_color(color),
            )
        })
        .test_support()
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_records(
    app: &Entity<AppState>,
    owner: &str,
    scroll: &ScrollHandle,
    records: Vec<OverviewRecord>,
    kind: RecordKind,
    preview_limit: usize,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let count = records.len();
    let preview_len = preview_limit.max(1).min(count);
    let title = kind.label(locale);
    let id = kind.id();
    let mut group = v_flex()
        .id(ElementId::Name(format!("summary-sec-{id}").into()))
        .w_full()
        .min_w_0()
        .gap_0p5()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .px_1p5()
                .pb_0p5()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(kind.icon())
                        .size(palette.icon(12.5))
                        .text_color(palette.text_muted),
                )
                .child(
                    inline_label(title, palette.fonts.micro, palette)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_secondary),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_full()
                        .bg(palette.bg_row_hover)
                        .child(
                            inline_label(count.to_string(), palette.fonts.micro, palette)
                                .text_color(palette.text_muted),
                        ),
                ),
        )
        .children(records.iter().take(preview_len).map(|record| {
            render_record_row(app, owner, record, kind, scroll, false, locale, palette)
        }));

    if count > preview_len {
        let app = app.clone();
        let owner = owner.to_owned();
        let records = Rc::new(records);
        let pal = *palette;
        let scroll = scroll.clone();
        group = group.child(
            h_flex()
                .id(ElementId::Name(format!("summary-{id}-all").into()))
                .cursor_pointer()
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .items_center()
                .hover(|s| s.bg(palette.bg_row_hover))
                .on_click(move |_, window, cx| {
                    if app.read(cx).store.active_thread_id.as_deref() != Some(owner.as_str()) {
                        return;
                    }
                    open_records_see_all_dialog(
                        &app,
                        owner.clone(),
                        title,
                        kind,
                        Rc::clone(&records),
                        scroll.clone(),
                        locale,
                        pal,
                        window,
                        cx,
                    );
                })
                .child(
                    inline_label(
                        tr(locale, "See all", "查看全部"),
                        palette.fonts.micro,
                        palette,
                    )
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.text_muted),
                )
                .test_support(),
        );
    }

    group.test_support().into_any_element()
}

