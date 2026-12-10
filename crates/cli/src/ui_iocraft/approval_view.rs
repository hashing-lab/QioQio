//! Inline tiered HITL approval card (`Standard` / `HighRisk` 2-stage confirm),
//! plus inline `AskUser` and `ConfirmPrompt` cards rendered in place of the
//! composer when an operator decision is required.

use iocraft::prelude::*;

use crate::ui_core::{
    ApprovalDecision, ApprovalPrompt, ApprovalTier, AskUserPrompt, ConfirmKind, ConfirmPrompt,
    wrap_visual_lines,
};
use crate::ui_iocraft::theme::{
    ACCENT_CODE, ACCENT_PRIMARY, COLOR_DIM, COLOR_ERROR, COLOR_MUTED, COLOR_SUCCESS, COLOR_TEXT,
    COLOR_WARN, HIGH_RISK_BG, LEFT_ACCENT_BAR, hairline, sanitize_terminal_text,
};

/// Selectable choices in Stage 1 of an approval card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalChoice {
    AllowOnce,
    AllowSession,
    Deny,
}

impl ApprovalChoice {
    fn to_decision(self) -> ApprovalDecision {
        match self {
            Self::AllowOnce => ApprovalDecision::AllowOnce,
            Self::AllowSession => ApprovalDecision::AllowSession,
            Self::Deny => ApprovalDecision::Deny,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::AllowOnce => Self::AllowSession,
            Self::AllowSession => Self::Deny,
            Self::Deny => Self::AllowOnce,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::AllowOnce => Self::Deny,
            Self::AllowSession => Self::AllowOnce,
            Self::Deny => Self::AllowSession,
        }
    }
}

/// Two-stage focus state machine for tiered HITL approvals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalStage {
    /// Stage 1: choosing among AllowOnce / AllowSession / Deny.
    Initial { focused: ApprovalChoice },
    /// Stage 2 (HighRisk only): explicit second confirmation before allowing.
    /// `confirm_focused == false` means `[Cancel]` is focused (safe default).
    HighRiskConfirm {
        pending: ApprovalDecision,
        confirm_focused: bool,
    },
}

/// Interactive state for an active [`ApprovalPrompt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalCardState {
    pub prompt: ApprovalPrompt,
    pub stage: ApprovalStage,
}

impl ApprovalCardState {
    /// Initializes focus according to risk tier:
    /// - `Standard`: default focus on `[Allow once]` (1x Enter approves).
    /// - `HighRisk`: default focus on `[Deny]` (blind Enter/Esc safely denies).
    pub fn new(prompt: ApprovalPrompt) -> Self {
        let focused = match prompt.tier {
            ApprovalTier::Standard => ApprovalChoice::AllowOnce,
            ApprovalTier::HighRisk => ApprovalChoice::Deny,
        };
        Self {
            prompt,
            stage: ApprovalStage::Initial { focused },
        }
    }

