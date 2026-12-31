//! In-session lightweight dialogs for the Overview summary panel:
//! - ACP session Skills / MCP / Extensions inspector (with direct link to Settings -> Extensions)
//! - Non-native / ACP Subagent detail inspector (task, output, duration, jump to timeline)
//! - Live & historical Background Task inspector (captured output, refresh, stop/kill)

use std::rc::Rc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::dialog::DialogEntrance;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle,
    Styled as _, Window, div, px,
};

use crate::domain::ToolStatus;
use crate::i18n::{Locale, tr};
use crate::infra::service::AgentBackend;
use crate::state::{AppState, PrimaryMode, SettingsTab};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, QuietCopyButton, action_button, bubble_divider, inline_label,
};

use super::overview::{OverviewRecord, RecordKind, render_record_row};

#[derive(Clone)]
pub(super) struct SubagentInspectInfo {
    pub title: String,
    pub tool_title: String,
    pub target: String,
    pub summary: String,
    pub detail: String,
    pub status: ToolStatus,
    pub duration_ms: u64,
    pub turn_id: String,
    pub raw_index: usize,
}

#[derive(Clone)]
pub(super) struct BackgroundInspectInfo {
    pub job_id: String,
    pub command: String,
    pub alive: bool,
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub fallback_output: String,
    pub is_live_mux: bool,
    pub turn_id: Option<String>,
    pub raw_index: Option<usize>,
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lightweight in-session dialog displaying active/injected Skills, MCP servers, and ACP config
/// options without navigating away from the conversation, with a shortcut to Settings -> Extensions.
pub(super) fn open_acp_plugins_dialog(
    app: &Entity<AppState>,
    owner: String,
    backend: AgentBackend,
    locale: Locale,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let title = match locale {
        Locale::ZhCn => format!("{} · 插件", backend.display_name()),
        Locale::EnUs => format!("{} · Plugins", backend.display_name()),
    };
    window.open_dialog(cx, move |dialog, window, cx| {
        let store = &app.read(cx).store;
        let local_skills = store.local_skills.clone();
        let mcps = store
            .live_capabilities
            .as_ref()
            .map(|c| c.mcp_servers.clone())
            .unwrap_or_default();
        let acp_opts = store
            .acp_config_options
            .get(&backend)
            .cloned()
            .unwrap_or_default();
        let st_settings = app.clone();
        let st_refresh = app.clone();
        let owner_for_check = owner.clone();
        let max_h = (window.viewport_size().height - px(220.0)).max(px(180.0));

        dialog
            .title(title.clone())
            .centered()
            .entrance(DialogEntrance::None)
            .child(
                v_flex()
                    .id("summary-acp-plugins-dialog")
                    .w(px(460.0))
                    .max_w_full()
                    .gap_3()
                    .test_support()
                    .child(
                        v_flex()
                            .id("summary-acp-plugins-scroll")
                            .max_h(max_h)
                            .gap_3()
                            .overflow_y_scrollbar()
                            // Skills section
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(section_title_with_count(
                                        LucideIcon::BookOpen,
                                        tr(locale, "Skills (SKILL.md)", "Skill（SKILL.md）"),
                                        local_skills.len(),
                                        &palette,
                                    ))
                                    .when(local_skills.is_empty(), |col| {
                                        col.child(empty_hint(
                                            tr(
                                                locale,
                                                "No local skills discovered for this workspace.",
                                                "当前工作区未发现本地 Skill。",
                                            ),
                                            &palette,
                                        ))
                                    })
                                    .children(local_skills.iter().take(20).map(|sk| {
                                        v_flex()
                                            .w_full()
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .gap_0p5()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        inline_label(
                                                            format!("${}", sk.name),
                                                            palette.fonts.xs,
                                                            &palette,
                                                        )
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_primary),
                                                    )
                                                    .child(
                                                        inline_label(
                                                            sk.source_label.clone(),
                                                            palette.fonts.micro,
                                                            &palette,
                                                        )
                                                        .text_color(palette.text_muted),
                                                    ),
                                            )
                                            .when(!sk.description.trim().is_empty(), |card| {
                                                card.child(
                                                    div()
                                                        .text_size(palette.fonts.micro)
                                                        .text_color(palette.text_secondary)
                                                        .truncate()
                                                        .child(sk.description.clone()),
                                                )
                                            })
                                    })),
                            )
                            // MCP Servers section
                            .child(bubble_divider(&palette))
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .child(section_title_with_count(
                                        LucideIcon::Puzzle,
                                        tr(locale, "MCP servers", "MCP 服务器"),
                                        mcps.len(),
                                        &palette,
                                    ))
                                    .when(mcps.is_empty(), |col| {
                                        col.child(empty_hint(
                                            tr(
                                                locale,
                                                "No MCP servers configured via qioqiod.",
                                                "尚未通过 qioqiod 配置 MCP 服务器。",
                                            ),
                                            &palette,
                                        ))
                                    })
                                    .children(mcps.iter().take(20).map(|mcp| {
                                        let label = if mcp.name.trim().is_empty() {
                                            mcp.id.clone()
                                        } else {
                                            mcp.name.clone()
                                        };
                                        let status_color = if mcp.config_enabled {
                                            palette.success
                                        } else {
                                            palette.text_muted
                                        };
                                        h_flex()
                                            .w_full()
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded_md()
                                            .bg(palette.bg_surface)
                                            .border_1()
                                            .border_color(palette.border_subtle)
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .size(px(6.0))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(status_color),
                                                    )
                                                    .child(
                                                        inline_label(label, palette.fonts.xs, &palette)
                                                            .truncate()
                                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                            .text_color(palette.text_primary),
                                                    ),
                                            )
                                            .child(
                                                inline_label(
                                                    if !mcp.connection_status.trim().is_empty() {
                                                        mcp.connection_status.clone()
                                                    } else if mcp.config_enabled {
                                                        tr(locale, "Enabled", "已启用").to_owned()
                                                    } else {
                                                        tr(locale, "Disabled", "已停用").to_owned()
                                                    },
                                                    palette.fonts.micro,
                                                    &palette,
                                                )
                                                .text_color(palette.text_muted),
                                            )
                                    })),
                            )
                            // Optional ACP Runtime Options
                            .when(!acp_opts.is_empty(), |col| {
                                col.child(bubble_divider(&palette)).child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(section_title_with_count(
                                            LucideIcon::SlidersHorizontal,
                                            tr(locale, "ACP session capabilities", "ACP 对话能力"),
                                            acp_opts.len(),
                                            &palette,
                                        ))
                                        .children(acp_opts.iter().take(10).map(|opt| {
                                            h_flex()
                                                .w_full()
                                                .px_2p5()
                                                .py_1()
                                                .rounded_md()
                                                .bg(palette.bg_surface)
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    inline_label(
                                                        opt.name.clone(),
                                                        palette.fonts.xs,
                                                        &palette,
                                                    )
                                                    .text_color(palette.text_secondary),
                                                )
                                                .when_some(opt.current_value.clone(), |row, val| {
                                                    row.child(
                                                        inline_label(
                                                            val,
                                                            palette.fonts.micro,
                                                            &palette,
                                                        )
                                                        .font_family(palette.mono_font_family)
                                                        .text_color(palette.text_primary),
                                                    )
                                                })
                                        })),
                                )
                            }),
                    )
                    .child(bubble_divider(&palette))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                action_button(
                                    "summary-acp-plugins-rescan",
                                    tr(locale, "Refresh", "刷新"),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .icon(Icon::new(LucideIcon::RefreshCw))
                                .on_click(move |_, _, cx| {
                                    st_refresh.update(cx, |s, cx| {
                                        if s.store.active_thread_id.as_deref()
                                            == Some(owner_for_check.as_str())
                                        {
                                            s.store.refresh_local_skills();
                                            if s.store.http_client.gateway_config().is_some() {
                                                s.refresh_gateway_integrations(cx);
                                            }
                                            cx.notify();
                                        }
                                    });
                                }),
                            )
                            .child({
                                let st_mcp = st_settings.clone();
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        action_button(
                                            "summary-acp-plugins-open-settings",
                                            tr(locale, "Skill settings →", "Skill 设置 →"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            &palette,
                                        )
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            st_settings.update(cx, |s, cx| {
                                                s.store.summary_expand.narrow_overlay_expanded =
                                                    false;
                                                s.store.primary_mode = PrimaryMode::Settings;
                                                s.store.settings_tab = SettingsTab::Skills;
                                                s.store.refresh_local_skills();
                                                if s.store.http_client.gateway_config().is_some() {
                                                    s.refresh_gateway_integrations(cx);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .child(
                                        action_button(
                                            "summary-acp-plugins-open-mcp",
                                            tr(locale, "MCP settings →", "MCP 设置 →"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            &palette,
                                        )
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            st_mcp.update(cx, |s, cx| {
                                                s.store.summary_expand.narrow_overlay_expanded =
                                                    false;
                                                s.store.primary_mode = PrimaryMode::Settings;
                                                s.store.settings_tab = SettingsTab::Mcp;
                                                if s.store.http_client.gateway_config().is_some() {
                                                    s.refresh_gateway_integrations(cx);
                                                }
                                                cx.notify();
                                            });
                                        }),
                                    )
                            }),
                    ),
            )
    });
}

