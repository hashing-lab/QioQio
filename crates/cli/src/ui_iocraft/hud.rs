//! `claude-hud` style live multi-line bottom HUD rendered directly below the
//! bottom-anchored composer.
//!
//! Layout:
//! - Row 1 (always 1 line): `[model] ██░░░░░░░░ 19% | ⏵ act | 🛡 guard | 2 rules | 2 MCPs | 3 skills | 6 mods | ⏱ 1m | ^O expand`
//! - Row 2 (when tools ran/running): `✓ read ×2 | ✓ audited_rg ×1 | ⠋ bash_pty`
//! - Rows 3..4 (when subagents ran/running, max 2): `✓ Explore: Inspect layout (5s)`
//! - Optional final row (when todo counts exist): `✓ All todos complete (5/5)`
//!
//! Every row uses `TextWrap::NoWrap` with progressive width degradation so the
//! HUD never wraps unexpectedly or shifts the composer away from the terminal bottom.

use iocraft::prelude::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::policy::scenario_short_badge;
use crate::ui_core::{HudSubagentActivity, HudToolActivity, SandboxBadge, UiViewSnapshot, WorkMode};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PILL, ACCENT_PRIMARY, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS,
    COLOR_TEXT, COLOR_WARN, SPINNER_FRAMES, format_elapsed_ms, sanitize_terminal_text,
};

const MAX_HUD_SUBAGENT_ROWS: usize = 2;

/// Number of visual rows the `claude-hud` footer will render for `snapshot`.
pub fn hud_line_count(snapshot: &UiViewSnapshot) -> usize {
    let mut rows = 1usize;
    if !snapshot.tool_activity.is_empty() {
        rows += 1;
    }
    rows += snapshot.subagent_activity.len().min(MAX_HUD_SUBAGENT_ROWS);
    if snapshot.todo_progress.is_some_and(|(_, total)| total > 0) {
        rows += 1;
    }
    rows
}

fn mode_badge_and_color(mode: WorkMode) -> (&'static str, Color) {
    match mode {
        WorkMode::Act => (mode.badge(), ACCENT_PRIMARY),
        WorkMode::Plan => (mode.badge(), ACCENT_CODE),
        WorkMode::Auto => (mode.badge(), COLOR_SUCCESS),
        WorkMode::FullAccess => (mode.badge(), COLOR_ERROR),
    }
}

fn sandbox_label_and_color(
    badge: SandboxBadge,
    backend: Option<&str>,
    include_backend: bool,
) -> (String, Color) {
    match badge {
        SandboxBadge::Guard => {
            let label = match backend.filter(|b| include_backend && !b.is_empty()) {
                Some(b) => format!("🛡 guard({})", sanitize_terminal_text(b)),
                None => "🛡 guard".to_owned(),
            };
            (label, COLOR_SUCCESS)
        }
        SandboxBadge::Strict => ("🔒 strict".to_owned(), ACCENT_CODE),
        SandboxBadge::Off => ("⚠ off".to_owned(), COLOR_ERROR),
    }
}

fn ctx_color_for_pct(pct: f32) -> Color {
    if pct >= 80.0 {
        COLOR_ERROR
    } else if pct >= 60.0 {
        COLOR_WARN
    } else {
        COLOR_SUCCESS
    }
}

fn is_default_effort(effort: &str, default_effort: Option<&str>) -> bool {
    let e = effort.trim().to_ascii_lowercase();
    if e.is_empty() {
        return true;
    }
    match default_effort.map(|d| d.trim().to_ascii_lowercase()) {
        Some(ref def) if !def.is_empty() => e == *def,
        _ => e == "medium",
    }
}

fn format_session_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h{}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

fn plural(n: usize, singular: &str, plural_word: &str) -> String {
    if n == 1 {
        format!("1 {singular}")
    } else {
        format!("{n} {plural_word}")
    }
}

/// Renders the `claude-hud` telemetry footer for `snapshot` (drawer closed).
pub fn render_hud_bar(snapshot: &UiViewSnapshot, width: usize) -> AnyElement<'static> {
    render_hud_bar_with_state(snapshot, false, 0, snapshot.session_elapsed_secs, width)
}

/// Renders the `claude-hud` telemetry footer for `snapshot`, adapting `^O` hint to `drawer_open`.
pub fn render_hud_bar_with_drawer(
    snapshot: &UiViewSnapshot,
    drawer_open: bool,
    width: usize,
) -> AnyElement<'static> {
    render_hud_bar_with_state(snapshot, drawer_open, 0, snapshot.session_elapsed_secs, width)
}

