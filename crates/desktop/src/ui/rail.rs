use std::path::PathBuf;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{Icon, h_flex, v_flex, window_corner_radii};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};

use crate::state::{AppState, PrimaryMode};
use crate::theme::DesktopPalette;
use crate::ui::window_drag::{WindowDragHeader, use_unified_top_titlebar};

pub(crate) fn brand_logo_path() -> PathBuf {
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons/icon.png");
    if local.exists() {
        return local;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(macos_dir) = exe.parent()
    {
        let bundle_res = macos_dir.join("../Resources/icon.png");
        if bundle_res.exists() {
            return bundle_res;
        }
    }
    local
}

/// Calm 48px primary Icon Rail (single primary switcher — zero duplication in TitleBar).
///
/// Top: official unredrawn QioQio Cat-Q mark + `Workspace` / `Resources` / `Integrations`.
/// Bottom-pinned: `Settings`. Approvals stay in the TitleBar trigger + drawer + in-session HITL.
pub fn render_primary_rail(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let active = app_state.read(cx).store.primary_mode;
    let logo_path = brand_logo_path();

    let top_modes = [
        (PrimaryMode::Workspace, LucideIcon::SquareTerminal, "Workspace"),
        (PrimaryMode::Resources, LucideIcon::Cpu, "Resources"),
        (PrimaryMode::Integrations, LucideIcon::Blocks, "Integrations"),
    ];

    let rail_item = |mode: PrimaryMode, icon: LucideIcon, label: &'static str| {
        let selected = active == mode;
        let st = app_state.clone();
        div()
            .id(ElementId::Name(format!("rail-mode-{label}").into()))
            .cursor_pointer()
            .w(px(34.0))
            .h(px(34.0))
            .rounded_md()
            .flex()
            .items_center()
            .justify_center()
            .bg(if selected {
                palette.bg_row_active
            } else {
                gpui_kit::transparent_black()
            })
            .hover(|s| {
                if selected {
                    s
                } else {
                    s.bg(palette.bg_row_hover)
                }
            })
            .on_click(move |_, _, cx| {
                st.update(cx, |s, cx| {
                    s.store.primary_mode = mode;
                    if mode == PrimaryMode::Resources {
                        s.scan_local_credentials(cx);
                    }
                    if s.store.http_client.gateway_config().is_some() {
                        match mode {
                            PrimaryMode::Resources => {
                                s.refresh_gateway_providers(cx);
                                s.refresh_gateway_control(cx);
                            }
                            PrimaryMode::Integrations => {
                                s.refresh_gateway_integrations(cx);
                            }
                            PrimaryMode::Settings => {
                                s.refresh_gateway_control(cx);
                            }
                            PrimaryMode::Workspace
                            | PrimaryMode::CallTrace
                            | PrimaryMode::Schedules
                            | PrimaryMode::RemoteAccess
                            | PrimaryMode::FactCloud
                            | PrimaryMode::Assets => {}
                        }
                    }
                    cx.notify();
                });
            })
            .child(
                Icon::new(icon)
                    .size(palette.icon(17.0))
                    .text_color(if selected {
                        palette.accent
                    } else {
                        palette.text_muted
                    }),
            )
            .test_support()
    };

    let unified_top = use_unified_top_titlebar();
    let radii = window_corner_radii(window, cx);

    v_flex()
        .w(px(48.0))
        .h_full()
        .flex_shrink_0()
        .items_center()
        .bg(palette.bg_sidebar)
        .when(!unified_top, |this| this.rounded_tl(radii.top_left))
        .rounded_bl(radii.bottom_left)
        .border_r_1()
        .border_color(palette.border_subtle)
        // On non-macOS (split header mode), render a 48px draggable brand header matching the TitleBar.
        // On macOS (unified top TitleBar), the brand mark lives cleanly in the top TitleBar clear of traffic lights.
        .when(!unified_top, |this| {
            this.child(
                WindowDragHeader::new("rail-top-drag")
                    .w_full()
                    .h(px(48.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(palette.border_subtle)
                    .child(
                        div()
                            .w(px(30.0))
                            .h(px(30.0))
                            .rounded_md()
                            .overflow_hidden()
                            .child(img(logo_path).size(px(30.0))),
                    ),
            )
        })
        .child(
            v_flex()
                .w_full()
                .pt_2p5()
                .items_center()
                .gap_1p5()
                .children(
                    top_modes
                        .into_iter()
                        .map(|(m, icon, lbl)| rail_item(m, icon, lbl)),
                ),
        )
        .child(div().flex_1())
        // Settings pinned at the bottom of the Rail inside a 44px footer matching Sidebar's
        // 44px footer bar so Settings, GitPR, Sparkles, and Theme icons align horizontally.
        .child(
            h_flex()
                .w_full()
                .h(px(44.0))
                .items_center()
                .justify_center()
                .border_t_1()
                .border_color(palette.border_subtle)
                .child(rail_item(
                    PrimaryMode::Settings,
                    LucideIcon::Settings,
                    "Settings",
                )),
        )
}
