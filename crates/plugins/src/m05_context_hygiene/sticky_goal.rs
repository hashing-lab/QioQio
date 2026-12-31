//! Sticky top-level goal pinning for L2 compaction (anti goal-drift, v0.7.0).
//!
//! The session's initial top-level goal (first `UserInput`) or an explicit `/goal <text>`
//! update is re-asserted verbatim at the head of every compaction summary, above the
//! pinned constraints, so a long-running session never forgets its acceptance criteria.
//!
//! Transport is deliberately handle-free: `/goal` pins a `[STICKY_GOAL] …` constraint on
//! the session and appends a `sticky_goal` audit event; M05 resolves the active goal in
//! `pre_compact` with the precedence *pinned → audit event → prior summary → first prompt*.

use qioqio_core::{ChatMessage, CompactContext, EventEnvelope, EventPayload, PluginContext, Role};

/// Line tag carrying the sticky goal inside pinned constraints and summaries.
pub const STICKY_GOAL_TAG: &str = "[STICKY_GOAL]";
/// `HookDecision.decision` value used by `/goal` audit events.
pub const STICKY_GOAL_AUDIT_DECISION: &str = "sticky_goal";
/// Legacy advisory constant kept for public API compatibility.
/// `normalize_goal_text` preserves the full untruncated mission goal verbatim.
pub const STICKY_GOAL_MAX_CHARS: usize = 1_200;
/// Marker prefix of the system message produced by a previous compaction.
const SUMMARY_PREFIX: &str = "Compaction summary:";

/// Collapses whitespace (including newlines) onto one clean line without truncating the goal,
/// so every explicit mission entity and constraint survives compaction verbatim.
pub fn normalize_goal_text(raw: &str) -> String {
    let compact: Vec<&str> = raw.split_whitespace().collect();
    compact.join(" ")
}

/// Pinned-constraint line for an explicit `/goal` update.
pub fn sticky_goal_line(goal: &str) -> String {
    format!("{STICKY_GOAL_TAG} {}", normalize_goal_text(goal))
}

/// Goal text carried by a `[STICKY_GOAL] …` line (`None` for any other line).
pub fn parse_sticky_goal_line(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix(STICKY_GOAL_TAG)
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
}

/// Latest explicit `/goal` value among pinned constraints; later lines supersede earlier ones.
pub fn latest_pinned_sticky_goal(pinned: &[String]) -> Option<String> {
    pinned
        .iter()
        .filter_map(|line| parse_sticky_goal_line(line))
        .next_back()
        .map(str::to_owned)
}

/// Earlier `[STICKY_GOAL]` values that `active` supersedes (newest first, deduplicated).
pub fn superseded_sticky_goals(pinned: &[String], active: Option<&str>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for goal in pinned.iter().rev().filter_map(|line| parse_sticky_goal_line(line)) {
        if Some(goal) != active && !unique.iter().any(|g| g == goal) {
            unique.push(goal.to_owned());
        }
    }
    unique
}

/// Goal recorded by the most recent explicit `/goal` audit event in `lineage`.
pub fn latest_sticky_goal_audit(lineage: &[EventEnvelope]) -> Option<String> {
    lineage.iter().rev().find_map(|ev| match &ev.payload {
        EventPayload::HookDecision { decision, reason, .. }
            if decision == STICKY_GOAL_AUDIT_DECISION =>
        {
            reason.as_deref().map(normalize_goal_text).filter(|g| !g.is_empty())
        }
        _ => None,
    })
}

/// The session's initial top-level goal: the first `UserInput` event of the lineage.
pub fn initial_user_goal(lineage: &[EventEnvelope]) -> Option<String> {
    lineage.iter().find_map(|ev| match &ev.payload {
        EventPayload::UserInput { content, .. } => {
            Some(normalize_goal_text(content)).filter(|g| !g.is_empty())
        }
        _ => None,
    })
}

/// Goal embedded in an existing compaction summary (survives plugin rebuilds and resume).
pub fn sticky_goal_from_summary(summary: &str) -> Option<String> {
    summary
        .lines()
        .find_map(|line| parse_sticky_goal_line(line))
        .map(str::to_owned)
}

