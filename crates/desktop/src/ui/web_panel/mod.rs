//! Embedded right-dock Web Viewer GPUI chrome, viewport input bridge, and static reader host.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Bounds, ElementId, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ObjectFit, ParentElement as _, Pixels, Point, RenderImage, ScrollDelta, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, canvas, div, img, px,
};

use crate::domain::{
    WebBackendKind, WebInputEvent, WebLifecycleState, WebLoadStatus, WebModifiers, WebMouseButton,
    WebTabState,
};
use crate::i18n::{Locale, tr};
use crate::infra::web_viewer::WebViewerCommand;
use crate::infra::web_viewer_macos::WkWebViewHost;
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label};
use crate::ui::document_preview::DocumentPreview;
use crate::ui::shell::DesktopShell;

mod console_drawer;
mod toolbar;

use console_drawer::render_console_drawer;
use toolbar::render_web_toolbar;

pub(crate) struct WebPanelInputs<'a> {
    pub shell: &'a Entity<DesktopShell>,
    pub app_state: &'a Entity<AppState>,
    pub address_input: &'a Entity<InputState>,
    pub viewport_focus: &'a FocusHandle,
    pub viewport_bounds: &'a Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub live_frame: Option<Arc<RenderImage>>,
    pub cached_snapshot_image: Option<Arc<RenderImage>>,
    pub effective_backend: WebBackendKind,
    pub occluded: bool,
    pub web_expanded: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_web_panel(
    inputs: WebPanelInputs<'_>,
    palette: &DesktopPalette,
    locale: Locale,
    window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &inputs.app_state.read(cx).store;
    let round_bl = inputs.web_expanded && !store.sidebar_open;
    let Some(tab) = store.active_web_tab().cloned() else {
        let st_new = inputs.app_state.clone();
        return crate::ui::controls::round_window_bottom_corners(
            v_flex()
                .id("web-panel-empty")
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .gap_3()
                .bg(palette.bg_canvas),
            round_bl,
            true,
            window,
            cx,
        )
            .child(
                Icon::new(LucideIcon::Globe)
                    .size(palette.icon(28.0))
                    .text_color(palette.text_muted),
            )
            .child(
                div()
                    .text_size(palette.fonts.sm)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "No web page open in this conversation.",
                        "当前对话尚未打开网页标签页。",
                    )),
            )
            .child(
                action_button(
                    "web-empty-new-tab",
                    tr(locale, "New web tab", "新建网页标签"),
                    ControlTone::Primary,
                    ControlSize::Default,
                    palette,
                )
                .icon(Icon::new(LucideIcon::Plus).size(palette.controls.icon_sm))
                .on_click(move |_, _, cx| {
                    st_new.update(cx, |s, cx| {
                        s.store.create_blank_web_tab();
                        cx.notify();
                    });
                }),
            )
            .test_support()
            .into_any_element();
    };

    let tab_id = tab.id.clone();
    let viewport = render_web_viewport(&inputs, &tab, palette, locale);

    crate::ui::controls::round_window_bottom_corners(
        v_flex()
            .id(ElementId::Name(format!("web-panel-{tab_id}").into()))
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.bg_canvas),
        round_bl,
        true,
        window,
        cx,
    )
        .child(render_web_toolbar(
            inputs.shell,
            inputs.app_state,
            inputs.address_input,
            &tab,
            inputs.web_expanded,
            palette,
            locale,
            cx,
        ))
        .child(viewport)
        .when(tab.console_drawer_open, |col| {
            col.child(render_console_drawer(
                inputs.app_state,
                &tab,
                palette,
                locale,
                round_bl,
                window,
                cx,
            ))
        })
        .test_support()
        .into_any_element()
}

