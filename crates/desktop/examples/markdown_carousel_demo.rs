//! Standalone GPUI demo. Run from this checkout with cargo run -p qioqio-desktop --example markdown_carousel_demo.
//! Uses only the three bundled, synthetic illustrations; not wired into the product.

use gpui_kit::component::{
    Theme, ThemeMode, TitleBar, button::Button, h_flex, text::TextView, v_flex,
};
use gpui_kit::{
    AppContext as _, Bounds, Context, FocusHandle, ImageSource, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, TaskExt as _, Window, WindowBounds,
    WindowOptions, div, img, px, rgb, size,
};
use std::{path::PathBuf, sync::Arc};
const MD: &str = "# The shape of a collection\n\nThree local illustrations in a native Markdown document.\n\n:::carousel\n![01 · Terracotta](slide1.png)\n![02 · Sage](slide2.png)\n![03 · Slate](slide3.png)\n:::\n\n**Back to the document.** This paragraph is ordinary Markdown.\n";
type CarouselDoc<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);
fn parse(s: &str) -> Option<CarouselDoc<'_>> {
    let (before, rest) = s.split_once("\n\n:::carousel\n")?;
    if before.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("```") || l.starts_with("~~~")
    }) {
        return None;
    }
    let (items, after) = rest.split_once("\n:::\n")?;
    let slides = items
        .lines()
        .map(|item| {
            let (label, path) = item.strip_prefix("![")?.split_once("](")?;
            let path = path.strip_suffix(')')?;
            (matches!(path, "slide1.png" | "slide2.png" | "slide3.png") && !label.trim().is_empty())
                .then_some((label, path))
        })
        .collect::<Option<Vec<_>>>()?;
    (2..=3)
        .contains(&slides.len())
        .then_some((before, slides, after))
}
struct Demo {
    idx: usize,
    focus: FocusHandle,
    assets: PathBuf,
}
impl Demo {
    fn step(&mut self, dir: isize, cx: &mut Context<Self>) {
        if let Some((_, slides, _)) = parse(MD) {
            self.idx = (self.idx as isize + dir).rem_euclid(slides.len() as isize) as usize;
            cx.notify();
        }
    }
}
impl Render for Demo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let md = |id: &'static str, body: &'static str| {
            TextView::markdown(id, body)
                .selectable(true)
                .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                .link(|_, _| None)
                .on_link_click(|_, _, _, _| {})
        };
        let mut p = v_flex()
            .id("page")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &gpui_kit::KeyDownEvent, _, cx| {
                match e.keystroke.key.as_str() {
                    "left" => s.step(-1, cx),
                    "right" => s.step(1, cx),
                    _ => {}
                }
            }))
            .size_full()
            .p_8()
            .gap_5()
            .bg(rgb(0xfaf8f4))
            .text_color(rgb(0x211f1d));
        if let Some((before, slides, after)) = parse(MD) {
            let (label, path) = slides[self.idx];
            p = p
                .child(md("before", before))
                .child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            img(self.assets.join(path))
                                .w_full()
                                .h(px(305.))
                                .rounded_md(),
                        )
                        .child(
                            h_flex()
                                .gap_3()
                                .child(div().flex_1().child(label))
                                .child(div().child(format!("{} / {}", self.idx + 1, slides.len())))
                                .child(
                                    Button::new("prev")
                                        .outline()
                                        .label("← Previous")
                                        .on_click(cx.listener(|s, _, _, cx| s.step(-1, cx))),
                                )
                                .child(
                                    Button::new("next")
                                        .outline()
                                        .label("Next →")
                                        .on_click(cx.listener(|s, _, _, cx| s.step(1, cx))),
                                ),
                        ),
                )
                .child(md("after", after));
        } else {
            p = p.child(md("original", MD));
        }
        p
    }
}
fn main() {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("markdown_carousel_assets");
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            let b = Bounds::centered(None, size(px(900.), px(640.)), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(b)),
                    ..TitleBar::window_options()
                },
                cx,
                move |win, cx| {
                    cx.new(move |cx| {
                        let focus = cx.focus_handle();
                        win.focus(&focus, cx);
                        Demo {
                            idx: 0,
                            assets,
                            focus,
                        }
                    })
                },
            )
            .detach_and_log_err(cx);
        });
}
