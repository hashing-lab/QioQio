//! AppState async controllers for Remote-SSH projects (`qioqio-remote-server`) and
//! Mobile / Browser Remote Hub (`RemoteHubServer` + QR device pairing + Kill Switch).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::Context;
use qioqio_daemon::{
    DeviceRole, MultiSessionManager, PairChallengeStatus, RelayConnectionStatus, RelayHostConfig,
    RemoteControlRequest, RemoteControlResponse, RemoteHostClient, RemoteHubConfig,
    RemoteHubServer, RemoteHubState, RemoteInstallStrategy, RemotePairingStore, RemotePath,
    SshBootstrapConfig, SshHostSpec, spawn_relay_host_connector,
};
use uuid::Uuid;

use crate::domain::{ExecutionLocationKind, NO_PROJECT_ID, Project, ToastLevel, WorkspaceStrategy};
use crate::infra::config::DesktopConfig;
use crate::state::live_turn::RemoteSshTurnTarget;
use crate::state::remote_bridge::{DesktopRemoteBridge, DesktopRemoteCommand};
use crate::state::remote_workspace::{
    DesktopRemoteHubHandle, RemoteHostStatus, remote_git_to_snapshot, remote_project_display_name,
};

use super::{AppState, DesktopStore};

impl DesktopStore {
    /// Registers or focuses a Remote-SSH project (`Project.remote_host_id = Some(host_spec)`).
    pub fn add_remote_project(&mut self, host_spec: String, remote_path: String) -> String {
        let clean_host = host_spec.trim().to_owned();
        let clean_path = remote_path.trim().to_owned();
        let name = remote_project_display_name(&clean_path, &clean_host);

        let proj_id = if let Some(existing) = self.projects.iter_mut().find(|p| {
            p.remote_host_id.as_deref() == Some(clean_host.as_str()) && p.root_path == clean_path
        }) {
            existing.collapsed = false;
            existing.id.clone()
        } else {
            let id = format!("proj-ssh-{}", &Uuid::new_v4().to_string()[..8]);
            let proj = Project {
                id: id.clone(),
                name,
                root_path: clean_path,
                default_branch: "main".into(),
                git_remote: format!("ssh://{clean_host}"),
                collapsed: false,
                module_overrides: Default::default(),
                module_option_overrides: Default::default(),
                remote_host_id: Some(clean_host),
            };
            let _ = self.db.upsert_project(&proj);
            self.projects.push(proj);
            id
        };

        let tid = self.create_thread(Some(proj_id), Some("Remote thread".into()));
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.db.upsert_thread(t);
        }
        tid
    }

    /// Returns the local loopback `qioqiod` Gateway address eligible for reverse `LlmTunnel`.
    #[must_use]
    pub fn local_loopback_gateway_addr(&self) -> Option<SocketAddr> {
        self.http_client
            .gateway_config()
            .and_then(|g| {
                g.base_url
                    .strip_prefix("http://")
                    .and_then(|hp| hp.split('/').next())
                    .and_then(|hp| hp.parse::<SocketAddr>().ok())
            })
            .filter(|addr| addr.ip().is_loopback())
    }

    /// Resolves `(host_spec, remote_workdir)` when `thread_id` targets a Remote SSH environment
    /// (either via a bound remote SSH project or an explicit Remote SSH draft selection).
    #[must_use]
    pub fn remote_ssh_target_for_thread(&self, thread_id: &str) -> Option<(String, String)> {
        let thread = self.threads.iter().find(|t| t.id == thread_id)?;
        if thread.project_id == NO_PROJECT_ID {
            if self.draft_execution_location == ExecutionLocationKind::RemoteSsh {
                let host = self
                    .draft_remote_host
                    .as_deref()
                    .map(str::trim)
                    .filter(|h| !h.is_empty())?;
                return Some((host.to_owned(), "~".to_owned()));
            }
            return None;
        }
        let proj = self.projects.iter().find(|p| p.id == thread.project_id)?;
        let host = proj
            .remote_host_id
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())?;
        let path = proj.root_path.trim();
        let remote_wd = if path.is_empty() { "~" } else { path };
        Some((host.to_owned(), remote_wd.to_owned()))
    }

    /// Resolves `(host_spec, remote_workdir)` for the currently active thread / project.
    #[must_use]
    pub fn active_remote_ssh_target(&self) -> Option<(String, String)> {
        if let Some(tid) = self.active_thread_id.as_deref() {
            return self.remote_ssh_target_for_thread(tid);
        }
        if let Some(proj) = self.active_project()
            && let Some(host) = proj
                .remote_host_id
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
        {
            let path = proj.root_path.trim();
            return Some((
                host.to_owned(),
                if path.is_empty() {
                    "~".to_owned()
                } else {
                    path.to_owned()
                },
            ));
        }
        if self.draft_execution_location == ExecutionLocationKind::RemoteSsh
            && let Some(host) = self
                .draft_remote_host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
        {
            return Some((host.to_owned(), "~".to_owned()));
        }
        None
    }
}

