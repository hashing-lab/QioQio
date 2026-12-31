//! Native horizontal scrollbar and scroll-gesture support for Markdown tables rendered by
//! `gpui_base::TextView`.
//!
//! `gpui-base 1.2.0`'s `render_table` clips overflowing tables inside a `horizontal_scroll_area`
//! keyed by `("table-scroll", table.span.start)` without painting a horizontal scrollbar. This
//! module attaches a quiet, discoverable horizontal scrollbar (only visible when the table
//! actually overflows) directly inside `table_actions`, sharing the table's exact `ScrollHandle`
//! so users can:
//! - See immediately when columns extend past the right edge of the table
//! - Drag the thumb or click anywhere on the rail to pan across all columns
//! - Scroll the mouse wheel while hovering the scrollbar rail to pan left/right
//! - Hold `Shift + Wheel` anywhere over the table body (even on platforms/RDP clients that do
//!   not pre-swap `Shift + VerticalScroll` into horizontal deltas)
//! - Continue scrolling vertically over the table body with a plain mouse wheel to scroll the
//!   outer conversation timeline without interference.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::TableData;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, Corners, CursorStyle, DefiniteLength, Element, ElementId,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, InteractiveElement as _,
    IntoElement, IsZero as _, LayoutId, Length, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, ScrollEvent, ScrollHandle, Style, Styled as _,
    Window, div, fill, point, px, size,
};

use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::controls::{ControlSize, ControlTone, QuietCopyButton};

const OVERFLOW_EPSILON_PX: f32 = 0.5;
const BAR_HEIGHT_WITH_COPY_PX: f32 = 18.0;
const BAR_HEIGHT_STANDALONE_PX: f32 = 16.0;
const RAIL_REST_HEIGHT_PX: f32 = 6.0;
const RAIL_ACTIVE_HEIGHT_PX: f32 = 8.0;
const MIN_THUMB_WIDTH_PX: f32 = 44.0;

#[derive(Clone, Copy, Default)]
struct TableScrollbarState {
    dragging: bool,
    grab_offset_x: Pixels,
    hovered_bar: bool,
    hovered_thumb: bool,
}

#[derive(Clone, Copy)]
struct HorizontalTrackMetrics {
    track_origin_x: f32,
    track_width: f32,
    thumb_x: f32,
    thumb_width: f32,
    travel: f32,
    max_x: f32,
}

impl HorizontalTrackMetrics {
    fn compute(
        bar_bounds: Bounds<Pixels>,
        table_viewport_width: f32,
        max_x: f32,
        offset_x: f32,
    ) -> Option<Self> {
        let track_width = f32::from(bar_bounds.size.width);
        if max_x <= OVERFLOW_EPSILON_PX || table_viewport_width <= 1.0 || track_width < 16.0 {
            return None;
        }
        let content_width = table_viewport_width + max_x;
        let min_thumb = MIN_THUMB_WIDTH_PX.min(track_width);
        let thumb_width = ((table_viewport_width / content_width) * track_width)
            .clamp(min_thumb, track_width);
        let travel = (track_width - thumb_width).max(0.0);
        let current = (-offset_x).clamp(0.0, max_x);
        let progress = (current / max_x).clamp(0.0, 1.0);
        let track_origin_x = f32::from(bar_bounds.origin.x);
        let thumb_x = track_origin_x + progress * travel;
        Some(Self {
            track_origin_x,
            track_width,
            thumb_x,
            thumb_width,
            travel,
            max_x,
        })
    }

    fn offset_for_pointer(self, pointer_x: Pixels, grab_offset_x: Pixels) -> Pixels {
        if self.travel <= 0.0 {
            return px(0.0);
        }
        let thumb_left =
            f32::from(pointer_x) - f32::from(grab_offset_x) - self.track_origin_x;
        let progress = (thumb_left / self.travel).clamp(0.0, 1.0);
        px(-progress * self.max_x)
    }
}

enum TableScrollbarPrepaint {
    Hidden,
    Visible {
        bounds: Bounds<Pixels>,
        bar_hitbox: Hitbox,
        table_hitbox: Hitbox,
        metrics: HorizontalTrackMetrics,
        state: Rc<Cell<TableScrollbarState>>,
    },
}

