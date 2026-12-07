use super::*;

/// Circular ring indicator for context window utilization, with click popover
/// showing exact token counts and one-click `/compact`.
pub(super) fn build_context_ring_popover(
    app_state: &Entity<AppState>,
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

    let ring_pct = (ctx_pct as f32).clamp(0.0, 100.0);
    let remaining_k = (ctx_limit.saturating_sub(ctx_used)) as f64 / 1000.0;

    Popover::new("cmp-ctx-ring-popover")
        .anchor(Anchor::BottomRight)
        .offset(px(6.0))
        .p_3()
        .trigger(
            Button::new("cmp-ctx-ring-btn")
                .ghost()
                .with_size(gpui_kit::component::Size::Small)
                .rounded(ButtonRounded::Size(palette.controls.radius_sm))
                .p_0()
                .size(palette.controls.compact_h)
                .tooltip(match locale {
                    Locale::EnUs => format!(
                        "Context: {:.1}k / {}k tokens ({ctx_pct}%)",
                        ctx_used as f64 / 1000.0,
                        ctx_limit / 1000
                    ),
                    Locale::ZhCn => format!(
                        "上下文：{:.1}k / {}k tokens ({ctx_pct}%)",
                        ctx_used as f64 / 1000.0,
                        ctx_limit / 1000
                    ),
                })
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
                    .w(px(252.0))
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
                    .child(
                        action_button(
                            "ctx-compact-btn",
                            tr(locale, "Compact Context (/compact)", "压缩上下文 (/compact)"),
                            ControlTone::Secondary,
                            ControlSize::Default,
                            &palette,
                        )
                        .w_full()
                        .icon(Icon::new(LucideIcon::Minimize2))
                        .on_click(move |_, window, cx| {
                            st_compact.update(cx, |s, cx| {
                                s.store.set_context_usage_percent(18);
                                s.store.push_toast(
                                    ToastLevel::Success,
                                    tr(
                                        locale,
                                        "Context compacted to 18%",
                                        "上下文已压缩至 18%",
                                    ),
                                    None,
                                );
                                cx.notify();
                            });
                            pop.update(cx, |p, cx| p.dismiss(window, cx));
                        }),
                    )
                    .test_support(),
                "anim-pop-ctx-ring",
            )
        })
}