    /// Processes a terminal key event. Returns `Some(ApprovalDecision)` when
    /// the operator commits a final decision, or `None` when focus/stage changed.
    pub fn handle_key(&mut self, key: &KeyEvent) -> Option<ApprovalDecision> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            return Some(ApprovalDecision::Deny);
        }

        match &mut self.stage {
            ApprovalStage::Initial { focused } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    Some(ApprovalDecision::Deny)
                }
                KeyCode::Right | KeyCode::Tab | KeyCode::Char('l') => {
                    *focused = focused.next();
                    None
                }
                KeyCode::Left | KeyCode::BackTab | KeyCode::Char('h') => {
                    *focused = focused.prev();
                    None
                }
                KeyCode::Char('1') => {
                    *focused = ApprovalChoice::AllowOnce;
                    None
                }
                KeyCode::Char('2') => {
                    *focused = ApprovalChoice::AllowSession;
                    None
                }
                KeyCode::Char('3') => {
                    *focused = ApprovalChoice::Deny;
                    None
                }
                KeyCode::Char('y') => self.commit_initial_choice(ApprovalChoice::AllowOnce),
                KeyCode::Char('a') => self.commit_initial_choice(ApprovalChoice::AllowSession),
                KeyCode::Enter => {
                    let chosen = *focused;
                    self.commit_initial_choice(chosen)
                }
                _ => None,
            },
            ApprovalStage::HighRiskConfirm {
                pending,
                confirm_focused,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    Some(ApprovalDecision::Deny)
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    *confirm_focused = !*confirm_focused;
                    None
                }
                // Explicit capital 'Y' confirms high-risk allow in Stage 2.
                KeyCode::Char('Y') => Some(*pending),
                KeyCode::Enter => {
                    if *confirm_focused {
                        Some(*pending)
                    } else {
                        Some(ApprovalDecision::Deny)
                    }
                }
                _ => None,
            },
        }
    }

    fn commit_initial_choice(&mut self, choice: ApprovalChoice) -> Option<ApprovalDecision> {
        let decision = choice.to_decision();
        if self.prompt.tier == ApprovalTier::HighRisk && decision != ApprovalDecision::Deny {
            // Mandatory Stage 2 second confirmation with `[Cancel]` focused by default.
            self.stage = ApprovalStage::HighRiskConfirm {
                pending: decision,
                confirm_focused: false,
            };
            return None;
        }
        Some(decision)
    }
}

fn wrap_capped(text: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    let mut lines = wrap_visual_lines(text, max_cols.max(8));
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            let mut chars: Vec<char> = last.chars().collect();
            if chars.len() > 1 {
                chars.pop();
            }
            *last = format!("{}…", chars.into_iter().collect::<String>());
        }
    }
    lines
}

fn render_accent_labeled_rows(
    bar_color: Color,
    label: &str,
    value: &str,
    value_color: Color,
    value_bold: bool,
    width: usize,
    max_lines: usize,
) -> Vec<AnyElement<'static>> {
    let body_w = width.saturating_sub(2).max(12);
    let combined = format!("{label}{value}");
    let lines = wrap_capped(&combined, body_w, max_lines);
    lines
        .into_iter()
        .enumerate()
        .map(|(idx, line)| {
            let mut spans = vec![MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(bar_color)];
            if idx == 0 && let Some(rest) = line.strip_prefix(label) {
                spans.push(MixedTextContent::new(label).color(COLOR_MUTED));
                let seg = MixedTextContent::new(rest.to_owned()).color(value_color);
                spans.push(if value_bold { seg.weight(Weight::Bold) } else { seg });
            } else {
                let seg = MixedTextContent::new(line).color(value_color);
                spans.push(if value_bold { seg.weight(Weight::Bold) } else { seg });
            }
            element! {
                View(width: width as u32) {
                    MixedText(contents: spans, wrap: TextWrap::NoWrap)
                }
            }
            .into_any()
        })
        .collect()
}

