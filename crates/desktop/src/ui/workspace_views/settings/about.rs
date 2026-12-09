use gpui_kit::img;

use super::super::*;
use crate::ui::rail::brand_logo_path;

/// Settings -> About / 关于 tab displaying application version, build metadata, and runtime info.
pub(super) fn render_settings_about_tab(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let locale = app_state.read(cx).store.active_locale();
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let version_for_copy = version.clone();
    let pkg_name = env!("CARGO_PKG_NAME");
    let platform = format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH);
    let logo_path = brand_logo_path();
    let st_copy = app_state.clone();

    v_flex()
        .gap_6()
        .child(flat_section_heading(
            tr(locale, "About", "关于"),
            Some(tr(
                locale,
                "Application version, build target, and runtime environment.",
                "应用版本、构建目标与运行环境信息。",
            )),
            palette,
        ))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .py_3p5()
                .gap_3p5()
                .items_center()
                .justify_between()
                .border_t_1()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .w(px(36.0))
                                .h(px(36.0))
                                .flex_shrink_0()
                                .rounded_lg()
                                .overflow_hidden()
                                .child(img(logo_path).size(px(36.0))),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(palette.fonts.body)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.text_primary)
                                        .child("QioQio Desktop"),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Pure Rust GPUI Agent Workbench",
                                            "纯 Rust GPUI 智能体工作台",
                                        )),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("set-about-version")
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(palette.bg_surface)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(version.clone())
                                .test_support(),
                        )
                        .child(
                            action_button(
                                "set-about-copy-version",
                                tr(locale, "Copy", "复制"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::Copy))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    version_for_copy.clone(),
                                ));
                                st_copy.update(cx, |s, cx| {
                                    s.store.push_toast(
                                        ToastLevel::Info,
                                        tr(locale, "Copied version", "已复制版本号"),
                                        Some(version_for_copy.clone()),
                                    );
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(
            settings_group_card(palette)
                .child(flat_info_row(
                    tr(locale, "Version", "版本号"),
                    &version,
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Package", "组件包"),
                    pkg_name,
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "Platform", "运行平台"),
                    &platform,
                    palette,
                ))
                .child(flat_info_row(
                    tr(locale, "UI Engine", "界面引擎"),
                    tr(locale, "GPUI (Pure Rust Native)", "GPUI（纯 Rust 原生渲染）"),
                    palette,
                )),
        )
        .into_any_element()
}
