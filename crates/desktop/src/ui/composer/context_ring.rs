use gpui_kit::Focusable as _;

use super::*;

/// Circular ring indicator for context window utilization, with concise read-only hover
/// Tooltip and interactive click Popover showing real session token usage and capability-honest
/// context compaction.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_context_ring_popover(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    active_backend: AgentBackend,
    is_open: bool,
    ctx_pct: u8,
    ctx_used: u64,
    ctx_limit: u64,
    locale: Locale,
    palette: T3Palette,
) -> Popover {
    let ring_color = if ctx_pct >= 90 {
        palette.danger
    } else if ctx_pct >= 70 {
        palette.warning
    } else if ctx_pct > 0 {
        palette.accent
    } else {
        palette.text_muted
    };
    let app = app_state.clone();
    let app_toggle = app_state.clone();
    let composer_on_close = composer_input.clone();

    let ring_pct = (ctx_pct as f32).clamp(0.0, 100.0);
    let remaining_k = (ctx_limit.saturating_sub(ctx_used)) as f64 / 1000.0;
    let can_compact_runtime = active_backend.supports_context_compaction();
    let can_compact_now = can_compact_runtime && ctx_used > 0;
    let tooltip_text = match locale {
        Locale::EnUs => format!(
            "Context usage {ctx_pct}%\n{:.1}k / {}k tokens",
            ctx_used as f64 / 1000.0,
            ctx_limit / 1000
        ),
        Locale::ZhCn => format!(
            "上下文用量 {ctx_pct}%\n{:.1}k / {}k tokens",
            ctx_used as f64 / 1000.0,
            ctx_limit / 1000
        ),
    };

    Popover::new("cmp-ctx-ring-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_3()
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
            Button::new("cmp-ctx-ring-btn")
                .ghost()
                .with_size(gpui_kit::component::Size::Small)
                .rounded(ButtonRounded::Size(palette.controls.radius_sm))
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
        .content(move |_, _, cx| {
            let pop = cx.entity();
            let st_compact = app.clone();
            motion::animate_popover(
                v_flex()
                    .id("cmp-ctx-popover-body")
                    .w(px(260.0))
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
                                    .child(tr(locale, "Context Window", "上下文窗口")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(ring_color)
                                    .child(format!("{ctx_pct}%")),
                            ),
                    )
                    .child(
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
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(match locale {
                                        Locale::EnUs => format!(
                                            "{:.1}k / {}k tokens used",
                                            ctx_used as f64 / 1000.0,
                                            ctx_limit / 1000
                                        ),
                                        Locale::ZhCn => format!(
                                            "已用 {:.1}k / {}k tokens",
                                            ctx_used as f64 / 1000.0,
                                            ctx_limit / 1000
                                        ),
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(match locale {
                                        Locale::EnUs => format!("{remaining_k:.1}k remaining"),
                                        Locale::ZhCn => format!("剩余 {remaining_k:.1}k tokens"),
                                    }),
                            ),
                    )
                    .child(if can_compact_runtime {
                        use gpui_kit::component::Disableable as _;
                        action_button(
                            "ctx-compact-btn",
                            tr(locale, "Compact Context (/compact)", "压缩上下文 (/compact)"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            &palette,
                        )
                        .w_full()
                        .icon(Icon::new(LucideIcon::Minimize2))
                        .disabled(!can_compact_now)
                        .on_click(move |_, window, cx| {
                            st_compact.update(cx, |s, cx| {
                                s.store.context_popover_open = false;
                                match s.store.compact_active_thread_context() {
                                    Ok((before, after)) => {
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            match locale {
                                                Locale::EnUs => {
                                                    format!("Context compacted: {before}% → {after}%")
                                                }
                                                Locale::ZhCn => {
                                                    format!("上下文已压缩：{before}% → {after}%")
                                                }
                                            },
                                            None,
                                        );
                                    }
                                    Err(reason) => {
                                        s.store.push_toast(ToastLevel::Warning, reason, None);
                                    }
                                }
                                cx.notify();
                            });
                            pop.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                        .into_any_element()
                    } else {
                        div()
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
                            .child(match locale {
                                Locale::EnUs => format!(
                                    "{} manages its context window remotely via ACP; local compaction is unavailable.",
                                    active_backend.display_name()
                                ),
                                Locale::ZhCn => format!(
                                    "{} 通过 ACP 自行管理上下文，暂不支持本地压缩。",
                                    active_backend.display_name()
                                ),
                            })
                            .test_support()
                            .into_any_element()
                    })
                    .test_support(),
                "anim-pop-ctx-ring",
            )
        })
}
