//! Floating in-conversation search bar (`Ctrl+F` / `Cmd+F`) and `BaseTextView` range highlight sync.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::Disableable as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::base::text::{RangeHighlight, TextViewState};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Bounds, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::i18n::tr;
use crate::state::app_state::{
    ThreadSearchResults, ThreadSearchTarget, find_match_byte_ranges,
};
use crate::state::AppState;
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, floating_bubble_border, floating_bubble_shadow, icon_button,
};

/// Search highlight parameters scoped to a single rendered `TextViewState`.
#[derive(Clone, Copy)]
pub(crate) struct TextSearchHighlight<'a> {
    pub query: &'a str,
    pub case_sensitive: bool,
    pub active_occurrence: Option<usize>,
    pub scroll_request_seq: u64,
}

/// Per-frame in-conversation search state passed down through `messages_timeline`.
pub(crate) struct ThreadSearchViewContext<'a> {
    pub open: bool,
    pub query: &'a str,
    pub case_sensitive: bool,
    pub scroll_request_seq: u64,
    pub results: &'a ThreadSearchResults,
    pub scroll_handle: &'a ScrollHandle,
}

impl<'a> ThreadSearchViewContext<'a> {
    pub(crate) fn for_target(
        &self,
        item_id: &str,
        target: ThreadSearchTarget,
    ) -> Option<TextSearchHighlight<'a>> {
        if !self.open || self.query.is_empty() {
            return None;
        }
        Some(TextSearchHighlight {
            query: self.query,
            case_sensitive: self.case_sensitive,
            active_occurrence: self.results.active_occurrence_for(item_id, &target),
            scroll_request_seq: self.scroll_request_seq,
        })
    }

    /// Returns `true` when `item_id` holds the currently focused search hit on a non-TextView card
    /// (so the card wrapper receives a subtle accent indicator).
    pub(crate) fn is_active_card_match(&self, item_id: &str) -> bool {
        self.open
            && !self.query.is_empty()
            && self.results.active_match().is_some_and(|m| {
                m.item_id == item_id && matches!(m.target, ThreadSearchTarget::CardBody)
            })
    }
}

pub(crate) fn match_highlight_colors(palette: &DesktopPalette) -> (Hsla, Hsla) {
    let passive = palette.warning.opacity(if palette.is_dark { 0.28 } else { 0.32 });
    let active = palette.accent.opacity(if palette.is_dark { 0.52 } else { 0.42 });
    (passive, active)
}

fn highlight_signature(
    rendered_text: &str,
    hl: &TextSearchHighlight<'_>,
    is_dark: bool,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    rendered_text.len().hash(&mut hasher);
    rendered_text.hash(&mut hasher);
    hl.query.hash(&mut hasher);
    hl.case_sensitive.hash(&mut hasher);
    hl.active_occurrence.hash(&mut hasher);
    is_dark.hash(&mut hasher);
    hasher.finish()
}

fn text_content_signature(text: &str) -> (usize, u64) {
    let mut hasher = DefaultHasher::new();
    text.len().hash(&mut hasher);
    text.hash(&mut hasher);
    (text.len(), hasher.finish())
}

