//! [`UiController`]: the single headless controller bridging the interactive
//! agent session (`InteractiveSessionController`) to the rendering-free
//! `UiAction` / `UiEvent` / `UiViewSnapshot` protocol.
//!
//! It centralizes: slash-command routing, streaming/tool event aggregation
//! into [`SemanticBlock`]s, file-diff extraction, paste capsule expansion,
//! tiered HITL approval bridging (with session-scope auto-allow), and the live
//! HUD snapshot broadcast. Frontends only ever see pure semantic data.
//!
//! The legacy `plain` REPL and `ratatui` TUI keep rendering from the raw
//! controller streams (see the thin `UiFrontend` adapters); every
//! protocol-native frontend — headless tests today, the upcoming `iocraft`
//! inline UI tomorrow — attaches exclusively through [`UiController`].

use std::collections::BTreeSet;
use std::time::Instant;

use anyhow::Result;
use qioqio_core::EventEnvelope;
use qioqio_plugins::m10_safety_guard::{ApprovalResponse, AskUserResponse};
use qioqio_sandbox::SandboxMode;
use tokio::sync::{mpsc, oneshot, watch};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ControllerEvent, InteractiveSessionController, RunUiState};
use crate::interactive::curate_ui::{format_curate_preview_plain, format_skill_patch_preview_plain};
use crate::interactive::distill::format_distill_preview_plain;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::history::TranscriptKind;
use crate::interactive::interception::format_interception_banner_plain;
use crate::interactive::settings_persist::format_nl_diff_text;
use crate::interactive::slash::{SlashCommand, SlashOutcome};
use crate::ui_core::protocol::{
    ApprovalDecision, ApprovalPrompt, AskUserPrompt, ConfirmKind, ConfirmPrompt, NoticeLevel,
    SandboxBadge, StreamingDelta, TurnPhase, UiAction, UiEvent, UiViewSnapshot,
    DEFAULT_CONTEXT_WINDOW_TOKENS,
};
use crate::ui_core::semantic_blocks::{
    SemanticBlock, ToolCallAggregator, classify_approval_tier, concise_tool_title,
    session_scope_label, summarize_tool_target, transcript_to_block,
};

/// Protocol session handed to a frontend: one action up-channel, one event
/// down-channel, and the live snapshot watch stream.
pub struct UiControllerSession {
    pub action_tx: mpsc::UnboundedSender<UiAction>,
    pub event_rx: mpsc::UnboundedReceiver<UiEvent>,
    pub snapshot_rx: watch::Receiver<UiViewSnapshot>,
}

/// A HITL request pending resolution by the bridge.
struct PendingApproval {
    id: u64,
    tool_name: String,
    reply: oneshot::Sender<ApprovalResponse>,
}

/// An `ask_user` HITL request pending resolution by the bridge.
struct PendingAskUser {
    id: u64,
    default_option: Option<String>,
    reply: oneshot::Sender<AskUserResponse>,
}

/// The bridge's registered paste capsules (see [`paste_pool`]).
use crate::ui_core::paste_pool::PastePool;

/// How a pending confirmation resolves when the operator answers it.
enum ConfirmResolver {
    /// `accept` re-executes the confirm leg through the slash pipeline;
    /// rejection drops the payload (the legacy frontends' "cancelled" path).
    Slash(SlashCommand),
    /// Both legs go through `InteractiveSessionController::resolve_repair`.
    Repair,
}

/// A confirmation flow pending an operator y/n.
struct PendingConfirm {
    id: u64,
    resolver: ConfirmResolver,
}

/// Bridge loop state.
struct BridgeState {
    controller: InteractiveSessionController,
    event_tx: mpsc::UnboundedSender<UiEvent>,
    snapshot_tx: watch::Sender<UiViewSnapshot>,
    snapshot: UiViewSnapshot,
    paste_pool: PastePool,
    approvals: Vec<PendingApproval>,
    ask_users: Vec<PendingAskUser>,
    pending_confirms: Vec<PendingConfirm>,
    next_hitl_id: u64,
    /// Tools approved `AllowSession` — identical follow-up approvals are
    /// auto-granted without re-prompting.
    session_allowed_tools: BTreeSet<String>,
    aggregator: ToolCallAggregator,
    /// Phase to restore after an approval resolves.
    pre_approval_phase: TurnPhase,
    context_window_tokens: u64,
    /// Local clock at the last observed `ModelRequest` (reasoning started).
    thinking_start: Option<Instant>,
    /// Accumulated reasoning time across the active turn's model exchanges.
    turn_thinking_ms: u64,
    /// Last `reasoning_effort` value confirmed by the settings pipeline;
    /// optimistic hot-switch writes roll back to it on error notices.
    last_confirmed_effort: Option<String>,
}

