use std::io::{self, IsTerminal, Write};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use qioqio_plugins::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse,
};
use rustyline::completion::{Completer, Pair};
use rustyline::config::{Behavior, CompletionType, Config};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{Context, Editor, Helper};
use tokio::sync::{mpsc, oneshot};

use crate::interactive::controller::{
    ControllerEvent, InteractiveSessionController, RunUiState, TranscriptEntry, TranscriptKind,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::slash::{
    SLASH_COMMANDS, SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command,
};
use crate::interactive::strip_ansi_csi;

/// `rustyline` helper providing `/` slash-command completion for `--ui plain`.
#[derive(Default)]
pub struct SlashHelper;

impl Completer for SlashHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        Ok(complete_slash_candidates(line, pos))
    }
}

impl Hinter for SlashHelper {
    type Hint = String;
}

impl Highlighter for SlashHelper {}

impl Validator for SlashHelper {}

impl Helper for SlashHelper {}

/// Pure UTF-8-safe `/` slash-command completion helper (shared with tests).
pub fn complete_slash_candidates(line: &str, pos: usize) -> (usize, Vec<Pair>) {
    let mut safe_pos = pos.min(line.len());
    while safe_pos > 0 && !line.is_char_boundary(safe_pos) {
        safe_pos -= 1;
    }
    let slice = &line[..safe_pos];
    let start = slice.len() - slice.trim_start().len();
    let typed = &slice[start..];
    if !typed.starts_with('/') {
        return (safe_pos, Vec::new());
    }
    let typed_lower = typed.to_ascii_lowercase();
    let pairs = SLASH_COMMANDS
        .iter()
        .filter(|spec| {
            spec.name.starts_with(&typed_lower) || spec.usage.starts_with(&typed_lower)
        })
        .map(|spec| Pair {
            display: format!("{}  ({})", spec.usage, spec.description),
            replacement: spec.name.to_owned(),
        })
        .collect();
    (start, pairs)
}

/// Abstract line reader enabling deterministic unit/integration testing of `--ui plain`.
pub trait PlainLineReader: Send + 'static {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String>;
    fn add_history(&mut self, line: &str);
    fn clear_screen(&mut self);
}

struct RustylineReader {
    editor: Editor<SlashHelper, DefaultHistory>,
    stdin_is_tty: bool,
}

impl RustylineReader {
    fn new() -> Result<Self> {
        let config = Config::builder()
            .behavior(Behavior::Stdio)
            .auto_add_history(false)
            .completion_type(CompletionType::List)
            .build();
        let mut editor = Editor::with_config(config)?;
        editor.set_helper(Some(SlashHelper));
        Ok(Self {
            editor,
            stdin_is_tty: io::stdin().is_terminal(),
        })
    }
}

impl PlainLineReader for RustylineReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        // rustyline's `readline_direct` for piped non-TTY stdin does not write `prompt`.
        if !self.stdin_is_tty && !prompt.is_empty() {
            print!("{prompt}");
            let _ = io::stdout().flush();
        }
        self.editor.readline(prompt)
    }

    fn add_history(&mut self, line: &str) {
        let _ = self.editor.add_history_entry(line);
    }

    fn clear_screen(&mut self) {
        let _ = self.editor.clear_screen();
    }
}

enum ReaderCommand {
    ReadLine {
        prompt: String,
        reply: oneshot::Sender<rustyline::Result<String>>,
    },
    AddHistory(String),
    ClearScreen,
}

/// Dedicated OS-thread channel driver so blocked `read(0)` on pipes never stalls tokio shutdown.
pub struct PlainInputDriver {
    tx: std_mpsc::Sender<ReaderCommand>,
}

