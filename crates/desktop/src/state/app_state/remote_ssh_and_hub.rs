//! AppState async controllers for Remote-SSH projects (`qioqio-remote-server`) and
//! Mobile / Browser Remote Hub (`RemoteHubServer` + QR device pairing + Kill Switch).

use std::net::SocketAddr;
use std::sync::Arc;

use gpui_kit::Context;
use qioqio_daemon::{
    DeviceRole, MultiSessionManager, PairChallengeStatus, RelayConnectionStatus, RelayHostConfig,
    RemoteControlRequest, RemoteControlResponse, RemoteHostClient, RemoteHubConfig,
    RemoteHubServer, RemoteHubState, RemoteInstallStrategy, RemotePairingStore, RemotePath,
    SshBootstrapConfig, SshHostSpec, spawn_relay_host_connector,
};
use uuid::Uuid;

use crate::domain::{Project, ToastLevel, WorkspaceStrategy};
use crate::infra::config::DesktopConfig;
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
}

impl AppState {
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
        let host_key = host_spec.destination();
        self.store.remote_ssh_modal.host_spec = host_trimmed;
        self.store.remote_ssh_modal.loading = true;
        self.store.remote_ssh_modal.error = None;
        let use_tunnel = self.store.remote_ssh_modal.use_local_llm_tunnel;
        let accept_new_host_key = self.store.remote_ssh_modal.accept_new_host_key;
        let explicit_bin = (!self.store.remote_ssh_modal.remote_binary.trim().is_empty())
            .then(|| self.store.remote_ssh_modal.remote_binary.trim().to_owned());
        let existing_client = self.store.remote_workspace.clients.get(&host_key).cloned();
        let local_gw_addr = if use_tunnel {
            self.store
                .http_client
                .gateway_config()
                .and_then(|g| {
                    g.base_url
                        .strip_prefix("http://")
                        .and_then(|hp| hp.split('/').next())
                        .and_then(|hp| hp.parse::<SocketAddr>().ok())
                })
                .filter(|addr| addr.ip().is_loopback())
        } else {
            None
        };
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
        let host_key = host_spec.destination();
        let tid = self
            .store
            .add_remote_project(host_key.clone(), path_trimmed.clone());
        self.store.remote_ssh_modal.open = false;
        self.store.push_toast(
            ToastLevel::Success,
            "Opened Remote SSH Project",
            Some(format!("{host_key}:{path_trimmed}")),
        );
        cx.notify();