impl BridgeState {
    fn emit(&self, ev: UiEvent) {
        let _ = self.event_tx.send(ev);
    }

    fn push_snapshot(&self) {
        let _ = self.snapshot_tx.send(self.snapshot.clone());
    }

    fn set_phase(&mut self, phase: TurnPhase) {
        if self.snapshot.turn_phase == phase {
            return;
        }
        self.snapshot.turn_phase = phase;
        if matches!(phase, TurnPhase::Thinking | TurnPhase::Streaming | TurnPhase::RunningTool) {
            self.pre_approval_phase = phase;
        }
        self.emit(UiEvent::TurnPhase(phase));
        self.push_snapshot();
    }

    fn locale(&self) -> Locale {
        self.controller.locale()
    }

    fn emit_notice(&self, level: NoticeLevel, message: impl Into<String>) {
        self.emit(UiEvent::CommitBlock(SemanticBlock::SystemNoticeBlock {
            level,
            message: message.into(),
        }));
    }

    async fn handle_submit(&mut self, raw: String) {
        if raw.trim().is_empty() {
            return;
        }
        let summaries = self.paste_pool.matched_labels(&raw);
        // Ambiguity guard: a capsule label the message references twice would
        // be spliced at the wrong occurrence — refuse instead of guessing
        // (mirrors `ComposerCore::expand_for_submit`'s lossless contract).
        for label in &summaries {
            if raw.match_indices(label).count() != 1 {
                let msg = tr(self.locale(), TextKey::UiPasteLabelAmbiguousFmt)
                    .replace("{label}", label);
                self.emit_notice(NoticeLevel::Error, msg);
                return;
            }
        }
        // Overlap guard: two pool labels anchoring overlapping spans would
        // splice into each other's payload.
        if self.paste_pool.anchors_overlap(&raw) {
            let msg = tr(self.locale(), TextKey::UiPasteLabelAmbiguousFmt)
                .replace("{label}", "overlapping");
            self.emit_notice(NoticeLevel::Error, msg);
            return;
        }
        let expanded = self.paste_pool.expand(&raw);
        let used_labels: Vec<String> = summaries.clone();
        self.emit(UiEvent::CommitBlock(SemanticBlock::UserPromptBlock {
            display_text: raw,
            pasted_summaries: summaries,
        }));
        if let Err(err) = self.controller.submit_input(expanded).await {
            self.emit_notice(NoticeLevel::Error, err.to_string());
        }
        // Consume the capsules this message expanded.
        self.paste_pool.consume(&used_labels);
    }

    /// Handles one `UiAction`; returns `true` when the bridge should exit.
    async fn handle_action(&mut self, action: UiAction) -> bool {
        match action {
            UiAction::SubmitInput { raw_text } => self.handle_submit(raw_text).await,
            UiAction::CancelActiveTurn => {
                // Release every turn-scoped pending interaction first: the
                // engine is blocked inside the approval `oneshot` await, so a
                // bare cancel flag can never take effect while it is pending.
                // Dropping / failing the replies unblocks it fail-closed
                // (same contract as `Quit` and the legacy TUI's Esc path).
                self.fail_close_turn_interactions("cancelled by operator");
                let _ = self.controller.cancel_turn().await;
            }
            UiAction::ResolveApproval { id, decision } => self.resolve_approval(id, decision),
            UiAction::ResolveAskUser { id, answer } => self.resolve_ask_user(id, answer),
            UiAction::ResolveConfirm { id, accept } => self.resolve_confirm(id, accept).await,
            UiAction::ExecuteCommandPalette { command_id, args } => {
                let mut line = if command_id.starts_with('/') {
                    command_id
                } else {
                    format!("/{command_id}")
                };
                if let Some(args) = args.as_deref().filter(|a| !a.trim().is_empty()) {
                    line.push(' ');
                    line.push_str(args);
                }
                // Surface the hot-switched reasoning effort in the snapshot
                // immediately; the next ModelRequest confirms it authoritatively.
                if line.starts_with("/effort ")
                    && let Some(effort) = line.split_whitespace().nth(1)
                {
                    self.snapshot.reasoning_effort = Some(effort.to_ascii_lowercase());
                    self.push_snapshot();
                }
                self.handle_submit(line).await;
            }
            UiAction::RegisterPaste { label, raw_text } => {
                self.paste_pool.register(label, raw_text);
            }
            UiAction::Quit => {
                // Dropping pending reply senders fails HITL closed upstream;
                // pending confirmations resolve through their reject leg.
                self.fail_close_turn_interactions("cancelled by operator");
                self.fail_close_confirms();
                let _ = self.controller.shutdown().await;
                self.emit(UiEvent::Shutdown);
                return true;
            }
        }
        false
    }