fn render_web_viewport(
    inputs: &WebPanelInputs<'_>,
    tab: &WebTabState,
    palette: &DesktopPalette,
    locale: Locale,
) -> gpui_kit::AnyElement {
    let tab_id = tab.id.clone();
    let url = tab.url.clone();

    if let WebLoadStatus::BlockedUrl { reason } = &tab.load_status {
        return render_blocked_banner(reason, palette, locale).into_any_element();
    }

    if matches!(
        tab.lifecycle,
        WebLifecycleState::Dormant | WebLifecycleState::Hibernated
    ) {
        return render_hibernated_card(
            inputs.app_state,
            tab,
            inputs.cached_snapshot_image.clone(),
            palette,
            locale,
        )
        .into_any_element();
    }

    match &tab.load_status {
        WebLoadStatus::BlockedUrl { .. } => unreachable!(),
        WebLoadStatus::MissingBrowser { guidance } => {
            return render_missing_browser_card(
                inputs.app_state,
                &tab_id,
                &url,
                guidance,
                palette,
                locale,
            )
            .into_any_element();
        }
        WebLoadStatus::StaticFallback => {
            if let Some(doc) = &tab.static_document {
                return render_static_reader_view(
                    inputs.shell,
                    inputs.app_state,
                    &tab_id,
                    doc,
                    palette,
                    locale,
                )
                .into_any_element();
            }
        }
        WebLoadStatus::Error { message } => {
            return render_error_card(
                inputs.shell,
                inputs.app_state,
                &tab_id,
                &url,
                message,
                palette,
                locale,
            )
            .into_any_element();
        }
        WebLoadStatus::Idle | WebLoadStatus::Loading | WebLoadStatus::Ready => {
            if let Some(doc) = &tab.static_document
                && inputs.effective_backend == WebBackendKind::StaticReader
            {
                return render_static_reader_view(
                    inputs.shell,
                    inputs.app_state,
                    &tab_id,
                    doc,
                    palette,
                    locale,
                )
                .into_any_element();
            }
        }
    }

    if tab.url.trim().is_empty() && matches!(tab.load_status, WebLoadStatus::Idle) {
        return render_blank_tab_card(palette, locale).into_any_element();
    }

    let use_native_wkwebview =
        WkWebViewHost::is_supported() && inputs.effective_backend == WebBackendKind::WkWebView;

    if use_native_wkwebview {
        if inputs.occluded {
            return render_occluded_placeholder(
                tab,
                inputs.cached_snapshot_image.clone(),
                palette,
                locale,
            )
            .into_any_element();
        }
        return render_native_wkwebview_slot(
            inputs.app_state,
            inputs.viewport_bounds,
            tab.is_loading,
            palette,
            locale,
        )
        .into_any_element();
    }

    render_cdp_stream_viewport(
        inputs.app_state,
        inputs.viewport_focus,
        inputs.viewport_bounds,
        tab,
        inputs.live_frame.clone(),
        palette,
        locale,
    )
    .into_any_element()
}

fn render_blocked_banner(
    reason: &str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    v_flex()
        .id("web-blocked-banner")
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .gap_3()
        .child(
            v_flex()
                .max_w(px(460.0))
                .w_full()
                .p_4()
                .gap_2()
                .rounded(palette.controls.radius_lg)
                .bg(palette.danger_soft)
                .border_1()
                .border_color(palette.danger.opacity(0.4))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::ShieldAlert)
                                .size(palette.icon(16.0))
                                .text_color(palette.danger),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.danger)
                                .child(tr(
                                    locale,
                                    "Blocked URL scheme",
                                    "已拦截不安全的 URL 协议",
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_primary)
                        .child(reason.to_owned()),
                )
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .text_color(palette.text_muted)
                        .child(tr(
                            locale,
                            "Only http:// and https:// top-level URLs (including localhost and 127.0.0.1) are permitted.",
                            "仅允许访问 http:// 与 https:// 顶层网址（含 localhost 与 127.0.0.1）。",
                        )),
                ),
        )
        .test_support()
}

