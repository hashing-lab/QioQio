use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use rustyline::error::ReadlineError;
use tokio::sync::{mpsc, oneshot};

use crate::i18n::{Locale, TextKey, tr};
use crate::ui_core::frontend::UiFrontend;
use crate::interactive::bang_exec::parse_bang_command;
use crate::interactive::clipboard_notify::format_osc9_and_bell;
use crate::interactive::controller::{
    ControllerEvent, InteractiveSessionController, RunUiState, TranscriptKind,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, InterceptionKind, format_interception_banner_plain,
};
use crate::interactive::memory_history::{
    MemoryAppendResult, MemoryCommand, append_project_memory, parse_memory_command,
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
use crate::interactive::plain_slash::{handle_interactive_login_plain, handle_plain_slash};
use crate::interactive::slash::{SlashCommand, parse_slash_command_localized};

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
    pending_repair: Option<crate::interactive::session_repair::PendingRepair>,
    focused_lane: Option<String>,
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
        pending_repair: None,
        focused_lane: None,
    };
    let mut initial_quit = false;

    if let Some(prompt) = initial_prompt
        && !prompt.trim().is_empty()
    {
        if let Some(Ok(_)) = parse_bang_command(&prompt) {
            loop_state.running = true;
        } else if parse_memory_command(&prompt).is_some() {
            // `#` memory commands complete locally without entering the running turn loop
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

    let telemetry = controller.collect_telemetry().await;
    print!(
        "{}",
        crate::ui_iocraft::banner::format_startup_banner_plain(
            crate::ui_iocraft::banner::APP_NAME,
            crate::ui_iocraft::banner::APP_VERSION,
            &crate::ui_iocraft::banner::display_workdir(controller.workdir()),
            &telemetry.context.model_id,
            &telemetry.modules.scenario,
        )
    );
    let _ = io::stdout().flush();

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
                        let Some(line) = collect_seed_continuation(&driver, line, &mut stdin_eof).await else {
                            continue;
                        };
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
                        if loop_state.pending_repair.is_some() {
                            let low = line.trim().to_ascii_lowercase();
                            match low.as_str() {
                                "y" | "yes" | "1" | "是" | "回滚" => {
                                    loop_state.pending_repair = None;
                                    if let Err(err) = controller.resolve_repair(true) {
                                        println!("[error] {err}");
                                    }
                                }
                                "" | "n" | "no" | "2" | "否" | "保留" => {
                                    loop_state.pending_repair = None;
                                    if let Err(err) = controller.resolve_repair(false) {
                                        println!("[error] {err}");
                                    }
                                }
                                _ => println!(
                                    "  {}",
                                    tr(loop_state.active_locale, TextKey::RepairHint)
                                ),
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
                        if let Some(mem_cmd) = parse_memory_command(&line) {
                            let entry = match mem_cmd {
                                MemoryCommand::Empty => "",
                                MemoryCommand::Entry(s) => s,
                            };
                            match append_project_memory(
                                controller.workdir(),
                                entry,
                                loop_state.active_locale,
                                controller.is_untrusted_repo(),
                            ) {
                                Ok(MemoryAppendResult::Appended { message, .. })
                                | Ok(MemoryAppendResult::Empty { message }) => {
                                    println!("{message}");
                                }
                                Ok(MemoryAppendResult::RejectedOverflow { message, .. }) => {
                                    println!("[error] {message}");
                                }
                                Err(err) => {
                                    println!("[error] {err}");
                                }
                            }
                            let _ = io::stdout().flush();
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
            let show = match loop_state.focused_lane.as_deref() {
                None => true,
                Some(target) => {
                    matches!(
                        entry.kind,
                        TranscriptKind::User | TranscriptKind::System | TranscriptKind::Error
                    ) || crate::interactive::hud::lane_base_role(&entry.agent_id)
                        == crate::interactive::hud::lane_base_role(target)
                }
            };
            if show {
                print_transcript_entry(&entry);
            }
        }
        ControllerEvent::HudUpdated(hud) => {
            loop_state.focused_lane = hud.focused_lane;
        }
        ControllerEvent::ModelStream { .. }
        | ControllerEvent::EventObserved(_)
        | ControllerEvent::MetricsUpdated(_)
        | ControllerEvent::RewindTimelineUpdated(_)
        | ControllerEvent::NlDiffConfirmRequested(_)
        | ControllerEvent::DistillConfirmRequested(_)
        | ControllerEvent::CurateConfirmRequested(_)
        | ControllerEvent::SkillPatchConfirmRequested(_) => {}
        ControllerEvent::CurateHint(hint) => {
            if let Some(hint) = hint {
                println!("{hint}");
            }
        }
        ControllerEvent::InterceptionRequested(banner) => {
            println!(
                "{}",
                format_interception_banner_plain(&banner, loop_state.active_locale)
            );
            loop_state.pending_interception = Some(banner);
        }
        ControllerEvent::RepairConfirmRequested(repair) => {
            let locale = loop_state.active_locale;
            println!(
                "! {}",
                tr(locale, TextKey::RepairPromptFmt).replace("{n}", &repair.failures.to_string())
            );
            println!("  {}", tr(locale, TextKey::RepairHint));
            loop_state.pending_repair = Some(repair);
        }
        ControllerEvent::SandboxStatusChanged(status) => {
            let badge = status.mode.badge(status.backend == "os");
            println!(
                "{} · {} · {}",
                badge,
                status.backend,
                tr(loop_state.active_locale, TextKey::SandboxStatusFmt)
                    .replace("{badge}", &badge)
                    .replace("{mode}", &status.mode.to_string())
                    .replace("{backend}", &status.backend)
                    .replace(
                        "{grants}",
                        &if status.session_allowed_paths.is_empty() {
                            tr(loop_state.active_locale, TextKey::SandboxNoGrants).to_owned()
                        } else {
                            status.session_allowed_paths.join(", ")
                        }
                    )
            );
        }
        ControllerEvent::SettingsSynced { user_aux, .. } => {
            loop_state.bell_on_idle = user_aux.bell_on_idle.unwrap_or(true);
        }
        ControllerEvent::LocaleChanged(loc) => {
            loop_state.active_locale = loc;
        }
        ControllerEvent::ModeChanged { .. } => {}
        ControllerEvent::ScenarioSwitched { to, reason, .. } => {
            println!("⚡ Scenario → {to} ({reason})");
        }
        ControllerEvent::Turn05AutoSwitched(Some(banner)) => {
            println!(
                "{}",
                tr(loop_state.active_locale, TextKey::Turn05PlainBannerFmt)
                    .replace("{preset}", &banner.to_scenario)
            );
        }
        ControllerEvent::Turn05AutoSwitched(None) => {}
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
        ControllerEvent::ContextInspectorReady(data) => {
            println!("{}", crate::ui_core::format_context_inspector_plain(&data));
        }
        ControllerEvent::DiffReportReady(report) => {
            println!("{}", crate::interactive::git_diff::format_diff_report_plain(&report));
        }
        ControllerEvent::TodoProgressUpdated(_) | ControllerEvent::HostedTurnFinished(_) => {}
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

fn is_seed_continuation_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    matches!(
        trimmed.get(..5),
        Some(prefix)
            if prefix.eq_ignore_ascii_case("/seed")
                && trimmed[5..].chars().next().is_some_and(char::is_whitespace)
    ) && line.trim_end().ends_with('\\')
}

async fn collect_seed_continuation(
    driver: &PlainInputDriver,
    first_line: String,
    stdin_eof: &mut bool,
) -> Option<String> {
    if !is_seed_continuation_start(&first_line) {
        return Some(first_line);
    }
    let mut combined = first_line;
    while combined.trim_end().ends_with('\\') {
        match driver.request_line("... ").await {
            Ok(Ok(next_line)) => {
                combined.push('\n');
                combined.push_str(&next_line);
            }
            Ok(Err(ReadlineError::Eof)) | Err(_) => {
                *stdin_eof = true;
                break;
            }
            Ok(Err(ReadlineError::Interrupted)) | Ok(Err(_)) => {
                return None;
            }
        }
    }
    Some(combined)
}

/// Thin [`UiFrontend`] adapter for the legacy `--ui plain` rustyline REPL.
///
/// The REPL keeps rendering from the full-fidelity controller streams it was
/// built on; the headless protocol channels handed to [`UiFrontend::run`] are
/// intentionally unused here (see `ui_core::detached_protocol_channels`).
/// Protocol-native frontends attach through `ui_core::UiController` instead.
pub struct PlainUiFrontend {
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    initial_prompt: Option<String>,
    auto_setup: bool,
}

impl PlainUiFrontend {
    pub fn new(
        controller: InteractiveSessionController,
        event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        hitl_rx: mpsc::Receiver<HitlUiRequest>,
        initial_prompt: Option<String>,
        auto_setup: bool,
    ) -> Self {
        Self { controller, event_rx, hitl_rx, initial_prompt, auto_setup }
    }
}

#[async_trait]
impl UiFrontend for PlainUiFrontend {
    async fn run(
        self: Box<Self>,
        _action_tx: tokio::sync::mpsc::UnboundedSender<crate::ui_core::UiAction>,
        _event_rx: tokio::sync::mpsc::UnboundedReceiver<crate::ui_core::UiEvent>,
        _snapshot_rx: tokio::sync::watch::Receiver<crate::ui_core::UiViewSnapshot>,
    ) -> Result<()> {
        run_plain_with_setup(
            self.controller,
            self.event_rx,
            self.hitl_rx,
            self.initial_prompt,
            self.auto_setup,
        )
        .await
    }
}
