use super::*;

pub(super) fn format_sidebar_age(last_activity_ms: i64, raw: &str, locale: Locale) -> SharedString {
    if last_activity_ms > 0 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let secs = ((now_ms - last_activity_ms).max(0)) / 1000;
        if secs < 60 {
            return tr(locale, "now", "刚刚").into();
        }
        let mins = secs / 60;
        if mins < 60 {
            return format!("{mins}m").into();
        }
        let hours = mins / 60;
        if hours < 24 {
            return format!("{hours}h").into();
        }
        let days = hours / 24;
        if days == 1 {
            return tr(locale, "1d", "昨天").into();
        }
        return format!("{days}d").into();
    }
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "" | "now" | "just now" | "刚刚" => tr(locale, "now", "刚刚").into(),
        "yesterday" | "昨天" => tr(locale, "1d", "昨天").into(),
        _ => trimmed.to_owned().into(),
    }
}

pub(super) fn format_tooltip_age(last_activity_ms: i64, raw: &str, locale: Locale) -> String {
    if last_activity_ms > 0 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let secs = ((now_ms - last_activity_ms).max(0)) / 1000;
        if secs < 60 {
            return tr(locale, "just now", "刚刚").to_owned();
        }
        let mins = secs / 60;
        if mins < 60 {
            return match locale {
                Locale::ZhCn => format!("{mins} 分钟前"),
                Locale::EnUs => format!("{mins}m ago"),
            };
        }
        let hours = mins / 60;
        if hours < 24 {
            return match locale {
                Locale::ZhCn => format!("{hours} 小时前"),
                Locale::EnUs => format!("{hours}h ago"),
            };
        }
        let days = hours / 24;
        if days == 1 {
            return tr(locale, "Yesterday", "昨天").to_owned();
        }
        return match locale {
            Locale::ZhCn => format!("{days} 天前"),
            Locale::EnUs => format!("{days}d ago"),
        };
    }
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.is_empty() || lower == "now" || lower == "just now" || trimmed == "刚刚" {
        return tr(locale, "just now", "刚刚").to_owned();
    }
    if lower == "yesterday" || trimmed == "昨天" {
        return tr(locale, "Yesterday", "昨天").to_owned();
    }
    if locale == Locale::ZhCn {
        if let Some(num) = lower.strip_suffix('m').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 分钟前");
        }
        if let Some(num) = lower.strip_suffix('h').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 小时前");
        }
        if let Some(num) = lower.strip_suffix('d').and_then(|n| n.parse::<u64>().ok()) {
            return format!("{num} 天前");
        }
    }
    trimmed.to_owned()
}

