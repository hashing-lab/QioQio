use std::fmt::Write as _;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::i18n::Locale;
use crate::interactive::history::SessionMetrics;

/// Single agent role lane entry displayed in the collapsible Swarm HUD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwarmLaneStatus {
    pub role_label: String,
    pub status: String,
}

/// Live multi-agent swarm HUD & context/cache telemetry state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwarmHudState {
    pub enabled: bool,
    pub lanes: Vec<SwarmLaneStatus>,
    pub raw_lanes_override: Option<String>,
    pub bb_entries: usize,
    pub bb_findings: usize,
    pub bb_keys_preview: Vec<String>,
    pub intent_lock: Option<String>,
    pub steps: usize,
    pub max_steps: usize,
    pub wall_secs: u64,
    pub max_wall_secs: u64,
    pub tokens: u64,
    pub max_tokens: u64,
    pub context_window_override: Option<u64>,
    pub last_input_tokens: u64,
}

impl Default for SwarmHudState {
    fn default() -> Self {
        Self {
            enabled: true,
            lanes: Vec::new(),
            raw_lanes_override: None,
            bb_entries: 0,
            bb_findings: 0,
            bb_keys_preview: Vec::new(),
            intent_lock: None,
            steps: 0,
            max_steps: 64,
            wall_secs: 0,
            max_wall_secs: 600,
            tokens: 0,
            max_tokens: 500_000,
            context_window_override: None,
            last_input_tokens: 0,
        }
    }
}

fn lane_base_role(label: &str) -> String {
    label
        .split(|c: char| c.is_whitespace() || c == '[')
        .next()
        .unwrap_or(label)
        .trim()
        .to_ascii_lowercase()
}

impl SwarmHudState {
    pub fn set_lane(&mut self, role: &str, status: &str) {
        self.raw_lanes_override = None;
        let base = lane_base_role(role);
        if let Some(existing) = self
            .lanes
            .iter_mut()
            .find(|l| lane_base_role(&l.role_label) == base)
        {
            existing.role_label = role.to_owned();
            existing.status = status.to_owned();
        } else {
            self.lanes.push(SwarmLaneStatus {
                role_label: role.to_owned(),
                status: status.to_owned(),
            });
        }
    }

    pub fn set_blackboard_counts(&mut self, entries: usize, findings: usize) {
        self.bb_entries = entries;
        self.bb_findings = findings;
    }

    pub fn set_intent_lock(&mut self, holder: Option<&str>) {
        self.intent_lock = holder.map(str::to_owned);
    }

    pub fn set_budget_progress(
        &mut self,
        steps: usize,
        max_steps: usize,
        wall_secs: u64,
        max_wall_secs: u64,
        tokens: u64,
        max_tokens: u64,
    ) {
        self.steps = steps;
        self.max_steps = max_steps;
        self.wall_secs = wall_secs;
        self.max_wall_secs = max_wall_secs;
        self.tokens = tokens;
        self.max_tokens = max_tokens;
    }

    pub fn set_context_window(&mut self, tokens: u64) {
        self.context_window_override = Some(tokens);
    }

    pub fn format_lanes_line(&self, locale: Locale) -> String {
        if let Some(raw) = &self.raw_lanes_override {
            return raw.clone();
        }
        if self.lanes.is_empty() {
            return match locale {
                Locale::EnUs => "Swarm: idle (single-turn ready)".to_owned(),
                Locale::ZhCn => "协作泳道: 空闲（单轮就绪）".to_owned(),
            };
        }
        self.lanes
            .iter()
            .map(|l| format!("{} {}", l.role_label, l.status))
            .collect::<Vec<_>>()
            .join(" -> ")
    }
}

/// Estimates default context window size from a model identifier.
pub fn estimate_context_window(model: &str) -> u64 {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("gemini") {
        1_000_000
    } else if lower.contains("claude")
        || lower.contains("gpt-5")
        || lower.contains("codex")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        200_000
    } else {
        128_000
    }
}

pub fn format_compact_k(tokens: u64) -> String {
    if tokens >= 100 {
        format!("{:.1}k", (tokens as f64) / 1000.0)
    } else {
        tokens.to_string()
    }
}

/// Formats `[Ctx XX%] [Cache XX% · saved ~X.Xk]` / `[Ctx XX%] [Cache XX% · 省 ~X.Xk]`.
pub fn format_ctx_cache_badge(
    hud: &SwarmHudState,
    metrics: &SessionMetrics,
    locale: Locale,
) -> String {
    let window = hud
        .context_window_override
        .unwrap_or_else(|| estimate_context_window(&metrics.model));
    let used = if hud.last_input_tokens > 0 {
        hud.last_input_tokens
    } else {
        metrics.usage.input_tokens
    };
    let ctx_pct = if window == 0 {
        0
    } else {
        used.saturating_mul(100)
            .checked_div(window)
            .unwrap_or(0)
            .min(100)
    };
    let cache_pct = if metrics.cache_hit_rate.is_finite() {
        (metrics.cache_hit_rate * 100.0).round().clamp(0.0, 100.0) as u64
    } else {
        0
    };
    let saved = format_compact_k(metrics.usage.cached_tokens);
    match locale {
        Locale::EnUs => format!("[Ctx {ctx_pct}%] [Cache {cache_pct}% · saved ~{saved}]"),
        Locale::ZhCn => format!("[Ctx {ctx_pct}%] [Cache {cache_pct}% · 省 ~{saved}]"),
    }
}

