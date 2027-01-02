use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    EventId, EventPayload, SessionId, SessionOwnerInfo, SessionStatus, estimate_input_tokens,
};
use qioqio_daemon::{
    BackendNotification, DaemonCompactOutcome, DaemonError, DaemonHostConfig, DaemonResult,
    DaemonRunOptions, DaemonSessionBackend, DefaultSecretRedactor, IpcEndpoint, OutboundRedactor,
    PendingHitlItem, SessionCapability, SessionContextSnapshot, WebhookConfig, WsServerConfig,
    start_daemon,
};
use qioqio_plugins::state_bridge::PauseState;
use qioqio_profiles::{CliOverrides, QioqioHome};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};

use crate::auth::scanner::ScannerEnv;
use crate::auth::store::collect_active_secret_literals;
use crate::commands::DaemonArgs;
use crate::i18n::detect_locale;
use crate::interactive::backend_hook::ControllerBackendHook;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::live_backend_hook::LiveEngineBackendHook;
use crate::interactive::rewind::RewindMode;
use crate::interactive::slash::{SlashCommand, execute_slash_command};
use crate::policy::{SecretRedactor, collect_workspace_env_secrets};
use crate::wiring::{
    apply_env_profile_defaults, is_offline_env, resolve_profiles_dir,
};

enum PendingHitlReply {
    Approval(oneshot::Sender<qioqio_plugins::m10_safety_guard::ApprovalResponse>),
    AskUser(oneshot::Sender<qioqio_plugins::m10_safety_guard::AskUserResponse>),
}

/// Outbound daemon redactor combining `M10` profile/auth literals with `DefaultSecretRedactor`.
pub struct M10OutboundRedactor {
    policy_redactor: SecretRedactor,
    default_redactor: DefaultSecretRedactor,
}

impl M10OutboundRedactor {
    pub fn new(policy_redactor: SecretRedactor) -> Self {
        Self {
            policy_redactor,
            default_redactor: DefaultSecretRedactor::new(),
        }
    }

    pub fn register_explicit_secret(&self, secret: impl Into<String>) {
        self.policy_redactor.register_explicit_secret(secret);
    }

    pub fn register_explicit_secrets(&self, secrets: impl IntoIterator<Item = String>) {
        self.policy_redactor.register_explicit_secrets(secrets);
    }
}

impl OutboundRedactor for M10OutboundRedactor {
    fn redact_text(&self, input: &str) -> String {
        let first = self.policy_redactor.redact_str(input);
        self.default_redactor.redact_text(&first)
    }
}

/// Bridges a live [`InteractiveSessionController`] into [`qioqio_daemon::DaemonSessionBackend`].
pub struct ControllerDaemonBackend {
    session_id: SessionId,
    ctrl: InteractiveSessionController,
    status: Arc<StdRwLock<SessionStatus>>,
    pending_hitl: Arc<AsyncMutex<HashMap<String, (PendingHitlItem, PendingHitlReply)>>>,
    pause_tx: Option<watch::Sender<PauseState>>,
}

impl ControllerDaemonBackend {
    pub fn new(
        ctrl: InteractiveSessionController,
        event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        hitl_rx: mpsc::Receiver<HitlUiRequest>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>) {
        Self::new_with_exit_notify(ctrl, event_rx, hitl_rx, None)
    }