impl AppState {
    /// Builds a [`RemoteSshTurnTarget`] reusing any live pooled [`RemoteHostClient`] and wiring
    /// a background cache-back callback whenever an auto-reconnect occurs.
    pub(crate) fn build_remote_ssh_turn_target(
        &self,
        host_spec_raw: String,
        remote_workdir: String,
        cx: &mut Context<Self>,
    ) -> RemoteSshTurnTarget {
        let host_key = SshHostSpec::parse(&host_spec_raw)
            .map(|h| h.canonical_spec())
            .unwrap_or_else(|_| host_spec_raw.trim().to_owned());
        let local_gw_addr = if self.store.remote_ssh_modal.use_local_llm_tunnel {
            self.store.local_loopback_gateway_addr()
        } else {
            None
        };
        let existing_client = self
            .store
            .remote_workspace
            .clients
            .get(&host_key)
            .or_else(|| self.store.remote_workspace.clients.get(host_spec_raw.trim()))
            .filter(|c| !c.is_closed() && (local_gw_addr.is_none() || c.has_llm_tunnel()))
            .cloned();
        let explicit_bin = (!self.store.remote_ssh_modal.remote_binary.trim().is_empty())
            .then(|| self.store.remote_ssh_modal.remote_binary.trim().to_owned());
        let (tx, rx) = tokio::sync::oneshot::channel::<(String, Arc<RemoteHostClient>)>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<(
            String,
            Arc<RemoteHostClient>,
            Option<qioqio_daemon::RemoteServerInfo>,
        )>();
        let rt = self.store.runtime.clone();
        rt.spawn(async move {
            if let Ok((connected_key, client)) = rx.await {
                let info = client.host_info().await.ok();
                let _ = done_tx.send((connected_key, client, info));
            }
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((connected_key, client, info)) = done_rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(info) = info {
                        this.store.remote_workspace.statuses.insert(
                            connected_key.clone(),
                            RemoteHostStatus::Connected { info, rtt_ms: 0 },
                        );
                    }
                    this.store
                        .remote_workspace
                        .clients
                        .insert(connected_key, client);
                    cx.notify();
                });
            }
        })
        .detach();
        RemoteSshTurnTarget {
            host_spec: host_key,
            remote_workdir,
            client: existing_client,
            local_llm_gateway_addr: local_gw_addr,
            accept_new_host_key: self.store.remote_ssh_modal.accept_new_host_key,
            remote_binary_override: explicit_bin,
            on_connected: Some(Arc::new(std::sync::Mutex::new(Some(tx)))),
        }
    }

    /// Opens the "Open Remote Folder via SSH" GPUI modal.
    pub fn open_remote_ssh_modal(&mut self, cx: &mut Context<Self>) {
        self.store.remote_ssh_modal.open = true;
        self.store.remote_ssh_modal.error = None;
        cx.notify();
    }

    /// Connects to (or reuses) a persistent `qioqio-remote-server` over SSH and lists `path`.
    pub fn browse_remote_ssh_folder(
        &mut self,
        host_raw: String,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let host_trimmed = host_raw.trim().to_owned();
        let host_spec = match SshHostSpec::parse(&host_trimmed) {
            Ok(h) => h,
            Err(err) => {
                self.store.remote_ssh_modal.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let host_key = host_spec.canonical_spec();
        self.store.remote_ssh_modal.host_spec = host_trimmed;
        self.store.remote_ssh_modal.loading = true;
        self.store.remote_ssh_modal.error = None;
        let use_tunnel = self.store.remote_ssh_modal.use_local_llm_tunnel;
        let accept_new_host_key = self.store.remote_ssh_modal.accept_new_host_key;
        let explicit_bin = (!self.store.remote_ssh_modal.remote_binary.trim().is_empty())
            .then(|| self.store.remote_ssh_modal.remote_binary.trim().to_owned());
        let local_gw_addr = if use_tunnel {
            self.store.local_loopback_gateway_addr()
        } else {
            None
        };
        let existing_client = self
            .store
            .remote_workspace
            .clients
            .get(&host_key)
            .filter(|c| !c.is_closed() && (local_gw_addr.is_none() || c.has_llm_tunnel()))
            .cloned();
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let client_res = if let Some(c) = existing_client {
                Ok(c)
            } else {
                let cfg = SshBootstrapConfig {
                    remote_binary_override: explicit_bin,
                    local_llm_gateway_addr: local_gw_addr,
                    accept_new_host_key,
                    ..SshBootstrapConfig::default()
                };
                RemoteHostClient::connect_or_bootstrap(
                    &host_spec,
                    &cfg,
                    &RemoteInstallStrategy::AutoPushLocal,
                )
                .await
                .map(Arc::new)
            };

            let out = match client_res {
                Ok(client) => {
                    let info = client.host_info().await.ok();
                    let list_req = RemoteControlRequest::ListDir {
                        path: path.map(RemotePath::from),
                        include_hidden: false,
                    };
                    match client.control_request(list_req).await {
                        Ok(RemoteControlResponse::ListDir {
                            resolved_path,
                            entries,
                        }) => Ok((client, info, resolved_path, entries)),
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected ListDir response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(out);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                this.store.remote_ssh_modal.loading = false;
                match res {
                    Ok((client, info, resolved_path, entries)) => {
                        this.store.remote_ssh_modal.remote_os = Some(client.remote_os);
                        this.store.remote_ssh_modal.current_path =
                            resolved_path.as_str().to_owned();
                        this.store.remote_ssh_modal.path_sync_rev =
                            this.store.remote_ssh_modal.path_sync_rev.wrapping_add(1);
                        this.store.remote_ssh_modal.entries = entries;
                        this.store.remote_ssh_modal.error = None;
                        if let Some(info) = info {
                            this.store.remote_workspace.statuses.insert(
                                host_key.clone(),
                                RemoteHostStatus::Connected { info, rtt_ms: 0 },
                            );
                        }
                        this.store
                            .remote_workspace
                            .clients
                            .insert(host_key, client);
                    }
                    Err(err) => {
                        this.store.remote_workspace.clients.remove(&host_key);
                        this.store.remote_ssh_modal.error = Some(err.clone());
                        this.store
                            .remote_workspace
                            .statuses
                            .insert(host_key, RemoteHostStatus::Error(err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Mounts the chosen remote SSH directory as a Desktop project, refreshes its remote Git Diff
    /// into `DiffPanel`, and persists it into SQLite v12.
    pub fn open_remote_ssh_project_live(
        &mut self,
        host_raw: String,
        remote_path: String,
        cx: &mut Context<Self>,
    ) {
        let host_spec = match SshHostSpec::parse(host_raw.trim()) {
            Ok(h) => h,
            Err(err) => {
                self.store.remote_ssh_modal.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let path_trimmed = remote_path.trim().to_owned();
        if path_trimmed.is_empty() {
            self.store.remote_ssh_modal.error =
                Some("Please enter or select a remote directory path".to_owned());
            cx.notify();
            return;
        }
        let host_key = host_spec.canonical_spec();
        let tid = self
            .store
            .add_remote_project(host_key.clone(), path_trimmed.clone());
        self.store.remote_ssh_modal.open = false;
        self.store.sync_terminal_cwd_to_active_project();
        self.store.push_toast(
            ToastLevel::Success,
            "Opened Remote SSH Project",
            Some(format!("{host_key}:{path_trimmed}")),
        );
        cx.notify();

        // Refresh remote Git status, Diff, and top-level directory listing via the connected client.
        if let Some(client) = self.store.remote_workspace.clients.get(&host_key).cloned() {
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            rt.spawn(async move {
                let wd = RemotePath::from(path_trimmed);
                let files: Vec<String> = match client
                    .control_request(RemoteControlRequest::ListDir {
                        path: Some(wd.clone()),
                        include_hidden: false,
                    })
                    .await
                {
                    Ok(RemoteControlResponse::ListDir { entries, .. }) => entries
                        .into_iter()
                        .map(|e| if e.is_dir { format!("{}/", e.name) } else { e.name })
                        .collect(),
                    _ => Vec::new(),
                };
                let snap = match client
                    .control_request(RemoteControlRequest::GitStatus {
                        workdir: wd.clone(),
                    })
                    .await
                {
                    Ok(RemoteControlResponse::GitStatus { status }) => {
                        let diff_text = match client
                            .control_request(RemoteControlRequest::GitDiff {
                                workdir: wd,
                                path: None,
                                staged: false,
                                max_bytes: None,
                            })
                            .await
                        {
                            Ok(RemoteControlResponse::GitDiff { diff, .. }) => diff,
                            _ => String::new(),
                        };
                        Some(remote_git_to_snapshot(&status, &diff_text))
                    }
                    _ => None,
                };
                let _ = tx.send((snap, files));
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                if let Ok((snap, files)) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(snap) = snap {
                            this.store.apply_git_snapshot(&tid, snap);
                        }
                        if this.store.active_thread_id.as_deref() == Some(tid.as_str()) {
                            this.store.workspace_files = files;
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    /// Returns the local loopback bind address (`127.0.0.1:<bind_port>`). Remote traffic flows
    /// through the unified public service (with automatic P2P / encrypted relay selection).
    #[must_use]
    pub fn configured_remote_hub_bind_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.store.config.remote_hub.bind_port))
    }

    /// Starts Remote Access (off by default) and automatically connects to the unified public
    /// remote service so phones and browsers can scan the QR code or open the link immediately.
    pub fn start_desktop_remote_hub(&mut self, bind_addr: SocketAddr, cx: &mut Context<Self>) {
        if self.store.desktop_remote_hub.is_some() {
            return;
        }
        let rt = self.store.runtime.clone();
        let registry_path = self.store.config.resolve_session_registry_path();
        let use_in_memory = self.store.config.use_in_memory_db;
        let effective_relay_url = self.store.config.remote_hub.effective_relay_url();
        let (bridge, mut cmd_rx) = DesktopRemoteBridge::new();
        bridge.sync_from_store(&self.store);
        let bridge_for_server = Arc::clone(&bridge);
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut cfg = RemoteHubConfig::loopback(bind_addr.port());
            cfg.bind_addr = bind_addr;
            cfg.session_registry_path = Some(registry_path);
            cfg.web_dist_dir = resolve_desktop_web_dist_dir();
            if let Some(ref dist) = cfg.web_dist_dir {
                tracing::info!(
                    web_dist = %dist.display(),
                    "desktop remote hub serving web dist bundle"
                );
            } else {
                tracing::warn!(
                    "QIOQIO_WEB_DIST not set and no clients/apps/web/dist found; desktop remote hub falling back to minimal built-in PWA shell"
                );
            }
            let pairing = if use_in_memory {
                Arc::new(RemotePairingStore::new())
            } else {
                Arc::new(
                    RemotePairingStore::with_persistence(DesktopConfig::remote_devices_path())
                        .unwrap_or_else(|_| RemotePairingStore::new()),
                )
            };
            let mgr = Arc::new(MultiSessionManager::new());
            let state = RemoteHubState::with_components(
                mgr,
                pairing,
                cfg,
                None,
                Some(bridge_for_server.clone()),
            );
            match RemoteHubServer::bind(Arc::clone(&state)).await {
                Ok(server) => {
                    let actual_addr = server.local_addr();
                    let _ = state.pairing.start_or_refresh_pairing();
                    tokio::spawn(async move {
                        let _ = server.serve().await;
                    });
                    let _ = tx.send(Ok(DesktopRemoteHubHandle {
                        listen_addr: actual_addr,
                        state,
                        bridge: bridge_for_server,
                        relay_handle: None,
                        relay_status: RelayConnectionStatus::Disconnected,
                    }));
                }
                Err(err) => {
                    let _ = tx.send(Err(err.to_string()));
                }
            }
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let maybe_state = weak
                .update(cx, |this, cx| {
                    match res {
                        Ok(handle) => {
                            let state_arc = Arc::clone(&handle.state);
                            this.store.desktop_remote_hub = Some(handle);
                            this.connect_desktop_relay(effective_relay_url, cx);
                            cx.notify();
                            Some(state_arc)
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                crate::i18n::tr(
                                    locale,
                                    "Could not enable Remote Access",
                                    "开启远程访问失败",
                                ),
                                Some(err),
                            );
                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();

            let Some(hub_state) = maybe_state else {
                return;
            };
            let mut pairing_rx = hub_state.pairing.subscribe_changes();
            let mut shutdown_rx = hub_state.subscribe_shutdown();
            let mut last_pending_ids: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            // Drive inbound mobile commands, pairing-approval notifications, and live thread sync
            // on the GPUI foreground actor so Desktop remains the single authoritative owner.
            loop {
                let tick = cx.background_executor().timer(std::time::Duration::from_millis(350));
                enum HubWake {
                    Cmd(Option<Box<DesktopRemoteCommand>>),
                    PairingChanged,
                    Shutdown,
                    Tick,
                }
                let wake = futures::select_biased! {
                    _ = futures::FutureExt::fuse(shutdown_rx.changed()) => HubWake::Shutdown,
                    cmd = futures::FutureExt::fuse(cmd_rx.recv()) => HubWake::Cmd(cmd.map(Box::new)),
                    _ = futures::FutureExt::fuse(pairing_rx.changed()) => HubWake::PairingChanged,
                    _ = futures::FutureExt::fuse(tick) => HubWake::Tick,
                };
                match wake {
                    HubWake::Shutdown => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    HubWake::Cmd(None) => break,
                    HubWake::Cmd(Some(cmd)) => {
                        let alive = weak
                            .update(cx, |this, cx| {
                                this.handle_remote_bridge_command(*cmd, cx);
                                if let Some(ref hub) = this.store.desktop_remote_hub {
                                    hub.bridge.sync_from_store(&this.store);
                                }
                                cx.notify();
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                    HubWake::PairingChanged => {
                        let pending_now = hub_state.pairing.list_pending_pairings();
                        let mut newly_claimed = Vec::new();
                        for ch in &pending_now {
                            if ch.status == PairChallengeStatus::PendingApproval
                                && last_pending_ids.insert(ch.pair_id.clone())
                            {
                                newly_claimed.push(ch.clone());
                            }
                        }
                        last_pending_ids.retain(|id| {
                            pending_now
                                .iter()
                                .any(|c| &c.pair_id == id && c.status == PairChallengeStatus::PendingApproval)
                        });
                        let alive = weak
                            .update(cx, |this, cx| {
                                for ch in newly_claimed {
                                    let locale = this.store.active_locale();
                                    let name = ch.device_name.as_deref().unwrap_or(
                                        crate::i18n::tr(locale, "New Device", "新设备"),
                                    );
                                    this.store.push_toast(
                                        ToastLevel::Info,
                                        match locale {
                                            crate::i18n::Locale::ZhCn => {
                                                format!("「{name}」请求连接")
                                            }
                                            crate::i18n::Locale::EnUs => {
                                                format!("“{name}” wants to connect")
                                            }
                                        },
                                        Some(match locale {
                                            crate::i18n::Locale::ZhCn => format!(
                                                "核对数字 {} · 点击右上角浮层即可允许",
                                                ch.confirm_code
                                            ),
                                            crate::i18n::Locale::EnUs => format!(
                                                "Code {} · Click Allow at top-right",
                                                ch.confirm_code
                                            ),
                                        }),
                                    );
                                }
                                cx.notify();
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                    }
                    HubWake::Tick => {
                        let alive = weak
                            .update(cx, |this, _cx| {
                                if let Some(ref hub) = this.store.desktop_remote_hub {
                                    hub.bridge.sync_from_store(&this.store);
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !alive {
                            break;
                        }
                    }
                }
            }
        })
        .detach();
    }

    /// Connects (or reconnects) the outbound public remote channel when Remote Access is live.
    /// When Remote Access is OFF, only persists the configured relay URL without auto-starting.
    /// Passing an empty URL (or the default hosted URL) restores the built-in default public server.
    pub fn connect_desktop_relay(&mut self, raw_relay_url: String, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let trimmed = raw_relay_url.trim().to_owned();
        let target_url = if trimmed.is_empty()
            || trimmed == crate::infra::config::DEFAULT_PUBLIC_REMOTE_URL
        {
            self.store.config.remote_hub.relay_url = None;
            crate::infra::config::DEFAULT_PUBLIC_REMOTE_URL.to_owned()
        } else {
            self.store.config.remote_hub.relay_url = Some(trimmed.clone());
            trimmed
        };
        let Some(hub) = self.store.desktop_remote_hub.as_mut() else {
            let _ = self.store.config.save(&self.store.config_path);
            cx.notify();
            return;
        };
        if let Some(prev) = hub.relay_handle.take() {
            prev.stop();
        }
        let host_id = self
            .store
            .config
            .remote_hub
            .host_id
            .get_or_insert_with(|| format!("host-{}", &Uuid::new_v4().simple().to_string()[..16]))
            .clone();
        let _ = self.store.config.save(&self.store.config_path);

        let host_secret = if self.store.config.use_in_memory_db {
            qioqio_daemon::E2eeChannel::random_hex_token().unwrap_or_else(|_| {
                format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
            })
        } else {
            match DesktopConfig::ensure_remote_host_secret() {
                Ok(s) => s,
                Err(err) => {
                    self.store.push_toast(
                        ToastLevel::Error,
                        crate::i18n::tr(locale, "Remote setup failed", "远程访问初始化失败"),
                        Some(err.to_string()),
                    );
                    cx.notify();
                    return;
                }
            }
        };

        let state_arc = Arc::clone(&hub.state);
        let cfg = RelayHostConfig {
            relay_url: target_url,
            host_id,
            host_secret,
        };
        let rt_guard = self.store.runtime.enter();
        let spawn_res = spawn_relay_host_connector(state_arc, cfg);
        drop(rt_guard);

        match spawn_res {
            Ok(relay_handle) => {
                let mut status_rx = relay_handle.subscribe_status();
                let relay_arc = Arc::new(relay_handle);
                hub.relay_status = relay_arc.status();
                hub.relay_handle = Some(Arc::clone(&relay_arc));
                let _ = hub.state.pairing.start_or_refresh_pairing();
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    while status_rx.changed().await.is_ok() {
                        let next_status = status_rx.borrow().clone();
                        let keep_watching = weak
                            .update(cx, |this, cx| {
                                if let Some(ref mut cur_hub) = this.store.desktop_remote_hub
                                    && cur_hub
                                        .relay_handle
                                        .as_ref()
                                        .is_some_and(|h| Arc::ptr_eq(h, &relay_arc))
                                {
                                    cur_hub.relay_status = next_status;
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !keep_watching {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(err) => {
                hub.relay_status = RelayConnectionStatus::Error {
                    message: err.to_string(),
                };
                self.store.push_toast(
                    ToastLevel::Error,
                    crate::i18n::tr(locale, "Invalid Server Address", "服务器地址无效"),
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Stops Remote Access and disconnects all remote clients.
    pub fn stop_desktop_remote_hub(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.store.desktop_remote_hub.take() {
            if let Some(relay) = hub.relay_handle {
                relay.stop();
            }
            hub.state.trigger_shutdown();
            cx.notify();
        }
    }

    /// Generates (or refreshes) the active pairing QR code.
    pub fn start_mobile_pairing(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = &self.store.desktop_remote_hub else {
            return;
        };
        match hub.state.pairing.start_or_refresh_pairing() {
            Ok(_) => {}
            Err(err) => {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Warning,
                    crate::i18n::tr(locale, "Unable to refresh QR", "暂时无法刷新二维码"),
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Approves a pending device connection request.
    pub fn approve_mobile_pairing(
        &mut self,
        pair_id: &str,
        role: DeviceRole,
        cx: &mut Context<Self>,
    ) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let locale = self.store.active_locale();
            match hub.state.pairing.approve_pairing(pair_id, role) {
                Ok(dev) => {
                    self.store.push_toast(
                        ToastLevel::Success,
                        crate::i18n::tr(locale, "Device Connected", "设备已连接"),
                        Some(dev.name),
                    );
                }
                Err(err) => {
                    self.store.push_toast(
                        ToastLevel::Warning,
                        crate::i18n::tr(locale, "Approval Failed", "确认失败"),
                        Some(err.to_string()),
                    );
                }
            }
            cx.notify();
        }
    }

    /// Rejects a pending device connection request.
    pub fn reject_mobile_pairing(&mut self, pair_id: &str, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let _ = hub.state.pairing.reject_pairing(pair_id);
            cx.notify();
        }
    }

    /// Removes one paired device immediately.
    pub fn revoke_mobile_device(&mut self, device_id: &str, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let _ = hub.state.revoke_device(device_id);
            cx.notify();
        }
    }

    /// Removes ALL connected devices and drops active connections.
    pub fn revoke_all_mobile_devices(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let count = hub.state.trigger_kill_switch();
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "All Devices Removed", "已移除全部设备"),
                Some(match locale {
                    crate::i18n::Locale::ZhCn => format!("已断开 {count} 台设备"),
                    crate::i18n::Locale::EnUs => format!("{count} device(s) disconnected"),
                }),
            );
            cx.notify();
        }
    }
}

/// Resolves the runtime Web SPA `dist` directory for Desktop's embedded [`RemoteHubServer`].
///
/// Priority:
/// 1. Explicit `$QIOQIO_WEB_DIST` environment variable (validated to contain `index.html`).
/// 2. Workspace-relative `clients/apps/web/dist` under current working directory or binary ancestors.
/// 3. User-level `$QIOQIO_HOME/web-dist` bundle directory.
fn resolve_desktop_web_dist_dir() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("QIOQIO_WEB_DIST") {
        let p = PathBuf::from(env_dir);
        if let Ok(canon) = qioqio_daemon::static_web::validate_web_dist_dir(&p) {
            return Some(canon);
        }
        tracing::warn!(
            path = %p.display(),
            "QIOQIO_WEB_DIST is invalid or missing index.html; checking fallback paths"
        );
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("clients/apps/web/dist"));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(5) {
            candidates.push(ancestor.join("clients/apps/web/dist"));
            candidates.push(ancestor.join("web-dist"));
        }
    }
    candidates.push(DesktopConfig::qioqio_home_dir().join("web-dist"));

    for candidate in candidates {
        if let Ok(canon) = qioqio_daemon::static_web::validate_web_dist_dir(&candidate) {
            return Some(canon);
        }
    }
    None
}
