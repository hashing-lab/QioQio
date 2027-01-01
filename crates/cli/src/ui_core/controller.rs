//! [`UiController`]: the single headless controller bridging the interactive
//! agent session (`InteractiveSessionController`) to the rendering-free
//! `UiAction` / `UiEvent` / `UiViewSnapshot` protocol.
//!
//! It centralizes: slash-command routing, streaming/tool event aggregation
//! into [`SemanticBlock`]s, file-diff extraction, paste capsule expansion,
//! tiered HITL approval bridging (with session-scope auto-allow), and the live
//! HUD snapshot broadcast. Frontends only ever see pure semantic data.
//!
//! The `plain` REPL renders from the raw controller streams (see the thin
//! `PlainUiFrontend` adapter); every protocol-native frontend — headless tests
//! and the default `iocraft` inline streaming UI — attaches exclusively
//! through [`UiController`].

use std::collections::BTreeSet;
use std::time::Instant;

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
use crate::ui_core::controller_loop::{ModelPreview, count_project_rule_files};
use crate::ui_core::output_drawer::{ExpandableOutputEntry, ExpandableOutputKind};
use crate::ui_core::protocol::{
    ApprovalDecision, ApprovalPrompt, ApprovalTier, AskUserPrompt, ConfirmKind, ConfirmPrompt,
    NoticeLevel, SandboxBadge, TurnPhase, UiAction, UiEvent, UiViewSnapshot, WorkMode,
    DEFAULT_CONTEXT_WINDOW_TOKENS,
};
use crate::ui_core::semantic_blocks::{
    SemanticBlock, ToolCallAggregator, classify_hitl_approval, session_scope_label,
    summarize_tool_target, transcript_to_block,
};

/// Protocol session handed to a frontend: one action up-channel, one event
/// down-channel, and the live snapshot watch stream.
pub struct UiControllerSession {
    pub action_tx: mpsc::UnboundedSender<UiAction>,
    pub event_rx: mpsc::UnboundedReceiver<UiEvent>,
    pub snapshot_rx: watch::Receiver<UiViewSnapshot>,
}

/// A HITL request pending resolution by the bridge.
pub(super) struct PendingApproval {
    id: u64,
    tool_name: String,
    tier: ApprovalTier,
    by_user: bool,
    reply: oneshot::Sender<ApprovalResponse>,
}

/// An `ask_user` HITL request pending resolution by the bridge.
pub(super) struct PendingAskUser {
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
pub(super) struct PendingConfirm {
    id: u64,
    resolver: ConfirmResolver,
}

/// Bridge loop state.
pub(super) struct BridgeState {
    pub(super) controller: InteractiveSessionController,
    pub(super) event_tx: mpsc::UnboundedSender<UiEvent>,
    pub(super) snapshot_tx: watch::Sender<UiViewSnapshot>,
    pub(super) snapshot: UiViewSnapshot,
    pub(super) paste_pool: PastePool,
    pub(super) approvals: Vec<PendingApproval>,
    pub(super) ask_users: Vec<PendingAskUser>,
    pub(super) pending_confirms: Vec<PendingConfirm>,
    pub(super) next_hitl_id: u64,
    /// Tools approved `AllowSession` — identical follow-up approvals are
    /// auto-granted without re-prompting.
    pub(super) session_allowed_tools: BTreeSet<(String, bool)>,
    pub(super) aggregator: ToolCallAggregator,
    /// Phase to restore after an approval resolves.
    pub(super) pre_approval_phase: TurnPhase,
    pub(super) context_window_tokens: u64,
    /// Local clock at the last observed `ModelRequest` (reasoning started).
    pub(super) thinking_start: Option<Instant>,
    pub(super) model_preview: ModelPreview,
    /// Accumulated reasoning time across the active turn's model exchanges.
    pub(super) turn_thinking_ms: u64,
    /// Wall-clock start of the active session for the HUD stopwatch (`⏱`).
    pub(super) session_started: Instant,
    /// Last `reasoning_effort` value confirmed by the settings pipeline;
    /// optimistic hot-switch writes roll back to it on error notices.
    pub(super) last_confirmed_effort: Option<String>,
}

impl BridgeState {
    pub(super) fn emit(&self, ev: UiEvent) {
        let _ = self.event_tx.send(ev);
    }

