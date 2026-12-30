use super::super::*;
use super::font_picker::build_font_picker_popover;
use crate::theme::{ResolvedUiTypography, UiFontRole};

pub(super) fn render_ui_typography_section(
    app_state: &Entity<AppState>,
    font_stepper_focus: Option<&FocusHandle>,
    ui_font_search: Option<&Entity<InputState>>,
    resolved_ui: Option<&ResolvedUiTypography>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let cfg = &store.config;
    let current_font = cfg.clamped_ui_font_size();
    let fallback_resolved;
    let resolved = match resolved_ui {
        Some(r) => r,
        None => {
            fallback_resolved = crate::theme::resolve_ui_typography_live(&cfg.ui_typography, cx);
            &fallback_resolved
        }
    };
    let is_all_default =
        cfg.ui_typography.is_default() && (current_font - UI_FONT_SIZE_DEFAULT).abs() <= 0.01;
    let st_reset = app_state.clone();

    v_flex()
        .pt_2()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Typography", "字体")),
                )
                .when(!is_all_default, |row| {
                    row.child(
                        action_button(
                            "set-ui-font-reset",
                            tr(locale, "Reset defaults", "恢复默认"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::RotateCcw))
                        .on_click(move |_, _, cx| {
                            st_reset.update(cx, |s, cx| {
                                s.store.reset_ui_typography_defaults();
                                cx.notify();
                            });
                        }),
                    )
                }),
        )
        .child(
            settings_group_card(palette)
                .child(render_script_font_row(
                    app_state,
                    UiFontRole::Latin,
                    resolved,
                    ui_font_search,
                    store.ui_font_picker_target,
                    locale,
                    palette,
                ))
                .child(render_script_font_row(
                    app_state,
                    UiFontRole::Cjk,
                    resolved,
                    ui_font_search,
                    store.ui_font_picker_target,
                    locale,
                    palette,
                ))
                .child(render_ui_font_size_row(
                    app_state,
                    current_font,
                    font_stepper_focus,
                    locale,
                    palette,
                ))
                .child(render_ui_font_preview(resolved, locale, palette)),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_script_font_row(
    app_state: &Entity<AppState>,
    role: UiFontRole,
    resolved: &ResolvedUiTypography,
    ui_font_search: Option<&Entity<InputState>>,
    open_target: Option<UiFontRole>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let (row_id, val_id, title, desc) = match role {
        UiFontRole::Latin => (
            "set-ui-latin-font-row",
            "set-ui-latin-font-value",
            tr(locale, "Latin Font", "西文字体"),
            tr(
                locale,
                "Used for English letters, digits, and UI symbols.",
                "用于英文、数字与界面常规符号。",
            ),
        ),
        UiFontRole::Cjk => (
            "set-ui-cjk-font-row",
            "set-ui-cjk-font-value",
            tr(locale, "Chinese Font", "中文字体"),
            tr(
                locale,
                "Preferred fallback for Simplified Chinese & CJK punctuation.",
                "简体中文与中文标点混排首选回退字体。",
            ),
        ),
    };

    let (display_name, is_fallback, requested) = match role {
        UiFontRole::Latin => (
            resolved.latin_display_name.clone(),
            resolved.latin_is_fallback,
            resolved.latin_requested.clone(),
        ),
        UiFontRole::Cjk => (
            resolved.cjk_display_name.clone(),
            resolved.cjk_is_fallback,
            resolved.cjk_requested.clone(),
        ),
    };

    let status_note = if is_fallback {
        match requested {
            Some(ref req) => Some(match locale {
                Locale::ZhCn => format!("未检测到 {req}，已回退"),
                Locale::EnUs => format!("{req} unavailable · fallback"),
            }),
            None => Some(
                tr(locale, "Platform fallback active", "已启用平台回退字体").to_owned(),
            ),
        }
    } else {
        None
    };

    let trigger_display = if requested.is_none() {
        format!("{} · {display_name}", tr(locale, "Auto", "自动"))
    } else {
        display_name.clone()
    };

    let right_control: AnyElement = if let Some(search_input) = ui_font_search {
        build_font_picker_popover(
            app_state,
            role,
            &trigger_display,
            open_target == Some(role),
            search_input,
            palette,
        )
    } else {
        v_flex()
            .items_end()
            .gap_0p5()
            .child(
                div()
                    .id(val_id)
                    .text_size(palette.fs(13.0))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child(trigger_display)
                    .test_support(),
            )
            .when_some(status_note, |col, note| {
                col.child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(note),
                )
            })
            .into_any_element()
    };

    h_flex()
        .id(row_id)
        .w_full()
        .min_w_0()
        .py_3p5()
        .gap_4()
        .justify_between()
        .items_center()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_size(palette.fs(13.5))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(palette.fs(12.0))
                        .text_color(palette.text_muted)
                        .child(desc),
                ),
        )
        .child(right_control)
        .test_support()
        .into_any_element()
}

