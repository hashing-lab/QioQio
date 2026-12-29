use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iocraft::prelude::*;
use qioqio_core::EventPayload;
use qioqio_daemon::{
    AttachOptions, AttachTarget, AttachedSession, ClientFrame, IpcEndpoint, ServerFrame,
    SshTunnelConfig, attach_session, detach_session,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::commands::{AttachArgs, ChatUiMode};
use crate::interactive::{ResolvedUiMode, SharedLogSink, resolve_ui_mode};
use crate::ui_iocraft::theme::{
    ACCENT_PRIMARY, COLOR_DIM, COLOR_MUTED, COLOR_TEXT, PROMPT_GLYPH, hairline,
    sanitize_terminal_text,
};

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
            options,
            is_ask_user,
            ..
        } => {
            if *is_ask_user && !options.is_empty() {
                Some(format!(
                    "[HITL:{request_id}] {prompt}\n  {}\n  answer: /approve {request_id} <option text or free reply> | skip: /deny {request_id}",
                    options
                        .iter()
                        .map(|o| format!("- {o}"))
                        .collect::<Vec<_>>()
                        .join("\n  ")
                ))
            } else if *is_ask_user {
                Some(format!(
                    "[HITL:{request_id}] {prompt} — reply: /approve {request_id} <your answer> | /deny {request_id}"
                ))
            } else {
                Some(format!(
                    "[HITL:{request_id}] {prompt} ({high_risk_reason}) — /approve {request_id} | /deny {request_id}"
                ))
            }
        }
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
        ServerFrame::StatusUpdate { status_snapshot } => Some(format!(
            "[status={:?} seq={} active_ctx_est={:?}]",
            status_snapshot.status,
            status_snapshot.current_seq,
            status_snapshot.active_context_tokens_est
        )),
        ServerFrame::CompactResult(out) => {
            if out.compacted {
                Some(format!(
                    "[compact{} {} -> {} msgs, checkpoint={}]",
                    if out.idempotent_replay { " (replay)" } else { "" },
                    out.before_messages,
                    out.after_messages,
                    out.checkpoint_event_id.as_deref().unwrap_or("<none>")
                ))
            } else {
                Some(format!(
                    "[compact noop] {}",
                    out.reason.as_deref().unwrap_or("Nothing to compact.")
                ))
            }
        }
        ServerFrame::MissionSummarySnapshot(snap) => Some(format!(
            "[mission={} status={:?} active={}/{} queued={} stalled={} completed={}]",
            snap.mission_id.as_deref().unwrap_or("<none>"),
            snap.status,
            snap.active_slots,
            snap.max_slots,
            snap.queued_count,
            snap.stalled_count,
            snap.completed_count
        )),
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
        // `/approve <request_id> [free-text answer]`: the optional answer is forwarded as
        // `user_input` so ask-user HITL cards (e.g. M18 refusal options) receive the
        // operator's chosen option text verbatim.
        let mut parts = rest.trim_start().splitn(2, char::is_whitespace);
        let req_id = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| last_hitl_id.clone())
            .ok_or_else(|| anyhow::anyhow!("no pending HITL request ID"))?;
        let answer = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        session
            .send(&ClientFrame::HitlDecision {
                request_id: req_id,
                approved: true,
                user_input: answer,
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
    if let Some(rest) = trimmed.strip_prefix("/compact") {
        let target_tokens = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        session
            .send(&ClientFrame::Compact {
                target_tokens,
                keep_recent: None,
                request_id: None,
            })
            .await?;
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

struct AttachRuntime {
    session: AttachedSession,
    initial_prompt: Option<String>,
    cmd_rx: mpsc::UnboundedReceiver<AttachUiCmd>,
}

enum AttachUiCmd {
    SubmitLine(String),
    CancelTurn,
    Detach,
}

#[derive(Default, Props)]
struct InlineAttachProps {
    session_id: String,
    initial_seq: u64,
    cmd_tx: Option<mpsc::UnboundedSender<AttachUiCmd>>,
    runtime: Option<Arc<Mutex<Option<AttachRuntime>>>>,
}

#[component]
fn InlineAttachApp(props: &InlineAttachProps, mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let mut system = hooks.use_context_mut::<SystemContext>();
    let (stdout, _stderr) = hooks.use_output();
    let (term_w, _) = hooks.use_terminal_size();
    let width = usize::from(term_w.max(24));

    let session_id = props.session_id.clone();
    let initial_seq = props.initial_seq;
    let cmd_tx = props.cmd_tx.clone();
    let runtime_arc = props.runtime.clone();

    let mut input = hooks.use_state(String::new);
    let last_seq = hooks.use_state(move || initial_seq);
    let should_exit = hooks.use_state(|| false);

    let stdout_bg = stdout.clone();
    let mut last_seq_bg = last_seq;
    let mut should_exit_bg = should_exit;
    hooks.use_future(async move {
        let taken = runtime_arc
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut g| g.take()));
        let Some(AttachRuntime {
            mut session,
            initial_prompt,
            mut cmd_rx,
        }) = taken
        else {
            return;
        };

        stdout_bg.println(format!(
            "[attached session={} head_seq={}] (/detach or Ctrl+D to detach)",
            session.welcome.session_id, session.welcome.current_head_seq
        ));

        if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty()) {
            let _ = session
                .send(&ClientFrame::FollowUp {
                    prompt,
                    attachments: Vec::new(),
                })
                .await;
        }

        let mut last_hitl_id: Option<String> = None;
        loop {
            tokio::select! {
                frame_res = session.recv() => {
                    match frame_res {
                        Ok(Some(f)) => {
                            if let ServerFrame::PendingHitl { request_id, .. } = &f {
                                last_hitl_id = Some(request_id.clone());
                            }
                            last_seq_bg.set(session.last_received_seq);
                            if let Some(text) = format_server_frame(&f) {
                                stdout_bg.println(sanitize_terminal_text(&text));
                            }
                        }
                        Ok(None) => {
                            stdout_bg.println("[daemon stream closed]");
                            break;
                        }
                        Err(err) => {
                            stdout_bg.println(format!("[error] {err}"));
                            break;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(AttachUiCmd::SubmitLine(line)) => {
                            match handle_attach_line(&line, &mut session, &last_hitl_id).await {
                                Ok(true) => break,
                                Ok(false) => {}
                                Err(err) => stdout_bg.println(format!("[error] {err}")),
                            }
                        }
                        Some(AttachUiCmd::CancelTurn) => {
                            let _ = session
                                .send(&ClientFrame::CancelCurrentTurn { target_agent: None })
                                .await;
                        }
                        Some(AttachUiCmd::Detach) | None => {
                            let _ = detach_session(&mut session).await;
                            break;
                        }
                    }
                }
            }
        }
        should_exit_bg.set(true);
    });

    hooks.use_terminal_events(move |ev| {
        let TerminalEvent::Key(key) = ev else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match (key.code, ctrl) {
            (KeyCode::Char('d') | KeyCode::Char('D'), true) => {
                if let Some(tx) = &cmd_tx {
                    let _ = tx.send(AttachUiCmd::Detach);
                }
            }
            (KeyCode::Char('c') | KeyCode::Char('C'), true) => {
                if let Some(tx) = &cmd_tx {
                    let _ = tx.send(AttachUiCmd::CancelTurn);
                }
            }
            (KeyCode::Enter, false) => {
                let line = std::mem::take(&mut *input.write());
                if let Some(tx) = &cmd_tx {
                    let _ = tx.send(AttachUiCmd::SubmitLine(line));
                }
            }
            (KeyCode::Backspace, false) => {
                input.write().pop();
            }
            (KeyCode::Char(c), false) => {
                input.write().push(c);
            }
            _ => {}
        }
    });

    if should_exit.get() {
        system.exit();
        return element!(View).into_any();
    }

    let rule = hairline(width);
    let hud = format!(
        "attach · session={} · seq={} · /detach /approve @agent",
        sanitize_terminal_text(&session_id),
        last_seq.get()
    );
    let line_text = sanitize_terminal_text(&input.read());

    element! {
        View(flex_direction: FlexDirection::Column, width: width as u32) {
            Text(content: rule.clone(), color: COLOR_DIM)
            MixedText(contents: vec![
                MixedTextContent::new(PROMPT_GLYPH).color(ACCENT_PRIMARY).weight(Weight::Bold),
                MixedTextContent::new(line_text).color(COLOR_TEXT),
                MixedTextContent::new(" ").invert(),
            ])
            Text(content: rule, color: COLOR_DIM)
            Text(content: hud, color: COLOR_MUTED, wrap: TextWrap::NoWrap)
        }
    }
    .into_any()
}

async fn run_attach_tui(
    session: AttachedSession,
    initial_prompt: Option<String>,
) -> anyhow::Result<()> {
    let session_id = session.welcome.session_id.to_string();
    let initial_seq = session.last_received_seq;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let runtime = Arc::new(Mutex::new(Some(AttachRuntime {
        session,
        initial_prompt,
        cmd_rx,
    })));
    element! {
        InlineAttachApp(
            session_id: session_id,
            initial_seq: initial_seq,
            cmd_tx: Some(cmd_tx),
            runtime: Some(runtime),
        )
    }
    .render_loop()
    .ignore_ctrl_c()
    .await?;
    Ok(())
}

/// Runs `qioqio-harness attach <target>` using `qioqio-daemon::attach_session` (or persistent
/// multiplexed `qioqio-remote-server` when `--remote-server` is passed on `ssh://` targets) +
/// `--ui tui|plain`.
pub async fn exec_attach(args: AttachArgs, _log_sink: SharedLogSink) -> anyhow::Result<()> {
    let options = AttachOptions {
        auth_token: args.token,
        subscribe_from_seq: args.from_seq,
        ..AttachOptions::default()
    };

    // Keep the persistent Mux v2 remote host client alive for the duration of the attach session.
    let _remote_host_guard;
    let session = if args.remote_server && args.target.trim().starts_with("ssh://") {
        let parsed = qioqio_daemon::SshTarget::parse(args.target.trim())?;
        let host = qioqio_daemon::SshHostSpec::from_ssh_target(&parsed);
        let cfg = qioqio_daemon::SshBootstrapConfig {
            remote_binary_override: args.ssh_remote_cmd.clone(),
            ..qioqio_daemon::SshBootstrapConfig::default()
        };
        let remote_client = qioqio_daemon::RemoteHostClient::connect_or_bootstrap(
            &host,
            &cfg,
            &qioqio_daemon::RemoteInstallStrategy::AutoPushLocal,
        )
        .await?;
        let attached = remote_client
            .attach_remote_session(
                None,
                Some(qioqio_daemon::RemotePath::from(parsed.workdir)),
                options,
            )
            .await?;
        _remote_host_guard = Some(remote_client);
        attached
    } else {
        _remote_host_guard = None;
        let target = parse_attach_target(&args.target, args.ssh_remote_cmd.as_deref())?;
        attach_session(target, options).await?
    };

    let resolved_ui = resolve_ui_mode(args.ui);
    if resolved_ui == ResolvedUiMode::Tui && !matches!(args.ui, ChatUiMode::Plain) {
        run_attach_tui(session, args.prompt).await
    } else {
        run_attach_plain(session, args.prompt).await
    }
}
