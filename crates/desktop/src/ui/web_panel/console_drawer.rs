use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, div,
    px,
};

use crate::domain::{ToastLevel, WebConsoleEntry, WebConsoleLevel, WebTabState};
use crate::i18n::{Locale, tr};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, icon_button, inline_label};

pub(super) fn render_console_drawer(
    app_state: &Entity<AppState>,
    tab: &WebTabState,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let tab_id = tab.id.clone();
    let entries = &tab.console_entries;
    let err_count = entries
        .iter()
        .filter(|e| e.level.is_error_or_exception())
        .count();

    let st_clear = app_state.clone();
    let id_clear = tab_id.clone();
    let st_send = app_state.clone();
    let id_send = tab_id.clone();
    let st_close = app_state.clone();
    let id_close = tab_id;

    v_flex()
        .id("web-console-drawer")
        .w_full()
        .h(px(196.0))
        .flex_shrink_0()
        .bg(palette.bg_sidebar)
        .border_t_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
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
                        .items_center()
                        .gap_1p5()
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
                            row.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(palette.danger_soft)
                                    .text_size(palette.fonts.micro)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.danger)
                                    .child(match locale {
                                        Locale::ZhCn => format!("{err_count} 个错误"),
                                        Locale::EnUs => format!("{err_count} errors"),
                                    }),
                            )
                        }),
                )
                .child(
                    h_flex()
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
                                tr(locale, "Send to Chat", "发送到对话"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Bug).size(palette.controls.icon_sm))
                            .disabled(err_count == 0)
                            .on_click(move |_, _, cx| {
                                st_send.update(cx, |s, cx| {
                                    if s.store.send_web_console_errors_to_composer(&id_send).is_some()
                                    {
                                        s.store.push_toast(
                                            ToastLevel::Success,
                                            tr(
                                                locale,
                                                "Attached console errors to composer",
                                                "已附带控制台错误到输入框",
                                            ),
                                            None,
                                        );
                                    }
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
            v_flex()
                .id("web-console-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .p_2()
                .gap_1()
                .when(entries.is_empty(), |col| {
                    col.child(
                        div()
                            .p_3()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(tr(
                                locale,
                                "No console errors or uncaught exceptions captured on this page.",
                                "当前页面暂无捕获的控制台错误或未捕获异常。",
                            )),
                    )
                })
                .children(
                    entries
                        .iter()
                        .rev()
                        .map(|entry| render_console_entry(entry, palette)),
                ),
        )
        .test_support()
}

fn render_console_entry(entry: &WebConsoleEntry, palette: &DesktopPalette) -> impl IntoElement {
    let (badge, fg, bg) = match entry.level {
        WebConsoleLevel::Error => ("ERROR", palette.danger, palette.danger_soft),
        WebConsoleLevel::Exception => ("EXCEPTION", palette.danger, palette.danger_soft),
        WebConsoleLevel::Warning => ("WARN", palette.warning, palette.warning_soft),
        WebConsoleLevel::Log => ("LOG", palette.text_muted, palette.bg_surface),
    };
    let loc = match (&entry.source_url, entry.line, entry.column) {
        (Some(src), Some(line), Some(col)) => Some(format!("{src}:{line}:{col}")),
        (Some(src), Some(line), None) => Some(format!("{src}:{line}")),
        (Some(src), None, _) => Some(src.clone()),
        _ => None,
    };

    v_flex()
        .id(ElementId::Name(format!("web-console-entry-{}", entry.id).into()))
        .w_full()
        .p_2()
        .gap_1()
        .rounded(palette.controls.radius_sm)
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_sm()
                        .bg(bg)
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(badge),
                )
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
                    .p_1p5()
                    .rounded_sm()
                    .bg(palette.bg_canvas)
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .child(stack),
            )
        })
}
