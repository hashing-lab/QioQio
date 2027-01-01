use std::cell::RefCell;
use std::collections::HashMap;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    Window, div, px,
};

use crate::domain::{WebConsoleEntry, WebConsoleLevel, WebTabState};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, QuietCopyIcon, action_button, empty_state, icon_button, inline_label,
    status_label,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ConsoleLevelFilter {
    #[default]
    All,
    Errors,
    Warnings,
}

thread_local! {
    static CONSOLE_LEVEL_FILTERS: RefCell<HashMap<String, ConsoleLevelFilter>> =
        RefCell::new(HashMap::new());
}

fn current_filter(tab_id: &str) -> ConsoleLevelFilter {
    CONSOLE_LEVEL_FILTERS.with(|map| map.borrow().get(tab_id).copied().unwrap_or_default())
}

fn set_filter(tab_id: &str, filter: ConsoleLevelFilter) {
    CONSOLE_LEVEL_FILTERS.with(|map| {
        map.borrow_mut().insert(tab_id.to_owned(), filter);
    });
}

pub(super) fn render_console_drawer(
    app_state: &Entity<AppState>,
    tab: &WebTabState,
    palette: &DesktopPalette,
    locale: Locale,
    round_bottom_left: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let tab_id = tab.id.clone();
    let entries = &tab.console_entries;
    let err_count = entries
        .iter()
        .filter(|e| e.level.is_error_or_exception())
        .count();
    let active_filter = current_filter(&tab_id);
    let filtered: Vec<&WebConsoleEntry> = entries
        .iter()
        .rev()
        .filter(|entry| match active_filter {
            ConsoleLevelFilter::All => true,
            ConsoleLevelFilter::Errors => entry.level.is_error_or_exception(),
            ConsoleLevelFilter::Warnings => matches!(entry.level, WebConsoleLevel::Warning),
        })
        .collect();

    let st_clear = app_state.clone();
    let id_clear = tab_id.clone();
    let st_send = app_state.clone();
    let id_send = tab_id.clone();
    let st_close = app_state.clone();
    let id_close = tab_id.clone();

    let err_label = match locale {
        Locale::ZhCn => format!("{err_count} 个错误"),
        Locale::EnUs if err_count == 1 => "1 error".to_owned(),
        Locale::EnUs => format!("{err_count} errors"),
    };

    let filter_defs: [(ConsoleLevelFilter, &'static str, &'static str); 3] = [
        (ConsoleLevelFilter::All, "web-console-filter-all", tr(locale, "All", "全部")),
        (ConsoleLevelFilter::Errors, "web-console-filter-errors", tr(locale, "Errors", "错误")),
        (
            ConsoleLevelFilter::Warnings,
            "web-console-filter-warnings",
            tr(locale, "Warnings", "警告"),
        ),
    ];

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id("web-console-drawer")
            .w_full()
            .min_w_0()
            .h(px(212.0))
            .flex_shrink_0()
            .bg(palette.bg_sidebar)
            .border_t_1()
            .border_color(palette.border_subtle),
        round_bottom_left,
        true,
        window,
        cx,
    )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::SquareTerminal)
                                .size(palette.controls.icon_sm)
                                .text_color(palette.text_secondary),
                        )
                        .child(
                            inline_label(
                                tr(locale, "Console", "控制台"),
                                palette.fonts.xs,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary),
                        )
                        .when(err_count > 0, |row| {
                            row.child(status_label(
                                err_label,
                                palette.danger,
                                palette.danger,
                                palette,
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .child(
                            action_button(
                                "web-console-clear",
                                tr(locale, "Clear", "清空"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .disabled(entries.is_empty())
                            .on_click(move |_, _, cx| {
                                st_clear.update(cx, |s, cx| {
                                    s.store.clear_web_console(&id_clear);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "web-console-send-chat",
                                tr(locale, "Send to chat", "发送到对话"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Bug).size(palette.controls.icon_sm))
                            .disabled(err_count == 0)
                            .on_click(move |_, _, cx| {
                                st_send.update(cx, |s, cx| {
                                    let _ = s.store.send_web_console_errors_to_composer(&id_send);
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            icon_button(
                                "web-console-close",
                                LucideIcon::X,
                                ControlSize::Compact,
                                palette,
                            )
                            .accessibility_label(tr(locale, "Close console drawer", "关闭控制台抽屉"))
                            .on_click(move |_, _, cx| {
                                st_close.update(cx, |s, cx| {
                                    s.store.toggle_web_console_drawer(&id_close);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(palette.border_subtle)
                .children(filter_defs.into_iter().map(|(kind, id, label)| {
                    let selected = active_filter == kind;
                    let tid = tab_id.clone();
                    let st = app_state.clone();
                    action_button(
                        id,
                        label,
                        if selected {
                            ControlTone::Secondary
                        } else {
                            ControlTone::Ghost
                        },
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, _, cx| {
                        set_filter(&tid, kind);
                        st.update(cx, |_, cx| cx.notify());
                    })
                })),
        )
        .child(
            v_flex()
                .id("web-console-scroll")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .w_full()
                .overflow_y_scrollbar()
                .px_2()
                .when(filtered.is_empty(), |col| {
                    col.child(empty_state(if entries.is_empty() {
                        tr(
                            locale,
                            "No console errors or uncaught exceptions captured on this page.",
                            "当前页面暂无捕获的控制台错误或未捕获异常。",
                        )
                    } else {
                        tr(
                            locale,
                            "No console entries match this filter.",
                            "当前筛选条件下没有控制台日志。",
                        )
                    }))
                })
                .children(
                    filtered
                        .into_iter()
                        .map(|entry| render_console_entry(entry, locale, palette)),
                ),
        )
        .test_support()
}

fn render_console_entry(
    entry: &WebConsoleEntry,
    locale: Locale,
    palette: &DesktopPalette,
) -> impl IntoElement {
    let (level_label, fg) = match entry.level {
        WebConsoleLevel::Error => (tr(locale, "Error", "错误"), palette.danger),
        WebConsoleLevel::Exception => (tr(locale, "Exception", "异常"), palette.danger),
        WebConsoleLevel::Warning => (tr(locale, "Warning", "警告"), palette.warning),
        WebConsoleLevel::Log => (tr(locale, "Log", "日志"), palette.text_muted),
    };
    let loc = match (&entry.source_url, entry.line, entry.column) {
        (Some(src), Some(line), Some(col)) => Some(format!("{src}:{line}:{col}")),
        (Some(src), Some(line), None) => Some(format!("{src}:{line}")),
        (Some(src), None, _) => Some(src.clone()),
        _ => None,
    };

    let mut copy_payload = format!("[{level_label}] {}", entry.message);
    if let Some(ref location) = loc {
        copy_payload.push('\n');
        copy_payload.push_str(location);
    }
    if let Some(ref stack) = entry.stack {
        copy_payload.push('\n');
        copy_payload.push_str(stack);
    }

    v_flex()
        .id(ElementId::Name(format!("web-console-entry-{}", entry.id).into()))
        .w_full()
        .min_w_0()
        .py_1p5()
        .px_1p5()
        .gap_1()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap_2()
                        .child(status_label(level_label, fg, fg, palette).flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(palette.mono_font_family)
                                .text_size(palette.fonts.xs)
                                .text_color(palette.text_primary)
                                .child(entry.message.clone()),
                        ),
                )
                .child(QuietCopyIcon::new(
                    format!("web-console-copy-{}", entry.id),
                    copy_payload,
                    tr(locale, "Copy log entry", "复制日志"),
                    palette,
                )),
        )
        .when_some(loc, |col, location| {
            col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(location),
            )
        })
        .when_some(entry.stack.clone(), |col, stack| {
            col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pl_2()
                    .py_0p5()
                    .border_l_2()
                    .border_color(palette.border_subtle)
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .child(stack),
            )
        })
}
