use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use crate::i18n::{TextKey, tr};
use crate::interactive::palette::{PaletteMode, PaletteSection, PaletteState};
use crate::interactive::settings::{PendingSettingsDiff, effort_label};
use crate::interactive::tui_state::ChatAppState;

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
    let desired_h = u16::try_from(filtered.len().max(1))
        .unwrap_or(10)
        .saturating_add(6)
        .clamp(7, 16)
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
        format!(" {} ", palette.mode.title(locale)),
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
    let mut start = palette.scroll_offset;
    if palette.selected < start {
        start = palette.selected;
    } else if palette.selected >= start + scroll_window {
        start = palette.selected + 1 - scroll_window;
    }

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
        let mut last_section: Option<PaletteSection> = None;
        let mut rendered_rows = 0usize;
        for (idx, item) in filtered.iter().enumerate().skip(start) {
            if rendered_rows >= list_rows {
                break;
            }
            if matches!(palette.mode, PaletteMode::SettingsConsole)
                && last_section != Some(item.section)
                && rendered_rows + 1 < list_rows
            {
                last_section = Some(item.section);
                lines.push(Line::from(Span::styled(
                    format!("── {} ──", item.section.title(locale)),
                    Style::default().fg(Color::Blue).add_modifier(Modifier::BOLD),
                )));
                rendered_rows += 1;
            }
            let is_sel = idx == palette.selected;
            let row_style = if is_sel {
                Style::default().bg(Color::DarkGray).fg(Color::White).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let marker = if is_sel { "▸ " } else { "  " };
            let mut spans = vec![Span::styled(marker, row_style)];
            if let Some(alias) = &item.slash_alias {
                spans.push(Span::styled(
                    format!("{alias:<16} "),
                    row_style.fg(Color::Cyan),
                ));
            }
            spans.push(Span::styled(item.label(locale).to_owned(), row_style));
            if let Some(val) = &item.value_display {
                spans.push(Span::styled(format!(" [{val}]"), row_style.fg(Color::Green)));
            }
            if let Some(dur) = item.durability {
                spans.push(Span::styled(format!(" {}", dur.label()), row_style.fg(Color::Magenta)));
            }
            if let Some(kv) = item.kv_impact {
                spans.push(Span::styled(
                    format!(" {}", kv.badge(locale)),
                    row_style.fg(Color::Yellow),
                ));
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
    let modal_h = u16::try_from(diff.changes.len() * 2 + 6)
        .unwrap_or(14)
        .clamp(8, area.height.saturating_sub(2).max(6));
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
