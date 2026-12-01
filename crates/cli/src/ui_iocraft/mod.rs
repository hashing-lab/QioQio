//! Claude Code / `pi` style Inline Streaming frontend powered by `iocraft` and `syntect`.
//!
//! # Architecture & Strict Boundaries
//! - Consumes `ui_core` one-way (`UiEvent`, `UiViewSnapshot`, `SemanticBlock`,
//!   `ComposerCore`) and emits user intent exclusively via `UiAction`.
//! - **Never enters `AlternateScreen`** and **never enables `MouseCapture`**,
//!   preserving native terminal scrollback, inertial trackpad scrolling,
//!   drag-select copy, and full scrollback persistence after exit.
//! - Committed [`SemanticBlock`]s are rendered offscreen at the live terminal
//!   width and pushed above the dynamic viewport via `iocraft`'s `use_output()`.
//! - The bottom live viewport stays minimal height: live streaming progress,
//!   active HITL approval / confirm / ask-user card (or dual-hairline composer
//!   with floating `/` & `@` popup), and single-line minimal HUD.

pub mod approval_view;
pub mod blocks;
pub mod composer_view;
pub mod diff;
pub mod hud;
pub mod markdown;
pub mod theme;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use iocraft::prelude::*;
use tokio::sync::{mpsc, watch};

use crate::i18n::Locale;
use crate::interactive::log_sink::LogSinkGuard;
use crate::ui_core::{
    ComposerCore, NoticeLevel, SemanticBlock, StreamingDelta, TurnPhase, UiAction, UiEvent,
    UiFrontend, UiViewSnapshot, WorkspaceFileCompleter,
};
use crate::ui_iocraft::approval_view::{
    ApprovalCardState, AskUserCardState, ConfirmCardState, render_approval_card,
    render_ask_user_card, render_confirm_card,
};
use crate::ui_iocraft::blocks::{
    ActiveToolEntry, LiveStreamView, render_live_stream_element, render_semantic_block,
};
use crate::ui_iocraft::composer_view::{
    ComposerKeyOutcome, handle_composer_terminal_event, render_composer_element,
};
use crate::ui_iocraft::hud::render_hud_bar;
use crate::ui_iocraft::theme::{COLOR_DIM, hairline, render_element_to_ansi};

/// Inline streaming `iocraft` frontend implementing [`UiFrontend`].
pub struct IocraftFrontend {
    workdir: PathBuf,
    locale: Locale,
    initial_prompt: Option<String>,
    auto_setup_hint: bool,
    _log_guard: Option<LogSinkGuard>,
}

impl IocraftFrontend {
    /// Creates a new inline streaming frontend for interactive `chat`.
    pub fn new(
        workdir: PathBuf,
        locale: Locale,
        initial_prompt: Option<String>,
        auto_setup_hint: bool,
        log_guard: Option<LogSinkGuard>,
    ) -> Self {
        Self {
            workdir,
            locale,
            initial_prompt,
            auto_setup_hint,
            _log_guard: log_guard,
        }
    }
}

#[async_trait]
impl UiFrontend for IocraftFrontend {
    async fn run(
        self: Box<Self>,
        action_tx: mpsc::UnboundedSender<UiAction>,
        event_rx: mpsc::UnboundedReceiver<UiEvent>,
        snapshot_rx: watch::Receiver<UiViewSnapshot>,
    ) -> Result<()> {
        let inner = *self;
        // Pre-warm syntect syntax/theme tables off the UI thread so the first
        // fenced code block never stalls the inline render loop.
        drop(tokio::task::spawn_blocking(
            crate::ui_iocraft::markdown::warmup_syntect,
        ));
        let initial_snapshot = snapshot_rx.borrow().clone();
        let channels = Arc::new(Mutex::new(Some(InlineChannels {
            event_rx,
            snapshot_rx,
        })));

        // Zero-Fullscreen / Zero-MouseCapture iron law:
        // Never call `.fullscreen()` or `.enable_mouse_capture()`.
        // Bracketed paste IS enabled so large pastes fold into pills cleanly.
        element! {
            InlineChatApp(
                action_tx: Some(action_tx),
                channels: Some(channels),
                initial_snapshot: initial_snapshot,
                workdir: inner.workdir,
                locale: inner.locale,
                initial_prompt: inner.initial_prompt,
                auto_setup_hint: inner.auto_setup_hint,
            )
        }
        .render_loop()
        .enable_bracketed_paste()
        .ignore_ctrl_c()
        .await?;

        Ok(())
    }
}

