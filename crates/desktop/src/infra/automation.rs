//! Strictly opt-in, owner-only (`0600`) local Unix domain socket for driving a live
//! `qioqio-desktop` instance programmatically (enabled only when `QIOQIO_DESKTOP_AUTOMATION_SOCK`
//! is explicitly set).
//!
//! Every command executes inside GPUI's authoritative foreground `AppState` actor so the live
//! Desktop window, SQLite persistence, and harness turn pipeline stay 100% identical to manual
//! user interaction.

use std::path::PathBuf;

use gpui_kit::{App, Entity};
use qioqio_daemon::{RemoteApprovalDecision, RemoteCreateThreadRequest};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::domain::{SessionStatus, TimelineItem};
use crate::state::remote_bridge::DesktopRemoteCommand;
use crate::state::{AppState, PrimaryMode};

pub struct AutomationRequest {
    pub payload: Value,
    pub reply: std::sync::mpsc::SyncSender<Value>,
}

/// Guard that removes the opt-in automation socket file on drop.
pub struct AutomationSocketGuard {
    path: PathBuf,
}

impl Drop for AutomationSocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Spawns the owner-only Unix socket listener when `QIOQIO_DESKTOP_AUTOMATION_SOCK` is set.
#[cfg(unix)]
pub fn maybe_start_automation_listener(
) -> Option<(AutomationSocketGuard, mpsc::UnboundedReceiver<AutomationRequest>)> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let raw = std::env::var("QIOQIO_DESKTOP_AUTOMATION_SOCK").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sock_path = PathBuf::from(trimmed);
    if let Some(parent) = sock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        if let Err(err) = std::fs::create_dir_all(parent) {
            tracing::warn!(%err, path = %parent.display(), "failed creating automation socket parent dir");
            return None;
        }
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }
    let listener = match UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(err) => {
            tracing::warn!(%err, path = %sock_path.display(), "failed binding desktop automation socket");
            return None;
        }
    };
    let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
    tracing::info!(path = %sock_path.display(), "desktop local automation socket listening (0600)");

    let (tx, rx) = mpsc::unbounded_channel::<AutomationRequest>();
    std::thread::Builder::new()
        .name("qioqio-desktop-automation".to_owned())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
                let Ok(mut writer) = stream.try_clone() else {
                    continue;
                };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                    continue;
                }
                let response = match serde_json::from_str::<Value>(line.trim()) {
                    Ok(payload) => {
                        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
                        if tx.send(AutomationRequest { payload, reply: reply_tx }).is_err() {
                            break;
                        }
                        reply_rx
                            .recv_timeout(std::time::Duration::from_secs(15))
                            .unwrap_or_else(|_| json!({"ok": false, "error": "desktop foreground actor timeout"}))
                    }
                    Err(err) => json!({"ok": false, "error": format!("invalid json: {err}")}),
                };
                if let Ok(mut out) = serde_json::to_string(&response) {
                    out.push('\n');
                    let _ = writer.write_all(out.as_bytes());
                    let _ = writer.flush();
                }
            }
        })
        .ok()?;

    Some((AutomationSocketGuard { path: sock_path }, rx))
}

#[cfg(not(unix))]
pub fn maybe_start_automation_listener(
) -> Option<(AutomationSocketGuard, mpsc::UnboundedReceiver<AutomationRequest>)> {
    None
}

/// Executes a single automation JSON command inside GPUI's foreground actor.
pub fn handle_automation_request(
    req: AutomationRequest,
    app_state: &Entity<AppState>,
    cx: &mut App,
) {
    let resp = dispatch_command(req.payload, app_state, cx);
    let _ = req.reply.send(resp);
}

