use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use crossterm::event::{KeyCode, KeyEvent};
use qioqio_core::{ChatMessage, EventEnvelope, EventPayload, LlmProvider, LlmRequest, ReasoningEffort};
use qioqio_plugins::m02_progressive_skills::{SkillFrontmatter, parse_skill_md};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_state::ChatAppState;
use crate::policy::SecretRedactor;

/// Pending `/distill` skill preview awaiting explicit host-side user confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDistillSkill {
    pub skill_name: String,
    pub target_path: PathBuf,
    pub already_exists: bool,
    pub markdown: String,
}

/// Extracted verified error-recovery trace from `events.jsonl` active lineage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryTrace {
    pub turn_index: usize,
    pub prompt: String,
    pub failed_steps: Vec<String>,
    pub recovery_steps: Vec<String>,
    pub verification_steps: Vec<String>,
    pub final_summary: String,
    pub tools_involved: Vec<String>,
    /// Tool errors + failed verifications + retry decisions inside the turn.
    pub failed_attempts: usize,
    /// Skills successfully activated with `skill_load` during the turn (in order, deduped).
    pub activated_skills: Vec<String>,
}

/// Strictly validates `<skill-name>` as a single safe directory segment `[A-Za-z0-9_-]+`
/// (rejecting `.`, `..`, `/`, `\`, leading `-`/`.`, whitespace, and control chars).
pub fn validate_skill_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with(['.', '-'])
        || trimmed.contains(['/', '\\'])
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!(
            "invalid skill name '{raw}': must be a single segment matching [A-Za-z0-9_-]+ (no '.', '..', '/', or '\\')"
        );
    }
    Ok(trimmed.to_owned())
}

fn compact_snippet(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(max_chars).collect();
    if compact.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn format_args_preview(args: &serde_json::Value) -> String {
    if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
        return compact_snippet(cmd, 120);
    }
    for key in ["path", "file_path", "target_file", "pattern", "query"] {
        if let Some(p) = args.get(key).and_then(|v| v.as_str()) {
            return format!("{key}={}", compact_snippet(p, 100));
        }
    }
    compact_snippet(&args.to_string(), 120)
}

/// Extracts the latest turn from `lineage` that hit a tool error or `M07` retry/failure
/// and subsequently completed cleanly without trailing failed verification.
pub fn extract_latest_verified_recovery(
    lineage: &[EventEnvelope],
    live_verified: Option<bool>,
) -> Option<RecoveryTrace> {
    let mut turns: Vec<(String, Vec<&EventEnvelope>)> = Vec::new();
    for ev in lineage {
        if let EventPayload::UserInput { content, .. } = &ev.payload {
            turns.push((content.clone(), Vec::new()));
        } else if let Some((_, events)) = turns.last_mut() {
            events.push(ev);
        }
    }
    let total_turns = turns.len();
    for (idx, (prompt, events)) in turns.into_iter().enumerate().rev() {
        let is_latest = idx + 1 == total_turns;
        if is_latest && live_verified == Some(false) {
            continue;
        }
        if let Some(trace) = analyze_turn_recovery(idx + 1, prompt, &events) {
            return Some(trace);
        }
    }
    None
}

