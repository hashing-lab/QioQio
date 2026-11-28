use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::interactive::controller::RunUiState;
use crate::interactive::tui_state::{ChatAppState, PendingHitlModal};

/// Pure 3-pane `ratatui` renderer for interactive TUI mode (`TestBackend`-compatible).
pub fn render(frame: &mut Frame<'_>, state: &mut ChatAppState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let hints = if state.pending_hitl.is_none() {
        state.matching_slash_hints()
    } else {
        Vec::new()
    };
    let hint_rows = u16::try_from(hints.len().min(4)).unwrap_or(4);

    let composer_inner_w = area.width.saturating_sub(2).max(1);
    let (composer_lines, cursor_col, cursor_row) =
        wrap_composer(&state.input, state.cursor_byte, composer_inner_w);
    let composer_body_h = u16::try_from(composer_lines.len().clamp(1, 5)).unwrap_or(5);
    let composer_box_h = composer_body_h.saturating_add(2);
    let bottom_h = hint_rows.saturating_add(composer_box_h);

    let [status_area, transcript_area, bottom_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(bottom_h.min(area.height.saturating_sub(4))),
    ])
    .areas(area);

    render_status_bar(frame, status_area, state);
    render_transcript(frame, transcript_area, state);
    render_bottom_area(
        frame,
        bottom_area,
        state,
        &hints,
        &composer_lines,
        composer_body_h,
        cursor_col,
        cursor_row,
    );

    if let Some(modal) = state.pending_hitl.as_ref() {
        render_hitl_modal(frame, area, modal);
    }
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, state: &ChatAppState) {
    let (state_label, state_style) = match state.run_state {
        RunUiState::Idle => ("Idle", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
        RunUiState::Running => (
            "Running",
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        RunUiState::AwaitingApproval => (
            "Awaiting Approval",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
    };

    let m = &state.metrics;
    let role_model = if m.model.trim().is_empty() {
        m.role.clone()
    } else {
        format!("{}/{}", m.role, m.model)
    };
    let cache_pct = m.cache_hit_rate * 100.0;

    let line = if area.width >= 118 {
        Line::from(vec![
            Span::styled(" Profile: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                m.profile_id.clone(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" | Role/Model: ", Style::default().fg(Color::DarkGray)),
            Span::raw(role_model),
            Span::styled(" | State: ", Style::default().fg(Color::DarkGray)),
            Span::styled(state_label, state_style),
            Span::styled(" | Steps: ", Style::default().fg(Color::DarkGray)),
            Span::raw(m.step_count.to_string()),
            Span::styled(" | Tokens: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}/{}", m.usage.input_tokens, m.usage.output_tokens)),
            Span::styled(" | Cache: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{cache_pct:.1}% ")),
        ])
    } else {
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                m.profile_id.clone(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" | ", Style::default().fg(Color::DarkGray)),
            Span::raw(role_model),
            Span::styled(" | ", Style::default().fg(Color::DarkGray)),
            Span::styled(state_label, state_style),
            Span::styled(" | Steps:", Style::default().fg(Color::DarkGray)),
            Span::raw(m.step_count.to_string()),
            Span::styled(" | Tok:", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}/{}", m.usage.input_tokens, m.usage.output_tokens)),
            Span::styled(" | Cache:", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{cache_pct:.1}% ")),
        ])
    };

    let bar = Paragraph::new(line).style(Style::default().bg(Color::Black).fg(Color::White));
    frame.render_widget(bar, area);
}

fn render_transcript(frame: &mut Frame<'_>, area: Rect, state: &mut ChatAppState) {
    let title = if state.auto_follow || state.scroll_from_bottom == 0 {
        " Transcript ".to_owned()
    } else {
        format!(" Transcript [SCROLL -{}] ", state.scroll_from_bottom)
    };
    let block = Block::bordered().title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    state.ensure_layout(inner.width);
    let viewport_h = usize::from(inner.height);
    let slice = state.visible_slice(viewport_h);

    let buf = frame.buffer_mut();
    let mut row_offset = 0usize;
    for (rel_idx, item) in state.items.iter().enumerate().skip(slice.first_item) {
        let skip = if rel_idx == slice.first_item {
            slice.skip_lines
        } else {
            0
        };
        for line in item.wrapped_lines().iter().skip(skip) {
            if row_offset >= viewport_h {
                break;
            }
            let row_rect = Rect::new(
                inner.x,
                inner.y.saturating_add(u16::try_from(row_offset).unwrap_or(u16::MAX)),
                inner.width,
                1,
            );
            line.render(row_rect, buf);
            row_offset += 1;
        }
        if row_offset >= viewport_h {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_bottom_area(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &ChatAppState,
    hints: &[&crate::interactive::slash::SlashCommandSpec],
    composer_lines: &[Line<'static>],
    composer_body_h: u16,
    cursor_col: u16,
    cursor_row: u16,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let hint_rows = u16::try_from(hints.len().min(4))
        .unwrap_or(4)
        .min(area.height.saturating_sub(3));
    let [hint_area, composer_area] = Layout::vertical([
        Constraint::Length(hint_rows),
        Constraint::Min(1),
    ])
    .areas(area);

    if hint_rows > 0 {
        let hint_lines: Vec<Line<'static>> = hints
            .iter()
            .take(usize::from(hint_rows))
            .map(|spec| {
                Line::from(vec![
                    Span::styled(
                        format!("  {:<26}", spec.usage),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(spec.description, Style::default().fg(Color::DarkGray)),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(hint_lines), hint_area);
    }

    let mouse_label = if state.mouse_captured { "ON" } else { "OFF" };
    let footer_hint = format!(
        " Enter: Send | Shift/Alt+Enter: Newline | Ctrl+O: Expand | F2: Toggle Mouse Copy ({mouse_label}) "
    );
    let top_title = if let Some(notice) = &state.transient_notice {
        format!(" Input ({notice}) ")
    } else {
        " Input ".to_owned()
    };

    let block = Block::bordered()
        .title_top(top_title)
        .title_bottom(Line::from(footer_hint).style(Style::default().fg(Color::DarkGray)));
    let inner = block.inner(composer_area);

    let scroll_y = cursor_row.saturating_sub(composer_body_h.saturating_sub(1));
    let visible_lines: Vec<Line<'static>> = composer_lines
        .iter()
        .skip(usize::from(scroll_y))
        .take(usize::from(inner.height))
        .cloned()
        .collect();
    let para = Paragraph::new(visible_lines).block(block);
    frame.render_widget(para, composer_area);

    if state.pending_hitl.is_none() && inner.width > 0 && inner.height > 0 {
        let vis_row = cursor_row.saturating_sub(scroll_y).min(inner.height.saturating_sub(1));
        let vis_col = cursor_col.min(inner.width.saturating_sub(1));
        frame.set_cursor_position(Position::new(
            inner.x.saturating_add(vis_col),
            inner.y.saturating_add(vis_row),
        ));
    }
}

fn render_hitl_modal(frame: &mut Frame<'_>, area: Rect, modal: &PendingHitlModal) {
    let modal_w = ((u32::from(area.width) * 76) / 100)
        .max(44)
        .min(u32::from(area.width.saturating_sub(2).max(1)));
    let modal_h = 14u16.min(area.height.saturating_sub(2).max(3));
    let w = u16::try_from(modal_w).unwrap_or(area.width);
    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(modal_h) / 2);
    let modal_rect = Rect::new(x, y, w, modal_h);

    frame.render_widget(Clear, modal_rect);

    match modal {
        PendingHitlModal::Approve { request, .. } => {
            let args_raw =
                serde_json::to_string(&request.arguments).unwrap_or_else(|_| "{}".to_owned());
            let args_preview = truncate_chars(&args_raw, 220);
            let lines = vec![
                Line::from(vec![
                    Span::styled("Agent: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(request.agent_id.as_str().to_owned()),
                    Span::styled("   Tool: ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        request.tool_name.clone(),
                        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("Reason: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(request.reason.clone()),
                ]),
                Line::from(vec![
                    Span::styled("Args: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(args_preview),
                ]),
                Line::default(),
                Line::from(Span::styled(
                    "[Y] Approve   [N / Esc] Reject   [Ctrl+C] Cancel Turn",
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                )),
            ];
            let block = Block::bordered()
                .border_type(BorderType::Double)
                .border_style(Style::default().fg(Color::Yellow))
                .title(" Approval Required ");
            frame.render_widget(
                Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
                modal_rect,
            );
        }
        PendingHitlModal::AskUser {
            request,
            answer,
            cursor_byte,
            selected_option,
            ..
        } => {
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("Agent: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(request.agent_id.as_str().to_owned()),
                ]),
                Line::from(vec![
                    Span::styled("Question: ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        request.question.clone(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ]),
            ];
            if !request.options.is_empty() {
                let mut opt_spans = vec![Span::styled(
                    "Options: ",
                    Style::default().fg(Color::DarkGray),
                )];
                for (idx, opt) in request.options.iter().enumerate() {
                    let is_sel = *selected_option == Some(idx);
                    let style = if is_sel {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::White)
                    };
                    opt_spans.push(Span::styled(format!(" [{}:{opt}] ", idx + 1), style));
                }
                lines.push(Line::from(opt_spans));
            }
            if let Some(def) = &request.default_option {
                lines.push(Line::from(vec![
                    Span::styled("Default: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(def.clone()),
                ]));
            }
            let answer_row_idx = lines.len();
            lines.push(Line::from(vec![
                Span::styled("Answer: ", Style::default().fg(Color::Cyan)),
                Span::raw(answer.clone()),
            ]));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                "[Enter] Submit   [Up/Down] Option   [Esc] Cancel   [Ctrl+C] Cancel Turn",
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )));

            let block = Block::bordered()
                .border_type(BorderType::Double)
                .border_style(Style::default().fg(Color::Cyan))
                .title(" Agent Question ");
            let inner = block.inner(modal_rect);
            frame.render_widget(
                Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
                modal_rect,
            );

            if inner.width > 0 && inner.height > 0 {
                let prefix_w = UnicodeWidthStr::width("Answer: ");
                let before_cur = &answer[..(*cursor_byte).min(answer.len())];
                let ans_w = UnicodeWidthStr::width(before_cur);
                let cx = inner
                    .x
                    .saturating_add(u16::try_from(prefix_w + ans_w).unwrap_or(inner.width))
                    .min(inner.x.saturating_add(inner.width.saturating_sub(1)));
                let cy = inner
                    .y
                    .saturating_add(u16::try_from(answer_row_idx).unwrap_or(0))
                    .min(inner.y.saturating_add(inner.height.saturating_sub(1)));
                frame.set_cursor_position(Position::new(cx, cy));
            }
        }
    }
}

fn wrap_composer(text: &str, cursor_byte: usize, width: u16) -> (Vec<Line<'static>>, u16, u16) {
    let max_w = usize::from(width.max(1));
    let target_cursor = cursor_byte.min(text.len());
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut col = 0usize;
    let mut cursor_col = 0usize;
    let mut cursor_row = 0usize;
    let mut cursor_recorded = false;

    for (byte_idx, ch) in text.char_indices() {
        if !cursor_recorded && byte_idx >= target_cursor {
            cursor_col = col;
            cursor_row = lines.len();
            cursor_recorded = true;
        }
        if ch == '\n' {
            lines.push(Line::from(std::mem::take(&mut current)));
            col = 0;
            continue;
        }
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if col > 0 && col + cw > max_w {
            lines.push(Line::from(std::mem::take(&mut current)));
            col = 0;
        }
        current.push(ch);
        col = col.saturating_add(cw);
    }

    if !cursor_recorded {
        cursor_col = col;
        cursor_row = lines.len();
    }
    lines.push(Line::from(current));
    if lines.is_empty() {
        lines.push(Line::default());
    }

    (
        lines,
        u16::try_from(cursor_col).unwrap_or(u16::MAX),
        u16::try_from(cursor_row).unwrap_or(u16::MAX),
    )
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