impl PlainInputDriver {
    pub fn from_reader(mut reader: Box<dyn PlainLineReader>) -> Self {
        let (tx, rx) = std_mpsc::channel::<ReaderCommand>();
        std::thread::spawn(move || {
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    ReaderCommand::ReadLine { prompt, reply } => {
                        let res = reader.read_line(&prompt);
                        let _ = reply.send(res);
                    }
                    ReaderCommand::AddHistory(line) => reader.add_history(&line),
                    ReaderCommand::ClearScreen => reader.clear_screen(),
                }
            }
        });
        Self { tx }
    }

    pub fn request_line(
        &self,
        prompt: impl Into<String>,
    ) -> oneshot::Receiver<rustyline::Result<String>> {
        let (reply, rx) = oneshot::channel();
        let _ = self.tx.send(ReaderCommand::ReadLine {
            prompt: prompt.into(),
            reply,
        });
        rx
    }

    pub fn add_history(&self, line: impl Into<String>) {
        let _ = self.tx.send(ReaderCommand::AddHistory(line.into()));
    }

    pub fn clear_screen(&self) {
        let _ = self.tx.send(ReaderCommand::ClearScreen);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitlReadOutcome {
    Continue,
    Eof,
    Interrupted,
}

pub fn format_hitl_approval_prompt(req: &ApprovalRequest) -> String {
    let args = serde_json::to_string(&req.arguments).unwrap_or_else(|_| "{}".to_owned());
    format!(
        "\n[HITL Approval Required]\n  agent:  {}\n  tool:   {}\n  reason: {}\n  args:   {}\n",
        req.agent_id, req.tool_name, req.reason, args
    )
}

pub fn format_ask_user_prompt(req: &AskUserRequest) -> String {
    let mut out = format!(
        "\n[Agent Question]\n  agent:    {}\n  question: {}\n",
        req.agent_id, req.question
    );
    if !req.options.is_empty() {
        out.push_str(&format!("  options:  {}\n", req.options.join(", ")));
    }
    if let Some(def) = &req.default_option {
        out.push_str(&format!("  default:  {def}\n"));
    }
    out
}

pub fn parse_approval_response(
    line_res: std::result::Result<String, ReadlineError>,
    tool_name: &str,
) -> (ApprovalResponse, HitlReadOutcome) {
    match line_res {
        Ok(line) => {
            let norm = line.trim().to_ascii_lowercase();
            let approved = matches!(norm.as_str(), "y" | "yes" | "approve");
            let note = if approved {
                None
            } else {
                Some(format!("rejected by operator for '{tool_name}'"))
            };
            (ApprovalResponse { approved, note }, HitlReadOutcome::Continue)
        }
        Err(ReadlineError::Eof) => (
            ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: EOF waiting for approval of '{tool_name}'"
                )),
            },
            HitlReadOutcome::Eof,
        ),
        Err(ReadlineError::Interrupted) => (
            ApprovalResponse {
                approved: false,
                note: Some(format!(
                    "fail-closed: interrupted waiting for approval of '{tool_name}'"
                )),
            },
            HitlReadOutcome::Interrupted,
        ),
        Err(err) => (
            ApprovalResponse {
                approved: false,
                note: Some(format!("fail-closed: input error ({err})")),
            },
            HitlReadOutcome::Continue,
        ),
    }
}

pub fn parse_ask_user_response(
    line_res: std::result::Result<String, ReadlineError>,
    req: &AskUserRequest,
) -> (AskUserResponse, HitlReadOutcome) {
    match line_res {
        Ok(line) => {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                (
                    AskUserResponse {
                        answered: true,
                        answer: line.trim_end_matches(['\r', '\n']).to_owned(),
                    },
                    HitlReadOutcome::Continue,
                )
            } else if let Some(def) = &req.default_option {
                (
                    AskUserResponse {
                        answered: true,
                        answer: def.clone(),
                    },
                    HitlReadOutcome::Continue,
                )
            } else {
                (
                    AskUserResponse {
                        answered: false,
                        answer: "fail-closed: empty answer without default_option".to_owned(),
                    },
                    HitlReadOutcome::Continue,
                )
            }
        }
        Err(ReadlineError::Eof) => (
            AskUserResponse {
                answered: false,
                answer: "fail-closed: EOF waiting for ask_user response".to_owned(),
            },
            HitlReadOutcome::Eof,
        ),
        Err(ReadlineError::Interrupted) => (
            AskUserResponse {
                answered: false,
                answer: "fail-closed: interrupted waiting for ask_user response".to_owned(),
            },
            HitlReadOutcome::Interrupted,
        ),
        Err(err) => (
            AskUserResponse {
                answered: false,
                answer: format!("fail-closed: input error ({err})"),
            },
            HitlReadOutcome::Continue,
        ),
    }
}

struct InterruptWatcher {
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

