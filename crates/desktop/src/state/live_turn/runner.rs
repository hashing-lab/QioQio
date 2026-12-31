use super::*;
use crate::domain::WorkMode;

pub fn spawn_live_harness_turn(
    rt: &Arc<tokio::runtime::Runtime>,
    req: LiveTurnRequest,
) -> (LiveTurnHandle, mpsc::UnboundedReceiver<LiveTurnEvent>) {
    spawn_live_harness_turn_in_mode(rt, req, WorkMode::Act)
}

pub fn spawn_live_harness_turn_in_mode(
    rt: &Arc<tokio::runtime::Runtime>,
    mut req: LiveTurnRequest,
    mode: WorkMode,
) -> (LiveTurnHandle, mpsc::UnboundedReceiver<LiveTurnEvent>) {
    let prompt = std::mem::take(&mut req.prompt);
    let client_msg_id = req.client_msg_id.take();
    spawn_local_harness_action(
        rt,
        req,
        mode,
        LocalSessionAction::Turn {
            prompt,
            client_msg_id,
        },
    )
}

pub fn spawn_room_session(
    rt: &Arc<tokio::runtime::Runtime>,
    req: LiveTurnRequest,
    mode: WorkMode,
    members: Vec<RoomMemberSpec>,
    default_target_member_id: Option<String>,
) -> (LiveTurnHandle, mpsc::UnboundedReceiver<LiveTurnEvent>) {
    spawn_local_harness_action(
        rt,
        req,
        mode,
        LocalSessionAction::RoomSession {
            members,
            default_target_member_id,
        },
    )
}

pub fn spawn_local_harness_action(
    rt: &Arc<tokio::runtime::Runtime>,
    req: LiveTurnRequest,
    mode: WorkMode,
    action: LocalSessionAction,
) -> (LiveTurnHandle, mpsc::UnboundedReceiver<LiveTurnEvent>) {
    let (input, input_rx) = mpsc::unbounded_channel();
    let (tx, rx) = mpsc::unbounded_channel();
    let is_turn = matches!(action, LocalSessionAction::Turn { .. });
    let is_room = matches!(action, LocalSessionAction::RoomSession { .. });
    let handle = LiveTurnHandle {
        input,
        turn_id: req.turn_id.clone(),
        is_turn,
        is_room,
    };
    rt.spawn(async move {
        let thread_id = req.thread_id.clone();
        let turn_id = req.turn_id.clone();
        let finish = match run_host(req, mode, action, input_rx, &tx).await {
            Ok(HostFinish::Turn(event)) => *event,
            Ok(HostFinish::Cancelled) if is_turn => {
                LiveTurnEvent::TurnCancelled { thread_id, turn_id }
            }
            Ok(HostFinish::Action | HostFinish::Cancelled) => {
                LiveTurnEvent::SessionActionFinished {
                    thread_id,
                    turn_id,
                    error: None,
                }
            }
            Err(message) if is_turn => LiveTurnEvent::TurnError {
                thread_id,
                turn_id,
                message,
            },
            Err(message) => LiveTurnEvent::SessionActionFinished {
                thread_id,
                turn_id,
                error: Some(message),
            },
        };
        let _ = tx.send(finish);
    });
    (handle, rx)
}

enum HostFinish {
    Turn(Box<LiveTurnEvent>),
    Action,
    Cancelled,
}

async fn run_host(
    mut req: LiveTurnRequest,
    mode: WorkMode,
    action: LocalSessionAction,
    input: mpsc::UnboundedReceiver<LocalSessionInput>,
    tx: &mpsc::UnboundedSender<LiveTurnEvent>,
) -> Result<HostFinish, String> {
    if let Some(remote_target) = req.remote_ssh.take() {
        return run_remote_host(remote_target, req, mode, action, input, tx).await;
    }
    run_local_host(req, mode, action, input, tx).await
}

struct StreamLoopResult {
    saw_done: bool,
    cancelled: bool,
    final_event: Option<LiveTurnEvent>,
}

