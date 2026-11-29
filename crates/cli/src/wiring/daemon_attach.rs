use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{self, Event as CEvent, KeyCode, KeyModifiers};
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use qioqio_core::EventPayload;
use qioqio_daemon::{
    AttachOptions, AttachTarget, AttachedSession, ClientFrame, IpcEndpoint, ServerFrame,
    SshTunnelConfig, attach_session, detach_session,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::commands::{AttachArgs, ChatUiMode};
use crate::interactive::{ResolvedUiMode, SharedLogSink, resolve_ui_mode};

/// Parses an attach target string (`ws://`, `wss://`, `ssh://`, socket path, or `<session_id>`).
pub fn parse_attach_target(
    raw: &str,
    ssh_remote_cmd: Option<&str>,
) -> anyhow::Result<AttachTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("attach target must not be empty");
    }
    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        return Ok(AttachTarget::WebSocket {
            url: trimmed.to_owned(),
        });
    }
    if trimmed.starts_with("ssh://") {
        let mut tunnel_config = SshTunnelConfig::default();
        if let Some(cmd) = ssh_remote_cmd.map(str::trim).filter(|s| !s.is_empty()) {
            tunnel_config.remote_binary = cmd.to_owned();
        }
        return Ok(AttachTarget::Ssh {
            uri: trimmed.to_owned(),
            tunnel_config,
        });
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.ends_with(".sock") {
        #[cfg(unix)]
        {
            return Ok(AttachTarget::Ipc(IpcEndpoint::UnixSocket(PathBuf::from(trimmed))));
        }
        #[cfg(windows)]
        {
            return Ok(AttachTarget::Ipc(IpcEndpoint::NamedPipe(trimmed.to_owned())));
        }
    }
    Ok(AttachTarget::Ipc(IpcEndpoint::default_for_session(trimmed)?))
}

fn format_server_frame(frame: &ServerFrame) -> Option<String> {
    match frame {
        ServerFrame::Welcome {
            session_id,
            current_head_seq,
            ..
        } => Some(format!(
            "[attached session={session_id} head_seq={current_head_seq}]"
        )),
        ServerFrame::EventDelta { seq, event } => {
            let body = match &event.payload {
                EventPayload::UserInput { content, .. } => format!("user> {content}"),
                EventPayload::ModelResponse { content, .. } => format!("{}: {content}", event.agent_id),
                EventPayload::ToolResult {
                    tool_name,
                    output,
                    ..
                } => format!("[tool:{tool_name} err={}] {}", output.is_error, output.content),
                EventPayload::VerificationResult {
                    verifier,
                    passed,
                    summary,
                    ..
                } => format!("[verify:{verifier} passed={passed}] {summary}"),
                EventPayload::ExternalAgentOutput {
                    executor_id,
                    content,
                    ..
                } => format!("[ext:{executor_id}] {content}"),
                EventPayload::HookDecision {
                    plugin_id,
                    decision,
                    reason,
                    ..
                } => format!("[hook:{plugin_id} {decision:?}] {}", reason.as_deref().unwrap_or("")),
                other => format!("{other:?}"),
            };
            Some(format!("[seq={seq}] {body}"))
        }
        ServerFrame::PendingHitl {
            request_id,
            prompt,
            high_risk_reason,
        } => Some(format!(
            "[HITL:{request_id}] {prompt} ({high_risk_reason}) — /approve {request_id} | /deny {request_id}"
        )),
        ServerFrame::ActionableAlert {
            kind,
            message,
            options,
        } => {
            if options.is_empty() {
                Some(format!("[alert:{kind}] {message}"))
            } else {
                Some(format!("[alert:{kind}] {message} [{}]", options.join(" | ")))
            }
        }
        ServerFrame::Error { code, message } => Some(format!("[error:{code}] {message}")),
        ServerFrame::Pong { .. } => None,
    }
}