/// Renders an inline tiered HITL approval card.
/// Every row uses pre-wrapped `TextWrap::NoWrap` and strict line caps so `taffy`
/// `MinContent` layout passes can never explode vertical height or trigger
/// `iocraft` scrollback purge.
pub fn render_approval_card(state: &ApprovalCardState, width: usize) -> AnyElement<'static> {
    let w = width.max(20);
    let rule = hairline(w);
    let target = sanitize_terminal_text(&state.prompt.target);
    let reason = sanitize_terminal_text(&state.prompt.reason);
    let tool = sanitize_terminal_text(&state.prompt.tool_name);
    let is_high = state.prompt.tier == ApprovalTier::HighRisk;
    let bar_color = if is_high { COLOR_ERROR } else { COLOR_WARN };

    let header_el: AnyElement<'static> = if is_high {
        let title = wrap_capped(
            &format!("⚠ HIGH-RISK OPERATION · Approval Required · {tool}"),
            w.saturating_sub(2).max(12),
            1,
        )
        .pop()
        .unwrap_or_default();
        element! {
            View(background_color: HIGH_RISK_BG, padding_left: 1, padding_right: 1, width: w as u32) {
                Text(
                    content: title,
                    color: Color::White,
                    weight: Weight::Bold,
                    wrap: TextWrap::NoWrap,
                )
            }
        }
        .into_any()
    } else {
        let title = wrap_capped(
            &format!("Approval Required · {tool}"),
            w.saturating_sub(2).max(12),
            1,
        )
        .pop()
        .unwrap_or_default();
        element! {
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(bar_color),
                        MixedTextContent::new(title).color(COLOR_WARN).weight(Weight::Bold),
                    ],
                )
            }
        }
        .into_any()
    };

    let options_rows: Vec<AnyElement<'static>> = match state.stage {
        ApprovalStage::Initial { focused } => {
            let pill = |label: &str, active: bool, active_color: Color| {
                let mut seg = MixedTextContent::new(format!(" [{label}] "));
                if active {
                    seg = seg.color(active_color).weight(Weight::Bold).invert();
                } else {
                    seg = seg.color(COLOR_MUTED);
                }
                seg
            };
            let spans = vec![
                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(bar_color),
                pill("1 Allow once", focused == ApprovalChoice::AllowOnce, COLOR_SUCCESS),
                MixedTextContent::new("  "),
                pill(
                    "2 Allow for session",
                    focused == ApprovalChoice::AllowSession,
                    ACCENT_CODE,
                ),
                MixedTextContent::new("  "),
                pill("3 Deny", focused == ApprovalChoice::Deny, COLOR_ERROR),
            ];
            let hint = if is_high {
                "  ←/→ select · Enter confirms (default: Deny) · Esc deny"
            } else {
                "  ←/→ select · Enter confirms (default: Allow once) · Esc deny"
            };
            vec![
                element! {
                    View(width: w as u32) {
                        MixedText(contents: spans, wrap: TextWrap::NoWrap)
                    }
                }
                .into_any(),
                element! {
                    View(width: w as u32) {
                        Text(content: hint, color: COLOR_DIM, wrap: TextWrap::NoWrap)
                    }
                }
                .into_any(),
            ]
        }
        ApprovalStage::HighRiskConfirm {
            pending,
            confirm_focused,
        } => {
            let scope = if pending == ApprovalDecision::AllowSession {
                "Allow for session"
            } else {
                "Allow once"
            };
            let cancel_seg = if !confirm_focused {
                MixedTextContent::new(" [Cancel] ")
                    .color(COLOR_TEXT)
                    .weight(Weight::Bold)
                    .invert()
            } else {
                MixedTextContent::new(" [Cancel] ").color(COLOR_MUTED)
            };
            let confirm_seg = if confirm_focused {
                MixedTextContent::new(format!(" [Confirm {scope}] "))
                    .color(COLOR_ERROR)
                    .weight(Weight::Bold)
                    .invert()
            } else {
                MixedTextContent::new(format!(" [Confirm {scope}] ")).color(COLOR_ERROR)
            };
            vec![
                element! {
                    View(width: w as u32) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_ERROR),
                                MixedTextContent::new("Confirm high-risk allow? (default: Cancel)")
                                    .color(COLOR_ERROR)
                                    .weight(Weight::Bold),
                            ],
                        )
                    }
                }
                .into_any(),
                element! {
                    View(width: w as u32) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_ERROR),
                                cancel_seg,
                                MixedTextContent::new("  "),
                                confirm_seg,
                            ],
                        )
                    }
                }
                .into_any(),
                element! {
                    View(width: w as u32) {
                        Text(
                            content: "  ←/→ toggle · Enter confirm · Esc cancel",
                            color: COLOR_DIM,
                            wrap: TextWrap::NoWrap,
                        )
                    }
                }
                .into_any(),
            ]
        }
    };

    let target_rows =
        render_accent_labeled_rows(bar_color, "Target: ", &target, COLOR_TEXT, true, w, 3);
    let reason_rows =
        render_accent_labeled_rows(bar_color, "Reason: ", &reason, COLOR_TEXT, false, w, 2);

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            Text(content: rule.clone(), color: bar_color, wrap: TextWrap::NoWrap)
            #(header_el)
            #(target_rows)
            #(reason_rows)
            #(options_rows)
            Text(content: rule, color: bar_color, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

/// Interactive state for an active [`AskUserPrompt`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskUserCardState {
    pub prompt: AskUserPrompt,
    pub answer: String,
    pub selected_option: Option<usize>,
}

