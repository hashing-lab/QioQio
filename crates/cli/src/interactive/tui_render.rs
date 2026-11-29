use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{RunUiState, TranscriptKind};
use crate::interactive::distill;
use crate::interactive::hud;
use crate::interactive::interception;
use crate::interactive::mode_switch;
use crate::interactive::onboarding::OnboardingSession;
use crate::interactive::palette_render;
use crate::interactive::tui_state::{ChatAppState, PendingHitlModal};

/// Pure 3-pane `ratatui` renderer for interactive TUI mode (`TestBackend`-compatible).
pub fn render(frame: &mut Frame<'_>, state: &mut ChatAppState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let hints = if state.pending_hitl.is_none()
        && state.onboarding.is_none()
        && state.palette.is_none()
        && state.pending_nl_diff.is_none()
        && state.pending_distill.is_none()
    {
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
    let gauge_h = if area.height >= 7 { 1 } else { 0 };
    let interception_h = if state.pending_interception.is_some() && area.height >= 9 {
        2u16
    } else {
        0u16
    };
    let bottom_h = interception_h
        .saturating_add(hint_rows)
        .saturating_add(composer_box_h)
        .saturating_add(gauge_h);
    let turn05_h = if state.turn05_banner.is_some() && area.height >= 10 {
        1u16
    } else {
        0u16
    };
    let hud_h = if state.is_hud_visible(area.width) && area.height >= 12 {
        2
    } else {
        0
    };

    let [status_area, banner_area, hud_area, transcript_area, bottom_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(turn05_h),
        Constraint::Length(hud_h),
        Constraint::Min(3),
        Constraint::Length(bottom_h.min(area.height.saturating_sub(4 + turn05_h))),
    ])
    .areas(area);

    render_status_bar(frame, status_area, state);
    if turn05_h > 0
        && let Some(banner) = state.turn05_banner.as_ref()
    {
        mode_switch::render_turn05_banner(frame, banner_area, banner, state.locale);
    }
    if hud_h > 0 {
        hud::render_swarm_hud(frame, hud_area, &state.hud, &state.metrics, state.locale);
    }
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

    if let Some(palette) = state.palette.as_ref() {
        palette_render::render_palette(frame, area, bottom_area, state, palette);
    }
    if let Some(diff) = state.pending_nl_diff.as_ref() {
        palette_render::render_nl_diff_modal(frame, area, state, diff);
    }
    if let Some(pending) = state.pending_distill.as_ref() {
        distill::render_distill_modal(frame, area, state, pending);
    }
    if let Some(onboarding) = state.onboarding.as_ref() {
        render_onboarding_modal(frame, area, onboarding);
    }
    if let Some(modal) = state.pending_hitl.as_ref() {
        render_hitl_modal(frame, area, state, modal);
    }
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, state: &ChatAppState) {
    let locale = state.locale;
    let (state_label, state_style) = match state.run_state {
        RunUiState::Idle => (
            tr(locale, TextKey::StateIdle),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ),
        RunUiState::Running => (
            tr(locale, TextKey::StateRunning),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        RunUiState::AwaitingApproval => (
            tr(locale, TextKey::StateAwaitingApproval),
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
            Span::styled(tr(locale, TextKey::ProfileLabel), Style::default().fg(Color::DarkGray)),
            Span::styled(
                m.profile_id.clone(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Span::styled(tr(locale, TextKey::RoleModelLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(role_model),
            Span::styled(tr(locale, TextKey::StateLabel), Style::default().fg(Color::DarkGray)),
            Span::styled(state_label, state_style),
            Span::styled(tr(locale, TextKey::StepsLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(m.step_count.to_string()),
            Span::styled(tr(locale, TextKey::TokensLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}/{}", m.usage.input_tokens, m.usage.output_tokens)),
            Span::styled(tr(locale, TextKey::CacheLabel), Style::default().fg(Color::DarkGray)),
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
            Span::styled(tr(locale, TextKey::ShortStepsLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(m.step_count.to_string()),
            Span::styled(tr(locale, TextKey::ShortTokensLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}/{}", m.usage.input_tokens, m.usage.output_tokens)),
            Span::styled(tr(locale, TextKey::ShortCacheLabel), Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{cache_pct:.1}% ")),
        ])
    };

    let bar = Paragraph::new(line).style(Style::default().bg(Color::Black).fg(Color::White));
    frame.render_widget(bar, area);
}

fn render_transcript(frame: &mut Frame<'_>, area: Rect, state: &mut ChatAppState) {
    let base_title = tr(state.locale, TextKey::TranscriptTitle);
    let focus_tag = format!(
        "{}: {}",
        tr(state.locale, TextKey::HudFocusedTagPrefix),
        state.hud.focused_name()
    );
    let title = if state.auto_follow || state.scroll_from_bottom == 0 {
        format!(" {base_title} [{focus_tag}] ")
    } else {
        format!(
            " {base_title} [{focus_tag}] [SCROLL -{}] ",
            state.scroll_from_bottom
        )
    };
    let block = Block::bordered().title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    state.ensure_layout(inner.width);
    let viewport_h = usize::from(inner.height);
    let buf = frame.buffer_mut();

    if let Some(target) = state.hud.focused_lane.clone() {
        let norm_target = hud::lane_base_role(&target);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut has_agent_items = false;
        for item in &state.items {
            let is_target_agent = hud::lane_base_role(&item.entry.agent_id) == norm_target;
            if is_target_agent {
                has_agent_items = true;
            }
            if is_target_agent
                || matches!(item.entry.kind, TranscriptKind::System | TranscriptKind::Error)
            {
                lines.extend(item.wrapped_lines().iter().cloned());
            }
        }
        if !has_agent_items {
            for raw_line in state.hud.stream_lines_for(&norm_target) {
                lines.push(Line::from(Span::styled(
                    raw_line.clone(),
                    Style::default().fg(Color::Cyan),
                )));
            }
        }
        if lines.is_empty() {
            let waiting = match state.locale {
                Locale::EnUs => {
                    format!("[{norm_target}] waiting for agent output... (Tab to cycle)")
                }
                Locale::ZhCn => {
                    format!("[{norm_target}] 等待子代理输出...（按 Tab 切换视角）")
                }
            };
            lines.push(Line::from(Span::styled(
                waiting,
                Style::default().fg(Color::DarkGray),
            )));
        }
        let max_scroll = lines.len().saturating_sub(viewport_h);
        let scroll = state.scroll_from_bottom.min(max_scroll);
        let end_row = lines.len().saturating_sub(scroll);
        let start_row = end_row.saturating_sub(viewport_h);
        for (row_offset, line) in lines[start_row..end_row].iter().enumerate() {
            let row_rect = Rect::new(
                inner.x,
                inner
                    .y
                    .saturating_add(u16::try_from(row_offset).unwrap_or(u16::MAX)),
                inner.width,
                1,
            );
            line.render(row_rect, buf);
        }
        return;
    }

    let slice = state.visible_slice(viewport_h);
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
    let gauge_rows = if area.height >= 4 { 1u16 } else { 0u16 };
    let interception_rows = if state.pending_interception.is_some()
        && area.height >= 5 + gauge_rows
    {
        2u16
    } else {
        0u16
    };
    let hint_rows = u16::try_from(hints.len().min(4))
        .unwrap_or(4)
        .min(area.height.saturating_sub(3 + gauge_rows + interception_rows));
    let [interception_area, hint_area, composer_area, gauge_area] = Layout::vertical([
        Constraint::Length(interception_rows),
        Constraint::Length(hint_rows),
        Constraint::Min(1),
        Constraint::Length(gauge_rows),
    ])
    .areas(area);

    if interception_rows > 0
        && let Some(banner) = state.pending_interception.as_ref()
    {
        interception::render_interception_banner(frame, interception_area, banner, state.locale);
    }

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
                    Span::styled(tr(state.locale, spec.desc_key), Style::default().fg(Color::DarkGray)),
                ])
            })
            .collect();
        frame.render_widget(Paragraph::new(hint_lines), hint_area);
    }

    let mouse_label = if state.mouse_captured {
        tr(state.locale, TextKey::OnLabel)
    } else {
        tr(state.locale, TextKey::OffLabel)
    };
    let footer_hint = tr(state.locale, TextKey::FooterHintFmt).replace("{mouse}", mouse_label);
    let input_lbl = tr(state.locale, TextKey::InputTitle);
    let top_title = if let Some(notice) = &state.transient_notice {
        format!(" {input_lbl} ({notice}) ")
    } else {
        format!(" {input_lbl} ")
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

    if gauge_rows > 0 {
        let badge = hud::format_ctx_cache_badge(&state.hud, &state.metrics, state.locale);
        let mut gauge_spans = mode_switch::format_mode_capsule_spans(
            &state.interaction_mode,
            state.locale,
            gauge_area.width,
        );
        gauge_spans.push(Span::raw(" "));
        gauge_spans.push(Span::styled(badge, Style::default().fg(Color::Cyan)));
        let gauge_line = Line::from(gauge_spans);
        frame.render_widget(
            Paragraph::new(gauge_line).style(Style::default().bg(Color::Black)),
            gauge_area,
        );
    }

    if state.pending_hitl.is_none()
        && state.onboarding.is_none()
        && state.palette.is_none()
        && state.pending_nl_diff.is_none()
        && state.pending_distill.is_none()
        && inner.width > 0
        && inner.height > 0
    {
        let vis_row = cursor_row.saturating_sub(scroll_y).min(inner.height.saturating_sub(1));
        let vis_col = cursor_col.min(inner.width.saturating_sub(1));
        frame.set_cursor_position(Position::new(
            inner.x.saturating_add(vis_col),
            inner.y.saturating_add(vis_row),
        ));
    }
}

fn render_onboarding_modal(frame: &mut Frame<'_>, area: Rect, onboarding: &OnboardingSession) {
    let modal_w = ((u32::from(area.width) * 82) / 100)
        .max(48)
        .min(u32::from(area.width.saturating_sub(2).max(1)));
    let modal_h = 20u16.min(area.height.saturating_sub(2).max(4));
    let w = u16::try_from(modal_w).unwrap_or(area.width);
    let x = area.x.saturating_add(area.width.saturating_sub(w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(modal_h) / 2);
    let modal_rect = Rect::new(x, y, w, modal_h);

    frame.render_widget(Clear, modal_rect);
    let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        tr(onboarding.locale, TextKey::SetupTuiHint),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ))];
    lines.push(Line::default());
    let prompt_lines = onboarding.current_prompt_lines();
    if let Some(title_line) = prompt_lines.first() {
        lines.push(Line::from(Span::styled(
            title_line.clone(),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )));
    }
    let opts = onboarding.filtered_options();
    if onboarding.supports_list_selection() && !opts.is_empty() {
        let visible_rows = usize::from(modal_h.saturating_sub(9).max(3));
        let start = onboarding
            .selected_idx
            .saturating_add(1)
            .saturating_sub(visible_rows);
        for (idx, opt) in opts.iter().enumerate().skip(start).take(visible_rows) {
            let is_sel = idx == onboarding.selected_idx;
            let prefix = if is_sel { " ▸ " } else { "   " };
            let style = if is_sel {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            lines.push(Line::from(Span::styled(
                format!("{prefix}{}", opt.label),
                style,
            )));
        }
    } else {
        for l in prompt_lines.iter().skip(1) {
            lines.push(Line::from(l.clone()));
        }
    }
    if let Some(err) = &onboarding.error_message {
        lines.push(Line::from(Span::styled(
            err.clone(),
            Style::default().fg(Color::Red),
        )));
    }
    lines.push(Line::default());
    let filter_label = if onboarding.supports_list_selection() {
        "Filter> "
    } else {
        "> "
    };
    lines.push(Line::from(vec![
        Span::styled(filter_label, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw(onboarding.input_buf.clone()),
    ]));
    lines.push(Line::from(Span::styled(
        format!("↑/↓ Select · Enter Confirm · {}", tr(onboarding.locale, TextKey::SetupEscSkip)),
        Style::default().fg(Color::DarkGray),
    )));

    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Setup Wizard (/setup) ");
    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        modal_rect,
    );
}

fn render_hitl_modal(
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