async fn handle_attach_line(
    line: &str,
    session: &mut AttachedSession,
    last_hitl_id: &Option<String>,
) -> anyhow::Result<bool> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    if trimmed == "/detach" || trimmed == "/quit" || trimmed == "/exit" {
        let receipt = detach_session(session).await?;
        println!(
            "[detached session={} last_seq={}]",
            receipt.session_id, receipt.last_received_seq
        );
        return Ok(true);
    }
    if trimmed == "/shutdown" {
        session.send(&ClientFrame::ShutdownDaemon).await?;
        println!("[daemon shutdown requested]");
        return Ok(true);
    }
    if trimmed == "/cancel" {
        session
            .send(&ClientFrame::CancelCurrentTurn { target_agent: None })
            .await?;
        return Ok(false);
    }
    if let Some(rest) = trimmed.strip_prefix("/approve") {
        let req_id = rest
            .split_whitespace()
            .next()
            .map(str::to_owned)
            .or_else(|| last_hitl_id.clone())
            .ok_or_else(|| anyhow::anyhow!("no pending HITL request ID"))?;
        session
            .send(&ClientFrame::HitlDecision {
                request_id: req_id,
                approved: true,
                user_input: None,
            })
            .await?;
        return Ok(false);
    }
    if let Some(rest) = trimmed.strip_prefix("/deny") {
        let req_id = rest
            .split_whitespace()
            .next()
            .map(str::to_owned)
            .or_else(|| last_hitl_id.clone())
            .ok_or_else(|| anyhow::anyhow!("no pending HITL request ID"))?;
        session
            .send(&ClientFrame::HitlDecision {
                request_id: req_id,
                approved: false,
                user_input: None,
            })
            .await?;
        return Ok(false);
    }
    if let Some(rest) = trimmed.strip_prefix("/rewind") {
        let mut parts = rest.split_whitespace();
        if let Some(eid) = parts.next() {
            let include_workspace = parts.any(|p| p == "--workspace" || p == "workspace");
            session
                .send(&ClientFrame::Rewind {
                    target_event_id: eid.to_owned(),
                    include_workspace,
                })
                .await?;
        }
        return Ok(false);
    }
    if let Some(after_at) = trimmed.strip_prefix('@')
        && let Some((agent, msg)) = after_at.split_once(char::is_whitespace)
    {
        session
            .send(&ClientFrame::Steer {
                target_agent: Some(agent.trim().to_owned()),
                message: msg.trim().to_owned(),
            })
            .await?;
        return Ok(false);
    }
    session
        .send(&ClientFrame::FollowUp {
            prompt: trimmed.to_owned(),
            attachments: Vec::new(),
        })
        .await?;
    Ok(false)
}

