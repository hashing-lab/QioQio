//! Codex 风格消息区悬浮摘要面板（三态：`Expanded` 卡片 / `Pill` 紧凑胶囊 / `Hidden` 隐藏）。
//!
//! 特性：
//! - 空白新对话不渲染任何卡片或胶囊；
//! - 无滚动条设计：无数据的分区自动隐藏不占位；条目较多时自动按视口预算折叠并提供平滑展开/收起；
//! - 自适应布局：宽屏（`>= 860px` 且未挤占右侧栏）时与时间线右侧让位平滑联动，彻底避免遮挡右对齐用户气泡；
//!   窄屏或右侧栏打开时自动折叠为紧凑胶囊，点击胶囊可临时浮层展开；
//! - 全链路基于 `gpui-kit` 原生样式与 `palette.fonts.*` / `palette.controls.*`，零硬编码字号。

use chrono::Utc;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    PlanStatus, SummaryPanelMode, SummarySectionVisibility, ThreadSummarySnapshot, TimelineItem,
    format_countdown_label,
};
use crate::i18n::{Locale, tr};
use crate::state::{AppState, SummaryQuickAddTarget, SummarySectionKind};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, ContextMenuTone, open_context_menu};
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, bubble_divider, style_workspace_floating_panel,
};
use crate::ui::motion::{self, SessionDotKind};

mod live_views;
mod mission_queue;
mod mission_queue_rows;
pub(crate) mod outline;
mod overview;
mod overview_modals;
mod overview_rows;
mod scenario_row;
mod sections;
mod todo_section;
use live_views::render_live_views_section;
pub use outline::{HeadingBoundsMap, HeadingBoundsStore, ReplyOutline};
pub(crate) use outline::{
    compute_active_outline_index, extract_latest_reply_outline_from_refs, outline_heading_anchor_key,
};
use scenario_row::{render_pill_scenario_chip, render_scenario_row};
use sections::*;
use todo_section::render_todos_section;

/// 摘要面板展开卡片宽度（`296px`，贴近 Codex 悬浮摘要卡比例）。
pub const SUMMARY_CARD_WIDTH_PX: f32 = 296.0;
/// 宽屏自动让位右内边距（`20px` 右偏移 + `296px` 卡片 + `16px` 视觉呼吸缝隙）。
pub const SUMMARY_GUTTER_EXPANDED_PX: f32 = 332.0;
/// 默认时间线右内边距（`24px` = `pr_6()`）。
pub const SUMMARY_GUTTER_COMPACT_PX: f32 = 24.0;
/// 宽屏自适应让位阈值（低于此宽度自动折叠为紧凑胶囊，保证消息区阅读舒适度）。
pub const SUMMARY_WIDE_MIN_CHAT_WIDTH_PX: f32 = 860.0;
/// 右侧栏打开时要求更充裕的聊天气泡宽度阈值。
pub const SUMMARY_DOCK_OPEN_MIN_CHAT_WIDTH_PX: f32 = 920.0;

/// 摘要面板当前的有效渲染决策（同时驱动悬浮层与时间线自适应让位动画）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummaryLayoutDecision {
    pub effective_mode: SummaryPanelMode,
    /// 为 `true` 时表示时间线右侧需要预留 `SUMMARY_GUTTER_EXPANDED_PX` 避免遮挡右对齐用户气泡。
    pub reserve_right_gutter: bool,
    /// 为 `true` 时表示处于窄屏自动折叠状态。
    pub is_narrow_auto_pill: bool,
}

/// 纯函数计算摘要面板的自适应布局决策（供 `messages_timeline` 与单元测试共同复用）。
#[must_use]
pub fn compute_summary_layout(
    configured: SummaryPanelMode,
    available_chat_w: f32,
    right_dock_open: bool,
    narrow_overlay_expanded: bool,
) -> SummaryLayoutDecision {
    let wide_enough = if right_dock_open {
        available_chat_w >= SUMMARY_DOCK_OPEN_MIN_CHAT_WIDTH_PX
    } else {
        available_chat_w >= SUMMARY_WIDE_MIN_CHAT_WIDTH_PX
    };
    match configured {
        SummaryPanelMode::Hidden => SummaryLayoutDecision {
            effective_mode: SummaryPanelMode::Hidden,
            reserve_right_gutter: false,
            is_narrow_auto_pill: false,
        },
        SummaryPanelMode::Pill => SummaryLayoutDecision {
            effective_mode: SummaryPanelMode::Pill,
            reserve_right_gutter: false,
            is_narrow_auto_pill: false,
        },
        SummaryPanelMode::Expanded => {
            if wide_enough {
                SummaryLayoutDecision {
                    effective_mode: SummaryPanelMode::Expanded,
                    reserve_right_gutter: true,
                    is_narrow_auto_pill: false,
                }
            } else if narrow_overlay_expanded {
                SummaryLayoutDecision {
                    effective_mode: SummaryPanelMode::Expanded,
                    reserve_right_gutter: false,
                    is_narrow_auto_pill: false,
                }
            } else {
                SummaryLayoutDecision {
                    effective_mode: SummaryPanelMode::Pill,
                    reserve_right_gutter: false,
                    is_narrow_auto_pill: true,
                }
            }
        }
    }
}

/// 基于当前窗口高度与实际可见分区数，动态计算各分区的折叠预览条目上限与展开上限（杜绝滚动与裁剪）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SummaryRowBudget {
    /// 折叠态每个多行分区默认展示的条目数（1 或 2）。
    pub preview_limit: usize,
    /// 单分区展开态允许展示的最大条目数（随视口高度自适应，永不撑破消息区）。
    pub expanded_limit: usize,
}

