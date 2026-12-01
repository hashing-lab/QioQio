use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_sandbox::{ScopedNetProxy, is_cloud_metadata_host};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::auth::store::{update_toml_file, update_user_config};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::settings::SettingScope;
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_state::ChatAppState;
use crate::policy::ensure_qioqio_git_excluded;

/// User disposition choice on an actionable interception banner (`[1]` / `[2]` / `[3]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterceptionChoice {
    AllowOnce,
    AllowSession,
    KeepBlocked,
}

impl InterceptionChoice {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "once" => Some(Self::AllowOnce),
            "2" | "session" | "allow" => Some(Self::AllowSession),
            "3" | "keep" | "block" | "dismiss" | "cancel" => Some(Self::KeepBlocked),
            _ => None,
        }
    }

    pub const fn audit_decision(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowSession => "allow_session",
            Self::KeepBlocked => "keep_blocked",
        }
    }
}

/// Source subsystem that triggered the interception banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterceptionKind {
    ScopedNetProxy,
    M10Policy,
}

/// Active interception notice surfaced to TUI / plain REPL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterceptionBanner {
    pub kind: InterceptionKind,
    pub target: String,
    pub host: String,
    pub reason: String,
    pub selected_idx: usize,
}

impl InterceptionBanner {
    pub fn from_net_event(target: &str, reason: &str) -> Self {
        let host = extract_target_host(target).unwrap_or_else(|_| target.trim().to_owned());
        Self {
            kind: InterceptionKind::ScopedNetProxy,
            target: target.trim().to_owned(),
            host,
            reason: reason.trim().to_owned(),
            selected_idx: 0,
        }
    }

    pub fn from_m10_block(tool: &str, reason: &str) -> Self {
        Self {
            kind: InterceptionKind::M10Policy,
            target: tool.trim().to_owned(),
            host: tool.trim().to_owned(),
            reason: reason.trim().to_owned(),
            selected_idx: 0,
        }
    }
}

/// Validates and extracts a bare host/IP from a `host`, `host:port`, `[ipv6]:port`,
/// bare IPv6, or unbracketed `ipv6:port` (such as `BlockedNetEvent.target` `"fe80::1:80"`
/// or `"2001:db8::1:443"`), rejecting wildcards (`*`) and cloud metadata targets fail-closed.
pub fn extract_target_host(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains(['/', '?', '#', '@', '*'])
    {
        bail!("invalid network interception target '{raw}'");
    }

    let extracted = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((inner, after)) = rest.split_once(']') else {
            bail!("malformed bracketed target '{raw}'");
        };
        if inner.is_empty() {
            bail!("empty bracketed host '{raw}'");
        }
        if let Some(port_str) = after.strip_prefix(':') {
            if port_str.parse::<u16>().is_err() {
                bail!("invalid port in '{raw}'");
            }
        } else if !after.is_empty() {
            bail!("unexpected suffix in '{raw}'");
        }
        inner
    } else {
        let colon_count = trimmed.matches(':').count();
        if colon_count == 1 {
            let Some((h, p)) = trimmed.rsplit_once(':') else {
                bail!("invalid host:port '{raw}'");
            };
            if h.is_empty() || p.parse::<u16>().is_err() {
                bail!("invalid host:port '{raw}'");
            }
            h
        } else if colon_count >= 2 {
            if is_cloud_metadata_host(trimmed) {
                bail!("cloud metadata target '{raw}' cannot be allowlisted");
            }
            if let Some((prefix, p)) = trimmed.rsplit_once(':')
                && p.parse::<u16>().is_ok()
                && prefix.parse::<Ipv6Addr>().is_ok()
            {
                if is_cloud_metadata_host(prefix) {
                    bail!("cloud metadata target '{raw}' cannot be allowlisted");
                }
                prefix
            } else if trimmed.parse::<Ipv6Addr>().is_ok() {
                trimmed
            } else {
                bail!("invalid IPv6 target '{raw}'");
            }
        } else {
            trimmed
        }
    };

    let norm = extracted
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if norm.is_empty() || norm.contains('*') {
        bail!("invalid host '{raw}'");
    }
    if is_cloud_metadata_host(&norm) {
        bail!("cloud metadata target '{norm}' cannot be allowlisted");
    }
    Ok(norm)
}

