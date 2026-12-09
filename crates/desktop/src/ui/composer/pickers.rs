use super::*;

/// Independent lightweight Thinking Effort selector placed right beside the Model Switch,
/// generated strictly from real model / ACP capability support.
pub(super) fn build_effort_popover(
    app_state: &Entity<AppState>,
    model_label: &str,
    current_effort: ReasoningEffort,
    support: ReasoningEffortSupport,
    trigger_max_w: Option<gpui_kit::Pixels>,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let app = app_state.clone();
    let header_title = format!("{} · {model_label}", t(locale, UiText::ThinkingEffortLabel));

    let trigger_btn = toolbar_select_trigger(
        "cmp-effort-btn",
        None,
        current_effort.label_for(locale),
        None,
        None,
        palette.text_secondary,
        trigger_max_w,
        &palette,
    );

    FloatingPopover::new("cmp-effort-popover")
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .w(px(214.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(palette.fs(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(header_title.clone()),
                    )
                    .children(support.levels.iter().copied().map(|eff| {
                        let selected = eff == current_effort;
                        let is_default = eff == support.default;
                        let st = app.clone();
                        let pop_pick = pop.clone();
                        h_flex()
                            .id(ElementId::Name(format!("pop-eff-{eff:?}").into()))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py_1p5()
                            .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                            .items_center()
                            .justify_between()
                            .bg(if selected {
                                palette.bg_row_active
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_reasoning_effort(eff);
                                    cx.notify();
                                });
                                pop_pick.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .font_weight(if selected {
                                        gpui_kit::FontWeight::MEDIUM
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(palette.text_primary)
                                    .child(eff.label_for(locale)),
                            )
                            .child(if selected {
                                Icon::new(LucideIcon::Check)
                                    .size(palette.icon(13.0))
                                    .text_color(palette.accent)
                                    .into_any_element()
                            } else if is_default {
                                div()
                                    .text_size(palette.fs(10.5))
                                    .text_color(palette.text_muted)
                                    .child(t(locale, UiText::ThinkingEffortDefault))
                                    .into_any_element()
                            } else {
                                div().into_any_element()
                            })
                            .test_support()
                    })),
                    &palette,
                ),
                "anim-pop-effort",
                Placement::Top,
            )
        })
}