fn render_ui_font_size_row(
    app_state: &Entity<AppState>,
    current_font: f32,
    font_stepper_focus: Option<&FocusHandle>,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let can_dec = current_font > UI_FONT_SIZE_MIN + 0.01;
    let can_inc = current_font < UI_FONT_SIZE_MAX - 0.01;
    let can_reset = (current_font - UI_FONT_SIZE_DEFAULT).abs() > 0.01;
    let st_dec = app_state.clone();
    let st_inc = app_state.clone();
    let st_rst = app_state.clone();

    h_flex()
        .w_full()
        .min_w_0()
        .py_3p5()
        .gap_4()
        .justify_between()
        .items_center()
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_size(palette.fs(13.5))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(t(locale, UiText::SettingsFontSizeLabel)),
                )
                .child(
                    div()
                        .text_size(palette.fs(12.0))
                        .text_color(palette.text_muted)
                        .child(t(locale, UiText::SettingsFontSizeDesc)),
                ),
        )
        .child(numeric_stepper_with_reset(
            "set-font",
            format!("{current_font:.0} px"),
            can_dec,
            can_inc,
            can_reset,
            crate::ui::controls::format_font_reset_tooltip(locale, UI_FONT_SIZE_DEFAULT),
            font_stepper_focus,
            palette,
            move |_, cx| {
                st_dec.update(cx, |s, cx| {
                    let next = (s.store.config.clamped_ui_font_size() - 1.0)
                        .round()
                        .clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
                    s.store.set_ui_font_size(next);
                    cx.notify();
                });
            },
            move |_, cx| {
                st_inc.update(cx, |s, cx| {
                    let next = (s.store.config.clamped_ui_font_size() + 1.0)
                        .round()
                        .clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
                    s.store.set_ui_font_size(next);
                    cx.notify();
                });
            },
            move |_, cx| {
                st_rst.update(cx, |s, cx| {
                    s.store.set_ui_font_size(UI_FONT_SIZE_DEFAULT);
                    cx.notify();
                });
            },
        ))
        .into_any_element()
}

fn render_ui_font_preview(
    resolved: &ResolvedUiTypography,
    locale: Locale,
    palette: &DesktopPalette,
) -> AnyElement {
    let meta_summary = if resolved.latin_is_fallback || resolved.cjk_is_fallback {
        match locale {
            Locale::ZhCn => format!(
                "首选西文: {} · 首选中文字体: {}（缺失字形由系统自动回退）",
                resolved.latin_display_name, resolved.cjk_display_name
            ),
            Locale::EnUs => format!(
                "Active Latin: {} · CJK fallback: {} (auto-fallback active)",
                resolved.latin_display_name, resolved.cjk_display_name
            ),
        }
    } else {
        match locale {
            Locale::ZhCn => format!(
                "当前生效：西文 {} · 中文 {}",
                resolved.latin_display_name, resolved.cjk_display_name
            ),
            Locale::EnUs => format!(
                "Active: Latin {} · CJK {}",
                resolved.latin_display_name, resolved.cjk_display_name
            ),
        }
    };

    let mut preview_box = v_flex()
        .id("set-ui-font-preview")
        .w_full()
        .p_3p5()
        .gap_2()
        .rounded_lg()
        .bg(palette.bg_canvas)
        .border_1()
        .border_color(palette.border_subtle)
        .font_family(resolved.primary_family.clone())
        .child(
            div()
                .text_size(palette.fonts.lg)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(palette.text_primary)
                .child("开始新的对话 · New conversation"),
        )
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_size(palette.fonts.body)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child("检查并审阅本地变更，核对测试输出与终端日志。"),
                )
                .child(
                    div()
                        .text_size(palette.fonts.sm)
                        .text_color(palette.text_secondary)
                        .child("Reviewing diff hunks in crates/desktop · Context usage: 42,831 / 200,000 tokens"),
                ),
        )
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child("ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 !@#$%&*()"),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child("中文排版：标点、数字、英文与汉字混合显示。正在读取 src/main.rs，共 12 个文件。"),
                ),
        )
        .child(
            div()
                .pt_1()
                .border_t_1()
                .border_color(palette.border_subtle)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(meta_summary),
        )
        .test_support();
    preview_box.text_style().font_fallbacks = resolved.gpui_font_fallbacks();

    v_flex()
        .pt_3p5()
        .pb_1()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(palette.fs(13.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(tr(locale, "Typography Preview", "字体预览")),
                )
                .when_some(resolved.limitation_note.clone(), |row, note| {
                    row.child(
                        div()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(note),
                    )
                }),
        )
        .child(preview_box)
        .into_any_element()
}