/// Retrieves/updates the keyed `TextViewState` for a Markdown view and synchronizes its
/// in-conversation search `RangeHighlight`s and one-shot `reveal_range` requests.
pub(crate) fn sync_text_view_search_highlights(
    state_key: &str,
    rendered_md: &str,
    search: Option<TextSearchHighlight<'_>>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextViewState> {
    let md_sig = text_content_signature(rendered_md);
    let state = window.use_keyed_state(
        SharedString::from(format!("{state_key}/state")),
        cx,
        |_, cx| TextViewState::markdown(rendered_md, cx),
    );
    let tracker = window.use_keyed_state(
        SharedString::from(format!("{state_key}/search-hl")),
        cx,
        |_, _| (None::<u64>, 0u64, md_sig),
    );

    if tracker.read(cx).2 != md_sig {
        state.update(cx, |st, cx| st.set_text(rendered_md, cx));
        tracker.update(cx, |slot, _| slot.2 = md_sig);
    }

    if let Some(hl) = search {
        let rendered = state.read(cx).rendered_text();
        let text = rendered.as_str();
        let sig = highlight_signature(text, &hl, palette.is_dark);
        let (last_sig, last_reveal_seq, _) = *tracker.read(cx);

        let mut cached_ranges = None;
        if last_sig != Some(sig) {
            let ranges = find_match_byte_ranges(text, hl.query, hl.case_sensitive);
            let (passive_bg, active_bg) = match_highlight_colors(palette);
            let highlights: Vec<RangeHighlight> = ranges
                .iter()
                .enumerate()
                .map(|(idx, r)| {
                    let color = if hl.active_occurrence == Some(idx) {
                        active_bg
                    } else {
                        passive_bg
                    };
                    RangeHighlight::new(r.clone(), color)
                })
                .collect();
            state.update(cx, |st, cx| {
                let _ = st.set_range_highlights(highlights, cx);
            });
            tracker.update(cx, |slot, _| slot.0 = Some(sig));
            cached_ranges = Some(ranges);
        }

        if let Some(occ) = hl.active_occurrence
            && hl.scroll_request_seq != last_reveal_seq
        {
            let ranges = cached_ranges
                .unwrap_or_else(|| find_match_byte_ranges(text, hl.query, hl.case_sensitive));
            if let Some(range) = ranges.get(occ).cloned() {
                state.update(cx, |st, cx| {
                    let _ = st.reveal_range(range, cx);
                });
                tracker.update(cx, |slot, _| slot.1 = hl.scroll_request_seq);
            }
        }
    } else if tracker.read(cx).0.is_some() {
        state.update(cx, TextViewState::clear_range_highlights);
        tracker.update(cx, |slot, _| {
            slot.0 = None;
        });
    }

    state
}

/// Builds a `BaseTextView::on_reveal` handler that scrolls `messages-timeline-scroll` smoothly
/// so the active match line clears the floating search bar at the top of the viewport.
pub(crate) fn make_reveal_scroll_handler(
    app_state: Entity<AppState>,
    scroll_handle: ScrollHandle,
) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
    move |line_bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
        let viewport = scroll_handle.bounds();
        let vp_h = f32::from(viewport.size.height);
        if vp_h <= 1.0 {
            return;
        }
        let vp_top = f32::from(viewport.top());
        let vp_bottom = f32::from(viewport.bottom());
        let safe_top = vp_top + 88.0;
        let safe_bottom = (vp_bottom - 56.0).max(safe_top + 24.0);
        let line_top = f32::from(line_bounds.top());
        let line_bottom = f32::from(line_bounds.bottom());

        if line_top >= safe_top && line_bottom <= safe_bottom {
            return;
        }

        let cur_off_y = f32::from(scroll_handle.offset().y);
        let cur_max_y = f32::from(scroll_handle.max_offset().y).max(0.0);
        let desired_top = vp_top + (vp_h * 0.28).clamp(88.0, 176.0);
        let delta = desired_top - line_top;
        let target_y = (cur_off_y + delta).clamp(-cur_max_y, 0.0);
        if (target_y - cur_off_y).abs() <= 1.5 {
            return;
        }

        let next_scrolled_up = cur_max_y > 40.0 && (cur_max_y + target_y) > 48.0;
        app_state.update(cx, |s, cx| {
            s.store.pending_scroll_to_bottom = false;
            s.store.pending_smooth_scroll_to_bottom = false;
            s.store.pending_smooth_scroll_target_y = Some(target_y);
            s.store.timeline_scrolled_up = next_scrolled_up;
            cx.notify();
        });
    }
}