        // Refresh remote Git status & Diff into native DiffPanel if host is already connected.
        if let Some(client) = self.store.remote_workspace.clients.get(&host_key).cloned() {
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            rt.spawn(async move {
                let wd = RemotePath::from(path_trimmed);
                let status = match client
                    .control_request(RemoteControlRequest::GitStatus {
                        workdir: wd.clone(),
                    })
                    .await
                {
                    Ok(RemoteControlResponse::GitStatus { status }) => status,
                    _ => return,
                };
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
                let _ = tx.send(remote_git_to_snapshot(&status, &diff_text));
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                if let Ok(snap) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        this.store.apply_git_snapshot(&tid, snap);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    /// Starts the opt-in Mobile/Browser [`RemoteHubServer`] (off by default) bound to `bind_addr`,
    /// bridging live Desktop threads and optionally connecting the outbound E2EE Relay v2 tunnel.
    pub fn start_desktop_remote_hub(&mut self, bind_addr: SocketAddr, cx: &mut Context<Self>) {
        if self.store.desktop_remote_hub.is_some() {
            return;
        }
        let rt = self.store.runtime.clone();
        let registry_path = self.store.config.resolve_session_registry_path();
        let use_in_memory = self.store.config.use_in_memory_db;
        let saved_relay_url = self.store.config.remote_hub.relay_url.clone();
        let (bridge, mut cmd_rx) = DesktopRemoteBridge::new();
        bridge.sync_from_store(&self.store);
        let bridge_for_server = Arc::clone(&bridge);
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut cfg = RemoteHubConfig::loopback(bind_addr.port());
            cfg.bind_addr = bind_addr;
            cfg.session_registry_path = Some(registry_path);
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
                            let url = handle.base_http_url();
                            let state_arc = Arc::clone(&handle.state);
                            this.store.desktop_remote_hub = Some(handle);
                            this.store.push_toast(
                                ToastLevel::Success,
                                "Mobile/Browser Remote Hub Started",
                                Some(url),
                            );
                            if let Some(relay_url) = saved_relay_url.filter(|u| !u.trim().is_empty()) {
                                this.connect_desktop_relay(relay_url, cx);
                            }
                            cx.notify();
                            Some(state_arc)
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Failed Starting Remote Hub",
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
                    Cmd(Option<DesktopRemoteCommand>),
                    PairingChanged,
                    Shutdown,
                    Tick,
                }
                let wake = futures::select_biased! {
                    _ = futures::FutureExt::fuse(shutdown_rx.changed()) => HubWake::Shutdown,
                    cmd = futures::FutureExt::fuse(cmd_rx.recv()) => HubWake::Cmd(cmd),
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
                                this.handle_remote_bridge_command(cmd, cx);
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
                                    this.store.push_toast(
                                        ToastLevel::Info,
                                        format!(
                                            "Mobile pairing request: {}",
                                            ch.device_name.as_deref().unwrap_or("Remote Device")
                                        ),
                                        Some(format!("Confirm code {} in Settings → Network", ch.confirm_code)),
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

    /// Connects (or reconnects) the outbound zero-knowledge E2EE Relay v2 tunnel for mobile access.
    pub fn connect_desktop_relay(&mut self, raw_relay_url: String, cx: &mut Context<Self>) {
        let trimmed = raw_relay_url.trim().to_owned();
        if trimmed.is_empty() {
            self.disconnect_desktop_relay(cx);
            return;
        }
        let Some(hub) = self.store.desktop_remote_hub.as_mut() else {
            self.store.config.remote_hub.relay_url = Some(trimmed);
            let _ = self.store.config.save(&self.store.config_path);
            let port = self.store.config.remote_hub.bind_port;
            self.start_desktop_remote_hub(SocketAddr::from(([127, 0, 0, 1], port)), cx);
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
        self.store.config.remote_hub.relay_url = Some(trimmed.clone());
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
                        "Relay Host Secret Error",
                        Some(err.to_string()),
                    );
                    cx.notify();
                    return;
                }
            }
        };

        let state_arc = Arc::clone(&hub.state);
        let cfg = RelayHostConfig {
            relay_url: trimmed.clone(),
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
                self.store.push_toast(
                    ToastLevel::Info,
                    "Connecting E2EE Relay",
                    Some(trimmed),
                );
            }
            Err(err) => {
                hub.relay_status = RelayConnectionStatus::Error {
                    message: err.to_string(),
                };
                self.store.push_toast(
                    ToastLevel::Error,
                    "Invalid Relay URL",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Disconnects the outbound E2EE Relay v2 tunnel while keeping local loopback hub available.
    pub fn disconnect_desktop_relay(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.store.desktop_remote_hub.as_mut() {
            if let Some(prev) = hub.relay_handle.take() {
                prev.stop();
            }
            hub.relay_status = RelayConnectionStatus::Disconnected;
            self.store.push_toast(
                ToastLevel::Info,
                "E2EE Relay Disconnected",
                None,
            );
            cx.notify();
        }
    }

    /// Updates a paired mobile/browser device's RBAC role (`viewer` / `operator` / `admin`).
    pub fn set_mobile_device_role(
        &mut self,
        device_id: &str,
        role: DeviceRole,
        cx: &mut Context<Self>,
    ) {
        if let Some(hub) = &self.store.desktop_remote_hub
            && hub.state.pairing.update_device_role(device_id, role)
        {
            self.store.push_toast(
                ToastLevel::Info,
                "Updated Device Role",
                Some(format!("{device_id} → {}", role.as_str())),
            );
            cx.notify();
        }
    }

    /// Stops the Desktop-hosted Mobile/Browser Remote Hub and disconnects all remote clients.
    pub fn stop_desktop_remote_hub(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.store.desktop_remote_hub.take() {
            if let Some(relay) = hub.relay_handle {
                relay.stop();
            }
            hub.state.trigger_shutdown();
            self.store.push_toast(
                ToastLevel::Info,
                "Mobile/Browser Remote Hub Stopped",
                None,
            );
            cx.notify();
        }
    }

    /// Generates a fresh 180s QR/6-digit code pairing challenge on the active Remote Hub.
    pub fn start_mobile_pairing(&mut self, cx: &mut Context<Self>) {
        let Some(hub) = &self.store.desktop_remote_hub else {
            return;
        };
        match hub.state.pairing.start_pairing() {
            Ok(ch) => {
                self.store.push_toast(
                    ToastLevel::Info,
                    "Pairing Challenge Ready",
                    Some(format!("{} · Code {}", ch.pair_id, ch.confirm_code)),
                );
            }
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Warning,
                    "Pairing Unavailable",
                    Some(err.to_string()),
                );
            }
        }
        cx.notify();
    }

    /// Approves a pending Mobile/Browser pairing challenge with `role`.
    pub fn approve_mobile_pairing(
        &mut self,
        pair_id: &str,
        role: DeviceRole,
        cx: &mut Context<Self>,
    ) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            match hub.state.pairing.approve_pairing(pair_id, role) {
                Ok(dev) => {
                    self.store.push_toast(
                        ToastLevel::Success,
                        "Paired Remote Device",
                        Some(format!("{} ({})", dev.name, dev.role.as_str())),
                    );
                }
                Err(err) => {
                    self.store.push_toast(
                        ToastLevel::Warning,
                        "Approval Failed",
                        Some(err.to_string()),
                    );
                }
            }
            cx.notify();
        }
    }

    /// Rejects a pending Mobile/Browser pairing challenge.
    pub fn reject_mobile_pairing(&mut self, pair_id: &str, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let _ = hub.state.pairing.reject_pairing(pair_id);
            cx.notify();
        }
    }

    /// Revokes one paired Mobile/Browser device immediately.
    pub fn revoke_mobile_device(&mut self, device_id: &str, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let _ = hub.state.revoke_device(device_id);
            cx.notify();
        }
    }

    /// Emergency Kill Switch: revokes ALL paired Mobile/Browser devices and drops active sockets.
    pub fn revoke_all_mobile_devices(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = &self.store.desktop_remote_hub {
            let count = hub.state.trigger_kill_switch();
            self.store.push_toast(
                ToastLevel::Warning,
                "All Remote Devices Revoked",
                Some(format!("{count} device(s) disconnected")),
            );
            cx.notify();
        }
    }
}