struct InlineChannels {
    event_rx: mpsc::UnboundedReceiver<UiEvent>,
    snapshot_rx: watch::Receiver<UiViewSnapshot>,
}

#[derive(Default, Props)]
struct InlineAppProps {
    action_tx: Option<mpsc::UnboundedSender<UiAction>>,
    channels: Option<Arc<Mutex<Option<InlineChannels>>>>,
    initial_snapshot: UiViewSnapshot,
    workdir: PathBuf,
    locale: Locale,
    initial_prompt: Option<String>,
    auto_setup_hint: bool,
}

#[derive(Default)]
struct InlineUiState {
    snapshot: UiViewSnapshot,
    live: LiveStreamView,
    approval: Option<ApprovalCardState>,
    ask_user: Option<AskUserCardState>,
    confirm: Option<ConfirmCardState>,
    last_assistant_markdown: Option<String>,
    local_hint: Option<String>,
    last_ctrl_c_idle: Option<Instant>,
    should_exit: bool,
}

#[component]
fn InlineChatApp(props: &InlineAppProps, mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let mut system = hooks.use_context_mut::<SystemContext>();
    let (stdout, _stderr) = hooks.use_output();
    let (term_w, _term_h) = hooks.use_terminal_size();
    let width_atomic = hooks.use_const(|| Arc::new(AtomicUsize::new(80)));
    let current_width = usize::from(term_w.max(24));
    width_atomic.store(current_width, Ordering::Relaxed);

    let action_tx = props.action_tx.clone();
    let workdir = props.workdir.clone();
    let locale = props.locale;
    let initial_snapshot = props.initial_snapshot.clone();
    let initial_prompt = props.initial_prompt.clone();
    let auto_setup_hint = props.auto_setup_hint;
    let channels_arc = props.channels.clone();

    let mut composer_state = hooks.use_state(move || {
        let completer = Arc::new(WorkspaceFileCompleter::new(workdir));
        ComposerCore::new_localized(locale).with_file_completer(completer)
    });

    let mut ui_state = hooks.use_state(move || {
        let initial_phase = initial_snapshot.turn_phase;
        InlineUiState {
            snapshot: initial_snapshot,
            live: LiveStreamView {
                turn_phase: initial_phase,
                ..LiveStreamView::default()
            },
            ..InlineUiState::default()
        }
    });

    // Background async driver: consumes UiEvent + UiViewSnapshot + 100ms spinner tick.
    let width_for_future = Arc::clone(&width_atomic);
    let action_tx_for_future = action_tx.clone();
    let stdout_for_future = stdout.clone();
    let mut ui_state_for_future = ui_state;
    hooks.use_future(async move {
        let taken = channels_arc
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut g| g.take()));
        let Some(InlineChannels {
            mut event_rx,
            snapshot_rx,
        }) = taken
        else {
            return;
        };

        if auto_setup_hint {
            let notice = SemanticBlock::SystemNoticeBlock {
                level: NoticeLevel::Info,
                message: "No config found yet. Type /setup to configure provider & model, or /help for commands.".to_owned(),
            };
            let w = width_for_future.load(Ordering::Relaxed);
            let mut el = render_semantic_block(&notice, w, false);
            stdout_for_future.println(render_element_to_ansi(&mut el, w));
        }

        if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty())
            && let Some(tx) = &action_tx_for_future
        {
            let _ = tx.send(UiAction::SubmitInput { raw_text: prompt });
        }

        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut thinking_started: Option<Instant> = None;
        let mut snapshot_rx = Some(snapshot_rx);

        loop {
            let snap_fut = async {
                match snapshot_rx.as_mut() {
                    Some(rx) => rx.changed().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                maybe_ev = event_rx.recv() => {
                    let Some(ev) = maybe_ev else {
                        ui_state_for_future.write().should_exit = true;
                        break;
                    };
                    let should_stop = apply_ui_event(
                        ev,
                        &mut ui_state_for_future,
                        &stdout_for_future,
                        &width_for_future,
                        &mut thinking_started,
                    )
                    .await;
                    if should_stop {
                        break;
                    }
                }
                changed = snap_fut => {
                    if changed.is_err() {
                        // Snapshot sender dropped (session shutting down); disable this
                        // branch so `event_rx` still drains `UiEvent::Shutdown` cleanly.
                        snapshot_rx = None;
                        continue;
                    }
                    let Some(rx) = snapshot_rx.as_ref() else {
                        continue;
                    };
                    let snap = rx.borrow().clone();
                    let mut st = ui_state_for_future.write();
                    // Note: `st.live.turn_phase` is driven strictly in FIFO order
                    // by `UiEvent::TurnPhase` on `event_rx`; letting the latest-only
                    // `watch` snapshot overwrite it would jump ahead of pending
                    // `CommitBlock`s and flicker Idle <-> Generating.
                    if snap.active_approval.is_none() {
                        st.approval = None;
                    } else if st.approval.as_ref().map(|a| a.prompt.id) != snap.active_approval.as_ref().map(|a| a.id)
                        && let Some(p) = snap.active_approval.clone()
                    {
                        st.approval = Some(ApprovalCardState::new(p));
                    }
                    if snap.active_ask_user.is_none() {
                        st.ask_user = None;
                    } else if st.ask_user.as_ref().map(|a| a.prompt.id) != snap.active_ask_user.as_ref().map(|a| a.id)
                        && let Some(p) = snap.active_ask_user.clone()
                    {
                        st.ask_user = Some(AskUserCardState::new(p));
                    }
                    if snap.active_confirm.is_none() {
                        st.confirm = None;
                    } else if st.confirm.as_ref().map(|c| c.prompt.id) != snap.active_confirm.as_ref().map(|c| c.id)
                        && let Some(p) = snap.active_confirm.clone()
                    {
                        st.confirm = Some(ConfirmCardState::new(p));
                    }
                    st.snapshot = snap;
                }
                _ = tick.tick() => {
                    let busy = !matches!(
                        ui_state_for_future.read().live.turn_phase,
                        TurnPhase::Idle | TurnPhase::WaitingApproval
                    );
                    if busy {
                        let mut st = ui_state_for_future.write();
                        st.live.spinner_tick = st.live.spinner_tick.wrapping_add(1);
                        if let Some(started) = thinking_started {
                            st.live.thinking_elapsed_ms = started.elapsed().as_millis() as u64;
                        }
                    }
                }
            }
        }
    });

    // Terminal input router (keys, bracketed paste, resize).
    let width_for_events = Arc::clone(&width_atomic);
    let action_tx_for_events = action_tx.clone();
    let stdout_for_events = stdout.clone();
    hooks.use_terminal_events(move |event| {
        if let TerminalEvent::Resize(cols, _) = event {
            width_for_events.store(usize::from(cols.max(24)), Ordering::Relaxed);
            return;
        }

        // Priority 1: active HITL Approval card.
        if let TerminalEvent::Key(ref key) = event {
            let mut resolved_approval: Option<(u64, crate::ui_core::ApprovalDecision)> = None;
            let mut handled_modal = false;
            {
                let mut st = ui_state.write();
                if let Some(card) = st.approval.as_mut() {
                    handled_modal = true;
                    let id = card.prompt.id;
                    if let Some(decision) = card.handle_key(key) {
                        resolved_approval = Some((id, decision));
                        st.approval = None;
                    }
                }
            }
            if handled_modal {
                if let Some((id, decision)) = resolved_approval
                    && let Some(tx) = &action_tx_for_events
                {
                    let _ = tx.send(UiAction::ResolveApproval { id, decision });
                }
                return;
            }

            // Priority 2: active AskUser prompt.
            let mut resolved_ask: Option<(u64, Option<String>)> = None;
            {
                let mut st = ui_state.write();
                if let Some(card) = st.ask_user.as_mut() {
                    handled_modal = true;
                    let id = card.prompt.id;
                    if let Some(answer_opt) = card.handle_key(key) {
                        resolved_ask = Some((id, answer_opt));
                        st.ask_user = None;
                    }
                }
            }
            if handled_modal {
                if let Some((id, answer_opt)) = resolved_ask
                    && let Some(tx) = &action_tx_for_events
                {
                    match answer_opt {
                        Some(answer) => {
                            let _ = tx.send(UiAction::ResolveAskUser { id, answer });
                        }
                        None => {
                            let _ = tx.send(UiAction::CancelActiveTurn);
                        }
                    }
                }
                return;
            }

            // Priority 3: active Confirm prompt (settings diff / distill / curate / repair).
            let mut resolved_confirm: Option<(u64, bool)> = None;
            {
                let mut st = ui_state.write();
                if let Some(card) = st.confirm.as_mut() {
                    handled_modal = true;
                    let id = card.prompt.id;
                    if let Some(accept) = card.handle_key(key) {
                        resolved_confirm = Some((id, accept));
                        st.confirm = None;
                    }
                }
            }
            if handled_modal {
                if let Some((id, accept)) = resolved_confirm
                    && let Some(tx) = &action_tx_for_events
                {
                    let _ = tx.send(UiAction::ResolveConfirm { id, accept });
                }
                return;
            }
        }

        // Priority 4: standard composer input & bracketed paste.
        let is_busy = !matches!(ui_state.read().live.turn_phase, TurnPhase::Idle);
        let outcome = {
            let mut composer = composer_state.write();
            handle_composer_terminal_event(&mut composer, &event, is_busy)
        };
        match outcome {
            ComposerKeyOutcome::None => {}
            ComposerKeyOutcome::Handled => {
                let mut st = ui_state.write();
                st.local_hint = None;
                st.last_ctrl_c_idle = None;
            }
            ComposerKeyOutcome::PasteFolded { label, raw_text } => {
                let mut st = ui_state.write();
                st.local_hint = None;
                st.last_ctrl_c_idle = None;
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::RegisterPaste { label, raw_text });
                }
            }
            ComposerKeyOutcome::Submit { display_raw } => {
                let mut st = ui_state.write();
                st.local_hint = None;
                st.last_ctrl_c_idle = None;
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::SubmitInput {
                        raw_text: display_raw,
                    });
                }
            }
            ComposerKeyOutcome::CancelTurn => {
                ui_state.write().last_ctrl_c_idle = None;
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::CancelActiveTurn);
                }
            }
            ComposerKeyOutcome::ToggleExpandTool => {
                let mut st = ui_state.write();
                st.live.expand_last_tool = !st.live.expand_last_tool;
            }
            ComposerKeyOutcome::CopyLastCode => {
                let maybe_md = ui_state.read().last_assistant_markdown.clone();
                if let Some(md) = maybe_md {
                    let payload = crate::interactive::clipboard_notify::extract_last_fenced_code_block(&md)
                        .unwrap_or(md);
                    let seq = crate::interactive::clipboard_notify::encode_osc52(&payload);
                    stdout_for_events.print(seq);
                    ui_state.write().local_hint = Some("Copied to clipboard (OSC 52).".to_owned());
                }
            }
            ComposerKeyOutcome::CycleMode => {
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::SubmitInput {
                        raw_text: "/mode next".to_owned(),
                    });
                }
            }
            ComposerKeyOutcome::CtrlCIdleEmpty => {
                let now = Instant::now();
                let mut st = ui_state.write();
                let should_quit = st
                    .last_ctrl_c_idle
                    .is_some_and(|prev| now.duration_since(prev) <= Duration::from_millis(1_500));
                if should_quit {
                    if let Some(tx) = &action_tx_for_events {
                        let _ = tx.send(UiAction::Quit);
                    }
                    st.should_exit = true;
                } else {
                    st.last_ctrl_c_idle = Some(now);
                    st.local_hint = Some("Press Ctrl+C again within 1.5s to exit.".to_owned());
                }
            }
            ComposerKeyOutcome::Quit => {
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::Quit);
                }
                ui_state.write().should_exit = true;
            }
            ComposerKeyOutcome::LocalHint(msg) => {
                ui_state.write().local_hint = Some(msg);
            }
        }
    });

    let st = ui_state.read();
    if st.should_exit {
        system.exit();
        return element!(View).into_any();
    }

    let live_el = render_live_stream_element(&st.live, current_width);
    let is_busy = !matches!(st.live.turn_phase, TurnPhase::Idle);

    let interaction_el: AnyElement<'static> = if let Some(card) = &st.approval {
        render_approval_card(card, current_width)
    } else if let Some(card) = &st.ask_user {
        render_ask_user_card(card, current_width)
    } else if let Some(card) = &st.confirm {
        render_confirm_card(card, current_width)
    } else {
        let composer = composer_state.read();
        render_composer_element(&composer, current_width, st.local_hint.as_deref(), is_busy)
    };

    let hud_el = render_hud_bar(&st.snapshot, current_width);

    element! {
        View(flex_direction: FlexDirection::Column, width: current_width as u32) {
            #(live_el)
            #(interaction_el)
            #(hud_el)
        }
    }
    .into_any()
}

