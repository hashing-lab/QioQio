use std::collections::BTreeMap;
use std::fmt::Write as _;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::SessionMetrics;

const MAX_AGENT_STREAM_LINES: usize = 120;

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
    pub focused_lane: Option<String>,
    pub agent_streams: BTreeMap<String, Vec<String>>,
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
    pub m13_saved_bytes: u64,
    pub m13_compressed_calls: u64,
}

impl Default for SwarmHudState {
    fn default() -> Self {
        Self {
            enabled: true,
            lanes: Vec::new(),
            raw_lanes_override: None,
            focused_lane: None,
            agent_streams: BTreeMap::new(),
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
            m13_saved_bytes: 0,
            m13_compressed_calls: 0,
        }
    }
}

pub(crate) fn lane_base_role(label: &str) -> String {
    label
        .split(|c: char| c.is_whitespace() || c == '[')
        .next()
        .unwrap_or(label)
        .trim()
        .to_ascii_lowercase()
}

impl SwarmHudState {
    pub fn focused_name(&self) -> &str {
        self.focused_lane.as_deref().unwrap_or("main")
    }

    pub fn lane_role_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for lane in &self.lanes {
            let base = lane_base_role(&lane.role_label);
            if !base.is_empty() && base != "main" && !out.contains(&base) {
                out.push(base);
            }
        }
        for key in self.agent_streams.keys() {
            let base = lane_base_role(key);
            if !base.is_empty() && base != "main" && !out.contains(&base) {
                out.push(base);
            }
        }
        out
    }

    pub fn set_focus(&mut self, target: Option<&str>) {
        self.focused_lane = target
            .map(lane_base_role)
            .filter(|id| !id.is_empty() && id != "main");
    }

    pub fn cycle_focus(&mut self) -> Option<String> {
        let roles = self.lane_role_ids();
        if roles.is_empty() {
            self.focused_lane = None;
            return None;
        }
        let next = match self.focused_lane.as_deref() {
            None => Some(roles[0].clone()),
            Some(cur) => {
                let norm = lane_base_role(cur);
                match roles.iter().position(|r| r == &norm) {
                    Some(idx) if idx + 1 < roles.len() => Some(roles[idx + 1].clone()),
                    Some(_) => None,
                    None => Some(roles[0].clone()),
                }
            }
        };
        self.focused_lane = next.clone();
        next
    }

    pub fn push_agent_line(&mut self, agent_id: &str, line: impl Into<String>) {
        let key = lane_base_role(agent_id);
        if key.is_empty() {
            return;
        }
        let text = line.into();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let buf = self.agent_streams.entry(key).or_default();
        buf.push(trimmed.to_owned());
        if buf.len() > MAX_AGENT_STREAM_LINES {
            let drain_n = buf.len() - MAX_AGENT_STREAM_LINES;
            buf.drain(0..drain_n);
        }
    }

    pub fn focused_stream_lines(&self) -> &[String] {
        self.focused_lane
            .as_deref()
            .map(|id| self.stream_lines_for(id))
            .unwrap_or(&[])
    }

    pub fn stream_lines_for(&self, agent_id: &str) -> &[String] {
        let key = lane_base_role(agent_id);
        self.agent_streams
            .get(&key)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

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
        let focused = self.focused_lane.as_deref().map(lane_base_role);
        self.lanes
            .iter()
            .map(|l| {
                let is_focused = focused
                    .as_deref()
                    .is_some_and(|f| lane_base_role(&l.role_label) == f);
                if is_focused {
                    format!("▸{} {}", l.role_label, l.status)
                } else {
                    format!("{} {}", l.role_label, l.status)
                }
            })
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
    let mut base = match locale {
        Locale::EnUs => format!("[Ctx {ctx_pct}%] [Cache {cache_pct}% · saved ~{saved}]"),
        Locale::ZhCn => format!("[Ctx {ctx_pct}%] [Cache {cache_pct}% · 省 ~{saved}]"),
    };
    if hud.m13_saved_bytes > 0 {
        let kb = format!("{:.1}", (hud.m13_saved_bytes as f64) / 1024.0);
        let tag = tr(locale, TextKey::HudM13SavedFmt).replace("{kb}", &kb);
        base.push(' ');
        base.push_str(&tag);
    }
    base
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

    let focus_tag = format!(
        "[{}: {}]",
        tr(locale, TextKey::HudFocusedTagPrefix),
        hud.focused_name()
    );
    let line1 = if hud.focused_lane.is_some() {
        Line::from(vec![
            Span::styled(
                " HUD ",
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                format!(" {focus_tag} "),
                Style::default()
                    .bg(Color::Yellow)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(lanes_txt, Style::default().fg(Color::Cyan)),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                " HUD ",
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(lanes_txt, Style::default().fg(Color::Cyan)),
            Span::raw("  "),
            Span::styled(focus_tag, Style::default().fg(Color::DarkGray)),
        ])
    };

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
    let focus_lbl = tr(locale, TextKey::HudFocusedTagPrefix);
    let focus_name = hud.focused_name();
    let keys = if hud.bb_keys_preview.is_empty() {
        String::new()
    } else {
        format!(" [{}]", hud.bb_keys_preview.join(", "))
    };
    match locale {
        Locale::EnUs => {
            let _ = writeln!(
                out,
                "[Swarm HUD: {state_tag} | {focus_lbl}: {focus_name}] {lanes}"
            );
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
            let _ = writeln!(
                out,
                "[Swarm HUD: {state_tag} | {focus_lbl}: {focus_name}] {lanes}"
            );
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
    if hud.focused_lane.is_some() {
        let stream = hud.focused_stream_lines();
        if !stream.is_empty() {
            let start = stream.len().saturating_sub(10);
            let _ = write!(out, "\n  Stream ({focus_name}):");
            for line in &stream[start..] {
                let _ = write!(out, "\n    {line}");
            }
        }
    }
    out
}
