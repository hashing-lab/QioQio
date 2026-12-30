//! Embedded right-dock Web Viewer settings section mounted inside `Settings -> General`.

use std::cell::Cell;
use std::rc::Rc;

use super::super::*;
use crate::domain::WebBackendKind;

pub(super) fn render_web_viewer_settings_section(
    app_state: &Entity<AppState>,
    custom_browser_path: Option<&Entity<InputState>>,
    clear_flag: Option<&Rc<Cell<bool>>>,
    palette: &DesktopPalette,
    cx: &App,
) -> AnyElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let web_cfg = store.config.web_viewer.clone();
    let detected_chromium =
        qioqio_tools::find_chromium_binary(web_cfg.custom_browser_path.as_deref());

    let selected_idx = match web_cfg.backend {
        WebBackendKind::Auto => 0,
        WebBackendKind::WkWebView => 1,
        WebBackendKind::Cdp => 2,
        WebBackendKind::StaticReader => 3,
    };

    let st_backend = app_state.clone();
    let st_incog = app_state.clone();
    let st_clear = app_state.clone();
    let clear_flag_btn = clear_flag.cloned();

    let detected_hint = match (&web_cfg.custom_browser_path, detected_chromium) {
        (Some(_), _) => tr(
            locale,
            "Using custom Chromium executable path.",
            "正在使用自定义 Chromium 路径。",
        )
        .to_owned(),
        (None, Some(_)) => tr(
            locale,
            "Auto-detected local Chromium when empty.",
            "留空时自动探测本地 Chromium。",
        )
        .to_owned(),
        (None, None) => tr(
            locale,
            "No local Chromium found (falls back to Static Reader on Linux).",
            "未检测到本地 Chromium（Linux 将回退静态阅读器）。",
        )
        .to_owned(),
    };

    div()
        .id("web-viewer-settings-section")
        .w_full()
        .child(
            settings_group_card(palette)
                // Row 1: Web engine selector
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Embedded Web Viewer", "内嵌网页浏览器")),
                                ),
                        )
                        .child(segmented_control(
                            "web-settings-backend-seg",
                            vec![
                                SegmentedOption {
                                    id: ElementId::Name("web-settings-backend-auto".into()),
                                    label: tr(locale, "Auto", "自动").into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("web-settings-backend-wkwebview".into()),
                                    label: "WKWebView".into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("web-settings-backend-cdp".into()),
                                    label: "CDP".into(),
                                    icon: None,
                                },
                                SegmentedOption {
                                    id: ElementId::Name("web-settings-backend-static_reader".into()),
                                    label: tr(locale, "Static", "静态").into(),
                                    icon: None,
                                },
                            ],
                            selected_idx,
                            ControlSize::Compact,
                            palette,
                            move |idx, _, cx| {
                                let next = match idx {
                                    1 => WebBackendKind::WkWebView,
                                    2 => WebBackendKind::Cdp,
                                    3 => WebBackendKind::StaticReader,
                                    _ => WebBackendKind::Auto,
                                };
                                st_backend.update(cx, |s, cx| {
                                    s.store.config.web_viewer.backend = next;
                                    s.store.sync_web_viewer_settings();
                                    let _ = s.store.config.save(&s.store.config_path);
                                    cx.notify();
                                });
                            },
                        )),
                )
                // Row 2: Custom Chromium path
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(palette.fs(13.5))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_primary)
                                        .child(tr(locale, "Chromium path", "Chromium 路径")),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .truncate()
                                        .child(detected_hint),
                                ),
                        )
                        .when_some(custom_browser_path.cloned(), |row, path_input| {
                            let st_apply = app_state.clone();
                            let in_apply = path_input.clone();
                            let st_reset = app_state.clone();
                            let in_reset = path_input.clone();
                            row.child(
                                h_flex()
                                    .w(px(280.0))
                                    .min_w_0()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .id("web-settings-browser-path")
                                            .flex_1()
                                            .min_w_0()
                                            .child(with_input_edit_context_menu(
                                                Input::new(&path_input).small().cleanable(true),
                                                &path_input,
                                                app_state,
                                            ))
                                            .test_support(),
                                    )
                                    .child(
                                        action_button(
                                            "web-settings-browser-apply",
                                            tr(locale, "Save path", "保存路径"),
                                            ControlTone::Secondary,
                                            ControlSize::Compact,
                                            palette,
                                        )
                                        .on_click(move |_, _, cx| {
                                            let raw = in_apply.read(cx).value().to_string();
                                            let trimmed = raw.trim().to_owned();
                                            st_apply.update(cx, |s, cx| {
                                                s.store.config.web_viewer.custom_browser_path =
                                                    (!trimmed.is_empty()).then_some(trimmed);
                                                s.store.sync_web_viewer_settings();
                                                let _ = s.store.config.save(&s.store.config_path);
                                                cx.notify();
                                            });
                                        }),
                                    )
                                    .when(web_cfg.custom_browser_path.is_some(), |r| {
                                        r.child(
                                            action_button(
                                                "web-settings-browser-clear",
                                                tr(locale, "Auto", "自动"),
                                                ControlTone::Ghost,
                                                ControlSize::Compact,
                                                palette,
                                            )
                                            .on_click(move |_, window, cx| {
                                                in_reset.update(cx, |i, cx| {
                                                    i.set_value("", window, cx);
                                                });
                                                st_reset.update(cx, |s, cx| {
                                                    s.store.config.web_viewer.custom_browser_path =
                                                        None;
                                                    s.store.sync_web_viewer_settings();
                                                    let _ =
                                                        s.store.config.save(&s.store.config_path);
                                                    cx.notify();
                                                });
                                            }),
                                        )
                                    }),
                            )
                        }),
                )
                // Row 3: Default incognito (standard right-aligned toggle row)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .py_2p5()
                        .gap_3()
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
                                        .child(tr(
                                            locale,
                                            "Default incognito for new web tabs",
                                            "新网页标签默认无痕",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Open new right-dock web preview tabs without persisted cookies.",
                                            "在右栏新建网页预览标签时不保留登录态与 Cookie。",
                                        )),
                                ),
                        )
                        .child(
                            Switch::new("web-settings-incognito")
                                .checked(web_cfg.default_incognito)
                                .on_click(move |v, _, cx| {
                                    st_incog.update(cx, |s, cx| {
                                        s.store.config.web_viewer.default_incognito = *v;
                                        s.store.sync_web_viewer_settings();
                                        let _ = s.store.config.save(&s.store.config_path);
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                // Row 4: Site data management (separated from incognito toggle)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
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
                                        .child(tr(locale, "Site Data", "站点数据")),
                                )
                                .child(
                                    div()
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(tr(
                                            locale,
                                            "Clear cookies, local storage, and cache stored by the embedded web preview.",
                                            "清除内嵌网页浏览器保存的 Cookie、本地存储与缓存。",
                                        )),
                                ),
                        )
                        .child(
                            action_button(
                                "web-settings-clear-data",
                                tr(locale, "Clear Site Data", "清除站点数据"),
                                ControlTone::Danger,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                if let Some(flag) = &clear_flag_btn {
                                    flag.set(true);
                                }
                                st_clear.update(cx, |s, cx| {
                                    s.store.clear_web_browsing_data();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .test_support()
        .into_any_element()
}