#[allow(clippy::too_many_arguments)]
async fn pump_desktop_stdio_loop<W, R>(
    thread_id: &str,
    turn_id: &str,
    is_turn: bool,
    is_room: bool,
    desktop_session: Option<&Path>,
    local_child_pid: Option<u32>,
    start: LocalSessionStart,
    mut writer: W,
    reader: R,
    mut input: mpsc::UnboundedReceiver<LocalSessionInput>,
    tx: &mpsc::UnboundedSender<LiveTurnEvent>,
    mut on_force_cancel: impl FnMut(),
) -> Result<StreamLoopResult, String>
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncRead + Unpin,
{
    let mut fast_bound = false;
    let mut saw_done = false;
    let mut final_event = None;
    let mut lines = BufReader::new(reader).lines();
    let mut cancelled_at = None;
    let start_sent = write_frame(&mut writer, &start).await.is_ok();
    loop {
        tokio::select! {
            command = input.recv(), if start_sent && cancelled_at.is_none() => {
                let command = command.unwrap_or(if is_room {
                    LocalSessionInput::RoomClose
                } else {
                    LocalSessionInput::Cancel
                });
                if matches!(command, LocalSessionInput::Cancel | LocalSessionInput::RoomClose) {
                    cancelled_at = Some(tokio::time::Instant::now() + Duration::from_secs(3));
                }
                if write_frame(&mut writer, &command).await.is_err() {
                    cancelled_at.get_or_insert(tokio::time::Instant::now() + Duration::from_secs(3));
                }
            }
            _ = tokio::time::sleep_until(cancelled_at.unwrap_or_else(tokio::time::Instant::now)), if cancelled_at.is_some() => {
                on_force_cancel();
                break;
            }
            line = lines.next_line() => {
                let Some(line) = line.map_err(|err| err.to_string())? else { break };
                if let Ok(output) = serde_json::from_str::<LocalSessionOutput>(&line) {
                    if matches!(output, LocalSessionOutput::LocalDone) {
                        saw_done = true;
                        break;
                    }
                    if let LocalSessionOutput::RoomMemberStream {
                        member_id: _,
                        turn_id: member_turn_id,
                        payload,
                    } = output
                    {
                        if cancelled_at.is_none()
                            && let Some(event) = decode_room_member_stream(
                                thread_id,
                                &member_turn_id,
                                &payload,
                            )
                            && !matches!(event, LiveTurnEvent::TurnComplete { .. })
                        {
                            tx.send(event)
                                .map_err(|_| "Desktop session receiver closed".to_owned())?;
                        }
                        continue;
                    }
                    if cancelled_at.is_none() {
                        // A status is emitted before the first tool runs. Only bind real
                        // Fast turns, never a scenario switch or a blackboard read.
                        if is_turn && !fast_bound
                            && matches!(&output, LocalSessionOutput::LocalStatus { status }
                                if status.scenario == "research-fast")
                            && let (Some(dir), Some(pid)) = (desktop_session, local_child_pid)
                        {
                            fast_bound = crate::state::research::bind_fast_owner(dir, thread_id, pid);
                        }
                        tx.send(LiveTurnEvent::LocalOutput {
                            thread_id: thread_id.to_owned(),
                            turn_id: turn_id.to_owned(),
                            output,
                        }).map_err(|_| "Desktop session receiver closed".to_owned())?;
                    }
                } else if let Some(event) = parse_stream_json_line(&line, thread_id, turn_id) {
                    if cancelled_at.is_some() && !matches!(&event,
                        LiveTurnEvent::ToolUpdate { entry, .. }
                            if entry.status != crate::domain::ToolStatus::Running
                    ) {
                        continue;
                    }
                    if matches!(
                        event,
                        LiveTurnEvent::TurnComplete { .. } | LiveTurnEvent::TurnError { .. }
                    ) {
                        final_event = Some(event);
                    } else {
                        tx.send(event).map_err(|_| "Desktop session receiver closed".to_owned())?;
                    }
                }
            }
        }
    }
    let _ = writer.shutdown().await;
    Ok(StreamLoopResult {
        saw_done,
        cancelled: cancelled_at.is_some(),
        final_event,
    })
}

