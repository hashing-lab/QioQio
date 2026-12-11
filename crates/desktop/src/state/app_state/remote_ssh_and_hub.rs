//! AppState async controllers for Remote-SSH projects (`qioqio-remote-server`) and
//! Mobile / Browser Remote Hub (`RemoteHubServer` + QR device pairing + Kill Switch).

use std::net::SocketAddr;
use std::sync::Arc;

use gpui_kit::Context;
use qioqio_daemon::{
    DeviceRole, MultiSessionManager, RemoteControlRequest, RemoteControlResponse, RemoteHostClient,
    RemoteHubConfig, RemoteHubServer, RemoteHubState, RemoteInstallStrategy, RemotePath,
    SshBootstrapConfig, SshHostSpec,
};
use uuid::Uuid;

use crate::domain::{Project, ToastLevel, WorkspaceStrategy};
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

    /// Starts the opt-in Mobile/Browser [`RemoteHubServer`] (off by default) bound to `bind_addr`.
    pub fn start_desktop_remote_hub(&mut self, bind_addr: SocketAddr, cx: &mut Context<Self>) {
        if self.store.desktop_remote_hub.is_some() {
            return;
        }
        let rt = self.store.runtime.clone();
        let registry_path = self.store.config.resolve_session_registry_path();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut cfg = RemoteHubConfig::loopback(bind_addr.port());
            cfg.bind_addr = bind_addr;
            cfg.session_registry_path = Some(registry_path);
            let mgr = Arc::new(MultiSessionManager::new());
            let state = RemoteHubState::new(mgr, cfg, None);
            match RemoteHubServer::bind(Arc::clone(&state)).await {
                Ok(server) => {
                    let actual_addr = server.local_addr();
                    tokio::spawn(async move {
                        let _ = server.serve().await;
                    });
                    let _ = tx.send(Ok(DesktopRemoteHubHandle {
                        listen_addr: actual_addr,
                        state,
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
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok(handle) => {
                        let url = handle.base_http_url();
                        this.store.desktop_remote_hub = Some(handle);
                        this.store.push_toast(
                            ToastLevel::Success,
                            "Mobile/Browser Remote Hub Started",
                            Some(url),
                        );
                    }
                    Err(err) => {
                        this.store.push_toast(
                            ToastLevel::Error,
                            "Failed Starting Remote Hub",
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Stops the Desktop-hosted Mobile/Browser Remote Hub and disconnects all remote clients.
    pub fn stop_desktop_remote_hub(&mut self, cx: &mut Context<Self>) {
        if let Some(hub) = self.store.desktop_remote_hub.take() {
            hub.state.trigger_kill_switch();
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