    /// Fail-closes every turn-scoped pending interaction (approvals /
    /// ask-user): replies are answered closed so the blocked engine future
    /// can finish, and matching `*Resolved` events tell event-driven
    /// frontends the prompts are gone.
    fn fail_close_turn_interactions(&mut self, note: &str) {
        for approval in std::mem::take(&mut self.approvals) {
            let _ = approval.reply.send(ApprovalResponse {
                approved: false,
                note: Some(note.to_owned()),
            });
            self.emit(UiEvent::ApprovalResolved { id: approval.id, approved: false });
        }
        for ask in std::mem::take(&mut self.ask_users) {
            let _ =
                ask.reply.send(AskUserResponse { answered: false, answer: String::new() });
            self.emit(UiEvent::AskUserResolved { id: ask.id, answered: false });
        }
        self.snapshot.active_approval = None;
        self.snapshot.active_ask_user = None;
        self.push_snapshot();
    }

    /// Rejects every pending confirmation (settings diff / distill / curate /
    /// skill patch / repair) — the `Quit` path.
    fn fail_close_confirms(&mut self) {
        for confirm in std::mem::take(&mut self.pending_confirms) {
            if let ConfirmResolver::Repair = confirm.resolver {
                let _ = self.controller.resolve_repair(false);
            }
            self.emit(UiEvent::ConfirmResolved { id: confirm.id, accept: false });
        }
        self.snapshot.active_confirm = None;
        self.push_snapshot();
    }

    /// Registers a pending confirmation and surfaces it to the frontend.
    fn push_confirm(&mut self, kind: ConfirmKind, preview: String, resolver: ConfirmResolver) {
        let prompt = ConfirmPrompt {
            id: self.next_hitl_id,
            kind,
            preview,
        };
        self.next_hitl_id += 1;
        self.pending_confirms.push(PendingConfirm { id: prompt.id, resolver });
        self.snapshot.active_confirm = Some(prompt.clone());
        self.emit(UiEvent::ConfirmRequested(prompt));
        self.push_snapshot();
    }

    async fn resolve_confirm(&mut self, id: u64, accept: bool) {
        let Some(idx) = self.pending_confirms.iter().position(|c| c.id == id) else {
            self.emit_notice(NoticeLevel::Warn, tr(self.locale(), TextKey::UiConfirmUnknownId));
            return;
        };
        let pending = self.pending_confirms.remove(idx);
        if self.snapshot.active_confirm.as_ref().is_some_and(|c| c.id == id) {
            self.snapshot.active_confirm = None;
            self.push_snapshot();
        }
        // Resolve first (event + snapshot), execute the confirm leg after —
        // the same resolution ordering as `resolve_approval`, so the event
        // stream and snapshot never disagree about the prompt's lifecycle
        // while the side effect is still running.
        self.emit(UiEvent::ConfirmResolved { id, accept });
        match pending.resolver {
            ConfirmResolver::Slash(cmd) => {
                if accept {
                    match self.controller.execute_slash(cmd).await {
                        Ok(SlashOutcome::Output(text)) => {
                            self.emit_notice(NoticeLevel::Info, text);
                        }
                        Ok(_) => {}
                        Err(err) => self.emit_notice(NoticeLevel::Error, err.to_string()),
                    }
                } else {
                    self.emit_notice(
                        NoticeLevel::Info,
                        tr(self.locale(), TextKey::UiConfirmRejected),
                    );
                }
            }
            ConfirmResolver::Repair => {
                let _ = self.controller.resolve_repair(accept);
            }
        }
    }