/// Lightweight inspector modal for ACP / non-interactive subagent delegations.
#[allow(clippy::too_many_arguments)]
pub(super) fn open_subagent_detail_dialog(
    app: &Entity<AppState>,
    owner: String,
    info: SubagentInspectInfo,
    scroll: ScrollHandle,
    locale: Locale,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let status_color = match info.status {
        ToolStatus::Running => palette.status_running,
        ToolStatus::Success => palette.success,
        ToolStatus::Failed => palette.danger,
        ToolStatus::Cancelled | ToolStatus::Unconfirmed => palette.text_muted,
    };
    let status_label = info.status.label_for(locale).to_owned();
    let duration_label = (info.duration_ms > 0).then(|| format_duration_ms(info.duration_ms));
    let output_body = if !info.detail.trim().is_empty() {
        info.detail.clone()
    } else if !info.summary.trim().is_empty() {
        info.summary.clone()
    } else {
        tr(
            locale,
            "No captured output yet.",
            "暂无输出摘要。",
        )
        .to_owned()
    };

    window.open_dialog(cx, move |dialog, window, _| {
        let st_jump = app.clone();
        let owner_jump = owner.clone();
        let turn_id = info.turn_id.clone();
        let raw_idx = info.raw_index;
        let scroll_jump = scroll.clone();
        let max_h = (window.viewport_size().height - px(260.0)).max(px(140.0));

        dialog
            .title(info.title.clone())
            .centered()
            .entrance(DialogEntrance::None)
            .child(
                v_flex()
                    .id("summary-subagent-detail-dialog")
                    .w(px(500.0))
                    .max_w_full()
                    .gap_2p5()
                    .test_support()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().size(px(7.0)).rounded_full().bg(status_color))
                                    .child(
                                        inline_label(
                                            status_label.clone(),
                                            palette.fonts.xs,
                                            &palette,
                                        )
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary),
                                    )
                                    .when(!info.tool_title.trim().is_empty(), |row| {
                                        row.child(
                                            inline_label(
                                                format!("· {}", info.tool_title),
                                                palette.fonts.micro,
                                                &palette,
                                            )
                                            .font_family(palette.mono_font_family)
                                            .text_color(palette.text_muted),
                                        )
                                    }),
                            )
                            .when_some(duration_label.clone(), |row, dur| {
                                row.child(
                                    inline_label(dur, palette.fonts.micro, &palette)
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted),
                                )
                            }),
                    )
                    .when(!info.target.trim().is_empty(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_secondary)
                                .child(info.target.clone()),
                        )
                    })
                    .child(
                        v_flex()
                            .id("summary-subagent-detail-scroll")
                            .w_full()
                            .max_h(max_h)
                            .p_2p5()
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .w_full()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_primary)
                                    .child(output_body.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                QuietCopyButton::new(
                                    "summary-subagent-copy-output",
                                    tr(locale, "Copy output", "复制输出"),
                                    output_body.clone(),
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .with_scope(&info.turn_id),
                            )
                            .child(
                                action_button(
                                    "summary-subagent-jump-timeline",
                                    tr(locale, "Jump to timeline", "定位到时间线"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    &palette,
                                )
                                .icon(Icon::new(LucideIcon::ArrowUpRight))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    if st_jump.read(cx).store.active_thread_id.as_deref()
                                        != Some(owner_jump.as_str())
                                    {
                                        return;
                                    }
                                    let visible_idx = {
                                        let timeline = st_jump.read(cx).store.active_timeline();
                                        let found = timeline
                                            .get(raw_idx)
                                            .filter(|it| it.id() == turn_id)
                                            .map(|_| raw_idx)
                                            .or_else(|| {
                                                timeline.iter().position(|it| it.id() == turn_id)
                                            });
                                        found.and_then(|idx| {
                                            crate::ui::messages_timeline::visible_timeline_index(
                                                timeline, idx,
                                            )
                                        })
                                    };
                                    super::jump_to_turn_action(
                                        &st_jump,
                                        &scroll_jump,
                                        visible_idx,
                                        &turn_id,
                                        cx,
                                    );
                                }),
                            ),
                    ),
            )
    });
}