async fn run_local_host(
    req: LiveTurnRequest,
    mode: WorkMode,
    action: LocalSessionAction,
    input: mpsc::UnboundedReceiver<LocalSessionInput>,
    tx: &mpsc::UnboundedSender<LiveTurnEvent>,
) -> Result<HostFinish, String> {
    let mut cmd = Command::new(&req.harness_bin);
    let default_session = || {
        let safe_id: String = req
            .thread_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        req.workdir
            .join(".qioqio")
            .join("sessions")
            .join(format!("desktop-{safe_id}"))
    };
    let desktop_session = req.session_dir.clone();
    let session_dir = req.session_dir.unwrap_or_else(default_session);
    cmd.env("PATH", enriched_gui_path())
        .arg("chat")
        .args(["--ui", "desktop-stdio", "--workdir"])
        .arg(&req.workdir)
        .arg("--session-dir")
        .arg(session_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for overlay in &req.profile_overlays {
        cmd.arg("--profile-overlay").arg(overlay);
    }
    for (flag, value) in [
        ("--provider", req.provider.as_deref()),
        ("--model", req.model_id.as_deref()),
        ("--effort", req.effort.as_deref()),
        ("--executor", req.executor.as_deref()),
    ] {
        if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg(flag).arg(value);
        }
    }
    if let Some(script) = req
        .mock_script
        .or_else(|| {
            req.extra_env
                .iter()
                .rev()
                .find(|(key, value)| {
                    key == "QIOQIO_DESKTOP_HARNESS_MOCK_SCRIPT" && !value.is_empty()
                })
                .map(|(_, value)| PathBuf::from(value))
        })
        .or_else(|| {
            std::env::var_os("QIOQIO_DESKTOP_HARNESS_MOCK_SCRIPT")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
    {
        cmd.arg("--mock-script").arg(script);
    }
    if req.adaptive_plugins {
        cmd.env("QIOQIO_ADAPTIVE_PLUGINS", "1");
    }
    cmd.envs(req.extra_env);
    process::configure_process_group_tokio(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("Failed launching {}: {err}", req.harness_bin.display()))?;
    let child_pid = child.id();
    let mut pgid_guard = process::ProcessGroupGuard::new(child_pid);
    let stdin = child.stdin.take().ok_or("Harness stdin is unavailable")?;
    let stdout = child.stdout.take().ok_or("Harness stdout is unavailable")?;
    let stderr = child.stderr.take().ok_or("Harness stderr is unavailable")?;
    let stderr_guard = process::AbortOnDrop::new(tokio::spawn(async move {
        let mut out = String::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let clean = strip_ansi_escapes(&line);
            if out.len() < 4096 {
                out.extend(clean.chars().take(4096 - out.len()));
                out.push('\n');
            }
        }
        out
    }));
    let is_turn = matches!(action, LocalSessionAction::Turn { .. });
    let is_room = matches!(action, LocalSessionAction::RoomSession { .. });
    let start = LocalSessionStart {
        work_mode: match mode {
            WorkMode::Act => LocalWorkMode::Act,
            WorkMode::Plan => LocalWorkMode::Plan,
            WorkMode::Auto => LocalWorkMode::Auto,
            WorkMode::FullAccess => LocalWorkMode::FullAccess,
        },
        previous_scenario: req.scenario_id,
        action,
    };
    let mut force_kill = false;
    let loop_res = pump_desktop_stdio_loop(
        &req.thread_id,
        &req.turn_id,
        is_turn,
        is_room,
        desktop_session.as_deref(),
        child_pid,
        start,
        stdin,
        stdout,
        input,
        tx,
        || {
            force_kill = true;
        },
    )
    .await?;
    if force_kill {
        pgid_guard.kill_now();
        let _ = child.kill().await;
    }
    let status = child.wait().await.map_err(|err| err.to_string())?;
    if force_kill || loop_res.cancelled {
        pgid_guard.kill_now();
    }
    pgid_guard.disarm();
    let stderr = stderr_guard.into_inner().await.unwrap_or_default();
    if loop_res.cancelled {
        return Ok(HostFinish::Cancelled);
    }
    if !loop_res.saw_done || !status.success() {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!(
                "Harness session protocol ended before completion ({status}). Rebuild Desktop and qioqio-harness together."
            )
        } else {
            detail.to_owned()
        });
    }
    match (is_turn, loop_res.final_event) {
        (true, Some(event)) => Ok(HostFinish::Turn(Box::new(event))),
        (false, _) => Ok(HostFinish::Action),
        (true, None) => Err("Harness session finished without a turn result".to_owned()),
    }
}