/// Composer internal Agent Runtime switcher (`[icon] [Agent] ⌄`).
/// Strictly distinct from Model Switch & LLM Providers; switching mid-session triggers
/// the confirmation & compressed Session Handoff flow.
pub(super) fn build_backend_popover(
    app_state: &Entity<AppState>,
    current: AgentBackend,
    statuses: Vec<AcpBackendStatus>,
    timeline_scroll_y: f32,
    trigger_max_w: Option<gpui_kit::Pixels>,
    palette: DesktopPalette,
) -> FloatingPopover {
    let app = app_state.clone();

    let trigger_btn = toolbar_select_trigger(
        "cmp-backend-btn",
        Some(render_agent_runtime_icon(current, palette.controls.icon_md, &palette).into_any_element()),
        current.short_label(),
        None,
        None,
        palette.text_primary,
        trigger_max_w,
        &palette,
    );

    FloatingPopover::new("cmp-backend-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let locale = app.read(cx).store.active_locale();
            let has_messages = app.read(cx).store.active_thread_has_messages();
            let st_manage = app.clone();
            let pop_manage = pop.clone();
            let list = if statuses.is_empty() {
                AgentBackend::ALL
                    .into_iter()
                    .map(|b| AcpBackendStatus {
                        backend: b,
                        installed: b == AgentBackend::Native,
                        via_npx_fallback: false,
                        binary_path: None,
                    })
                    .collect()
            } else {
                statuses.clone()
            };
            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .w(px(240.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING))
                        .gap(px(2.0))
                    .child(
                        div()
                            .px_2p5()
                            .py_1()
                            .text_size(palette.fonts.micro)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_muted)
                            .child(t(locale, UiText::AgentSwitchTitle)),
                    )
                    .children(list.into_iter().map(|st_item| {
                        let b = st_item.backend;
                        let selected = b == current;
                        let st = app.clone();
                        let pop_close = pop.clone();
                        let dot_color = if st_item.installed {
                            palette.success
                        } else if st_item.via_npx_fallback {
                            palette.warning
                        } else {
                            palette.text_muted
                        };
                        let runtime_tip = {
                            let status = if b == AgentBackend::Native {
                                tr(
                                    locale,
                                    "Native Agent · Adaptive Harness",
                                    "原生 Agent · Adaptive Harness",
                                )
                            } else if st_item.installed {
                                tr(locale, "ACP Runtime · Ready", "ACP Runtime · 已就绪")
                            } else if st_item.via_npx_fallback {
                                tr(
                                    locale,
                                    "ACP Runtime · Launch via npx",
                                    "ACP Runtime · 通过 npx 启动",
                                )
                            } else {
                                tr(locale, "ACP Runtime · Not detected", "ACP Runtime · 未检测到")
                            };
                            match st_item
                                .binary_path
                                .as_deref()
                                .map(|p| p.display().to_string())
                                .filter(|p| !p.trim().is_empty())
                            {
                                Some(path) => format!("{}\n{status}\n{path}", b.display_name()),
                                None => format!("{}\n{status}", b.display_name()),
                            }
                        };
                        h_flex()
                            .id(ElementId::Name(format!("pop-backend-{b:?}").into()))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py_1p5()
                            .rounded(px(crate::ui::controls::FLOATING_BUBBLE_ROW_RADIUS))
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .bg(if selected {
                                palette.bg_row_active
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .tooltip(move |window, cx| {
                                Tooltip::new(runtime_tip.clone()).build(window, cx)
                            })
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    if s.store.request_agent_backend_switch(b) {
                                        s.probe_acp_models_for_backend(b, false, cx);
                                    }
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_1()
                                    .min_w_0()
                                    .child(render_agent_runtime_icon(
                                        b,
                                        palette.icon(15.0),
                                        &palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(palette.fonts.sm)
                                            .font_weight(if selected {
                                                gpui_kit::FontWeight::MEDIUM
                                            } else {
                                                gpui_kit::FontWeight::NORMAL
                                            })
                                            .text_color(palette.text_primary)
                                            .truncate()
                                            .child(b.display_name()),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                                    .when(selected, |r| {
                                        r.child(
                                            Icon::new(LucideIcon::Check)
                                                .size(palette.icon(13.0))
                                                .text_color(palette.accent),
                                        )
                                    }),
                            )
                            .test_support()
                    }))
                    .when(has_messages, |col| {
                        col.child(
                            h_flex()
                                .mt_1()
                                .pt_1p5()
                                .px_2()
                                .gap_1p5()
                                .items_center()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    Icon::new(LucideIcon::Lock)
                                        .size(palette.icon(11.0))
                                        .text_color(palette.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Switching starts a new session",
                                            "切换将开启新会话",
                                        )),
                                ),
                        )
                    })
                    .child(
                        h_flex()
                            .mt_1()
                            .pt_1p5()
                            .px_2()
                            .items_center()
                            .justify_end()
                            .border_t_1()
                            .border_color(palette.border_subtle)
                            .child(
                                h_flex()
                                    .id("cmp-manage-agents-btn")
                                    .cursor_pointer()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .hover(|s| s.bg(palette.bg_row_hover))
                                    .on_click(move |_, window, cx| {
                                        st_manage.update(cx, |s, cx| {
                                            s.store.integrations_tab = IntegrationsTab::Agents;
                                            s.store.navigate_to_mode(
                                                PrimaryMode::Integrations,
                                                timeline_scroll_y,
                                                false,
                                            );
                                            cx.notify();
                                        });
                                        pop_manage.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .child(
                                        div()
                                            .text_size(palette.fs(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(palette.text_primary)
                                            .child(t(locale, UiText::AgentSwitchManage)),
                                    )
                                    .child(
                                        Icon::new(LucideIcon::ArrowRight)
                                            .size(palette.icon(11.5))
                                            .text_color(palette.text_muted),
                                    )
                                    .test_support(),
                            ),
                    ),
                    &palette,
                ),
                "anim-pop-backend",
                Placement::Top,
            )
        })
}

/// Codex-inspired Permission Switcher placed beside the inline Agent Switch.
/// In Native Agent mode, also surfaces the real M6 Adaptive Plugin Routing toggle cleanly in footer.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_mode_popover(
    app_state: &Entity<AppState>,
    active_backend: AgentBackend,
    current: WorkMode,
    mode_text: &str,
    trigger_max_w: Option<gpui_kit::Pixels>,
    palette: DesktopPalette,
    locale: Locale,
    cx: &App,
) -> FloatingPopover {
    let app = app_state.clone();
    let cur_adaptive = app_state.read(cx).store.config.adaptive_plugin_routing;
    let is_native = active_backend == AgentBackend::Native;
    let modes = [
        (
            WorkMode::Act,
            LucideIcon::Hand,
            t(locale, UiText::ComposerModeAsk),
            t(locale, UiText::ComposerModeAskDesc),
        ),
        (
            WorkMode::Plan,
            LucideIcon::Eye,
            t(locale, UiText::ComposerModePlan),
            t(locale, UiText::ComposerModePlanDesc),
        ),
        (
            WorkMode::Auto,
            LucideIcon::ShieldAlert,
            t(locale, UiText::ComposerModeAuto),
            t(locale, UiText::ComposerModeAutoDesc),
        ),
    ];

    let full_access_fg: gpui_kit::Hsla = if palette.is_dark {
        rgb(0xF59E6C).into()
    } else {
        rgb(0x9A4B1E).into()
    };
    let full_access_bg: gpui_kit::Hsla = if palette.is_dark {
        gpui_kit::rgba(0x9a4b1e33).into()
    } else {
        gpui_kit::rgba(0x9a4b1e14).into()
    };

    let (trigger_icon, trigger_fg) = match current {
        WorkMode::Act => (LucideIcon::Shield, palette.text_secondary),
        WorkMode::Plan => (LucideIcon::Eye, palette.text_secondary),
        WorkMode::Auto => (LucideIcon::ShieldAlert, palette.warning),
    };

    let trigger_btn = toolbar_select_trigger(
        "cmp-mode-btn",
        Some(
            Icon::new(trigger_icon)
                .size(palette.controls.icon_sm)
                .text_color(trigger_fg)
                .into_any_element(),
        ),
        mode_text.to_owned(),
        None,
        (current == WorkMode::Auto).then_some(palette.warning_soft),
        trigger_fg,
        trigger_max_w,
        &palette,
    );

    FloatingPopover::new("cmp-mode-popover")
        .placement(Placement::Top)
        .align(Align::Start)
        .offset(px(6.0))
        .trigger(trigger_btn)
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_std = app.clone();
            let st_adapt = app.clone();
            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .w(px(340.0))
                        .p(px(crate::ui::controls::FLOATING_BUBBLE_PADDING + 1.0))
                        .gap_1()
                    .child(
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_muted)
                                    .child(if locale == Locale::ZhCn {
                                        "选择 QioQio 操作审批模式"
                                    } else {
                                        "How should QioQio approve actions?"
                                    }),
                            ),
                    )
                    .children(modes.into_iter().map(|(mode, icon, title, desc)| {
                        let selected = mode == current;
                        let is_full = mode == WorkMode::Auto;
                        let st = app.clone();
                        let pop_close = pop.clone();
                        let title_fg = if is_full {
                            full_access_fg
                        } else {
                            palette.text_primary
                        };
                        let icon_fg = if is_full {
                            full_access_fg
                        } else if mode == WorkMode::Plan {
                            palette.accent
                        } else {
                            palette.text_secondary
                        };
                        let desc_fg = if is_full {
                            full_access_fg
                        } else {
                            palette.text_muted
                        };
                        h_flex()
                            .id(ElementId::Name(format!("pop-mode-{mode:?}").into()))
                            .cursor_pointer()
                            .px_2p5()
                            .py_2()
                            .rounded_xl()
                            .items_center()
                            .justify_between()
                            .gap_2p5()
                            .bg(if selected {
                                if is_full {
                                    full_access_bg
                                } else {
                                    palette.bg_row_active
                                }
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .hover(|s| s.bg(palette.bg_row_hover))
                            .on_click(move |_, window, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.set_active_work_mode(mode);
                                    cx.notify();
                                });
                                pop_close.update(cx, |p, cx| p.dismiss(window, cx));
                            })
                            .child(
                                h_flex()
                                    .items_start()
                                    .gap_2p5()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().pt(px(2.0)).flex_shrink_0().child(
                                            Icon::new(icon)
                                                .size(palette.icon(16.0))
                                                .text_color(icon_fg),
                                        ),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(palette.fonts.sm)
                                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                                    .text_color(title_fg)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(palette.fs(11.5))
                                                    .text_color(desc_fg)
                                                    .child(desc),
                                            ),
                                    ),
                            )
                            .when(selected, |row| {
                                row.child(
                                    Icon::new(LucideIcon::Check)
                                        .size(palette.icon(14.0))
                                        .text_color(if is_full {
                                            full_access_fg
                                        } else {
                                            palette.accent
                                        }),
                                )
                            })
                            .test_support()
                    }))
                    .when(is_native, |col| {
                        col.child(
                            h_flex()
                                .mt_1()
                                .pt_1p5()
                                .px_2()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .border_t_1()
                                .border_color(palette.border_subtle)
                                .child(
                                    div()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(t(locale, UiText::NativeRoutingLabel)),
                                )
                                .child(
                                    h_flex()
                                        .p(px(2.0))
                                        .rounded_md()
                                        .bg(palette.bg_surface_elevated)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .gap(px(2.0))
                                        .child(
                                            h_flex()
                                                .id("mdl-route-standard")
                                                .cursor_pointer()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(if !cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_std.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(false);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(if !cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(tr(locale, "Standard", "标准")),
                                                )
                                                .test_support(),
                                        )
                                        .child(
                                            h_flex()
                                                .id("mdl-route-adaptive")
                                                .cursor_pointer()
                                                .px_2()
                                                .py_0p5()
                                                .gap_1()
                                                .items_center()
                                                .rounded_sm()
                                                .bg(if cur_adaptive {
                                                    palette.bg_row_active
                                                } else {
                                                    gpui_kit::transparent_black()
                                                })
                                                .on_click(move |_, _, cx| {
                                                    st_adapt.update(cx, |s, cx| {
                                                        s.store.set_adaptive_plugin_routing(true);
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    Icon::new(LucideIcon::Zap)
                                                        .size(palette.icon(10.5))
                                                        .text_color(if cur_adaptive {
                                                            palette.accent
                                                        } else {
                                                            palette.text_muted
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(palette.fs(11.0))
                                                        .text_color(if cur_adaptive {
                                                            palette.text_primary
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .child(tr(locale, "Adaptive", "自适应")),
                                                )
                                                .test_support(),
                                        ),
                                ),
                        )
                    }),
                    &palette,
                ),
                "anim-pop-mode",
                Placement::Top,
            )
        })
}
