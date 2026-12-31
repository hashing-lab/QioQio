//! Async `AppState` controllers for Remote-SSH session parity:
//! - Pooled / auto-reconnecting `RemoteHostClient` helper
//! - Remote Shared Blackboard read & structured CRUD (`Write` / `Delete` / `MoveLayer` / `ReleaseIntent`)
//! - Remote OpenFact Fact Cloud snapshot / detail / curation
//! - Remote File Tree directory expansion & File Preview (`ReadFileRange`)
//! - Remote Session Tree (`events.jsonl` + Rewind), Call Trace (`llm_trace.jsonl`), & L2 Compaction

use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui_kit::Context;
use qioqio_core::{BlackboardEntryKind, BlackboardLayer};
use qioqio_daemon::{
    RemoteBlackboardOp, RemoteControlRequest, RemoteControlResponse, RemoteHostClient,
    RemoteInstallStrategy, RemotePath, RemoteServerInfo, RemoteSessionFileKind,
    SshBootstrapConfig, SshHostSpec,
};
use qioqio_facts::{FactDetail, FactUiSnapshot, OriginRef, ReviseAction, ReviseFactRequest};

use crate::domain::{
    EVENTS_LOG_FILE_NAME, LLM_TRACE_FILE_NAME, ToastLevel, load_session_call_trace_from_strings,
};
use crate::i18n::tr;
use crate::infra::service::AgentBackend;
use crate::state::blackboard::{
    backend_kind_from_remote_str, build_blackboard_snapshot_from_entries,
    parse_blackboard_value_input,
};
use crate::state::live_turn::{
    CompactionInvokeError, HarnessCompactOutcome, parse_session_events_jsonl,
};
use crate::state::remote_workspace::RemoteHostStatus;
use crate::ui::composer::attachments::AttachmentPreviewData;

use super::AppState;

const REMOTE_FILE_PREVIEW_MAX_BYTES: usize = 512 * 1024;
const REMOTE_EVENTS_TAIL_BYTES: usize = 4 * 1024 * 1024;
const REMOTE_LLM_TRACE_TAIL_BYTES: usize = 6 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct RemoteConnectParams {
    pub host_key: String,
    pub host_spec_raw: String,
    pub existing: Option<Arc<RemoteHostClient>>,
    pub local_gw_addr: Option<std::net::SocketAddr>,
    pub accept_new_host_key: bool,
    pub explicit_bin: Option<String>,
}

pub(crate) async fn connect_or_reuse_remote_client(
    params: RemoteConnectParams,
) -> Result<(String, Arc<RemoteHostClient>, Option<RemoteServerInfo>), String> {
    if let Some(client) = params.existing.filter(|c| !c.is_closed()) {
        return Ok((params.host_key, client, None));
    }
    let host_spec = SshHostSpec::parse(&params.host_spec_raw)
        .map_err(|e| format!("Invalid Remote SSH host '{}': {e}", params.host_spec_raw))?;
    let host_key = host_spec.canonical_spec();
    let cfg = SshBootstrapConfig {
        remote_binary_override: params.explicit_bin,
        local_llm_gateway_addr: params.local_gw_addr,
        accept_new_host_key: params.accept_new_host_key,
        ..SshBootstrapConfig::default()
    };
    let client = Arc::new(
        RemoteHostClient::connect_or_bootstrap(
            &host_spec,
            &cfg,
            &RemoteInstallStrategy::AutoPushLocal,
        )
        .await
        .map_err(|e| format!("SSH connect '{host_key}' failed: {e}"))?,
    );
    let info = client.host_info().await.ok();
    Ok((host_key, client, info))
}