fn render_missing_browser_card(
    app_state: &Entity<AppState>,
    tab_id: &str,
    url: &str,
    guidance: &str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_static = app_state.clone();
    let id_static = tab_id.to_owned();
    let url_static = url.to_owned();
    let st_ext = app_state.clone();
    let id_ext = tab_id.to_owned();

    v_flex()
        .id("web-missing-browser-card")
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            v_flex()
                .max_w(px(500.0))
                .w_full()
                .p_5()
                .gap_3()
                .map(|c| crate::ui::controls::style_surface_card(c, palette))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::TriangleAlert)
                                .size(palette.icon(18.0))
                                .text_color(palette.warning),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(
                                    locale,
                                    "Compatible Chromium browser not found",
                                    "未检测到兼容的 Chromium 浏览器",
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(guidance.to_owned()),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action_button(
                                "web-fallback-static-reader",
                                tr(locale, "Load static reader", "以静态阅读器加载"),
                                ControlTone::Primary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(Icon::new(LucideIcon::FileText).size(palette.controls.icon_sm))
                            .on_click(move |_, _, cx| {
                                st_static.update(cx, |s, cx| {
                                    if let Some(tab) = s.store.web_tabs.get_mut(&id_static) {
                                        tab.is_loading = true;
                                        tab.load_status = WebLoadStatus::Loading;
                                        tab.active_backend = Some(WebBackendKind::StaticReader);
                                    }
                                    s.store.web_runtime.send(WebViewerCommand::LoadStaticReader {
                                        tab_id: id_static.clone(),
                                        url: url_static.clone(),
                                    });
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "web-fallback-external",
                                tr(locale, "Open in system browser", "在系统浏览器中打开"),
                                ControlTone::Secondary,
                                ControlSize::Default,
                                palette,
                            )
                            .icon(
                                Icon::new(LucideIcon::ExternalLink).size(palette.controls.icon_sm),
                            )
                            .on_click(move |_, _, cx| {
                                st_ext.update(cx, |s, cx| {
                                    s.store.open_web_tab_in_system_browser(&id_ext);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .test_support()
}

fn render_static_reader_view(
    shell: &Entity<DesktopShell>,
    app_state: &Entity<AppState>,
    tab_id: &str,
    doc: &crate::domain::StaticWebDocument,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_ext = app_state.clone();
    let id_ext = tab_id.to_owned();
    let sh_retry = shell.clone();
    let id_retry = tab_id.to_owned();
    let url_retry = doc.url.clone();

    let actions = h_flex()
        .items_center()
        .gap_1()
        .child(
            action_button(
                "web-static-retry",
                tr(locale, "Reload live", "重新实时加载"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .on_click(move |_, window, cx| {
                sh_retry.update(cx, |sh, cx| {
                    sh.web_navigate_active(&id_retry, &url_retry, window, cx);
                });
            }),
        )
        .child(
            action_button(
                "web-static-external",
                tr(locale, "System browser", "外部打开"),
                ControlTone::Ghost,
                ControlSize::Compact,
                palette,
            )
            .icon(Icon::new(LucideIcon::ExternalLink).size(palette.controls.icon_sm))
            .on_click(move |_, _, cx| {
                st_ext.update(cx, |s, cx| {
                    s.store.open_web_tab_in_system_browser(&id_ext);
                    cx.notify();
                });
            }),
        )
        .into_any_element();

    v_flex()
        .id("web-static-reader-view")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .size_full()
        .overflow_hidden()
        .child(DocumentPreview {
            dock: None,
            dock_mode: None,
            actions: Some(actions),
            surface: "web-static",
            path: doc.url.clone(),
            ext: if doc.is_html {
                "html".to_owned()
            } else {
                "txt".to_owned()
            },
            content: doc.content.clone(),
            truncated: doc.truncated,
            locale,
            palette: *palette,
        })
        .test_support()
}

fn render_error_card(
    shell: &Entity<DesktopShell>,
    app_state: &Entity<AppState>,
    tab_id: &str,
    url: &str,
    message: &str,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let sh_retry = shell.clone();
    let id_retry = tab_id.to_owned();
    let st_static = app_state.clone();
    let id_static = tab_id.to_owned();
    let url_static = url.to_owned();
    let st_ext = app_state.clone();
    let id_ext = tab_id.to_owned();

    v_flex()
        .id("web-error-card")
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            v_flex()
                .max_w(px(480.0))
                .w_full()
                .p_5()
                .gap_3()
                .map(|c| crate::ui::controls::style_surface_card(c, palette))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(LucideIcon::TriangleAlert)
                                .size(palette.icon(16.0))
                                .text_color(palette.danger),
                        )
                        .child(
                            div()
                                .text_size(palette.fonts.sm)
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(tr(locale, "Page failed to load", "页面加载失败")),
                        ),
                )
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(message.to_owned()),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action_button(
                                "web-error-retry",
                                tr(locale, "Reload page", "重新加载"),
                                ControlTone::Primary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                let id = id_retry.clone();
                                sh_retry.update(cx, |sh, cx| sh.web_reload_or_stop(&id, cx));
                            }),
                        )
                        .child(
                            action_button(
                                "web-fallback-static-reader",
                                tr(locale, "Load static reader", "静态阅读器"),
                                ControlTone::Secondary,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_static.update(cx, |s, cx| {
                                    if let Some(tab) = s.store.web_tabs.get_mut(&id_static) {
                                        tab.is_loading = true;
                                        tab.load_status = WebLoadStatus::Loading;
                                        tab.active_backend = Some(WebBackendKind::StaticReader);
                                    }
                                    s.store.web_runtime.send(WebViewerCommand::LoadStaticReader {
                                        tab_id: id_static.clone(),
                                        url: url_static.clone(),
                                    });
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            action_button(
                                "web-fallback-external",
                                tr(locale, "Open in system browser", "系统浏览器打开"),
                                ControlTone::Ghost,
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st_ext.update(cx, |s, cx| {
                                    s.store.open_web_tab_in_system_browser(&id_ext);
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .test_support()
}

fn render_hibernated_card(
    app_state: &Entity<AppState>,
    tab: &WebTabState,
    snapshot: Option<Arc<RenderImage>>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let st_resume = app_state.clone();
    let id_resume = tab.id.clone();
    let badge = if tab.lifecycle == WebLifecycleState::Dormant {
        tr(locale, "Paused until opened", "待打开时加载")
    } else {
        tr(locale, "Paused to save memory", "已暂停以节省内存")
    };

    v_flex()
        .id("web-hibernated-card")
        .relative()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            st_resume.update(cx, |s, cx| {
                s.store.activate_web_tab(&id_resume);
                cx.notify();
            });
        })
        .when_some(snapshot, |root, snap| {
            root.child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(0.35)
                    .child(img(snap).size_full().object_fit(ObjectFit::Cover)),
            )
        })
        .child(
            v_flex()
                .max_w(px(420.0))
                .p_5()
                .gap_2()
                .items_center()
                .map(|c| crate::ui::controls::style_floating_panel(c, palette))
                .child(
                    inline_label(badge, palette.fonts.micro, palette)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.accent),
                )
                .child(
                    div()
                        .max_w(px(360.0))
                        .truncate()
                        .text_size(palette.fonts.sm)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(tab.display_title().to_owned()),
                )
                .when(!tab.url.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .max_w(px(360.0))
                            .truncate()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tab.url.clone()),
                    )
                })
                .child(
                    div()
                        .pt_1()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(tr(locale, "Click anywhere to load live page", "点击任意位置恢复加载网页")),
                ),
        )
        .test_support()
}

fn render_blank_tab_card(palette: &DesktopPalette, locale: Locale) -> impl IntoElement {
    v_flex()
        .id("web-blank-tab-card")
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .p_6()
        .gap_2()
        .child(
            Icon::new(LucideIcon::Globe)
                .size(palette.icon(24.0))
                .text_color(palette.text_muted),
        )
        .child(
            div()
                .text_size(palette.fonts.sm)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(tr(locale, "Enter a URL to browse", "输入网址开始浏览")),
        )
        .child(
            div()
                .text_size(palette.fonts.xs)
                .text_color(palette.text_muted)
                .child(tr(
                    locale,
                    "Supports http:// and https:// (e.g. localhost:3000 or https://example.com)",
                    "支持 http:// 与 https://（例如 localhost:3000 或 https://example.com）",
                )),
        )
        .test_support()
}

fn render_occluded_placeholder(
    tab: &WebTabState,
    snapshot: Option<Arc<RenderImage>>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    v_flex()
        .id("web-occluded-placeholder")
        .relative()
        .flex_1()
        .size_full()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .when_some(snapshot, |root, snap| {
            root.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(img(snap).size_full().object_fit(ObjectFit::Contain)),
            )
        })
        .when(tab.last_snapshot_png.is_none(), |root| {
            root.child(
                v_flex()
                    .max_w(px(380.0))
                    .p_4()
                    .gap_1p5()
                    .items_center()
                    .map(|c| crate::ui::controls::style_surface_card(c, palette))
                    .child(
                        div()
                            .max_w(px(340.0))
                            .truncate()
                            .text_size(palette.fonts.sm)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(palette.text_primary)
                            .child(tab.display_title().to_owned()),
                    )
                    .child(
                        div()
                            .max_w(px(340.0))
                            .truncate()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(tab.url.clone()),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_secondary)
                            .child(tr(
                                locale,
                                "Paused while overlay is open",
                                "弹窗显示中，网页视图已暂停避让",
                            )),
                    ),
            )
        })
        .test_support()
}

fn render_native_wkwebview_slot(
    app_state: &Entity<AppState>,
    viewport_bounds: &Rc<RefCell<Option<Bounds<Pixels>>>>,
    is_loading: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let bounds_cell = Rc::clone(viewport_bounds);
    let st_resize = app_state.clone();
    div()
        .id("web-native-viewport")
        .relative()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(
            canvas(
                move |bounds, window, cx| {
                    *bounds_cell.borrow_mut() = Some(bounds);
                    let w = f32::from(bounds.size.width).round().max(120.0) as u32;
                    let h = f32::from(bounds.size.height).round().max(120.0) as u32;
                    let scale = window.scale_factor();
                    st_resize.update(cx, |s, _| {
                        s.store.set_web_viewport_bounds(w, h, scale);
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .when(is_loading, |el| {
            el.child(
                div()
                    .p_3()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_muted)
                    .child(tr(locale, "Loading…", "正在加载…")),
            )
        })
        .test_support()
}

fn render_cdp_stream_viewport(
    app_state: &Entity<AppState>,
    viewport_focus: &FocusHandle,
    viewport_bounds: &Rc<RefCell<Option<Bounds<Pixels>>>>,
    tab: &WebTabState,
    live_frame: Option<Arc<RenderImage>>,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let tab_id = tab.id.clone();
    let bounds_measure = Rc::clone(viewport_bounds);
    let st_resize = app_state.clone();

    let st_down_l = app_state.clone();
    let id_down_l = tab_id.clone();
    let b_down_l = Rc::clone(viewport_bounds);
    let fh_down_l = viewport_focus.clone();

    let st_down_m = app_state.clone();
    let id_down_m = tab_id.clone();
    let b_down_m = Rc::clone(viewport_bounds);

    let st_down_r = app_state.clone();
    let id_down_r = tab_id.clone();
    let b_down_r = Rc::clone(viewport_bounds);

    let st_up_l = app_state.clone();
    let id_up_l = tab_id.clone();
    let b_up_l = Rc::clone(viewport_bounds);

    let st_up_m = app_state.clone();
    let id_up_m = tab_id.clone();
    let b_up_m = Rc::clone(viewport_bounds);

    let st_up_r = app_state.clone();
    let id_up_r = tab_id.clone();
    let b_up_r = Rc::clone(viewport_bounds);

    let st_move = app_state.clone();
    let id_move = tab_id.clone();
    let b_move = Rc::clone(viewport_bounds);

    let st_wheel = app_state.clone();
    let id_wheel = tab_id.clone();
    let b_wheel = Rc::clone(viewport_bounds);

    let st_key_down = app_state.clone();
    let id_key_down = tab_id.clone();
    let fh_key_down = viewport_focus.clone();

    let st_key_up = app_state.clone();
    let id_key_up = tab_id;
    let fh_key_up = viewport_focus.clone();

    div()
        .id("web-live-viewport")
        .relative()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .track_focus(viewport_focus)
        .child(
            canvas(
                move |bounds, window, cx| {
                    *bounds_measure.borrow_mut() = Some(bounds);
                    let w = f32::from(bounds.size.width).round().max(120.0) as u32;
                    let h = f32::from(bounds.size.height).round().max(120.0) as u32;
                    let scale = window.scale_factor();
                    st_resize.update(cx, |s, _| {
                        s.store.set_web_viewport_bounds(w, h, scale);
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .when_some(live_frame.clone(), |el, frame| {
            el.child(img(frame).size_full().object_fit(ObjectFit::Contain))
        })
        .when(live_frame.is_none(), |el| {
            el.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::Globe)
                            .size(palette.icon(22.0))
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .text_size(palette.fonts.xs)
                            .text_color(palette.text_muted)
                            .child(if tab.is_loading {
                                tr(locale, "Starting browser session…", "正在启动网页会话…")
                            } else {
                                tr(locale, "Waiting for page frame…", "等待页面画面…")
                            }),
                    ),
            )
        })
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            window.focus(&fh_down_l, cx);
            let (x, y) = local_xy(ev.position, &b_down_l);
            let mods = map_modifiers(ev.modifiers);
            st_down_l.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_down_l,
                    WebInputEvent::MouseDown {
                        x,
                        y,
                        button: WebMouseButton::Left,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_down(MouseButton::Middle, move |ev: &MouseDownEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_down_m);
            let mods = map_modifiers(ev.modifiers);
            st_down_m.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_down_m,
                    WebInputEvent::MouseDown {
                        x,
                        y,
                        button: WebMouseButton::Middle,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_down_r);
            let mods = map_modifiers(ev.modifiers);
            st_down_r.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_down_r,
                    WebInputEvent::MouseDown {
                        x,
                        y,
                        button: WebMouseButton::Right,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_up(MouseButton::Left, move |ev: &MouseUpEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_up_l);
            let mods = map_modifiers(ev.modifiers);
            st_up_l.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_up_l,
                    WebInputEvent::MouseUp {
                        x,
                        y,
                        button: WebMouseButton::Left,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_up(MouseButton::Middle, move |ev: &MouseUpEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_up_m);
            let mods = map_modifiers(ev.modifiers);
            st_up_m.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_up_m,
                    WebInputEvent::MouseUp {
                        x,
                        y,
                        button: WebMouseButton::Middle,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_up_r);
            let mods = map_modifiers(ev.modifiers);
            st_up_r.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_up_r,
                    WebInputEvent::MouseUp {
                        x,
                        y,
                        button: WebMouseButton::Right,
                        click_count: ev.click_count as i32,
                        modifiers: mods,
                    },
                );
            });
        })
        .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_move);
            let mods = map_modifiers(ev.modifiers);
            st_move.update(cx, |s, _| {
                s.store
                    .send_web_input(&id_move, WebInputEvent::MouseMove { x, y, modifiers: mods });
            });
        })
        .on_scroll(move |ev: &ScrollEvent, _, cx| {
            let (x, y) = local_xy(ev.position, &b_wheel);
            let (dx, dy) = match ev.delta {
                ScrollDelta::Pixels(pt) => (f64::from(f32::from(pt.x)), f64::from(f32::from(pt.y))),
                ScrollDelta::Lines(pt) => (f64::from(pt.x) * 40.0, f64::from(pt.y) * 40.0),
            };
            let mods = map_modifiers(ev.modifiers);
            st_wheel.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_wheel,
                    WebInputEvent::Wheel {
                        x,
                        y,
                        delta_x: -dx,
                        delta_y: -dy,
                        modifiers: mods,
                    },
                );
            });
            cx.stop_propagation();
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if !fh_key_down.is_focused(window) {
                return;
            }
            let mods_raw = ev.keystroke.modifiers;
            let primary_mod = mods_raw.platform || mods_raw.control;
            let is_global_shortcut = ev.keystroke.key == "escape"
                || (primary_mod
                    && !mods_raw.alt
                    && matches!(ev.keystroke.key.as_str(), "k" | "," | "b" | "j"))
                || (primary_mod && mods_raw.shift && ev.keystroke.key == "d");
            if is_global_shortcut {
                return;
            }
            let (key, code, text) = map_keystroke(&ev.keystroke);
            let mods = map_modifiers(ev.keystroke.modifiers);
            st_key_down.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_key_down,
                    WebInputEvent::KeyDown {
                        key,
                        code,
                        text,
                        modifiers: mods,
                    },
                );
            });
            cx.stop_propagation();
        })
        .on_key_up(move |ev: &KeyUpEvent, window, cx| {
            if !fh_key_up.is_focused(window) {
                return;
            }
            let (key, code, _) = map_keystroke(&ev.keystroke);
            let mods = map_modifiers(ev.keystroke.modifiers);
            st_key_up.update(cx, |s, _| {
                s.store.send_web_input(
                    &id_key_up,
                    WebInputEvent::KeyUp {
                        key,
                        code,
                        modifiers: mods,
                    },
                );
            });
        })
        .test_support()
}

