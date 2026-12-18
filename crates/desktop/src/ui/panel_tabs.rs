//! Shared presentation for document and terminal tabs. Callers own all actions.
use crate::domain::ResolvedTheme;
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, icon_button};
use gpui_kit::assets::IconName;
use gpui_kit::base::Tab;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::{
    App, BoxShadow, ElementId, InteractiveElement as _, IntoElement, ScrollHandle, Styled as _,
    point, px,
};
pub(super) fn close_button(
    id: ElementId,
    label: String,
    palette: &DesktopPalette,
    cx: &App,
) -> Button {
    let metrics = palette.controls;
    let light_surface = matches!(palette.theme, ResolvedTheme::Light | ResolvedTheme::QioQioCream);
    let close = icon_button(id, IconName::X, ControlSize::Compact, palette);
    // Keep the close target visible against both the selected tab and the strip.
    let close = if light_surface {
        close.custom(
            ButtonCustomVariant::new(cx)
                .foreground(palette.text_secondary)
                .hover(palette.text_primary.opacity(0.18))
                .active(palette.text_primary.opacity(0.25)),
        )
    } else {
        close
    };
    close
        .rounded(ButtonRounded::Size(metrics.radius_sm))
        .w(px(18.))
        .h(px(22.))
        .flex_shrink_0()
        .icon(
            Icon::new(IconName::X)
                .size(palette.icon(12.))
                .text_color(palette.text_secondary),
        )
        .accessibility_label(label.clone())
        .tooltip(label)
}

pub(super) fn panel_tab(
    id: ElementId,
    is_selected: bool,
    palette: &DesktopPalette,
    cx: &App,
) -> Tab {
    let metrics = palette.controls;
    let ring = cx.theme().ring;
    let classic_light = palette.theme == ResolvedTheme::Light;
    let selected_fill = if classic_light {
        palette.border
    } else {
        palette.bg_row_hover
    };

    Tab::new(id)
        .selected(is_selected)
        .styles(|styles| {
            styles.selected(|style| style.bg(selected_fill).text_color(palette.text_primary))
        })
        .h(metrics.default_h)
        .flex_shrink_0()
        .pl_2p5()
        .pr_1p5()
        .gap_1p5()
        .rounded(metrics.radius_lg)
        .text_size(palette.fonts.sm)
        .text_color(palette.text_secondary)
        .hover(|style| {
            if is_selected {
                style
            } else {
                style
                    .bg(palette.bg_row_hover.opacity(0.55))
                    .text_color(palette.text_primary)
            }
        })
        .focus_visible(move |style| {
            style.shadow(vec![BoxShadow {
                color: ring,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(2.),
                inset: true,
            }])
        })
}
// Paint inside Tabs, not its scrolling child or the fixed toolbar controls.
pub(super) fn tab_edge_fades(scroll: &ScrollHandle, surface: gpui_kit::Hsla) -> impl IntoElement {
    use gpui_kit::{canvas, fill, linear_color_stop, linear_gradient};

    let scroll = scroll.clone();
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            // Layout has resolved wheel, keyboard and resize offsets for this frame.
            let opacities = tab_edge_opacities(scroll.max_offset().x, scroll.offset().x);
            let mut edge = bounds;
            edge.size.width = px(16.).min(bounds.size.width / 2.);
            for (index, opacity) in opacities.into_iter().enumerate() {
                if opacity == 0. {
                    continue;
                }
                let angle = if index == 0 {
                    270.
                } else {
                    edge.origin.x = bounds.right() - edge.size.width;
                    90.
                };
                window.paint_quad(fill(
                    edge,
                    linear_gradient(
                        angle,
                        linear_color_stop(surface.opacity(0.), 0.),
                        linear_color_stop(surface.opacity(opacity), 1.),
                    ),
                ));
            }
        },
    )
    .absolute()
    .inset_0()
}

fn tab_edge_opacities(max: gpui_kit::Pixels, offset: gpui_kit::Pixels) -> [f32; 2] {
    let left = (-offset).clamp(px(0.), max.max(px(0.)));
    [left, max - left].map(|hidden| {
        if hidden <= px(0.5) {
            0.
        } else {
            (f32::from(hidden) / 16.).min(1.)
        }
    })
}

#[test]
fn tab_edges_follow_horizontal_overflow() {
    let edges = |max, x| tab_edge_opacities(px(max), px(x));
    assert_eq!(edges(0., 0.), [0., 0.]);
    assert_eq!(edges(0., -48.), [0., 0.]);
    assert_eq!(edges(120., 0.), [0., 1.]);
    assert_eq!(edges(120., -52.), [1., 1.]);
    assert_eq!(edges(120., -112.), [1., 0.5]);
    assert_eq!(edges(120., -120.), [1., 0.]);
}