/// Normalizes a clicked/selected file path for a Remote-SSH workspace into
/// `(dock_display_key, remote_full_path)`, rejecting `..` traversal.
#[must_use]
pub(crate) fn normalize_remote_file_path(
    raw_path: &str,
    remote_wd: &str,
) -> Option<(String, String)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty()
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains("://")
    {
        return None;
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let wd_clean = remote_wd.trim().trim_end_matches('/');
    let is_abs_unix = trimmed.starts_with('/');
    let is_abs_win = trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':';
    if is_abs_unix || is_abs_win || trimmed.starts_with("~/") {
        let display_key = if !wd_clean.is_empty() && wd_clean != "~" {
            let prefix = format!("{wd_clean}/");
            trimmed
                .strip_prefix(&prefix)
                .map(str::to_owned)
                .unwrap_or_else(|| trimmed.to_owned())
        } else {
            trimmed.to_owned()
        };
        return Some((display_key, trimmed.to_owned()));
    }
    let rel = trimmed.trim_start_matches("./").trim_end_matches('/');
    if rel.is_empty() {
        return None;
    }
    let full = if wd_clean.is_empty() || wd_clean == "/" {
        format!("/{rel}")
    } else {
        format!("{wd_clean}/{rel}")
    };
    Some((rel.to_owned(), full))
}

impl AppState {
    pub(crate) fn remote_connect_params(&self, host_spec_raw: &str) -> RemoteConnectParams {
        let host_key = SshHostSpec::parse(host_spec_raw.trim())
            .map(|h| h.canonical_spec())
            .unwrap_or_else(|_| host_spec_raw.trim().to_owned());
        let local_gw_addr = if self.store.remote_ssh_modal.use_local_llm_tunnel {
            self.store.local_loopback_gateway_addr()
        } else {
            None
        };
        let existing = self
            .store
            .remote_workspace
            .clients
            .get(&host_key)
            .or_else(|| self.store.remote_workspace.clients.get(host_spec_raw.trim()))
            .filter(|c| !c.is_closed())
            .cloned();
        let explicit_bin = (!self.store.remote_ssh_modal.remote_binary.trim().is_empty())
            .then(|| self.store.remote_ssh_modal.remote_binary.trim().to_owned());
        RemoteConnectParams {
            host_key,
            host_spec_raw: host_spec_raw.trim().to_owned(),
            existing,
            local_gw_addr,
            accept_new_host_key: self.store.remote_ssh_modal.accept_new_host_key,
            explicit_bin,
        }
    }

    pub(crate) fn cache_remote_client(
        &mut self,
        host_key: String,
        client: Arc<RemoteHostClient>,
        info: Option<RemoteServerInfo>,
    ) {
        if let Some(info) = info {
            self.store.remote_workspace.statuses.insert(
                host_key.clone(),
                RemoteHostStatus::Connected { info, rtt_ms: 0 },
            );
        }
        self.store.remote_workspace.clients.insert(host_key, client);
    }