/// Renders the full `claude-hud` telemetry footer with live spinner tick and session clock.
pub fn render_hud_bar_with_state(
    snapshot: &UiViewSnapshot,
    drawer_open: bool,
    spinner_tick: usize,
    elapsed_secs: u64,
    width: usize,
) -> AnyElement<'static> {
    let max_w = width.max(20);
    let spinner = SPINNER_FRAMES[spinner_tick % SPINNER_FRAMES.len()];

    let mut rows: Vec<AnyElement<'static>> = Vec::with_capacity(hud_line_count(snapshot));
    rows.push(render_primary_row(snapshot, drawer_open, elapsed_secs, max_w));

    if !snapshot.tool_activity.is_empty() {
        rows.push(render_tools_row(&snapshot.tool_activity, spinner, max_w));
    }

    if !snapshot.subagent_activity.is_empty() {
        let start = snapshot
            .subagent_activity
            .len()
            .saturating_sub(MAX_HUD_SUBAGENT_ROWS);
        let total = snapshot.subagent_activity.len();
        let done = snapshot.subagent_activity.iter().filter(|agent| !agent.running).count();
        let group = (total > 1).then(|| format!("Subagents {done}/{total} done · "));
        for (idx, sub) in snapshot.subagent_activity[start..].iter().enumerate() {
            rows.push(render_subagent_row(
                sub, spinner, max_w, if idx == 0 { group.as_deref() } else { None },
            ));
        }
    }

    if let Some((done, total)) = snapshot.todo_progress
        && total > 0
    {
        rows.push(render_todo_row(done, total, max_w));
    }

    element! {
        View(flex_direction: FlexDirection::Column, width: max_w as u32) {
            #(rows)
        }
    }
    .into_any()
}