/// Live & historical Background Task inspector dialog: displays captured output logs, command,
/// status, elapsed time, plus one-click Refresh and Stop (Kill) for live managed jobs.
#[allow(clippy::too_many_arguments)]
pub(super) fn open_background_job_dialog(
    app: &Entity<AppState>,
    owner: String,
    info: BackgroundInspectInfo,
    scroll: ScrollHandle,
    locale: Locale,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    if info.is_live_mux {
        let job_id = info.job_id.clone();
        let owner_init = owner.clone();
        app.update(cx, |state, cx| {
            if state
                .store
                .request_inspect_background_job(&owner_init, &job_id, Some(200))
            {
                cx.notify();
            }
        });
    }

    let app = app.clone();
    let dialog_title = format!("{} · {}", tr(locale, "Background task", "后台任务"), info.job_id);
    window.open_dialog(cx, move |dialog, window, cx| {
        let store = &app.read(cx).store;
        let live_job = store
            .local_background_jobs
            .get(&owner)
            .and_then(|jobs| jobs.iter().find(|j| j.id == info.job_id));
        let cached = store.background_job_output(&owner, &info.job_id);
        let can_control = info.is_live_mux && store.can_control_background_job(&owner);

        let alive = live_job
            .map(|j| j.alive)
            .or_else(|| cached.map(|c| c.alive))
            .unwrap_or(info.alive);
        let exit_code = live_job.and_then(|j| j.exit_code).or(info.exit_code);
        let loading = cached.is_some_and(|c| c.loading);
        let err_msg = cached.and_then(|c| c.error.clone());
        let output_text = cached
            .map(|c| c.output.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if !info.fallback_output.trim().is_empty() {
                    info.fallback_output.clone()
                } else if loading {
                    tr(locale, "Loading live output...", "正在获取最新输出…").to_owned()
                } else {
                    tr(locale, "No output captured yet.", "暂无捕获输出。").to_owned()
                }
            });

        let elapsed_label = if info.created_at_ms > 0 {
            let end_ms = if alive {
                now_epoch_ms()
            } else {
                live_job
                    .and_then(|j| j.finished_at_ms)
                    .or(info.finished_at_ms)
                    .unwrap_or_else(now_epoch_ms)
            };
            Some(format_duration_ms(end_ms.saturating_sub(info.created_at_ms)))
        } else {
            None
        };

        let (status_color, status_text) = if alive {
            (
                palette.status_running,
                tr(locale, "Running", "运行中").to_owned(),
            )
        } else if let Some(code) = exit_code {
            let color = if code == 0 {
                palette.success
            } else {
                palette.danger
            };
            (
                color,
                match locale {
                    Locale::ZhCn => format!("已结束 (exit {code})"),
                    Locale::EnUs => format!("Exited ({code})"),
                },
            )
        } else {
            (
                palette.text_muted,
                tr(locale, "Stopped", "已停止").to_owned(),
            )
        };

        let st_refresh = app.clone();
        let st_kill = app.clone();
        let st_jump = app.clone();
        let owner_refresh = owner.clone();
        let owner_kill = owner.clone();
        let owner_jump = owner.clone();
        let job_id_refresh = info.job_id.clone();
        let job_id_kill = info.job_id.clone();
        let turn_jump = info.turn_id.clone();
        let raw_idx = info.raw_index;
        let scroll_jump = scroll.clone();
        let max_h = (window.viewport_size().height - px(280.0)).max(px(160.0));

        dialog
            .title(dialog_title.clone())
            .centered()
            .entrance(DialogEntrance::None)
            .child(
                v_flex()
                    .id("summary-bg-job-dialog")
                    .w(px(540.0))
                    .max_w_full()
                    .gap_2p5()
                    .test_support()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().size(px(7.0)).rounded_full().bg(status_color))
                                    .child(
                                        inline_label(status_text, palette.fonts.xs, &palette)
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary),
                                    ),
                            )
                            .when_some(elapsed_label, |row, elapsed| {
                                row.child(
                                    inline_label(elapsed, palette.fonts.micro, &palette)
                                        .font_family(palette.mono_font_family)
                                        .text_color(palette.text_muted),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px_2p5()
                            .py_1p5()
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(info.command.clone()),
                    )
                    .when_some(err_msg, |col, err| {
                        col.child(
                            div()
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .bg(palette.danger.opacity(0.10))
                                .text_size(palette.fonts.xs)
                                .text_color(palette.danger)
                                .child(err),
                        )
                    })
                    .child(
                        v_flex()
                            .id("summary-bg-job-output-scroll")
                            .w_full()
                            .max_h(max_h)
                            .p_2p5()
                            .rounded_md()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .w_full()
                                    .font_family(palette.mono_font_family)
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_primary)
                                    .child(output_text.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        QuietCopyButton::new(
                                            "summary-bg-job-copy-output",
                                            tr(locale, "Copy log", "复制日志"),
                                            output_text,
                                            ControlTone::Ghost,
                                            ControlSize::Compact,
                                            &palette,
                                        )
                                        .with_scope(&info.job_id),
                                    )
                                    .when(can_control, |row| {
                                        row.child(
                                            action_button(
                                                "summary-bg-job-refresh",
                                                tr(locale, "Refresh log", "刷新日志"),
                                                ControlTone::Secondary,
                                                ControlSize::Compact,
                                                &palette,
                                            )
                                            .icon(Icon::new(LucideIcon::RefreshCw))
                                            .on_click(move |_, _, cx| {
                                                st_refresh.update(cx, |s, cx| {
                                                    if s.store.request_inspect_background_job(
                                                        &owner_refresh,
                                                        &job_id_refresh,
                                                        Some(200),
                                                    ) {
                                                        cx.notify();
                                                    }
                                                });
                                            }),
                                        )
                                    })
                                    .when_some(turn_jump.zip(raw_idx), |row, (tid, idx)| {
                                        row.child(
                                            action_button(
                                                "summary-bg-job-jump",
                                                tr(locale, "Jump to timeline", "定位到时间线"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                &palette,
                                            )
                                            .icon(Icon::new(LucideIcon::ArrowUpRight))
                                            .on_click(move |_, window, cx| {
                                                window.close_dialog(cx);
                                                if st_jump.read(cx).store.active_thread_id.as_deref()
                                                    != Some(owner_jump.as_str())
                                                {
                                                    return;
                                                }
                                                let visible_idx = {
                                                    let timeline =
                                                        st_jump.read(cx).store.active_timeline();
                                                    let found = timeline
                                                        .get(idx)
                                                        .filter(|it| it.id() == tid)
                                                        .map(|_| idx)
                                                        .or_else(|| {
                                                            timeline
                                                                .iter()
                                                                .position(|it| it.id() == tid)
                                                        });
                                                    found.and_then(|i| {
                                                        crate::ui::messages_timeline::visible_timeline_index(
                                                            timeline, i,
                                                        )
                                                    })
                                                };
                                                super::jump_to_turn_action(
                                                    &st_jump,
                                                    &scroll_jump,
                                                    visible_idx,
                                                    &tid,
                                                    cx,
                                                );
                                            }),
                                        )
                                    }),
                            )
                            .when(can_control && alive, |row| {
                                row.child(
                                    action_button(
                                        "summary-bg-job-kill",
                                        tr(locale, "Stop task", "停止任务"),
                                        ControlTone::Danger,
                                        ControlSize::Compact,
                                        &palette,
                                    )
                                    .icon(Icon::new(LucideIcon::Square))
                                    .on_click(move |_, _, cx| {
                                        st_kill.update(cx, |s, cx| {
                                            if s.store
                                                .request_kill_background_job(&owner_kill, &job_id_kill)
                                            {
                                                cx.notify();
                                            }
                                        });
                                    }),
                                )
                            }),
                    ),
            )
    });
}