    fn resolve_approval(&mut self, id: u64, decision: ApprovalDecision) {
        let Some(idx) = self.approvals.iter().position(|p| p.id == id) else {
            self.emit_notice(
                NoticeLevel::Warn,
                tr(self.locale(), TextKey::UiApprovalUnknownId),
            );
            return;
        };
        let approval = self.approvals.remove(idx);
        let approved = !matches!(decision, ApprovalDecision::Deny);
        let note = match decision {
            ApprovalDecision::AllowOnce => "allow-once",
            ApprovalDecision::AllowSession => "allow-session",
            ApprovalDecision::Deny => "denied by operator",
        };
        // A dead receiver means the requesting turn is already gone: send
        // fails and the session-scope grant must NOT persist (ghost approval).
        let delivered = approval
            .reply
            .send(ApprovalResponse { approved, note: Some(note.to_owned()) })
            .is_ok();
        if delivered && matches!(decision, ApprovalDecision::AllowSession) {
            let _ = self.session_allowed_tools.insert(approval.tool_name.clone());
        }
        if self.snapshot.active_approval.as_ref().is_some_and(|p| p.id == id) {
            self.snapshot.active_approval = None;
        }
        self.emit(UiEvent::ApprovalResolved { id, approved });
        // Only restore the pre-approval phase while still waiting: a turn
        // that already went Idle must not be dialled back to a dead phase.
        if self.snapshot.turn_phase == TurnPhase::WaitingApproval {
            self.set_phase(self.pre_approval_phase);
        }
        self.push_snapshot();
    }

    fn resolve_ask_user(&mut self, id: u64, answer: String) {
        let Some(idx) = self.ask_users.iter().position(|p| p.id == id) else {
            return;
        };
        let pending = self.ask_users.remove(idx);
        let trimmed = answer.trim().to_owned();
        let Some(chosen) = (!trimmed.is_empty()).then_some(trimmed).or(pending.default_option.clone())
        else {
            // Blank answer and no default: keep the prompt pending.
            self.ask_users.push(pending);
            self.emit_notice(
                NoticeLevel::Error,
                tr(self.locale(), TextKey::UiAskUserMissingAnswer),
            );
            return;
        };
        let _ = pending.reply.send(AskUserResponse { answered: true, answer: chosen });
        if self.snapshot.active_ask_user.as_ref().is_some_and(|p| p.id == id) {
            self.snapshot.active_ask_user = None;
        }
        // Mirror the resolution on the event stream (event-driven frontends
        // track the prompt lifecycle by id, not just via the snapshot).
        self.emit(UiEvent::AskUserResolved { id, answered: true });
        if self.snapshot.turn_phase == TurnPhase::WaitingApproval {
            self.set_phase(self.pre_approval_phase);
        }
        self.push_snapshot();
    }