    pub fn new_with_exit_notify(
        ctrl: InteractiveSessionController,
        mut event_rx: mpsc::UnboundedReceiver<ControllerEvent>,
        mut hitl_rx: mpsc::Receiver<HitlUiRequest>,
        exit_on_turn_end: Option<Arc<tokio::sync::Notify>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>) {
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let status = Arc::new(StdRwLock::new(SessionStatus::Active));
        let pending_hitl: Arc<AsyncMutex<HashMap<String, (PendingHitlItem, PendingHitlReply)>>> =
            Arc::new(AsyncMutex::new(HashMap::new()));

        let ev_tx = notify_tx.clone();
        let ev_status = Arc::clone(&status);
        tokio::spawn(async move {
            let mut saw_running = false;
            while let Some(ev) = event_rx.recv().await {
                match ev {
                    ControllerEvent::EventObserved(envelope) => {
                        let _ = ev_tx.send(BackendNotification::Event(envelope));
                    }
                    ControllerEvent::StatusChanged(ui_state) => {
                        if matches!(ui_state, RunUiState::Running) {
                            saw_running = true;
                        }
                        let mapped = match ui_state {
                            RunUiState::Idle | RunUiState::Running => SessionStatus::Active,
                            RunUiState::AwaitingApproval => SessionStatus::Paused,
                        };
                        if let Ok(mut g) = ev_status.write() {
                            *g = mapped;
                        }
                        let _ = ev_tx.send(BackendNotification::StatusChanged(mapped));
                        if matches!(ui_state, RunUiState::Idle)
                            && saw_running
                            && let Some(notify) = &exit_on_turn_end
                        {
                            saw_running = false;
                            notify.notify_one();
                        }
                    }
                    ControllerEvent::InterceptionRequested(banner) => {
                        let _ = ev_tx.send(BackendNotification::ActionableAlert {
                            kind: format!("{:?}", banner.kind),
                            message: format!("{}: {}", banner.target, banner.reason),
                            options: vec![
                                "allow_once".to_owned(),
                                "allow_session".to_owned(),
                                "keep_blocked".to_owned(),
                            ],
                        });
                    }
                    ControllerEvent::ErrorNotice(err) => {
                        let _ = ev_tx.send(BackendNotification::ActionableAlert {
                            kind: "error".to_owned(),
                            message: err,
                            options: Vec::new(),
                        });
                    }
                    _ => {}
                }
            }
        });

        let hitl_tx = notify_tx;
        let hitl_map = Arc::clone(&pending_hitl);
        tokio::spawn(async move {
            let mut seq = 0u64;
            while let Some(req) = hitl_rx.recv().await {
                seq = seq.saturating_add(1);
                let req_id = format!("hitl-{seq}");
                match req {
                    HitlUiRequest::Approve { request, reply } => {
                        let item = PendingHitlItem {
                            request_id: req_id.clone(),
                            prompt: format!("Approve tool '{}'?", request.tool_name),
                            high_risk_reason: request.reason,
                            options: Vec::new(),
                            default_option: None,
                            high_risk: false,
                            is_ask_user: false,
                        };
                        hitl_map
                            .lock()
                            .await
                            .insert(req_id, (item.clone(), PendingHitlReply::Approval(reply)));
                        let _ = hitl_tx.send(BackendNotification::PendingHitl(item));
                    }
                    HitlUiRequest::AskUser { request, reply } => {
                        let item = PendingHitlItem {
                            request_id: req_id.clone(),
                            prompt: request.question.clone(),
                            high_risk_reason: if request.options.is_empty() {
                                "ask_user".to_owned()
                            } else {
                                format!("options: {}", request.options.join(" | "))
                            },
                            // Structured payload so attached clients render a real
                            // multi-option AskUser card instead of a binary approval.
                            options: request.options.clone(),
                            default_option: request.default_option.clone(),
                            high_risk: request.high_risk,
                            is_ask_user: true,
                        };
                        hitl_map
                            .lock()
                            .await
                            .insert(req_id, (item.clone(), PendingHitlReply::AskUser(reply)));
                        let _ = hitl_tx.send(BackendNotification::PendingHitl(item));
                    }
                }
            }
        });

        let session_id = ctrl.session_id().clone();
        let pause_tx = super::assembly::get_session_pause_sender(&session_id);
        let backend = Arc::new(Self {
            session_id,
            ctrl,
            status,
            pending_hitl,
            pause_tx,
        });
        (backend, notify_rx)
    }
}