/// Applies `[1]` / `[2]` / `[3]` directly to a live `ScopedNetProxy`, rejecting wildcards
/// and cloud metadata targets fail-closed before mutating proxy state.
pub async fn handle_net_interception_choice(
    proxy: &ScopedNetProxy,
    target: &str,
    choice: InterceptionChoice,
) -> Result<String> {
    if choice == InterceptionChoice::KeepBlocked {
        return Ok(target.trim().to_owned());
    }
    let host = extract_target_host(target)?;
    // Cloud-metadata approvals live in dedicated bypass sets: `normalize_domain_entry`
    // refuses metadata hosts on purpose, so the plain domain allowlist cannot unblock them.
    if qioqio_sandbox::is_cloud_metadata_host(&host) {
        match choice {
            InterceptionChoice::AllowOnce => proxy.add_metadata_bypass_once(&host).await,
            InterceptionChoice::AllowSession => proxy.add_metadata_bypass(&host).await,
            InterceptionChoice::KeepBlocked => {}
        }
        return Ok(host);
    }
    match choice {
        InterceptionChoice::AllowOnce => {
            proxy.add_allowed_domain_once(&host).await;
        }
        InterceptionChoice::AllowSession => {
            proxy.add_allowed_domain(&host).await;
        }
        InterceptionChoice::KeepBlocked => {}
    }
    Ok(host)
}

fn append_domain_patch(tbl: &mut toml::Table, domain: &str) {
    let safety = tbl
        .entry("safety".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if !safety.is_table() {
        *safety = toml::Value::Table(toml::Table::new());
    }
    let Some(safety_tbl) = safety.as_table_mut() else {
        return;
    };

    match safety_tbl.get_mut("allowed_domains") {
        Some(toml::Value::Array(arr)) => {
            if !arr.iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(domain))
            }) {
                arr.push(toml::Value::String(domain.to_owned()));
            }
        }
        Some(toml::Value::Table(patch)) => {
            let append_entry = patch
                .entry("$append".to_owned())
                .or_insert_with(|| toml::Value::Array(Vec::new()));
            if !append_entry.is_array() {
                *append_entry = toml::Value::Array(Vec::new());
            }
            if let Some(arr) = append_entry.as_array_mut()
                && !arr.iter().any(|v| {
                    v.as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(domain))
                })
            {
                arr.push(toml::Value::String(domain.to_owned()));
            }
        }
        _ => {
            let mut patch = toml::Table::new();
            patch.insert(
                "$append".to_owned(),
                toml::Value::Array(vec![toml::Value::String(domain.to_owned())]),
            );
            safety_tbl.insert("allowed_domains".to_owned(), toml::Value::Table(patch));
        }
    }
}

/// Persists an allowlisted domain for `[2]` to Project `<workdir>/.qioqio/profile.toml` (via `$append`)
/// or User `$QIOQIO_HOME/config.toml` (when `scope == SettingScope::User && persist_user_config`).
/// Never relaxes `os_sandbox.rs` `$HOME` blocking.
pub fn persist_allowed_domain(
    qioqio_home: &Path,
    workdir: &Path,
    scope: SettingScope,
    persist_user_config: bool,
    domain: &str,
) -> Result<Option<PathBuf>> {
    let host = extract_target_host(domain)?;
    match scope {
        SettingScope::User => {
            if !persist_user_config {
                return Ok(None);
            }
            let path = update_user_config(qioqio_home, |tbl| append_domain_patch(tbl, &host))?;
            Ok(Some(path))
        }
        SettingScope::Session | SettingScope::Project => {
            ensure_qioqio_git_excluded(workdir);
            let proj_path = workdir.join(".qioqio").join("profile.toml");
            let path = update_toml_file(&proj_path, |tbl| append_domain_patch(tbl, &host))?;
            Ok(Some(path))
        }
    }
}

/// Formats an interception banner for `--ui plain`.
pub fn format_interception_banner_plain(banner: &InterceptionBanner, locale: Locale) -> String {
    let (header_key, opts_key) = match banner.kind {
        InterceptionKind::ScopedNetProxy => (
            TextKey::InterceptionNetHeaderFmt,
            TextKey::InterceptionNetOptions,
        ),
        InterceptionKind::M10Policy => (
            TextKey::InterceptionM10HeaderFmt,
            TextKey::InterceptionM10Options,
        ),
    };
    let header = tr(locale, header_key)
        .replace("{target}", &banner.target)
        .replace("{reason}", &banner.reason);
    let opts = tr(locale, opts_key);
    format!("[interception] {header}\n  {opts}")
}

