//! Fullscreen split-pane interactive frontend powered by `iocraft` and `syntect`.
//!
//! # Architecture & Strict Boundaries
//! - Consumes `ui_core` one-way (`UiEvent`, `UiViewSnapshot`, `SemanticBlock`,
//!   `ComposerCore`) and emits user intent exclusively via `UiAction`.
//! - Enters a clean cleared screen (`AlternateScreen`) on startup and restores
//!   the terminal cleanly on exit.
//! - Splits the terminal into a virtualized, independently scrollable upper
//!   transcript pane ([`transcript_view::TranscriptPane`]) and a permanently
//!   docked bottom viewport (live streaming, `Ctrl+O` drawer, modals, upward
//!   `/` & `@` completion popup, dual-hairline composer, and `claude-hud`)
//!   that stays immovable while scrolling history.

pub mod approval_view;
pub mod banner;
pub mod blocks;
pub mod composer_view;
pub mod context_view;
pub mod diff;
pub mod drawer_view;
pub mod hud;
pub mod markdown;
pub mod theme;
pub mod transcript_view;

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
    ComposerCore, ExpandableOutputKind, NoticeLevel, OutputDrawerState, SemanticBlock,
    StreamingDelta, TurnPhase, UiAction, UiEvent, UiFrontend, UiViewSnapshot,
    WorkspaceFileCompleter,
};
use crate::ui_iocraft::approval_view::{
    ApprovalCardState, AskUserCardState, ConfirmCardState, render_approval_card,
    render_ask_user_card, render_confirm_card,
};
use crate::ui_iocraft::blocks::{
    ActiveToolEntry, LiveStreamView, render_detailed_transcript_bar, render_live_stream_element,
};
use crate::ui_iocraft::composer_view::{
    ComposerKeyOutcome, MAX_POPUP_VISIBLE, handle_composer_terminal_event, render_composer_element,
};
use crate::ui_iocraft::drawer_view::{
    DrawerKeyOutcome, drawer_content_width, drawer_max_body_lines_with_overhead,
    handle_drawer_key_with_width, render_output_drawer_with_overhead,
};
use crate::ui_iocraft::hud::{hud_line_count, render_hud_bar_with_state};
use crate::ui_iocraft::transcript_view::{
    TranscriptBuffer, TranscriptMouseOutcome, TranscriptPane, copy_to_system_clipboard,
    handle_transcript_scroll_key, render_block_to_canvas, render_block_to_canvas_with_options,
};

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

        // Fullscreen split-pane mode: clears the screen cleanly on launch,
        // captures mouse wheel for the upper transcript pane while keeping the
        // bottom Composer + claude-hud permanently docked, and restores the
        // terminal cleanly on exit.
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
        .fullscreen()
        .enable_mouse_capture()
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
    transcript: TranscriptBuffer,
    live: LiveStreamView,
    drawer: OutputDrawerState,
    approval: Option<ApprovalCardState>,
    ask_user: Option<AskUserCardState>,
    confirm: Option<ConfirmCardState>,
    last_assistant_markdown: Option<String>,
    local_hint: Option<String>,
    last_ctrl_c_idle: Option<Instant>,
    hud_elapsed_secs: u64,
    should_exit: bool,
}