struct TableHorizontalScrollbar {
    id: ElementId,
    scroll_handle: Option<ScrollHandle>,
    palette: DesktopPalette,
    collapse_when_fitting: bool,
}

impl TableHorizontalScrollbar {
    fn new(
        id: ElementId,
        scroll_handle: Option<ScrollHandle>,
        palette: DesktopPalette,
        collapse_when_fitting: bool,
    ) -> Self {
        Self {
            id,
            scroll_handle,
            palette,
            collapse_when_fitting,
        }
    }

    fn is_overflowing(&self) -> bool {
        self.scroll_handle.as_ref().is_some_and(|handle| {
            f32::from(handle.max_offset().x) > OVERFLOW_EPSILON_PX
                && f32::from(handle.bounds().size.width) > 1.0
        })
    }
}

impl Element for TableHorizontalScrollbar {
    type RequestLayoutState = bool;
    type PrepaintState = TableScrollbarPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_overflowing = self.is_overflowing();
        let height = if self.collapse_when_fitting {
            if layout_overflowing {
                px(BAR_HEIGHT_STANDALONE_PX)
            } else {
                px(0.0)
            }
        } else {
            px(BAR_HEIGHT_WITH_COPY_PX)
        };
        let mut style = Style::default();
        style.size.width = Length::Definite(DefiniteLength::Fraction(1.0));
        style.size.height = height.into();
        (window.request_layout(style, None, cx), layout_overflowing)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout_overflowing: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(scroll_handle) = self.scroll_handle.as_ref() else {
            return TableScrollbarPrepaint::Hidden;
        };

        let table_bounds = scroll_handle.bounds();
        let max_x = f32::from(scroll_handle.max_offset().x);
        let now_overflowing =
            max_x > OVERFLOW_EPSILON_PX && f32::from(table_bounds.size.width) > 1.0;

        if self.collapse_when_fitting && now_overflowing != *layout_overflowing {
            let view_id = window.current_view();
            window.on_next_frame(move |_, cx| {
                cx.notify(view_id);
            });
        }

        let state = global_id
            .map(|gid| {
                window.with_element_state::<Rc<Cell<TableScrollbarState>>, _>(gid, |prev, _| {
                    let s = prev.unwrap_or_default();
                    (s.clone(), s)
                })
            })
            .unwrap_or_default();

        if !now_overflowing || f32::from(bounds.size.height) < 1.0 {
            let mut cur = state.get();
            if cur.dragging || cur.hovered_bar || cur.hovered_thumb {
                cur.dragging = false;
                cur.hovered_bar = false;
                cur.hovered_thumb = false;
                state.set(cur);
            }
            return TableScrollbarPrepaint::Hidden;
        }

        let Some(metrics) = HorizontalTrackMetrics::compute(
            bounds,
            f32::from(table_bounds.size.width),
            max_x,
            f32::from(scroll_handle.offset().x),
        ) else {
            return TableScrollbarPrepaint::Hidden;
        };

