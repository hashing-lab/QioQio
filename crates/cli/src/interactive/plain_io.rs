use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;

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
use tokio::sync::oneshot;

use crate::interactive::controller::{
    InteractiveSessionController, TranscriptEntry, TranscriptKind,
};
use crate::interactive::file_picker::complete_at_file_token;
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::log_sink::strip_ansi_csi;
use crate::interactive::plain::InterruptWatcher;
use crate::interactive::slash::SLASH_COMMANDS;

/// `rustyline` helper providing `/` slash-command and `@` file completion for `--ui plain`.
#[derive(Default)]
pub struct SlashHelper {
    pub workdir: Option<PathBuf>,
}

impl SlashHelper {
    pub fn with_workdir(workdir: PathBuf) -> Self {
        Self {
            workdir: Some(workdir),
        }
    }
}

impl Completer for SlashHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let mut safe_pos = pos.min(line.len());
        while safe_pos > 0 && !line.is_char_boundary(safe_pos) {
            safe_pos -= 1;
        }
        if let Some(dir) = &self.workdir
            && let Some((start, items)) = complete_at_file_token(dir, line, safe_pos)
        {
            let pairs = items
                .into_iter()
                .map(|(display, replacement)| Pair {
                    display,
                    replacement,
                })
                .collect();
            return Ok((start, pairs));
        }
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

pub(crate) struct RustylineReader {
    editor: Editor<SlashHelper, DefaultHistory>,
    stdin_is_tty: bool,
}

impl RustylineReader {
    pub(crate) fn new(workdir: Option<PathBuf>) -> Result<Self> {
        let config = Config::builder()
            .behavior(Behavior::Stdio)
            .auto_add_history(false)
            .completion_type(CompletionType::List)
            .build();
        let mut editor = Editor::with_config(config)?;
        let helper = match workdir {
            Some(dir) => SlashHelper::with_workdir(dir),
            None => SlashHelper::default(),
        };
        editor.set_helper(Some(helper));
        Ok(Self {
            editor,
            stdin_is_tty: io::stdin().is_terminal(),
        })
    }
}

impl PlainLineReader for RustylineReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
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
    let mut out = String::new();
    if req.high_risk {
        out.push_str("\n⚠️  HIGH-RISK OPERATION — default: Deny (plain Enter is safe)\n");
    }
    out.push_str(&format!(
        "[Agent Question]\n  agent:    {}\n  question: {}\n",
        req.agent_id, req.question
    ));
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

pub(crate) async fn handle_plain_hitl(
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
            let auto = matches!(
                controller.interaction_mode(),
                crate::interactive::mode_switch::InteractionMode::Auto
            );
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
            if auto && !request.high_risk && (sandbox || read_scope.is_some()) {
                let _ = reply.send(AskUserResponse {
                    answered: true,
                    answer: request.options[0].clone(),
                });
                return;
            }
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

pub(crate) fn print_transcript_entry(entry: &TranscriptEntry) {
    match &entry.kind {
        TranscriptKind::User => {}
        TranscriptKind::Assistant { .. } => {
            if !entry.content.trim().is_empty() {
                println!("{}", entry.content);
            }
        }
        TranscriptKind::Steering { source } => {
            println!("  [steering:{source}] {}", truncate_single_line(&entry.content, 160));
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

pub(crate) fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned = strip_ansi_csi(raw);
    let compact: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(max_chars).collect();
    if compact.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}