impl AskUserCardState {
    pub fn new(prompt: AskUserPrompt) -> Self {
        let selected_option = match &prompt.default_option {
            Some(default) => prompt.options.iter().position(|option| option == default),
            None if prompt.high_risk => None,
            None => (!prompt.options.is_empty()).then_some(0),
        };
        Self {
            prompt,
            answer: String::new(),
            selected_option,
        }
    }

    /// Returns `Some(answer_text)` on commit, `Some(None)` on Esc cancel.
    pub fn handle_key(&mut self, key: &KeyEvent) -> Option<Option<String>> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let sandbox = self.prompt.question.starts_with("Sandbox ")
            && self.prompt.options.first().is_some_and(|option| option == "1) Allow once");
        let deny = if sandbox {
            self.prompt.options.get(2)
        } else if self.prompt.high_risk {
            self.prompt.default_option.as_ref()
        } else {
            None
        };
        if let Some(deny) = deny
            && matches!(key.code, KeyCode::Esc | KeyCode::Char('n'))
            && key.modifiers.is_empty()
        {
            return Some(Some(deny.clone()));
        }
        if sandbox && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('y') if !self.prompt.high_risk => {
                    return Some(self.prompt.options.first().cloned());
                }
                KeyCode::Char('a') if !self.prompt.high_risk => {
                    return Some(self.prompt.options.get(1).cloned());
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Esc => Some(None),
            KeyCode::Up if !self.prompt.options.is_empty() => {
                let len = self.prompt.options.len();
                let next = self.selected_option.map_or(0, |i| if i == 0 { len - 1 } else { i - 1 });
                self.selected_option = Some(next);
                None
            }
            KeyCode::Down if !self.prompt.options.is_empty() => {
                let len = self.prompt.options.len();
                let next = self.selected_option.map_or(0, |i| (i + 1) % len);
                self.selected_option = Some(next);
                None
            }
            KeyCode::Enter => {
                let trimmed = self.answer.trim();
                if !trimmed.is_empty() {
                    return Some(Some(trimmed.to_owned()));
                }
                if let Some(idx) = self.selected_option
                    && let Some(opt) = self.prompt.options.get(idx)
                {
                    return Some(Some(opt.clone()));
                }
                if let Some(def) = &self.prompt.default_option {
                    return Some(Some(def.clone()));
                }
                None
            }
            KeyCode::Backspace => {
                self.answer.pop();
                None
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.answer.push(c);
                None
            }
            _ => None,
        }
    }
}