#[async_trait]
impl DaemonSessionBackend for ControllerDaemonBackend {
    fn session_id(&self) -> SessionId {
        self.session_id.clone()
    }

    async fn status(&self) -> SessionStatus {
        self.status
            .read()
            .map(|g| *g)
            .unwrap_or(SessionStatus::Active)
    }

    async fn head_event_id(&self) -> Option<EventId> {
        self.ctrl.event_log().head().await.ok().flatten()
    }

    async fn pending_hitl(&self) -> Vec<PendingHitlItem> {
        let guard = self.pending_hitl.lock().await;
        let mut items: Vec<PendingHitlItem> =
            guard.values().map(|(item, _)| item.clone()).collect();
        items.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        items
    }

    async fn submit_follow_up(
        &self,
        prompt: String,
        attachments: Vec<qioqio_daemon::AttachmentRef>,
    ) -> DaemonResult<()> {
        if prompt.trim().is_empty() && attachments.is_empty() {
            return self
                .ctrl
                .resume_continue()
                .await
                .map_err(|e| DaemonError::Backend(e.to_string()));
        }
        let mut full = prompt;
        for att in attachments {
            let trimmed = att.path.trim();
            if !trimmed.is_empty() {
                full.push_str(&format!("\n@{trimmed}"));
            }
        }
        self.ctrl
            .submit_input(full)
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    async fn submit_steer(
        &self,
        target_agent: Option<String>,
        message: String,
    ) -> DaemonResult<()> {
        let line = match target_agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(agent) => format!("@{agent} {message}"),
            None => message,
        };
        self.ctrl
            .submit_input(line)
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    async fn submit_hitl_decision(
        &self,
        request_id: String,
        approved: bool,
        user_input: Option<String>,
    ) -> DaemonResult<()> {
        let entry = self.pending_hitl.lock().await.remove(&request_id);
        let Some((_, reply)) = entry else {
            return Err(DaemonError::Backend(format!(
                "unknown or already resolved HITL request '{request_id}'"
            )));
        };
        match reply {
            PendingHitlReply::Approval(tx) => {
                let _ = tx.send(qioqio_plugins::m10_safety_guard::ApprovalResponse {
                    approved,
                    note: user_input,
                });
            }
            PendingHitlReply::AskUser(tx) => {
                let _ = tx.send(qioqio_plugins::m10_safety_guard::AskUserResponse {
                    answered: approved,
                    answer: user_input.unwrap_or_default(),
                });
            }
        }
        Ok(())
    }

    async fn cancel_current_turn(&self, target_agent: Option<String>) -> DaemonResult<()> {
        if let Some(agent) = target_agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            execute_slash_command(SlashCommand::Kill(agent.to_owned()), &self.ctrl)
                .await
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
            return Ok(());
        }
        self.ctrl
            .cancel_turn()
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    async fn rewind(&self, target_event_id: EventId, include_workspace: bool) -> DaemonResult<()> {
        execute_slash_command(
            SlashCommand::Rewind {
                target: Some(target_event_id.as_str().to_owned()),
                mode: Some(if include_workspace {
                    RewindMode::MemoryAndWorkspace
                } else {
                    RewindMode::MemoryOnly
                }),
                force: false,
            },
            &self.ctrl,
        )
        .await
        .map_err(|e| DaemonError::Backend(e.to_string()))?;
        Ok(())
    }

    async fn compact(
        &self,
        target_tokens: Option<usize>,
        keep_recent: Option<usize>,
        request_id: Option<String>,
    ) -> DaemonResult<DaemonCompactOutcome> {
        self.ctrl
            .compact_structured(target_tokens, keep_recent, request_id)
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    async fn reload_mcp(&self) -> DaemonResult<String> {
        self.ctrl
            .reload_mcp()
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    async fn compaction_capability(&self) -> SessionCapability {
        if self.ctrl.supports_local_compaction() {
            SessionCapability::Supported
        } else {
            SessionCapability::Unsupported
        }
    }

    async fn context_snapshot(&self) -> SessionContextSnapshot {
        let hist = self.ctrl.history_plugin().history_handle();
        let msgs = hist.read().await;
        let active_context_tokens_est = Some(if msgs.is_empty() {
            0
        } else {
            estimate_input_tokens("", &msgs, std::iter::empty())
        });
        let (last_input_tokens, last_turn_input_tokens) = match self.ctrl.event_log().head().await {
            Ok(Some(head)) => self
                .ctrl
                .event_log()
                .lineage(&head)
                .await
                .ok()
                .map(|lineage| {
                    let last_req = lineage.iter().rev().find_map(|ev| match &ev.payload {
                        EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
                            Some(usage.input_tokens)
                        }
                        _ => None,
                    });
                    let last_user_idx = lineage
                        .iter()
                        .rposition(|ev| matches!(ev.payload, EventPayload::UserInput { .. }))
                        .unwrap_or(0);
                    let turn_sum: u64 = lineage[last_user_idx..]
                        .iter()
                        .filter_map(|ev| match &ev.payload {
                            EventPayload::ModelResponse { usage, .. } if usage.input_tokens > 0 => {
                                Some(usage.input_tokens)
                            }
                            _ => None,
                        })
                        .sum();
                    (last_req, (turn_sum > 0).then_some(turn_sum))
                })
                .unwrap_or((None, None)),
            _ => (None, None),
        };
        SessionContextSnapshot {
            active_context_tokens_est,
            last_input_tokens,
            last_turn_input_tokens,
            context_limit_tokens: self.ctrl.context_window_tokens(),
        }
    }

    async fn pause(&self, release_lock: bool) -> DaemonResult<()> {
        let Some(tx) = &self.pause_tx else {
            return Err(qioqio_daemon::DaemonError::Unsupported(
                "current session does not support interactive pause".to_owned(),
            ));
        };
        if tx.receiver_count() == 0 {
            return Err(qioqio_daemon::DaemonError::Unsupported(
                "current session profile has no pause-capable controller mounted".to_owned(),
            ));
        }
        if let Ok(mut g) = self.status.write() {
            *g = SessionStatus::Paused;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let _ = tx.send(PauseState {
            paused: true,
            release_lock,
            cancelled: false,
            reason: Some("daemon_pause".to_owned()),
            updated_at_ms: Some(now_ms),
        });
        Ok(())
    }

    async fn resume(&self) -> DaemonResult<()> {
        if let Ok(mut g) = self.status.write() {
            *g = SessionStatus::Active;
        }
        if let Some(tx) = &self.pause_tx {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
                .unwrap_or(0);
            let _ = tx.send(PauseState {
                paused: false,
                release_lock: false,
                cancelled: false,
                reason: None,
                updated_at_ms: Some(now_ms),
            });
        }
        Ok(())
    }

    async fn shutdown(&self) -> DaemonResult<()> {
        super::assembly::clear_session_pause_sender(&self.session_id);
        self.ctrl
            .shutdown()
            .await
            .map_err(|e| DaemonError::Backend(e.to_string()))
    }

    fn event_log_path(&self) -> Option<PathBuf> {
        Some(self.ctrl.log_path().to_path_buf())
    }
}

fn resolve_ipc_endpoint(
    explicit_path: Option<PathBuf>,
    session_key: &str,
) -> DaemonResult<IpcEndpoint> {
    if let Some(p) = explicit_path {
        #[cfg(unix)]
        {
            return Ok(IpcEndpoint::UnixSocket(p));
        }
        #[cfg(windows)]
        {
            return Ok(IpcEndpoint::NamedPipe(p.to_string_lossy().into_owned()));
        }
    }
    IpcEndpoint::default_for_session(session_key)
}

/// Expands a leading `~` or `~/` (or `~\` on Windows) against `HOME` / `USERPROFILE` so
/// `ssh://host/~/repo` tunnels whose shell quotes `'~/repo'` resolve reliably on the remote host.
fn expand_daemon_workdir(raw: &std::path::Path) -> PathBuf {
    let text = raw.to_string_lossy();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    if let Some(home_dir) = home {
        if text == "~" {
            return PathBuf::from(home_dir);
        }
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return PathBuf::from(home_dir).join(rest);
        }
    }
    raw.to_path_buf()
}

fn load_daemon_profile(
    args: &DaemonArgs,
) -> anyhow::Result<(qioqio_profiles::ProfileConfig, qioqio_profiles::UserAuxConfig)> {
    let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
    let overrides = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        context_window: args.context_window,
        compaction_trigger_pct: args.compaction_trigger_pct,
        compaction_token_threshold: args.compaction_token_threshold,
        max_steps: args.max_steps,
        max_tokens: args.max_tokens,
        max_wall_secs: args.max_wall_secs,
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    let (loaded, has_overlays) = super::profile::load_effective_profile_5layer_for_repo(
        &profiles_dir,
        &args.workdir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &args.profile_overlays,
        Some(&overrides),
        args.untrusted_repo,
    )?;
    let mut profile = loaded.profile;
    apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        false,
        args.mock_script.is_some() || is_offline_env(),
    )?;
    super::profile::apply_env_context_overrides(
        &mut profile,
        args.context_window.is_some(),
        args.compaction_trigger_pct.is_some(),
        args.compaction_token_threshold.is_some(),
    )?;
    if let Some(steps) = args.max_steps {
        profile.safety.budget.max_steps = steps;
    }
    if let Some(tokens) = args.max_tokens {
        profile.safety.budget.max_tokens = tokens;
    }
    if let Some(secs) = args.max_wall_secs {
        profile.safety.budget.max_wall_secs = secs;
    }
    Ok((profile, loaded.user_aux))
}

/// Runs `qioqio-harness daemon`, hosting a real [`InteractiveSessionController`] over local IPC,
/// `--stdio` (`ssh://`), and/or authenticated WebSocket (`--ws`).
pub async fn exec_daemon(mut args: DaemonArgs) -> anyhow::Result<()> {
    args.workdir = expand_daemon_workdir(&args.workdir);
    if !args.workdir.exists() || !args.workdir.is_dir() {
        anyhow::bail!(
            "daemon workdir '{}' does not exist or is not a directory",
            args.workdir.display()
        );
    }

    let (profile, user_aux) = load_daemon_profile(&args)?;
    let qioqio_home = QioqioHome::resolve(None);
    let locale = detect_locale(user_aux.language.as_deref());
    let session_dir = args.session_dir.clone().or_else(|| {
        args.session_id
            .as_deref()
            .map(|sid| args.workdir.join(".qioqio").join("sessions").join(sid))
    });

    let env_secrets = collect_workspace_env_secrets(&args.workdir);
    let mut explicit_cred_secrets = Vec::new();
    if !cfg!(test) {
        let env = ScannerEnv::from_env();
        for s in collect_active_secret_literals(Some(&qioqio_home), &env) {
            if !explicit_cred_secrets.contains(&s) {
                explicit_cred_secrets.push(s);
            }
        }
    }

    let hook: Arc<dyn ControllerBackendHook> = Arc::new(LiveEngineBackendHook::new());
    let cfg = ControllerConfig {
        profile,
        workdir: args.workdir.clone(),
        session_dir,
        resume: args.resume.clone(),
        initial_prompt: None,
        mock_script: args.mock_script.clone(),
        run_stop_without_writes: true,
        locale,
        qioqio_home: Some(qioqio_home),
    };
    let spawn_opts = ControllerSpawnOptions {
        user_aux: Some(user_aux),
        backend_hook: hook,
        untrusted_repo: args.untrusted_repo,
        explicit_profile: args.profile != "minimal" || !args.profile_overlays.is_empty(),
        session_id: args
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(SessionId::from_string),
        resume_continue: args.resume_continue,
        ..ControllerSpawnOptions::default()
    };

    let (ctrl, event_rx, hitl_rx) =
        InteractiveSessionController::spawn_with_options(cfg, spawn_opts).await?;
    let live_policy_redactor = ctrl.secret_redactor();
    live_policy_redactor.add_literals(env_secrets);
    live_policy_redactor.register_explicit_secrets(explicit_cred_secrets);
    let outbound_redactor = Arc::new(M10OutboundRedactor::new(live_policy_redactor));
    let session_key = args
        .session_id
        .clone()
        .unwrap_or_else(|| ctrl.session_id().as_str().to_owned());
    let exit_notify = args
        .exit_on_turn_end
        .then(|| Arc::new(tokio::sync::Notify::new()));
    let (backend, notify_rx) = ControllerDaemonBackend::new_with_exit_notify(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        exit_notify.clone(),
    );

    let has_auth_token = args.token.is_some();
    let options = build_daemon_run_options(&args, &session_key, outbound_redactor)?;

    let backend_shutdown = Arc::clone(&backend);
    let running = start_daemon(backend, notify_rx, options).await?;
    if let Some(lock) = ctrl.write_lock() {
        let mut owner_info =
            SessionOwnerInfo::current("daemon", Some(running.host.session_id().as_str()));
        if let Some(ep) = running.ipc_endpoint.as_ref() {
            owner_info = owner_info.with_ipc(ep.to_target_string(), has_auth_token);
        }
        if let Err(err) = lock.update_owner_info(&owner_info) {
            tracing::warn!(error = %err, "failed updating daemon owner metadata in session lock");
        }
    }
    if !args.stdio {
        eprintln!(
            "qioqio-daemon listening session={} ipc={:?} ws={:?}",
            running.host.session_id(),
            running.ipc_endpoint,
            running.ws_local_addr
        );
    }

    let shutdown_host = Arc::clone(&running.host);
    let mut exit_triggered = false;
    let wait_outcome = tokio::select! {
        res = running.wait() => res.map(|_| ()),
        _ = async {
            if let Some(notify) = &exit_notify {
                notify.notified().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            exit_triggered = true;
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            shutdown_host.trigger_shutdown();
            let _ = std::io::Write::flush(&mut std::io::stdout());
            Ok(())
        }
        _ = tokio::signal::ctrl_c() => {
            shutdown_host.trigger_shutdown();
            Ok(())
        }
    };
    let _ = backend_shutdown.shutdown().await;
    let _ = exit_triggered;
    wait_outcome?;
    Ok(())
}

fn build_daemon_run_options(
    args: &DaemonArgs,
    session_key: &str,
    outbound_redactor: Arc<M10OutboundRedactor>,
) -> anyhow::Result<DaemonRunOptions> {
    let ws_config = if let Some(raw_ws) = &args.ws {
        let addr: SocketAddr = raw_ws.parse()?;
        Some(if addr.ip().is_loopback() {
            WsServerConfig::loopback(addr.port(), args.token.clone())
        } else {
            WsServerConfig::remote(addr, args.token.clone().unwrap_or_default())
        })
    } else {
        None
    };
    let ipc_endpoint = if args.ipc_path.is_some() || !args.stdio {
        Some(resolve_ipc_endpoint(args.ipc_path.clone(), session_key)?)
    } else {
        None
    };
    let webhook = args.webhook.as_ref().map(|url| {
        let mut w = WebhookConfig::new(url.clone());
        if let Some(tok) = &args.token {
            w = w.with_bearer_token(tok.clone());
        }
        w
    });
    Ok(DaemonRunOptions {
        ipc_endpoint,
        ws_config,
        stdio: args.stdio,
        host_config: DaemonHostConfig {
            auth_token: args.token.clone(),
            redactor: outbound_redactor,
            webhook,
            ..DaemonHostConfig::default()
        },
    })
}
