use super::*;
use crate::domain::{ContextUsageSource, ContextUsageView};
use crate::state::{CompactionSupport, SessionCompactionCapability};

fn format_token_count(tok: u64) -> String {
    if tok >= 1_000_000 {
        if tok.is_multiple_of(1_048_576) {
            return format!("{}M", tok / 1_048_576);
        }
        let raw = format!("{:.1}", tok as f64 / 1_000_000.0);
        let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed}M")
    } else if tok >= 1_000 {
        let raw = format!("{:.1}", tok as f64 / 1_000.0);
        let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed}k")
    } else {
        tok.to_string()
    }
}

pub(super) fn format_context_category_breakdown(
    categories: &[(String, u64)],
    locale: Locale,
) -> Vec<String> {
    categories
        .iter()
        .map(|(key, tokens)| {
            let label = match key.as_str() {
                "systemPrompt" => tr(locale, "System prompt", "系统提示词"),
                "conversation" => tr(locale, "Conversation", "对话历史"),
                "tools" => tr(locale, "Tools", "工具定义"),
                "mcp" => "MCP",
                "skills" => tr(locale, "Skills", "Skill"),
                other => other,
            };
            format!("{label}: {} tokens", format_token_count(*tokens))
        })
        .collect()
}

/// Circular ring indicator for context window utilization, with concise read-only hover
/// Tooltip and interactive click Popover showing truthful actual/estimated/unknown token usage
/// and session-scoped context compaction capability.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_context_ring_popover(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    is_open: bool,
    usage: ContextUsageView,
    compaction: SessionCompactionCapability,
    context_breakdown: Vec<String>,
    acp_context_window_options: Vec<(String, String)>,
    selected_context_window: Option<String>,
    locale: Locale,
    palette: DesktopPalette,
) -> FloatingPopover {
    let pct_val = usage.percent.unwrap_or(0);
    let ring_color = if usage.percent.is_none() {
        palette.text_muted
    } else if pct_val >= 90 {
        palette.danger
    } else if pct_val >= 70 {
        palette.warning
    } else if pct_val > 0 {
        palette.accent
    } else {
        palette.text_muted
    };
    let app_action = app_state.clone();
    let app_toggle = app_state.clone();
    let composer_on_close = composer_input.clone();

    let ring_pct = (pct_val as f32).clamp(0.0, 100.0);
    let primary_tokens = usage.active_context_est_tokens.or(usage.last_input_tokens);
    let pct_label = match usage.percent {
        Some(p) => format!("{p}%"),
        None => tr(locale, "Unknown", "未知").to_owned(),
    };
    let active_est_label = match (usage.active_context_est_tokens, usage.source) {
        (Some(tok), ContextUsageSource::PresetFixture) => match locale {
            Locale::EnUs => format!("Fixture sample: {} tokens", format_token_count(tok)),
            Locale::ZhCn => format!("演示样例：{} tokens", format_token_count(tok)),
        },
        (Some(tok), _) => match locale {
            Locale::EnUs => format!("Active context (est.): {} tokens", format_token_count(tok)),
            Locale::ZhCn => format!("活动上下文（估算）：{} tokens", format_token_count(tok)),
        },
        (None, _) => tr(
            locale,
            "Active context (est.): Unknown",
            "活动上下文（估算）：未知",
        )
        .to_owned(),
    };
    let last_input_label = match usage.last_input_tokens {
        Some(tok) => match locale {
            Locale::EnUs => format!("Last request input: {} tokens", format_token_count(tok)),
            Locale::ZhCn => format!("最近单次请求输入：{} tokens", format_token_count(tok)),
        },
        None => tr(
            locale,
            "Last request input: Unavailable",
            "最近单次请求输入：暂无实际统计",
        )
        .to_owned(),
    };
    let last_turn_input_label = usage.last_turn_input_tokens.and_then(|turn_tok| {
        let distinct_from_request = usage.last_input_tokens != Some(turn_tok);
        (distinct_from_request || usage.last_input_tokens.is_none()).then(|| match locale {
            Locale::EnUs => format!("Last turn total input: {} tokens", format_token_count(turn_tok)),
            Locale::ZhCn => format!("最近整轮累计输入：{} tokens", format_token_count(turn_tok)),
        })
    });
    let limit_label = match (usage.limit_tokens, primary_tokens) {
        (Some(lim), Some(used)) => {
            let lim_fmt = format_token_count(lim);
            let rem_fmt = format_token_count(lim.saturating_sub(used));
            match locale {
                Locale::EnUs => format!("Window: {lim_fmt} ({rem_fmt} remaining)"),
                Locale::ZhCn => format!("模型窗口：{lim_fmt}（剩余 {rem_fmt}）"),
            }
        }
        (Some(lim), None) => {
            let lim_fmt = format_token_count(lim);
            match locale {
                Locale::EnUs => format!("Window: {lim_fmt} tokens"),
                Locale::ZhCn => format!("模型窗口：{lim_fmt} tokens"),
            }
        }
        (None, _) => tr(
            locale,
            "Window: Unknown (not reported)",
            "模型窗口：未知（未上报容量）",
        )
        .to_owned(),
    };
    let tooltip_text = format!("{pct_label}\n{active_est_label}\n{limit_label}");

    FloatingPopover::new("cmp-ctx-ring-popover")
        .placement(Placement::Top)
        .align(Align::End)
        .offset(px(6.0))
        .open(is_open)
        .on_open_change(move |open, window, cx| {
            app_toggle.update(cx, |s, cx| {
                s.store.context_popover_open = *open;
                cx.notify();
            });
            if !*open {
                composer_on_close.update(cx, |ta, cx| {
                    ta.focus_handle(cx).focus(window, cx);
                });
            }
        })
        .trigger(
            crate::ui::controls::control_button("cmp-ctx-ring-btn", crate::ui::controls::ControlTone::Ghost, crate::ui::controls::ControlSize::Compact, &palette)
                .p_0()
                .size(palette.controls.compact_h)
                .tooltip(tooltip_text)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size_full()
                        .child(
                            ProgressCircle::new("cmp-ctx-circle")
                                .value(ring_pct)
                                .size(palette.icon(17.0))
                                .color(ring_color),
                        ),
                ),
        )
        .content(move |_, window, cx| {
            let pop = cx.entity();
            let st_compact = app_action.clone();
            let st_cw = app_action.clone();
            let comp = compaction.clone();
            let cw_options = acp_context_window_options.clone();
            let cw_selected = selected_context_window.clone();
            let scale_f = (palette.ui_scale / (16.0 / 14.0)).clamp(0.95, 1.35);
            let pop_w =
                (292.0 * scale_f).min((f32::from(window.viewport_size().width) - 24.0).max(240.0));
            motion::animate_popover_for(
                crate::ui::controls::style_floating_bubble(
                    v_flex()
                        .id("cmp-ctx-popover-body")
                        .w(px(pop_w))
                        .p_3()
                        .gap_2p5()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(palette.fonts.sm)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.text_primary)
                                    .child(tr(locale, "Context window", "上下文窗口")),
                            )
                            .child(
                                div()
                                    .id("cmp-ctx-pct-label")
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(ring_color)
                                    .child(pct_label.clone())
                                    .test_support(),
                            ),
                    )
                    .when(usage.percent.is_some(), |col| {
                        col.child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(palette.border_subtle)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative((ring_pct / 100.0).max(0.02)))
                                        .rounded_full()
                                        .bg(ring_color),
                                ),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .id("cmp-ctx-active-est")
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(active_est_label.clone())
                                    .test_support(),
                            )
                            .child(
                                div()
                                    .id("cmp-ctx-last-input")
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(last_input_label.clone())
                                    .test_support(),
                            )
                            .when_some(last_turn_input_label.clone(), |col, label| {
                                col.child(
                                    div()
                                        .id("cmp-ctx-last-turn-input")
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(label)
                                        .test_support(),
                                )
                            })
                            .child(
                                div()
                                    .id("cmp-ctx-limit-label")
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(limit_label.clone())
                                    .test_support(),
                            ),
                    )
                    .when(!context_breakdown.is_empty(), |col| {
                        col.child(v_flex().gap_1().children(context_breakdown.iter().cloned().map(|row| {
                            div().text_size(palette.fonts.xs).text_color(palette.text_secondary).child(row)
                        })))
                    })
                    .when(cw_options.len() >= 2, |col| {
                        col.child(
                            v_flex()
                                .id("cmp-ctx-window-tiers")
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Context window tier",
                                            "上下文窗口档位",
                                        )),
                                )
                                .child({
                                    let selected_idx = cw_selected
                                        .as_deref()
                                        .and_then(|sel| {
                                            cw_options.iter().position(|(val, _)| val == sel)
                                        })
                                        .unwrap_or(0);
                                    let values: Vec<String> =
                                        cw_options.iter().map(|(val, _)| val.clone()).collect();
                                    let options = cw_options
                                        .iter()
                                        .map(|(val, label)| crate::ui::controls::SegmentedOption {
                                            id: gpui_kit::ElementId::Name(
                                                format!("ctx-tier-{val}").into(),
                                            ),
                                            label: label.clone().into(),
                                            icon: None,
                                        })
                                        .collect();
                                    crate::ui::controls::segmented_control(
                                        "ctx-tier-segmented",
                                        options,
                                        selected_idx,
                                        ControlSize::Compact,
                                        &palette,
                                        move |idx, _, cx| {
                                            if let Some(val_click) = values.get(idx).cloned() {
                                                st_cw.update(cx, |s, cx| {
                                                    s.store.set_active_thread_acp_context_window(
                                                        val_click,
                                                    );
                                                    cx.notify();
                                                });
                                            }
                                        },
                                    )
                                })
                                .test_support(),
                        )
                    })
                    .child(match comp.support {
                        CompactionSupport::Supported => {
                            use gpui_kit::component::Disableable as _;
                            v_flex()
                                .gap_1p5()
                                .child(
                                    action_button(
                                        "ctx-compact-btn",
                                        tr(locale, "Compact context", "压缩上下文"),
                                        ControlTone::Secondary,
                                        ControlSize::Default,
                                        &palette,
                                    )
                                    .w_full()
                                    .icon(Icon::new(LucideIcon::Minimize2))
                                    .tooltip(tr(
                                        locale,
                                        "Summarize older turns with /compact",
                                        "使用 /compact 压缩较早的对话上下文",
                                    ))
                                    .disabled(!comp.can_run_now)
                                    .on_click(move |_, window, cx| {
                                        st_compact.update(cx, |s, cx| {
                                            s.store.context_popover_open = false;
                                            s.request_context_compaction(None, cx);
                                        });
                                        pop.update(cx, |p, cx| p.dismiss(window, cx));
                                    })
                                    .into_any_element(),
                                )
                                .when(comp.blocked_reason.is_none(), |c| {
                                    c.child(
                                        div()
                                            .font_family(palette.mono_font_family)
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(tr(
                                                locale,
                                                "Shortcut: /compact",
                                                "快捷命令：/compact",
                                            )),
                                    )
                                })
                                .when_some(comp.blocked_reason.clone(), |c, blocked| {
                                    c.child(
                                        div()
                                            .id("ctx-compact-blocked")
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(blocked)
                                            .test_support(),
                                    )
                                })
                                .into_any_element()
                        }
                        CompactionSupport::Unsupported => div()
                            .id("ctx-compact-unsupported")
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded(palette.controls.radius_sm)
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(comp.reason.clone())
                            .test_support()
                            .into_any_element(),
                        CompactionSupport::ProbeFailed => div()
                            .id("ctx-compact-probe-failed")
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded(palette.controls.radius_sm)
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.warning)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_secondary)
                            .child(comp.reason.clone())
                            .test_support()
                            .into_any_element(),
                        CompactionSupport::Unknown => div()
                            .id("ctx-compact-unknown")
                            .w_full()
                            .px_2p5()
                            .py_2()
                            .rounded(palette.controls.radius_sm)
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(comp.reason.clone())
                            .test_support()
                            .into_any_element(),
                    })
                    .test_support(),
                    &palette,
                ),
                "anim-pop-ctx-ring",
                Placement::Top,
            )
        })
}