/// Renders the actionable interception banner above the TUI composer (`bottom_area`).
pub fn render_interception_banner(
    frame: &mut Frame<'_>,
    area: Rect,
    banner: &InterceptionBanner,
    locale: Locale,
) {
    if area.width < 10 || area.height == 0 {
        return;
    }
    let (header_key, opts_key, accent) = match banner.kind {
        InterceptionKind::ScopedNetProxy => (
            TextKey::InterceptionNetHeaderFmt,
            TextKey::InterceptionNetOptions,
            Color::Yellow,
        ),
        InterceptionKind::M10Policy => (
            TextKey::InterceptionM10HeaderFmt,
            TextKey::InterceptionM10Options,
            Color::Red,
        ),
    };
    let header = tr(locale, header_key)
        .replace("{target}", &banner.target)
        .replace("{reason}", &banner.reason);
    let opts = tr(locale, opts_key);

    let line1 = Line::from(vec![
        Span::styled(
            " ! ",
            Style::default().fg(Color::Black).bg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {header}"),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
    ]);
    let sel = banner.selected_idx % 3;
    let labels = match (banner.kind, locale) {
        (InterceptionKind::ScopedNetProxy, Locale::EnUs) => {
            ["[1] Allow once", "[2] Allow session/config", "[3] Keep blocked"]
        }
        (InterceptionKind::ScopedNetProxy, Locale::ZhCn) => {
            ["[1] 单次放行", "[2] 会话/配置加白", "[3] 保持拦截"]
        }
        (InterceptionKind::M10Policy, Locale::EnUs) => {
            ["[1] Open /settings", "[2] Keep blocked", "[3] Dismiss"]
        }
        (InterceptionKind::M10Policy, Locale::ZhCn) => {
            ["[1] 打开 /settings", "[2] 保持阻断", "[3] 关闭提示"]
        }
    };
    let mut opt_spans = vec![Span::raw("   ")];
    for (idx, lbl) in labels.iter().enumerate() {
        if idx > 0 {
            opt_spans.push(Span::raw("  "));
        }
        let st = if idx == sel {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Cyan)
        };
        let txt = if idx == sel {
            format!("▸ {lbl}")
        } else {
            (*lbl).to_owned()
        };
        opt_spans.push(Span::styled(txt, st));
    }
    opt_spans.push(Span::styled(
        "  (◀/▶ + Enter)",
        Style::default().fg(Color::DarkGray),
    ));
    let _ = opts;
    let line2 = Line::from(opt_spans);
    let block = Block::default()
        .border_type(BorderType::Plain)
        .style(Style::default().bg(Color::Black));
    frame.render_widget(Paragraph::new(vec![line1, line2]).block(block), area);
}

/// Handles `[1]` / `[2]` / `[3]` / `Esc` while an interception banner is displayed in TUI mode.
pub fn handle_interception_key_event(
    state: &mut ChatAppState,
    key: KeyEvent,
) -> Option<TuiAction> {
    state.pending_interception.as_ref()?;
    if state.pending_hitl.is_some()
        || state.onboarding.is_some()
        || state.pending_nl_diff.is_some()
        || state.pending_distill.is_some()
        || state.pending_curate.is_some()
        || state.pending_skill_patch.is_some()
        || state.palette.is_some()
    {
        return None;
    }

    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let is_alt = key.modifiers.contains(KeyModifiers::ALT);
    if is_ctrl || is_alt {
        return None;
    }

    if key.code == KeyCode::Esc {
        state.pending_interception = None;
        return Some(TuiAction::Redraw);
    }

    if state.input.is_empty() {
        if matches!(key.code, KeyCode::Left | KeyCode::Up) {
            if let Some(b) = state.pending_interception.as_mut() {
                b.selected_idx = (b.selected_idx + 2) % 3;
            }
            return Some(TuiAction::Redraw);
        }
        if matches!(key.code, KeyCode::Right | KeyCode::Down) {
            if let Some(b) = state.pending_interception.as_mut() {
                b.selected_idx = (b.selected_idx + 1) % 3;
            }
            return Some(TuiAction::Redraw);
        }
        if key.code == KeyCode::Enter
            && let Some(banner) = state.pending_interception.take()
        {
            let choice = match banner.selected_idx % 3 {
                0 => InterceptionChoice::AllowOnce,
                1 => InterceptionChoice::AllowSession,
                _ => InterceptionChoice::KeepBlocked,
            };
            if banner.kind == InterceptionKind::M10Policy && choice == InterceptionChoice::AllowOnce
            {
                state.open_settings_console();
                return Some(TuiAction::Redraw);
            }
            return Some(TuiAction::ResolveInterception { banner, choice });
        }
    }

    if state.input.is_empty()
        && let KeyCode::Char(ch) = key.code
    {
        let choice = match ch {
            '1' => Some(InterceptionChoice::AllowOnce),
            '2' => Some(InterceptionChoice::AllowSession),
            '3' => Some(InterceptionChoice::KeepBlocked),
            _ => None,
        };
        if let Some(choice) = choice
            && let Some(banner) = state.pending_interception.take()
        {
            if banner.kind == InterceptionKind::M10Policy && choice == InterceptionChoice::AllowOnce
            {
                state.open_settings_console();
                return Some(TuiAction::Redraw);
            }
            return Some(TuiAction::ResolveInterception { banner, choice });
        }
    }
    None
}
