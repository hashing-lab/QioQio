//! Embedded right-dock Web Viewer settings section mounted inside `Settings -> General`.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::dialog::DialogEntrance;

use super::super::*;
use crate::domain::WebBackendKind;

struct ChromiumProbeCache {
    custom_path: Option<String>,
    manual_gen: u64,
    detected: Option<PathBuf>,
}

static CHROMIUM_PROBE_CACHE: OnceLock<Mutex<Option<ChromiumProbeCache>>> = OnceLock::new();
static CHROMIUM_PROBE_GEN: AtomicU64 = AtomicU64::new(0);

fn find_chromium_binary_cached(custom_path: Option<&str>) -> Option<PathBuf> {
    let manual_gen = CHROMIUM_PROBE_GEN.load(Ordering::Relaxed);
    let custom_owned = custom_path.map(str::to_owned);
    let cache = CHROMIUM_PROBE_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(entry) = guard.as_ref()
        && entry.custom_path == custom_owned
        && entry.manual_gen == manual_gen
    {
        return entry.detected.clone();
    }
    let detected = qioqio_tools::find_chromium_binary(custom_path);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(ChromiumProbeCache {
            custom_path: custom_owned,
            manual_gen,
            detected: detected.clone(),
        });
    }
    detected
}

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
        find_chromium_binary_cached(web_cfg.custom_browser_path.as_deref());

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

    let custom_path_invalid = web_cfg.custom_browser_path.is_some() && detected_chromium.is_none();
    let detected_hint = match (&web_cfg.custom_browser_path, detected_chromium) {
        (Some(_), Some(_)) => tr(
            locale,
            "Using custom Chromium executable path.",
            "正在使用自定义 Chromium 路径。",
        )
        .to_owned(),
        (Some(_), None) => tr(
            locale,
            "Custom Chromium path not found or not executable; CDP preview will fall back to Static Reader.",
            "自定义 Chromium 路径不存在或不可执行，CDP 预览将回退静态阅读器。",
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
                        .flex_wrap()
                        .py_2p5()
                        .gap_3()
                        .justify_between()
                        .items_center()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px(180.0))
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
                                        .text_color(if custom_path_invalid {
                                            palette.warning
                                        } else {
                                            palette.text_muted
                                        })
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
                                    .flex_1()
                                    .min_w(px(220.0))
                                    .max_w(px(360.0))
                                    .flex_wrap()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .id("web-settings-browser-path")
                                            .flex_1()
                                            .min_w(px(140.0))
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
                                            CHROMIUM_PROBE_GEN.fetch_add(1, Ordering::Relaxed);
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
                                                CHROMIUM_PROBE_GEN.fetch_add(1, Ordering::Relaxed);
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
                        .child({
                            let pal_confirm = *palette;
                            action_button(
                                "web-settings-clear-data",
                                tr(locale, "Clear Site Data", "清除站点数据"),
                                ControlTone::Danger,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, window, cx| {
                                if window.has_active_dialog(cx) {
                                    return;
                                }
                                let st_ok = st_clear.clone();
                                let flag_ok = clear_flag_btn.clone();
                                window.open_alert_dialog(cx, move |dialog, _, _| {
                                    let st_run = st_ok.clone();
                                    let flag_run = flag_ok.clone();
                                    dialog
                                        .title(tr(
                                            locale,
                                            "Clear embedded Web Viewer site data?",
                                            "清除内嵌网页浏览器站点数据？",
                                        ))
                                        .entrance(DialogEntrance::None)
                                        .centered()
                                        .on_ok(|_, _, _| false)
                                        .child(
                                            div()
                                                .text_size(pal_confirm.fonts.xs)
                                                .text_color(pal_confirm.text_secondary)
                                                .child(tr(
                                                    locale,
                                                    "This removes all cookies, local storage, cached snapshots, and login sessions saved by the embedded Web Viewer.",
                                                    "此操作将永久删除内嵌网页浏览器保存的全部 Cookie、本地存储、缓存快照与登录会话。",
                                                )),
                                        )
                                        .footer(
                                            h_flex()
                                                .w_full()
                                                .justify_end()
                                                .gap_2()
                                                .child(
                                                    action_button(
                                                        "web-settings-clear-data-cancel",
                                                        tr(locale, "Cancel", "取消"),
                                                        ControlTone::Ghost,
                                                        ControlSize::Default,
                                                        &pal_confirm,
                                                    )
                                                    .on_click(|_, window, cx| {
                                                        window.close_dialog(cx)
                                                    }),
                                                )
                                                .child(
                                                    action_button(
                                                        "web-settings-clear-data-confirm",
                                                        tr(
                                                            locale,
                                                            "Clear Site Data",
                                                            "确认清除",
                                                        ),
                                                        ControlTone::Danger,
                                                        ControlSize::Default,
                                                        &pal_confirm,
                                                    )
                                                    .on_click(move |_, window, cx| {
                                                        if let Some(flag) = &flag_run {
                                                            flag.set(true);
                                                        }
                                                        st_run.update(cx, |s, cx| {
                                                            s.store.clear_web_browsing_data();
                                                            cx.notify();
                                                        });
                                                        window.close_dialog(cx);
                                                    }),
                                                ),
                                        )
                                });
                            })
                        }),
                ),
        )
        .test_support()
        .into_any_element()
}