fn render_primary_row(
    snapshot: &UiViewSnapshot,
    drawer_open: bool,
    elapsed_secs: u64,
    max_w: usize,
) -> AnyElement<'static> {
    let sep = " | ";
    let sep_w = sep.width();

    let model_raw = if snapshot.model_id.trim().is_empty() {
        "auto".to_owned()
    } else {
        sanitize_terminal_text(&snapshot.model_id)
    };
    let effort_suffix = snapshot
        .reasoning_effort
        .as_deref()
        .filter(|e| !is_default_effort(e, snapshot.default_reasoning_effort.as_deref()))
        .map(|e| format!(" ({})", sanitize_terminal_text(e)));
    let mut model_label = match &effort_suffix {
        Some(suf) => format!("[{model_raw}{suf}]"),
        None => format!("[{model_raw}]"),
    };

    let pct_val = snapshot.context_usage_pct.unwrap_or(0.0).clamp(0.0, 100.0);
    let pct_str = format!("{}%", pct_val.round() as u32);
    let pct_color = ctx_color_for_pct(pct_val);
    let mut bar_cells: usize = 10;

    let (mode_str, mode_color) = mode_badge_and_color(snapshot.work_mode);
    let mode_label = match scenario_short_badge(&snapshot.scenario_id) {
        Some(tag) => format!("{mode_str} {tag}"),
        None => mode_str.to_owned(),
    };
    let (sb_full, sb_color) =
        sandbox_label_and_color(snapshot.sandbox_badge, snapshot.sandbox_backend.as_deref(), true);
    let (sb_short, _) = sandbox_label_and_color(snapshot.sandbox_badge, None, false);

    // Pipe-separated segments ordered by importance (dropped right-to-left when narrow).
    let mut segments: Vec<(String, Color)> = vec![
        (sb_full, sb_color),
        (mode_label, mode_color),
    ];
    if let Some((covered, total)) = snapshot.frontier_progress
        && total > 0
    {
        segments.push((format!("frontier: {covered}/{total}"), ACCENT_PILL));
    }
    // When the Ctrl+O drawer is actively open, keep `^O close` high-priority so
    // the close hint stays visible even on medium-width terminals.
    if drawer_open {
        segments.push(("^O close".to_owned(), ACCENT_PRIMARY));
    }
    if snapshot.rules_count > 0 {
        segments.push((plural(snapshot.rules_count, "rule", "rules"), COLOR_MUTED));
    }
    if snapshot.mcp_server_count > 0 {
        segments.push((plural(snapshot.mcp_server_count, "MCP", "MCPs"), COLOR_MUTED));
    }
    if snapshot.loaded_skills_count > 0 {
        segments.push((plural(snapshot.loaded_skills_count, "skill", "skills"), COLOR_MUTED));
    }
    if snapshot.active_modules_count > 0 {
        segments.push((plural(snapshot.active_modules_count, "mod", "mods"), COLOR_MUTED));
    }
    if elapsed_secs > 0 {
        segments.push((format!("⏱ {}", format_session_duration(elapsed_secs)), COLOR_MUTED));
    }
    if !drawer_open && snapshot.has_foldable_output {
        segments.push(("^O expand".to_owned(), COLOR_DIM));
    }

    let calc_width = |m: &str, cells: usize, segs: &[(String, Color)]| -> usize {
        let bar_w = if cells > 0 { 1 + cells } else { 0 };
        let head_w = m.width() + bar_w + 1 + pct_str.width();
        let tail_w: usize = segs.iter().map(|(s, _)| sep_w + s.width()).sum();
        head_w + tail_w
    };

    // Progressive degradation right-to-left while keeping [model], %, and sandbox badge visible.
    while segments.len() > 2 && calc_width(&model_label, bar_cells, &segments) > max_w {
        segments.pop();
    }
    if calc_width(&model_label, bar_cells, &segments) > max_w {
        segments[0].0 = sb_short;
    }
    if segments.len() > 1 && calc_width(&model_label, bar_cells, &segments) > max_w {
        segments.pop(); // drop mode badge only on very narrow viewports
    }
    if calc_width(&model_label, bar_cells, &segments) > max_w {
        bar_cells = 5;
    }
    if calc_width(&model_label, bar_cells, &segments) > max_w {
        bar_cells = 0;
    }
    if calc_width(&model_label, bar_cells, &segments) > max_w {
        model_label = format!("[{model_raw}]");
    }
    if calc_width(&model_label, bar_cells, &segments) > max_w {
        let rest_w = calc_width("", bar_cells, &segments);
        if max_w > rest_w + 4 {
            let inner_cap = max_w - rest_w - 2;
            model_label = format!("[{}]", clip_width(&model_raw, inner_cap));
        } else {
            segments.clear();
            let pct_w = 1 + pct_str.width();
            let inner_cap = max_w.saturating_sub(pct_w + 2).max(2);
            model_label = format!("[{}]", clip_width(&model_raw, inner_cap));
        }
    }

    let mut spans = Vec::with_capacity(6 + segments.len() * 2);
    spans.push(
        MixedTextContent::new(model_label)
            .color(ACCENT_CODE)
            .weight(Weight::Bold),
    );
    if bar_cells > 0 {
        let mut filled = ((pct_val / 100.0) * bar_cells as f32).round() as usize;
        if pct_val > 0.0 && filled == 0 {
            filled = 1;
        }
        filled = filled.min(bar_cells);
        let empty = bar_cells - filled;
        spans.push(MixedTextContent::new(" "));
        if filled > 0 {
            spans.push(MixedTextContent::new("█".repeat(filled)).color(pct_color));
        }
        if empty > 0 {
            spans.push(MixedTextContent::new("░".repeat(empty)).color(COLOR_DIM));
        }
    }
    spans.push(MixedTextContent::new(format!(" {pct_str}")).color(pct_color));

    for (text, color) in segments {
        spans.push(MixedTextContent::new(sep).color(COLOR_DIM));
        spans.push(MixedTextContent::new(text).color(color));
    }

    element! {
        View(width: max_w as u32) {
            MixedText(contents: spans, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

fn render_tools_row(
    tools: &[HudToolActivity],
    spinner: &str,
    max_w: usize,
) -> AnyElement<'static> {
    // Surface currently running tools first, followed by completed tools in order.
    let mut ordered: Vec<&HudToolActivity> = tools.iter().filter(|t| t.running > 0).collect();
    ordered.extend(tools.iter().filter(|t| t.running == 0));

    let sep = " | ";
    let sep_w = sep.width();
    let mut spans: Vec<MixedTextContent> = Vec::new();
    let mut used = 0usize;
    let total = ordered.len();

    for (idx, tool) in ordered.iter().enumerate() {
        let name = sanitize_terminal_text(&tool.name);
        let (glyph, glyph_color, count_str) = if tool.running > 0 {
            let suffix = if tool.count > 0 {
                format!(" ×{}", tool.count)
            } else {
                String::new()
            };
            (spinner, ACCENT_PRIMARY, suffix)
        } else if tool.failed > 0 {
            ("✗", COLOR_ERROR, format!(" ×{}", tool.count.max(1)))
        } else {
            ("✓", COLOR_SUCCESS, format!(" ×{}", tool.count.max(1)))
        };

        let item_w = glyph.width() + 1 + name.width() + count_str.width();
        let prefix_w = if idx > 0 { sep_w } else { 0 };
        let remaining_after = total.saturating_sub(idx + 1);
        let overflow_reserve = if remaining_after > 0 { sep_w + 4 } else { 0 };

        if idx > 0 && used + prefix_w + item_w + overflow_reserve > max_w {
            let skipped = total - idx;
            spans.push(MixedTextContent::new(format!("{sep}+{skipped}")).color(COLOR_DIM));
            break;
        }
        if idx > 0 {
            spans.push(MixedTextContent::new(sep).color(COLOR_DIM));
            used += sep_w;
        }
        let max_name_w = max_w
            .saturating_sub(used + glyph.width() + 1 + count_str.width())
            .max(4);
        let clipped_name = clip_width(&name, max_name_w);
        used += glyph.width() + 1 + clipped_name.width() + count_str.width();

        spans.push(MixedTextContent::new(format!("{glyph} ")).color(glyph_color));
        spans.push(MixedTextContent::new(clipped_name).color(COLOR_TEXT).weight(
            if tool.running > 0 {
                Weight::Bold
            } else {
                Weight::Normal
            },
        ));
        if !count_str.is_empty() {
            spans.push(MixedTextContent::new(count_str).color(COLOR_DIM));
        }
    }

    element! {
        View(width: max_w as u32) {
            MixedText(contents: spans, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

fn render_subagent_row(
    sub: &HudSubagentActivity,
    spinner: &str,
    max_w: usize,
    group: Option<&str>,
) -> AnyElement<'static> {
    let (glyph, glyph_color) = if sub.running {
        (spinner, ACCENT_PRIMARY)
    } else if sub.failed {
        ("✗", COLOR_ERROR)
    } else {
        ("✓", COLOR_SUCCESS)
    };
    let name = format!("{}{}", group.unwrap_or_default(), sanitize_terminal_text(&sub.name));
    let dur = sub
        .elapsed_ms
        .map(|ms| format!(" ({})", format_elapsed_ms(ms)))
        .unwrap_or_default();
    let fixed_w = glyph.width() + 1 + name.width() + 2 + dur.width();
    let summary_cap = max_w.saturating_sub(fixed_w).max(6);
    let summary = sub.step.filter(|_| sub.running).map_or_else(
        || sub.summary.clone(),
        |step| format!("step {step} · {}", sub.summary),
    );
    let summary = clip_width(&sanitize_terminal_text(&summary), summary_cap);

    let mut spans = vec![
        MixedTextContent::new(format!("{glyph} ")).color(glyph_color),
        MixedTextContent::new(name)
            .color(ACCENT_PILL)
            .weight(Weight::Bold),
        MixedTextContent::new(": ").color(COLOR_DIM),
        MixedTextContent::new(summary).color(COLOR_MUTED),
    ];
    if !dur.is_empty() {
        spans.push(MixedTextContent::new(dur).color(COLOR_DIM));
    }

    element! {
        View(width: max_w as u32) {
            MixedText(contents: spans, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

fn render_todo_row(done: usize, total: usize, max_w: usize) -> AnyElement<'static> {
    let (glyph, glyph_color, label) = if done >= total {
        ("✓", COLOR_SUCCESS, "All todos complete")
    } else {
        ("◐", ACCENT_PRIMARY, "Todos")
    };
    let count = format!(" ({done}/{total})");
    let spans = vec![
        MixedTextContent::new(format!("{glyph} ")).color(glyph_color),
        MixedTextContent::new(label).color(COLOR_TEXT),
        MixedTextContent::new(count).color(COLOR_DIM),
    ];

    element! {
        View(width: max_w as u32) {
            MixedText(contents: spans, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

fn clip_width(s: &str, max_cols: usize) -> String {
    if s.width() <= max_cols {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw + 1 > max_cols {
            out.push('…');
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}