async fn run_remote_host(
    target: RemoteSshTurnTarget,
    req: LiveTurnRequest,
    mode: WorkMode,
    action: LocalSessionAction,
    input: mpsc::UnboundedReceiver<LocalSessionInput>,
    tx: &mpsc::UnboundedSender<LiveTurnEvent>,
) -> Result<HostFinish, String> {
    use qioqio_daemon::{
        RemoteDesktopSessionSpec, RemoteHostClient, RemoteInstallStrategy, RemotePath,
        SshBootstrapConfig, SshHostSpec,
    };

    let host_spec = SshHostSpec::parse(&target.host_spec)
        .map_err(|err| format!("Invalid Remote SSH host '{}': {err}", target.host_spec))?;
    let canonical_key = host_spec.canonical_spec();

    let needs_tunnel = target.local_llm_gateway_addr.is_some();
    let reusable_client = target
        .client
        .filter(|c| !c.is_closed() && (!needs_tunnel || c.has_llm_tunnel()));

    let client = if let Some(existing) = reusable_client {
        existing
    } else {
        let cfg = SshBootstrapConfig {
            remote_binary_override: target.remote_binary_override,
            local_llm_gateway_addr: target.local_llm_gateway_addr,
            accept_new_host_key: target.accept_new_host_key,
            ..SshBootstrapConfig::default()
        };
        let connected = Arc::new(
            RemoteHostClient::connect_or_bootstrap(
                &host_spec,
                &cfg,
                &RemoteInstallStrategy::AutoPushLocal,
            )
            .await
            .map_err(|err| {
                format!(
                    "Failed connecting to Remote SSH host '{}' via qioqio-remote-server: {err}",
                    canonical_key
                )
            })?,
        );
        if let Some(slot) = &target.on_connected
            && let Ok(mut guard) = slot.lock()
            && let Some(sender) = guard.take()
        {
            let _ = sender.send((canonical_key.clone(), Arc::clone(&connected)));
        }
        connected
    };

    let profile_overlay_tomls: Vec<String> = req
        .profile_overlays
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter(|s| !s.trim().is_empty())
        .collect();

    let spec = RemoteDesktopSessionSpec {
        workdir: RemotePath::from(target.remote_workdir.clone()),
        thread_id: req.thread_id.clone(),
        provider: req.provider.clone(),
        model_id: req.model_id.clone(),
        effort: req.effort.clone(),
        executor: req.executor.clone(),
        profile: None,
        profile_overlay_tomls,
        adaptive_plugins: req.adaptive_plugins,
        extra_env: req.extra_env.clone(),
    };

    let stream = client
        .open_desktop_session(spec)
        .await
        .map_err(|err| {
            format!(
                "Failed opening remote session on '{}:{}': {err}",
                canonical_key, target.remote_workdir
            )
        })?;
    let (rd, wr) = tokio::io::split(stream.into_async_io());

    let is_turn = matches!(action, LocalSessionAction::Turn { .. });
    let is_room = matches!(action, LocalSessionAction::RoomSession { .. });
    let start = LocalSessionStart {
        work_mode: match mode {
            WorkMode::Act => LocalWorkMode::Act,
            WorkMode::Plan => LocalWorkMode::Plan,
            WorkMode::Auto => LocalWorkMode::Auto,
            WorkMode::FullAccess => LocalWorkMode::FullAccess,
        },
        previous_scenario: req.scenario_id,
        action,
    };
    let loop_res = pump_desktop_stdio_loop(
        &req.thread_id,
        &req.turn_id,
        is_turn,
        is_room,
        None,
        None,
        start,
        wr,
        rd,
        input,
        tx,
        || {},
    )
    .await?;

    if loop_res.cancelled {
        return Ok(HostFinish::Cancelled);
    }
    if !loop_res.saw_done {
        if let Some(LiveTurnEvent::TurnError { message, .. }) = loop_res.final_event {
            return Err(strip_ansi_escapes(&message));
        }
        return Err(format!(
            "Remote SSH session on '{}:{}' ended before completion. Ensure qioqio-remote-server and qioqio-harness are up to date on the remote host.",
            canonical_key, target.remote_workdir
        ));
    }
    match (is_turn, loop_res.final_event) {
        (true, Some(event)) => Ok(HostFinish::Turn(Box::new(event))),
        (false, _) => Ok(HostFinish::Action),
        (true, None) => Err("Remote SSH session finished without a turn result".to_owned()),
    }
}

/// Strips ANSI CSI escape sequences (e.g. `\x1b[2m`, `\x1b[31m`, `\x1b[0m`) from subprocess
/// stderr so desktop error banners and toasts never display raw terminal escape codes.
fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for seq_ch in chars.by_ref() {
                    if ('@'..='~').contains(&seq_ch) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    stdin: &mut W,
    value: &impl serde::Serialize,
) -> Result<(), String> {
    let mut line = serde_json::to_vec(value).map_err(|err| err.to_string())?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .await
        .map_err(|err| err.to_string())?;
    stdin.flush().await.map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::strip_ansi_escapes;

    #[test]
    fn strip_ansi_escapes_removes_tracing_color_codes() {
        let raw = "\x1b[2m2026-12-25T14:38:41.852424Z\x1b[0m \x1b[31mERROR\x1b[0m Error: HTTP 400";
        assert_eq!(
            strip_ansi_escapes(raw),
            "2026-12-25T14:38:41.852424Z ERROR Error: HTTP 400"
        );
    }
}