async fn run_attach_plain(
    mut session: AttachedSession,
    initial_prompt: Option<String>,
) -> anyhow::Result<()> {
    println!(
        "[attached session={} head_seq={}]",
        session.welcome.session_id, session.welcome.current_head_seq
    );
    let _ = io::stdout().flush();

    if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty()) {
        session
            .send(&ClientFrame::FollowUp {
                prompt,
                attachments: Vec::new(),
            })
            .await?;
    }

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut last_hitl_id: Option<String> = None;

    loop {
        tokio::select! {
            frame_res = session.recv() => {
                match frame_res? {
                    Some(frame) => {
                        if let ServerFrame::PendingHitl { request_id, .. } = &frame {
                            last_hitl_id = Some(request_id.clone());
                        }
                        if let Some(line) = format_server_frame(&frame) {
                            println!("{line}");
                            let _ = io::stdout().flush();
                        }
                    }
                    None => {
                        println!("[daemon stream closed]");
                        break;
                    }
                }
            }
            line_res = stdin_lines.next_line() => {
                match line_res? {
                    Some(line) => {
                        if handle_attach_line(&line, &mut session, &last_hitl_id).await? {
                            break;
                        }
                    }
                    None => {
                        let _ = tokio::time::timeout(Duration::from_millis(250), async {
                            while let Ok(Some(frame)) = session.recv().await {
                                if let Some(line) = format_server_frame(&frame) {
                                    println!("{line}");
                                }
                            }
                        })
                        .await;
                        let receipt = detach_session(&mut session).await?;
                        println!(
                            "[detached session={} last_seq={}]",
                            receipt.session_id, receipt.last_received_seq
                        );
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

async fn run_attach_tui(
    mut session: AttachedSession,
    initial_prompt: Option<String>,
) -> anyhow::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut lines = vec![format!(
        "[attached session={} head_seq={}] (/detach to leave running in daemon)",
        session.welcome.session_id, session.welcome.current_head_seq
    )];
    let mut input = String::new();
    let mut last_hitl_id: Option<String> = None;

    if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty()) {
        session
            .send(&ClientFrame::FollowUp {
                prompt,
                attachments: Vec::new(),
            })
            .await?;
    }

    let result: anyhow::Result<()> = loop {
        while let Ok(frame) =
            tokio::time::timeout(Duration::from_millis(10), session.recv()).await
        {
            match frame {
                Ok(Some(f)) => {
                    if let ServerFrame::PendingHitl { request_id, .. } = &f {
                        last_hitl_id = Some(request_id.clone());
                    }
                    if let Some(text) = format_server_frame(&f) {
                        lines.push(text);
                    }
                }
                Ok(None) => {
                    lines.push("[daemon stream closed]".to_owned());
                    break;
                }
                Err(err) => {
                    lines.push(format!("[error] {err}"));
                    break;
                }
            }
        }

        let header = format!(
            " qioqio-attach | session={} | seq={} | /detach ",
            session.welcome.session_id, session.last_received_seq
        );
        terminal.draw(|f| {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(4),
                    Constraint::Length(3),
                ])
                .split(f.area());
            f.render_widget(
                Paragraph::new(header)
                    .style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD)),
                chunks[0],
            );
            let visible = lines.iter().rev().take(chunks[1].height as usize).rev().cloned().collect::<Vec<_>>().join("\n");
            f.render_widget(
                Paragraph::new(visible)
                    .wrap(Wrap { trim: false })
                    .block(Block::default().borders(Borders::ALL).title("Daemon Stream")),
                chunks[1],
            );
            f.render_widget(
                Paragraph::new(input.as_str())
                    .block(Block::default().borders(Borders::ALL).title("Input (/detach, /approve, @agent)")),
                chunks[2],
            );
        })?;

        if event::poll(Duration::from_millis(40))?
            && let CEvent::Key(key) = event::read()?
        {
            match (key.code, key.modifiers) {
                (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                    let _ = detach_session(&mut session).await;
                    break Ok(());
                }
                (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                    let _ = session
                        .send(&ClientFrame::CancelCurrentTurn { target_agent: None })
                        .await;
                }
                (KeyCode::Enter, _) => {
                    let line = std::mem::take(&mut input);
                    if handle_attach_line(&line, &mut session, &last_hitl_id).await? {
                        break Ok(());
                    }
                }
                (KeyCode::Backspace, _) => {
                    input.pop();
                }
                (KeyCode::Char(c), _) => {
                    input.push(c);
                }
                _ => {}
            }
        }
    };

    let _ = disable_raw_mode();
    let _ = crossterm::execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
    result
}

/// Runs `qioqio-harness attach <target>` using `qioqio-daemon::attach_session` + `--ui tui|plain`.
pub async fn exec_attach(args: AttachArgs, _log_sink: SharedLogSink) -> anyhow::Result<()> {
    let target = parse_attach_target(&args.target, args.ssh_remote_cmd.as_deref())?;
    let session = attach_session(
        target,
        AttachOptions {
            auth_token: args.token,
            subscribe_from_seq: args.from_seq,
            ..AttachOptions::default()
        },
    )
    .await?;

    let resolved_ui = resolve_ui_mode(args.ui);
    if resolved_ui == ResolvedUiMode::Tui && !matches!(args.ui, ChatUiMode::Plain) {
        run_attach_tui(session, args.prompt).await
    } else {
        run_attach_plain(session, args.prompt).await
    }
}