    pub(super) fn push_snapshot(&self) {
        let _ = self.snapshot_tx.send(self.snapshot.clone());
    }

    pub(super) fn set_phase(&mut self, phase: TurnPhase) {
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

    pub(super) fn emit_notice(&self, level: NoticeLevel, message: impl Into<String>) {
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
    pub(super) async fn handle_action(&mut self, action: UiAction) -> bool {
        match action {
            UiAction::SubmitInput { raw_text } => self.handle_submit(raw_text).await,
            UiAction::CancelActiveTurn => {
                // Keep pending replies until the executor has observed
                // cancellation. Releasing them here could commit a denial first.
                if self.snapshot.turn_phase != TurnPhase::Idle {
                    self.model_preview.cancel();
                    self.emit(UiEvent::ClearStreamingPreview);
                }
                let _ = self.controller.cancel_turn().await;
                if self.approvals.iter().any(|approval| approval.by_user) {
                    self.fail_close_turn_interactions("cancelled by operator");
                }
            }
            UiAction::ResolveApproval { id, decision } => self.resolve_approval(id, decision),
            UiAction::ResolveAskUser { id, answer } => self.resolve_ask_user(id, answer),
            UiAction::CancelAskUser { id } => self.cancel_ask_user(id),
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
            UiAction::CycleWorkMode => {
                let next = self.snapshot.work_mode.next();
                self.apply_work_mode(next).await;
            }
            UiAction::SetWorkMode(mode) => self.apply_work_mode(mode).await,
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

    async fn apply_work_mode(&mut self, mode: WorkMode) {
        self.snapshot.work_mode = mode;
        self.push_snapshot();
        if let Err(err) = self
            .controller
            .execute_slash(SlashCommand::Mode(Some(mode.as_str().to_owned())))
            .await
        {
            self.emit_notice(NoticeLevel::Warn, err.to_string());
        }
    }

    async fn sync_telemetry_counts(&mut self) {
        let snap = self.controller.collect_telemetry().await;
        self.snapshot.mcp_server_count = snap.tools_and_mcp.mcp_servers.len();
        self.snapshot.loaded_skills_count = snap.skills.loaded_count;
        self.snapshot.active_modules_count = snap.modules.enabled.len();
        self.snapshot.frontier_progress = snap
            .modules
            .frontier_progress
            .as_ref()
            .filter(|f| f.total > 0)
            .map(|f| (f.covered, f.total));
        self.snapshot.rules_count =
            count_project_rule_files(self.controller.workdir(), snap.context.project_rules_tokens);
        self.snapshot.session_elapsed_secs = self.session_started.elapsed().as_secs();
        self.push_snapshot();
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
        if delivered && matches!(decision, ApprovalDecision::AllowSession)
            && approval.tool_name != "switch_scenario"
        {
            self.session_allowed_tools.insert((approval.tool_name, approval.tier == ApprovalTier::HighRisk));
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

    fn cancel_ask_user(&mut self, id: u64) {
        let Some(idx) = self.ask_users.iter().position(|p| p.id == id) else {
            return;
        };
        let pending = self.ask_users.remove(idx);
        let _ = pending.reply.send(AskUserResponse {
            answered: false,
            answer: String::new(),
        });
        if self.snapshot.active_ask_user.as_ref().is_some_and(|p| p.id == id) {
            self.snapshot.active_ask_user = None;
        }
        self.emit(UiEvent::AskUserResolved { id, answered: false });
        if self.snapshot.turn_phase == TurnPhase::WaitingApproval {
            self.set_phase(self.pre_approval_phase);
        }
        self.push_snapshot();
    }

    pub(super) fn handle_hitl(&mut self, req: HitlUiRequest) {
        match req {
            HitlUiRequest::Approve { request, reply } => {
                let tier = classify_hitl_approval(&request);
                if request.tool_name != "switch_scenario"
                    && self.session_allowed_tools.contains(&(
                        request.tool_name.clone(), tier == ApprovalTier::HighRisk,
                    ))
                {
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
                if self.snapshot.work_mode == WorkMode::FullAccess {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("full-access-mode".to_owned()),
                    });
                    self.emit_notice(
                        NoticeLevel::Info,
                        format!(
                            "Auto-approved (Full Access): {}",
                            summarize_tool_target(&request.tool_name, &request.arguments)
                        ),
                    );
                    return;
                }
                if self.snapshot.work_mode == WorkMode::Auto
                    && tier == ApprovalTier::Standard
                    && request.tool_name != "switch_scenario"
                {
                    let _ = reply.send(ApprovalResponse {
                        approved: true,
                        note: Some("auto-mode-standard".to_owned()),
                    });
                    self.emit_notice(
                        NoticeLevel::Info,
                        format!(
                            "Auto-approved (Standard): {}",
                            summarize_tool_target(&request.tool_name, &request.arguments)
                        ),
                    );
                    return;
                }
                let id = self.next_hitl_id;
                self.next_hitl_id += 1;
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
                    tier,
                    by_user: request.agent_id.as_str() == "user",
                    reply,
                });
                self.snapshot.active_approval = Some(prompt.clone());
                self.set_phase(TurnPhase::WaitingApproval);
                self.emit(UiEvent::ApprovalRequested(prompt));
            }
            HitlUiRequest::AskUser { request, reply } => {
                let sandbox = request.question.starts_with("Sandbox ")
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "1) Allow once");
                let read_scope = qioqio_plugins::m10_safety_guard::parse_read_scope_approval_question(
                    &request.question,
                )
                .filter(|_| {
                    request
                        .options
                        .first()
                        .is_some_and(|option| option == "1) Allow once")
                });
                let high_risk_confirmation = request.high_risk
                    && request
                        .options
                        .first()
                        .is_some_and(|option| option == "y) Confirm Allow");
                let is_approval = sandbox || read_scope.is_some() || high_risk_confirmation;
                if (self.snapshot.work_mode == WorkMode::FullAccess && is_approval)
                    || (self.snapshot.work_mode == WorkMode::Auto
                        && !request.high_risk
                        && (sandbox || read_scope.is_some()))
                {
                    let _ = reply.send(AskUserResponse {
                        answered: true,
                        answer: request.options[0].clone(),
                    });
                    if let Some((tool, target)) = read_scope {
                        self.emit_notice(
                            NoticeLevel::Info,
                            format!("Auto-approved read ({tool}): {target}"),
                        );
                    }
                    return;
                }
                let id = self.next_hitl_id;
                self.next_hitl_id += 1;
                let prompt = AskUserPrompt {
                    id,
                    question: request.question.clone(),
                    options: request.options.clone(),
                    default_option: request.default_option.clone(),
                    high_risk: request.high_risk,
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

    pub(super) async fn handle_controller_event(&mut self, ev: ControllerEvent) {
        match ev {
            ControllerEvent::StatusChanged(state) => match state {
                RunUiState::Idle => {
                    // Approvals/ask-users are turn-scoped: if the turn ended
                    // while one was still bookkept here it is a ghost (e.g.
                    // the turn future was dropped mid-cancel) — fail-close it
                    // instead of leaving a resolvable ghost that could dial
                    // the phase back or grant a stale session scope.
                    self.model_preview = ModelPreview::default();
                    self.aggregator = ToolCallAggregator::default();
                    self.thinking_start = None;
                    for tool in &mut self.snapshot.tool_activity {
                        tool.running = 0;
                    }
                    self.snapshot.subagent_activity.retain(|agent| !agent.running);
                    self.fail_close_turn_interactions("turn ended");
                    self.set_phase(TurnPhase::Idle);
                    self.sync_telemetry_counts().await;
                }
                RunUiState::Running => {
                    if self.snapshot.turn_phase == TurnPhase::Idle {
                        // Fresh turn: reset per-turn reasoning accounting.
                        self.thinking_start = None;
                        self.turn_thinking_ms = 0;
                        self.snapshot.subagent_activity.clear();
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
                    if let SemanticBlock::ThinkingBlock { content, elapsed_ms, .. } = &mut block {
                        if elapsed_ms.is_none() && self.turn_thinking_ms > 0 {
                            *elapsed_ms = Some(self.turn_thinking_ms);
                        }
                        if !content.trim().is_empty() {
                            self.snapshot.has_foldable_output = true;
                            self.emit(UiEvent::OutputExpandable(ExpandableOutputEntry::new(
                                format!("thinking-{}", self.next_hitl_id),
                                ExpandableOutputKind::Thinking,
                                "Thinking",
                                content.clone(),
                                *elapsed_ms,
                                false,
                            )));
                            self.push_snapshot();
                        }
                    }
                    self.emit(UiEvent::CommitBlock(block));
                }
            }
            ControllerEvent::EventObserved(env) => self.handle_observed_event(&env),
            ControllerEvent::ModelStream { request_id, update } => {
                self.handle_model_stream(&request_id, update);
            }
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
                self.model_preview = ModelPreview::default();
                self.aggregator = ToolCallAggregator::default();
                self.thinking_start = None;
                self.snapshot.tool_activity.clear();
                self.snapshot.subagent_activity.clear();
                self.snapshot.todo_progress = None;
                self.snapshot.frontier_progress = None;
                self.snapshot.has_foldable_output = false;
                self.session_started = Instant::now();
                self.snapshot.session_elapsed_secs = 0;
                self.push_snapshot();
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
            ControllerEvent::ContextInspectorReady(data) => {
                self.emit(UiEvent::CommitBlock(SemanticBlock::ContextInspectorBlock(data)));
            }
            ControllerEvent::DiffReportReady(report) => {
                let summary = crate::interactive::git_diff::format_diff_summary_notice(&report);
                self.emit_notice(NoticeLevel::Info, summary);
                for block in crate::ui_core::semantic_blocks::parse_unified_diff_blocks(&report.raw_diff) {
                    self.emit(UiEvent::CommitBlock(block));
                }
            }
            ControllerEvent::TodoProgressUpdated(progress) => {
                self.snapshot.todo_progress = progress;
                self.push_snapshot();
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
            ControllerEvent::SettingsSynced { profile, .. } => {
                self.snapshot.scenario_id = profile.scenario.id.clone();
                self.last_confirmed_effort = self.snapshot.reasoning_effort.clone();
                self.snapshot.default_reasoning_effort = profile
                    .model
                    .reasoning_effort
                    .map(|e| format!("{e:?}").to_ascii_lowercase());
                self.sync_telemetry_counts().await;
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
            ControllerEvent::ModeChanged { mode, scenario_id, plan_active } => {
                self.snapshot.scenario_id = scenario_id.clone();
                self.snapshot.work_mode = if plan_active { WorkMode::Plan } else { mode.to_work_mode() };
                self.push_snapshot();
                let suffix = if plan_active { " (plan mode)" } else { "" };
                self.emit_notice(
                    NoticeLevel::Info,
                    tr(self.locale(), TextKey::UiModeChangedFmt)
                        .replace("{scenario}", &scenario_id)
                        .replace("{suffix}", suffix),
                );
            }
            ControllerEvent::ScenarioSwitched { to, reason, by_user, plan_active, .. } => {
                self.snapshot.scenario_id = to.clone();
                if plan_active {
                    self.snapshot.work_mode = WorkMode::Plan;
                } else if self.snapshot.work_mode == WorkMode::Plan {
                    self.snapshot.work_mode = WorkMode::Act;
                }
                self.sync_telemetry_counts().await;
                if !by_user {
                    self.emit_notice(NoticeLevel::Info, format!("⚡ Scenario → {to} ({reason})"));
                }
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
            | ControllerEvent::Osc52Sequence(_)
            | ControllerEvent::HostedTurnFinished(_) => {}
        }
    }

}

pub use crate::ui_core::controller_loop::UiController;