/// Renders the floating in-conversation search bar (`Ctrl+F` / `Cmd+F`).
pub fn render_thread_search_bar(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    results: &ThreadSearchResults,
    palette: &DesktopPalette,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let query_empty = store.thread_search.query.is_empty();
    let case_sensitive = store.thread_search.case_sensitive;
    let total = results.total();
    let current = results.active_index.map(|i| i + 1).unwrap_or(0);

    let counter_text = if query_empty {
        String::new()
    } else if total > 0 {
        format!("{current} / {total}")
    } else {
        tr(locale, "No matches", "无匹配").to_owned()
    };

    let st_case = app_state.clone();
    let st_prev = app_state.clone();
    let st_next = app_state.clone();
    let st_close = app_state.clone();
    let in_case = search_input.clone();
    let in_close = search_input.clone();
    let pal = *palette;

    let bar_h = pal.controls.default_h + px(8.0);
    let bar_w = px((376.0 * (pal.ui_scale / (16.0 / 14.0))).clamp(352.0, 480.0));

    h_flex()
        .id("thread-search-bar")
        .w(bar_w)
        .max_w_full()
        .h(bar_h)
        .px_2p5()
        .gap_1()
        .items_center()
        .rounded_xl()
        .bg(pal.bg_surface)
        .border_1()
        .border_color(floating_bubble_border(&pal))
        .shadow(floating_bubble_shadow(&pal))
        .child(
            Icon::new(LucideIcon::Search)
                .size(pal.icon(13.5))
                .text_color(pal.text_muted)
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(search_input).small().appearance(false)),
        )
        .when(!counter_text.is_empty(), |bar| {
            bar.child(
                div()
                    .id("thread-search-counter")
                    .flex_shrink_0()
                    .px_1p5()
                    .font_family(pal.mono_font_family)
                    .text_size(pal.fonts.micro)
                    .text_color(if total > 0 {
                        pal.text_secondary
                    } else {
                        pal.warning
                    })
                    .child(counter_text)
                    .test_support(),
            )
        })
        .child({
            let case_tip = tr(locale, "Match case", "区分大小写");
            h_flex()
                .id("thread-search-case")
                .flex_shrink_0()
                .cursor_pointer()
                .h(px(24.0))
                .px_1p5()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(if case_sensitive {
                    pal.accent.opacity(0.40)
                } else {
                    gpui_kit::transparent_black()
                })
                .bg(if case_sensitive {
                    pal.bg_row_active
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(move |s| {
                    s.bg(if case_sensitive {
                        pal.bg_row_active
                    } else {
                        pal.bg_row_hover
                    })
                })
                .font_family(pal.mono_font_family)
                .text_size(pal.fonts.micro)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(if case_sensitive {
                    pal.accent
                } else {
                    pal.text_muted
                })
                .tooltip(move |window, cx| Tooltip::new(case_tip).build(window, cx))
                .on_click(move |_, window, cx| {
                    st_case.update(cx, |s, cx| {
                        s.store.toggle_thread_search_case();
                        cx.notify();
                    });
                    in_case.update(cx, |i, cx| i.focus(window, cx));
                })
                .child("Aa")
                .test_support()
        })
        .child(
            div()
                .flex_shrink_0()
                .w(px(1.0))
                .h(px(16.0))
                .mx_0p5()
                .bg(pal.border_subtle),
        )
        .child(
            icon_button(
                "thread-search-prev",
                LucideIcon::ChevronUp,
                ControlSize::Compact,
                &pal,
            )
            .disabled(total == 0)
            .tooltip(tr(
                locale,
                "Previous match (Shift+Enter)",
                "上一个匹配 (Shift+Enter)",
            ))
            .on_click(move |_, _, cx| {
                st_prev.update(cx, |s, cx| {
                    s.store.step_thread_search(-1);
                    cx.notify();
                });
            }),
        )
        .child(
            icon_button(
                "thread-search-next",
                LucideIcon::ChevronDown,
                ControlSize::Compact,
                &pal,
            )
            .disabled(total == 0)
            .tooltip(tr(locale, "Next match (Enter)", "下一个匹配 (Enter)"))
            .on_click(move |_, _, cx| {
                st_next.update(cx, |s, cx| {
                    s.store.step_thread_search(1);
                    cx.notify();
                });
            }),
        )
        .child(
            icon_button(
                "thread-search-close",
                LucideIcon::X,
                ControlSize::Compact,
                &pal,
            )
            .tooltip(tr(locale, "Close (Esc)", "关闭 (Esc)"))
            .on_click(move |_, window, cx| {
                in_close.update(cx, |i, cx| i.set_value("", window, cx));
                st_close.update(cx, |s, cx| {
                    s.store.close_thread_search(true);
                    cx.notify();
                });
            }),
        )
        .test_support()
}