/// Borderless thread row without heavy borders:
/// `[title (+ optional muted project subtitle)] [15px Agent icon + 4px gap + 28px dot/time / hover ···]`
#[allow(clippy::too_many_arguments)]
pub(super) fn render_orca_thread_row(
    app_state: &Entity<AppState>,
    thread: &Thread,
    agent_backend: AgentBackend,
    project: Option<&Project>,
    is_active: bool,
    show_project_subtitle: bool,
    prefix: &str,
    density: UiDensity,
    locale: Locale,
    palette: &T3Palette,
) -> impl IntoElement {
    let tid = thread.id.clone();
    let tid_mid = thread.id.clone();
    let tid_open = thread.id.clone();
    let tid_pin = thread.id.clone();
    let tid_del = thread.id.clone();
    let tid_stop = thread.id.clone();
    let tid_more_stop = thread.id.clone();
    let tid_more_pin = thread.id.clone();
    let tid_more_del = thread.id.clone();
    let title_copy = thread.title.clone();
    let title_more_copy = thread.title.clone();
    let is_pinned = thread.pinned;
    let is_working = thread.status.is_active_work();
    let st_sel = app_state.clone();
    let st_mid = app_state.clone();
    let st_ctx = app_state.clone();
    let st_more = app_state.clone();

    let agent_name = agent_backend.display_name();
    let status_label = thread.status.label_for(locale);
    let age_display = format_sidebar_age(thread.last_activity_ms, &thread.updated_at, locale);
    let age_tooltip = format_tooltip_age(thread.last_activity_ms, &thread.updated_at, locale);
    let proj_name = project
        .map(|p| p.name.clone())
        .unwrap_or_else(|| tr(locale, "workspace", "工作区").into());
    let strategy = thread.workspace_strategy.short_badge_for(locale);
    let diff_hint = if thread.diff_added > 0 || thread.diff_removed > 0 {
        format!(" · +{} -{}", thread.diff_added, thread.diff_removed)
    } else {
        String::new()
    };
    let tooltip_text = format!(
        "{title_copy}\n{agent_name} · {status_label} · {age_tooltip}\n{proj_name} · {strategy}{diff_hint}"
    );

    let dot_kind = SessionDotKind::from_status(thread.status);
    let dot_color = palette.session_dot_color(thread.status);
    let row_group: SharedString = format!("wb-card-grp-{prefix}-{}", thread.id).into();
    let pal_more = *palette;
    let prefix_owned = prefix.to_string();

    let base_row_h = match (density, show_project_subtitle) {
        (UiDensity::Comfortable, true) => 46.0,
        (UiDensity::Compact, true) => 38.0,
        (UiDensity::Comfortable, false) => 36.0,
        (UiDensity::Compact, false) => 32.0,
    };
    let row_scale = 1.0 + (palette.ui_scale - (16.0 / 14.0)).max(0.0) * 0.95;
    let row_h = (base_row_h * row_scale).round();

    let more_popover = Popover::new(ElementId::Name(
        format!("wb-more-pop-{prefix}-{}", thread.id).into(),
    ))
    .anchor(Anchor::BottomRight)
    .offset(px(4.0))
    .p_0()
    .overflow_hidden()
    .trigger(
        icon_button(
            ElementId::Name(format!("wb-more-{prefix}-{}", thread.id).into()),
            LucideIcon::Ellipsis,
            ControlSize::Compact,
            palette,
        )
        .w(px(24.0))
        .h(px(24.0))
        .bg(if is_active {
            palette.bg_row_active
        } else {
            palette.bg_row_hover
        }),
    )
    .content(move |_, _, cx| {
        let pop = cx.entity();
        let pop_stop = pop.clone();
        let pop_copy = pop.clone();
        let pop_del = pop.clone();
        let st_p = st_more.clone();
        let st_s = st_more.clone();
        let st_c = st_more.clone();
        let st_d = st_more.clone();
        let id_p = tid_more_pin.clone();
        let id_s = tid_more_stop.clone();
        let id_c = tid_more_del.clone();
        let id_d = tid_more_del.clone();
        let cp_title = title_more_copy.clone();

        v_flex()
            .w(px(176.0))
            .bg(pal_more.bg_surface_elevated)
            .p_1()
            .gap_0p5()
            .child(
                h_flex()
                    .id(ElementId::Name(format!("wb-act-pin-{id_p}").into()))
                    .cursor_pointer()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(pal_more.bg_row_hover))
                    .on_click(move |_, window, cx| {
                        let id = id_p.clone();
                        st_p.update(cx, |s, cx| {
                            s.store.toggle_pin_thread(&id);
                            cx.notify();
                        });
                        pop.update(cx, |p, cx| p.dismiss(window, cx));
                    })
                    .child(
                        Icon::new(LucideIcon::Pin)
                            .size(pal_more.icon(13.5))
                            .text_color(pal_more.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(pal_more.fonts.xs)
                            .text_color(pal_more.text_primary)
                            .child(if is_pinned {
                                tr(locale, "Unpin thread", "取消置顶")
                            } else {
                                tr(locale, "Pin thread", "置顶对话")
                            }),
                    )
                    .test_support(),
            )
            .when(is_working, |col| {
                col.child(
                    h_flex()
                        .id(ElementId::Name(format!("wb-act-stop-{id_s}").into()))
                        .cursor_pointer()
                        .px_2()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded_md()
                        .hover(|s| s.bg(pal_more.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            let id = id_s.clone();
                            st_s.update(cx, |s, cx| {
                                s.store.stop_thread(&id);
                                cx.notify();
                            });
                            pop_stop.update(cx, |p, cx| p.dismiss(window, cx));
                        })
                        .child(
                            Icon::new(LucideIcon::Pause)
                                .size(pal_more.icon(13.5))
                                .text_color(pal_more.text_secondary),
                        )
                        .child(
                            div()
                                .text_size(pal_more.fonts.xs)
                                .text_color(pal_more.text_primary)
                                .child(tr(locale, "Stop run", "停止运行")),
                        ),
                )
            })
            .child(
                h_flex()
                    .id(ElementId::Name(
                        format!("wb-more-copy-{prefix_owned}-{id_c}").into(),
                    ))
                    .cursor_pointer()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(pal_more.bg_row_hover))
                    .on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(cp_title.clone()));
                        st_c.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied thread title", "已复制对话标题"),
                                None,
                            );
                            cx.notify();
                        });
                        pop_copy.update(cx, |p, cx| p.dismiss(window, cx));
                    })
                    .child(
                        Icon::new(LucideIcon::Copy)
                            .size(pal_more.icon(13.5))
                            .text_color(pal_more.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(pal_more.fonts.xs)
                            .text_color(pal_more.text_primary)
                            .child(tr(locale, "Copy title", "复制标题")),
                    ),
            )
            .child(div().my_0p5().h(px(1.0)).bg(pal_more.border_subtle))
            .child(
                h_flex()
                    .id(ElementId::Name(
                        format!("wb-more-del-{prefix_owned}-{id_d}").into(),
                    ))
                    .cursor_pointer()
                    .px_2()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .hover(|s| s.bg(pal_more.danger_soft))
                    .on_click(move |_, window, cx| {
                        let id = id_d.clone();
                        st_d.update(cx, |s, cx| {
                            s.store.delete_thread(&id);
                            cx.notify();
                        });
                        pop_del.update(cx, |p, cx| p.dismiss(window, cx));
                    })
                    .child(
                        Icon::new(LucideIcon::Trash)
                            .size(pal_more.icon(13.5))
                            .text_color(pal_more.danger),
                    )
                    .child(
                        div()
                            .text_size(pal_more.fonts.xs)
                            .text_color(pal_more.danger)
                            .child(tr(locale, "Delete thread", "删除对话")),
                    ),
            )
    });

    h_flex()
        .id(ElementId::Name(format!("wb-card-{prefix}-{}", thread.id).into()))
        .group(row_group.clone())
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .h(px(row_h))
        .overflow_hidden()
        .px(px(8.0))
        .py(px(5.0))
        .gap_1p5()
        .items_center()
        .rounded(px(6.0))
        .bg(if is_active {
            palette.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|s| {
            if is_active {
                s
            } else {
                s.bg(palette.bg_row_hover.opacity(0.75))
            }
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            let id = tid.clone();
            st_sel.update(cx, |s, cx| {
                s.store.select_thread(&id);
                cx.notify();
            });
        })
        .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
            let id = tid_mid.clone();
            st_mid.update(cx, |s, cx| {
                s.store.toggle_pin_thread(&id);
                cx.notify();
            });
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .justify_center()
                .gap(px(2.0))
                .child(
                    div()
                        .w_full()
                        .text_size(palette.fonts.sm)
                        .line_height(gpui_kit::relative(1.22))
                        .font_weight(if is_active {
                            gpui_kit::FontWeight::MEDIUM
                        } else {
                            gpui_kit::FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .whitespace_nowrap()
                        .truncate()
                        .child(thread.title.clone()),
                )
                .when(show_project_subtitle, |col| {
                    col.child(
                        div()
                            .w_full()
                            .text_size(palette.fs(10.5))
                            .line_height(gpui_kit::relative(1.22))
                            .text_color(palette.text_muted)
                            .whitespace_nowrap()
                            .truncate()
                            .child(proj_name),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .id(ElementId::Name(format!("wb-agent-{prefix}-{}", thread.id).into()))
                        .w(px(15.0))
                        .h(px(16.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(if is_active { 1.0 } else { 0.80 })
                        .group_hover(row_group.clone(), |s| {
                            s.opacity(if is_active { 1.0 } else { 0.96 })
                        })
                        .child(render_agent_runtime_icon(
                            agent_backend,
                            px(14.5),
                            palette,
                        ))
                        .test_support(),
                )
                .child(
                    div()
                        .relative()
                        .w(palette.icon(28.0))
                        .h(px(24.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_end()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .opacity(1.0)
                                .group_hover(row_group.clone(), |s| s.opacity(0.0))
                                .child(match (dot_kind, dot_color) {
                                    (Some(kind), Some(color)) => div()
                                        .id(ElementId::Name(
                                            format!("wb-status-{prefix}-{}", thread.id).into(),
                                        ))
                                        .pr(px(2.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(motion::render_session_status_dot(kind, color))
                                        .test_support()
                                        .into_any_element(),
                                    _ => div()
                                        .id(ElementId::Name(
                                            format!("wb-age-{prefix}-{}", thread.id).into(),
                                        ))
                                        .max_w_full()
                                        .truncate()
                                        .text_size(palette.fs(11.0))
                                        .text_color(palette.text_muted)
                                        .child(age_display)
                                        .test_support()
                                        .into_any_element(),
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .opacity(0.0)
                                .group_hover(row_group, |s| s.opacity(1.0))
                                .child(more_popover),
                        ),
                ),
        )
        .test_support()
        .context_menu(move |menu, _, _| {
            let st_open = st_ctx.clone();
            let st_stop = st_ctx.clone();
            let st_pin = st_ctx.clone();
            let st_copy = st_ctx.clone();
            let st_del = st_ctx.clone();
            let id_open = tid_open.clone();
            let id_stop = tid_stop.clone();
            let id_pin = tid_pin.clone();
            let id_del = tid_del.clone();
            let copy_title = title_copy.clone();
            menu.item(
                PopupMenuItem::new(tr(locale, "Open thread", "打开对话"))
                    .icon(Icon::new(LucideIcon::MessageSquare))
                    .on_click(move |_, _, cx| {
                        let id = id_open.clone();
                        st_open.update(cx, |s, cx| {
                            s.store.select_thread(&id);
                            cx.notify();
                        });
                    }),
            )
            .when(is_working, |m| {
                m.item(
                    PopupMenuItem::new(tr(locale, "Stop run", "停止运行"))
                        .icon(Icon::new(LucideIcon::Pause))
                        .on_click(move |_, _, cx| {
                            let id = id_stop.clone();
                            st_stop.update(cx, |s, cx| {
                                s.store.stop_thread(&id);
                                cx.notify();
                            });
                        }),
                )
            })
            .item(
                PopupMenuItem::new(if is_pinned {
                    tr(locale, "Unpin thread", "取消置顶")
                } else {
                    tr(locale, "Pin thread", "置顶对话")
                })
                .icon(Icon::new(LucideIcon::Pin))
                .on_click(move |_, _, cx| {
                    let id = id_pin.clone();
                    st_pin.update(cx, |s, cx| {
                        s.store.toggle_pin_thread(&id);
                        cx.notify();
                    });
                }),
            )
            .item(
                PopupMenuItem::new(tr(locale, "Copy title", "复制标题"))
                    .icon(Icon::new(LucideIcon::Copy))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_title.clone()));
                        st_copy.update(cx, |s, cx| {
                            s.store.push_toast(
                                ToastLevel::Info,
                                tr(locale, "Copied thread title", "已复制对话标题"),
                                None,
                            );
                            cx.notify();
                        });
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(tr(locale, "Delete thread", "删除对话"))
                    .icon(Icon::new(LucideIcon::Trash))
                    .on_click(move |_, _, cx| {
                        let id = id_del.clone();
                        st_del.update(cx, |s, cx| {
                            s.store.delete_thread(&id);
                            cx.notify();
                        });
                    }),
            )
        })
}