/// Renders an inline `AskUserPrompt` card (100% `NoWrap`, bounded height).
pub fn render_ask_user_card(state: &AskUserCardState, width: usize) -> AnyElement<'static> {
    let w = width.max(20);
    let rule = hairline(w);
    let question = sanitize_terminal_text(&state.prompt.question);
    let accent = if state.prompt.high_risk { COLOR_ERROR } else { ACCENT_CODE };
    let title = if state.prompt.high_risk { "High risk · " } else { "Agent Question: " };
    let question_rows =
        render_accent_labeled_rows(accent, title, &question, COLOR_TEXT, true, w, 3);

    let option_rows: Vec<AnyElement<'static>> = state
        .prompt
        .options
        .iter()
        .take(5)
        .enumerate()
        .map(|(i, opt)| {
            let selected = state.selected_option == Some(i) && state.answer.is_empty();
            let prefix = if selected { "▸ " } else { "  " };
            let label = wrap_capped(
                &format!("{prefix}{}. {}", i + 1, sanitize_terminal_text(opt)),
                w.saturating_sub(2).max(12),
                1,
            )
            .pop()
            .unwrap_or_default();
            let seg = MixedTextContent::new(label)
                .color(if selected { ACCENT_PRIMARY } else { COLOR_TEXT });
            element! {
                View(width: w as u32) {
                    MixedText(
                        wrap: TextWrap::NoWrap,
                        contents: vec![
                            MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(accent),
                            if selected { seg.weight(Weight::Bold) } else { seg },
                        ],
                    )
                }
            }
            .into_any()
        })
        .collect();

    let answer_txt = format!("{}█", sanitize_terminal_text(&state.answer));
    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            Text(content: rule.clone(), color: accent, wrap: TextWrap::NoWrap)
            #(question_rows)
            #(option_rows)
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ❯ ")).color(ACCENT_PRIMARY),
                        MixedTextContent::new(answer_txt).color(COLOR_TEXT),
                    ],
                )
            }
            Text(content: rule, color: accent, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

/// Interactive state for a y/n [`ConfirmPrompt`] (settings diff / distill / curate / repair).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmCardState {
    pub prompt: ConfirmPrompt,
    pub accept_focused: bool,
}

impl ConfirmCardState {
    pub fn new(prompt: ConfirmPrompt) -> Self {
        Self {
            prompt,
            accept_focused: false,
        }
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> Option<bool> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => Some(false),
            KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.accept_focused = !self.accept_focused;
                None
            }
            KeyCode::Enter => Some(self.accept_focused),
            _ => None,
        }
    }
}

/// Renders an inline `ConfirmPrompt` card (100% `NoWrap`, bounded height).
pub fn render_confirm_card(state: &ConfirmCardState, width: usize) -> AnyElement<'static> {
    let w = width.max(20);
    let rule = hairline(w);
    let title = match state.prompt.kind {
        ConfirmKind::SettingsDiff => "Apply settings diff?",
        ConfirmKind::Distill => "Write distilled skill?",
        ConfirmKind::Curate => "Execute curate plan?",
        ConfirmKind::SkillPatch => "Install skill patch?",
        ConfirmKind::Repair => "Repair corrupt session?",
    };
    let preview_rows: Vec<AnyElement<'static>> =
        wrap_capped(&state.prompt.preview, w.saturating_sub(2).max(12), 8)
            .into_iter()
            .map(|line| {
                element! {
                    View(width: w as u32) {
                        MixedText(
                            wrap: TextWrap::NoWrap,
                            contents: vec![
                                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_DIM),
                                MixedTextContent::new(line).color(COLOR_MUTED),
                            ],
                        )
                    }
                }
                .into_any()
            })
            .collect();

    let reject_seg = if !state.accept_focused {
        MixedTextContent::new(" [Cancel] ")
            .color(COLOR_TEXT)
            .weight(Weight::Bold)
            .invert()
    } else {
        MixedTextContent::new(" [Cancel] ").color(COLOR_MUTED)
    };
    let accept_seg = if state.accept_focused {
        MixedTextContent::new(" [Accept] ")
            .color(COLOR_SUCCESS)
            .weight(Weight::Bold)
            .invert()
    } else {
        MixedTextContent::new(" [Accept] ").color(COLOR_SUCCESS)
    };

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            Text(content: rule.clone(), color: COLOR_WARN, wrap: TextWrap::NoWrap)
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_WARN),
                        MixedTextContent::new(title).color(COLOR_WARN).weight(Weight::Bold),
                    ],
                )
            }
            #(preview_rows)
            View(width: w as u32) {
                MixedText(
                    wrap: TextWrap::NoWrap,
                    contents: vec![
                        MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_WARN),
                        reject_seg,
                        MixedTextContent::new("  "),
                        accept_seg,
                    ],
                )
            }
            Text(content: rule, color: COLOR_WARN, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}