    async fn recv(&mut self) {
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

/// Runs the production `--ui plain` REPL over `rustyline` (`Behavior::Stdio`).
pub async fn run_plain(
    controller: InteractiveSessionController,
    event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    hitl_rx: mpsc::Receiver<HitlUiRequest>,
    initial_prompt: Option<String>,
) -> Result<()> {
    let reader = RustylineReader::new()?;
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    let is_tty = io::stdin().is_terminal() && io::stdout().is_terminal();
    run_plain_with_driver(controller, event_rx, hitl_rx, driver, initial_prompt, is_tty).await
}

/// Testable async REPL loop driven by any `PlainInputDriver`.
pub async fn run_plain_with_driver(
    controller: InteractiveSessionController,
    mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
    mut hitl_rx: mpsc::Receiver<HitlUiRequest>,
    driver: PlainInputDriver,
    initial_prompt: Option<String>,
    is_tty: bool,
) -> Result<()> {
    let mut sigint = InterruptWatcher::new()?;
    let mut bootstrapped = false;
    let mut running = false;
    let mut initial_quit = false;

    if let Some(prompt) = initial_prompt
        && !prompt.trim().is_empty()
    {
        match parse_slash_command(&prompt) {
            Ok(None) => running = true,
            Ok(Some(SlashCommand::Quit)) => initial_quit = true,
            Ok(Some(_)) | Err(_) => {}
        }
    }

    while let Ok(ev) = event_rx.try_recv() {
        if handle_plain_event(ev, &controller, &mut bootstrapped, &mut running) {
            return Ok(());
        }
    }
    bootstrapped = true;

    if initial_quit {
        let _ = controller.shutdown().await;
        drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
        return Ok(());
    }

    let idle_prompt = if is_tty { "qioqio> " } else { "" };
    let mut stdin_eof = false;
    let mut last_idle_interrupt: Option<Instant> = None;
    let mut pending_read: Option<oneshot::Receiver<rustyline::Result<String>>> = None;

    loop {
        if running {
            tokio::select! {
                maybe_ev = event_rx.recv() => {
                    match maybe_ev {
                        Some(ev) => {
                            if handle_plain_event(ev, &controller, &mut bootstrapped, &mut running) {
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
                        if handle_plain_event(ev, &controller, &mut bootstrapped, &mut running) {
                            return Ok(());
                        }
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
            drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
            return Ok(());
        }

        while let Ok(ev) = event_rx.try_recv() {
            if handle_plain_event(ev, &controller, &mut bootstrapped, &mut running) {
                return Ok(());
            }
        }
        if running {
            continue;
        }

        if pending_read.is_none() {
            pending_read = Some(driver.request_line(idle_prompt));
        }

        tokio::select! {
            maybe_ev = event_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        if handle_plain_event(ev, &controller, &mut bootstrapped, &mut running) {
                            return Ok(());
                        }
                    }
                    None => return Ok(()),
                }
            }
            _ = sigint.recv() => {
                if check_double_ctrl_c(&mut last_idle_interrupt) {
                    let _ = controller.shutdown().await;
                    drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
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
                        match parse_slash_command(&line) {
                            Err(msg) => {
                                println!("[error] {msg}");
                                let _ = io::stdout().flush();
                            }
                            Ok(Some(SlashCommand::Quit)) => {
                                let _ = controller.shutdown().await;
                                drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
                                return Ok(());
                            }
                            Ok(Some(cmd)) => {
                                handle_plain_slash(cmd, &controller, &driver).await;
                            }
                            Ok(None) => {
                                driver.add_history(line.clone());
                                controller.submit_input(line).await?;
                                running = true;
                            }
                        }
                    }
                    Err(ReadlineError::Eof) => {
                        let _ = controller.shutdown().await;
                        drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
                        return Ok(());
                    }
                    Err(ReadlineError::Interrupted) => {
                        if check_double_ctrl_c(&mut last_idle_interrupt) {
                            let _ = controller.shutdown().await;
                            drain_remaining_events(&mut event_rx, &controller, &mut bootstrapped, &mut running);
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

fn check_double_ctrl_c(last_idle_interrupt: &mut Option<Instant>) -> bool {
    let now = Instant::now();
    if let Some(prev) = *last_idle_interrupt
        && now.duration_since(prev) <= Duration::from_millis(1500)
    {
        return true;
    }
    *last_idle_interrupt = Some(now);
    println!("Press Ctrl+C again within 1.5s or type /quit to exit.");
    let _ = io::stdout().flush();
    false
}

async fn handle_plain_slash(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
    driver: &PlainInputDriver,
) {
    match execute_slash_command(cmd, controller).await {
        Ok(SlashOutcome::Output(text)) => println!("{text}"),
        Ok(SlashOutcome::ClearView) => {
            driver.clear_screen();
            println!("View cleared (events.jsonl preserved).");
        }
        Ok(SlashOutcome::ToggleMouse) => {
            println!("Mouse capture toggle applies only in --ui tui mode.");
        }
        Ok(SlashOutcome::HistorySynced { notice, entries, .. }) => {
            println!("{notice} ({} transcript entry/entries).", entries.len());
        }
        Ok(SlashOutcome::Exit) => {}
        Err(err) => println!("[error] {err}"),
    }
    let _ = io::stdout().flush();
}

async fn handle_plain_hitl(
    req: HitlUiRequest,
    driver: &PlainInputDriver,
    controller: &InteractiveSessionController,
    sigint: &mut InterruptWatcher,
    stdin_eof: &mut bool,
) {
    match req {
        HitlUiRequest::Approve { request, reply } => {
            print!("{}", format_hitl_approval_prompt(&request));
            let _ = io::stdout().flush();
            let rx = driver.request_line("Approve tool execution? [y/N]: ");
            tokio::select! {
                _ = sigint.recv() => {
                    drop(reply);
                    tracing::info!(session_id = %controller.session_id(), "cancelled turn during HITL approval");
                    let _ = controller.cancel_turn().await;
                }
                res = rx => {
                    let line_res = res.unwrap_or(Err(ReadlineError::Eof));
                    let (resp, outcome) = parse_approval_response(line_res, &request.tool_name);
                    let _ = reply.send(resp);
                    match outcome {
                        HitlReadOutcome::Eof => *stdin_eof = true,
                        HitlReadOutcome::Interrupted => {
                            let _ = controller.cancel_turn().await;
                        }
                        HitlReadOutcome::Continue => {}
                    }
                }
            }
        }
        HitlUiRequest::AskUser { request, reply } => {
            print!("{}", format_ask_user_prompt(&request));
            let _ = io::stdout().flush();
            let rx = driver.request_line("Answer: ");
            tokio::select! {
                _ = sigint.recv() => {
                    drop(reply);
                    tracing::info!(session_id = %controller.session_id(), "cancelled turn during ask_user");
                    let _ = controller.cancel_turn().await;
                }
                res = rx => {
                    let line_res = res.unwrap_or(Err(ReadlineError::Eof));
                    let (resp, outcome) = parse_ask_user_response(line_res, &request);
                    let _ = reply.send(resp);
                    match outcome {
                        HitlReadOutcome::Eof => *stdin_eof = true,
                        HitlReadOutcome::Interrupted => {
                            let _ = controller.cancel_turn().await;
                        }
                        HitlReadOutcome::Continue => {}
                    }
                }
            }
        }
    }
}

fn drain_remaining_events(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    controller: &InteractiveSessionController,
    bootstrapped: &mut bool,
    running: &mut bool,
) {
    while let Ok(ev) = event_rx.try_recv() {
        if handle_plain_event(ev, controller, bootstrapped, running) {
            break;
        }
    }
}

fn handle_plain_event(
    ev: ControllerEvent,
    controller: &InteractiveSessionController,
    bootstrapped: &mut bool,
    running: &mut bool,
) -> bool {
    match ev {
        ControllerEvent::StatusChanged(state) => {
            *running = state != RunUiState::Idle;
        }
        ControllerEvent::TranscriptAdded(entry) => {
            print_transcript_entry(&entry);
        }
        ControllerEvent::EventObserved(_) | ControllerEvent::MetricsUpdated(_) => {}
        ControllerEvent::HistoryReplaced(entries) => {
            if !*bootstrapped {
                *bootstrapped = true;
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

fn print_transcript_entry(entry: &TranscriptEntry) {
    match &entry.kind {
        TranscriptKind::User => {}
        TranscriptKind::Assistant { .. } => {
            if !entry.content.trim().is_empty() {
                println!("{}", entry.content);
            }
        }
        TranscriptKind::Steering { .. } => {
            println!("  [steering] {}", truncate_single_line(&entry.content, 160));
        }
        TranscriptKind::ToolCall { tool_name, .. } => {
            println!("  [tool:start] {tool_name}");
        }
        TranscriptKind::ToolResult {
            tool_name,
            is_error,
            duration_ms,
            ..
        } => {
            if *is_error {
                println!(
                    "  [tool:err] {tool_name} ({duration_ms}ms): {}",
                    truncate_single_line(&entry.content, 160)
                );
            } else {
                println!("  [tool:ok] {tool_name} ({duration_ms}ms)");
            }
        }
        TranscriptKind::Verification { verifier, passed } => {
            let status = if *passed { "passed" } else { "failed" };
            println!("  [verify] {verifier} {status}");
        }
        TranscriptKind::HookDecision {
            plugin_id,
            decision,
            ..
        } => {
            println!(
                "  [hook] {plugin_id}: {decision} {}",
                truncate_single_line(&entry.content, 160)
            );
        }
        TranscriptKind::Blackboard { op, key } => {
            println!("  [bb] {op} {key}");
        }
        TranscriptKind::Compaction { .. } => {
            println!("  [compact] {}", truncate_single_line(&entry.content, 160));
        }
        TranscriptKind::ExternalOutput { executor_id, .. } => {
            println!("[{executor_id}] {}", entry.content.trim_end());
        }
        TranscriptKind::System => println!("{}", entry.content),
        TranscriptKind::Error => println!("[error] {}", entry.content),
    }
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned = strip_ansi_csi(raw);
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(max_chars).collect();
    if compact.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