    /// Synchronizes remote session paths, full Blackboard snapshot, and session events for a
    /// Remote-SSH thread (auto-reconnecting if no pooled SSH client exists yet).
    pub fn sync_remote_thread_artifacts(&mut self, thread_id: String, cx: &mut Context<Self>) {
        let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&thread_id)
        else {
            return;
        };
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let rt_for_build = rt.clone();
        let tid_bg = thread_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let connected = connect_or_reuse_remote_client(params).await;
            let out = match connected {
                Ok((host_key, client, host_info)) => {
                    let wd = RemotePath::from(remote_wd);
                    let sess_info = match client
                        .control_request(RemoteControlRequest::DesktopSessionInfo {
                            thread_id: tid_bg.clone(),
                            workdir: Some(wd.clone()),
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::DesktopSessionInfo { info }) => Some(info),
                        _ => None,
                    };
                    let bb_snap = match client
                        .control_request(RemoteControlRequest::ReadBlackboard {
                            thread_id: tid_bg.clone(),
                            workdir: Some(wd),
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::BlackboardData {
                            store_path,
                            backend,
                            entries,
                            intents,
                        }) => {
                            let kind = backend_kind_from_remote_str(&backend);
                            let path = store_path.map(|p| PathBuf::from(p.as_str()));
                            let rt_inner = rt_for_build.clone();
                            tokio::task::spawn_blocking(move || {
                                build_blackboard_snapshot_from_entries(
                                    &rt_inner, kind, path, entries, intents,
                                )
                            })
                            .await
                            .ok()
                        }
                        _ => None,
                    };
                    let events = match client
                        .control_request(RemoteControlRequest::ReadSessionFile {
                            thread_id: tid_bg.clone(),
                            file: RemoteSessionFileKind::EventsJsonl,
                            tail_bytes: Some(REMOTE_EVENTS_TAIL_BYTES),
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::SessionFile { content, .. }) => {
                            Some(parse_session_events_jsonl(&content, false, None))
                        }
                        _ => None,
                    };
                    Ok((host_key, client, host_info, sess_info, bb_snap, events))
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(out);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if let Ok((host_key, client, host_info, sess_info, bb_snap, events)) = res {
                    this.cache_remote_client(host_key, client, host_info);
                    if let Some(info) = sess_info {
                        this.store
                            .remote_session_info
                            .insert(thread_id.clone(), info);
                    }
                    if let Some(snap) = bb_snap {
                        this.store
                            .remote_blackboard_snapshots
                            .insert(thread_id.clone(), snap);
                        this.store.blackboard_ui.invalidate();
                        this.store.research_ui.invalidate();
                    }
                    if let Some(ev) = events {
                        this.store
                            .remote_session_events
                            .insert(thread_id.clone(), ev);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Refreshes the active thread's Blackboard (local disk reload or Remote-SSH RPC sync).
    pub fn refresh_blackboard_live(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.store.active_thread_id.clone()
            && self.store.remote_ssh_target_for_thread(&tid).is_some()
        {
            self.sync_remote_thread_artifacts(tid, cx);
            return;
        }
        self.store.refresh_blackboard_snapshot();
        cx.notify();
    }

    /// Writes or updates a Blackboard entry locally or on the active Remote-SSH host.
    pub fn save_blackboard_entry_live(
        &mut self,
        key: &str,
        value: &str,
        layer: BlackboardLayer,
        kind: BlackboardEntryKind,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return self.store.save_blackboard_entry(key, value, layer, kind);
        };
        let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&tid) else {
            let ok = self.store.save_blackboard_entry(key, value, layer, kind);
            cx.notify();
            return ok;
        };
        let locale = self.store.active_locale();
        let clean_key = key.trim().to_owned();
        if clean_key.is_empty() {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Key cannot be empty", "键名不能为空"),
                None,
            );
            cx.notify();
            return false;
        }
        let parsed_val = parse_blackboard_value_input(value);
        self.dispatch_remote_blackboard_mutation(
            tid,
            host_spec,
            remote_wd,
            RemoteBlackboardOp::Write {
                key: clean_key.clone(),
                layer,
                kind,
                value: parsed_val,
                author: "user".to_owned(),
            },
            Some(clean_key),
            cx,
        );
        true
    }

    /// Deletes a Blackboard entry locally or on the active Remote-SSH host.
    pub fn remove_blackboard_entry_live(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            self.store.remove_blackboard_entry(key);
            cx.notify();
            return;
        };
        let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&tid) else {
            self.store.remove_blackboard_entry(key);
            cx.notify();
            return;
        };
        self.dispatch_remote_blackboard_mutation(
            tid,
            host_spec,
            remote_wd,
            RemoteBlackboardOp::Delete {
                key: key.to_owned(),
                author: "user".to_owned(),
            },
            None,
            cx,
        );
    }

    /// Moves a Blackboard entry to another layer locally or on the active Remote-SSH host.
    pub fn move_blackboard_entry_live(
        &mut self,
        key: &str,
        new_layer: BlackboardLayer,
        cx: &mut Context<Self>,
    ) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            self.store.move_blackboard_entry(key, new_layer);
            cx.notify();
            return;
        };
        let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&tid) else {
            self.store.move_blackboard_entry(key, new_layer);
            cx.notify();
            return;
        };
        self.dispatch_remote_blackboard_mutation(
            tid,
            host_spec,
            remote_wd,
            RemoteBlackboardOp::MoveLayer {
                key: key.to_owned(),
                layer: new_layer,
                author: "user".to_owned(),
            },
            Some(key.to_owned()),
            cx,
        );
    }

    /// Releases an Intent lease lock locally or on the active Remote-SSH host.
    pub fn release_blackboard_lock_live(&mut self, key: &str, owner: &str, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            self.store.release_blackboard_lock(key, owner);
            cx.notify();
            return;
        };
        let Some((host_spec, remote_wd)) = self.store.remote_ssh_target_for_thread(&tid) else {
            self.store.release_blackboard_lock(key, owner);
            cx.notify();
            return;
        };
        self.dispatch_remote_blackboard_mutation(
            tid,
            host_spec,
            remote_wd,
            RemoteBlackboardOp::ReleaseIntent {
                key: key.to_owned(),
                author: owner.to_owned(),
            },
            None,
            cx,
        );
    }

    fn dispatch_remote_blackboard_mutation(
        &mut self,
        thread_id: String,
        host_spec: String,
        remote_wd: String,
        mutation: RemoteBlackboardOp,
        highlight_key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let tid_bg = thread_id.clone();
        let is_write = matches!(mutation, RemoteBlackboardOp::Write { .. });
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::MutateBlackboard {
                            thread_id: tid_bg,
                            workdir: Some(RemotePath::from(remote_wd)),
                            mutation,
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::BlackboardMutated { version, removed, .. }) => {
                            Ok((host_key, client, host_info, version, removed))
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected MutateBlackboard response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                let locale = this.store.active_locale();
                match res {
                    Ok((host_key, client, host_info, _ver, _removed)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        if is_write {
                            this.store.blackboard_ui.composer_open = false;
                            this.store.blackboard_ui.editing_key = None;
                        }
                        if let Some(ref k) = highlight_key {
                            this.store.blackboard_ui.highlighted_key = Some(k.clone());
                            if is_write {
                                this.store.blackboard_ui.expanded_key = Some(k.clone());
                            }
                        }
                        this.sync_remote_thread_artifacts(thread_id, cx);
                    }
                    Err(err) => {
                        this.store.push_toast(
                            ToastLevel::Warning,
                            tr(locale, "Remote blackboard update failed", "远端黑板操作失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Refreshes OpenFact Fact Cloud from local disk or from the active Remote-SSH host.
    pub fn refresh_fact_cloud_live(&mut self, cx: &mut Context<Self>) {
        self.store.refresh_fact_cloud_snapshot();
        let Some((host_spec, _)) = self.store.active_remote_ssh_target() else {
            cx.notify();
            return;
        };
        let target_host = host_spec.clone();
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::FactCloudSnapshot { limit: 250 })
                        .await
                    {
                        Ok(RemoteControlResponse::FactCloudSnapshot {
                            facts_dir,
                            initialized,
                            snapshot_json,
                        }) => {
                            let parsed = snapshot_json
                                .as_deref()
                                .map(serde_json::from_str::<FactUiSnapshot>)
                                .transpose()
                                .map_err(|e| format!("parse remote FactUiSnapshot: {e}"));
                            parsed.map(|snap| (host_key, client, host_info, facts_dir, initialized, snap))
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected FactCloudSnapshot response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if this
                    .store
                    .active_remote_ssh_target()
                    .map(|(h, _)| h)
                    .as_deref()
                    != Some(target_host.as_str())
                {
                    return;
                }
                match res {
                    Ok((host_key, client, host_info, facts_dir, initialized, snap)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        this.store.fact_cloud.remote_host = Some(target_host);
                        this.store.fact_cloud.facts_dir = Some(PathBuf::from(facts_dir.as_str()));
                        this.store.fact_cloud.store_initialized = initialized;
                        this.store.fact_cloud.snapshot = snap;
                        this.store.fact_cloud.last_error = None;
                        if let Some(fid) = this.store.fact_cloud.selected_fact_id.clone() {
                            this.select_fact_cloud_fact_live(Some(fid), cx);
                        }
                    }
                    Err(err) => {
                        this.store.fact_cloud.last_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens Fact Cloud dock and loads local or remote Fact Cloud snapshot.
    pub fn open_fact_cloud_dock_live(&mut self, cx: &mut Context<Self>) {
        self.store.open_fact_cloud_dock();
        self.refresh_fact_cloud_live(cx);
    }

    /// Opens full-page Fact Cloud explorer and loads local or remote Fact Cloud snapshot.
    pub fn open_fact_cloud_explorer_live(&mut self, scroll_y: f32, cx: &mut Context<Self>) {
        self.store.open_fact_cloud_explorer(scroll_y);
        self.refresh_fact_cloud_live(cx);
    }

    /// Selects a Fact Cloud fact locally or fetches its full detail from the Remote-SSH host.
    pub fn select_fact_cloud_fact_live(
        &mut self,
        fact_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((host_spec, _)) = self.store.active_remote_ssh_target() else {
            self.store.select_fact_cloud_fact(fact_id);
            cx.notify();
            return;
        };
        self.store.fact_cloud.selected_fact_id = fact_id.clone();
        let Some(fid) = fact_id else {
            self.store.fact_cloud.selected_detail = None;
            cx.notify();
            return;
        };
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let fid_bg = fid.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::FactCloudDetail { fact_id: fid_bg })
                        .await
                    {
                        Ok(RemoteControlResponse::FactCloudDetail { detail_json }) => detail_json
                            .as_deref()
                            .map(serde_json::from_str::<FactDetail>)
                            .transpose()
                            .map_err(|e| format!("parse remote FactDetail: {e}"))
                            .map(|d| (host_key, client, host_info, d)),
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected FactCloudDetail response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if this.store.fact_cloud.selected_fact_id.as_deref() != Some(fid.as_str()) {
                    return;
                }
                match res {
                    Ok((host_key, client, host_info, detail)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        this.store.fact_cloud.selected_detail = detail;
                        this.store.fact_cloud.last_error = None;
                    }
                    Err(err) => {
                        this.store.fact_cloud.selected_detail = None;
                        this.store.fact_cloud.last_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Curates (verifies/disputes/archives) a Fact Cloud entry locally or on the Remote-SSH host.
    pub fn curate_fact_cloud_live(
        &mut self,
        fact_id: &str,
        action: ReviseAction,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let Some((host_spec, _)) = self.store.active_remote_ssh_target() else {
            self.store.curate_fact_cloud(fact_id, action, reason);
            cx.notify();
            return;
        };
        let req = ReviseFactRequest {
            fact_id: fact_id.to_owned(),
            actor: OriginRef::human("desktop_ui"),
            reason: reason.to_owned(),
            authorized_write_vault: None,
            action,
        };
        let Ok(request_json) = serde_json::to_string(&req) else {
            return;
        };
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::FactCloudRevise { request_json })
                        .await
                    {
                        Ok(RemoteControlResponse::FactCloudRevise { ok, message }) => {
                            if ok {
                                Ok((host_key, client, host_info))
                            } else {
                                Err(message)
                            }
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected FactCloudRevise response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                let locale = this.store.active_locale();
                match res {
                    Ok((host_key, client, host_info)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        this.refresh_fact_cloud_live(cx);
                    }
                    Err(err) => {
                        this.store.fact_cloud.last_error = Some(err.clone());
                        this.store.push_toast(
                            ToastLevel::Error,
                            tr(locale, "Could not update remote fact", "更新远端事实失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens a file preview in the right dock (reading locally or over Remote-SSH `ReadFileRange`).
    pub fn open_file_preview_live(
        &mut self,
        raw_path: &str,
        line_ranges: &[RangeInclusive<usize>],
        cx: &mut Context<Self>,
    ) {
        let Some((host_spec, remote_wd)) = self.store.active_remote_ssh_target() else {
            self.store
                .open_file_tree_preview_with_lines(raw_path, line_ranges);
            cx.notify();
            return;
        };
        let Some((display_key, remote_full)) = normalize_remote_file_path(raw_path, &remote_wd)
        else {
            return;
        };
        self.store
            .activate_dock_item(crate::state::app_state::right_tabs::DockItem::File(
                display_key.clone(),
            ));
        if !line_ranges.is_empty() {
            self.store.set_dock_file_prefers_source(&display_key, true);
        }
        self.store
            .set_dock_file_highlight_lines(&display_key, line_ranges.to_vec());
        self.store.file_tree_preview_path = Some(display_key.clone());
        self.store.remote_file_preview_loading = Some(display_key.clone());
        cx.notify();

        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let req_path = remote_full.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::ReadFileRange {
                            path: RemotePath::from(req_path),
                            offset: 0,
                            max_bytes: REMOTE_FILE_PREVIEW_MAX_BYTES,
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::ReadFileRange {
                            resolved_path,
                            content,
                            truncated,
                            total_bytes,
                            is_binary,
                        }) => Ok((
                            host_key,
                            client,
                            host_info,
                            resolved_path,
                            content,
                            truncated,
                            total_bytes,
                            is_binary,
                        )),
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected ReadFileRange response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if this.store.remote_file_preview_loading.as_deref()
                    == Some(display_key.as_str())
                {
                    this.store.remote_file_preview_loading = None;
                }
                if this.store.file_tree_preview_path.as_deref() != Some(display_key.as_str()) {
                    return;
                }
                match res {
                    Ok((
                        host_key,
                        client,
                        host_info,
                        resolved_path,
                        content,
                        truncated,
                        total_bytes,
                        is_binary,
                    )) => {
                        this.cache_remote_client(host_key, client, host_info);
                        let p = PathBuf::from(resolved_path.as_str());
                        let ext = p
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let preview = if is_binary {
                            this.store.file_tree_preview_content = None;
                            AttachmentPreviewData::Binary {
                                path: p,
                                ext,
                                size_bytes: total_bytes,
                            }
                        } else {
                            let line_count = content.lines().count();
                            this.store.file_tree_preview_content = Some(content.clone());
                            AttachmentPreviewData::Text {
                                path: p,
                                ext,
                                content,
                                truncated,
                                line_count,
                                size_bytes: total_bytes,
                            }
                        };
                        this.store.right_tabs.1 = Some(preview);
                    }
                    Err(err) => {
                        this.store.file_tree_preview_content = None;
                        this.store.right_tabs.1 = Some(AttachmentPreviewData::Missing {
                            display_path: format!("{remote_full} ({err})"),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens a clicked chat/work-log path (with optional `:line` suffix) in the right dock,
    /// supporting both local workspaces and Remote-SSH hosts.
    pub fn open_path_in_right_dock_live(&mut self, raw_target: &str, cx: &mut Context<Self>) -> bool {
        if self.store.active_remote_ssh_target().is_none() {
            let ok = self.store.open_path_in_right_dock(raw_target);
            cx.notify();
            return ok;
        }
        let trimmed = raw_target.trim();
        if trimmed.is_empty()
            || trimmed.contains('\n')
            || trimmed.contains('\r')
            || trimmed.contains("://")
        {
            return false;
        }
        let (path_part, _, line_ranges, _) =
            crate::ui::messages_timeline::path_links::split_optional_line_suffix(trimmed);
        if path_part.ends_with('/') {
            let rel = path_part.trim_start_matches("./").trim_end_matches('/');
            if !rel.is_empty() {
                self.expand_remote_dir_live(rel.to_owned(), true, cx);
                return true;
            }
            return false;
        }
        self.open_file_preview_live(path_part, &line_ranges, cx);
        true
    }

    /// Expands or focuses a directory in the File Tree, fetching remote subdirectory entries via
    /// `ListDir` when connected to a Remote-SSH project.
    pub fn expand_remote_dir_live(
        &mut self,
        rel_dir: String,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        let norm = rel_dir.trim().trim_start_matches("./").trim_end_matches('/').to_owned();
        if norm.is_empty() {
            return;
        }
        if focus {
            self.store.open_directory_in_file_tree(&norm);
        } else if !self.store.file_tree_expanded_dirs.remove(&norm) {
            self.store.file_tree_expanded_dirs.insert(norm.clone());
        } else {
            cx.notify();
            return;
        }
        cx.notify();

        let Some((host_spec, remote_wd)) = self.store.active_remote_ssh_target() else {
            return;
        };
        let Some((_, remote_dir)) = normalize_remote_file_path(&norm, &remote_wd) else {
            return;
        };
        let active_tid = self.store.active_thread_id.clone();
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::ListDir {
                            path: Some(RemotePath::from(remote_dir)),
                            include_hidden: false,
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::ListDir { entries, .. }) => {
                            let children: Vec<String> = entries
                                .into_iter()
                                .map(|e| {
                                    if e.is_dir {
                                        format!("{norm}/{}/", e.name)
                                    } else {
                                        format!("{norm}/{}", e.name)
                                    }
                                })
                                .collect();
                            Ok((host_key, client, host_info, children))
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected ListDir response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if this.store.active_thread_id != active_tid {
                    return;
                }
                if let Ok((host_key, client, host_info, children)) = res {
                    this.cache_remote_client(host_key, client, host_info);
                    for child in children {
                        if !this.store.workspace_files.contains(&child) {
                            this.store.workspace_files.push(child);
                        }
                    }
                    this.store.workspace_files.sort();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens or refreshes the full-page Call Trace Inspector (`PrimaryMode::CallTrace`),
    /// transparently fetching `llm_trace.jsonl` & `events.jsonl` over SSH for Remote-SSH threads.
    pub fn open_call_trace_live(
        &mut self,
        thread_id: String,
        navigate_scroll_y: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let Some((host_spec, _)) = self.store.remote_ssh_target_for_thread(&thread_id) else {
            if let Some(scroll_y) = navigate_scroll_y {
                self.store.open_call_trace_for_thread(thread_id, scroll_y);
            } else {
                self.store.refresh_call_trace();
            }
            cx.notify();
            return;
        };
        let is_acp = self.store.thread_agent_backend(&thread_id) != AgentBackend::Native;
        if let Some(scroll_y) = navigate_scroll_y {
            let placeholder = load_session_call_trace_from_strings(
                "",
                "",
                PathBuf::from(LLM_TRACE_FILE_NAME),
                PathBuf::from(EVENTS_LOG_FILE_NAME),
                is_acp,
            );
            self.store
                .apply_loaded_call_trace(thread_id.clone(), placeholder, Some(scroll_y));
            cx.notify();
        }
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let tid_bg = thread_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    let trace_resp = client
                        .control_request(RemoteControlRequest::ReadSessionFile {
                            thread_id: tid_bg.clone(),
                            file: RemoteSessionFileKind::LlmTraceJsonl,
                            tail_bytes: Some(REMOTE_LLM_TRACE_TAIL_BYTES),
                        })
                        .await;
                    let events_resp = client
                        .control_request(RemoteControlRequest::ReadSessionFile {
                            thread_id: tid_bg,
                            file: RemoteSessionFileKind::EventsJsonl,
                            tail_bytes: Some(REMOTE_EVENTS_TAIL_BYTES),
                        })
                        .await;
                    let (trace_path, trace_raw) = match trace_resp {
                        Ok(RemoteControlResponse::SessionFile {
                            resolved_path,
                            content,
                            ..
                        }) => (PathBuf::from(resolved_path.as_str()), content),
                        _ => (PathBuf::from(LLM_TRACE_FILE_NAME), String::new()),
                    };
                    let (events_path, events_raw) = match events_resp {
                        Ok(RemoteControlResponse::SessionFile {
                            resolved_path,
                            content,
                            ..
                        }) => (PathBuf::from(resolved_path.as_str()), content),
                        _ => (PathBuf::from(EVENTS_LOG_FILE_NAME), String::new()),
                    };
                    let trace = load_session_call_trace_from_strings(
                        &trace_raw,
                        &events_raw,
                        trace_path,
                        events_path,
                        is_acp,
                    );
                    Ok((host_key, client, host_info, trace))
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                match res {
                    Ok((host_key, client, host_info, trace)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        this.store.apply_loaded_call_trace(thread_id, trace, None);
                    }
                    Err(err) => {
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Warning,
                            tr(locale, "Remote call trace failed", "读取远端调用轨迹失败"),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Rewinds the active session's event log locally or over Remote-SSH (`RewindSession`).
    pub fn rewind_active_thread_live(&mut self, event_id: &str, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some((host_spec, _)) = self.store.remote_ssh_target_for_thread(&tid) else {
            self.store.rewind_active_thread_to_event(event_id);
            cx.notify();
            return;
        };
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let eid = event_id.to_owned();
        let tid_bg = tid.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::RewindSession {
                            thread_id: tid_bg,
                            event_id: eid,
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::SessionRewound { event_id }) => {
                            Ok((host_key, client, host_info, event_id))
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => Err(message),
                        Ok(_) => Err("unexpected RewindSession response".to_owned()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(err) => Err(err),
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                let locale = this.store.active_locale();
                match res {
                    Ok((host_key, client, host_info, eid)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        this.store.push_toast(
                            ToastLevel::Success,
                            tr(locale, "Session tree rewound", "会话树已回退"),
                            Some(match locale {
                                crate::i18n::Locale::EnUs => {
                                    format!("Remote head moved to event {eid}")
                                }
                                crate::i18n::Locale::ZhCn => {
                                    format!("远端节点已回退至事件 {eid}")
                                }
                            }),
                        );
                        this.sync_remote_thread_artifacts(tid, cx);
                    }
                    Err(err) => {
                        this.store.push_toast(
                            ToastLevel::Error,
                            tr(
                                locale,
                                "Could not rewind remote session",
                                "远端会话回退失败",
                            ),
                            Some(err),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Executes authoritative L2 context compaction on the remote SSH host via `CompactSession`.
    pub(crate) fn run_remote_compaction_for_thread(
        &mut self,
        tid: String,
        host_spec: String,
        remote_wd: String,
        target_tokens: Option<usize>,
        request_id: String,
        cx: &mut Context<Self>,
    ) {
        let params = self.remote_connect_params(&host_spec);
        let rt = self.store.runtime.clone();
        let tid_bg = tid.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let outcome: Result<
                (String, Arc<RemoteHostClient>, Option<RemoteServerInfo>, HarnessCompactOutcome),
                CompactionInvokeError,
            > = match connect_or_reuse_remote_client(params).await {
                Ok((host_key, client, host_info)) => {
                    match client
                        .control_request(RemoteControlRequest::CompactSession {
                            thread_id: tid_bg,
                            workdir: RemotePath::from(remote_wd),
                            target_tokens,
                            request_id: Some(request_id),
                        })
                        .await
                    {
                        Ok(RemoteControlResponse::SessionCompacted { outcome_json }) => {
                            match serde_json::from_str::<HarnessCompactOutcome>(&outcome_json) {
                                Ok(parsed) => Ok((host_key, client, host_info, parsed)),
                                Err(e) => Err(CompactionInvokeError::UnknownOutcome(format!(
                                    "remote compaction response could not be parsed: {e}"
                                ))),
                            }
                        }
                        Ok(RemoteControlResponse::Error { message, .. }) => {
                            Err(CompactionInvokeError::DefinitiveRejection(message))
                        }
                        Ok(_) => Err(CompactionInvokeError::UnknownOutcome(
                            "unexpected CompactSession response".to_owned(),
                        )),
                        Err(e) => Err(CompactionInvokeError::UnknownOutcome(e.to_string())),
                    }
                }
                Err(err) => Err(CompactionInvokeError::DefinitiveRejection(err)),
            };
            let _ = tx.send(outcome);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let res = match rx.await {
                Ok(Ok((host_key, client, host_info, parsed))) => {
                    Ok((Some((host_key, client, host_info)), parsed))
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Err(CompactionInvokeError::UnknownOutcome(
                    "remote compaction task dropped before reporting result".to_owned(),
                )),
            };
            let _ = weak.update(cx, |this, cx| {
                let mapped = match res {
                    Ok((Some((host_key, client, host_info)), parsed)) => {
                        this.cache_remote_client(host_key, client, host_info);
                        Ok(parsed)
                    }
                    Ok((None, parsed)) => Ok(parsed),
                    Err(e) => Err(e),
                };
                this.store.apply_compaction_outcome(&tid, mapped);
                this.sync_remote_thread_artifacts(tid.clone(), cx);
                if this.drain_next_queued_for_thread(&tid, cx) {
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "remote_ssh_ops_tests.rs"]
mod tests;
