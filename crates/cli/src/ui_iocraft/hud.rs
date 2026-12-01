//! Single-line minimal bottom HUD rendered directly below the composer.
//!
//! Layout:
//! `model_id · effort:<level> · ctx <N>% · 🛡 <sandbox_badge> · [?/help]`
//!
//! Automatically omits secondary telemetry fields on narrow terminals so the
//! bar always fits cleanly on one line without ugly wrapping.

use iocraft::prelude::*;
use unicode_width::UnicodeWidthStr;

use crate::ui_core::{SandboxBadge, TokenBudgetStatus, UiViewSnapshot};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS, COLOR_WARN,
    sanitize_terminal_text,
};

fn sandbox_label_and_color(badge: SandboxBadge, backend: Option<&str>) -> (String, Color) {
    match badge {
        SandboxBadge::Guard => {
            let label = match backend {
                Some(b) if !b.is_empty() => format!("🛡 guard({b})"),
                _ => "🛡 guard".to_owned(),
            };
            (label, COLOR_SUCCESS)
        }
        SandboxBadge::Strict => ("🛡 strict".to_owned(), ACCENT_CODE),
        SandboxBadge::Off => ("🛡 off".to_owned(), COLOR_ERROR),
    }
}

/// Renders the compact single-line telemetry HUD for `snapshot` constrained to `width`.
pub fn render_hud_bar(snapshot: &UiViewSnapshot, width: usize) -> AnyElement<'static> {
    let max_w = width.max(20);
    let model = if snapshot.model_id.trim().is_empty() {
        "model:auto".to_owned()
    } else {
        sanitize_terminal_text(&snapshot.model_id)
    };
    let effort = snapshot
        .reasoning_effort
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|e| format!("effort:{}", sanitize_terminal_text(e)));
    let ctx_pct = snapshot.context_usage_pct.unwrap_or(0.0).round() as u32;
    let ctx_str = format!("ctx {ctx_pct}%");
    let ctx_color = match snapshot.token_budget_status {
        TokenBudgetStatus::Ok => COLOR_MUTED,
        TokenBudgetStatus::NearLimit => COLOR_WARN,
        TokenBudgetStatus::Exceeded => COLOR_ERROR,
    };
    let (sb_label, sb_color) =
        sandbox_label_and_color(snapshot.sandbox_badge, snapshot.sandbox_backend.as_deref());
    let help_tag = "[?/help]";
    let sep = " · ";

    // Progressive omission order on narrow terminals: help -> effort -> ctx.
    let mut parts: Vec<(String, Color)> = Vec::new();
    let mut used = 0usize;
    let sep_w = sep.width();

    let push_part = |parts: &mut Vec<(String, Color)>, used: &mut usize, text: String, color: Color| {
        let extra = if parts.is_empty() { 0 } else { sep_w };
        *used += extra + text.width();
        parts.push((text, color));
    };

    // Always include model (clipped if terminal is tiny) + sandbox badge.
    let model_budget = max_w.saturating_sub(sb_label.width() + sep_w).max(8);
    let clipped_model = clip_width(&model, model_budget);
    push_part(&mut parts, &mut used, clipped_model, COLOR_MUTED);

    if let Some(eff) = effort
        && used + sep_w + eff.width() + sep_w + sb_label.width() <= max_w
    {
        push_part(&mut parts, &mut used, eff, COLOR_MUTED);
    }

    if used + sep_w + ctx_str.width() + sep_w + sb_label.width() <= max_w {
        push_part(&mut parts, &mut used, ctx_str, ctx_color);
    }

    push_part(&mut parts, &mut used, sb_label, sb_color);
    if used + sep_w + help_tag.width() <= max_w {
        push_part(&mut parts, &mut used, help_tag.to_owned(), COLOR_DIM);
    }

    let mut spans = Vec::with_capacity(parts.len() * 2);
    for (idx, (text, color)) in parts.into_iter().enumerate() {
        if idx > 0 {
            spans.push(MixedTextContent::new(sep).color(COLOR_DIM));
        }
        spans.push(MixedTextContent::new(text).color(color));
    }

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
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw + 1 > max_cols {
            out.push('…');
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}
