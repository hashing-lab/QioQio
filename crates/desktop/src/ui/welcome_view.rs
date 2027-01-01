use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    Window, div, px,
};

use crate::i18n::{Locale, UiText, t, tr};
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::brand_icons::render_agent_runtime_icon;
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label, status_label};
use crate::ui::lens_rings::RingArtwork;

/// Welcome & Setup view: clean left-label / right-content
/// onboarding flow for Agents (truthful local ACP detection), Projects, and Remote Daemon.
pub(super) fn render_welcome_view(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    artwork: &RingArtwork,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let project_count = store.projects.len();
    let thread_count = store.threads.len();
    let acp_backends = store.local_acp_backends.clone();

    let agent_rows: Vec<(AgentBackend, Option<AcpBackendStatus>)> = AgentBackend::ALL
        .into_iter()
        .map(|backend| {
            let status = acp_backends.iter().find(|s| s.backend == backend).cloned();
            (backend, status)
        })
        .collect();
    let detected_count = agent_rows
        .iter()
        .filter(|(backend, status)| {
            *backend == AgentBackend::Native
                || status
                    .as_ref()
                    .is_some_and(|s| s.installed || s.via_npx_fallback)
        })
        .count();

    let st_browse_acp = app_state.clone();
    let st_phone = app_state.clone();
    let st_skip = app_state.clone();
    let st_start = app_state.clone();

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("welcome-overlay")
            .absolute()
            .inset_0()
            .bg(palette.bg_canvas),
        window,
        cx,
    )
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p_6()
        .overflow_hidden()
        .test_support()
        .child(
            v_flex()
                .w_full()
                .max_w(px(660.0))
                .max_h_full()
                .min_h_0()
                .overflow_hidden()
                .gap_4()
                .child(
                    v_flex()
                        .id("welcome-content-scroll")
                        .w_full()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .gap_4()
                        .pr_1()
                        // Headline
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.lg)
                                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                .text_color(palette.text_primary)
                                                .child(t(locale, UiText::WelcomeTitle)),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_muted)
                                                .child(t(locale, UiText::WelcomeSub)),
                                        ),
                                )
                                .child(
                                    div().w(px(82.0)).flex_shrink_0().child(
                                        artwork.view(palette.text_primary, px(72.0), true, false),
                                    ),
                                ),
                        )
                        // Row 1: Truthful read-only local Agent & ACP detection status
                        .child(
                            h_flex()
                                .w_full()
                                .items_start()
                                .pt_4()
                                .border_t_1()
                                .border_color(palette.border)
                                .gap_4()
                                .child(
                                    div()
                                        .w(px(110.0))
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(t(locale, UiText::WelcomeAgentsLabel)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_3()
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .text_color(palette.text_secondary)
                                                .child(match locale {
                                                    Locale::ZhCn => format!(
                                                        "已检测到 {detected_count} / {} 个可用本地 Agent（只读状态）",
                                                        agent_rows.len()
                                                    ),
                                                    Locale::EnUs => format!(
                                                        "{detected_count} of {} local agents ready (read-only status)",
                                                        agent_rows.len()
                                                    ),
                                                }),
                                        )
                                        .child(
                                            v_flex().gap_2().children(agent_rows.chunks(2).map(|pair| {
                                                let left = &pair[0];
                                                let right = pair.get(1);
                                                h_flex()
                                                    .w_full()
                                                    .min_w_0()
                                                    .gap_4()
                                                    .child(render_agent_status_cell(
                                                        left.0,
                                                        left.1.as_ref(),
                                                        locale,
                                                        palette,
                                                    ))
                                                    .child(match right {
                                                        Some((backend, st)) => {
                                                            render_agent_status_cell(
                                                                *backend,
                                                                st.as_ref(),
                                                                locale,
                                                                palette,
                                                            )
                                                            .into_any_element()
                                                        }
                                                        None => div().flex_1().into_any_element(),
                                                    })
                                            })),
                                        )
                                        // ACP Registry row
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .pt_1()
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(
                                                            Icon::new(LucideIcon::Cpu)
                                                                .size(palette.icon(13.0))
                                                                .text_color(palette.text_muted),
                                                        )
                                                        .child(
                                                            inline_label(
                                                                tr(
                                                                    locale,
                                                                    "Configure local ACP agents in Settings",
                                                                    "在设置中配置本地 ACP Agent",
                                                                ),
                                                                palette.fonts.xs,
                                                                palette,
                                                            )
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_color(palette.text_muted),
                                                        ),
                                                )
                                                .child(
                                                    action_button(
                                                        "welcome-acp-browse",
                                                        tr(locale, "Open Agents", "打开 Agent 列表"),
                                                        ControlTone::Secondary,
                                                        ControlSize::Compact,
                                                        palette,
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        st_browse_acp.update(cx, |s, cx| {
                                                            s.store.onboarding_open = false;
                                                            s.store.integrations_tab =
                                                                crate::state::IntegrationsTab::Agents;
                                                            s.store.navigate_to_settings_tab(
                                                                crate::state::SettingsTab::Extensions,
                                                                0.0,
                                                                false,
                                                            );
                                                            s.refresh_local_acp_backends(cx);
                                                            cx.notify();
                                                        });
                                                    }),
                                                ),
                                        ),
                                ),
                        )
                        // Row 2: Display existing workspaces, never promise an import we didn't run.
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .pt_4()
                                .border_t_1()
                                .border_color(palette.border)
                                .gap_4()
                                .child(
                                    div()
                                        .w(px(110.0))
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(locale, "Projects", "项目")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_secondary)
                                        .child(match locale {
                                            Locale::ZhCn => format!(
                                                "已有 {project_count} 个项目、{thread_count} 条对话"
                                            ),
                                            Locale::EnUs => format!(
                                                "{project_count} existing projects, {thread_count} conversations"
                                            ),
                                        }),
                                ),
                        )
                        // Row 3: Phone / Remote Daemon
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .pt_4()
                                .border_t_1()
                                .border_color(palette.border)
                                .gap_4()
                                .child(
                                    div()
                                        .w(px(110.0))
                                        .flex_shrink_0()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(locale, "Remote", "远程服务")),
                                )
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            h_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::Smartphone)
                                                        .size(palette.icon(14.0))
                                                        .text_color(palette.text_muted),
                                                )
                                                .child(
                                                    inline_label(
                                                        tr(
                                                            locale,
                                                            "Connect local qioqiod background service",
                                                            "连接本地 qioqiod 后台守护服务",
                                                        ),
                                                        palette.fonts.xs,
                                                        palette,
                                                    )
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(palette.text_primary),
                                                ),
                                        )
                                        .child(
                                            action_button(
                                                "welcome-phone-setup",
                                                tr(locale, "Connect", "连接"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, _, cx| {
                                                st_phone.update(cx, |s, cx| {
                                                    s.start_or_connect_qioqiod(cx);
                                                    cx.notify();
                                                });
                                            }),
                                        ),
                                ),
                        ),
                )
                // Footer CTA (pinned below scrollable content so compact viewports never clip it)
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .pt_4()
                        .border_t_1()
                        .border_color(palette.border)
                        .justify_end()
                        .gap_2()
                        .child(
                            action_button(
                                "welcome-skip",
                                tr(locale, "Skip", "跳过"),
                                ControlTone::Ghost,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_skip.update(cx, |s, cx| {
                                    s.store.onboarding_open = false;
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "welcome-start",
                                tr(locale, "Continue", "继续"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_start.update(cx, |s, cx| {
                                    s.store.onboarding_open = false;
                                    s.refresh_local_acp_backends(cx);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
}

fn render_agent_status_cell(
    backend: AgentBackend,
    status: Option<&AcpBackendStatus>,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let display_name = if backend == AgentBackend::Native {
        tr(locale, "QioQio Native", "QioQio 原生")
    } else {
        backend.display_name()
    };
    let (status_text, fg, dot) = if status.is_some_and(|s| s.installed) {
        (
            tr(locale, "Installed", "已检测到"),
            palette.success,
            palette.success,
        )
    } else if status.is_some_and(|s| s.via_npx_fallback) {
        (
            tr(locale, "Via npx", "可通过 npx"),
            palette.text_secondary,
            palette.accent,
        )
    } else if backend == AgentBackend::Native {
        (
            tr(locale, "Built-in", "内置可用"),
            palette.success,
            palette.success,
        )
    } else {
        (
            tr(locale, "Not detected", "未检测到"),
            palette.text_muted,
            palette.text_muted.opacity(0.45),
        )
    };
    h_flex()
        .id(ElementId::Name(
            format!("welcome-agent-status-{}", backend.display_name()).into(),
        ))
        .flex_1()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(render_agent_runtime_icon(
                    backend,
                    palette.icon(14.0),
                    palette,
                ))
                .child(
                    inline_label(display_name, palette.fonts.xs, palette)
                        .min_w_0()
                        .truncate()
                        .text_color(palette.text_primary),
                ),
        )
        .child(status_label(status_text, fg, dot, palette).flex_shrink_0())
}
