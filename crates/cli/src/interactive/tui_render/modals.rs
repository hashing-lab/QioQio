use super::*;

pub(super) fn render_hitl_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &ChatAppState,
    modal: &PendingHitlModal,
) {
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
                .title(tr(state.locale, TextKey::ApprovalRequiredTitle));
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
                .title(tr(state.locale, TextKey::AgentQuestionTitle));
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

pub(super) fn wrap_composer(text: &str, cursor_byte: usize, width: u16) -> (Vec<Line<'static>>, u16, u16) {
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
