use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::palette::{PaletteItem, PaletteMode, PaletteSection, PaletteState};
use crate::interactive::settings::{PendingSettingsDiff, effort_label};
use crate::interactive::tui_state::ChatAppState;

#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupKey<'a> {
    Section(PaletteSection),
    Provider(&'a str),
}

fn item_group_key(mode: PaletteMode, item: &PaletteItem) -> Option<GroupKey<'_>> {
    match mode {
        PaletteMode::SettingsConsole => Some(GroupKey::Section(item.section)),
        PaletteMode::ModelPicker => item.provider_group().map(GroupKey::Provider),
        _ => None,
    }
}

fn count_distinct_groups(mode: PaletteMode, items: &[&PaletteItem]) -> usize {
    let mut count = 0usize;
    let mut last: Option<GroupKey<'_>> = None;
    for it in items {
        let g = item_group_key(mode, it);
        if g.is_some() && g != last {
            count += 1;
            last = g;
        }
    }
    count
}

fn compute_scroll_start(
    mode: PaletteMode,
    filtered: &[&PaletteItem],
    selected: usize,
    prev_scroll: usize,
    scroll_window: usize,
) -> usize {
    if filtered.is_empty() {
        return 0;
    }
    let sel = selected.min(filtered.len().saturating_sub(1));
    let mut start = prev_scroll.min(sel);
    let rows_needed = |s: usize| -> usize {
        let mut rows = 0usize;
        let mut last: Option<GroupKey<'_>> = None;
        for it in &filtered[s..=sel] {
            let g = item_group_key(mode, it);
            if g.is_some() && g != last {
                rows += 1;
                last = g;
            }
            rows += 1;
        }
        rows
    };
    while start < sel && rows_needed(start) > scroll_window.max(1) {
        start += 1;
    }
    start
}

fn display_pad_or_truncate(s: &str, target_w: usize) -> String {
    if target_w == 0 {
        return String::new();
    }
    let w = UnicodeWidthStr::width(s);
    if w <= target_w {
        let mut out = String::with_capacity(s.len() + target_w - w);
        out.push_str(s);
        for _ in 0..(target_w - w) {
            out.push(' ');
        }
        return out;
    }
    let limit = target_w.saturating_sub(1);
    let mut out = String::new();
    let mut acc = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if acc + cw > limit {
            break;
        }
        out.push(ch);
        acc += cw;
    }
    out.push('…');
    acc += 1;
    while acc < target_w {
        out.push(' ');
        acc += 1;
    }
    out
}