/// Opens the scrollable `See all` dialog for Subagents / Background Tasks / Artifacts.
#[allow(clippy::too_many_arguments)]
pub(super) fn open_records_see_all_dialog(
    app: &Entity<AppState>,
    owner: String,
    title: &'static str,
    kind: RecordKind,
    records: Rc<Vec<OverviewRecord>>,
    scroll: ScrollHandle,
    locale: Locale,
    palette: DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let app = app.clone();
    let count = records.len();
    let id = kind.id();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .title(format!("{title} · {count}"))
            .centered()
            .entrance(DialogEntrance::None)
            .child(
                v_flex()
                    .id(ElementId::Name(format!("summary-{id}-list").into()))
                    .w(px(440.0))
                    .max_w_full()
                    .test_support()
                    .child(
                        v_flex()
                            .id(ElementId::Name(format!("summary-{id}-scroll").into()))
                            .max_h(
                                (window.viewport_size().height - px(180.0)).max(px(140.0)),
                            )
                            .gap_1()
                            .overflow_y_scrollbar()
                            .children(records.iter().map(|record| {
                                render_record_row(
                                    &app, &owner, record, kind, &scroll, true, locale, &palette,
                                )
                            })),
                    ),
            )
    });
}

fn section_title_with_count(
    icon: LucideIcon,
    title: &'static str,
    count: usize,
    palette: &DesktopPalette,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_1p5()
        .child(
            Icon::new(icon)
                .size(palette.icon(13.0))
                .text_color(palette.text_muted),
        )
        .child(
            inline_label(title, palette.fonts.xs, palette)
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
        )
}

fn empty_hint(text: &'static str, palette: &DesktopPalette) -> impl IntoElement {
    div()
        .px_2()
        .py_1()
        .text_size(palette.fonts.xs)
        .text_color(palette.text_muted)
        .child(text)
}