        let bar_hitbox = window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.insert_hitbox(bounds, HitboxBehavior::Normal)
        });
        let table_hitbox = window.insert_hitbox(table_bounds, HitboxBehavior::Normal);

        TableScrollbarPrepaint::Visible {
            bounds,
            bar_hitbox,
            table_hitbox,
            metrics,
            state,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let TableScrollbarPrepaint::Visible {
            bounds,
            bar_hitbox,
            table_hitbox,
            metrics,
            state,
        } = prepaint
        else {
            return;
        };
        let Some(scroll_handle) = self.scroll_handle.clone() else {
            return;
        };

        let cur_state = state.get();
        let active = cur_state.dragging || cur_state.hovered_bar || cur_state.hovered_thumb;
        let pill_h = if active {
            RAIL_ACTIVE_HEIGHT_PX
        } else {
            RAIL_REST_HEIGHT_PX
        };
        let pill_y = f32::from(bounds.origin.y) + (f32::from(bounds.size.height) - pill_h) * 0.5;
        let radius = px(pill_h * 0.5);

        let track_bounds = Bounds {
            origin: point(px(metrics.track_origin_x), px(pill_y)),
            size: size(px(metrics.track_width), px(pill_h)),
        };
        let thumb_paint_bounds = Bounds {
            origin: point(px(metrics.thumb_x), px(pill_y)),
            size: size(px(metrics.thumb_width), px(pill_h)),
        };
        let thumb_hit_bounds = Bounds {
            origin: point(px(metrics.thumb_x), bounds.origin.y),
            size: size(px(metrics.thumb_width), bounds.size.height),
        };

        let track_bg = self.palette.border_subtle.opacity(if active {
            if self.palette.is_dark { 0.85 } else { 0.90 }
        } else if self.palette.is_dark {
            0.55
        } else {
            0.65
        });
        let thumb_bg = if cur_state.dragging {
            self.palette
                .text_secondary
                .opacity(if self.palette.is_dark { 0.92 } else { 0.88 })
        } else if cur_state.hovered_thumb || cur_state.hovered_bar {
            self.palette
                .text_muted
                .opacity(if self.palette.is_dark { 0.78 } else { 0.74 })
        } else {
            self.palette
                .text_muted
                .opacity(if self.palette.is_dark { 0.52 } else { 0.48 })
        };

        window.set_cursor_style(CursorStyle::PointingHand, bar_hitbox);
        window.with_content_mask(Some(ContentMask { bounds: *bounds }), |window| {
            window.paint_quad(fill(track_bounds, track_bg).corner_radii(Corners::all(radius)));
            window.paint_quad(
                fill(thumb_paint_bounds, thumb_bg).corner_radii(Corners::all(radius)),
            );
        });

        let view_id = window.current_view();
        let line_height = window.line_height();
        let metrics = *metrics;

        // Click thumb to start drag, or click rail to jump & drag immediately.
        window.on_mouse_event({
            let bar_hitbox = bar_hitbox.clone();
            let scroll_handle = scroll_handle.clone();
            let state = state.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble()
                    || event.button != MouseButton::Left
                    || !bar_hitbox.is_hovered(window)
                {
                    return;
                }
                cx.stop_propagation();
                let mut next = state.get();
                next.dragging = true;
                if thumb_hit_bounds.contains(&event.position) {
                    next.grab_offset_x = event.position.x - px(metrics.thumb_x);
                } else {
                    let grab = px(metrics.thumb_width * 0.5);
                    next.grab_offset_x = grab;
                    let target_x = metrics.offset_for_pointer(event.position.x, grab);
                    let cur = scroll_handle.offset();
                    scroll_handle.set_offset(point(target_x, cur.y));
                }
                state.set(next);
                cx.notify(view_id);
            }
        });

        // Drag tracking (capture phase so sweeping over cells never starts text selection)
        // + hover highlight tracking (bubble phase).
        window.on_mouse_event({
            let bar_hitbox = bar_hitbox.clone();
            let scroll_handle = scroll_handle.clone();
            let state = state.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                let mut next = state.get();
                if phase.capture() {
                    if !next.dragging {
                        return;
                    }
                    if !event.dragging() {
                        next.dragging = false;
                        state.set(next);
                        cx.notify(view_id);
                        return;
                    }
                    cx.stop_propagation();
                    let target_x = metrics.offset_for_pointer(event.position.x, next.grab_offset_x);
                    let cur = scroll_handle.offset();
                    if cur.x != target_x {
                        scroll_handle.set_offset(point(target_x, cur.y));
                        cx.notify(view_id);
                    }
                    return;
                }

                if next.dragging {
                    return;
                }
                let hovered_bar = bar_hitbox.is_hovered(window);
                let hovered_thumb = hovered_bar && thumb_hit_bounds.contains(&event.position);
                if next.hovered_bar != hovered_bar || next.hovered_thumb != hovered_thumb {
                    next.hovered_bar = hovered_bar;
                    next.hovered_thumb = hovered_thumb;
                    state.set(next);
                    cx.notify(view_id);
                }
            }
        });

        // Release drag cleanly in capture phase so the release doesn't click underlying links.
        window.on_mouse_event({
            let scroll_handle = scroll_handle.clone();
            let state = state.clone();
            move |event: &MouseUpEvent, phase, _, cx| {
                if !phase.capture() || event.button != MouseButton::Left {
                    return;
                }
                let mut next = state.get();
                if !next.dragging {
                    return;
                }
                let target_x = metrics.offset_for_pointer(event.position.x, next.grab_offset_x);
                let cur = scroll_handle.offset();
                scroll_handle.set_offset(point(target_x, cur.y));
                next.dragging = false;
                state.set(next);
                cx.stop_propagation();
                cx.notify(view_id);
            }
        });

        // Scroll wheel support:
        // 1) Over the horizontal scrollbar rail itself: vertical or horizontal wheel pans the table.
        // 2) Over the table body with Shift held: fallback for platforms/RDP/tests that deliver
        //    Shift+Wheel as vertical delta without pre-swapping to delta.x (no double-scroll when
        //    delta.x is already populated by Wayland/macOS).
        window.on_mouse_event({
            let bar_hitbox = bar_hitbox.clone();
            let table_hitbox = table_hitbox.clone();
            let scroll_handle = scroll_handle.clone();
            move |event: &ScrollEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                let delta = event.delta.pixel_delta(line_height);
                let step_x = if bar_hitbox.should_handle_scroll(window) {
                    if !delta.x.is_zero() {
                        delta.x
                    } else {
                        delta.y
                    }
                } else if event.modifiers.shift
                    && delta.x.is_zero()
                    && !delta.y.is_zero()
                    && table_hitbox.should_handle_scroll(window)
                {
                    delta.y
                } else {
                    return;
                };

                if step_x.is_zero() {
                    return;
                }
                let cur = scroll_handle.offset();
                let clamped_cur_x = cur.x.clamp(px(-metrics.max_x), px(0.0));
                let next_x = (clamped_cur_x + step_x).clamp(px(-metrics.max_x), px(0.0));
                if next_x != cur.x {
                    scroll_handle.set_offset(point(next_x, cur.y));
                    cx.notify(view_id);
                }
                cx.stop_propagation();
            }
        });
    }
}

