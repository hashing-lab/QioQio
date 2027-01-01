use std::ops::Range;

use gpui_kit::{
    AnyElement, FontWeight, HighlightStyle, Hsla, Pixels, ScrollHandle, StyledText,
};

use super::*;
use crate::ui::composer::popup_items::{
    ComposerPopupItem, build_popup_items, commit_composer_popup_item,
};
use crate::ui::controls::{bubble_divider, bubble_section_heading, style_floating_bubble};

/// Strict height cap for the entire autocomplete popover (header + scrollable list + footer).
pub(crate) const COMPOSER_POPUP_MAX_HEIGHT: f32 = 292.0;
/// Strict height cap for the scrollable candidate list (~6 rows visible at 34px + 2px gap).
const COMPOSER_POPUP_LIST_MAX_HEIGHT: f32 = 216.0;

#[allow(clippy::too_many_arguments)]
fn render_highlighted_span(
    text: &str,
    ranges: &[Range<usize>],
    base_color: Hsla,
    palette: &DesktopPalette,
    font_size: Pixels,
    weight: FontWeight,
    is_mono: bool,
    truncate: bool,
) -> AnyElement {
    let mut el = div()
        .min_w_0()
        .text_size(font_size)
        .font_weight(weight)
        .text_color(base_color)
        .when(is_mono, |d| d.font_family(palette.mono_font_family))
        .when(truncate, gpui_kit::Styled::truncate);

    if ranges.is_empty() {
        el = el.child(text.to_owned());
    } else {
        let hl_style = HighlightStyle {
            color: Some(palette.accent),
            background_color: Some(palette.accent_soft),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let highlights: Vec<(Range<usize>, HighlightStyle)> = ranges
            .iter()
            .filter(|r| r.start < r.end && r.end <= text.len())
            .map(|r| (r.clone(), hl_style))
            .collect();
        el = el.child(StyledText::new(text.to_owned()).with_highlights(highlights));
    }

    el.into_any_element()
}

fn render_keycap_hint(key: &'static str, label: &'static str, palette: &DesktopPalette) -> AnyElement {
    h_flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border_subtle)
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_secondary)
                .child(key),
        )
        .child(
            div()
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(label),
        )
        .into_any_element()
}

fn popup_header_meta(
    kind: ComposerPopupKind,
    is_room: bool,
    has_real_files: bool,
    has_assets: bool,
    has_commits: bool,
    locale: Locale,
) -> (LucideIcon, &'static str, &'static str) {
    match kind {
        ComposerPopupKind::MentionFile if is_room => (
            LucideIcon::AtSign,
            tr(locale, "Mentions", "提及"),
            "@",
        ),
        ComposerPopupKind::MentionFile => (
            LucideIcon::FileCode,
            if has_assets && has_real_files {
                tr(locale, "Attachments", "附件")
            } else if has_assets {
                tr(locale, "Assets", "资产")
            } else if has_real_files {
                tr(locale, "Workspace files", "工作区文件")
            } else {
                tr(locale, "Files", "文件")
            },
            "@",
        ),
        ComposerPopupKind::SlashCommand => (
            LucideIcon::Terminal,
            tr(locale, "Slash commands", "斜杠命令"),
            "/",
        ),
        ComposerPopupKind::Skill => (
            LucideIcon::Sparkles,
            tr(locale, "Local Skills", "本地 Skill"),
            "$",
        ),
        ComposerPopupKind::PullRequest => (
            LucideIcon::GitBranch,
            if has_commits {
                tr(locale, "Recent commits", "近期提交")
            } else {
                tr(locale, "Git refs", "Git 引用")
            },
            "#",
        ),
    }
}