    fn handle_hitl(&mut self, req: HitlUiRequest) {
        match req {
            HitlUiRequest::Approve { request, reply } => {
                if self.session_allowed_tools.contains(&request.tool_name) {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("allow-session".to_owned()),
                    });
                    self.emit_notice(
                        NoticeLevel::Info,
                        tr(self.locale(), TextKey::UiAutoApprovedSessionScopeFmt).replace(
                            "{target}",
                            &summarize_tool_target(&request.tool_name, &request.arguments),
                        ),
                    );
                    return;
                }
                let id = self.next_hitl_id;
                self.next_hitl_id += 1;
                let tier = classify_approval_tier(&request.tool_name, &request.arguments);
                let prompt = ApprovalPrompt {
                    id,
                    tier,
                    tool_name: request.tool_name.clone(),
                    target: summarize_tool_target(&request.tool_name, &request.arguments),
                    reason: request.reason.clone(),
                    session_scope_label: session_scope_label(&request.tool_name),
                };
                self.approvals.push(PendingApproval {
                    id,
                    tool_name: request.tool_name.clone(),
                    reply,
                });
                self.snapshot.active_approval = Some(prompt.clone());
                self.set_phase(TurnPhase::WaitingApproval);
                self.emit(UiEvent::ApprovalRequested(prompt));
            }
            HitlUiRequest::AskUser { request, reply } => {
                let id = self.next_hitl_id;
                self.next_hitl_id += 1;
                let prompt = AskUserPrompt {
                    id,
                    question: request.question.clone(),
                    options: request.options.clone(),
                    default_option: request.default_option.clone(),
                };
                self.ask_users.push(PendingAskUser {
                    id,
                    default_option: request.default_option.clone(),
                    reply,
                });
                self.snapshot.active_ask_user = Some(prompt.clone());
                self.set_phase(TurnPhase::WaitingApproval);
                self.emit(UiEvent::AskUser(prompt));
            }
        }
    }

    async fn handle_controller_event(&mut self, ev: ControllerEvent) {
        match ev {
            ControllerEvent::StatusChanged(state) => match state {
                RunUiState::Idle => {
                    // Approvals/ask-users are turn-scoped: if the turn ended
                    // while one was still bookkept here it is a ghost (e.g.
                    // the turn future was dropped mid-cancel) — fail-close it
                    // instead of leaving a resolvable ghost that could dial
                    // the phase back or grant a stale session scope.
                    self.fail_close_turn_interactions("turn ended");
                    self.set_phase(TurnPhase::Idle);
                    self.push_snapshot();
                }
                RunUiState::Running => {
                    if self.snapshot.turn_phase == TurnPhase::Idle {
                        // Fresh turn: reset per-turn reasoning accounting.
                        self.thinking_start = None;
                        self.turn_thinking_ms = 0;
                    }
                    let phase = if self.approvals.is_empty() && self.ask_users.is_empty() {
                        TurnPhase::Thinking
                    } else {
                        TurnPhase::WaitingApproval
                    };
                    self.set_phase(phase);
                }
                RunUiState::AwaitingApproval => self.set_phase(TurnPhase::WaitingApproval),
            },
            ControllerEvent::TranscriptAdded(entry) => {
                // User prompts surface at submit time (with paste summaries);
                // tool cards aggregate from raw envelopes below.
                if matches!(
                    entry.kind,
                    TranscriptKind::User | TranscriptKind::ToolCall { .. } | TranscriptKind::ToolResult { .. }
                ) {
                    return;
                }
                for mut block in transcript_to_block(&entry) {
                    // Measure-then-commit: the finalized thinking block picks
                    // up the reasoning time accumulated across the turn's
                    // model exchanges.
                    if let SemanticBlock::ThinkingBlock { elapsed_ms, .. } = &mut block
                        && elapsed_ms.is_none()
                        && self.turn_thinking_ms > 0
                    {
                        *elapsed_ms = Some(self.turn_thinking_ms);
                    }
                    self.emit(UiEvent::CommitBlock(block));
                }
            }
            ControllerEvent::EventObserved(env) => self.handle_observed_event(&env),
            ControllerEvent::MetricsUpdated(metrics) => {
                self.snapshot.note_model(&metrics.model);
                self.snapshot.note_input_tokens(metrics.usage.input_tokens, self.context_window_tokens);
                self.push_snapshot();
            }
            ControllerEvent::HudUpdated(hud) => {
                self.context_window_tokens =
                    hud.context_window_override.unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS);
                let max = hud.max_tokens.max(1) as f64;
                let ratio = hud.tokens as f64 / max;
                self.snapshot.note_budget_ratio(ratio);
                self.push_snapshot();
            }
            ControllerEvent::SandboxStatusChanged(status) => {
                self.snapshot.sandbox_badge = match status.mode {
                    SandboxMode::Guard => SandboxBadge::Guard,
                    SandboxMode::StrictUntrusted => SandboxBadge::Strict,
                    SandboxMode::Off => SandboxBadge::Off,
                };
                self.snapshot.sandbox_backend = Some(status.backend);
                self.push_snapshot();
            }
            ControllerEvent::HistoryReplaced(entries) => {
                self.emit(UiEvent::HistoryReset);
                for entry in &entries {
                    if let TranscriptKind::User = entry.kind {
                        self.emit(UiEvent::CommitBlock(SemanticBlock::UserPromptBlock {
                            display_text: entry.content.clone(),
                            pasted_summaries: Vec::new(),
                        }));
                        continue;
                    }
                    for block in transcript_to_block(entry) {
                        self.emit(UiEvent::CommitBlock(block));
                    }
                }
            }
            ControllerEvent::SystemNotice(msg) => self.emit_notice(NoticeLevel::Info, msg),
            ControllerEvent::ErrorNotice(msg) => {
                // A rejected hot-switch (e.g. `/effort bogus`, or an effort
                // change refused mid-turn) must not linger in the snapshot as
                // if applied: roll back to the last confirmed value.
                if self.snapshot.reasoning_effort != self.last_confirmed_effort {
                    self.snapshot.reasoning_effort.clone_from(&self.last_confirmed_effort);
                    self.push_snapshot();
                }
                self.emit_notice(NoticeLevel::Error, msg);
            }
            ControllerEvent::SettingsSynced { .. } => {
                // The settings pipeline confirmed a sync: whatever effort the
                // snapshot shows now counts as confirmed.
                self.last_confirmed_effort = self.snapshot.reasoning_effort.clone();
            }
            ControllerEvent::InterceptionRequested(banner) => {
                let text = format_interception_banner_plain(&banner, self.locale());
                self.emit_notice(NoticeLevel::Warn, text);
            }
            ControllerEvent::RepairConfirmRequested(repair) => {
                let text = tr(self.locale(), TextKey::RepairPromptFmt)
                    .replace("{n}", &repair.failures.to_string());
                self.push_confirm(ConfirmKind::Repair, text, ConfirmResolver::Repair);
            }
            ControllerEvent::NlDiffConfirmRequested(diff) => {
                let preview = format_nl_diff_text(&diff, self.locale());
                self.push_confirm(
                    ConfirmKind::SettingsDiff,
                    preview,
                    ConfirmResolver::Slash(SlashCommand::ApplySettingsDiff(diff)),
                );
            }
            ControllerEvent::DistillConfirmRequested(pending) => {
                let preview = format_distill_preview_plain(&pending, self.locale());
                self.push_confirm(
                    ConfirmKind::Distill,
                    preview,
                    ConfirmResolver::Slash(SlashCommand::ConfirmDistill(pending)),
                );
            }
            ControllerEvent::CurateConfirmRequested(plan) => {
                let preview = format_curate_preview_plain(&plan, self.locale());
                self.push_confirm(
                    ConfirmKind::Curate,
                    preview,
                    ConfirmResolver::Slash(SlashCommand::ConfirmCurate(plan)),
                );
            }
            ControllerEvent::SkillPatchConfirmRequested(pending) => {
                let preview = format_skill_patch_preview_plain(&pending, self.locale());
                self.push_confirm(
                    ConfirmKind::SkillPatch,
                    preview,
                    ConfirmResolver::Slash(SlashCommand::ConfirmSkillPatch(pending)),
                );
            }
            ControllerEvent::CurateHint(Some(hint)) => self.emit_notice(NoticeLevel::Info, hint),
            ControllerEvent::Turn05AutoSwitched(Some(banner)) => {
                let text = tr(self.locale(), TextKey::Turn05PlainBannerFmt)
                    .replace("{preset}", &banner.to_scenario);
                self.emit_notice(NoticeLevel::Info, text);
            }
            ControllerEvent::ModeChanged { scenario_id, plan_active, .. } => {
                let suffix = if plan_active { " (plan mode)" } else { "" };
                self.emit_notice(
                    NoticeLevel::Info,
                    tr(self.locale(), TextKey::UiModeChangedFmt)
                        .replace("{scenario}", &scenario_id)
                        .replace("{suffix}", suffix),
                );
            }
            ControllerEvent::ShutdownComplete => {
                // Mirror Quit's teardown: fail-close every pending
                // interaction and confirmation so no frontend layer keeps a
                // live prompt against a dead session.
                self.fail_close_turn_interactions("session ended");
                self.fail_close_confirms();
                self.set_phase(TurnPhase::Idle);
                self.emit(UiEvent::Shutdown);
            }
            // Locale switches, rewind timelines, idle bells and OSC-52 escape
            // sequences are presentation concerns owned by legacy frontends.
            ControllerEvent::LocaleChanged(_)
            | ControllerEvent::RewindTimelineUpdated(_)
            | ControllerEvent::Turn05AutoSwitched(None)
            | ControllerEvent::CurateHint(None)
            | ControllerEvent::NotifyIdle(_)
            | ControllerEvent::Osc52Sequence(_) => {}
        }
    }

    fn handle_observed_event(&mut self, env: &EventEnvelope) {
        match &env.payload {
            qioqio_core::EventPayload::ModelRequest { model, reasoning_effort, .. } => {
                self.snapshot.note_model(model);
                self.snapshot.reasoning_effort =
                    reasoning_effort.map(|effort| format!("{effort:?}").to_ascii_lowercase());
                // The engine's request is the authoritative effort: whatever
                // it carries (or the profile default it reflects) counts as
                // confirmed, so unrelated error notices never roll it back.
                self.last_confirmed_effort = self.snapshot.reasoning_effort.clone();
                if self.snapshot.turn_phase != TurnPhase::WaitingApproval {
                    self.set_phase(TurnPhase::Streaming);
                }
                // Reasoning for this exchange started now (flush any earlier
                // unpaired request defensively).
                self.thinking_start.get_or_insert_with(Instant::now);
                self.push_snapshot();
            }
            qioqio_core::EventPayload::ModelResponse { model, usage, .. } => {
                self.snapshot.note_model(model);
                self.snapshot.note_input_tokens(usage.input_tokens, self.context_window_tokens);
                if let Some(start) = self.thinking_start.take() {
                    self.turn_thinking_ms += start.elapsed().as_millis() as u64;
                }
                self.push_snapshot();
            }
            qioqio_core::EventPayload::ToolCall { call_id, tool_name, arguments } => {
                let title = self
                    .aggregator
                    .observe_tool_call(env)
                    .unwrap_or_else(|| concise_tool_title(tool_name, arguments));
                // The ToolCall envelope can arrive interleaved with the HITL
                // request it triggers (select order is unspecified): never
                // stomp a pending approval back to a running phase.
                if self.snapshot.turn_phase != TurnPhase::WaitingApproval {
                    self.set_phase(TurnPhase::RunningTool);
                }
                self.emit(UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress {
                    call_id: call_id.as_str().to_owned(),
                    tool_name: tool_name.clone(),
                    concise_title: title,
                }));
            }
            qioqio_core::EventPayload::ToolResult { .. } => {
                for block in self.aggregator.observe_tool_result(env) {
                    self.emit(UiEvent::CommitBlock(block));
                }
            }
            _ => {
                // User input is surfaced as a UserPromptBlock at submit time;
                // verification / hook / blackboard / compaction / external /
                // steering events surface through `TranscriptAdded` above.
            }
        }
    }
}