/// Renders the unified bottom-anchored `PaletteWidget` overlay above `bottom_area`.
pub fn render_palette(
    frame: &mut Frame<'_>,
    area: Rect,
    bottom_area: Rect,
    state: &ChatAppState,
    palette: &PaletteState,
) {
    if area.width < 12 || area.height < 6 {
        return;
    }
    let locale = state.locale;
    let max_above = bottom_area.y.saturating_sub(area.y.saturating_add(1));
    let avail_h = if max_above >= 6 {
        max_above
    } else {
        area.height.saturating_sub(2)
    };
    if avail_h < 5 {
        return;
    }

    let filtered = palette.filtered_items();
    let header_rows_total = count_distinct_groups(palette.mode, &filtered);
    let desired_h = u16::try_from(filtered.len().saturating_add(header_rows_total).max(1))
        .unwrap_or(12)
        .saturating_add(6)
        .clamp(7, 18)
        .min(avail_h);

    let w = area.width.saturating_sub(2).max(10);
    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = if max_above >= 6 {
        bottom_area.y.saturating_sub(desired_h).max(area.y.saturating_add(1))
    } else {
        area.y.saturating_add(1)
    };
    let popup_rect = Rect::new(x, y, w, desired_h);
    frame.render_widget(Clear, popup_rect);

    let mut header_spans = vec![Span::styled(
        format!(" {} ", palette.active_title(locale)),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )];
    if palette.mode == PaletteMode::ModelPicker {
        let eff = effort_label(state.active_reasoning_effort());
        header_spans.push(Span::styled(
            format!(" | Effort: ◀ [{eff}] ▶ "),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    } else if matches!(palette.mode, PaletteMode::SettingsConsole | PaletteMode::PluginsConsole) {
        header_spans.push(Span::styled(
            format!(" | Scope: [{}] ", palette.scope.label(locale)),
            Style::default().fg(Color::Green),
        ));
        let sec_txt = palette
            .section_filter
            .map(|s| s.title(locale))
            .unwrap_or("All");
        header_spans.push(Span::styled(
            format!("| [{sec_txt}] "),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("> ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(palette.query.clone()),
    ]));

    let inner_h = usize::from(desired_h.saturating_sub(2));
    // Reserve 1 line for search box + up to 2 lines for detail/footer
    let list_rows = inner_h.saturating_sub(3).max(1);
    let scroll_window = if palette.mode == PaletteMode::SettingsConsole {
        list_rows.saturating_sub(3).max(1)
    } else {
        list_rows
    };
    let start = compute_scroll_start(
        palette.mode,
        &filtered,
        palette.selected,
        palette.scroll_offset,
        scroll_window,
    );

    if filtered.is_empty() {
        if palette.allow_custom_input && !palette.query.trim().is_empty() {
            lines.push(Line::from(vec![
                Span::styled(
                    tr(locale, TextKey::PaletteCustomModelHint),
                    Style::default().fg(Color::Yellow),
                ),
                Span::styled(
                    format!(" {}", palette.query.trim()),
                    Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                ),
            ]));
        } else {
            lines.push(Line::from(Span::styled(
                tr(locale, TextKey::PaletteNoMatches),
                Style::default().fg(Color::DarkGray),
            )));
        }
    } else {
        let inner_w = usize::from(w.saturating_sub(2));
        let vis_end = start.saturating_add(list_rows).min(filtered.len());
        let visible_slice = &filtered[start..vis_end];
        let alias_cap = if inner_w < 68 { 10 } else { 18 };
        let alias_col_w = visible_slice
            .iter()
            .filter_map(|it| it.slash_alias.as_deref())
            .map(UnicodeWidthStr::width)
            .max()
            .map_or(0, |m| m.clamp(8, alias_cap));
        let val_cap = if inner_w < 68 { 14 } else { 26 };
        let val_col_w = visible_slice
            .iter()
            .filter_map(|it| it.value_display.as_deref())
            .map(|v| UnicodeWidthStr::width(v).saturating_add(2))
            .max()
            .map_or(0, |m| m.min(val_cap));
        let dur_col_w = visible_slice
            .iter()
            .filter_map(|it| it.durability.map(|d| UnicodeWidthStr::width(d.label())))
            .max()
            .unwrap_or(0);
        let kv_col_w = visible_slice
            .iter()
            .filter_map(|it| it.kv_impact.map(|k| UnicodeWidthStr::width(k.badge(locale))))
            .max()
            .unwrap_or(0);
        let any_trailing = val_col_w > 0 || dur_col_w > 0 || kv_col_w > 0;
        let kv_reserve = if kv_col_w > 0 {
            if inner_w < 75 {
                kv_col_w.min(12) + 2
            } else {
                kv_col_w + 2
            }
        } else {
            0
        };
        let reserved = 2
            + if alias_col_w > 0 { alias_col_w + 1 } else { 0 }
            + if val_col_w > 0 { val_col_w + 2 } else { 0 }
            + if dur_col_w > 0 { dur_col_w + 1 } else { 0 }
            + kv_reserve;
        let min_label_w = if inner_w < 68 { 10 } else { 14 };
        let avail_label_w = inner_w.saturating_sub(reserved).max(min_label_w);
        let label_col_w = if any_trailing {
            visible_slice
                .iter()
                .map(|it| UnicodeWidthStr::width(it.label(locale)))
                .max()
                .unwrap_or(0)
                .min(avail_label_w)
                .min(42)
        } else {
            0
        };

        let mut last_group: Option<GroupKey<'_>> = None;
        let mut rendered_rows = 0usize;
        for (idx, item) in filtered.iter().enumerate().skip(start) {
            if rendered_rows >= list_rows {
                break;
            }
            if let Some(gk) = item_group_key(palette.mode, item)
                && last_group != Some(gk)
            {
                if rendered_rows + 1 >= list_rows && idx != palette.selected {
                    break;
                }
                last_group = Some(gk);
                let header_line = match gk {
                    GroupKey::Section(sec) => Line::from(Span::styled(
                        format!("── {} ──", sec.title(locale)),
                        Style::default().fg(Color::Blue).add_modifier(Modifier::BOLD),
                    )),
                    GroupKey::Provider(prov) => {
                        let prov_ready = filtered.iter().any(|it| {
                            it.provider_group() == Some(prov) && !it.is_unavailable()
                        });
                        if prov_ready {
                            Line::from(Span::styled(
                                format!(" [{prov}]"),
                                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                            ))
                        } else {
                            let no_key = match locale {
                                Locale::ZhCn => " (未配置 Key)",
                                Locale::EnUs => " (no key)",
                            };
                            Line::from(vec![
                                Span::styled(
                                    format!(" [{prov}]"),
                                    Style::default().fg(Color::DarkGray),
                                ),
                                Span::styled(no_key, Style::default().fg(Color::Red)),
                            ])
                        }
                    }
                };
                lines.push(header_line);
                rendered_rows += 1;
                if rendered_rows >= list_rows {
                    break;
                }
            }

            let is_sel = idx == palette.selected;
            let unavailable = item.is_unavailable();
            let row_style = match (is_sel, unavailable) {
                (true, false) => Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
                (true, true) => Style::default().bg(Color::DarkGray).fg(Color::Gray),
                (false, false) => Style::default(),
                (false, true) => Style::default().fg(Color::DarkGray),
            };
            let gap_style = if is_sel {
                Style::default().bg(Color::DarkGray)
            } else {
                Style::default()
            };
            let alias_style = if unavailable {
                row_style.fg(Color::DarkGray)
            } else {
                row_style.fg(Color::Cyan)
            };
            let val_style = if unavailable {
                if is_sel {
                    Style::default().bg(Color::DarkGray).fg(Color::Red)
                } else {
                    Style::default().fg(Color::Red)
                }
            } else {
                row_style.fg(Color::Green)
            };
            let dur_style = if unavailable {
                row_style.fg(Color::DarkGray)
            } else {
                row_style.fg(Color::Magenta)
            };
            let kv_style = if unavailable {
                row_style.fg(Color::DarkGray)
            } else {
                row_style.fg(Color::Yellow)
            };

            let marker = if is_sel { "▸ " } else { "  " };
            let mut spans = vec![Span::styled(marker, row_style)];
            if alias_col_w > 0 {
                let alias_cell = match item.slash_alias.as_deref() {
                    Some(a) => display_pad_or_truncate(a, alias_col_w),
                    None => " ".repeat(alias_col_w),
                };
                spans.push(Span::styled(alias_cell, alias_style));
                spans.push(Span::styled(" ", gap_style));
            }

            let raw_label = item.label(locale);
            let label_cell = if label_col_w > 0 {
                display_pad_or_truncate(raw_label, label_col_w)
            } else {
                raw_label.to_owned()
            };
            spans.push(Span::styled(label_cell, row_style));

            if val_col_w > 0 {
                spans.push(Span::styled("  ", gap_style));
                let val_cell = match item.value_display.as_deref() {
                    Some(v) => display_pad_or_truncate(&format!("[{v}]"), val_col_w),
                    None => " ".repeat(val_col_w),
                };
                spans.push(Span::styled(val_cell, val_style));
            }
            if dur_col_w > 0 {
                spans.push(Span::styled(" ", gap_style));
                let dur_cell = match item.durability {
                    Some(d) => display_pad_or_truncate(d.label(), dur_col_w),
                    None => " ".repeat(dur_col_w),
                };
                spans.push(Span::styled(dur_cell, dur_style));
            }
            if kv_col_w > 0
                && let Some(kv) = item.kv_impact
            {
                spans.push(Span::styled("  ", gap_style));
                spans.push(Span::styled(kv.badge(locale).to_owned(), kv_style));
            }
            lines.push(Line::from(spans));
            rendered_rows += 1;
        }
    }

    if let Some(sel) = palette.selected_item() {
        lines.push(Line::from(Span::styled(
            format!("  {}", sel.desc(locale)),
            Style::default().fg(Color::DarkGray),
        )));
    }
    let footer = if palette.mode == PaletteMode::ModelPicker {
        tr(locale, TextKey::PaletteModelFooterHint)
    } else {
        tr(locale, TextKey::PaletteFooterHint)
    };
    lines.push(Line::from(Span::styled(
        footer,
        Style::default().fg(Color::DarkGray),
    )));

    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Line::from(header_spans));
    frame.render_widget(Paragraph::new(lines).block(block), popup_rect);
}

/// Renders the NL `/settings` confirmation diff modal.
pub fn render_nl_diff_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &ChatAppState,
    diff: &PendingSettingsDiff,
) {
    if area.width < 20 || area.height < 6 {
        return;
    }
    let locale = state.locale;
    let w = ((u32::from(area.width) * 84) / 100)
        .max(40)
        .min(u32::from(area.width.saturating_sub(2).max(1)));
    let modal_w = u16::try_from(w).unwrap_or(area.width);
    // Keep `min <= max` on short panes (6..9 rows): never ask for more rows than fit.
    let max_h = area.height.saturating_sub(2).max(1);
    let modal_h = u16::try_from(diff.changes.len() * 2 + 6)
        .unwrap_or(14)
        .clamp(8.min(max_h), max_h);
    let x = area.x.saturating_add(area.width.saturating_sub(modal_w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(modal_h) / 2);
    let rect = Rect::new(x, y, modal_w, modal_h);

    frame.render_widget(Clear, rect);
    let mut lines = Vec::new();
    for ch in &diff.changes {
        let title = match locale {
            crate::i18n::Locale::EnUs => &ch.title_en,
            crate::i18n::Locale::ZhCn => &ch.title_zh,
        };
        lines.push(Line::from(vec![
            Span::styled(format!("  {} ", ch.key), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(format!("({title}): {} -> {} ", ch.old_value, ch.new_value)),
            Span::styled(format!("[{}] ", ch.kv_impact.badge(locale)), Style::default().fg(Color::Yellow)),
            Span::styled(format!("[{}]", ch.scope.label(locale)), Style::default().fg(Color::Green)),
        ]));
        if let Some(w) = &ch.warning {
            lines.push(Line::from(Span::styled(
                format!("    ! {w}"),
                Style::default().fg(Color::Red),
            )));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        tr(locale, TextKey::NlDiffFooter),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));

    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Yellow))
        .title(format!(" {} ", tr(locale, TextKey::NlDiffTitle)));
    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        rect,
    );
}
