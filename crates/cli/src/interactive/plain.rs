use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use rustyline::error::ReadlineError;
use tokio::sync::{mpsc, oneshot};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::bang_exec::parse_bang_command;
use crate::interactive::clipboard_notify::format_osc9_and_bell;
use crate::interactive::controller::{
    ControllerEvent, InteractiveSessionController, RunUiState, TranscriptKind,
};
use crate::interactive::distill::format_distill_preview_plain;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, InterceptionKind, format_interception_banner_plain,
};
use crate::interactive::onboarding;
use crate::interactive::plain_io::{
    RustylineReader, handle_plain_hitl, print_transcript_entry, truncate_single_line,
};
pub use crate::interactive::plain_io::{
    HitlReadOutcome, PlainInputDriver, PlainLineReader, SlashHelper, complete_slash_candidates,
    format_ask_user_prompt, format_hitl_approval_prompt, parse_approval_response,
    parse_ask_user_response,
};
use crate::interactive::rewind::{RewindMode, format_rewind_timeline_plain};
use crate::interactive::session_ops::format_session_picker_plain;
use crate::interactive::settings::format_nl_diff_text;
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};

pub(crate) struct InterruptWatcher {
    #[cfg(unix)]
    sigint: tokio::signal::unix::Signal,
}

impl InterruptWatcher {
    fn new() -> Result<Self> {
        #[cfg(unix)]
        {
            let sigint =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
            Ok(Self { sigint })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    pub(crate) async fn recv(&mut self) {
        #[cfg(unix)]
        {
            let _ = self.sigint.recv().await;
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

struct PlainLoopState {
    bootstrapped: bool,
    running: bool,
    active_locale: Locale,
    bell_on_idle: bool,
    pending_interception: Option<InterceptionBanner>,
}

/// Runs the production `--ui plain` REPL over `rustyline` (`Behavior::Stdio`).
pub async fn run_plain(
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    initial_prompt: Option<String>,
) -> Result<()> {
    run_plain_with_setup(controller, event_rx, hitl_rx, initial_prompt, false).await
}

/// Runs `--ui plain` with optional first-run auto-setup when running in an interactive TTY.
pub async fn run_plain_with_setup(
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    initial_prompt: Option<String>,
    auto_setup: bool,
) -> Result<()> {
    let reader = RustylineReader::new(Some(controller.workdir().to_path_buf()))?;
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    run_plain_with_driver_and_setup(
        controller,
        event_rx,
        hitl_rx,
        driver,
        initial_prompt,
        is_tty,
        auto_setup,
    )
    .await
}

/// Testable async REPL loop driven by any `PlainInputDriver`.
pub async fn run_plain_with_driver(
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    driver: PlainInputDriver,
    initial_prompt: Option<String>,
    is_tty: bool,
) -> Result<()> {
    run_plain_with_driver_and_setup(
        controller,
        event_rx,
        hitl_rx,
        driver,
        initial_prompt,
        is_tty,
        false,
    )
    .await
}

/// Testable async REPL loop driven by any `PlainInputDriver` with optional first-run auto-setup.
pub async fn run_plain_with_driver_and_setup(
    controller: InteractiveSessionController,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    mut hitl_rx: mpsc::Receiver<HitlUiRequest>,
    driver: PlainInputDriver,
    initial_prompt: Option<String>,
    is_tty: bool,
    auto_setup: bool,
) -> Result<()> {
    let mut sigint = InterruptWatcher::new()?;
    let mut loop_state = PlainLoopState {
        bootstrapped: false,
        running: false,
        active_locale: controller.locale(),
        bell_on_idle: true,
        pending_interception: None,
    };
    let mut initial_quit = false;

    if let Some(prompt) = initial_prompt
        && !prompt.trim().is_empty()
    {
        if let Some(Ok(_)) = parse_bang_command(&prompt) {
            loop_state.running = true;
        } else {
            match parse_slash_command_localized(&prompt, loop_state.active_locale) {
                Ok(None) => loop_state.running = true,
                Ok(Some(SlashCommand::Quit)) => initial_quit = true,
                Ok(Some(_)) | Err(_) => {}
            }
        }
    }

    while let Ok(ev) = event_rx.try_recv() {
        if handle_plain_event(ev, &controller, &mut loop_state) {
            return Ok(());
        }
    }
    loop_state.bootstrapped = true;

    if initial_quit {
        let _ = controller.shutdown().await;
        drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
        return Ok(());
    }

    if auto_setup {
        if let Err(err) =
            onboarding::run_setup_in_plain(&driver, &controller, &mut loop_state.active_locale).await
        {
            println!("[error] {err}");
            let _ = io::stdout().flush();
        }
        drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
    }

    let idle_prompt = if is_tty { "qioqio> " } else { "" };
    let mut stdin_eof = false;
    let mut last_idle_interrupt: Option<Instant> = None;
    let mut pending_read: Option<oneshot::Receiver<rustyline::Result<String>>> = None;

    loop {
        if loop_state.running {
            tokio::select! {
                maybe_ev = event_rx.recv() => {
                    match maybe_ev {
                        Some(ev) => {
                            if handle_plain_event(ev, &controller, &mut loop_state) {
                                return Ok(());
                            }
                            if loop_state.pending_interception.as_ref().is_some_and(|b| b.kind == InterceptionKind::ScopedNetProxy)
                                && !stdin_eof
                                && resolve_plain_net_interception(
                                    &driver, &controller, &mut event_rx, &mut loop_state, &mut sigint, &mut stdin_eof,
                                ).await
                            {
                                return Ok(());
                            }
                        }
                        None => return Ok(()),
                    }
                }
                maybe_hitl = hitl_rx.recv() => {
                    let Some(req) = maybe_hitl else {
                        continue;
                    };
                    while let Ok(ev) = event_rx.try_recv() {
                        if handle_plain_event(ev, &controller, &mut loop_state) {
                            return Ok(());
                        }
                    }
                    if loop_state.bell_on_idle {
                        print!(
                            "{}",
                            format_osc9_and_bell(
                                "qioqio-harness",
                                tr(loop_state.active_locale, TextKey::NotifyHitlNeeded),
                            )
                        );
                        let _ = io::stdout().flush();
                    }
                    handle_plain_hitl(
                        req,
                        &driver,
                        &controller,
                        &mut sigint,
                        &mut stdin_eof,
                    ).await;
                }
                _ = sigint.recv() => {
                    tracing::info!(session_id = %controller.session_id(), "cancelling active turn on SIGINT");
                    let _ = controller.cancel_turn().await;
                }
            }
            continue;
        }

        if stdin_eof {
            let _ = controller.shutdown().await;
            drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
            return Ok(());
        }

        while let Ok(ev) = event_rx.try_recv() {
            if handle_plain_event(ev, &controller, &mut loop_state) {
                return Ok(());
            }
        }
        if pending_read.is_none()
            && loop_state.pending_interception.as_ref().is_some_and(|b| b.kind == InterceptionKind::ScopedNetProxy)
            && !stdin_eof
            && resolve_plain_net_interception(
                &driver, &controller, &mut event_rx, &mut loop_state, &mut sigint, &mut stdin_eof,
            ).await
        {
            return Ok(());
        }
        if loop_state.running {
            continue;
        }

        if pending_read.is_none() {
            pending_read = Some(driver.request_line(idle_prompt));
        }

        tokio::select! {
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        if handle_plain_event(ev, &controller, &mut loop_state) {
                            return Ok(());
                        }
                    }
                    None => return Ok(()),
                }
            }
            _ = sigint.recv() => {
                if check_double_ctrl_c(&mut last_idle_interrupt, loop_state.active_locale) {
                    let _ = controller.shutdown().await;
                    drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
                    return Ok(());
                }
            }
            read_res = async {
                match pending_read.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            } => {
                pending_read = None;
                let line_res = match read_res {
                    Ok(res) => res,
                    Err(_) => Err(ReadlineError::Eof),
                };
                match line_res {
                    Ok(line) => {
                        last_idle_interrupt = None;
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Some(banner) = loop_state.pending_interception.take()
                            && let Some(choice) = InterceptionChoice::parse(&line)
                        {
                            if banner.kind == InterceptionKind::M10Policy && choice == InterceptionChoice::AllowOnce {
                                println!("Run /settings to inspect safety configuration.");
                            } else {
                                match controller.resolve_interception(banner, choice).await {
                                    Ok(msg) => println!("{msg}"),
                                    Err(err) => println!("[error] {err}"),
                                }
                            }
                            let _ = io::stdout().flush();
                            continue;
                        }
                        if parse_bang_command(&line).is_some() {
                            driver.add_history(line.clone());
                            controller.submit_input(line).await?;
                            loop_state.running = true;
                            continue;
                        }
                        match parse_slash_command_localized(&line, loop_state.active_locale) {
                            Err(msg) => {
                                println!("[error] {msg}");
                                let _ = io::stdout().flush();
                            }
                            Ok(Some(SlashCommand::Quit)) => {
                                let _ = controller.shutdown().await;
                                drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
                                return Ok(());
                            }
                            Ok(Some(SlashCommand::Setup)) => {
                                if let Err(err) = onboarding::run_setup_in_plain(&driver, &controller, &mut loop_state.active_locale).await {
                                    println!("[error] {err}");
                                    let _ = io::stdout().flush();
                                }
                            }
                            Ok(Some(SlashCommand::Login(args)))
                                if args.is_empty()
                                    || (args.len() == 1 && args[0].eq_ignore_ascii_case("custom")) =>
                            {
                                handle_interactive_login_plain(&args, &driver, &controller, loop_state.active_locale).await;
                            }
                            Ok(Some(cmd)) => {
                                handle_plain_slash(cmd, &controller, &driver, loop_state.active_locale).await;
                            }
                            Ok(None) => {
                                driver.add_history(line.clone());
                                controller.submit_input(line).await?;
                                loop_state.running = true;
                            }
                        }
                    }
                    Err(ReadlineError::Eof) => {
                        let _ = controller.shutdown().await;
                        drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
                        return Ok(());
                    }
                    Err(ReadlineError::Interrupted) => {
                        if check_double_ctrl_c(&mut last_idle_interrupt, loop_state.active_locale) {
                            let _ = controller.shutdown().await;
                            drain_remaining_events(&mut event_rx, &controller, &mut loop_state);
                            return Ok(());
                        }
                    }
                    Err(ReadlineError::Io(err)) if err.kind() == io::ErrorKind::InvalidData => {
                        println!("[error] ignoring invalid UTF-8 input line: {err}");
                        let _ = io::stdout().flush();
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }
    }
}

fn check_double_ctrl_c(last_idle_interrupt: &mut Option<Instant>, locale: Locale) -> bool {
    let now = Instant::now();
    if let Some(prev) = *last_idle_interrupt
        && now.duration_since(prev) <= Duration::from_millis(1500)
    {
        return true;
    }
    *last_idle_interrupt = Some(now);
    println!("{}", tr(locale, TextKey::PressCtrlCAgain));
    let _ = io::stdout().flush();
    false
}

async fn handle_interactive_login_plain(
    args: &[String],
    driver: &PlainInputDriver,
    controller: &InteractiveSessionController,
    locale: Locale,
) {
    let provider = if args.is_empty() {
        let _ = io::stdout().flush();
        match driver.request_line(tr(locale, TextKey::LoginPromptProvider)).await {
            Ok(Ok(line)) => line.trim().to_ascii_lowercase(),
            _ => return,
        }
    } else {
        args[0].trim().to_ascii_lowercase()
    };

    if provider.is_empty() {
        return;
    }
    if provider == "rescan" || provider == "ollama" {
        handle_plain_slash(SlashCommand::Login(vec![provider]), controller, driver, locale).await;
        return;
    }

    if provider == "custom" {
        let base_url = match driver.request_line(tr(locale, TextKey::LoginPromptBaseUrl)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        let api_key = match driver.request_line(tr(locale, TextKey::LoginPromptApiKey)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        handle_plain_slash(
            SlashCommand::Login(vec!["custom".to_owned(), base_url, api_key]),
            controller,
            driver,
            locale,
        )
        .await;
    } else {
        let api_key = match driver.request_line(tr(locale, TextKey::LoginPromptApiKey)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        handle_plain_slash(
            SlashCommand::Login(vec![provider, api_key]),
            controller,
            driver,
            locale,
        )
        .await;
    }
}

fn is_cancel_reply(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "cancel" | "q" | "quit" | "exit" | "取消"
    )
}

async fn handle_plain_slash(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
    driver: &PlainInputDriver,
    locale: Locale,
) {
    let is_resume_or_rewind = matches!(cmd, SlashCommand::Resume(_) | SlashCommand::Rewind { .. });
    match execute_slash_command(cmd, controller).await {
        Ok(SlashOutcome::Output(text)) => println!("{text}"),
        Ok(SlashOutcome::Osc52Copy { seq, notice }) => {
            print!("{seq}");
            let _ = io::stdout().flush();
            println!("{notice}");
        }
        Ok(SlashOutcome::ConfirmNlDiff(diff)) => {
            println!("{}", format_nl_diff_text(&diff, locale));
            let _ = io::stdout().flush();
            let confirmed = match driver.request_line(tr(locale, TextKey::NlDiffConfirmPrompt)).await {
                Ok(Ok(ans)) => matches!(
                    ans.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes" | "confirm" | "是" | "确认"
                ),
                _ => false,
            };
            if confirmed {
                match execute_slash_command(SlashCommand::ApplySettingsDiff(diff), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::NlDiffCancelled));
            }
        }
        Ok(SlashOutcome::ConfirmDistill(pending)) => {
            println!("{}", format_distill_preview_plain(&pending, locale));
            let _ = io::stdout().flush();
            let confirmed = match driver.request_line(tr(locale, TextKey::DistillConfirmPrompt)).await {
                Ok(Ok(ans)) => matches!(
                    ans.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes" | "confirm" | "是" | "确认"
                ),
                _ => false,
            };
            if confirmed {
                match execute_slash_command(SlashCommand::ConfirmDistill(pending), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::DistillCancelled));
            }
        }
        Ok(SlashOutcome::OpenRewind {
            nodes,
            preselected_target,
        }) => {
            println!("{}", format_rewind_timeline_plain(&nodes, locale));
            let _ = io::stdout().flush();
            let chosen_target = match preselected_target {
                Some(t) => t,
                None => match driver.request_line(tr(locale, TextKey::RewindSelectTurnPrompt)).await {
                    Ok(Ok(ans)) if !is_cancel_reply(&ans) => ans.trim().to_owned(),
                    _ => {
                        println!("{}", tr(locale, TextKey::RewindCancelled));
                        let _ = io::stdout().flush();
                        return;
                    }
                },
            };
            let chosen_mode = match driver.request_line(tr(locale, TextKey::RewindSelectModePrompt)).await {
                Ok(Ok(ans)) if !is_cancel_reply(&ans) => match RewindMode::parse(&ans) {
                    Some(m) => m,
                    None => {
                        println!("[error] {}", tr(locale, TextKey::RewindInvalidModeErr));
                        let _ = io::stdout().flush();
                        return;
                    }
                },
                _ => {
                    println!("{}", tr(locale, TextKey::RewindCancelled));
                    let _ = io::stdout().flush();
                    return;
                }
            };
            Box::pin(handle_plain_slash(
                SlashCommand::Rewind {
                    target: Some(chosen_target),
                    mode: Some(chosen_mode),
                },
                controller,
                driver,
                locale,
            ))
            .await;
            return;
        }
        Ok(SlashOutcome::OpenSessionPicker(sessions)) => {
            println!("{}", format_session_picker_plain(&sessions, locale));
            let _ = io::stdout().flush();
            let chosen = match driver.request_line(tr(locale, TextKey::ResumeSelectPrompt)).await {
                Ok(Ok(ans)) if !is_cancel_reply(&ans) => ans.trim().to_owned(),
                _ => {
                    println!("{}", tr(locale, TextKey::ResumeCancelled));
                    let _ = io::stdout().flush();
                    return;
                }
            };
            let target = if let Ok(idx) = chosen.parse::<usize>()
                && idx >= 1
                && idx <= sessions.len()
            {
                sessions[idx - 1].dir.display().to_string()
            } else {
                chosen
            };
            Box::pin(handle_plain_slash(
                SlashCommand::Resume(Some(target)),
                controller,
                driver,
                locale,
            ))
            .await;
            return;
        }
        Ok(SlashOutcome::ClearView) => {
            driver.clear_screen();
            println!("{}", tr(locale, TextKey::ViewCleared));
        }
        Ok(SlashOutcome::ToggleMouse) => {
            println!("{}", tr(locale, TextKey::MouseTuiOnly));
        }
        Ok(SlashOutcome::OpenSetup) => {}
        Ok(SlashOutcome::HistorySynced { notice, entries, .. }) => {
            println!("{notice} ({} transcript entry/entries).", entries.len());
            if is_resume_or_rewind && !entries.is_empty() {
                for entry in entries.iter().rev().take(6).collect::<Vec<_>>().into_iter().rev() {
                    let label = match entry.kind {
                        TranscriptKind::User => "user",
                        TranscriptKind::Assistant { .. } => "assistant",
                        TranscriptKind::Steering { .. } => "steering",
                        _ => continue,
                    };
                    println!("  [{label}] {}", truncate_single_line(&entry.content, 160));
                }
            }
        }
        Ok(SlashOutcome::Exit) => {}
        Err(err) => println!("[error] {err}"),
    }
    let _ = io::stdout().flush();
}

fn drain_remaining_events(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    controller: &InteractiveSessionController,
    loop_state: &mut PlainLoopState,
) {
    while let Ok(ev) = event_rx.try_recv() {
        if handle_plain_event(ev, controller, loop_state) {
            break;
        }
    }
}

fn handle_plain_event(
    ev: ControllerEvent,
    controller: &InteractiveSessionController,
    loop_state: &mut PlainLoopState,
) -> bool {
    match ev {
        ControllerEvent::StatusChanged(state) => {
            loop_state.running = state != RunUiState::Idle;
        }
        ControllerEvent::TranscriptAdded(entry) => {
            print_transcript_entry(&entry);
        }
        ControllerEvent::EventObserved(_)
        | ControllerEvent::MetricsUpdated(_)
        | ControllerEvent::HudUpdated(_)
        | ControllerEvent::RewindTimelineUpdated(_)
        | ControllerEvent::NlDiffConfirmRequested(_)
        | ControllerEvent::DistillConfirmRequested(_) => {}
        ControllerEvent::InterceptionRequested(banner) => {
            println!(
                "{}",
                format_interception_banner_plain(&banner, loop_state.active_locale)
            );
            loop_state.pending_interception = Some(banner);
        }
        ControllerEvent::SettingsSynced { user_aux, .. } => {
            loop_state.bell_on_idle = user_aux.bell_on_idle.unwrap_or(true);
        }
        ControllerEvent::LocaleChanged(loc) => {
            loop_state.active_locale = loc;
        }
        ControllerEvent::NotifyIdle(seq) | ControllerEvent::Osc52Sequence(seq) => {
            print!("{seq}");
        }
        ControllerEvent::HistoryReplaced(entries) => {
            if !loop_state.bootstrapped {
                loop_state.bootstrapped = true;
                let metrics = controller.metrics_snapshot();
                let head = metrics.head_event_id.as_deref().unwrap_or("<none>");
                println!(
                    "Resumed session ({} entry/entries, step={}, head={}):",
                    entries.len(),
                    metrics.step_count,
                    head
                );
                for entry in entries.iter().rev().take(6).collect::<Vec<_>>().into_iter().rev() {
                    let label = match entry.kind {
                        TranscriptKind::User => "user",
                        TranscriptKind::Assistant { .. } => "assistant",
                        TranscriptKind::Steering { .. } => "steering",
                        _ => continue,
                    };
                    println!("  [{label}] {}", truncate_single_line(&entry.content, 160));
                }
            } else if !entries.is_empty() {
                println!("Active lineage restored ({} entry/entries).", entries.len());
            }
        }
        ControllerEvent::SystemNotice(msg) => println!("{msg}"),
        ControllerEvent::ErrorNotice(msg) => println!("[error] {msg}"),
        ControllerEvent::ShutdownComplete => return true,
    }
    let _ = io::stdout().flush();
    false
}

async fn resolve_plain_net_interception(
    driver: &PlainInputDriver,
    controller: &InteractiveSessionController,
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    loop_state: &mut PlainLoopState,
    sigint: &mut InterruptWatcher,
    stdin_eof: &mut bool,
) -> bool {
    let Some(banner) = loop_state.pending_interception.take() else {
        return false;
    };
    let mut rx = driver.request_line(tr(loop_state.active_locale, TextKey::InterceptionPromptChoice));
    loop {
        tokio::select! {
            _ = sigint.recv() => {
                let _ = controller.cancel_turn().await;
                return false;
            }
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        if handle_plain_event(ev, controller, loop_state) {
                            return true;
                        }
                    }
                    None => return true,
                }
            }
            res = &mut rx => {
                let choice = match res {
                    Ok(Ok(ans)) => {
                        if ans.trim().is_empty() {
                            InterceptionChoice::KeepBlocked
                        } else {
                            InterceptionChoice::parse(&ans).unwrap_or(InterceptionChoice::KeepBlocked)
                        }
                    }
                    Ok(Err(ReadlineError::Eof)) | Err(_) => {
                        *stdin_eof = true;
                        InterceptionChoice::KeepBlocked
                    }
                    Ok(Err(ReadlineError::Interrupted)) => {
                        let _ = controller.cancel_turn().await;
                        InterceptionChoice::KeepBlocked
                    }
                    Ok(Err(_)) => InterceptionChoice::KeepBlocked,
                };
                match controller.resolve_interception(banner, choice).await {
                    Ok(msg) => println!("{msg}"),
                    Err(err) => println!("[error] {err}"),
                }
                let _ = io::stdout().flush();
                return false;
            }
        }
    }
}