fn dispatch_command(payload: Value, app_state: &Entity<AppState>, cx: &mut App) -> Value {
    let Some(cmd) = payload.get("cmd").and_then(Value::as_str) else {
        return json!({"ok": false, "error": "missing 'cmd' string"});
    };

    match cmd {
        "ping" => json!({
            "ok": true,
            "pid": std::process::id(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
        "get_state" => {
            let store = &app_state.read(cx).store;
            let projects: Vec<Value> = store
                .projects
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "root_path": p.root_path,
                    })
                })
                .collect();
            let threads: Vec<Value> = store
                .threads
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "project_id": t.project_id,
                        "title": t.title,
                        "status": t.status,
                        "agent_backend": t.agent_backend,
                        "model_id": t.model_id,
                        "scenario_id": t.scenario_id,
                        "work_mode": t.work_mode,
                        "reasoning_effort": t.reasoning_effort,
                        "resume_pending": t.resume_pending,
                        "timeline_len": store.timelines.get(&t.id).map_or(0, Vec::len),
                        "has_local_session": store.local_sessions.contains_key(&t.id),
                    })
                })
                .collect();
            json!({
                "ok": true,
                "primary_mode": format!("{:?}", store.primary_mode),
                "active_thread_id": store.active_thread_id,
                "active_agent_backend": store.active_agent_backend,
                "projects": projects,
                "threads": threads,
                "toasts": store.toasts.iter().map(|t| json!({
                    "level": format!("{:?}", t.level),
                    "title": t.title,
                    "detail": t.detail,
                })).collect::<Vec<_>>(),
            })
        }
        "get_thread" => {
            let tid = payload
                .get("thread_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| app_state.read(cx).store.active_thread_id.clone());
            let Some(tid) = tid else {
                return json!({"ok": false, "error": "no thread_id specified and no active thread"});
            };
            let store = &app_state.read(cx).store;
            let Some(thread) = store.threads.iter().find(|t| t.id == tid) else {
                return json!({"ok": false, "error": format!("thread '{tid}' not found")});
            };
            let timeline = store.timelines.get(&tid).cloned().unwrap_or_default();
            let is_running = matches!(
                thread.status,
                SessionStatus::Thinking
                    | SessionStatus::Streaming
                    | SessionStatus::RunningTools
                    | SessionStatus::PendingApproval
                    | SessionStatus::WaitingUserInput
                    | SessionStatus::PlanReview
            ) || store.local_sessions.contains_key(&tid);
            let pending_approvals: Vec<Value> = timeline
                .iter()
                .filter_map(|item| match item {
                    TimelineItem::ApprovalCard {
                        id,
                        tool_name,
                        target,
                        reason,
                        resolution: None,
                        ..
                    } => Some(json!({
                        "card_id": id,
                        "tool_name": tool_name,
                        "target": target,
                        "reason": reason,
                    })),
                    _ => None,
                })
                .collect();
            let pending_questions: Vec<Value> = timeline
                .iter()
                .filter_map(|item| match item {
                    TimelineItem::AskUserCard {
                        id,
                        question,
                        options,
                        submitted: false,
                        ..
                    } => Some(json!({
                        "card_id": id,
                        "question": question,
                        "options": options,
                    })),
                    _ => None,
                })
                .collect();
            let pending_plans: Vec<Value> = timeline
                .iter()
                .filter_map(|item| match item {
                    TimelineItem::ProposedPlanCard {
                        id,
                        title,
                        status: crate::domain::PlanStatus::Pending,
                        ..
                    } => Some(json!({
                        "card_id": id,
                        "title": title,
                    })),
                    _ => None,
                })
                .collect();
            json!({
                "ok": true,
                "thread": {
                    "id": thread.id,
                    "project_id": thread.project_id,
                    "title": thread.title,
                    "status": thread.status,
                    "is_running": is_running,
                    "agent_backend": thread.agent_backend,
                    "model_id": thread.model_id,
                    "scenario_id": thread.scenario_id,
                    "work_mode": thread.work_mode,
                    "reasoning_effort": thread.reasoning_effort,
                    "resume_pending": thread.resume_pending,
                },
                "pending_approvals": pending_approvals,
                "pending_questions": pending_questions,
                "pending_plans": pending_plans,
                "timeline": timeline,
            })
        }
        "select_thread" => {
            let Some(tid) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let tid = tid.to_owned();
            app_state.update(cx, |this, cx| {
                if !this.store.threads.iter().any(|t| t.id == tid) {
                    return json!({"ok": false, "error": format!("thread '{tid}' not found")});
                }
                this.store.select_thread(&tid);
                this.store.primary_mode = PrimaryMode::Workspace;
                cx.notify();
                json!({"ok": true, "active_thread_id": tid})
            })
        }
        "create_thread" => {
            let select = payload.get("select").and_then(Value::as_bool).unwrap_or(true);
            let mut req = RemoteCreateThreadRequest {
                project_id: payload.get("project_id").and_then(Value::as_str).map(ToOwned::to_owned),
                title: payload.get("title").and_then(Value::as_str).map(ToOwned::to_owned),
                initial_prompt: payload.get("initial_prompt").and_then(Value::as_str).map(ToOwned::to_owned),
                scenario: payload.get("scenario").and_then(Value::as_str).map(ToOwned::to_owned),
                work_mode: payload.get("work_mode").and_then(Value::as_str).map(ToOwned::to_owned),
                model_id: payload.get("model_id").and_then(Value::as_str).map(ToOwned::to_owned),
                agent_backend: payload.get("agent_backend").and_then(Value::as_str).map(ToOwned::to_owned),
                use_git_worktree: payload.get("use_git_worktree").and_then(Value::as_bool).unwrap_or(false),
                workdir_override: payload.get("workdir_override").and_then(Value::as_str).map(ToOwned::to_owned),
            };
            let reasoning_effort = payload
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let deferred_initial_prompt = if reasoning_effort.is_some() {
                req.initial_prompt.take()
            } else {
                None
            };
            app_state.update(cx, |this, cx| {
                let (tx, mut rx) = oneshot::channel();
                this.handle_remote_bridge_command(
                    DesktopRemoteCommand::CreateThread { req, reply: tx },
                    cx,
                );
                let created = match rx.try_recv() {
                    Ok(Ok(summary)) => summary,
                    Ok(Err(err)) => return json!({"ok": false, "error": err.to_string()}),
                    Err(_) => return json!({"ok": false, "error": "create_thread produced no reply"}),
                };
                if reasoning_effort.is_some() {
                    let (cfg_tx, _cfg_rx) = oneshot::channel();
                    this.handle_remote_bridge_command(
                        DesktopRemoteCommand::SetThreadConfig {
                            thread_id: created.id.clone(),
                            scenario: None,
                            work_mode: None,
                            model_id: None,
                            agent_backend: None,
                            reasoning_effort,
                            reply: cfg_tx,
                        },
                        cx,
                    );
                }
                if let Some(prompt) = deferred_initial_prompt {
                    let (send_tx, mut send_rx) = oneshot::channel();
                    this.handle_remote_bridge_command(
                        DesktopRemoteCommand::SendPrompt {
                            thread_id: created.id.clone(),
                            prompt,
                            chips: Vec::new(),
                            target_member_ids: Vec::new(),
                            reply: send_tx,
                        },
                        cx,
                    );
                    if let Ok(Err(err)) = send_rx.try_recv() {
                        return json!({"ok": false, "error": err.to_string()});
                    }
                }
                if select {
                    this.store.select_thread(&created.id);
                    this.store.primary_mode = PrimaryMode::Workspace;
                }
                cx.notify();
                json!({"ok": true, "thread": created})
            })
        }
        "send_prompt" => {
            let Some(prompt) = payload.get("prompt").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'prompt'"});
            };
            let prompt = prompt.to_owned();
            let tid = payload
                .get("thread_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            app_state.update(cx, |this, cx| {
                if let Some(ref tid) = tid {
                    if !this.store.threads.iter().any(|t| t.id == *tid) {
                        return json!({"ok": false, "error": format!("thread '{tid}' not found")});
                    }
                    this.store.select_thread(tid);
                    this.store.primary_mode = PrimaryMode::Workspace;
                }
                let active_tid = this.store.active_thread_id.clone();
                this.submit_prompt_and_stream(prompt, cx);
                cx.notify();
                json!({"ok": true, "thread_id": active_tid})
            })
        }
        "resolve_approval" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let Some(card_id) = payload.get("card_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'card_id'"});
            };
            let decision = match payload
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("allow_once")
            {
                "allow_session" => RemoteApprovalDecision::AllowSession,
                "deny" => RemoteApprovalDecision::Deny,
                _ => RemoteApprovalDecision::AllowOnce,
            };
            let (thread_id, card_id) = (thread_id.to_owned(), card_id.to_owned());
            app_state.update(cx, |this, cx| {
                let (tx, mut rx) = oneshot::channel();
                this.handle_remote_bridge_command(
                    DesktopRemoteCommand::ResolveApproval {
                        thread_id,
                        card_id,
                        decision,
                        reply: tx,
                    },
                    cx,
                );
                cx.notify();
                match rx.try_recv() {
                    Ok(Ok(())) => json!({"ok": true}),
                    Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
                    Err(_) => json!({"ok": false, "error": "no reply"}),
                }
            })
        }
        "resolve_plan" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let Some(card_id) = payload.get("card_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'card_id'"});
            };
            let approve = payload.get("approve").and_then(Value::as_bool).unwrap_or(true);
            let (thread_id, card_id) = (thread_id.to_owned(), card_id.to_owned());
            app_state.update(cx, |this, cx| {
                let (tx, mut rx) = oneshot::channel();
                this.handle_remote_bridge_command(
                    DesktopRemoteCommand::ResolvePlan {
                        thread_id,
                        card_id,
                        approve,
                        reply: tx,
                    },
                    cx,
                );
                cx.notify();
                match rx.try_recv() {
                    Ok(Ok(())) => json!({"ok": true}),
                    Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
                    Err(_) => json!({"ok": false, "error": "no reply"}),
                }
            })
        }
        "answer_question" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let Some(card_id) = payload.get("card_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'card_id'"});
            };
            let selected_ids: Vec<String> = payload
                .get("selected_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let custom_note = payload
                .get("custom_note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let (thread_id, card_id) = (thread_id.to_owned(), card_id.to_owned());
            app_state.update(cx, |this, cx| {
                let (tx, mut rx) = oneshot::channel();
                this.handle_remote_bridge_command(
                    DesktopRemoteCommand::AnswerQuestion {
                        thread_id,
                        card_id,
                        selected_ids,
                        custom_note,
                        reply: tx,
                    },
                    cx,
                );
                cx.notify();
                match rx.try_recv() {
                    Ok(Ok(())) => json!({"ok": true}),
                    Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
                    Err(_) => json!({"ok": false, "error": "no reply"}),
                }
            })
        }
        "cancel_turn" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let thread_id = thread_id.to_owned();
            app_state.update(cx, |this, cx| {
                let (tx, mut rx) = oneshot::channel();
                this.handle_remote_bridge_command(
                    DesktopRemoteCommand::CancelTurn { thread_id, reply: tx },
                    cx,
                );
                cx.notify();
                match rx.try_recv() {
                    Ok(Ok(())) => json!({"ok": true}),
                    Ok(Err(e)) => json!({"ok": false, "error": e.to_string()}),
                    Err(_) => json!({"ok": false, "error": "no reply"}),
                }
            })
        }
        "resume_thread" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let full_access = payload
                .get("full_access")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let thread_id = thread_id.to_owned();
            app_state.update(cx, |this, cx| {
                if !this.store.threads.iter().any(|t| t.id == thread_id) {
                    return json!({"ok": false, "error": format!("thread '{thread_id}' not found")});
                }
                let started = this.resume_interrupted_thread(thread_id.clone(), full_access, cx);
                json!({"ok": true, "thread_id": thread_id, "resumed": started})
            })
        }
        "set_work_mode" => {
            let Some(thread_id) = payload.get("thread_id").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'thread_id'"});
            };
            let Some(mode_raw) = payload.get("work_mode").and_then(Value::as_str) else {
                return json!({"ok": false, "error": "missing 'work_mode'"});
            };
            let mode = match mode_raw.trim().to_ascii_lowercase().as_str() {
                "plan" => crate::domain::WorkMode::Plan,
                "act" => crate::domain::WorkMode::Act,
                "auto" => crate::domain::WorkMode::Auto,
                "full_access" | "full-access" | "fullaccess" => crate::domain::WorkMode::FullAccess,
                other => return json!({"ok": false, "error": format!("invalid work_mode '{other}'")}),
            };
            let thread_id = thread_id.to_owned();
            app_state.update(cx, |this, cx| {
                if !this.store.threads.iter().any(|t| t.id == thread_id) {
                    return json!({"ok": false, "error": format!("thread '{thread_id}' not found")});
                }
                this.store.set_thread_work_mode_only(&thread_id, mode);
                cx.notify();
                json!({"ok": true, "thread_id": thread_id, "work_mode": mode})
            })
        }
        "navigate" => {
            let mode = payload.get("mode").and_then(Value::as_str).unwrap_or("workspace");
            app_state.update(cx, |this, cx| {
                match mode {
                    "assets" => this.store.open_assets_explorer(0.0),
                    "settings" => this.store.navigate_to_mode(PrimaryMode::Settings, 0.0, false),
                    _ => this.store.navigate_to_mode(PrimaryMode::Workspace, 0.0, false),
                }
                cx.notify();
                json!({"ok": true, "primary_mode": format!("{:?}", this.store.primary_mode)})
            })
        }
        other => json!({"ok": false, "error": format!("unknown cmd '{other}'")}),
    }
}
