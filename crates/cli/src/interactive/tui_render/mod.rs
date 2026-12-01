use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Widget, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{RunUiState, TranscriptKind};
use crate::interactive::curate_ui;
use crate::interactive::distill;
use crate::interactive::hud;
use crate::interactive::interception;
use crate::interactive::mode_switch;
use crate::interactive::onboarding::OnboardingSession;
use crate::interactive::palette_render;
use crate::interactive::session_repair;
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
        && state.pending_curate.is_none()
        && state.pending_skill_patch.is_none()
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
    let curate_hint_h = if state.curate_hint.is_some() && area.height >= 10 { 1u16 } else { 0 };

    let [status_area, banner_area, curate_hint_area, hud_area, transcript_area, bottom_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(turn05_h),
        Constraint::Length(curate_hint_h),
        Constraint::Length(hud_h),
        Constraint::Min(3),
        Constraint::Length(bottom_h.min(area.height.saturating_sub(4 + turn05_h + curate_hint_h))),
    ])
    .areas(area);

    render_status_bar(frame, status_area, state);
    if turn05_h > 0
        && let Some(banner) = state.turn05_banner.as_ref()
    {
        mode_switch::render_turn05_banner(frame, banner_area, banner, state.locale);
    }
    if curate_hint_h > 0
        && let Some(hint) = state.curate_hint.as_ref()
    {
        curate_ui::render_curate_hint(frame, curate_hint_area, hint);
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
    if let Some(plan) = state.pending_curate.as_ref() {
        curate_ui::render_curate_modal(frame, area, state, plan);
    }
    if let Some(pending) = state.pending_skill_patch.as_ref() {
        curate_ui::render_skill_patch_modal(frame, area, state, pending);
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
    let repair_rows = if state.pending_repair.is_some() && area.height >= 5 + gauge_rows {
        2u16
    } else {
        0u16
    };
    let hint_rows = u16::try_from(hints.len().min(4))
        .unwrap_or(4)
        .min(area.height.saturating_sub(3 + gauge_rows + interception_rows + repair_rows));
    let [interception_area, repair_area, hint_area, composer_area, gauge_area] = Layout::vertical([
        Constraint::Length(interception_rows),
        Constraint::Length(repair_rows),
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

    if repair_rows > 0
        && let Some(repair) = state.pending_repair.as_ref()
    {
        session_repair::render_repair_banner(frame, repair_area, repair, state.locale);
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
        // Minimal sandbox protection badge: 🛡 guard / 🛡 app-only / 🔒 strict / ⚠ off.
        if let Some(sb) = state.sandbox_status.as_ref() {
            gauge_spans.push(Span::raw(" "));
            let (sandbox_badge, sandbox_color) = match sb.mode {
                qioqio_sandbox::SandboxMode::Guard => {
                    if sb.backend == "os" {
                        ("🛡 guard", Color::Green)
                    } else {
                        ("🛡 app-only", Color::Yellow)
                    }
                }
                qioqio_sandbox::SandboxMode::StrictUntrusted => ("🔒 strict", Color::Green),
                qioqio_sandbox::SandboxMode::Off => ("⚠ sandbox:off", Color::Red),
            };
            gauge_spans.push(Span::styled(
                sandbox_badge,
                Style::default().fg(sandbox_color),
            ));
        }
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
        && state.pending_curate.is_none()
        && state.pending_skill_patch.is_none()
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

mod modals;

use modals::{render_hitl_modal, wrap_composer};