pub struct UiController;

impl UiController {
    /// Spawns the headless protocol bridge: the bridge owns the raw
    /// controller-event and HITL streams and resolves approvals via
    /// `UiAction`s. Dropping a pending reply (e.g. on `Quit`) fails HITL
    /// closed upstream, matching the fail-closed approver contract.
    pub async fn spawn(
        controller: InteractiveSessionController,
        event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        hitl_rx: mpsc::Receiver<HitlUiRequest>,
    ) -> Result<UiControllerSession> {
        let (event_tx, ui_event_rx) = mpsc::unbounded_channel();
        let (action_tx, action_rx) = mpsc::unbounded_channel();
        let (snapshot_tx, snapshot_rx) = watch::channel(UiViewSnapshot::default());
        let state = BridgeState {
            controller,
            event_tx,
            snapshot_tx,
            snapshot: UiViewSnapshot::default(),
            paste_pool: PastePool::default(),
            approvals: Vec::new(),
            ask_users: Vec::new(),
            pending_confirms: Vec::new(),
            next_hitl_id: 1,
            session_allowed_tools: BTreeSet::new(),
            aggregator: ToolCallAggregator::default(),
            pre_approval_phase: TurnPhase::Streaming,
            context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
            thinking_start: None,
            turn_thinking_ms: 0,
            last_confirmed_effort: None,
        };
        tokio::spawn(bridge_loop(state, event_rx, hitl_rx, action_rx));
        Ok(UiControllerSession { action_tx, event_rx: ui_event_rx, snapshot_rx })
    }
}

async fn bridge_loop(
    mut state: BridgeState,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    action_rx: mpsc::UnboundedReceiver<UiAction>,
) {
    // Wrapped in `Option` so a closed channel disables its select branch
    // instead of spinning.
    let mut hitl_rx = Some(hitl_rx);
    let mut action_rx = Some(action_rx);
    loop {
        let hitl_fut = async {
            match hitl_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };
        let action_fut = async {
            match action_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            maybe_ev = event_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                state.handle_controller_event(ev).await;
            }
            maybe_hitl = hitl_fut => {
                match maybe_hitl {
                    Some(req) => state.handle_hitl(req),
                    None => hitl_rx = None,
                }
            }
            maybe_action = action_fut => {
                match maybe_action {
                    Some(action) => {
                        if state.handle_action(action).await {
                            break;
                        }
                    }
                    None => action_rx = None,
                }
            }
        }
        // Once the frontend stops consuming events there is no protocol
        // consumer left; end the bridge so queues cannot grow unbounded.
        if state.event_tx.is_closed() {
            break;
        }
    }
}
