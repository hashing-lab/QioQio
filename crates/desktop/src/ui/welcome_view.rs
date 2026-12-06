use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::ToastLevel;
use crate::state::AppState;
use crate::theme::T3Palette;

/// T3 Code-inspired Welcome & Setup view (Image 1): clean left-label / right-content
/// onboarding flow for Agents (incl. ACP Registry), Project Import, and Remote Daemon/Phone.
pub fn render_welcome_view(
    app_state: &Entity<AppState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let expanded = store.onboarding_agents_expanded;
    let enabled_agents = store.onboarding_enabled_agents.clone();
    let import_checked = store.onboarding_import_projects;
    let project_count = store.projects.len().max(3);
    let thread_count = store.threads.len().max(7);

    let agent_pairs: [(&str, &str); 4] = [
        ("Antigravity", "Codex"),
        ("Cursor", "QioQio Native"),
        ("Grok", "Kiro"),
        ("OpenCode", "Pi"),
    ];

    let st_toggle_agents = app_state.clone();
    let st_browse_acp = app_state.clone();
    let st_toggle_import = app_state.clone();
    let st_phone = app_state.clone();
    let st_skip = app_state.clone();
    let st_start = app_state.clone();

    div()
        .id("welcome-overlay")
        .absolute()
        .inset_0()
        .bg(palette.bg_canvas)
        .flex()
        .items_center()
        .justify_center()
        .p_8()
        .child(
            v_flex()
                .w_full()
                .max_w(px(660.0))
                .gap_5()
                // Headline
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_size(palette.fs(22.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("Welcome to QioQio Code"),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_muted)
                                .child("Setting up your local multi-agent desktop workbench."),
                        ),
                )
                // Row 1: Agents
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
                                .child("Agents"),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap_3()
                                // Primary Ready Agent
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::Sparkles)
                                                        .size(palette.icon(14.0))
                                                        .text_color(palette.warning),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                        .text_color(palette.text_primary)
                                                        .child("Claude"),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    Icon::new(LucideIcon::Check)
                                                        .size(palette.icon(12.0))
                                                        .text_color(palette.success),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.success)
                                                        .child("Ready"),
                                                ),
                                        ),
                                )
                                // Expandable + Add more agents
                                .child(
                                    h_flex()
                                        .id("welcome-add-agents-toggle")
                                        .cursor_pointer()
                                        .items_center()
                                        .justify_between()
                                        .on_click(move |_, _, cx| {
                                            st_toggle_agents.update(cx, |s, cx| {
                                                s.store.onboarding_agents_expanded =
                                                    !s.store.onboarding_agents_expanded;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::Plus)
                                                        .size(palette.icon(12.0))
                                                        .text_color(palette.text_muted),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_muted)
                                                        .child("Add more agents"),
                                                ),
                                        )
                                        .child(
                                            Icon::new(if expanded {
                                                LucideIcon::ChevronDown
                                            } else {
                                                LucideIcon::ChevronRight
                                            })
                                            .size(palette.icon(12.0))
                                            .text_color(palette.text_muted),
                                        ),
                                )
                                .when(expanded, |col| {
                                    col.child(v_flex().gap_2().children(agent_pairs.into_iter().map(
                                        |(left, right)| {
                                            h_flex()
                                                .w_full()
                                                .gap_6()
                                                .child(render_agent_toggle_cell(
                                                    app_state,
                                                    left,
                                                    enabled_agents.iter().any(|a| a == left),
                                                    palette,
                                                ))
                                                .child(render_agent_toggle_cell(
                                                    app_state,
                                                    right,
                                                    enabled_agents.iter().any(|a| a == right),
                                                    palette,
                                                ))
                                        },
                                    )))
                                })
                                // ACP Registry row
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .pt_1()
                                        .child(
                                            h_flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Icon::new(LucideIcon::Cpu)
                                                        .size(palette.icon(13.0))
                                                        .text_color(palette.text_muted),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .text_color(palette.text_muted)
                                                        .child("More agents in the ACP Registry"),
                                                ),
                                        )
                                        .child(
                                            Button::new("welcome-acp-browse")
                                                .outline()
                                                .xsmall()
                                                .label("Open Agents")
                                                .on_click(move |_, _, cx| {
                                                    st_browse_acp.update(cx, |s, cx| {
                                                        s.store.onboarding_open = false;
                                                        s.store.primary_mode =
                                                            crate::state::PrimaryMode::Integrations;
                                                        s.store.integrations_tab =
                                                            crate::state::IntegrationsTab::Agents;
                                                        s.refresh_local_acp_backends(cx);
                                                        cx.notify();
                                                    });
                                                }),
                                        ),
                                ),
                        ),
                )
                // Row 2: Projects import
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
                                .child("Projects"),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .id("welcome-import-check")
                                        .cursor_pointer()
                                        .items_start()
                                        .gap_2p5()
                                        .on_click(move |_, _, cx| {
                                            st_toggle_import.update(cx, |s, cx| {
                                                s.store.onboarding_import_projects =
                                                    !s.store.onboarding_import_projects;
                                                cx.notify();
                                            });
                                        })
                                        .child(
                                            div()
                                                .mt_0p5()
                                                .size(px(16.0))
                                                .rounded_sm()
                                                .bg(if import_checked {
                                                    palette.accent
                                                } else {
                                                    palette.bg_surface
                                                })
                                                .border_1()
                                                .border_color(if import_checked {
                                                    palette.accent
                                                } else {
                                                    palette.border_focus
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when(import_checked, |box_el| {
                                                    box_el.child(
                                                        Icon::new(LucideIcon::Check)
                                                            .size(palette.icon(11.0))
                                                            .text_color(gpui_kit::rgb(0xffffff)),
                                                    )
                                                }),
                                        )
                                        .child(
                                            v_flex()
                                                .gap_0p5()
                                                .child(
                                                    div()
                                                        .text_size(palette.fonts.xs)
                                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                        .text_color(palette.text_primary)
                                                        .child(format!(
                                                            "Import {project_count} projects and their threads"
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(palette.text_muted)
                                                        .child("From your qioqio-harness, Claude Code, and Codex history"),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(format!("Review all {thread_count} ⌄")),
                                ),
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
                                .child("Remote"),
                        )
                        .child(
                            h_flex()
                                .flex_1()
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(LucideIcon::Smartphone)
                                                .size(palette.icon(14.0))
                                                .text_color(palette.text_muted),
                                        )
                                        .child(
                                            div()
                                                .text_size(palette.fonts.xs)
                                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                .text_color(palette.text_primary)
                                                .child("Connect local `qioqiod` background service"),
                                        ),
                                )
                                .child(
                                    Button::new("welcome-phone-setup")
                                        .ghost()
                                        .xsmall()
                                        .label("Connect")
                                        .on_click(move |_, _, cx| {
                                            st_phone.update(cx, |s, cx| {
                                                s.start_or_connect_qioqiod(cx);
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                // Footer CTA
                .child(
                    h_flex()
                        .pt_4()
                        .border_t_1()
                        .border_color(palette.border)
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("welcome-skip")
                                .ghost()
                                .small()
                                .label("Skip")
                                .on_click(move |_, _, cx| {
                                    st_skip.update(cx, |s, cx| {
                                        s.store.onboarding_open = false;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("welcome-start")
                                .primary()
                                .small()
                                .label(if import_checked {
                                    format!("Import {project_count} projects and start")
                                } else {
                                    "Start fresh workspace".to_string()
                                })
                                .on_click(move |_, _, cx| {
                                    st_start.update(cx, |s, cx| {
                                        s.store.onboarding_open = false;
                                        s.refresh_local_acp_backends(cx);
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            "Workbench Ready",
                                            Some("Add a local folder or start a thread to begin.".into()),
                                        );
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
}

fn render_agent_toggle_cell(
    app_state: &Entity<AppState>,
    name: &'static str,
    enabled: bool,
    palette: &T3Palette,
) -> impl IntoElement {
    let st = app_state.clone();
    h_flex()
        .flex_1()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(LucideIcon::Bot)
                        .size(palette.icon(13.0))
                        .text_color(if enabled {
                            palette.accent
                        } else {
                            palette.text_muted
                        }),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_primary)
                        .child(name),
                ),
        )
        .child(
            Button::new(ElementId::Name(format!("welcome-ag-{name}").into()))
                .outline()
                .xsmall()
                .label(if enabled { "Enabled" } else { "Turn on" })
                .when(enabled, |b| {
                    b.bg(palette.success_soft).text_color(palette.success)
                })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.toggle_onboarding_agent(name);
                        cx.notify();
                    });
                }),
        )
}
