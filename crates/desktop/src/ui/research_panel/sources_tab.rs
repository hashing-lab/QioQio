//! `Sources` sub-tab of `RightDockTab::Research`: deduplicated `[1]..[N]` source cards,
//! `M08` verification badges (`Verified` / `Contradicted` / `Unverified`), search/status filter,
//! expandable local snapshot excerpts, citation jump highlight, and external browser launch.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClipboardItem, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::domain::{OpenWebTabMode, ToastLevel};
use crate::i18n::{Locale, tr};
use crate::state::{
    AppState, CitationVerificationStatus, ResearchPanelSnapshot, ResearchSourceCard,
};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::{ContextMenuBuilder, open_context_menu};
use crate::ui::controls::{ControlSize, ControlTone, action_button, inline_label};

pub(super) fn render_sources_tab(
    app_state: &Entity<AppState>,
    search_input: &Entity<InputState>,
    scroll: &gpui_kit::ScrollHandle,
    snapshot: &ResearchPanelSnapshot,
    palette: &DesktopPalette,
    locale: Locale,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let status_filter = store.research_ui.status_filter;
    let expanded_idx = store.research_ui.expanded_source_index;
    let highlighted_idx = store.research_ui.highlighted_source_index;
    let filtered: Vec<&ResearchSourceCard> = snapshot.sources.iter()
        .filter(|src| src.matches_search(&store.research_ui.search_query)
            && status_filter.is_none_or(|status| src.verification == status))
        .collect();

    let filters: [(Option<CitationVerificationStatus>, &'static str); 4] = [
        (None, tr(locale, "All", "全部")),
        (
            Some(CitationVerificationStatus::Verified),
            CitationVerificationStatus::Verified.label_for(locale),
        ),
        (
            Some(CitationVerificationStatus::Contradicted),
            CitationVerificationStatus::Contradicted.label_for(locale),
        ),
        (
            Some(CitationVerificationStatus::Unverified),
            CitationVerificationStatus::Unverified.label_for(locale),
        ),
    ];

    v_flex()
        .id("research-sources-root")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(
            v_flex()
                .p_3()
                .gap_2()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    Input::new(search_input)
                        .id("research-source-search")
                        .small()
                        .prefix(
                            Icon::new(LucideIcon::Search)
                                .size(palette.controls.icon_sm)
                                .text_color(palette.text_muted),
                        )
                        .cleanable(true),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(filters.into_iter().map(|(val, label)| {
                            let active = status_filter == val;
                            let st = app_state.clone();
                            action_button(
                                ElementId::Name(format!("research-src-filter-{val:?}").into()),
                                label,
                                if active {
                                    ControlTone::Secondary
                                } else {
                                    ControlTone::Ghost
                                },
                                ControlSize::Compact,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                st.update(cx, |s, cx| {
                                    s.store.research_ui.status_filter = val;
                                    cx.notify();
                                });
                            })
                        })),
                ),
        )
        .child(
            v_flex().relative().flex_1().min_h_0().min_w_0().overflow_hidden()
              .child(v_flex()
                .id("research-sources-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll().track_scroll(scroll)
                .p_3()
                .gap_2()
                .when(filtered.is_empty(), |col| {
                    col.child(
                        v_flex()
                            .p_4()
                            .gap_1()
                            .rounded_lg()
                            .bg(palette.bg_surface)
                            .border_1()
                            .border_color(palette.border_subtle)
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_muted)
                                    .child(if snapshot.sources.is_empty() {
                                        tr(
                                            locale,
                                            "No persisted research sources yet. Fetched pages and evidence ledger entries appear here live.",
                                            "暂无已落盘的研究来源。检索抓取的网页与账本证据将在此实时呈现。",
                                        )
                                    } else {
                                        tr(
                                            locale,
                                            "No sources match the current search or filter.",
                                            "当前筛选条件下没有匹配的来源。",
                                        )
                                    }),
                            ),
                    )
                })
                .children(filtered.into_iter().map(|src| {
                    render_source_card(
                        app_state,
                        src,
                        expanded_idx == Some(src.index),
                        highlighted_idx == Some(src.index),
                        palette,
                        locale,
                    )
                })).test_support())
              .vertical_scrollbar(scroll),
        )
        .test_support()
}