fn mini_bar(used: u64, max: u64, width: usize) -> String {
    let filled = if max == 0 {
        0
    } else {
        let ratio = (used.min(max) as f64) / (max as f64);
        ((ratio * (width as f64)).round() as usize).min(width)
    };
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

/// Renders the compact 2-line collapsible Swarm HUD strip.
pub fn render_swarm_hud(
    frame: &mut Frame<'_>,
    area: Rect,
    hud: &SwarmHudState,
    metrics: &SessionMetrics,
    locale: Locale,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let lanes_txt = hud.format_lanes_line(locale);
    let step_bar = mini_bar(hud.steps as u64, hud.max_steps as u64, 6);
    let steps = hud.steps.max(metrics.step_count);
    let max_steps = hud.max_steps.max(1);
    let tokens = hud.tokens.max(metrics.usage.total_tokens());
    let max_tokens = hud.max_tokens.max(1);
    let lock_txt = hud.intent_lock.as_deref().unwrap_or("-");

    let line1 = Line::from(vec![
        Span::styled(
            " HUD ",
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(lanes_txt, Style::default().fg(Color::Cyan)),
    ]);

    let summary_txt = match locale {
        Locale::EnUs => format!(
            " BB:{} (find:{}) | Lock:{} | Steps:{}/{} [{}] | Wall:{}s/{}s | Tok:{}/{}",
            hud.bb_entries,
            hud.bb_findings,
            lock_txt,
            steps,
            max_steps,
            step_bar,
            hud.wall_secs,
            hud.max_wall_secs,
            format_compact_k(tokens),
            format_compact_k(max_tokens),
        ),
        Locale::ZhCn => format!(
            " 黑板:{} (发现:{}) | 锁:{} | 步数:{}/{} [{}] | 耗时:{}s/{}s | Tok:{}/{}",
            hud.bb_entries,
            hud.bb_findings,
            lock_txt,
            steps,
            max_steps,
            step_bar,
            hud.wall_secs,
            hud.max_wall_secs,
            format_compact_k(tokens),
            format_compact_k(max_tokens),
        ),
    };
    let line2 = Line::from(Span::styled(
        summary_txt,
        Style::default().fg(Color::DarkGray),
    ));

    let widget = Paragraph::new(vec![line1, line2])
        .style(Style::default().bg(Color::Black).fg(Color::White));
    frame.render_widget(widget, area);
}

/// Formats Swarm HUD status and gauges for `--ui plain` `/hud`.
pub fn format_hud_plain(
    hud: &SwarmHudState,
    metrics: &SessionMetrics,
    locale: Locale,
) -> String {
    let mut out = String::new();
    let state_tag = if hud.enabled { "ON" } else { "OFF" };
    let lanes = hud.format_lanes_line(locale);
    let lock_txt = hud.intent_lock.as_deref().unwrap_or("none");
    let badge = format_ctx_cache_badge(hud, metrics, locale);
    let keys = if hud.bb_keys_preview.is_empty() {
        String::new()
    } else {
        format!(" [{}]", hud.bb_keys_preview.join(", "))
    };
    match locale {
        Locale::EnUs => {
            let _ = writeln!(out, "[Swarm HUD: {state_tag}] {lanes}");
            let _ = writeln!(
                out,
                "  Blackboard: {} entries{} ({} findings) | Intent lock: {}",
                hud.bb_entries, keys, hud.bb_findings, lock_txt
            );
            let _ = write!(
                out,
                "  Budget: Steps {}/{} | Wall {}s/{}s | Tokens {}/{} | {}",
                hud.steps.max(metrics.step_count),
                hud.max_steps,
                hud.wall_secs,
                hud.max_wall_secs,
                hud.tokens.max(metrics.usage.total_tokens()),
                hud.max_tokens,
                badge
            );
        }
        Locale::ZhCn => {
            let _ = writeln!(out, "[Swarm HUD: {state_tag}] {lanes}");
            let _ = writeln!(
                out,
                "  黑板条目: {} 条{} ({} 条发现) | 意图锁: {}",
                hud.bb_entries, keys, hud.bb_findings, lock_txt
            );
            let _ = write!(
                out,
                "  预算进度: 步数 {}/{} | 耗时 {}s/{}s | Tokens {}/{} | {}",
                hud.steps.max(metrics.step_count),
                hud.max_steps,
                hud.wall_secs,
                hud.max_wall_secs,
                hud.tokens.max(metrics.usage.total_tokens()),
                hud.max_tokens,
                badge
            );
        }
    }
    out
}
