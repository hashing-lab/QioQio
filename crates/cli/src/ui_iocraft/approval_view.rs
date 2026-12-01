//! Inline tiered HITL approval card (`Standard` / `HighRisk` 2-stage confirm),
//! plus inline `AskUser` and `ConfirmPrompt` cards rendered in place of the
//! composer when an operator decision is required.

use iocraft::prelude::*;

use crate::ui_core::{
    ApprovalDecision, ApprovalPrompt, ApprovalTier, AskUserPrompt, ConfirmKind, ConfirmPrompt,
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

/// Renders an inline tiered HITL approval card.
pub fn render_approval_card(state: &ApprovalCardState, width: usize) -> AnyElement<'static> {
    let w = width.max(20);
    let rule = hairline(w);
    let target = sanitize_terminal_text(&state.prompt.target);
    let reason = sanitize_terminal_text(&state.prompt.reason);
    let tool = sanitize_terminal_text(&state.prompt.tool_name);
    let is_high = state.prompt.tier == ApprovalTier::HighRisk;
    let bar_color = if is_high { COLOR_ERROR } else { COLOR_WARN };

    let header_el: AnyElement<'static> = if is_high {
        element! {
            View(background_color: HIGH_RISK_BG, padding_left: 1, padding_right: 1) {
                Text(
                    content: format!("⚠ HIGH-RISK OPERATION · Approval Required · {tool}"),
                    color: Color::White,
                    weight: Weight::Bold,
                )
            }
        }
        .into_any()
    } else {
        element! {
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: bar_color)
                Text(
                    content: format!("Approval Required · {tool}"),
                    color: COLOR_WARN,
                    weight: Weight::Bold,
                )
            }
        }
        .into_any()
    };

    let options_el: AnyElement<'static> = match state.stage {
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
            element! {
                View(flex_direction: FlexDirection::Column) {
                    MixedText(contents: spans)
                    Text(content: hint, color: COLOR_DIM)
                }
            }
            .into_any()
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
            element! {
                View(flex_direction: FlexDirection::Column) {
                    View(flex_direction: FlexDirection::Row) {
                        Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_ERROR)
                        Text(
                            content: "Confirm high-risk allow? (default: Cancel)",
                            color: COLOR_ERROR,
                            weight: Weight::Bold,
                        )
                    }
                    MixedText(contents: vec![
                        MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_ERROR),
                        cancel_seg,
                        MixedTextContent::new("  "),
                        confirm_seg,
                    ])
                    Text(content: "  ←/→ toggle · Enter confirm · Esc cancel", color: COLOR_DIM)
                }
            }
            .into_any()
        }
    };

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            Text(content: rule.clone(), color: bar_color)
            #(header_el)
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: bar_color)
                MixedText(
                    wrap: TextWrap::Wrap,
                    contents: vec![
                        MixedTextContent::new("Target: ").color(COLOR_MUTED),
                        MixedTextContent::new(target).color(COLOR_TEXT).weight(Weight::Bold),
                    ]
                )
            }
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: bar_color)
                MixedText(
                    wrap: TextWrap::Wrap,
                    contents: vec![
                        MixedTextContent::new("Reason: ").color(COLOR_MUTED),
                        MixedTextContent::new(reason).color(COLOR_TEXT),
                    ]
                )
            }
            #(options_el)
            Text(content: rule, color: bar_color)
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
        let selected_option = (!prompt.options.is_empty()).then_some(0);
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

/// Renders an inline `AskUserPrompt` card.
pub fn render_ask_user_card(state: &AskUserCardState, width: usize) -> AnyElement<'static> {
    let w = width.max(20);
    let rule = hairline(w);
    let question = sanitize_terminal_text(&state.prompt.question);

    let option_rows: Vec<AnyElement<'static>> = state
        .prompt
        .options
        .iter()
        .enumerate()
        .map(|(i, opt)| {
            let selected = state.selected_option == Some(i) && state.answer.is_empty();
            let prefix = if selected { "▸ " } else { "  " };
            let seg = MixedTextContent::new(format!("{prefix}{}. {}", i + 1, sanitize_terminal_text(opt)))
                .color(if selected { ACCENT_PRIMARY } else { COLOR_TEXT });
            element! {
                View(flex_direction: FlexDirection::Row) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: ACCENT_CODE)
                    MixedText(contents: vec![if selected { seg.weight(Weight::Bold) } else { seg }])
                }
            }
            .into_any()
        })
        .collect();

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            Text(content: rule.clone(), color: ACCENT_CODE)
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: ACCENT_CODE)
                Text(content: format!("Agent Question: {question}"), color: COLOR_TEXT, weight: Weight::Bold, wrap: TextWrap::Wrap)
            }
            #(option_rows)
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} ❯ "), color: ACCENT_PRIMARY)
                Text(content: format!("{}█", sanitize_terminal_text(&state.answer)), color: COLOR_TEXT)
            }
            Text(content: rule, color: ACCENT_CODE)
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

/// Renders an inline `ConfirmPrompt` card.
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
    let preview_rows: Vec<AnyElement<'static>> = sanitize_terminal_text(&state.prompt.preview)
        .lines()
        .take(8)
        .map(|line| {
            element! {
                View(flex_direction: FlexDirection::Row) {
                    Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_DIM)
                    Text(content: line.to_owned(), color: COLOR_MUTED, wrap: TextWrap::Wrap)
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
            Text(content: rule.clone(), color: COLOR_WARN)
            View(flex_direction: FlexDirection::Row) {
                Text(content: format!("{LEFT_ACCENT_BAR} "), color: COLOR_WARN)
                Text(content: title, color: COLOR_WARN, weight: Weight::Bold)
            }
            #(preview_rows)
            MixedText(contents: vec![
                MixedTextContent::new(format!("{LEFT_ACCENT_BAR} ")).color(COLOR_WARN),
                reject_seg,
                MixedTextContent::new("  "),
                accept_seg,
            ])
            Text(content: rule, color: COLOR_WARN)
        }
    }
    .into_any()
}