async fn apply_ui_event(
    ev: UiEvent,
    ui_state: &mut State<InlineUiState>,
    stdout: &StdoutHandle,
    width_atomic: &AtomicUsize,
    thinking_started: &mut Option<Instant>,
) -> bool {
    let w = width_atomic.load(Ordering::Relaxed).max(24);
    match ev {
        UiEvent::CommitBlock(block) => {
            {
                let mut st = ui_state.write();
                match &block {
                    SemanticBlock::ThinkingBlock { .. } => {
                        st.live.thinking_text.clear();
                        *thinking_started = None;
                    }
                    SemanticBlock::AssistantMarkdownBlock { markdown_raw } => {
                        st.live.streaming_markdown.clear();
                        st.last_assistant_markdown = Some(markdown_raw.clone());
                    }
                    SemanticBlock::ToolCallBlock { call_id, .. } => {
                        st.live.active_tools.retain(|t| t.call_id != *call_id);
                        st.live.last_tool_block = Some(block.clone());
                    }
                    _ => {}
                }
            }
            let rendered = tokio::task::spawn_blocking(move || {
                let mut el = render_semantic_block(&block, w, false);
                render_element_to_ansi(&mut el, w)
            })
            .await
            .unwrap_or_default();
            if !rendered.is_empty() {
                stdout.println(rendered);
            }
            false
        }
        UiEvent::StreamingDelta(delta) => {
            let mut st = ui_state.write();
            match delta {
                StreamingDelta::ThinkingDelta(chunk) => {
                    thinking_started.get_or_insert_with(Instant::now);
                    st.live.thinking_text.push_str(&chunk);
                }
                StreamingDelta::TextDelta(chunk) => {
                    st.live.streaming_markdown.push_str(&chunk);
                }
                StreamingDelta::ToolCallProgress {
                    call_id,
                    tool_name,
                    concise_title,
                } => {
                    if let Some(existing) = st.live.active_tools.iter_mut().find(|t| t.call_id == call_id)
                    {
                        existing.concise_title = concise_title;
                    } else {
                        st.live.active_tools.push(ActiveToolEntry {
                            call_id,
                            tool_name,
                            concise_title,
                        });
                    }
                }
            }
            false
        }
        UiEvent::TurnPhase(phase) => {
            let mut st = ui_state.write();
            st.live.turn_phase = phase;
            match phase {
                TurnPhase::Thinking => {
                    thinking_started.get_or_insert_with(Instant::now);
                }
                TurnPhase::Idle => {
                    *thinking_started = None;
                    st.live.thinking_elapsed_ms = 0;
                    st.live.thinking_text.clear();
                    st.live.streaming_markdown.clear();
                    st.live.active_tools.clear();
                }
                _ => {}
            }
            false
        }
        UiEvent::ApprovalRequested(prompt) => {
            let notif = crate::interactive::clipboard_notify::format_osc9_and_bell(
                "qioqio-harness",
                &format!("Approval required: {}", prompt.tool_name),
            );
            ui_state.write().approval = Some(ApprovalCardState::new(prompt));
            stdout.print(notif);
            false
        }
        UiEvent::ApprovalResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.approval.as_ref().is_some_and(|a| a.prompt.id == id) {
                st.approval = None;
            }
            false
        }
        UiEvent::AskUser(prompt) => {
            ui_state.write().ask_user = Some(AskUserCardState::new(prompt));
            false
        }
        UiEvent::AskUserResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.ask_user.as_ref().is_some_and(|a| a.prompt.id == id) {
                st.ask_user = None;
            }
            false
        }
        UiEvent::ConfirmRequested(prompt) => {
            ui_state.write().confirm = Some(ConfirmCardState::new(prompt));
            false
        }
        UiEvent::ConfirmResolved { id, .. } => {
            let mut st = ui_state.write();
            if st.confirm.as_ref().is_some_and(|c| c.prompt.id == id) {
                st.confirm = None;
            }
            false
        }
        UiEvent::HistoryReset => {
            {
                let mut st = ui_state.write();
                st.live = LiveStreamView::default();
            }
            let mut divider = element! {
                View(flex_direction: FlexDirection::Row) {
                    Text(content: format!("{} session reset ", hairline(4)), color: COLOR_DIM)
                }
            }
            .into_any();
            stdout.println(render_element_to_ansi(&mut divider, w));
            false
        }
        UiEvent::Shutdown => {
            ui_state.write().should_exit = true;
            true
        }
    }
}