fn analyze_turn_recovery(
    turn_index: usize,
    prompt: String,
    events: &[&EventEnvelope],
) -> Option<RecoveryTrace> {
    let mut last_failure_pos: Option<usize> = None;
    let mut last_verif_passed: Option<bool> = None;
    let mut failed_attempts = 0usize;
    let mut call_args: BTreeMap<String, String> = BTreeMap::new();
    let mut skill_load_calls: Vec<(String, String)> = Vec::new();
    let mut activated_skills: Vec<String> = Vec::new();

    for (pos, ev) in events.iter().enumerate() {
        match &ev.payload {
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                call_args.insert(call_id.as_str().to_owned(), format_args_preview(arguments));
                if tool_name == "skill_load"
                    && let Some(name) = arguments.get("name").and_then(|v| v.as_str())
                    && !skill_load_calls.iter().any(|(cid, _)| cid == call_id.as_str())
                {
                    skill_load_calls.push((call_id.as_str().to_owned(), name.to_owned()));
                }
            }
            EventPayload::ToolResult {
                call_id, output, ..
            } if output.is_error => {
                last_failure_pos = Some(pos);
                failed_attempts += 1;
            }
            EventPayload::ToolResult { call_id, .. } => {
                // Only successful loads activate a skill; a failed load leaves no trace.
                if let Some((_, name)) = skill_load_calls
                    .iter()
                    .find(|(cid, _)| cid == call_id.as_str())
                    && !activated_skills.contains(name)
                {
                    activated_skills.push(name.clone());
                }
            }
            EventPayload::VerificationResult { passed, .. } => {
                last_verif_passed = Some(*passed);
                if !*passed {
                    last_failure_pos = Some(pos);
                    failed_attempts += 1;
                }
            }
            EventPayload::HookDecision { decision, .. }
                if decision.eq_ignore_ascii_case("retry") =>
            {
                last_failure_pos = Some(pos);
                failed_attempts += 1;
            }
            _ => {}
        }
    }

    let fail_pos = last_failure_pos?;
    if last_verif_passed == Some(false) {
        return None;
    }

    let has_post_failure_success = events.iter().skip(fail_pos + 1).any(|ev| {
        matches!(
            &ev.payload,
            EventPayload::ToolResult { output, .. } if !output.is_error
        ) || matches!(
            &ev.payload,
            EventPayload::VerificationResult { passed: true, .. }
        )
    });
    if !has_post_failure_success {
        return None;
    }

    let mut failed_steps = Vec::new();
    let mut recovery_steps = Vec::new();
    let mut verification_steps = Vec::new();
    let mut final_summary = String::new();
    let mut tools = BTreeSet::new();

    for (pos, ev) in events.iter().enumerate() {
        match &ev.payload {
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                tools.insert(tool_name.clone());
                let arg_hint = call_args
                    .get(call_id.as_str())
                    .map(|a| format!(" ({a})"))
                    .unwrap_or_default();
                let snippet = compact_snippet(&output.content, 180);
                if output.is_error {
                    failed_steps.push(format!("{tool_name}{arg_hint} failed: {snippet}"));
                } else if pos > fail_pos {
                    recovery_steps.push(format!("{tool_name}{arg_hint} succeeded: {snippet}"));
                }
            }
            EventPayload::HookDecision {
                plugin_id,
                decision,
                reason,
                ..
            } if decision.eq_ignore_ascii_case("retry") => {
                let r = compact_snippet(reason.as_deref().unwrap_or("verification retry"), 180);
                failed_steps.push(format!("{plugin_id} requested retry: {r}"));
            }
            EventPayload::VerificationResult {
                verifier,
                passed,
                summary,
                ..
            } => {
                let s = compact_snippet(summary, 180);
                if *passed {
                    verification_steps.push(format!("{verifier} passed: {s}"));
                } else {
                    failed_steps.push(format!("{verifier} failed: {s}"));
                }
            }
            EventPayload::ModelResponse {
                content,
                tool_calls,
                ..
            } if tool_calls.is_empty() && !content.trim().is_empty() => {
                final_summary = compact_snippet(content, 240);
            }
            _ => {}
        }
    }

    if recovery_steps.is_empty() && !verification_steps.is_empty() {
        recovery_steps = verification_steps.clone();
    }
    if verification_steps.is_empty() {
        verification_steps.push("Turn completed with verified status (no trailing failed checks).".to_owned());
    }

    Some(RecoveryTrace {
        turn_index,
        prompt: compact_snippet(&prompt, 200),
        failed_steps,
        recovery_steps,
        verification_steps,
        final_summary,
        tools_involved: tools.into_iter().collect(),
        failed_attempts,
        activated_skills,
    })
}

/// Generates a deterministic safe skill directory slug when `/distill` omits `<skill-name>`.
pub fn default_skill_name(trace: &RecoveryTrace) -> String {
    let mut tokens: Vec<String> = Vec::new();
    for raw_tok in trace.prompt.split(|c: char| !c.is_ascii_alphanumeric()) {
        let low = raw_tok.to_ascii_lowercase();
        if low.len() >= 2 && !matches!(low.as_str(), "the" | "and" | "for" | "with" | "this" | "that") {
            tokens.push(low);
            if tokens.len() >= 3 {
                break;
            }
        }
    }
    if tokens.is_empty() {
        for tool in trace.tools_involved.iter().take(2) {
            let clean: String = tool
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                .collect();
            if !clean.trim_matches('-').is_empty() {
                tokens.push(clean.trim_matches('-').to_owned());
            }
        }
    }
    let candidate = if tokens.is_empty() {
        format!("recovered-turn-{}", trace.turn_index)
    } else {
        format!("fix-{}-t{}", tokens.join("-"), trace.turn_index)
    };
    let trimmed: String = candidate
        .chars()
        .take(48)
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    validate_skill_name(&trimmed).unwrap_or_else(|_| "recovered-workflow".to_owned())
}