#[component]
fn InlineChatApp(props: &InlineAppProps, mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let mut system = hooks.use_context_mut::<SystemContext>();
    let (stdout, _stderr) = hooks.use_output();
    let (term_w, term_h) = hooks.use_terminal_size();
    let width_atomic = hooks.use_const(|| Arc::new(AtomicUsize::new(80)));
    let rows_atomic = hooks.use_const(|| Arc::new(AtomicUsize::new(24)));
    let transcript_rows_atomic = hooks.use_const(|| Arc::new(AtomicUsize::new(16)));
    let current_width = if term_w == 0 {
        80
    } else {
        usize::from(term_w.max(24))
    };
    let current_rows = if term_h == 0 {
        24
    } else {
        usize::from(term_h.max(12))
    };
    width_atomic.store(current_width, Ordering::Relaxed);
    rows_atomic.store(current_rows, Ordering::Relaxed);

    let action_tx = props.action_tx.clone();
    let workdir = props.workdir.clone();
    let banner_workdir = workdir.clone();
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
        let mut transcript = TranscriptBuffer::default();
        let welcome = SemanticBlock::WelcomeBannerBlock {
            app_name: banner::APP_NAME.to_owned(),
            version: banner::APP_VERSION.to_owned(),
            workdir: banner::display_workdir(&banner_workdir),
            model_id: initial_snapshot.model_id.clone(),
            scenario_id: initial_snapshot.scenario_id.clone(),
        };
        let cw = TranscriptBuffer::content_width(current_width);
        let canvas = Arc::new(render_block_to_canvas(&welcome, cw));
        transcript.push_rendered(welcome, canvas, current_width);
        InlineUiState {
            snapshot: initial_snapshot,
            transcript,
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
    let mut composer_for_future = composer_state;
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
            let cw = TranscriptBuffer::content_width(w);
            let canvas = Arc::new(render_block_to_canvas(&notice, cw));
            ui_state_for_future
                .write()
                .transcript
                .push_rendered(notice, canvas, w);
        }

        if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty())
            && let Some(tx) = &action_tx_for_future
        {
            let _ = tx.send(UiAction::SubmitInput { raw_text: prompt });
        }

        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut thinking_started: Option<Instant> = None;
        let mut session_started = Instant::now();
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
                    let is_reset = matches!(ev, UiEvent::HistoryReset);
                    let became_idle = matches!(ev, UiEvent::TurnPhase(TurnPhase::Idle));
                    let should_stop = apply_ui_event(
                        ev,
                        &mut ui_state_for_future,
                        &stdout_for_future,
                        &width_for_future,
                        &mut thinking_started,
                    )
                    .await;
                    if is_reset {
                        session_started = Instant::now();
                        ui_state_for_future.write().hud_elapsed_secs = 0;
                    }
                    if became_idle
                        && let Some(next_prompt) = composer_for_future.write().pop_next_followup()
                        && let Some(tx) = &action_tx_for_future
                    {
                        let _ = tx.send(UiAction::SubmitInput { raw_text: next_prompt });
                    }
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
                    let (busy, prev_elapsed) = {
                        let st = ui_state_for_future.read();
                        (
                            !matches!(st.live.turn_phase, TurnPhase::Idle | TurnPhase::WaitingApproval),
                            st.hud_elapsed_secs,
                        )
                    };
                    let now_elapsed = session_started.elapsed().as_secs();
                    let clock_tick = if now_elapsed < 60 {
                        now_elapsed != prev_elapsed
                    } else {
                        now_elapsed / 60 != prev_elapsed / 60
                    };
                    if busy || clock_tick {
                        let mut st = ui_state_for_future.write();
                        if busy {
                            st.live.spinner_tick = st.live.spinner_tick.wrapping_add(1);
                            if let Some(started) = thinking_started {
                                st.live.thinking_elapsed_ms = started.elapsed().as_millis() as u64;
                            }
                        }
                        if clock_tick {
                            st.hud_elapsed_secs = now_elapsed;
                        }
                    }
                }
            }
        }
    });

    // Terminal input router (keys, mouse wheel scroll, bracketed paste, resize).
    let width_for_events = Arc::clone(&width_atomic);
    let rows_for_events = Arc::clone(&rows_atomic);
    let transcript_rows_for_events = Arc::clone(&transcript_rows_atomic);
    let action_tx_for_events = action_tx.clone();
    hooks.use_terminal_events(move |event| {
        if let TerminalEvent::Resize(cols, rows) = event {
            let new_w = usize::from(cols.max(24));
            let new_h = usize::from(rows.max(12));
            width_for_events.store(new_w, Ordering::Relaxed);
            rows_for_events.store(new_h, Ordering::Relaxed);
            ui_state.write().transcript.ensure_width(new_w);
            return;
        }

        // Mouse wheel scrolls ONLY the upper transcript pane (or open Ctrl+O drawer),
        // and left-click drag / double-click selects text in the transcript and
        // copies it straight to the system clipboard (OSC 52 + local clipboard).
        if let TerminalEvent::FullscreenMouse(mouse) = event {
            let vh = transcript_rows_for_events.load(Ordering::Relaxed).max(1);
            let total_w = width_for_events.load(Ordering::Relaxed).max(24);
            let is_wheel = matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            );
            let in_drawer =
                is_wheel && ui_state.read().drawer.is_open() && usize::from(mouse.row) >= vh;
            if in_drawer {
                let hud_extra = hud_line_count(&ui_state.read().snapshot).saturating_sub(1);
                let extra_rows =
                    composer_extra_rows(&composer_state.read()).saturating_add(hud_extra);
                let body_lines = drawer_max_body_lines_with_overhead(
                    rows_for_events.load(Ordering::Relaxed),
                    extra_rows,
                );
                let cw = drawer_content_width(total_w);
                let mut st = ui_state.write();
                if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    st.drawer.scroll_up_wrapped(3, body_lines, cw);
                } else {
                    st.drawer.scroll_down_wrapped(3, body_lines, cw);
                }
                return;
            }
            let outcome = {
                let mut st = ui_state.write();
                st.transcript
                    .handle_mouse(mouse, vh, total_w, copy_to_system_clipboard)
            };
            if let TranscriptMouseOutcome::Copied(chars) = outcome {
                ui_state.write().local_hint =
                    Some(format!("Copied selection ({chars} chars) to clipboard."));
            }
            return;
        }

        // Priority 1: active HITL Approval card.
        // Ignore KeyEventKind::Release across all modal & drawer handlers: iocraft
        // enables REPORT_EVENT_TYPES on Kitty-compatible terminals, so handling
        // Release would immediately re-trigger/close toggles like Ctrl+O.
        if let TerminalEvent::Key(ref key) = event
            && key.kind != KeyEventKind::Release
        {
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

            // Priority 3.5: open Ctrl+O inline inspection drawer navigation/close.
            if ui_state.read().drawer.is_open() {
                let hud_extra = hud_line_count(&ui_state.read().snapshot).saturating_sub(1);
                let extra_rows =
                    composer_extra_rows(&composer_state.read()).saturating_add(hud_extra);
                let body_lines = drawer_max_body_lines_with_overhead(
                    rows_for_events.load(Ordering::Relaxed),
                    extra_rows,
                );
                let content_width = drawer_content_width(width_for_events.load(Ordering::Relaxed));
                let drawer_outcome = {
                    let mut st = ui_state.write();
                    handle_drawer_key_with_width(&mut st.drawer, key, body_lines, content_width)
                };
                if drawer_outcome != DrawerKeyOutcome::PassThrough {
                    return;
                }
            }

            // Priority 3.6: copy/clear active transcript text selection on Ctrl+C / Esc.
            if ui_state.read().transcript.has_selection() {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
                    let mut st = ui_state.write();
                    if let Some(text) = st.transcript.extract_selected_text() {
                        let chars = text.chars().count();
                        copy_to_system_clipboard(&text);
                        st.local_hint =
                            Some(format!("Copied selection ({chars} chars) to clipboard."));
                    }
                    st.transcript.clear_selection();
                    return;
                }
                if key.code == KeyCode::Esc && composer_state.read().popup().is_none() {
                    ui_state.write().transcript.clear_selection();
                    return;
                }
            }

            // Priority 3.65: Esc quick-collapses Ctrl+O Detailed Transcript Mode
            // when idle with an empty composer and no popup/selection (Codex / Claude UX).
            if key.code == KeyCode::Esc
                && key.kind == KeyEventKind::Press
                && ui_state.read().transcript.is_expanded()
                && matches!(ui_state.read().live.turn_phase, TurnPhase::Idle)
                && composer_state.read().text().is_empty()
                && composer_state.read().popup().is_none()
            {
                let w = width_for_events.load(Ordering::Relaxed).max(24);
                let mut st = ui_state.write();
                st.transcript.set_expanded(false, w);
                st.live.detailed_transcript = false;
                st.local_hint = None;
                return;
            }

            // Priority 3.7: keyboard scrolling for upper transcript pane.
            let vh = transcript_rows_for_events.load(Ordering::Relaxed).max(1);
            let (comp_empty, searching, has_queued) = {
                let c = composer_state.read();
                (c.text().is_empty(), c.is_reverse_searching(), !c.queued_followups().is_empty())
            };
            let is_queue_recall = comp_empty
                && has_queued
                && key.code == KeyCode::Up
                && key.modifiers.contains(KeyModifiers::ALT);
            if !searching && !is_queue_recall {
                let scrolled = {
                    let mut st = ui_state.write();
                    handle_transcript_scroll_key(&mut st.transcript, key, vh, comp_empty)
                };
                if scrolled {
                    return;
                }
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
                st.transcript.clear_selection();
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
                st.transcript.scroll_to_bottom();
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
                let w = width_for_events.load(Ordering::Relaxed).max(24);
                let mut st = ui_state.write();
                st.live.expand_last_tool = false;
                st.drawer.close();
                let now_expanded = st.transcript.toggle_expanded(w);
                st.live.detailed_transcript = now_expanded;
                st.live.expandable_count = st.transcript.expandable_block_count();
                st.local_hint = None;
            }
            ComposerKeyOutcome::CopyLastCode => {
                let maybe_md = ui_state.read().last_assistant_markdown.clone();
                if let Some(md) = maybe_md {
                    let payload = crate::interactive::clipboard_notify::extract_last_fenced_code_block(&md)
                        .unwrap_or(md);
                    copy_to_system_clipboard(&payload);
                    ui_state.write().local_hint = Some("Copied to clipboard.".to_owned());
                }
            }
            ComposerKeyOutcome::CycleMode => {
                if let Some(tx) = &action_tx_for_events {
                    let _ = tx.send(UiAction::CycleWorkMode);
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

    let composer = composer_state.read();
    let mut hud_snap = st.snapshot.clone();
    hud_snap.session_elapsed_secs = hud_snap.session_elapsed_secs.max(st.hud_elapsed_secs);
    render_fullscreen_chat_layout(
        &st.transcript,
        Some(Arc::clone(&transcript_rows_atomic)),
        &st.live,
        Some(&st.drawer),
        st.approval.as_ref(),
        st.ask_user.as_ref(),
        st.confirm.as_ref(),
        &composer,
        &hud_snap,
        st.local_hint.as_deref(),
        current_width,
        current_rows,
    )
}

/// Renders the fullscreen split-pane layout:
/// upper virtualized scrollable [`TranscriptPane`] (`flex_grow: 1`) +
/// permanently bottom-docked Composer & `claude-hud` viewport.
#[allow(clippy::too_many_arguments)]
pub fn render_fullscreen_chat_layout(
    transcript: &TranscriptBuffer,
    viewport_rows_out: Option<Arc<AtomicUsize>>,
    live: &LiveStreamView,
    drawer: Option<&OutputDrawerState>,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
    term_rows: usize,
) -> AnyElement<'static> {
    let w = width.max(24);
    let h = term_rows.max(12);
    let bottom_el = render_bottom_viewport_with_drawer(
        live, drawer, approval, ask_user, confirm, composer, snapshot, local_hint, w, h,
    );
    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32, height: h as u32) {
            TranscriptPane(
                canvases: transcript.canvases_snapshot(),
                scroll_from_bottom: transcript.scroll_from_bottom(),
                selection: transcript.selection(),
                viewport_rows_out: viewport_rows_out,
            )
            #(bottom_el)
        }
    }
    .into_any()
}