fn local_xy(position: Point<Pixels>, bounds: &Rc<RefCell<Option<Bounds<Pixels>>>>) -> (f64, f64) {
    let Some(b) = *bounds.borrow() else {
        return (
            f64::from(f32::from(position.x).max(0.0)),
            f64::from(f32::from(position.y).max(0.0)),
        );
    };
    let lx = (f32::from(position.x) - f32::from(b.origin.x)).max(0.0);
    let ly = (f32::from(position.y) - f32::from(b.origin.y)).max(0.0);
    (f64::from(lx), f64::from(ly))
}

fn map_modifiers(m: Modifiers) -> WebModifiers {
    WebModifiers {
        alt: m.alt,
        control: m.control,
        meta: m.platform,
        shift: m.shift,
    }
}

fn map_keystroke(k: &Keystroke) -> (String, String, Option<String>) {
    let raw = k.key.as_str();
    let (key, code) = match raw {
        "enter" => ("Enter".to_owned(), "Enter".to_owned()),
        "backspace" => ("Backspace".to_owned(), "Backspace".to_owned()),
        "tab" => ("Tab".to_owned(), "Tab".to_owned()),
        "escape" => ("Escape".to_owned(), "Escape".to_owned()),
        "space" | " " => (" ".to_owned(), "Space".to_owned()),
        "delete" => ("Delete".to_owned(), "Delete".to_owned()),
        "left" => ("ArrowLeft".to_owned(), "ArrowLeft".to_owned()),
        "right" => ("ArrowRight".to_owned(), "ArrowRight".to_owned()),
        "up" => ("ArrowUp".to_owned(), "ArrowUp".to_owned()),
        "down" => ("ArrowDown".to_owned(), "ArrowDown".to_owned()),
        "home" => ("Home".to_owned(), "Home".to_owned()),
        "end" => ("End".to_owned(), "End".to_owned()),
        "pageup" => ("PageUp".to_owned(), "PageUp".to_owned()),
        "pagedown" => ("PageDown".to_owned(), "PageDown".to_owned()),
        other => {
            let key_str = k
                .key_char
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(other)
                .to_owned();
            let code_str = if other.len() == 1 {
                let ch = other.chars().next().unwrap_or(' ');
                if ch.is_ascii_alphabetic() {
                    format!("Key{}", ch.to_ascii_uppercase())
                } else if ch.is_ascii_digit() {
                    format!("Digit{ch}")
                } else {
                    other.to_owned()
                }
            } else {
                other.to_owned()
            };
            (key_str, code_str)
        }
    };
    let text = if k.modifiers.control || k.modifiers.platform || k.modifiers.alt {
        None
    } else if raw == "enter" {
        Some("\r".to_owned())
    } else if raw == "space" {
        Some(" ".to_owned())
    } else {
        k.key_char
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| (raw.chars().count() == 1).then(|| raw.to_owned()))
    };
    (key, code, text)
}