/// Resolves the shared `ScrollHandle` created by `gpui-base 1.2.0`'s `render_table` for this
/// Markdown table (`("table-scroll", span.start)` in the same `TextViewState` view context).
fn lookup_table_scroll_handle(
    table: &TableData,
    window: &mut Window,
    cx: &mut App,
) -> Option<(usize, ScrollHandle)> {
    let span_start = table.span.as_ref()?.start;
    let handle = window
        .use_keyed_state(
            ElementId::from(("table-scroll", span_start)),
            cx,
            |_, _| ScrollHandle::default(),
        )
        .read(cx)
        .clone();
    Some((span_start, handle))
}

/// Shared Markdown table footer rendered via `TextView::table_actions`.
///
/// - When `copy_locale` is `Some(locale)`, pairs the horizontal scrollbar rail (left, invisible
///   when the table fits) with the quiet `Copy table` button (right) in one compact row.
/// - When `copy_locale` is `None`, renders only the horizontal scrollbar rail and collapses it
///   to zero height whenever the table fits within the viewport.
pub(crate) fn render_markdown_table_footer(
    scope: &str,
    table: &TableData,
    copy_locale: Option<Locale>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let resolved = lookup_table_scroll_handle(table, window, cx);
    let (table_scope, scroll_handle) = match resolved {
        Some((span_start, handle)) => (format!("{scope}-s{span_start}"), Some(handle)),
        None => {
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};

            let mut hasher = DefaultHasher::new();
            table.markdown.hash(&mut hasher);
            (format!("{scope}-h{:x}", hasher.finish()), None)
        }
    };
    let footer_id = ElementId::Name(format!("table-footer-{table_scope}").into());
    let bar_id = ElementId::Name(format!("table-hscroll-{table_scope}").into());

    if let Some(locale) = copy_locale {
        let md = table.markdown.clone();
        h_flex()
            .id(footer_id)
            .w_full()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id("table-hscroll-bar")
                    .flex_1()
                    .min_w_0()
                    .child(TableHorizontalScrollbar::new(
                        bar_id,
                        scroll_handle,
                        *palette,
                        false,
                    ))
                    .test_support(),
            )
            .child(
                div().flex_shrink_0().child(
                    QuietCopyButton::new(
                        "copy-table-btn",
                        tr(locale, "Copy table", "复制表格"),
                        md,
                        ControlTone::Ghost,
                        ControlSize::Compact,
                        palette,
                    )
                    .with_scope(&table_scope),
                ),
            )
            .into_any_element()
    } else {
        div()
            .id(footer_id)
            .w_full()
            .min_w_0()
            .child(
                div()
                    .id("table-hscroll-bar")
                    .w_full()
                    .min_w_0()
                    .child(TableHorizontalScrollbar::new(
                        bar_id,
                        scroll_handle,
                        *palette,
                        true,
                    ))
                    .test_support(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::text::{TextView as BaseTextView, TextViewStyle as BaseTextViewStyle};
    use gpui_kit::{
        Context, Modifiers, Overflow, Render, ScrollDelta, StatefulInteractiveElement as _,
        StyleRefinement, TestAppContext, VisualTestContext,
    };

    #[test]
    fn track_metrics_clamp_and_map_endpoints_accurately() {
        let bar = Bounds {
            origin: point(px(20.0), px(100.0)),
            size: size(px(400.0), px(18.0)),
        };
        let m = HorizontalTrackMetrics::compute(bar, 600.0, 600.0, 0.0).expect("overflowing");
        assert!((m.thumb_width - 200.0).abs() < 0.01);
        assert!((m.thumb_x - 20.0).abs() < 0.01);
        assert!((m.travel - 200.0).abs() < 0.01);

        // Dragging thumb start to right end reaches -max_x exactly.
        let at_end = m.offset_for_pointer(px(220.0), px(0.0));
        assert!((f32::from(at_end) - (-600.0)).abs() < 0.01);

        // Dragging past left or right clamps cleanly.
        assert_eq!(m.offset_for_pointer(px(-50.0), px(0.0)), px(0.0));
        assert!((f32::from(m.offset_for_pointer(px(900.0), px(0.0))) - (-600.0)).abs() < 0.01);

        // Non-overflowing table hides the scrollbar.
        assert!(HorizontalTrackMetrics::compute(bar, 600.0, 0.0, 0.0).is_none());
    }

    thread_local! {
        static CAPTURED_TABLE_SCROLL: std::cell::RefCell<Option<ScrollHandle>> =
            const { std::cell::RefCell::new(None) };
    }

    struct MarkdownTableScrollHarness {
        markdown: String,
        outer_scroll: ScrollHandle,
        palette: DesktopPalette,
    }

    impl Render for MarkdownTableScrollHarness {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut table_style = StyleRefinement::default()
                .rounded_lg()
                .border_1()
                .border_color(self.palette.border_subtle);
            table_style.overflow.x = Some(Overflow::Scroll);
            let style = BaseTextViewStyle::default().with_table(table_style);
            let pal = self.palette;

            div()
                .w(px(620.0))
                .h(px(320.0))
                .child(
                    div()
                        .id("outer-vertical-scroll")
                        .w_full()
                        .h_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.outer_scroll)
                        .child(
                            div().w_full().pb(px(800.0)).child(
                                BaseTextView::markdown("wide-table-md", self.markdown.clone())
                                    .selectable(true)
                                    .style(style)
                                    .table_actions(move |table, window, cx| {
                                        if let Some((_, handle)) =
                                            lookup_table_scroll_handle(table, window, cx)
                                        {
                                            CAPTURED_TABLE_SCROLL
                                                .with(|slot| *slot.borrow_mut() = Some(handle));
                                        }
                                        render_markdown_table_footer(
                                            "wide-table-md",
                                            table,
                                            Some(Locale::ZhCn),
                                            &pal,
                                            window,
                                            cx,
                                        )
                                    }),
                            ),
                        ),
                )
        }
    }

    #[gpui_kit::test]
    fn wide_markdown_table_scrolls_via_scrollbar_and_shift_wheel_without_breaking_vertical_scroll(
        cx: &mut TestAppContext,
    ) {
        let wide_md = "\
| # | 参数 | 严格说是\"地址\"吗 | 归属 | 求解方法 | 本机状态 |
|---|---|---|---|---|---|
| 1 | `INNER_GADGET` 低16位 | ✅ libc 内 gadget 地址 | libc | ROPgadget 过滤 `add [rdi+0x1a],edi; pop rbx; pop r12; pop rbp; ret` 同型指令，**限定在 getopt 返回地址所在同一 64KiB 页** | 待扫 |
| 2 | `SU_EXECVP_PATH` 低16位 | ✅ su 内代码地址 | su(PIE) | 反汇编找 getopt 调用点之后“组装 argv+optind→execvp”的路径入口；**本机 call 站点已定位：`0x3b25 call execvp@plt`** | ✅ 半解 |
| 8 | `FORMAT_BASE_COUNT`(88)、`CHARSET_LENGTH`(11808)、`FORMAT_OFFSET`(5000) | ❌ 计数/长度 | 翻译+堆 | 消息字节数直接量；堆几何靠长度 sweep + 标记检测 | 待调（唯一硬风险） |
";
        CAPTURED_TABLE_SCROLL.with(|slot| *slot.borrow_mut() = None);
        let outer_scroll = ScrollHandle::new();
        let palette = DesktopPalette::for_resolved(crate::domain::ResolvedTheme::Light);

        let (_, cx) = cx.add_window_view({
            let outer_scroll = outer_scroll.clone();
            move |window, cx| {
                gpui_kit::init(cx);
                let _ = window;
                MarkdownTableScrollHarness {
                    markdown: wide_md.to_owned(),
                    outer_scroll,
                    palette,
                }
            }
        });
        let cx: &mut VisualTestContext = cx;
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let table_handle = CAPTURED_TABLE_SCROLL
            .with(|slot| slot.borrow().clone())
            .expect("table_actions must resolve gpui-base's shared table ScrollHandle");
        let max_x = f32::from(table_handle.max_offset().x);
        assert!(
            max_x > 100.0,
            "6-column table in 620px viewport must overflow horizontally (got max_x={max_x})"
        );
        let table_bounds = table_handle.bounds();
        let bar_y = table_bounds.bottom() + px(13.0);

        // 1. Clicking near the right end of the horizontal scrollbar rail jumps right.
        let click_right = point(table_bounds.origin.x + px(420.0), bar_y);
        cx.simulate_mouse_down(click_right, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(click_right, MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let after_rail_click = f32::from(table_handle.offset().x);
        assert!(
            after_rail_click < -50.0,
            "clicking horizontal scrollbar rail must pan table right (offset.x={after_rail_click})"
        );

        // 2. Dragging back toward the left edge pans back to 0.
        let drag_start = point(table_bounds.origin.x + px(400.0), bar_y);
        let drag_end = point(table_bounds.origin.x + px(10.0), bar_y);
        cx.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(drag_end, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            f32::from(table_handle.offset().x).abs() < 2.0,
            "dragging scrollbar thumb back to left must restore offset.x≈0 (got {:?})",
            table_handle.offset().x
        );

        // 3. Shift + vertical wheel over the table body pans horizontally without scrolling outer list.
        let table_center = point(
            table_bounds.origin.x + px(120.0),
            table_bounds.origin.y + px(40.0),
        );
        cx.simulate_event(ScrollEvent {
            position: table_center,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-160.0))),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::none()
            },
            ..Default::default()
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let after_shift_wheel = f32::from(table_handle.offset().x);
        assert!(
            after_shift_wheel < -100.0,
            "Shift+Wheel over table body must scroll horizontally (offset.x={after_shift_wheel})"
        );
        assert_eq!(
            outer_scroll.offset().y,
            px(0.0),
            "Shift+Wheel over table body must not scroll outer timeline vertically"
        );

        // 4. Vertical wheel while hovering the scrollbar rail itself pans horizontally.
        cx.simulate_event(ScrollEvent {
            position: point(table_bounds.origin.x + px(120.0), bar_y),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(
            f32::from(table_handle.offset().x) < after_shift_wheel - 50.0,
            "wheel over horizontal scrollbar rail must pan further right"
        );

        // 5. Plain vertical wheel over the table body scrolls the outer vertical timeline,
        // leaving the table's horizontal scroll offset untouched.
        let x_before_vertical = table_handle.offset().x;
        cx.simulate_event(ScrollEvent {
            position: table_center,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(
            table_handle.offset().x,
            x_before_vertical,
            "plain vertical wheel over table body must not alter table horizontal offset"
        );
        assert!(
            f32::from(outer_scroll.offset().y) < -50.0,
            "plain vertical wheel over table body must scroll outer timeline vertically (got {:?})",
            outer_scroll.offset().y
        );
    }
}
