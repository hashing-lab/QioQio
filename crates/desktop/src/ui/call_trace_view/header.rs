//! Header toolbar, telemetry subtitle, display filter strip, and inline search bar
//! for the full-page Call Trace Inspector.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::domain::{
    CallTraceItem, CallTraceViewMode, SessionCallTrace, TraceDisplayOptions, TraceSearchIndex,
    TraceSourceKind, format_comma_u64, format_duration_compact, format_trace_tokens,
};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{
    ControlSize, ControlTone, QuietCopyButton, icon_button, status_label, style_flat_section,
};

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
    let st_refresh = app_state.clone();
    let st_reveal = app_state.clone();
    let st_export = app_state.clone();
    let st_rail = app_state.clone();
    let st_search = app_state.clone();
    let st_disp = app_state.clone();
    let st_fold = app_state.clone();
    let search_in_focus = search_input.clone();
    let tid_copy = tid.to_owned();
    let path_for_copy = copy_path.to_owned();
    let export_src_path = std::path::PathBuf::from(copy_path);
    let export_dir = export_src_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let export_filename = format!("call-trace-{tid}.jsonl");
    let export_fallback_lines: Vec<String> = trace
        .items
        .iter()
        .filter_map(|item| match item {
            CallTraceItem::LlmCall(c) if !c.raw_json.trim().is_empty() => Some(c.raw_json.clone()),
            CallTraceItem::ExternalEvent(ev) if !ev.raw_json.trim().is_empty() => {
                Some(ev.raw_json.clone())
            }
            CallTraceItem::ToolExecution(t) => serde_json::to_string(&t.arguments).ok(),
            _ => None,
        })
        .collect();
    let can_export = !trace.items.is_empty();

    let source_fg = match trace.source_kind {
        TraceSourceKind::FullLlmTrace => pal.accent,
        TraceSourceKind::EventsFallback => pal.warning,
        TraceSourceKind::AcpEventsOnly | TraceSourceKind::Empty => pal.text_muted,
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
    let calls_label = match locale {
        Locale::ZhCn => format!("{} 次调用", trace.llm_call_count),
        Locale::EnUs if trace.llm_call_count == 1 => "1 call".to_owned(),
        Locale::EnUs => format!("{} calls", trace.llm_call_count),
    };
    let subtitle = format!(
        "{calls_label} · {} tok{model_suffix} · {}{cache_suffix}",
        format_comma_u64(total_tok),
        format_duration_compact(trace.total_duration_ms),
    );
    let error_label = match locale {
        Locale::ZhCn => format!("{} 个错误", trace.error_count),
        Locale::EnUs if trace.error_count == 1 => "1 error".to_owned(),
        Locale::EnUs => format!("{} errors", trace.error_count),
    };

    let state = app_state.clone();
    let selected = CallTraceViewMode::ALL
        .iter()
        .position(|mode| *mode == view_mode)
        .unwrap_or(0);
    let view_switcher = crate::ui::controls::segmented_control(
        "trace-view-mode",
        CallTraceViewMode::ALL
            .into_iter()
            .map(|mode| crate::ui::controls::SegmentedOption {
                id: ElementId::Name(format!("trace-view-mode-{mode:?}").into()),
                label: mode.label_for(locale).into(),
                icon: None,
            })
            .collect(),
        selected,
        ControlSize::Compact,
        pal,
        move |index, _, cx| {
            if let Some(mode) = CallTraceViewMode::ALL.get(index) {
                state.update(cx, |s, cx| {
                    s.store.set_call_trace_view_mode(*mode);
                    cx.notify();
                });
            }
        },
    );

    v_flex()
        .w_full()
        .min_w_0()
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
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(160.0))
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::Activity)
                                .size(pal.icon(16.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(pal.fonts.lg)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(pal.text_primary)
                                .truncate()
                                .child(thread_title.to_owned()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(160.0))
                                .truncate()
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_muted)
                                .child(format!("· {proj_name}")),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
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
                                tr(locale, "Search trace", "搜索调用轨迹内容"),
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
                                "trace-export-jsonl",
                                LucideIcon::Download,
                                false,
                                tr(locale, "Export .jsonl", "导出 .jsonl"),
                                pal,
                            )
                            .disabled(!can_export)
                            .on_click(move |_, _, cx| {
                                let rx = cx.prompt_for_new_path(&export_dir, Some(&export_filename));
                                let src = export_src_path.clone();
                                let fallback = export_fallback_lines.clone();
                                let weak = st_export.downgrade();
                                cx.spawn(async move |cx| {
                                    if let Ok(Ok(Some(dest))) = rx.await {
                                        let dest_bg = dest.clone();
                                        let write_res = cx
                                            .background_executor()
                                            .spawn(async move {
                                                let content = std::fs::read_to_string(&src)
                                                    .ok()
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| {
                                                        let mut buf = fallback.join("\n");
                                                        if !buf.is_empty() {
                                                            buf.push('\n');
                                                        }
                                                        buf
                                                    });
                                                std::fs::write(&dest_bg, content)
                                            })
                                            .await;
                                        let _ = weak.update(cx, |s, cx| {
                                            match write_res {
                                                Ok(()) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Success,
                                                    tr(locale, "Exported call trace", "已导出调用轨迹"),
                                                    Some(dest.display().to_string()),
                                                ),
                                                Err(err) => s.store.push_toast(
                                                    crate::domain::ToastLevel::Error,
                                                    tr(locale, "Export failed", "导出失败"),
                                                    Some(err.to_string()),
                                                ),
                                            }
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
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
                                    if let Some(tid) =
                                        s.store.trace_inspector.as_ref().map(|t| t.thread_id.clone())
                                    {
                                        s.open_call_trace_live(tid, None, cx);
                                    } else {
                                        s.store.refresh_call_trace();
                                        cx.notify();
                                    }
                                });
                            }),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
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
                                .min_w_0()
                                .font_family(pal.mono_font_family)
                                .text_size(pal.fonts.xs)
                                .text_color(pal.text_secondary)
                                .child(subtitle),
                        )
                        .when(trace.error_count > 0, |row| {
                            row.child(status_label(error_label, pal.danger, pal.danger, pal))
                        }),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            status_label(
                                trace.source_kind.label_for(locale),
                                source_fg,
                                source_fg,
                                pal,
                            )
                            .id("trace-view-source-badge")
                            .test_support(),
                        )
                        .child(QuietCopyButton::new(
                            "trace-view-copy-sid",
                            tid.to_owned(),
                            tid_copy,
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            pal,
                        ))
                        .child(QuietCopyButton::new(
                            "trace-view-copy-path",
                            tr(locale, "Copy path", "复制路径"),
                            path_for_copy,
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            pal,
                        )),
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
    let mut btn = icon_button(id, icon, ControlSize::Compact, pal)
        .accessibility_label(tooltip)
        .tooltip(tooltip);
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
                .rounded(pal.controls.radius_sm)
                .bg(if enabled {
                    pal.accent_soft
                } else {
                    gpui_kit::transparent_black()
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

    style_flat_section(
        h_flex()
            .id("trace-display-opts-bar")
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .pt_2(),
        pal,
    )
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
        tr(locale, "System prefix", "系统提示词"),
        opts.show_system_prefix,
        TraceDisplayOptions {
            show_system_prefix: !opts.show_system_prefix,
            ..opts
        },
    ))
    .child(chip(
        "trace-opt-history",
        tr(locale, "Full history", "展开全部前置历史"),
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
        .min_w_0()
        .px_2p5()
        .py_1()
        .gap_2()
        .items_center()
        .rounded(pal.controls.radius_md)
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
                .child(with_input_edit_context_menu(
                    Input::new(search_input).small().appearance(false),
                    search_input,
                    app_state,
                )),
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
            .disabled(total == 0)
            .tooltip(tr(locale, "Previous match", "上一个命中"))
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
            .disabled(total == 0)
            .tooltip(tr(locale, "Next match", "下一个命中"))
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
