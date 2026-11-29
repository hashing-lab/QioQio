//! TUI / plain-REPL surfaces for the v0.7.0 evolution loop: the `/curate` confirmation
//! modal, the `/distill` Patch unified-diff modal, their key handlers, and the idle hint.

use std::fmt::Write as _;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::curate::CuratorPlan;
use crate::interactive::distill_patch::PendingSkillPatch;
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_state::ChatAppState;

fn modal_rect(area: Rect, min_w: u32, pct: u32) -> Rect {
    let w = ((u32::from(area.width) * pct) / 100)
        .max(min_w)
        .min(u32::from(area.width.saturating_sub(2).max(1)));
    let modal_w = u16::try_from(w).unwrap_or(area.width);
    let modal_h = area.height.saturating_sub(4).clamp(10, 30);
    Rect::new(
        area.x.saturating_add(area.width.saturating_sub(modal_w) / 2),
        area.y.saturating_add(area.height.saturating_sub(modal_h) / 2),
        modal_w,
        modal_h,
    )
}

/// Short bilingual action summary shown above the full report (`Archive:` / `Merge:` / `Keep:`).
pub fn format_curate_summary(plan: &CuratorPlan, locale: Locale) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::CuratePlanArchivedFmt)
            .replace("{names}", &plan.archived_names().join(", "))
    );
    if plan.merges.is_empty() {
        let _ = writeln!(out, "{}", tr(locale, TextKey::CuratePlanMergedFmt).replace("{group}", "(none)"));
    }
    for group in &plan.merges {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::CuratePlanMergedFmt)
                .replace("{group}", &format!("{} <= {}", group.keeper, group.absorbed.join(", ")))
        );
    }
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::CuratePlanKeptFmt).replace("{count}", &plan.keeps.len().to_string())
    );
    out.trim_end().to_owned()
}

/// `--ui plain` preview of a curator plan.
pub fn format_curate_preview_plain(plan: &CuratorPlan, locale: Locale) -> String {
    format!(
        "=== {} ===\n{}\n\n{}\n{}",
        tr(locale, TextKey::CuratePreviewTitle),
        format_curate_summary(plan, locale),
        plan.report_md.trim_end(),
        tr(locale, TextKey::CurateModalFooter)
    )
}

/// `--ui plain` preview of a `/distill` Patch.
pub fn format_skill_patch_preview_plain(pending: &PendingSkillPatch, locale: Locale) -> String {
    let mut out = format!(
        "=== {} ({}) ===\n",
        tr(locale, TextKey::DistillPatchTitle),
        pending.target_path.display()
    );
    if pending.sanitized_count > 0 {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::DistillUntrustedSanitizedFmt)
                .replace("{count}", &pending.sanitized_count.to_string())
                .trim()
        );
    }
    let _ = writeln!(out, "{}", pending.diff_preview.trim_end());
    let _ = writeln!(out, "{}", tr(locale, TextKey::DistillPatchModalFooter));
    out.trim_end().to_owned()
}

fn diff_lines(diff: &str) -> Vec<Line<'static>> {
    diff.lines()
        .take(400)
        .map(|line| {
            let style = if line.starts_with('+') {
                Style::default().fg(Color::Green)
            } else if line.starts_with('-') {
                Style::default().fg(Color::Red)
            } else if line.starts_with("@@") {
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            Line::from(Span::styled(line.to_owned(), style))
        })
        .collect()
}

/// Renders the `/curate` confirmation modal.
pub fn render_curate_modal(frame: &mut Frame<'_>, area: Rect, state: &ChatAppState, plan: &CuratorPlan) {
    if area.width < 20 || area.height < 8 {
        return;
    }
    let rect = modal_rect(area, 60, 86);
    frame.render_widget(Clear, rect);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for line in format_curate_summary(plan, state.locale).lines() {
        lines.push(Line::from(Span::styled(
            line.to_owned(),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::default());
    let protected = plan
        .keeps
        .iter()
        .filter(|(_, r)| r.is_protected())
        .map(|(n, _)| n.clone())
        .collect::<Vec<_>>();
    if !protected.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("{} {}", tr(state.locale, TextKey::CurateProtectedLabel), protected.join(", ")),
            Style::default().fg(Color::Cyan),
        )));
        lines.push(Line::default());
    }
    let max_body = usize::from(rect.height.saturating_sub(6)).saturating_sub(lines.len());
    for line in plan.report_md.lines().take(max_body) {
        lines.push(Line::from(line.to_owned()));
    }
    lines.push(Line::from(Span::styled(
        tr(state.locale, TextKey::CurateModalFooter),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));
    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Magenta))
        .title(format!(" {} ", tr(state.locale, TextKey::CuratePreviewTitle)));
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), rect);
}

/// Renders the `/distill` Patch unified-diff modal.
pub fn render_skill_patch_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &ChatAppState,
    pending: &PendingSkillPatch,
) {
    if area.width < 20 || area.height < 8 {
        return;
    }
    let rect = modal_rect(area, 60, 88);
    frame.render_widget(Clear, rect);
    let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        format!("Target: {}", pending.target_path.display()),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ))];
    if pending.sanitized_count > 0 {
        lines.push(Line::from(Span::styled(
            tr(state.locale, TextKey::DistillUntrustedSanitizedFmt)
                .replace("{count}", &pending.sanitized_count.to_string()),
            Style::default().fg(Color::Yellow),
        )));
    }
    lines.push(Line::default());
    let max_body = usize::from(rect.height.saturating_sub(6));
    lines.extend(diff_lines(&pending.diff_preview).into_iter().take(max_body));
    lines.push(Line::from(Span::styled(
        tr(state.locale, TextKey::DistillPatchModalFooter),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));
    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Green))
        .title(format!(" {} ", tr(state.locale, TextKey::DistillPatchTitle)));
    frame.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), rect);
}

/// Idle-state curator hint rendered as a one-line banner above the composer.
pub fn render_curate_hint(frame: &mut Frame<'_>, area: Rect, hint: &str) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            hint,
            Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(Color::Black)),
        area,
    );
}

fn confirm_or_cancel<T: Clone>(
    state: &mut ChatAppState,
    key: KeyEvent,
    pending: Option<T>,
    on_confirm: fn(T) -> TuiAction,
    cancelled: TextKey,
    on_keep: fn(&mut ChatAppState, T),
) -> TuiAction {
    let Some(value) = pending else {
        return TuiAction::None;
    };
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => on_confirm(value),
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            state.push_system_notice(tr(state.locale, cancelled));
            TuiAction::Redraw
        }
        _ => {
            on_keep(state, value);
            TuiAction::None
        }
    }
}

/// `Enter`/`y` apply, `Esc`/`n` cancel on the `/curate` modal.
pub fn handle_curate_key(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let pending = state.pending_curate.take();
    confirm_or_cancel(
        state,
        key,
        pending,
        TuiAction::ConfirmCurate,
        TextKey::CurateCancelled,
        |s, plan| s.pending_curate = Some(plan),
    )
}

/// `Enter`/`y` patch, `Esc`/`n` cancel on the `/distill` Patch modal.
pub fn handle_skill_patch_key(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let pending = state.pending_skill_patch.take();
    confirm_or_cancel(
        state,
        key,
        pending,
        TuiAction::ConfirmSkillPatch,
        TextKey::DistillCancelled,
        |s, pending| s.pending_skill_patch = Some(pending),
    )
}