/// Current sticky goal for display (`/goal` without arguments): explicit pins first, then
/// the audit trail, then the session's first prompt.
pub fn current_sticky_goal(pinned: &[String], lineage: &[EventEnvelope]) -> Option<String> {
    latest_pinned_sticky_goal(pinned)
        .or_else(|| latest_sticky_goal_audit(lineage))
        .or_else(|| initial_user_goal(lineage))
}

use super::GoalAnchorMode;

/// Resolves the active sticky goal for a compaction under the configured [`GoalAnchorMode`].
///
/// - [`GoalAnchorMode::ExplicitOnly`]: honors explicit `/goal` pins, `/goal` audit events, and
///   any `[STICKY_GOAL]` line already present in a prior compaction summary, but NEVER promotes
///   an ordinary Turn 1 prompt into an immutable global mission.
/// - [`GoalAnchorMode::StickyFirstPrompt`]: additionally falls back to the session's initial
///   `UserInput` so single-mission marathon / benchmark runs never drift off objective.
pub(crate) async fn resolve_sticky_goal_with_mode(
    ctx: &PluginContext,
    compact: &CompactContext,
    mode: GoalAnchorMode,
) -> Option<String> {
    if let Some(goal) = latest_pinned_sticky_goal(&compact.pinned_constraints) {
        return Some(goal);
    }
    let lineage_opt = match ctx.event_log.head().await {
        Ok(Some(head)) => ctx.event_log.lineage(&head).await.ok(),
        _ => None,
    };
    if let Some(ref lineage) = lineage_opt
        && let Some(audit_goal) = latest_sticky_goal_audit(lineage)
    {
        return Some(audit_goal);
    }
    if let Some(goal) = compact.messages.iter().find_map(|m| {
        (m.role == Role::System && m.content.starts_with(SUMMARY_PREFIX))
            .then(|| sticky_goal_from_summary(&m.content))
            .flatten()
    }) {
        return Some(goal);
    }
    if mode == GoalAnchorMode::ExplicitOnly {
        return None;
    }
    if let Some(ref lineage) = lineage_opt
        && let Some(first_goal) = initial_user_goal(lineage)
    {
        return Some(first_goal);
    }
    compact
        .messages
        .iter()
        .find(|m| m.role == Role::User && m.plugin_context_source().is_none())
        .map(|m| normalize_goal_text(&m.content))
        .filter(|g| !g.is_empty())
}

/// Resolves the active sticky goal using legacy [`GoalAnchorMode::StickyFirstPrompt`] fallback.
#[allow(dead_code)]
pub(crate) async fn resolve_sticky_goal(
    ctx: &PluginContext,
    compact: &CompactContext,
) -> Option<String> {
    resolve_sticky_goal_with_mode(ctx, compact, GoalAnchorMode::StickyFirstPrompt).await
}

/// Summary header: the sticky goal (and what it supersedes) above the pinned constraints.
/// `[STICKY_GOAL]` lines are lifted out of the constraint list so the active goal appears
/// exactly once and stale goals can never be mistaken for the live one.
pub fn render_sticky_header(goal: Option<&str>, pinned: &[String]) -> String {
    let mut out = String::new();
    if let Some(goal) = goal {
        out.push_str(&sticky_goal_line(goal));
        let superseded = superseded_sticky_goals(pinned, Some(goal));
        if !superseded.is_empty() {
            out.push_str(" (active; supersedes earlier /goal: ");
            out.push_str(&superseded.join(" | "));
            out.push(')');
        }
        out.push('\n');
    }
    out.push_str("[Pinned Constraints]\n");
    let constraints: Vec<&String> = pinned
        .iter()
        .filter(|line| parse_sticky_goal_line(line).is_none())
        .collect();
    if constraints.is_empty() {
        out.push_str("(none)\n");
    } else {
        for line in constraints {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// True when `msg` is a compaction-summary system message (used by tests and callers that
/// need to locate the previous summary inside a message list).
pub fn is_summary_message(msg: &ChatMessage) -> bool {
    msg.role == Role::System && msg.content.starts_with(SUMMARY_PREFIX)
}