/// Builds a 4-section `SKILL.md` (`When to Use`, `Procedure`, `Pitfalls`, `Verification`)
/// with valid `SkillFrontmatter` and `SecretRedactor` sanitization.
pub fn build_distilled_skill_md(
    skill_name: &str,
    trace: &RecoveryTrace,
    redactor: &SecretRedactor,
) -> Result<String> {
    let valid_name = validate_skill_name(skill_name)?;
    let prompt_clean = redactor.redact_str(&trace.prompt);
    let desc = compact_snippet(
        &format!("Verified recovery workflow for: {prompt_clean}"),
        140,
    );

    let mut tags = vec!["distilled".to_owned(), "recovery".to_owned()];
    for t in &trace.tools_involved {
        let clean = redactor.redact_str(t);
        if !tags.contains(&clean) {
            tags.push(clean);
        }
    }
    let triggers = if trace.tools_involved.is_empty() {
        vec!["recovery".to_owned(), "troubleshooting".to_owned()]
    } else {
        trace
            .tools_involved
            .iter()
            .map(|t| redactor.redact_str(t))
            .collect()
    };

    let fm = SkillFrontmatter {
        name: valid_name.clone(),
        description: desc,
        tags,
        triggers,
        appendices: BTreeMap::new(),
        pinned: false,
    };
    let yaml_raw = yaml_serde::to_string(&fm)?;
    let yaml_clean = yaml_raw
        .trim()
        .strip_prefix("---")
        .unwrap_or(yaml_raw.trim())
        .trim();

    let mut body = String::new();
    let _ = writeln!(body, "# {valid_name}\n");
    let _ = writeln!(body, "## When to Use\n");
    let _ = writeln!(
        body,
        "- Apply when encountering failures similar to turn {}: {prompt_clean}",
        trace.turn_index
    );
    if !trace.tools_involved.is_empty() {
        let _ = writeln!(body, "- Tools involved: `{}`", trace.tools_involved.join("`, `"));
    }

    let _ = writeln!(body, "\n## Procedure\n");
    if trace.recovery_steps.is_empty() {
        let _ = writeln!(body, "1. Follow the verified remediation steps and re-check state.");
    } else {
        for (i, step) in trace.recovery_steps.iter().enumerate() {
            let _ = writeln!(body, "{}. {}", i + 1, redactor.redact_str(step));
        }
    }
    if !trace.final_summary.is_empty() {
        let _ = writeln!(
            body,
            "\nFinal outcome summary: {}",
            redactor.redact_str(&trace.final_summary)
        );
    }

    let _ = writeln!(body, "\n## Pitfalls\n");
    if trace.failed_steps.is_empty() {
        let _ = writeln!(body, "- Avoid repeating unverified commands before checking preconditions.");
    } else {
        for fail in &trace.failed_steps {
            let _ = writeln!(body, "- {}", redactor.redact_str(fail));
        }
    }

    let _ = writeln!(body, "\n## Verification\n");
    for v in &trace.verification_steps {
        let _ = writeln!(body, "- {}", redactor.redact_str(v));
    }

    let full = redactor.redact_str(&format!("---\n{yaml_clean}\n---\n\n{body}"));
    let _ = parse_skill_md(&full)
        .map_err(|e| anyhow!("distilled SKILL.md failed M02 frontmatter check: {e}"))?;
    Ok(full)
}

/// Optional live LLM polish when an active non-mock LLM is configured; always redacts inputs
/// and outputs and falls back to `draft_md` if structure or frontmatter validation fails.
pub async fn maybe_polish_skill_md_with_llm(
    llm: &Arc<dyn LlmProvider>,
    model: &str,
    skill_name: &str,
    draft_md: &str,
    redactor: &SecretRedactor,
) -> String {
    let safe_draft = redactor.redact_str(draft_md);
    let req = LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "Refine the provided SKILL.md for clarity and conciseness. Keep the YAML frontmatter (including exact name) and the exact four headings: '## When to Use', '## Procedure', '## Pitfalls', '## Verification'. Output ONLY valid Markdown.".to_owned(),
        messages: vec![ChatMessage::user(safe_draft)],
        tools: Vec::new(),
        visible_tool_mask: None,
        temperature: Some(0.1),
        max_tokens: Some(1024),
        reasoning_effort: Some(ReasoningEffort::Low),
        cache_hint: None,
        timeout_ms: Some(15_000),
    };
    let Ok(resp) = llm.complete(req).await else {
        return draft_md.to_owned();
    };
    let polished = redactor.redact_str(resp.content.trim());
    let has_all_sections = ["## When to Use", "## Procedure", "## Pitfalls", "## Verification"]
        .iter()
        .all(|h| polished.contains(h));
    if !has_all_sections {
        return draft_md.to_owned();
    }
    match parse_skill_md(&polished) {
        Ok((fm, _)) if fm.name == skill_name => polished,
        _ => draft_md.to_owned(),
    }
}

/// Computes `<workdir>/.agents/skills/<skill-name>/SKILL.md` and whether it already exists.
pub fn resolve_distill_target_path(workdir: &Path, skill_name: &str) -> Result<(PathBuf, bool)> {
    let valid = validate_skill_name(skill_name)?;
    let target = workdir
        .join(".agents")
        .join("skills")
        .join(valid)
        .join("SKILL.md");
    let exists = target.exists();
    Ok((target, exists))
}

