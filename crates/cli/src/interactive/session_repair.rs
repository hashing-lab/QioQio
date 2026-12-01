//! Session self-healing (quota-driven turn re-drive) and content-policy repair state.
//!
//! Two independent recovery paths share this module:
//! - **Self-heal**: a turn that failed on LLM quota exhaustion (`is_rate_limit_error` or an
//!   exhausted failover pool) re-drives its pending prompt on a fixed interval, indefinitely,
//!   until it succeeds or the user disables `self_heal`. Before each retry the failed turn's
//!   dangling `UserInput`/`ModelRequest` events are rolled back (conversation only; files are
//!   never touched) so the retried prompt is not duplicated in the resent history.
//! - **Policy repair**: consecutive content-policy / sensitive-word failures ask the user
//!   whether to roll the conversation back to the pre-turn head (files untouched), so the
//!   next message does not resend the rejected content.

use std::time::{Duration, Instant};

use qioqio_core::{CoreError, EventId};
use qioqio_profiles::UserAuxConfig;

use crate::interactive::settings::DEFAULT_SELF_HEAL_INTERVAL_SECS;

/// Consecutive content-policy turn failures before the repair rollback prompt is shown.
pub const POLICY_FAILURE_THRESHOLD: u32 = 2;

/// Returns whether session self-healing is enabled (defaults to `true`).
pub fn self_heal_enabled(aux: &UserAuxConfig) -> bool {
    aux.self_heal.unwrap_or(true)
}

/// Resolves the self-heal retry interval, clamped to at least one second.
pub fn self_heal_interval(aux: &UserAuxConfig) -> Duration {
    Duration::from_secs(
        aux.self_heal_interval_secs
            .unwrap_or(DEFAULT_SELF_HEAL_INTERVAL_SECS)
            .max(1),
    )
}

/// Class of a finished turn's error, driving which recovery path (if any) applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnFailureClass {
    /// HTTP 429 / rate-limit, including failover pools exhausted on quota.
    RateLimit,
    /// Content-policy / sensitive-word / moderation rejection.
    ContentPolicy,
    /// Anything else: no automated recovery.
    Other,
}

/// Classifies a turn error carried in an `anyhow::Error`.
pub fn classify_turn_failure(err: &anyhow::Error) -> TurnFailureClass {
    let Some(core_err) = err.downcast_ref::<CoreError>() else {
        return TurnFailureClass::Other;
    };
    if qioqio_llm::is_content_policy_error(core_err) {
        return TurnFailureClass::ContentPolicy;
    }
    if qioqio_llm::is_rate_limit_error(core_err) {
        return TurnFailureClass::RateLimit;
    }
    // A failover pool whose providers all failed on quota reports exhaustion with the last
    // provider's 429 text embedded; treat it as quota too.
    if matches!(core_err, CoreError::Model(msg) if msg.contains("[transient:exhausted]")) {
        return TurnFailureClass::RateLimit;
    }
    TurnFailureClass::Other
}

/// Pending self-heal retry state armed after a quota-failed turn.
#[derive(Clone, Debug)]
pub struct HealState {
    /// Expanded effective prompt of the failed turn, re-driven verbatim on retry.
    pub prompt: String,
    /// Head to roll the conversation back to before retrying (drops the failed turn's
    /// dangling `UserInput`/`ModelRequest`); `None` when the log was empty pre-turn.
    pub rollback_target: Option<EventId>,
    /// Instant of the next automatic retry.
    pub retry_at: Instant,
    /// Number of retries performed so far (the initial failure is not counted).
    pub attempts: u64,
}

impl HealState {
    pub fn new(prompt: String, rollback_target: Option<EventId>, interval: Duration) -> Self {
        Self {
            prompt,
            rollback_target,
            retry_at: Instant::now() + interval,
            attempts: 0,
        }
    }

    /// Advances to the next retry deadline after a failed retry.
    pub fn rearm(&mut self, interval: Duration) {
        self.retry_at = Instant::now() + interval;
        self.attempts += 1;
    }
}

/// User-facing repair prompt state for consecutive content-policy failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRepair {
    /// Consecutive policy-classified failures observed so far.
    pub failures: u32,
    /// Pre-turn head to roll the conversation back to when the user accepts.
    pub target_event_id: String,
}

/// TUI key handling for the pending repair prompt. `y`/Enter accepts the rollback, `n`/Esc
/// declines. Returns `None` when no prompt is pending so other handlers can run.
pub fn handle_repair_key_event(
    state: &mut crate::interactive::tui_state::ChatAppState,
    key: crossterm::event::KeyEvent,
) -> Option<crate::interactive::tui::TuiAction> {
    state.pending_repair.as_ref()?;
    if state.pending_hitl.is_some()
        || state.onboarding.is_some()
        || state.pending_nl_diff.is_some()
        || state.pending_distill.is_some()
        || state.pending_curate.is_some()
        || state.pending_skill_patch.is_some()
        || state.palette.is_some()
        || state.pending_interception.is_some()
    {
        return None;
    }

    let is_ctrl = key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
    let is_alt = key.modifiers.contains(crossterm::event::KeyModifiers::ALT);
    if is_ctrl || is_alt {
        return None;
    }

    match key.code {
        crossterm::event::KeyCode::Char('y') | crossterm::event::KeyCode::Char('Y')
        | crossterm::event::KeyCode::Enter => {
            state.pending_repair = None;
            Some(crate::interactive::tui::TuiAction::ResolveRepair { accept: true })
        }
        crossterm::event::KeyCode::Char('n') | crossterm::event::KeyCode::Char('N')
        | crossterm::event::KeyCode::Esc => {
            state.pending_repair = None;
            Some(crate::interactive::tui::TuiAction::ResolveRepair { accept: false })
        }
        _ => Some(crate::interactive::tui::TuiAction::Redraw),
    }
}

/// Renders the repair prompt as a two-line banner above the composer (interception style).
pub fn render_repair_banner(
    frame: &mut ratatui::Frame<'_>,
    area: ratatui::layout::Rect,
    repair: &PendingRepair,
    locale: crate::i18n::Locale,
) {
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::Paragraph;

    if area.width < 10 || area.height == 0 {
        return;
    }
    let accent = Color::Yellow;
    let header = crate::i18n::tr(locale, crate::i18n::TextKey::RepairPromptFmt)
        .replace("{n}", &repair.failures.to_string());
    let hint = crate::i18n::tr(locale, crate::i18n::TextKey::RepairHint);

    let line1 = Line::from(vec![
        Span::styled(
            " ! ",
            Style::default()
                .fg(Color::Black)
                .bg(accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {header}"),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
    ]);
    let line2 = Line::from(Span::styled(
        format!("   {hint}"),
        Style::default().fg(Color::DarkGray),
    ));
    frame.render_widget(Paragraph::new(vec![line1, line2]), area);
}