/// Renders the fixed-order bottom dynamic viewport (drawer closed/omitted).
#[allow(clippy::too_many_arguments)]
pub fn render_bottom_viewport(
    live: &LiveStreamView,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
) -> AnyElement<'static> {
    render_bottom_viewport_with_drawer(
        live, None, approval, ask_user, confirm, composer, snapshot, local_hint, width, 40,
    )
}

fn composer_extra_rows(composer: &ComposerCore) -> usize {
    let draft_extra = composer.text().split('\n').count().saturating_sub(1);
    let popup_rows = composer
        .popup()
        .map(|p| p.items.len().min(MAX_POPUP_VISIBLE).saturating_add(1))
        .unwrap_or(0);
    draft_extra.saturating_add(popup_rows)
}

/// Renders the fixed-order bottom dynamic viewport:
/// `[Live streaming output] -> [Inline Ctrl+O output drawer (when open)] ->
/// [Inline approval/prompt bar (when active)] ->
/// [/ or @ completion popup (above composer)] ->
/// [Bottom-anchored Composer] -> [claude-hud multi-line live HUD]`.
#[allow(clippy::too_many_arguments)]
pub fn render_bottom_viewport_with_drawer(
    live: &LiveStreamView,
    drawer: Option<&OutputDrawerState>,
    approval: Option<&ApprovalCardState>,
    ask_user: Option<&AskUserCardState>,
    confirm: Option<&ConfirmCardState>,
    composer: &ComposerCore,
    snapshot: &UiViewSnapshot,
    local_hint: Option<&str>,
    width: usize,
    term_rows: usize,
) -> AnyElement<'static> {
    let w = width.max(24);
    let live_el = render_live_stream_element(live, w);
    let is_busy = !matches!(live.turn_phase, TurnPhase::Idle);
    let drawer_open = drawer.is_some_and(OutputDrawerState::is_open);
    let extra_rows = composer_extra_rows(composer)
        .saturating_add(usize::from(local_hint.is_some()))
        .saturating_add(hud_line_count(snapshot).saturating_sub(1));
    let drawer_el =
        drawer.and_then(|d| render_output_drawer_with_overhead(d, w, term_rows, extra_rows));

    let modal_el: Option<AnyElement<'static>> = if let Some(card) = approval {
        Some(render_approval_card(card, w))
    } else if let Some(card) = ask_user {
        Some(render_ask_user_card(card, w))
    } else {
        confirm.map(|card| render_confirm_card(card, w))
    };

    let composer_el = render_composer_element(composer, w, local_hint, is_busy);
    let detail_bar_el = (live.detailed_transcript && !drawer_open)
        .then(|| render_detailed_transcript_bar(live.expandable_count, w));
    let hud_el = render_hud_bar_with_state(
        snapshot,
        drawer_open || live.detailed_transcript,
        live.spinner_tick,
        snapshot.session_elapsed_secs,
        w,
    );

    element! {
        View(flex_direction: FlexDirection::Column, width: w as u32) {
            #(live_el)
            #(drawer_el)
            #(modal_el)
            #(detail_bar_el)
            #(composer_el)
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
            let (expanded, full_tool_output) = {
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
                (
                    st.transcript.is_expanded(),
                    st.transcript.full_tool_output_for(&block),
                )
            };
            let cw = TranscriptBuffer::content_width(w);
            let block_for_render = block.clone();
            let canvas = tokio::task::spawn_blocking(move || {
                Arc::new(render_block_to_canvas_with_options(
                    &block_for_render,
                    cw,
                    expanded,
                    full_tool_output.as_deref(),
                ))
            })
            .await
            .ok();
            if let Some(canvas) = canvas {
                let mut st = ui_state.write();
                st.transcript.push_rendered(block, canvas, w);
                st.live.expandable_count = st.transcript.expandable_block_count();
            }
            false
        }
        UiEvent::OutputExpandable(entry) => {
            let mut st = ui_state.write();
            if entry.kind == ExpandableOutputKind::ToolCall {
                st.transcript
                    .record_full_tool_output(entry.id.clone(), entry.full_content.clone());
            }
            st.drawer.push(entry);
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
            let notice = SemanticBlock::SystemNoticeBlock {
                level: NoticeLevel::Info,
                message: "session reset".to_owned(),
            };
            let cw = TranscriptBuffer::content_width(w);
            let canvas = Arc::new(render_block_to_canvas(&notice, cw));
            let mut st = ui_state.write();
            st.live = LiveStreamView::default();
            st.drawer.clear();
            st.transcript.clear();
            st.transcript.push_rendered(notice, canvas, w);
            false
        }
        UiEvent::Shutdown => {
            ui_state.write().should_exit = true;
            true
        }
    }
}