pub(super) fn compute_row_budget(viewport_h: f32, active_list_sections: usize) -> SummaryRowBudget {
    let avail_chat_h = (viewport_h - 300.0).max(220.0);
    let preview_limit = if avail_chat_h < 420.0 && active_list_sections >= 2 {
        1
    } else {
        2
    };
    let reserved_other = 120.0 + (active_list_sections.saturating_sub(1) as f32) * 86.0;
    let remaining = (avail_chat_h - reserved_other).max(110.0);
    let expanded_limit = ((remaining / 30.0).floor() as usize).clamp(3, 8);
    SummaryRowBudget {
        preview_limit,
        expanded_limit,
    }
}

fn reveal_summary_for_quick_add(store: &mut crate::state::DesktopStore, window: &Window) {
    store.set_summary_panel_mode(SummaryPanelMode::Expanded);
    if crate::ui::messages_timeline::compute_chat_column_gutters(store, window)
        .summary_layout
        .is_narrow_auto_pill
    {
        store.summary_expand.narrow_overlay_expanded = true;
        store.summary_anim_generation = store.summary_anim_generation.wrapping_add(1);
    }
}

/// 构造摘要面板统一 `...` / 右键菜单（三态切换 + 快捷新增条目 + 5 大模块显隐勾选 + 刷新）。
pub fn build_summary_context_menu(
    app_state: &Entity<AppState>,
    configured_mode: SummaryPanelMode,
    sections: SummarySectionVisibility,
    locale: Locale,
) -> ContextMenuBuilder {
    let st_exp = app_state.clone();
    let st_pill = app_state.clone();
    let st_hide = app_state.clone();
    let st_diff = app_state.clone();
    let st_task = app_state.clone();
    let st_mission = app_state.clone();
    let st_sub = app_state.clone();
    let st_bg = app_state.clone();
    let st_live_views = app_state.clone();
    let st_art = app_state.clone();
    let st_sched = app_state.clone();
    let st_next = app_state.clone();
    let st_ms = app_state.clone();
    let st_outline = app_state.clone();
    let st_add_task = app_state.clone();
    let st_add_ms = app_state.clone();
    let st_add_live_view = app_state.clone();
    let st_manage = app_state.clone();
    let st_ref = app_state.clone();

    ContextMenuBuilder::new("summary-panel-menu")
        .header(tr(locale, "Summary panel", "摘要面板"))
        .item_full(
            "sum-menu-expanded",
            SummaryPanelMode::Expanded.label_for(locale),
            Some(LucideIcon::ListTodo),
            None,
            ContextMenuTone::Default,
            false,
            configured_mode == SummaryPanelMode::Expanded,
            move |_, cx| {
                st_exp.update(cx, |s, cx| {
                    s.store.set_summary_panel_mode(SummaryPanelMode::Expanded);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-menu-pill",
            SummaryPanelMode::Pill.label_for(locale),
            Some(LucideIcon::ChevronsDownUp),
            None,
            ContextMenuTone::Default,
            false,
            configured_mode == SummaryPanelMode::Pill,
            move |_, cx| {
                st_pill.update(cx, |s, cx| {
                    s.store.set_summary_panel_mode(SummaryPanelMode::Pill);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-menu-hidden",
            SummaryPanelMode::Hidden.label_for(locale),
            Some(LucideIcon::X),
            None,
            ContextMenuTone::Default,
            false,
            configured_mode == SummaryPanelMode::Hidden,
            move |_, cx| {
                st_hide.update(cx, |s, cx| {
                    s.store.set_summary_panel_mode(SummaryPanelMode::Hidden);
                    cx.notify();
                });
            },
        )
        .separator()
        .header(tr(locale, "Quick add", "快速添加"))
        .item(
            "sum-menu-add-task",
            tr(locale, "Add todo…", "新增待办…"),
            Some(LucideIcon::Plus),
            move |window, cx| {
                st_add_task.update(cx, |s, cx| {
                    s.store.config.summary_sections.next_steps = true;
                    reveal_summary_for_quick_add(&mut s.store, window);
                    s.store.summary_expand.next_steps_collapsed = false;
                    s.store.summary_expand.quick_add_target = Some(SummaryQuickAddTarget::Task);
                    cx.notify();
                });
            },
        )
        .item(
            "sum-menu-add-milestone",
            tr(locale, "Add milestone…", "新增里程碑…"),
            Some(LucideIcon::Milestone),
            move |window, cx| {
                st_add_ms.update(cx, |s, cx| {
                    s.store.config.summary_sections.milestones = true;
                    reveal_summary_for_quick_add(&mut s.store, window);
                    s.store.summary_expand.milestones_collapsed = false;
                    s.store.summary_expand.quick_add_target =
                        Some(SummaryQuickAddTarget::Milestone);
                    cx.notify();
                });
            },
        )
        .item(
            "sum-menu-add-live-view",
            tr(locale, "Add live view…", "新增实时视图…"),
            Some(LucideIcon::Globe),
            move |window, cx| {
                st_add_live_view.update(cx, |s, cx| {
                    s.store.config.summary_sections.live_views = true;
                    reveal_summary_for_quick_add(&mut s.store, window);
                    s.store.summary_expand.live_views_collapsed = false;
                    s.store.summary_expand.quick_add_target =
                        Some(SummaryQuickAddTarget::LiveView);
                    cx.notify();
                });
            },
        )
        .item(
            "sum-menu-manage-schedules",
            tr(locale, "Manage schedules…", "管理定时任务…"),
            Some(LucideIcon::CalendarClock),
            move |_, cx| {
                st_manage.update(cx, |s, cx| {
                    s.store.open_schedules_page();
                    s.refresh_schedules_from_daemon(cx);
                    cx.notify();
                });
            },
        )
        .separator()
        .header(tr(locale, "Visible sections", "显示模块"))
        .item_full(
            "sum-sec-toggle-diff",
            tr(locale, "Changes", "变更行数"),
            Some(LucideIcon::Diff),
            None,
            ContextMenuTone::Default,
            false,
            sections.diff,
            move |_, cx| {
                st_diff.update(cx, |s, cx| {
                    s.store.toggle_summary_section(SummarySectionKind::Diff);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-task",
            tr(locale, "Current task", "当前任务"),
            Some(LucideIcon::Activity),
            None,
            ContextMenuTone::Default,
            false,
            sections.current_task,
            move |_, cx| {
                st_task.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::CurrentTask);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-mission-queue",
            tr(locale, "Mission queue", "任务队列"),
            Some(LucideIcon::Workflow),
            None,
            ContextMenuTone::Default,
            false,
            sections.mission_queue,
            move |_, cx| {
                st_mission.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::MissionQueue);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-subagents",
            tr(locale, "Subagents", "子代理"),
            Some(LucideIcon::Workflow),
            None,
            ContextMenuTone::Default,
            false,
            sections.subagents,
            move |_, cx| {
                st_sub.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::Subagents);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-background",
            tr(locale, "Background tasks", "后台任务"),
            Some(LucideIcon::Terminal),
            None,
            ContextMenuTone::Default,
            false,
            sections.background_tasks,
            move |_, cx| {
                st_bg.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::BackgroundTasks);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-live-views",
            tr(locale, "Live views", "实时视图"),
            Some(LucideIcon::Globe),
            None,
            ContextMenuTone::Default,
            false,
            sections.live_views,
            move |_, cx| {
                st_live_views.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::LiveViews);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-artifacts",
            tr(locale, "Artifacts", "产物"),
            Some(LucideIcon::FileText),
            None,
            ContextMenuTone::Default,
            false,
            sections.artifacts,
            move |_, cx| {
                st_art.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::Artifacts);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-schedule",
            tr(locale, "Schedules", "定时任务"),
            Some(LucideIcon::CalendarClock),
            None,
            ContextMenuTone::Default,
            false,
            sections.schedule,
            move |_, cx| {
                st_sched.update(cx, |s, cx| {
                    s.store.toggle_summary_section(SummarySectionKind::Schedule);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-next",
            tr(locale, "Todos", "待办"),
            Some(LucideIcon::ListTodo),
            None,
            ContextMenuTone::Default,
            false,
            sections.next_steps,
            move |_, cx| {
                st_next.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::NextSteps);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-milestones",
            tr(locale, "Milestones", "里程碑"),
            Some(LucideIcon::Milestone),
            None,
            ContextMenuTone::Default,
            false,
            sections.milestones,
            move |_, cx| {
                st_ms.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::Milestones);
                    cx.notify();
                });
            },
        )
        .item_full(
            "sum-sec-toggle-outline",
            tr(locale, "Outline", "目录"),
            Some(LucideIcon::List),
            None,
            ContextMenuTone::Default,
            false,
            sections.outline,
            move |_, cx| {
                st_outline.update(cx, |s, cx| {
                    s.store
                        .toggle_summary_section(SummarySectionKind::Outline);
                    cx.notify();
                });
            },
        )
        .separator()
        .item(
            "sum-menu-refresh-diff",
            tr(locale, "Refresh changes", "刷新变更统计"),
            Some(LucideIcon::RefreshCw),
            move |_, cx| {
                st_ref.update(cx, |s, cx| {
                    s.refresh_live_git_diff(cx);
                    s.refresh_schedules_from_daemon(cx);
                    cx.notify();
                });
            },
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnActionKind {
    Approval,
    Question,
    Plan,
    ScheduleProposal,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TurnAction<'a> {
    /// Visible child index inside `timeline-scroll`, or `None` when the card is docked above the composer.
    index: Option<usize>,
    id: &'a str,
    kind: TurnActionKind,
}

fn current_turn_action(timeline: &[TimelineItem]) -> Option<TurnAction<'_>> {
    // Do not resurrect a question, failure or approval from a prior prompt.
    for (raw_index, item) in timeline.iter().enumerate().rev() {
        let (id, kind) = match item {
            TimelineItem::UserMessage { .. }
            | TimelineItem::SessionHandoff { .. }
            | TimelineItem::AssistantTurn { is_streaming: true, .. } => break,
            TimelineItem::ApprovalCard { id, resolution: None, .. } => (id, TurnActionKind::Approval),
            TimelineItem::AskUserCard { id, submitted: false, .. } => (id, TurnActionKind::Question),
            TimelineItem::ProposedPlanCard { id, status: PlanStatus::Pending, .. } => {
                (id, TurnActionKind::Plan)
            }
            TimelineItem::ScheduleProposalCard {
                id,
                status: crate::domain::ScheduleProposalStatus::Pending,
                ..
            } => (id, TurnActionKind::ScheduleProposal),
            TimelineItem::ErrorBanner { id, dismissed: false, .. } => (id, TurnActionKind::Error),
            _ => continue,
        };
        let index = crate::ui::messages_timeline::visible_timeline_index(timeline, raw_index);
        return Some(TurnAction { index, id, kind });
    }
    None
}

impl TurnActionKind {
    fn copy(self, locale: Locale) -> (&'static str, LucideIcon) {
        match self {
            Self::Approval => (tr(locale, "Review approval", "查看待审批"), LucideIcon::ShieldAlert),
            Self::Question => (tr(locale, "Answer question", "回答追问"), LucideIcon::MessageCircle),
            Self::Plan => (tr(locale, "Review plan", "查看待审方案"), LucideIcon::ListTodo),
            Self::ScheduleProposal => (
                tr(locale, "Review schedule", "确认定时任务"),
                LucideIcon::CalendarClock,
            ),
            Self::Error => (tr(locale, "View recovery options", "查看恢复操作"), LucideIcon::CircleAlert),
        }
    }
}

fn jump_to_turn_action(
    state: &Entity<AppState>,
    scroll: &ScrollHandle,
    index: Option<usize>,
    id: &str,
    cx: &mut App,
) {
    let Some(visible_idx) = index else {
        // Pending approval/plan cards dock directly above the composer; smoothly bring the
        // bottom of the conversation and pending dock into view.
        state.update(cx, |s, cx| {
            s.store.focused_timeline_item_id = Some(id.to_owned());
            s.store.pending_scroll_to_bottom = false;
            s.store.pending_smooth_scroll_target_y = None;
            s.store.pending_smooth_scroll_to_bottom = true;
            s.store.timeline_scrolled_up = false;
            s.store.summary_expand.narrow_overlay_expanded = false;
            cx.notify();
        });
        cx.refresh_windows();
        return;
    };
    let (smooth_y, next_scrolled_up) =
        match crate::ui::messages_timeline::compute_timeline_anchor_target(scroll, visible_idx, 52.0) {
            Some((y, up)) => (Some(y), up),
            None => (
                None,
                crate::ui::messages_timeline::scroll_timeline_to_anchor(scroll, visible_idx, 52.0),
            ),
        };
    state.update(cx, |s, cx| {
        s.store.focused_timeline_item_id = Some(id.to_owned());
        s.store.pending_scroll_to_bottom = false;
        s.store.pending_smooth_scroll_to_bottom = false;
        s.store.pending_smooth_scroll_target_y = smooth_y;
        s.store.timeline_scrolled_up = next_scrolled_up;
        s.store.summary_expand.narrow_overlay_expanded = false;
        cx.notify();
    });
    cx.refresh_windows();
}

pub(crate) fn timeline_has_turn_action(timeline: &[TimelineItem]) -> bool {
    current_turn_action(timeline).is_some()
}

/// 渲染消息区右上角悬浮摘要层（当空对话或模式为 `Hidden` 时返回 `None`）。
#[allow(clippy::too_many_arguments)]
pub fn render_thread_summary_overlay(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    layout: SummaryLayoutDecision,
    scroll: &ScrollHandle,
    reply_outline: Option<&ReplyOutline>,
    heading_bounds: &HeadingBoundsMap,
    top_inset_px: f32,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &App,
) -> Option<AnyElement> {
    if layout.effective_mode == SummaryPanelMode::Hidden {
        return None;
    }
    let store = &app_state.read(cx).store;
    let mut snapshot = store.active_thread_summary()?;
    // The Composer queue owns pending messages and their controls.
    snapshot.next_steps.retain(|step| !step.is_queued_message);
    let action = current_turn_action(store.active_timeline());
    let locale = store.active_locale();
    let configured_mode = store.config.summary_panel_mode;
    let sections = store.config.summary_sections;
    let anim_gen = store.summary_anim_generation;
    let viewport_h = f32::from(window.viewport_size().height);

    match layout.effective_mode {
        SummaryPanelMode::Hidden => None,
        SummaryPanelMode::Pill => Some(render_summary_pill(
            app_state,
            &snapshot,
            store.active_mission_snapshot.as_ref(),
            store.cloud_worker_tasks.len(),
            action,
            scroll,
            configured_mode,
            sections,
            layout.is_narrow_auto_pill,
            anim_gen,
            locale,
            palette,
        )),
        SummaryPanelMode::Expanded => Some(render_summary_card(
            app_state,
            quick_add_input,
            &snapshot,
            action,
            scroll,
            reply_outline,
            heading_bounds,
            top_inset_px,
            configured_mode,
            sections,
            !layout.reserve_right_gutter,
            viewport_h,
            anim_gen,
            locale,
            palette,
            cx,
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_summary_pill(
    app_state: &Entity<AppState>,
    snap: &ThreadSummarySnapshot,
    mission: Option<&crate::domain::MissionSnapshotSummary>,
    cloud_task_count: usize,
    action: Option<TurnAction<'_>>,
    scroll: &ScrollHandle,
    configured_mode: SummaryPanelMode,
    sections: SummarySectionVisibility,
    is_narrow_auto: bool,
    anim_gen: u64,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let now_ms = Utc::now().timestamp_millis();
    let st_click = app_state.clone();
    let st_ctx = app_state.clone();
    let expand_tip = tr(
        locale,
        "Expand summary panel (right-click for options)",
        "展开摘要面板（右键查看更多选项）",
    );

    if let Some(action) = action {
        let (label, icon) = action.kind.copy(locale);
        let state = app_state.clone();
        let scroll = scroll.clone();
        let id = action.id.to_owned();
        let index = action.index;
        let st_ctx = app_state.clone();
        return div()
            .mt(px(-8.0))
            .child(
                action_button(
                    "thread-summary-pill",
                    label,
                    ControlTone::Secondary,
                    if is_narrow_auto {
                        ControlSize::Compact
                    } else {
                        ControlSize::Default
                    },
                    palette,
                )
                .icon(Icon::new(icon))
                .on_click(move |_, _, cx| jump_to_turn_action(&state, &scroll, index, &id, cx))
                .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                    let menu =
                        build_summary_context_menu(&st_ctx, configured_mode, sections, locale);
                    open_context_menu(&st_ctx, ev.position, menu, window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element();
    }

    let (progress_chip, progress_all_done): (Option<String>, bool) = if snap.tasks_total > 0 {
        (
            Some(format!("{}/{}", snap.tasks_done, snap.tasks_total)),
            snap.tasks_done == snap.tasks_total,
        )
    } else if snap.milestones_total > 0 {
        (
            Some(format!("{}/{}", snap.milestones_reached, snap.milestones_total)),
            snap.milestones_reached == snap.milestones_total,
        )
    } else {
        (None, false)
    };
    let show_diff = sections.diff && overview::has_review(snap);
    let mission_chip: Option<(String, bool)> = if sections.mission_queue {
        if let Some(m) = mission {
            if m.is_budget_exhausted() {
                Some((tr(locale, "Budget!", "预算耗尽").to_owned(), true))
            } else {
                Some((format!("M {}/{}", m.active_slots, m.max_slots), false))
            }
        } else if cloud_task_count > 0 {
            Some((format!("CW {cloud_task_count}"), false))
        } else {
            None
        }
    } else {
        None
    };
    let next_sched_chip = snap
        .next_schedule_ms
        .map(|ms| format_countdown_label(now_ms, ms, locale));
    let pill_tip = match next_sched_chip.as_deref() {
        Some(countdown) if is_narrow_auto => format!(
            "{expand_tip} · {} {countdown}",
            tr(locale, "Next schedule:", "下次定时任务：")
        ),
        _ => expand_tip.to_owned(),
    };
    let show_inline_sched = if is_narrow_auto {
        None
    } else {
        next_sched_chip
    };

    let pill_inner = style_workspace_floating_panel(
        h_flex()
            .id("thread-summary-pill")
            .cursor_pointer()
            .h(palette.controls.compact_h)
            .when(is_narrow_auto, |el| el.px_2().gap_1p5())
            .when(!is_narrow_auto, |el| el.px_2p5().gap_1p5())
            .items_center()
            .hover(|s| {
                s.bg(palette.bg_row_hover)
                    .border_color(palette.border_focus.opacity(0.55))
            })
            .tooltip(move |window, cx| Tooltip::new(pill_tip.clone()).build(window, cx))
            .on_click(move |_, _, cx| {
                st_click.update(cx, |s, cx| {
                    if is_narrow_auto {
                        s.store.summary_expand.narrow_overlay_expanded = true;
                        s.store.summary_anim_generation =
                            s.store.summary_anim_generation.wrapping_add(1);
                    } else {
                        s.store.set_summary_panel_mode(SummaryPanelMode::Expanded);
                    }
                    cx.notify();
                });
            })
            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                let menu = build_summary_context_menu(&st_ctx, configured_mode, sections, locale);
                open_context_menu(&st_ctx, ev.position, menu, window, cx);
                cx.stop_propagation();
            }),
        palette,
    )
    .rounded_full()
    .child(
        Icon::new(LucideIcon::ListTodo)
            .size(palette.icon(12.5))
            .text_color(if snap.is_working {
                palette.accent
            } else {
                palette.text_secondary
            }),
    )
    .when(snap.is_working && action.is_none(), |row| {
        row.child(div().size(px(6.0)).rounded_full().bg(palette.status_running))
    })
    .when_some(
        render_pill_scenario_chip(&snap.scenario_id, locale, palette),
        |row, chip| {
            let has_following = snap.branch_name.is_some() || show_diff;
            row.child(chip).when(has_following, |r| {
                r.child(div().w(px(1.0)).h(px(10.0)).bg(palette.border_subtle))
            })
        },
    )
    .when_some(snap.branch_name.clone(), |row, branch| {
        let is_wt = snap.is_worktree;
        row.child(
            h_flex()
                .id("summary-pill-branch")
                .items_center()
                .gap_1()
                .min_w_0()
                .child(
                    Icon::new(if is_wt {
                        LucideIcon::GitFork
                    } else {
                        LucideIcon::GitBranch
                    })
                    .size(palette.icon(11.5))
                    .text_color(if is_wt {
                        palette.accent
                    } else {
                        palette.text_muted
                    }),
                )
                .child(
                    div()
                        .max_w(px(if is_narrow_auto { 56.0 } else { 96.0 }))
                        .truncate()
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(if is_wt {
                            palette.accent
                        } else {
                            palette.text_secondary
                        })
                        .child(branch),
                )
                .test_support(),
        )
        .when(show_diff, |r| {
            r.child(div().w(px(1.0)).h(px(10.0)).bg(palette.border_subtle))
        })
    })
    .when(show_diff, |row| {
        row.child(
            h_flex()
                .items_center()
                .gap_1()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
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
    })
    .when_some(progress_chip, |row, label| {
        row.child(div().w(px(1.0)).h(px(10.0)).bg(palette.border_subtle))
            .child(
                div()
                    .text_size(palette.fonts.micro)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(if progress_all_done {
                        palette.success
                    } else {
                        palette.text_secondary
                    })
                    .child(label),
            )
    })
    .when_some(mission_chip, |row, (label, is_danger)| {
        row.child(div().w(px(1.0)).h(px(10.0)).bg(palette.border_subtle))
            .child(
                div()
                    .id("summary-pill-mission")
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(if is_danger {
                        palette.danger
                    } else {
                        palette.accent
                    })
                    .child(label)
                    .test_support(),
            )
    })
    .when_some(show_inline_sched, |row, countdown| {
        row.child(div().w(px(1.0)).h(px(10.0)).bg(palette.border_subtle))
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Icon::new(LucideIcon::Clock)
                            .size(palette.icon(11.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        crate::ui::controls::inline_label(countdown, palette.fonts.micro, palette)
                            .text_color(palette.text_secondary),
                    ),
            )
    })
    .child(
        Icon::new(LucideIcon::ChevronDown)
            .size(palette.icon(11.5))
            .text_color(palette.text_muted),
    )
    .test_support();

    // Tuck the collapsed pill cleanly near the header hairline so narrow viewports
    // (`920px`) keep scrolled code blocks and headers unobstructed below it.
    div()
        .mt(px(-8.0))
        .child(motion::animate_summary_pill_enter(
            pill_inner,
            ElementId::Name(format!("anim-summary-pill-{anim_gen}").into()),
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_summary_card(
    app_state: &Entity<AppState>,
    quick_add_input: &Entity<InputState>,
    snap: &ThreadSummarySnapshot,
    action: Option<TurnAction<'_>>,
    scroll: &ScrollHandle,
    reply_outline: Option<&ReplyOutline>,
    heading_bounds: &HeadingBoundsMap,
    top_inset_px: f32,
    configured_mode: SummaryPanelMode,
    sections: SummarySectionVisibility,
    is_narrow_overlay: bool,
    viewport_h: f32,
    anim_gen: u64,
    locale: Locale,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let adding_task = store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Task);
    let adding_ms =
        store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::Milestone);
    let adding_live_view =
        store.summary_expand.quick_add_target == Some(SummaryQuickAddTarget::LiveView);

    // 仅渲染真正有数据（或正在内联新增）的分区，绝不显示无数据的空占位行
    let show_diff = sections.diff && overview::has_review(snap);
    let mut overview = overview::SummaryOverview::collect(store, locale);
    let show_task = sections.current_task && snap.current_task.is_some() && action.is_none();
    let show_mission_queue = sections.mission_queue
        && (store.active_mission_snapshot.is_some() || !store.cloud_worker_tasks.is_empty());
    let mut schedule_snapshot = None;
    let running_schedules = if sections.background_tasks && !snap.schedules.is_empty() {
        let copy = schedule_snapshot.insert(snap.clone());
        overview::take_background_runs(copy)
    } else {
        Vec::new()
    };
    let mut background_records = std::mem::take(&mut overview.background_jobs);
    background_records.extend(running_schedules);
    let schedule_snap = schedule_snapshot.as_ref().unwrap_or(snap);
    let show_schedule = sections.schedule && !schedule_snap.schedules.is_empty();
    let show_subagents = sections.subagents && !overview.subagents.is_empty();
    let show_background = sections.background_tasks && !background_records.is_empty();
    let show_live_views =
        sections.live_views && (!store.active_thread_live_views().is_empty() || adding_live_view);
    let show_artifacts = sections.artifacts && !overview.artifacts.is_empty();
    let hidden_active_task = !sections.current_task
        && snap
            .current_task
            .as_ref()
            .is_some_and(|c| c.editable_task_id.is_some());
    let show_next = sections.next_steps
        && (!snap.next_steps.is_empty()
            || !snap.completed_todos.is_empty()
            || hidden_active_task
            || adding_task);
    let show_milestones = sections.milestones && (!snap.milestones.is_empty() || adding_ms);

    let active_list_sections = usize::from(show_mission_queue)
        + usize::from(show_live_views)
        + usize::from(show_schedule)
        + usize::from(show_next)
        + usize::from(show_milestones)
        + usize::from(show_subagents)
        + usize::from(show_artifacts)
        + usize::from(show_background);
    let budget = compute_row_budget(viewport_h, active_list_sections);
    let active_outline = reply_outline.filter(|o| sections.outline && !o.headings.is_empty());
    let (body_max_h, outline_body_max_h) = outline::compute_outline_height_budgets(
        viewport_h,
        active_outline.is_some(),
        store.summary_expand.outline_collapsed,
        active_outline.map_or(0, |o| o.headings.len()),
    );

    let st_fold = app_state.clone();
    let st_more = app_state.clone();
    let fold_tip = tr(locale, "Collapse to pill", "折叠为胶囊");
    let more_tip = tr(locale, "Summary panel options", "摘要面板选项");

    // 统一单卡：自然随有效数据伸缩，超出时间线可视区时在圆角卡片内部平滑滚动，绝不裁切底边
    let mut body = v_flex()
        .id("thread-summary-body")
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0()
        .max_h(px(body_max_h))
        .overflow_y_scrollbar()
        .px_2p5()
        .pt_1p5()
        .pb_2p5()
        .gap_1p5();

    if let Some(ref branch) = snap.branch_name {
        let st_git = app_state.clone();
        let is_wt = snap.is_worktree;
        let wt_path_opt = snap.worktree_path.clone();
        let branch_tip = if is_wt {
            match wt_path_opt.as_deref() {
                Some(p) => format!(
                    "Worktree · {branch} ({p}) — {}",
                    tr(
                        locale,
                        "Click for Git actions (Commit / Push / Merge)",
                        "点击打开 Git 操作（提交 / 推送 / 合并）",
                    )
                ),
                None => format!(
                    "Worktree · {branch} — {}",
                    tr(
                        locale,
                        "Click for Git actions (Commit / Push / Merge)",
                        "点击打开 Git 操作（提交 / 推送 / 合并）",
                    )
                ),
            }
        } else {
            format!(
                "{branch} — {}",
                tr(
                    locale,
                    "Click for Git actions (Commit / Push / PR)",
                    "点击打开 Git 操作（提交 / 推送 / PR）",
                )
            )
        };

        body = body.child(
            v_flex()
                .id("summary-branch-row")
                .cursor_pointer()
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .gap_0p5()
                .rounded_md()
                .hover(|s| s.bg(palette.bg_row_hover))
                .tooltip(move |window, cx| Tooltip::new(branch_tip.clone()).build(window, cx))
                .on_click(move |_, _, cx| {
                    st_git.update(cx, |s, cx| {
                        s.store.git_modal_open = true;
                        s.refresh_live_git_diff(cx);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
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
                                    Icon::new(if is_wt {
                                        LucideIcon::GitFork
                                    } else {
                                        LucideIcon::GitBranch
                                    })
                                    .size(palette.icon(13.5))
                                    .text_color(if is_wt {
                                        palette.accent
                                    } else {
                                        palette.text_muted
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.xs)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(if is_wt {
                                            palette.accent
                                        } else {
                                            palette.text_secondary
                                        })
                                        .child(branch.clone()),
                                ),
                        )
                        .child(if is_wt {
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(palette.accent_soft)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.accent)
                                .child(tr(locale, "Worktree", "隔离 Worktree"))
                                .into_any_element()
                        } else if let Some((remote_host, _)) = store.active_remote_ssh_target() {
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(palette.accent_soft)
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.accent)
                                .child(format!("SSH · {remote_host}"))
                                .into_any_element()
                        } else {
                            div()
                                .flex_shrink_0()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Local", "本机"))
                                .into_any_element()
                        }),
                )
                .when_some(is_wt.then_some(()).and(wt_path_opt), |row, wp| {
                    row.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .pl(px(19.5))
                            .truncate()
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(wp),
                    )
                })
                .test_support(),
        );
    }

    body = body.child(render_scenario_row(
        app_state,
        &snap.scenario_id,
        locale,
        palette,
    ));

    if let Some(entries) =
        overview::render_top_nav_rows(app_state, snap, &overview, show_diff, locale, palette)
    {
        body = body.child(entries);
    }

    if let Some(action) = action {
        body = body.child(bubble_divider(palette));
        let (label, icon) = action.kind.copy(locale);
        let is_error_action = action.kind == TurnActionKind::Error;
        let state = app_state.clone();
        let scroll = scroll.clone();
        let id = action.id.to_owned();
        let index = action.index;
        body = body.child(
            h_flex()
                .id("summary-current-action")
                .cursor_pointer()
                .w_full()
                .min_w_0()
                .px_2()
                .py_1p5()
                .rounded_md()
                .items_center()
                .justify_between()
                .gap_2()
                .bg(if is_error_action {
                    palette.danger_soft.opacity(0.45)
                } else {
                    palette.accent_soft
                })
                .when(is_error_action, |row| {
                    row.border_1().border_color(palette.danger.opacity(0.24))
                })
                .hover(|s| {
                    s.bg(if is_error_action {
                        palette.danger_soft.opacity(0.75)
                    } else {
                        palette.bg_row_hover
                    })
                })
                .on_click(move |_, _, cx| jump_to_turn_action(&state, &scroll, index, &id, cx))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(icon)
                                .size(palette.icon(13.5))
                                .text_color(if is_error_action {
                                    palette.danger
                                } else {
                                    palette.accent
                                }),
                        )
                        .child(
                            crate::ui::controls::inline_label(label, palette.fonts.xs, palette)
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary),
                        ),
                )
                .child(
                    Icon::new(LucideIcon::ChevronRight)
                        .size(palette.icon(11.5))
                        .text_color(palette.text_muted.opacity(0.7)),
                )
                .test_support(),
        );
    }

    if show_task {
        body = body.child(bubble_divider(palette));
        body = body.child(render_current_task_section(snap, locale, palette));
    }

    if let Some(mission_el) = mission_queue::render_mission_queue_section(
        app_state,
        budget,
        locale,
        palette,
        cx,
    ) {
        body = body.child(bubble_divider(palette));
        body = body.child(mission_el);
    }

    if show_subagents {
        body = body.child(bubble_divider(palette));
        body = body.child(overview::render_records(
            app_state,
            store.active_thread_id.as_deref().unwrap_or_default(),
            scroll,
            overview.subagents,
            overview::RecordKind::Subagent,
            overview::SUBAGENT_PREVIEW_LIMIT,
            locale,
            palette,
        ));
    }

    if show_background {
        body = body.child(bubble_divider(palette));
        body = body.child(overview::render_records(
            app_state,
            store.active_thread_id.as_deref().unwrap_or_default(),
            scroll,
            background_records,
            overview::RecordKind::Background,
            overview::BACKGROUND_PREVIEW_LIMIT,
            locale,
            palette,
        ));
    }

    if show_live_views
        && let Some(live_sec) =
            render_live_views_section(app_state, quick_add_input, budget, locale, palette, cx)
    {
        body = body.child(bubble_divider(palette));
        body = body.child(live_sec);
    }

    if show_artifacts {
        body = body.child(bubble_divider(palette));
        body = body.child(overview::render_records(
            app_state,
            store.active_thread_id.as_deref().unwrap_or_default(),
            scroll,
            overview.artifacts,
            overview::RecordKind::Artifact,
            overview::ARTIFACT_PREVIEW_LIMIT,
            locale,
            palette,
        ));
    }

    if show_schedule {
        body = body.child(bubble_divider(palette));
        body = body.child(render_schedule_section(
            app_state, schedule_snap, budget, locale, palette, cx,
        ));
    }

    if show_next {
        body = body.child(bubble_divider(palette));
        body = body.child(render_todos_section(
            app_state,
            quick_add_input,
            snap,
            budget,
            hidden_active_task,
            locale,
            palette,
            cx,
        ));
    }

    if show_milestones {
        body = body.child(bubble_divider(palette));
        body = body.child(render_milestones_section(
            app_state,
            quick_add_input,
            snap,
            budget,
            locale,
            palette,
            cx,
        ));
    }

    let card = style_workspace_floating_panel(
        v_flex()
            .id("thread-summary-card")
            .w(px(SUMMARY_CARD_WIDTH_PX))
            .min_w_0()
            .min_h_0()
            .when(active_outline.is_none(), gpui_kit::Styled::max_h_full)
            .overflow_hidden(),
        palette,
    )
    // Top Header Row matching Codex's clean muted title + fold + `...`
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .px_3()
            .pt_2p5()
            .pb_2()
            .border_b_1()
            .border_color(palette.border_subtle.opacity(0.6))
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .when(snap.is_working && action.is_none(), |row| {
                        row.child(motion::render_session_status_dot(
                            SessionDotKind::Running,
                            palette.status_running,
                        ))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(palette.fonts.xs)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .child(snap.header_label.clone()),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .id("summary-fold-pill")
                            .cursor_pointer()
                            .size(palette.controls.compact_h)
                            .rounded_md()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .tooltip(move |window, cx| Tooltip::new(fold_tip).build(window, cx))
                            .on_click(move |_, _, cx| {
                                st_fold.update(cx, |s, cx| {
                                    if is_narrow_overlay {
                                        s.store.summary_expand.narrow_overlay_expanded = false;
                                        s.store.summary_anim_generation =
                                            s.store.summary_anim_generation.wrapping_add(1);
                                    } else {
                                        s.store.set_summary_panel_mode(SummaryPanelMode::Pill);
                                    }
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(LucideIcon::ChevronsDownUp)
                                    .size(palette.icon(13.0))
                                    .text_color(palette.text_muted),
                            )
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id("summary-more-menu")
                            .cursor_pointer()
                            .size(palette.controls.compact_h)
                            .rounded_md()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .tooltip(move |window, cx| Tooltip::new(more_tip).build(window, cx))
                            .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                                let menu = build_summary_context_menu(
                                    &st_more,
                                    configured_mode,
                                    sections,
                                    locale,
                                );
                                open_context_menu(&st_more, ev.position, menu, window, cx);
                                cx.stop_propagation();
                            })
                            .child(
                                Icon::new(LucideIcon::Ellipsis)
                                    .size(palette.icon(13.5))
                                    .text_color(palette.text_muted),
                            )
                            .test_support(),
                    ),
            ),
    )
    .child(body)
    .test_support();

    let stack_el: AnyElement = if let Some(reply_outline) = active_outline {
        let outline_card = outline::render_reply_outline_card(
            app_state,
            reply_outline,
            heading_bounds,
            scroll,
            configured_mode,
            sections,
            top_inset_px,
            outline_body_max_h,
            locale,
            palette,
            cx,
        );
        v_flex()
            .w(px(SUMMARY_CARD_WIDTH_PX))
            .min_w_0()
            .max_h_full()
            .min_h_0()
            .gap_2()
            .child(card)
            .child(outline_card)
            .into_any_element()
    } else {
        card.into_any_element()
    };

    motion::animate_summary_card_enter(
        stack_el,
        ElementId::Name(format!("anim-summary-card-{anim_gen}").into()),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_only_links_to_the_current_unresolved_turn() {
        let error = |id: &str, dismissed| TimelineItem::ErrorBanner {
            id: id.into(),
            title: "Rate limited".into(),
            detail: "retry after cooling down".into(),
            error_kind: crate::domain::ErrorKind::RateLimit429,
            recoverable: true,
            dismissed,
        };
        let question = |id: &str, submitted| TimelineItem::AskUserCard {
            id: id.into(),
            question: "Which target?".into(),
            options: vec![],
            multi_select: false,
            selected_ids: vec![],
            custom_note: String::new(),
            submitted,
            participant: None,
        };
        let user = TimelineItem::UserMessage {
            id: "user".into(),
            text: "Continue".into(),
            timestamp: String::new(),
            chips: vec![],
            target_member_handles: Vec::new(),
        };

        let items = [error("prior", false), user.clone(), question("resolved", true)];
        assert_eq!(current_turn_action(&items), None);

        let items = [user.clone(), question("pending", false), error("dismissed", true)];
        // Unsubmitted AskUserCard is docked above the composer, so visible index is None.
        assert_eq!(
            current_turn_action(&items),
            Some(TurnAction { index: None, id: "pending", kind: TurnActionKind::Question }),
        );

        let empty_cp = TimelineItem::CheckpointMarker {
            id: "cp-empty".into(),
            turn_index: 1,
            git_ref: "HEAD".into(),
            files_changed: 0,
            added: 0,
            removed: 0,
            summary: String::new(),
        };
        let items_with_empty_cp = [user, empty_cp, error("active-err", false)];
        assert_eq!(
            current_turn_action(&items_with_empty_cp),
            Some(TurnAction { index: Some(1), id: "active-err", kind: TurnActionKind::Error }),
        );
    }

    #[test]
    fn adaptive_layout_reserves_gutter_on_wide_and_folds_on_narrow_or_dock() {
        let wide = compute_summary_layout(SummaryPanelMode::Expanded, 1080.0, false, false);
        assert_eq!(wide.effective_mode, SummaryPanelMode::Expanded);
        assert!(wide.reserve_right_gutter);
        assert!(!wide.is_narrow_auto_pill);

        let dock_open = compute_summary_layout(SummaryPanelMode::Expanded, 690.0, true, false);
        assert_eq!(dock_open.effective_mode, SummaryPanelMode::Pill);
        assert!(!dock_open.reserve_right_gutter);
        assert!(dock_open.is_narrow_auto_pill);

        let narrow_click = compute_summary_layout(SummaryPanelMode::Expanded, 690.0, true, true);
        assert_eq!(narrow_click.effective_mode, SummaryPanelMode::Expanded);
        assert!(!narrow_click.reserve_right_gutter);

        let hidden = compute_summary_layout(SummaryPanelMode::Hidden, 1280.0, false, false);
        assert_eq!(hidden.effective_mode, SummaryPanelMode::Hidden);
        assert!(!hidden.reserve_right_gutter);
    }

    #[test]
    fn row_budget_tightens_on_compact_viewport_without_scrolling() {
        let tall = compute_row_budget(900.0, 3);
        assert_eq!(tall.preview_limit, 2);
        assert!(tall.expanded_limit >= 5);

        let short = compute_row_budget(680.0, 3);
        assert_eq!(short.preview_limit, 1);
        assert!(short.expanded_limit >= 3);
    }
}
