//! Best-effort background synchronization of QioQio-managed Global Skills and MCP servers
//! into the local `qioqiod` Control API when connected.

use std::collections::BTreeMap;

use qioqio_profiles::capabilities::{
    CapabilityScope, McpServerRecord, McpTransportKind, SkillEntry, read_skill_markdown,
    resolve_qioqio_home,
};

use super::capabilities_ops::load_existing_mcp_secrets;
use super::*;

impl AppState {
    pub(super) fn best_effort_sync_skill_to_qioqiod(
        &self,
        entry: SkillEntry,
        cx: &mut Context<Self>,
    ) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let Ok(raw_md) = read_skill_markdown(&entry.path) else {
            return;
        };
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = client
                .upsert_qioqio_skill(&entry.slug, &entry.name, &entry.description, &raw_md)
                .await;
            let _ = tx.send(client.fetch_capabilities_snapshot().await);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn best_effort_delete_skill_from_qioqiod(
        &self,
        slug: String,
        cx: &mut Context<Self>,
    ) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = client.delete_qioqio_skill(&slug).await;
            let _ = tx.send(client.fetch_capabilities_snapshot().await);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn best_effort_delete_mcp_from_qioqiod(&self, server_name: &str) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id = format!("qioqio-mcp-{server_name}");
        rt.spawn(async move {
            let _ = client.delete_external_mcp(&id).await;
        });
    }

    pub(super) fn best_effort_clear_mcp_secrets_in_qioqiod(
        &self,
        server_name: &str,
        cx: &mut Context<Self>,
    ) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id = format!("qioqio-mcp-{server_name}");
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let empty = BTreeMap::new();
            let _ = client.put_gateway_mcp_secrets(&id, &empty, &empty).await;
            let _ = tx.send(client.fetch_capabilities_snapshot().await);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn sync_global_mcp_from_disk(&self, server_name: &str, cx: &mut Context<Self>) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let Some(item) = self
            .store
            .capabilities_ui
            .mcp_catalog
            .servers
            .iter()
            .find(|s| s.scope == Some(CapabilityScope::Global) && s.config.name == server_name)
            .cloned()
        else {
            return;
        };
        let qhome = resolve_qioqio_home();
        let wd = self.store.active_workdir();
        let existing_sec =
            load_existing_mcp_secrets(&qhome, wd.as_deref(), CapabilityScope::Global, server_name)
                .unwrap_or_default();
        self.best_effort_sync_mcp_to_qioqiod(
            item.config,
            existing_sec.env,
            existing_sec.headers,
            cx,
        );
    }

    pub(super) fn best_effort_sync_mcp_to_qioqiod(
        &self,
        rec: McpServerRecord,
        env_secrets: BTreeMap<String, String>,
        header_secrets: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if self.store.http_client.gateway_config().is_none() {
            return;
        }
        let id = format!("qioqio-mcp-{}", rec.name);
        let cmd_or_url = match rec.transport {
            McpTransportKind::Stdio => rec.command.clone().unwrap_or_default(),
            McpTransportKind::StreamableHttp | McpTransportKind::Sse => {
                rec.url.clone().unwrap_or_default()
            }
        };
        let payload = serde_json::json!({
            "id": id,
            "name": rec.name,
            "transport": rec.transport.as_str(),
            "commandOrUrl": cmd_or_url,
            "args": rec.args,
            "cwd": rec.cwd,
            "toolPrefix": rec.tool_prefix,
            "deferred": rec.deferred,
            "envKeys": rec.env_keys,
            "headerKeys": rec.header_keys,
            "targetAgents": rec.target_agents,
            "enabled": !rec.disabled,
            "note": rec.note,
        });
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let weak = cx.entity().downgrade();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = client.upsert_external_mcp(payload).await;
            if !env_secrets.is_empty() || !header_secrets.is_empty() {
                let _ = client
                    .put_gateway_mcp_secrets(&id, &env_secrets, &header_secrets)
                    .await;
            }
            let _ = tx.send(client.fetch_capabilities_snapshot().await);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_capabilities = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}