fn popup_empty_copy(kind: ComposerPopupKind, query: &str, locale: Locale) -> String {
    if !query.is_empty() {
        return match locale {
            Locale::EnUs => format!("No matches for \"{query}\""),
            Locale::ZhCn => format!("未找到与 “{query}” 匹配的候选项"),
        };
    }
    match kind {
        ComposerPopupKind::MentionFile => {
            tr(locale, "No matching workspace files", "未找到匹配的工作区文件").to_owned()
        }
        ComposerPopupKind::SlashCommand => {
            tr(locale, "No matching commands", "未找到匹配的斜杠命令").to_owned()
        }
        ComposerPopupKind::Skill => tr(
            locale,
            "No local SKILL.md files found under workspace or $QIOQIO_HOME/skills",
            "工作区或 $QIOQIO_HOME/skills 下未发现本地 SKILL.md 技能文件",
        )
        .to_owned(),
        ComposerPopupKind::PullRequest => tr(
            locale,
            "No recent Git commits in active workspace",
            "当前工作区暂无近期 Git 提交记录",
        )
        .to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_popup_row(
    idx: usize,
    is_selected: bool,
    kind: ComposerPopupKind,
    item: ComposerPopupItem,
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    palette: &DesktopPalette,
    hints: crate::ui::shortcut_hints::ShortcutHints,
) -> AnyElement {
    let st_hover = app_state.clone();
    let st_click = app_state.clone();
    let inp_click = composer_input.clone();
    let item_for_click = item.clone();

    let primary_is_mono = kind != ComposerPopupKind::MentionFile || item.is_room_member;
    let primary_weight = if is_selected {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    let row_bg = if is_selected {
        palette.bg_row_active
    } else {
        gpui_kit::transparent_black()
    };
    let row_hover_bg = if is_selected {
        palette.bg_row_active
    } else {
        palette.bg_row_hover
    };

    h_flex()
        .id(ElementId::Name(item.id.into()))
        .flex_shrink_0()
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .min_h(px(34.0))
        .px_2()
        .py_1p5()
        .gap_2()
        .items_center()
        .justify_between()
        .map(crate::ui::controls::style_menu_row)
        .bg(row_bg)
        .hover(move |s| s.bg(row_hover_bg))
        .on_hover(move |hovered, _, cx| {
            if *hovered && st_hover.read(cx).store.composer_popup_selected != idx {
                st_hover.update(cx, |s, cx| {
                    s.store.composer_popup_selected = idx;
                    cx.notify();
                });
            }
        })
        .on_click(move |_, window, cx| {
            commit_composer_popup_item(
                &st_click,
                &inp_click,
                &item_for_click,
                false,
                window,
                cx,
            );
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                // Left 2.5px accent bar indicating active keyboard selection
                .child(
                    div()
                        .w(px(2.5))
                        .h(px(16.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(if is_selected {
                            palette.accent
                        } else {
                            gpui_kit::transparent_black()
                        }),
                )
                // Semantic icon badge
                .child(
                    div()
                        .w(px(20.0))
                        .h(px(20.0))
                        .flex_shrink_0()
                        .rounded_md()
                        .bg(if is_selected {
                            palette.accent_soft
                        } else {
                            palette.bg_surface
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(item.icon)
                                .size(palette.icon(12.0))
                                .text_color(if is_selected {
                                    palette.accent
                                } else {
                                    palette.text_muted
                                }),
                        ),
                )
                // Primary + optional inline `<arg>` / parent directory slot
                .child({
                    let primary_el = div().flex_shrink_0().child(render_highlighted_span(
                        &item.primary,
                        &item.primary_highlights,
                        palette.text_primary,
                        palette,
                        palette.fonts.xs,
                        primary_weight,
                        primary_is_mono,
                        false,
                    ));
                    if kind == ComposerPopupKind::SlashCommand {
                        h_flex()
                            .flex_shrink_0()
                            .min_w(px(168.0))
                            .items_center()
                            .gap_1p5()
                            .child(primary_el)
                            .when_some(item.secondary, |slot, sec| {
                                slot.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(palette.bg_surface)
                                        .border_1()
                                        .border_color(palette.border_subtle)
                                        .font_family(palette.mono_font_family)
                                        .text_size(palette.fonts.micro)
                                        .text_color(palette.text_muted)
                                        .child(sec),
                                )
                            })
                            .into_any_element()
                    } else {
                        h_flex()
                            .when(item.description.is_empty(), gpui_kit::Styled::flex_1)
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(primary_el)
                            .when_some(item.secondary, |slot, sec| {
                                slot.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(render_highlighted_span(
                                            &sec,
                                            &item.secondary_highlights,
                                            palette.text_muted,
                                            palette,
                                            palette.fonts.micro,
                                            FontWeight::NORMAL,
                                            false,
                                            true,
                                        )),
                                )
                            })
                            .into_any_element()
                    }
                })
                // Single-line truncated description
                .when(!item.description.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(render_highlighted_span(
                                &item.description,
                                &item.description_highlights,
                                if is_selected {
                                    palette.text_secondary
                                } else {
                                    palette.text_muted
                                },
                                palette,
                                palette.fs(11.5),
                                FontWeight::NORMAL,
                                false,
                                true,
                            )),
                    )
                }),
        )
        // Optional trailing shortcut or skill-source micro pill
        .when_some(item.badge.and_then(|badge| {
            if kind != ComposerPopupKind::SlashCommand {
                return Some(badge);
            }
            if badge == "Shift+Tab" {
                return hints.shift().then_some(badge);
            }
            hints.primary().then(|| match badge.as_str() {
                "Ctrl+D" => crate::ui::shortcut_hints::ShortcutHints::primary_label("D"),
                "Ctrl+J" => crate::ui::shortcut_hints::ShortcutHints::primary_label("J"),
                _ => badge,
            })
        }), |row, badge| {
            row.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.5))
                    .rounded(palette.controls.radius_sm)
                    .bg(palette.bg_surface)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .font_family(palette.mono_font_family)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(badge),
            )
        })
        .test_support()
        .into_any_element()
}

