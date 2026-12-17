use gpui_kit::{
    Corners, Hsla, IntoElement, Pixels, ScrollHandle, Styled as _, canvas, fill, linear_color_stop,
    linear_gradient, px,
};

const FADE_HEIGHT: f32 = 20.0;

/// A paint-only edge on a capped floating list. Insert after the scroll area
/// and before its scrollbar, inside the relative viewport wrapper.
pub(crate) fn scroll_bottom_fade(
    scroll: &ScrollHandle,
    surface: Hsla,
    bottom_radius: Pixels,
) -> impl IntoElement {
    let scroll = scroll.clone();
    let height = px(FADE_HEIGHT).max(bottom_radius * 2.0);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            // Read after layout so wheel scrolling, keyboard reveals and a
            // filter that changes content height agree in the same frame.
            let opacity = fade_opacity(scroll.max_offset().y, scroll.offset().y);
            if opacity > 0.0 {
                let start = 1.0 - FADE_HEIGHT / f32::from(height);
                window.paint_quad(
                    fill(
                        bounds,
                        linear_gradient(
                            180.0,
                            linear_color_stop(surface.opacity(0.0), start),
                            linear_color_stop(surface.opacity(opacity), 1.0),
                        ),
                    )
                    .corner_radii(Corners {
                        top_left: px(0.0),
                        top_right: px(0.0),
                        bottom_left: bottom_radius,
                        bottom_right: bottom_radius,
                    }),
                );
            }
        },
    )
    .absolute()
    .bottom_0()
    .left_0()
    .right_0()
    .h(height)
}

fn fade_opacity(max_offset: Pixels, offset: Pixels) -> f32 {
    let remaining = f32::from(max_offset + offset);
    if remaining <= 0.5 {
        0.0
    } else {
        (remaining / FADE_HEIGHT).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_bottom_fade_tracks_only_unseen_rows() {
        assert_eq!(fade_opacity(px(0.0), px(0.0)), 0.0);
        assert_eq!(fade_opacity(px(200.0), px(0.0)), 1.0);
        assert_eq!(fade_opacity(px(200.0), px(-190.0)), 0.5);
        assert_eq!(fade_opacity(px(200.0), px(-199.8)), 0.0);
        assert_eq!(fade_opacity(px(200.0), px(-200.0)), 0.0);
    }
}
