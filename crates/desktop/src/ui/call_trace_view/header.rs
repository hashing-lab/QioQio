//! Header toolbar, telemetry subtitle, display filter strip, and inline search bar
//! for the full-page Call Trace Inspector.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    CallTraceViewMode, SessionCallTrace, ToastLevel, TraceDisplayOptions, TraceSearchIndex,
    TraceSourceKind, format_comma_u64, format_duration_compact, format_trace_tokens,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_trace_header(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    thread_title: &str,
    proj_name: &str,
    tid: &str,
    trace: &SessionCallTrace,
    copy_path: &str,
    view_mode: CallTraceViewMode,
    rail_visible: bool,
    search_open: bool,
    search_index: &TraceSearchIndex,
    active_hit_idx: usize,
    all_blocks_collapsed: bool,
    display_opts: TraceDisplayOptions,
    display_popover_open: bool,
    locale: Locale,
    pal: &DesktopPalette,
    _window: &mut Window,
) -> AnyElement {
    let st_back = app_state.clone();
    let st_refresh = app_state.clone();
    let st_reveal = app_state.clone();
    let st_copy_path = app_state.clone();
    let st_copy_id = app_state.clone();
    let st_rail = app_state.clone();
    let st_search = app_state.clone();
    let st_disp = app_state.clone();
    let st_fold = app_state.clone();
    let search_in_focus = search_input.clone();
    let tid_copy = tid.to_owned();
    let path_for_copy = copy_path.to_owned();

    let (source_bg, source_fg) = match trace.source_kind {
        TraceSourceKind::FullLlmTrace => (pal.accent_soft, pal.accent),
        TraceSourceKind::EventsFallback => (pal.warning_soft, pal.warning),
        TraceSourceKind::AcpEventsOnly | TraceSourceKind::Empty => {
            (pal.bg_surface, pal.text_secondary)
        }
    };

    let total_tok = trace
        .total_input_tokens
        .saturating_add(trace.total_output_tokens);
    let model_suffix = trace
        .primary_model()
        .map(|m| format!(" · {m}"))
        .unwrap_or_default();
    let cache_suffix = trace
        .cache_hit_percent()
        .map(|p| match locale {
            Locale::ZhCn => {
                format!(
                    " · 缓存 {p}% ({})",
                    format_trace_tokens(trace.total_cached_tokens)
                )
            }
            Locale::EnUs => {
                format!(
                    " · {p}% cache ({})",
                    format_trace_tokens(trace.total_cached_tokens)
                )
            }
        })
        .unwrap_or_default();
    let subtitle = match locale {
        Locale::ZhCn => format!(
            "{} 次调用 · {} tok{} · {}{}",
            trace.llm_call_count,
            format_comma_u64(total_tok),
            model_suffix,
            format_duration_compact(trace.total_duration_ms),
            cache_suffix
        ),
        Locale::EnUs => format!(
            "{} calls · {} tok{} · {}{}",
            trace.llm_call_count,
            format_comma_u64(total_tok),
            model_suffix,
            format_duration_compact(trace.total_duration_ms),
            cache_suffix
        ),
    };

    let view_switcher = h_flex()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded_md()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.border_subtle)
        .children(CallTraceViewMode::ALL.into_iter().map(|m| {
            let active = view_mode == m;
            let st = app_state.clone();
            div()
                .id(ElementId::Name(format!("trace-view-mode-{m:?}").into()))
                .cursor_pointer()
                .px_2()
                .py(px(2.0))
                .rounded_sm()
                .bg(if active {
                    pal.accent_soft
                } else {
                    gpui_kit::transparent_black()
                })
                .text_size(pal.fonts.micro)
                .font_weight(if active {
                    gpui_kit::FontWeight::SEMIBOLD
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if active { pal.accent } else { pal.text_muted })
                .hover(|s| if active { s } else { s.text_color(pal.text_primary) })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.set_call_trace_view_mode(m);
                        cx.notify();
                    });
                })
                .child(m.label_for(locale))
                .test_support()
        }));

    v_flex()
        .w_full()
        .flex_shrink_0()
        .bg(pal.bg_canvas)
        .border_b_1()
        .border_color(pal.border_subtle)
        .px_5()
        .py_3()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Activity)
                                .size(pal.icon(16.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .text_size(pal.fonts.lg)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(thread_title.to_owned()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .border_1()
                                .border_color(pal.border_subtle)
                                .text_size(pal.fonts.micro)
                                .text_color(pal.text_secondary)
                                .child(proj_name.to_owned()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(view_switcher)
                        .child(
                            toolbar_icon_btn(
                                "trace-toggle-rail",
                                LucideIcon::PanelLeft,
                                rail_visible,
                                tr(locale, "Toggle sequence rail", "切换调用目录栏"),
                                pal,
                            )
                            .on_click(move |_, _, cx| {
                                st_rail.update(cx, |s, cx| {
                                    s.store.toggle_call_trace_rail();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            toolbar_icon_btn(
                                "trace-toggle-search",
                                LucideIcon::Search,
                                search_open,
                                tr(
                                    locale,
                                    "Search trace (Ctrl/Cmd+F)",
                                    "搜索调用轨迹内容 (Ctrl/Cmd+F)",
                                ),
                                pal,
                            )
                            .on_click(move |_, window, cx| {
                                let opened = st_search.update(cx, |s, cx| {
                                    s.store.toggle_call_trace_search();
                                    cx.notify();
                                    s.store
                                        .trace_inspector
                                        .as_ref()
                                        .is_some_and(|t| t.search_open)
                                });
                                if opened {
                                    search_in_focus.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }),
                        )
                        .child(
                            toolbar_icon_btn(
                                "trace-toggle-display-opts",
                                LucideIcon::SlidersHorizontal,
                                display_popover_open,
                                tr(locale, "Display options", "显示筛选选项"),
                                pal,
                            )
                            .on_click(move |_, _, cx| {
                                st_disp.update(cx, |s, cx| {
                                    s.store.toggle_call_trace_display_popover();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            toolbar_icon_btn(
                                "trace-toggle-collapse-all",
                                if all_blocks_collapsed {
                                    LucideIcon::Maximize2
                                } else {
                                    LucideIcon::Minimize2
                                },
                                all_blocks_collapsed,
                                if all_blocks_collapsed {
                                    tr(locale, "Expand all blocks", "展开全部内容块")
                                } else {
                                    tr(locale, "Collapse all blocks", "折叠全部内容块")
                                },
                                pal,
                            )
                            .on_click(move |_, _, cx| {
                                st_fold.update(cx, |s, cx| {
                                    s.store.toggle_call_trace_all_blocks();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            toolbar_icon_btn(
                                "trace-reveal-dir",
                                LucideIcon::FolderOpen,
                                false,
                                tr(locale, "Open trace folder", "打开轨迹所在文件夹"),
                                pal,
                            )
                            .on_click(move |_, _, cx| {
                                st_reveal.update(cx, |s, cx| {
                                    s.store.reveal_call_trace_dir();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            toolbar_icon_btn(
                                "trace-view-refresh",
                                LucideIcon::RefreshCw,
                                false,
                                tr(locale, "Reload trace from disk", "从磁盘重新加载轨迹"),
                                pal,
                            )
                            .on_click(move |_, _, cx| {
                                st_refresh.update(cx, |s, cx| {
                                    s.store.refresh_call_trace();
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "trace-view-back",
                                tr(locale, "Back", "返回对话"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                pal,
                            )
                            .icon(Icon::new(LucideIcon::ArrowLeft))
                            .on_click(move |_, _, cx| {
                                st_back.update(cx, |s, cx| {
                                    s.store.close_call_trace();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_secondary)
                                .child(subtitle),
                        )
                        .when(trace.error_count > 0, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.5))
                                    .rounded_sm()
                                    .bg(pal.danger_soft)
                                    .font_family(pal.mono_font_family)
                                    .text_size(pal.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(pal.danger)
                                    .child(match locale {
                                        Locale::ZhCn => format!("{} 错误", trace.error_count),
                                        Locale::EnUs => format!("{} errors", trace.error_count),
                                    }),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("trace-view-source-badge")
                                .px_2()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(source_bg)
                                .text_size(pal.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(source_fg)
                                .child(trace.source_kind.label_for(locale))
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id("trace-view-copy-sid")
                                .cursor_pointer()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        tid_copy.clone(),
                                    ));
                                    st_copy_id.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied session ID", "已复制会话 ID"),
                                            Some(tid_copy.clone()),
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .font_family(pal.mono_font_family)
                                        .text_color(pal.text_muted)
                                        .child(tid.to_owned()),
                                )
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(pal.icon(10.5))
                                        .text_color(pal.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            h_flex()
                                .id("trace-view-copy-path")
                                .cursor_pointer()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(2.0))
                                .rounded_md()
                                .bg(pal.bg_surface)
                                .hover(|s| s.bg(pal.bg_row_hover))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        path_for_copy.clone(),
                                    ));
                                    st_copy_path.update(cx, |s, cx| {
                                        s.store.push_toast(
                                            ToastLevel::Info,
                                            tr(locale, "Copied trace path", "已复制轨迹路径"),
                                            Some(path_for_copy.clone()),
                                        );
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::Copy)
                                        .size(pal.icon(10.5))
                                        .text_color(pal.text_muted),
                                )
                                .child(
                                    div()
                                        .text_size(pal.fonts.micro)
                                        .text_color(pal.text_secondary)
                                        .child(tr(locale, "Copy path", "复制路径")),
                                )
                                .test_support(),
                        ),
                ),
        )
        .when(display_popover_open, |hdr| {
            hdr.child(render_display_options_strip(
                app_state,
                display_opts,
                locale,
                pal,
            ))
        })
        .when(search_open, |hdr| {
            hdr.child(render_inline_search_bar(
                app_state,
                search_input,
                search_index,
                active_hit_idx,
                locale,
                pal,
            ))
        })
        .into_any_element()
}

fn toolbar_icon_btn(
    id: &'static str,
    icon: LucideIcon,
    active: bool,
    tooltip: &'static str,
    pal: &DesktopPalette,
) -> gpui_kit::component::button::Button {
    let mut btn = icon_button(id, icon, ControlSize::Compact, pal).tooltip(tooltip);
    if active {
        btn = btn.bg(pal.accent_soft).text_color(pal.accent);
    }
    btn
}

fn render_display_options_strip(
    app_state: &Entity<AppState>,
    opts: TraceDisplayOptions,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let chip =
        |id: &'static str, label: &'static str, enabled: bool, next_opts: TraceDisplayOptions| {
            let st = app_state.clone();
            h_flex()
                .id(id)
                .cursor_pointer()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(3.0))
                .rounded_md()
                .bg(if enabled {
                    pal.accent_soft
                } else {
                    pal.bg_surface
                })
                .border_1()
                .border_color(if enabled {
                    pal.accent.opacity(0.4)
                } else {
                    pal.border_subtle
                })
                .text_size(pal.fonts.micro)
                .font_weight(if enabled {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .text_color(if enabled {
                    pal.accent
                } else {
                    pal.text_secondary
                })
                .hover(|s| if enabled { s } else { s.bg(pal.bg_row_hover) })
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.store.set_call_trace_display_opts(next_opts);
                        cx.notify();
                    });
                })
                .child(label)
                .test_support()
        };

    h_flex()
        .id("trace-display-opts-bar")
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .py_1p5()
        .rounded_lg()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.border_subtle)
        .child(
            div()
                .text_size(pal.fonts.micro)
                .text_color(pal.text_muted)
                .mr_1()
                .child(tr(locale, "Show:", "显示项：")),
        )
        .child(chip(
            "trace-opt-thinking",
            tr(locale, "Thinking", "思考过程"),
            opts.show_thinking,
            TraceDisplayOptions {
                show_thinking: !opts.show_thinking,
                ..opts
            },
        ))
        .child(chip(
            "trace-opt-tools",
            tr(locale, "Tools", "工具调用/结果"),
            opts.show_tools,
            TraceDisplayOptions {
                show_tools: !opts.show_tools,
                ..opts
            },
        ))
        .child(chip(
            "trace-opt-sys",
            tr(locale, "System Prefix", "系统提示词"),
            opts.show_system_prefix,
            TraceDisplayOptions {
                show_system_prefix: !opts.show_system_prefix,
                ..opts
            },
        ))
        .child(chip(
            "trace-opt-history",
            tr(locale, "Full History", "展开全部前置历史"),
            opts.show_history_context,
            TraceDisplayOptions {
                show_history_context: !opts.show_history_context,
                ..opts
            },
        ))
        .child(chip(
            "trace-opt-only-hits",
            tr(locale, "Matched calls only", "仅显示命中调用"),
            opts.only_matched_calls,
            TraceDisplayOptions {
                only_matched_calls: !opts.only_matched_calls,
                ..opts
            },
        ))
        .test_support()
        .into_any_element()
}

fn render_inline_search_bar(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    search_index: &TraceSearchIndex,
    active_hit_idx: usize,
    locale: Locale,
    pal: &DesktopPalette,
) -> AnyElement {
    let total = search_index.total_hits();
    let counter_text = if total == 0 {
        "0/0".to_owned()
    } else {
        format!("{}/{total}", active_hit_idx + 1)
    };
    let st_prev = app_state.clone();
    let st_next = app_state.clone();
    let st_close = app_state.clone();
    let in_clear = search_input.clone();

    h_flex()
        .id("trace-search-bar")
        .w_full()
        .px_2p5()
        .py_1()
        .gap_2()
        .items_center()
        .rounded_lg()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.border)
        .child(
            Icon::new(LucideIcon::Search)
                .size(pal.icon(13.5))
                .text_color(pal.text_muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(search_input).small().appearance(false)),
        )
        .child(
            div()
                .id("trace-search-counter")
                .flex_shrink_0()
                .px_1p5()
                .font_family(pal.mono_font_family)
                .text_size(pal.fonts.micro)
                .text_color(if total > 0 {
                    pal.text_primary
                } else {
                    pal.text_muted
                })
                .child(counter_text)
                .test_support(),
        )
        .child(
            icon_button(
                "trace-search-prev",
                LucideIcon::ArrowUp,
                ControlSize::Compact,
                pal,
            )
            .tooltip(tr(
                locale,
                "Previous match (Shift+Enter)",
                "上一个命中 (Shift+Enter)",
            ))
            .on_click(move |_, _, cx| {
                st_prev.update(cx, |s, cx| {
                    s.store.step_call_trace_search_hit(-1);
                    cx.notify();
                });
            }),
        )
        .child(
            icon_button(
                "trace-search-next",
                LucideIcon::ArrowDown,
                ControlSize::Compact,
                pal,
            )
            .tooltip(tr(locale, "Next match (Enter)", "下一个命中 (Enter)"))
            .on_click(move |_, _, cx| {
                st_next.update(cx, |s, cx| {
                    s.store.step_call_trace_search_hit(1);
                    cx.notify();
                });
            }),
        )
        .child(
            icon_button("trace-search-close", LucideIcon::X, ControlSize::Compact, pal)
                .tooltip(tr(locale, "Close search (Esc)", "关闭搜索 (Esc)"))
                .on_click(move |_, window, cx| {
                    in_clear.update(cx, |i, cx| i.set_value("", window, cx));
                    st_close.update(cx, |s, cx| {
                        s.store.close_call_trace_search(true);
                        cx.notify();
                    });
                }),
        )
        .test_support()
        .into_any_element()
}