fn render_source_card(
    app_state: &Entity<AppState>,
    src: &ResearchSourceCard,
    expanded: bool,
    highlighted: bool,
    palette: &DesktopPalette,
    locale: Locale,
) -> impl IntoElement {
    let idx = src.index;
    let url = src.url.clone();
    let can_open_url = url.starts_with("https://") || url.starts_with("http://");
    let st_toggle = app_state.clone();

    let (badge_bg, badge_fg) = match src.verification {
        CitationVerificationStatus::Verified => (palette.success_soft, palette.success),
        CitationVerificationStatus::Contradicted => (palette.warning_soft, palette.warning),
        CitationVerificationStatus::Unverified => (palette.bg_row_hover, palette.text_muted),
    };

    let border_col = if highlighted {
        palette.accent
    } else {
        palette.border_subtle
    };

    v_flex()
        .id(ElementId::Name(format!("research-source-card-{idx}").into()))
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .p_2p5()
        .gap_1p5()
        .rounded_lg()
        .bg(if highlighted {
            palette.accent_soft.opacity(if palette.is_dark { 0.45 } else { 0.55 })
        } else {
            palette.bg_surface
        })
        .border_1()
        .border_color(border_col)
        .child(
            h_flex()
                .id(ElementId::Name(format!("research-source-hdr-{idx}").into()))
                .w_full()
                .min_w_0()
                .items_start()
                .justify_between()
                .gap_2()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    st_toggle.update(cx, |s, cx| {
                        s.store.research_ui.expanded_source_index =
                            if s.store.research_ui.expanded_source_index == Some(idx) {
                                None
                            } else {
                                Some(idx)
                            };
                        s.store.research_ui.highlighted_source_index = Some(idx);
                        cx.notify();
                    });
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_start()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(palette.accent_soft)
                                .child(
                                    inline_label(format!("[{idx}]"), palette.fonts.micro, palette)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(palette.accent),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(palette.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child(src.title.clone()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_sm()
                        .bg(badge_bg)
                        .child(
                            inline_label(
                                src.verification.label_for(locale),
                                palette.fonts.micro,
                                palette,
                            )
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(badge_fg),
                        ),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            inline_label(
                                src.independence_key.clone(),
                                palette.fonts.micro,
                                palette,
                            )
                            .text_color(palette.text_secondary),
                        )
                        .child(
                            inline_label("·", palette.fonts.micro, palette)
                                .text_color(palette.text_muted),
                        )
                        .child(
                            inline_label(src.channel_label.clone(), palette.fonts.micro, palette)
                                .text_color(palette.text_muted),
                        )
                        .when(!src.fetched_at_utc.is_empty(), |row| {
                            let short_ts: String = src.fetched_at_utc.chars().take(16).collect();
                            row.child(
                                inline_label(format!("· {short_ts}"), palette.fonts.micro, palette)
                                    .text_color(palette.text_muted),
                            )
                        }),
                )
                .when(can_open_url, |row| {
                    let open_href = url.clone();
                    let st_open = app_state.clone();
                    let st_ctx = app_state.clone();
                    let ctx_href = url.clone();
                    row.child(
                        action_button(
                            ElementId::Name(format!("research-source-open-{idx}").into()),
                            tr(locale, "Open", "打开网页"),
                            ControlTone::Ghost,
                            ControlSize::Compact,
                            palette,
                        )
                        .icon(Icon::new(LucideIcon::Globe))
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            let st_web = st_ctx.clone();
                            let href_web = ctx_href.clone();
                            let href_sys = ctx_href.clone();
                            let st_copy = st_ctx.clone();
                            let href_copy = ctx_href.clone();
                            let menu = ContextMenuBuilder::new("research-source-menu")
                                .item(
                                    "src-open-web",
                                    tr(locale, "Open in Web Tab", "在内置网页标签中打开"),
                                    Some(LucideIcon::Globe),
                                    move |_, cx| {
                                        st_web.update(cx, |s, cx| {
                                            let _ = s.store.open_web_url(
                                                &href_web,
                                                OpenWebTabMode::ReuseMatchingUrl,
                                            );
                                            cx.notify();
                                        });
                                    },
                                )
                                .item(
                                    "src-open-system",
                                    tr(locale, "Open in System Browser", "在系统浏览器中打开"),
                                    Some(LucideIcon::ExternalLink),
                                    move |_, cx| {
                                        cx.open_url(&href_sys);
                                    },
                                )
                                .separator()
                                .item(
                                    "src-copy-url",
                                    tr(locale, "Copy URL", "复制链接"),
                                    Some(LucideIcon::Copy),
                                    move |_, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            href_copy.clone(),
                                        ));
                                        st_copy.update(cx, |s, cx| {
                                            s.store.push_toast(
                                                ToastLevel::Info,
                                                tr(locale, "Copied URL", "已复制链接"),
                                                None,
                                            );
                                            cx.notify();
                                        });
                                    },
                                );
                            open_context_menu(&st_ctx, ev.position, menu, window, cx);
                        })
                        .on_click(move |ev, _, cx| {
                            if ev.modifiers().platform || ev.modifiers().control {
                                cx.open_url(&open_href);
                            } else {
                                st_open.update(cx, |s, cx| {
                                    let _ = s.store.open_web_url(
                                        &open_href,
                                        OpenWebTabMode::ReuseMatchingUrl,
                                    );
                                    cx.notify();
                                });
                            }
                        }),
                    )
                }),
        )
        .when(expanded, |col| {
            col.child(
                v_flex()
                    .pt_1p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .when(!src.contradicts.is_empty(), |c| {
                        c.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(palette.warning_soft)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.warning)
                                .child(format!(
                                    "{}: {}",
                                    tr(locale, "Contradicts", "冲突关联"),
                                    src.contradicts.join(", ")
                                )),
                        )
                    })
                    .when_some(src.excerpt.clone(), |c, excerpt| {
                        c.child(
                            div()
                                .p_2()
                                .rounded_md()
                                .bg(palette.bg_sidebar)
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(excerpt),
                        )
                    })
                    .when(src.excerpt.is_none(), |c| {
                        c.child(
                            div()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_muted)
                                .child(tr(
                                    locale,
                                    "No local excerpt preview available.",
                                    "暂无本地快照摘录预览。",
                                )),
                        )
                    }),
            )
        })
        .test_support()
}