/// Host-only atomic write to `<workdir>/.agents/skills/<skill-name>/SKILL.md` with
/// canonicalized parent containment check against symlink/traversal escapes.
pub fn write_distilled_skill(workdir: &Path, pending: &PendingDistillSkill) -> Result<PathBuf> {
    let valid = validate_skill_name(&pending.skill_name)?;
    let (fm, _) = parse_skill_md(&pending.markdown)
        .map_err(|e| anyhow!("invalid SKILL.md payload: {e}"))?;
    if fm.name != valid {
        bail!("distilled SKILL.md name '{}' does not match '{valid}'", fm.name);
    }

    let skills_root = workdir.join(".agents").join("skills");
    std::fs::create_dir_all(&skills_root)
        .with_context(|| format!("failed to create '{}'", skills_root.display()))?;
    let canon_root = std::fs::canonicalize(&skills_root)?;
    let skill_dir = canon_root.join(&valid);
    if skill_dir.exists() {
        let meta = std::fs::symlink_metadata(&skill_dir)?;
        if meta.file_type().is_symlink() {
            bail!("refusing to write through symlink '{}'", skill_dir.display());
        }
    } else {
        std::fs::create_dir_all(&skill_dir)?;
    }
    let canon_dir = std::fs::canonicalize(&skill_dir)?;
    if !canon_dir.starts_with(&canon_root) {
        bail!("distill target escapes skills root '{}'", canon_root.display());
    }

    let target = canon_dir.join("SKILL.md");
    if target.exists() && std::fs::symlink_metadata(&target)?.file_type().is_symlink() {
        bail!("refusing to overwrite symlink '{}'", target.display());
    }
    let tmp = canon_dir.join("SKILL.md.tmp");
    std::fs::write(&tmp, pending.markdown.as_bytes())?;
    std::fs::rename(&tmp, &target)?;
    Ok(target)
}

/// Formats `/distill` preview for `--ui plain`.
pub fn format_distill_preview_plain(pending: &PendingDistillSkill, locale: Locale) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "=== {} ({}) ===",
        tr(locale, TextKey::DistillPreviewTitle),
        pending.target_path.display()
    );
    if pending.already_exists {
        let warn = tr(locale, TextKey::DistillOverwriteWarnFmt)
            .replace("{path}", &pending.target_path.display().to_string());
        let _ = writeln!(out, "{warn}");
    }
    let _ = writeln!(out, "{}", pending.markdown.trim_end());
    out.trim_end().to_owned()
}

/// Renders the `/distill` confirmation preview modal in `--ui tui`.
pub fn render_distill_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &ChatAppState,
    pending: &PendingDistillSkill,
) {
    if area.width < 20 || area.height < 8 {
        return;
    }
    let locale = state.locale;
    let w = ((u32::from(area.width) * 86) / 100)
        .max(44)
        .min(u32::from(area.width.saturating_sub(2).max(1)));
    let modal_w = u16::try_from(w).unwrap_or(area.width);
    let modal_h = area.height.saturating_sub(4).clamp(10, 24);
    let x = area.x.saturating_add(area.width.saturating_sub(modal_w) / 2);
    let y = area.y.saturating_add(area.height.saturating_sub(modal_h) / 2);
    let rect = Rect::new(x, y, modal_w, modal_h);

    frame.render_widget(Clear, rect);
    let mut lines: Vec<Line<'static>> = vec![Line::from(Span::styled(
        format!("Target: {}", pending.target_path.display()),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ))];
    if pending.already_exists {
        lines.push(Line::from(Span::styled(
            tr(locale, TextKey::DistillOverwriteWarnFmt)
                .replace("{path}", &pending.target_path.display().to_string()),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::default());
    let max_body = usize::from(modal_h.saturating_sub(6));
    for line in pending.markdown.lines().take(max_body) {
        lines.push(Line::from(line.to_owned()));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        tr(locale, TextKey::DistillModalFooter),
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )));

    let block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Green))
        .title(format!(" {} ", tr(locale, TextKey::DistillPreviewTitle)));
    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: false }),
        rect,
    );
}

/// Handles `Enter`/`y` confirm and `Esc`/`n` cancel on the TUI `/distill` modal.
pub fn handle_distill_key(state: &mut ChatAppState, key: KeyEvent) -> TuiAction {
    let Some(pending) = state.pending_distill.take() else {
        return TuiAction::None;
    };
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            TuiAction::ConfirmDistill(pending)
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            state.push_system_notice(tr(state.locale, TextKey::DistillCancelled));
            TuiAction::Redraw
        }
        _ => {
            state.pending_distill = Some(pending);
            TuiAction::None
        }
    }
}