pub(super) fn render_composer_popup(
    app_state: &Entity<AppState>,
    composer_input: &Entity<TextareaState>,
    popup_scroll: &ScrollHandle,
    kind: ComposerPopupKind,
    palette: &DesktopPalette,
    hints: crate::ui::shortcut_hints::ShortcutHints,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let locale = store.active_locale();
    let query = store.composer_popup_query.trim().to_owned();
    let is_room = store
        .active_thread()
        .is_some_and(crate::domain::Thread::is_multi_agent_room);
    let has_real_files = !store.workspace_files.is_empty();
    let has_commits = !store.recent_git_commits.is_empty();

    let catalog = build_popup_items(store, kind, &query, locale);
    let has_assets = catalog.items.iter().any(|i| i.id.starts_with("ma-"));
    let item_count = catalog.items.len();
    let selected = if item_count == 0 {
        0
    } else {
        store.composer_popup_selected.min(item_count - 1)
    };
    let selected_is_room_member = catalog
        .items
        .get(selected)
        .is_some_and(|item| item.is_room_member);

    let (header_icon, header_title, trigger_sym) =
        popup_header_meta(kind, is_room, has_real_files, has_assets, has_commits, locale);

    let counter_text = if item_count == 0 {
        format!("0 / {}", catalog.total_available)
    } else if catalog.total_available > item_count && !query.is_empty() {
        format!("{} / {} ({})", selected + 1, item_count, catalog.total_available)
    } else {
        format!("{} / {}", selected + 1, item_count)
    };

    let header = h_flex()
        .flex_shrink_0()
        .w_full()
        .px_3()
        .py_1p5()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(palette.bg_surface)
        .rounded_tl(px(crate::ui::controls::FLOATING_BUBBLE_INNER_RADIUS))
        .rounded_tr(px(crate::ui::controls::FLOATING_BUBBLE_INNER_RADIUS))
        .border_b_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .child(
                    Icon::new(header_icon)
                        .size(palette.icon(12.5))
                        .text_color(palette.accent),
                )
                .child(
                    crate::ui::controls::inline_label(header_title, palette.fs(11.5), palette)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary),
                )
                .child(
                    div()
                        .px_1p5()
                        .py(px(0.5))
                        .rounded(px(4.0))
                        .bg(palette.accent_soft)
                        .font_family(palette.mono_font_family)
                        .text_size(palette.fonts.micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.accent)
                        .child(trigger_sym),
                )
                .when(!query.is_empty(), |left| {
                    left.child(
                        div()
                            .max_w(px(220.0))
                            .truncate()
                            .px_1p5()
                            .py(px(0.5))
                            .rounded(px(4.0))
                            .bg(palette.bg_row_hover)
                            .font_family(palette.mono_font_family)
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_secondary)
                            .child(format!("\"{query}\"")),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .font_family(palette.mono_font_family)
                .text_size(palette.fonts.micro)
                .text_color(palette.text_muted)
                .child(counter_text),
        );

    let body: AnyElement = if catalog.items.is_empty() {
        h_flex()
            .w_full()
            .px_3()
            .py_5()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(LucideIcon::Search)
                    .size(palette.icon(13.0))
                    .text_color(palette.text_muted),
            )
            .child(
                crate::ui::controls::inline_label(
                    popup_empty_copy(kind, &query, locale),
                    palette.fonts.xs,
                    palette,
                )
                .text_color(palette.text_muted),
            )
            .into_any_element()
    } else {
        let show_room_groups = kind == ComposerPopupKind::MentionFile
            && catalog.items.iter().any(|item| item.is_room_member);
        let first_file_idx = show_room_groups
            .then(|| catalog.items.iter().position(|item| !item.is_room_member))
            .flatten();
        let rows: Vec<AnyElement> = catalog
            .items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let row = render_popup_row(
                    idx,
                    idx == selected,
                    kind,
                    item,
                    app_state,
                    composer_input,
                    palette,
                    hints,
                );
                if show_room_groups && idx == 0 {
                    v_flex()
                        .w_full()
                        .gap(px(2.0))
                        .child(bubble_section_heading(
                            tr(locale, "Room members", "房间成员"),
                            palette,
                        ))
                        .child(row)
                        .into_any_element()
                } else if first_file_idx == Some(idx) {
                    v_flex()
                        .w_full()
                        .gap(px(2.0))
                        .child(bubble_divider(palette))
                        .child(bubble_section_heading(
                            if has_assets {
                                tr(locale, "Attachments", "附件")
                            } else {
                                tr(locale, "Workspace files", "工作区文件")
                            },
                            palette,
                        ))
                        .child(row)
                        .into_any_element()
                } else {
                    row
                }
            })
            .collect();

        div()
            .relative()
            .w_full()
            .max_h(px(COMPOSER_POPUP_LIST_MAX_HEIGHT))
            .overflow_hidden()
            .child(
                v_flex()
                    .id("composer-popup-scroll")
                    .w_full()
                    .max_h(px(COMPOSER_POPUP_LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .track_scroll(popup_scroll)
                    .p_1p5()
                    .pr_2p5()
                    .gap(px(2.0))
                    .children(rows),
            )
            .child(crate::ui::controls::scroll_bottom_fade(
                popup_scroll,
                palette.bg_surface_elevated,
                px(if hints.any() { 0.0 } else { crate::ui::controls::FLOATING_BUBBLE_INNER_RADIUS }),
            ))
            .vertical_scrollbar(popup_scroll)
            .into_any_element()
    };

    let footer = h_flex()
        .id("composer-shortcut-hints")
        .test_support()
        .flex_shrink_0()
        .w_full()
        .px_3()
        .py_1p5()
        .items_center()
        .justify_between()
        .gap_2()
        .bg(palette.bg_surface)
        .rounded_bl(px(crate::ui::controls::FLOATING_BUBBLE_INNER_RADIUS))
        .rounded_br(px(crate::ui::controls::FLOATING_BUBBLE_INNER_RADIUS))
        .border_t_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(render_keycap_hint(
                    "↑↓",
                    tr(locale, "Navigate", "选择"),
                    palette,
                ))
                .child(render_keycap_hint(
                    "Tab",
                    tr(locale, "Complete", "补全"),
                    palette,
                ))
                .child(render_keycap_hint(
                    "↵",
                    if selected_is_room_member {
                        tr(locale, "Insert mention", "插入提及")
                    } else {
                        tr(locale, "Attach selected", "添加选中项")
                    },
                    palette,
                ))
                .child(render_keycap_hint(
                    "Esc",
                    tr(locale, "Close", "关闭"),
                    palette,
                )),
        )
        .when(item_count > 6, |ftr| {
            ftr.child(
                div()
                    .flex_shrink_0()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(tr(locale, "Scrollable · PgUp/PgDn", "可滚动 · PgUp/PgDn")),
            )
        });

    let container = style_floating_bubble(
        v_flex()
            .id("composer-autocomplete-popup")
            // Keep wheel events inside suggestions, including at either scroll edge.
            .occlude()
            .w_full()
            .max_h(px(COMPOSER_POPUP_MAX_HEIGHT))
            .overflow_hidden()
            .child(header)
            .child(body)
            .when(hints.any(), |popup| popup.child(footer)),
        palette,
    )
    .test_support();

    motion::animate_popover_for(container, "anim-pop-composer-autocomplete", Placement::Top)
}
