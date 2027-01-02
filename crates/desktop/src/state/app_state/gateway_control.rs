use super::*;

fn unconfirmed_limits_message(locale: Locale) -> String {
    tr(
        locale,
        "Provider saved, but limits were not confirmed. Update or restart qioqiod, then edit the provider.",
        "供应商信息已保存，但未确认模型上限。请更新或重启 qioqiod，再编辑该供应商。",
    ).to_owned()
}

impl AppState {

    pub fn run_http_probe(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.probe_health().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    match result {
                        Ok(resp) => {
                            let level = if resp.ok {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            };
                            this.store.last_http_error = None;
                            this.store.push_toast(
                                level,
                                match locale {
                                    Locale::EnUs => {
                                        format!("HTTP {} ({} ms)", resp.status, resp.latency_ms)
                                    }
                                    Locale::ZhCn => {
                                        format!("HTTP {}（{} ms）", resp.status, resp.latency_ms)
                                    }
                                },
                                Some(resp.message.clone()),
                            );
                            this.store.last_http_probe = Some(resp);
                        }
                        Err(err) => {
                            this.store.last_http_probe = None;
                            this.store.last_http_error = Some(err.to_string());
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(locale, "HTTP health probe failed", "HTTP 健康检测失败"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn set_http_mode(&mut self, mode: MockHttpMode, cx: &mut Context<Self>) {
        self.store.http_client.set_mode(mode);
        cx.notify();
    }

    /// Configures a live `qioqiod` Gateway Control API endpoint (`None` returns to mock mode).
    pub fn configure_gateway_endpoint(
        &mut self,
        base_url: Option<String>,
        token_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.store.config.gateway_base_url = base_url;
        self.store.config.gateway_token_path = token_path;
        let resolved = self.store.config.resolve_gateway_endpoint();
        self.store.http_client.configure_gateway(resolved);
        self.store.save_config();
        self.on_gateway_endpoint_changed(cx);
        cx.notify();
    }

    /// Refreshes live provider list, subscriptions, model catalog, typed usage report,
    /// and recent request logs from `qioqiod` Gateway Control API.
    pub fn refresh_gateway_providers(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let providers = client.list_providers().await;
            let subscriptions = client.list_subscriptions().await;
            let catalog = client.list_model_catalog().await;
            let usage_report = client.fetch_usage_report().await;
            let recent_requests = client.fetch_recent_requests(30).await;
            let _ = tx.send((providers, subscriptions, catalog, usage_report, recent_requests));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((providers_res, subs_res, catalog_res, usage_res, requests_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if let Ok(models) = catalog_res {
                        this.store.live_model_catalog = models;
                    }
                    match providers_res {
                        Ok(list) => {
                            if let Some(sel) = &this.store.selected_provider_id
                                && !list.iter().any(|p| &p.id == sel)
                            {
                                this.store.selected_provider_id = None;
                            }
                            this.store.install_provider_list(list);
                            this.store.live_providers_error = None;
                            this.store.live_providers_loaded = true;
                        }
                        Err(err) => {
                            this.store.live_providers_error = Some(err.to_string());
                        }
                    }
                    if let Ok(subs) = subs_res {
                        this.store.live_subscriptions = subs;
                    }
                    match usage_res {
                        Ok(report) => {
                            this.store.live_usage = serde_json::to_value(&report).ok();
                            this.store.live_usage_report = Some(report);
                            this.store.live_usage_error = None;
                        }
                        Err(err) => {
                            this.store.live_usage_error = Some(err.to_string());
                        }
                    }
                    if let Ok(page) = requests_res {
                        this.store.live_recent_requests = page.requests;
                    }
                    this.maybe_auto_sync_detected_credentials(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Switches to (or creates) a thread for a discovered `qioqiod` Harness session and attaches via local IPC.
    pub fn attach_discovered_session(
        &mut self,
        session_id: String,
        ipc_target: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.store.active_harness_bridge.take() {
            let _ = prev.detach();
        }
        self.store.ensure_live_session_thread(&session_id);
        self.store.config.harness_ipc_target = Some(ipc_target.clone());
        cx.notify();
        let endpoint = qioqio_daemon::IpcEndpoint::from_target_string(&ipc_target);
        self.connect_harness_session(qioqio_daemon::AttachTarget::Ipc(endpoint), None, cx);
    }

    /// Refreshes Gateway runtime status, canonical routing rules, and pending capability approvals.
    pub fn refresh_gateway_control(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let status = client.fetch_runtime_status().await;
            let rules = client.list_rules().await;
            let approvals = client.list_capability_approvals().await;
            let _ = tx.send((status, rules, approvals));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((status_res, rules_res, approvals_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let mut first_err: Option<String> = None;
                    match status_res {
                        Ok(st) => this.store.live_runtime_status = Some(st),
                        Err(e) => first_err = Some(e.to_string()),
                    }
                    match rules_res {
                        Ok(rules) => this.store.live_rules = rules,
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    match approvals_res {
                        Ok(snap) => {
                            this.store.live_gateway_approvals = snap.pending;
                            this.store.live_gateway_approval_history = snap.recent;
                        }
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    this.store.live_gateway_control_error = first_err;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Writes a provider API key directly to the daemon's OS Keychain (`PUT /api/providers/{id}/key`).
    pub fn put_gateway_provider_key(&self, provider_id: String, key: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.put_provider_key(&pid, &key).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not store key for '{provider_id}'")
                                    }
                                    Locale::ZhCn => {
                                        format!("无法保存供应商「{provider_id}」的密钥")
                                    }
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a provider API key from the daemon's OS Keychain (`DELETE /api/providers/{id}/key`).
    pub fn delete_gateway_provider_key(&self, provider_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_provider_key(&pid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not clear key for '{provider_id}'")
                                    }
                                    Locale::ZhCn => {
                                        format!("无法清除供应商「{provider_id}」的密钥")
                                    }
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Enables or disables a Gateway provider (`PATCH /api/providers/{id}`).
    pub fn toggle_gateway_provider(
        &self,
        provider_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_provider_enabled(&pid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => this.refresh_gateway_providers(cx),
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Could not update '{provider_id}'"),
                                    Locale::ZhCn => format!("无法更新供应商「{provider_id}」"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Tests live upstream connectivity or discovers models for a provider.
    pub fn test_gateway_provider(
        &self,
        provider_id: String,
        discover_only: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = if discover_only {
                client.discover_provider_models(&pid).await
            } else {
                client.test_provider(&pid, None).await
            };
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    match result {
                        Ok(res) => {
                            let ok = res.ok;
                            let detail = res.error.clone().or_else(|| {
                                res.latency_ms.map(|ms| match locale {
                                    Locale::EnUs => format!("Latency {ms:.0} ms"),
                                    Locale::ZhCn => format!("延迟 {ms:.0} ms"),
                                })
                            });
                            this.store.provider_test_results.insert(provider_id.clone(), res);
                            this.store.push_toast(
                                if ok {
                                    ToastLevel::Success
                                } else {
                                    ToastLevel::Warning
                                },
                                if ok {
                                    match locale {
                                        Locale::EnUs => format!("Provider '{provider_id}' reachable"),
                                        Locale::ZhCn => format!("供应商「{provider_id}」连接正常"),
                                    }
                                } else {
                                    match locale {
                                        Locale::EnUs => {
                                            format!("Provider '{provider_id}' test failed")
                                        }
                                        Locale::ZhCn => {
                                            format!("供应商「{provider_id}」连接测试失败")
                                        }
                                    }
                                },
                                detail,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Provider '{provider_id}' test failed"),
                                    Locale::ZhCn => format!("供应商「{provider_id}」连接测试失败"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs live routing policy dry-run (`POST /api/rules/dry-run`).
    pub fn run_gateway_dry_run(&self, host_or_model: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let clean_host = self.resolve_dry_run_host(&host_or_model);
        let input = qioqio_contract::api::DryRunInput {
            app_stable_key: None,
            host: clean_host,
            port: 443,
            path: Some("/v1/messages".to_owned()),
            method: Some("POST".to_owned()),
            ingress_mode: qioqio_contract::api::IngressMode::SystemProxy,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.dry_run_rule(&input).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(decision) => {
                            this.store.live_dry_run_result = Some(decision);
                            this.store.live_dry_run_error = None;
                        }
                        Err(err) => {
                            this.store.live_dry_run_error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Refreshes all live Integrations surfaces (External Agents, Skills/MCP, Browser Extension, Endpoints/Bypass).
    pub fn refresh_gateway_integrations(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_live_gateway_or_warn(
            "Start qioqiod first to refresh Gateway integrations.",
            "请先启动 qioqiod 服务后再刷新网关集成数据。",
            cx,
        ) {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let agents = client.list_discovered_agents().await;
            let caps = client.fetch_capabilities_snapshot().await;
            let pairs = client.list_extension_pair_pending().await;
            let research_ext = client.fetch_research_extension_status().await;
            let endpoints = client.list_endpoints().await;
            let bypass = client.fetch_bypass().await;
            let _ = tx.send((agents, caps, pairs, research_ext, endpoints, bypass));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((agents_res, caps_res, pairs_res, research_ext_res, endpoints_res, bypass_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let mut first_err: Option<String> = None;
                    match agents_res {
                        Ok(v) => this.store.live_agents = v,
                        Err(e) => first_err = Some(e.to_string()),
                    }
                    match caps_res {
                        Ok(v) => this.store.live_capabilities = Some(v),
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    if let Ok(v) = pairs_res {
                        this.store.live_extension_pairs = v;
                    }
                    if let Ok(v) = research_ext_res {
                        this.store.live_research_extension_status = Some(v);
                    }
                    if let Ok(v) = endpoints_res {
                        this.store.live_endpoints = v;
                    }
                    if let Ok(v) = bypass_res {
                        this.store.live_bypass = Some(v);
                    }
                    this.store.live_integrations_error = first_err;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Triggers a live Capabilities scan (`POST /api/capabilities/scan`).
    pub fn scan_gateway_capabilities(&mut self, cx: &mut Context<Self>) {
        if !self.ensure_live_gateway_or_warn(
            "Start qioqiod first to scan Gateway capabilities.",
            "请先启动 qioqiod 服务后再执行网关能力扫描。",
            cx,
        ) {
            return;
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.scan_capabilities().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(snap) => {
                            this.store.live_capabilities = Some(snap);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(locale, "Capability scan failed", "能力扫描失败"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Approves or rejects a Browser Extension pairing request.
    pub fn decide_extension_pair(&self, pair_id: String, approve: bool, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = pair_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.decide_extension_pair(&pid, approve).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            if this.store.pending_extension_pair_id.as_deref()
                                == Some(pair_id.as_str())
                            {
                                this.store.pending_extension_pair_id = None;
                            }
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(
                                    locale,
                                    "Extension pairing action failed",
                                    "浏览器扩展配对操作失败",
                                ),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs live `qioqio-harness doctor --json` and updates Desktop's unified diagnostics state.
    pub fn run_harness_doctor(&mut self, cx: &mut Context<Self>) {
        self.store.live_harness_doctor_error = None;
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(run_harness_doctor_blocking());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(snap) => {
                            this.store.live_harness_doctor = Some(snap);
                        }
                        Err(err) => {
                            this.store.live_harness_doctor_error = Some(err);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Attaches GPUI Desktop to a remote `ssh://[user@]host[:port]/path`, `ws://`, or `wss://`
    /// daemon endpoint.
    pub fn attach_remote_endpoint(
        &mut self,
        endpoint_url: String,
        token: Option<String>,
        remote_binary: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = endpoint_url.trim().to_owned();
        let clean_token = token.filter(|t| !t.trim().is_empty());
        if trimmed.starts_with("ssh://") {
            if let Err(err) = qioqio_daemon::SshTarget::parse(&trimmed) {
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Warning,
                    tr(locale, "Check SSH target format", "请检查 SSH 目标格式"),
                    Some(err.to_string()),
                );
                cx.notify();
                return;
            }
            let mut tunnel_config = qioqio_daemon::SshTunnelConfig::default();
            if let Some(bin) = remote_binary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                tunnel_config.remote_binary = bin.to_owned();
            }
            let target = qioqio_daemon::AttachTarget::Ssh {
                uri: trimmed,
                tunnel_config,
            };
            self.connect_harness_session(target, clean_token, cx);
            return;
        }
        if !trimmed.starts_with("ws://") && !trimmed.starts_with("wss://") {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Check remote endpoint URL", "请检查远端端点 URL"),
                Some(
                    tr(
                        locale,
                        "Use ssh://user@host/path, ws://..., or wss://...",
                        "请使用 ssh://user@host/path、ws://... 或 wss://... 格式",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        }
        let target = qioqio_daemon::AttachTarget::WebSocket { url: trimmed };
        self.connect_harness_session(target, clean_token, cx);
    }

    /// Attaches GPUI Desktop to a remote `ssh://`, `ws://`, or `wss://` daemon endpoint.
    pub fn attach_remote_ws_session(
        &mut self,
        ws_url: String,
        token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.attach_remote_endpoint(ws_url, token, None, cx);
    }

    /// Runs live `qioqiod` self-diagnostics (`POST /api/diagnostics/checks`).
    pub fn run_gateway_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.store.live_diagnostics_running = true;
        self.store.live_diagnostics_error = None;
        cx.notify();
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.run_diagnostics_checks().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_diagnostics_running = false;
                    match result {
                        Ok(checks) => {
                            this.store.live_diagnostics_checks = checks;
                        }
                        Err(err) => {
                            this.store.live_diagnostics_error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes an explicit system proxy action (`restore` or `retake`) via live `qioqiod`.
    pub fn run_gateway_proxy_action(&self, restore: bool, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.proxy_action(restore).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    match result {
                        Ok(_) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                if restore {
                                    tr(locale, "System proxy restored", "系统代理已恢复")
                                } else {
                                    tr(locale, "System proxy applied", "系统代理已应用")
                                },
                                None,
                            );
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(locale, "System proxy action failed", "系统代理操作失败"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes offline emergency system-proxy recovery directly from the local recovery journal
    /// (works even when `qioqiod` is stopped or unreachable).
    pub fn emergency_restore_proxy_offline(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = crate::infra::service::emergency_restore_local_guarded(false);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    match result {
                        Ok(res) => {
                            let level = if res.external_change {
                                ToastLevel::Warning
                            } else if res.proxy_restored {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            };
                            this.store.push_toast(
                                level,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Offline proxy recovery: {}", res.status)
                                    }
                                    Locale::ZhCn => format!("离线代理恢复：{}", res.status),
                                },
                                Some(res.detail),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(locale, "Offline proxy recovery failed", "离线代理恢复失败"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Re-scans local host PATH / Homebrew / nvm for all 5 ACP coding agent binaries.
    pub fn refresh_local_acp_backends(&mut self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(probe_local_acp_backends());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(statuses) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.local_acp_backends = statuses;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Starts (or connects to) a local unified `qioqiod` daemon, discovers its Gateway endpoint
    /// and hosted Harness sessions, and refreshes Desktop live state.
    pub fn start_or_connect_qioqiod(&self, cx: &mut Context<Self>) {
        self.start_or_connect_qioqiod_inner(false, cx);
    }

    /// Quiet startup variant: auto-detects or launches `qioqiod` on desktop boot without noisy
    /// warning toasts if `qioqiod` is unavailable (falls back cleanly to `--resume` local harness).
    pub fn start_or_connect_qioqiod_silent(&self, cx: &mut Context<Self>) {
        self.start_or_connect_qioqiod_inner(true, cx);
    }

    fn start_or_connect_qioqiod_inner(&self, silent: bool, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = crate::infra::service::start_local_qioqiod_blocking();
            let discovered = crate::infra::service::discover_local_gateway_endpoint();
            let _ = tx.send((res, discovered));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((res, discovered)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(ep) = discovered {
                        this.store.http_client.configure_gateway(Some(ep));
                        this.refresh_gateway_providers(cx);
                        this.refresh_gateway_control(cx);
                        this.refresh_gateway_integrations(cx);
                        this.refresh_schedules_from_daemon(cx);
                    }
                    this.store.refresh_discovered_sessions();
                    if !silent {
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            if res.ok {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            },
                            if res.ok {
                                tr(locale, "Local qioqiod connected", "已连接本地 qioqiod 服务")
                            } else {
                                tr(locale, "Could not start qioqiod", "无法启动本地 qioqiod 服务")
                            },
                            Some(res.detail),
                        );
                    } else if res.ok {
                        tracing::info!(detail = %res.detail, "auto-connected local qioqiod");
                    } else {
                        tracing::warn!(detail = %res.detail, "auto-start qioqiod skipped; using local --resume harness fallback");
                    }
                    if !this.store.config.use_in_memory_db {
                        this.check_runtime_consistency(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Probes build identity consistency across Desktop (`qioqio-desktop`), CLI (`qioqio-harness`),
    /// and Daemon (`qioqiod`) off the UI thread using source fingerprints & binary SHA-256 hashes.
    ///
    /// When only `CLI` / `Daemon` are out of date and an automatic local repair path exists,
    /// triggers a silent background upgrade first and only surfaces the simplified fallback modal
    /// if the silent upgrade fails.
    pub fn check_runtime_consistency(&mut self, cx: &mut Context<Self>) {
        self.check_runtime_consistency_inner(true, cx);
    }

    fn check_runtime_consistency_inner(
        &mut self,
        allow_silent_auto_upgrade: bool,
        cx: &mut Context<Self>,
    ) {
        if self.store.runtime_consistency_checking {
            return;
        }
        self.store.runtime_consistency_checking = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let endpoint = self.store.http_client.gateway_config();
        let cli_override = self.store.resolved_harness_bin_override.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let report = probe_runtime_consistency_blocking(endpoint, cli_override);
            let _ = tx.send(report);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(report) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.runtime_consistency_checking = false;
                    let sig = report.mismatch_signature();
                    if !report.has_mismatch() {
                        this.store.runtime_consistency_dismissed_sig = None;
                        this.store.runtime_consistency_details_open = false;
                        this.store.runtime_consistency_auto_attempted_sig = None;
                        this.store.runtime_consistency_last_error = None;
                        this.store.runtime_consistency_silent_upgrading = false;
                        this.store.runtime_consistency = Some(report);
                        cx.notify();
                        return;
                    }
                    if this.store.runtime_consistency_dismissed_sig.as_deref()
                        != Some(sig.as_str())
                    {
                        this.store.runtime_consistency_dismissed_sig = None;
                    }
                    if this
                        .store
                        .runtime_consistency_auto_attempted_sig
                        .as_deref()
                        != Some(sig.as_str())
                    {
                        this.store.runtime_consistency_last_error = None;
                    }
                    let should_auto_upgrade = allow_silent_auto_upgrade
                        && this.store.config.auto_start_daemon
                        && !this.store.config.use_in_memory_db
                        && !this.store.runtime_consistency_repairing
                        && report.can_silent_auto_upgrade()
                        && this
                            .store
                            .runtime_consistency_auto_attempted_sig
                            .as_deref()
                            != Some(sig.as_str());
                    this.store.runtime_consistency = Some(report);
                    if should_auto_upgrade {
                        this.store.runtime_consistency_auto_attempted_sig = Some(sig);
                        this.store.runtime_consistency_last_error = None;
                        this.repair_and_relaunch_runtime_consistency_inner(true, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Dismisses the current runtime version-consistency modal until the mismatch state changes.
    pub fn dismiss_runtime_consistency_banner(&mut self, cx: &mut Context<Self>) {
        if let Some(ref rep) = self.store.runtime_consistency {
            self.store.runtime_consistency_dismissed_sig = Some(rep.mismatch_signature());
        }
        self.store.runtime_consistency_details_open = false;
        cx.notify();
    }

    /// Executes user-triggered consistency repair & relaunch from the fallback modal or Settings.
    pub fn repair_and_relaunch_runtime_consistency(&mut self, cx: &mut Context<Self>) {
        self.store.runtime_consistency_last_error = None;
        self.repair_and_relaunch_runtime_consistency_inner(false, cx);
    }

    /// Executes consistency repair & relaunch (`silent = true` runs quietly in the background
    /// without opening a modal or pushing a toast on success; failures populate
    /// `runtime_consistency_last_error` so the simplified fallback modal appears).
    fn repair_and_relaunch_runtime_consistency_inner(
        &mut self,
        silent: bool,
        cx: &mut Context<Self>,
    ) {
        if self.store.runtime_consistency_repairing {
            return;
        }
        let Some(report) = self.store.runtime_consistency.clone() else {
            self.check_runtime_consistency(cx);
            return;
        };
        let locale = self.store.active_locale();

        if let Some(matching_cli) = report.matching_cli_switch_path() {
            self.store.resolved_harness_bin_override = Some(matching_cli);
        }

        let pkgs = report.workspace_packages_to_rebuild();
        let workspace_root = report.workspace_root.clone();
        let needs_daemon_relaunch = report.needs_daemon_relaunch();
        let daemon_bin_hint = report
            .daemon
            .suggested_binary_path
            .clone()
            .or_else(|| report.daemon.binary_path.clone());
        let daemon_pid = report.daemon.running_pid;
        let desktop_relaunch_path = if silent {
            None
        } else {
            report.desktop_relaunch_path()
        };
        let existing_ep = self.store.http_client.gateway_config();
        let release = crate::infra::version_consistency::DESKTOP_BUILD_PROFILE == "release";

        if pkgs.is_empty()
            && !needs_daemon_relaunch
            && desktop_relaunch_path.is_none()
            && report.matching_cli_switch_path().is_some()
        {
            if !silent {
                self.store.push_toast(
                    ToastLevel::Success,
                    crate::i18n::tr(
                        locale,
                        "Switched to matching qioqio-harness binary",
                        "已切换至匹配的 qioqio-harness 版本",
                    ),
                    None,
                );
            }
            self.check_runtime_consistency_inner(false, cx);
            return;
        }

        self.store.runtime_consistency_repairing = true;
        self.store.runtime_consistency_silent_upgrading = silent;
        cx.notify();

        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let mut notes: Vec<String> = Vec::new();
            if !pkgs.is_empty()
                && let Some(ref ws) = workspace_root
            {
                match rebuild_workspace_packages_blocking(ws, &pkgs, release) {
                    Ok(msg) => notes.push(msg),
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
            }

            if needs_daemon_relaunch {
                let target_daemon = daemon_bin_hint
                    .filter(|p| p.is_file())
                    .or_else(crate::infra::service::find_qioqiod_bin);
                let Some(target_daemon) = target_daemon else {
                    let _ = tx.send(Err("Could not locate qioqiod binary to relaunch.".to_owned()));
                    return;
                };
                match relaunch_local_qioqiod_blocking(
                    &target_daemon,
                    existing_ep.as_ref(),
                    daemon_pid,
                ) {
                    Ok(msg) => notes.push(msg),
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
            }

            let mut relaunched_desktop = false;
            if let Some(ref desk_bin) = desktop_relaunch_path {
                if let Err(err) = relaunch_desktop_executable_blocking(desk_bin) {
                    let _ = tx.send(Err(err));
                    return;
                }
                relaunched_desktop = true;
                notes.push(format!("Relaunching {}", desk_bin.display()));
            }

            let new_ep = crate::infra::service::discover_local_gateway_endpoint();
            let _ = tx.send(Ok((notes.join(" · "), new_ep, relaunched_desktop)));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.runtime_consistency_repairing = false;
                    this.store.runtime_consistency_silent_upgrading = false;
                    let loc = this.store.active_locale();
                    match res {
                        Ok((detail, new_ep, relaunched_desktop)) => {
                            this.store.runtime_consistency_last_error = None;
                            if let Some(ep) = new_ep {
                                this.store.http_client.configure_gateway(Some(ep));
                                this.refresh_gateway_providers(cx);
                                this.refresh_gateway_control(cx);
                                this.refresh_gateway_integrations(cx);
                            }
                            if relaunched_desktop {
                                cx.quit();
                                return;
                            }
                            if !silent {
                                this.store.push_toast(
                                    ToastLevel::Success,
                                    crate::i18n::tr(
                                        loc,
                                        "Runtime components synchronized",
                                        "组件已更新",
                                    ),
                                    (!detail.is_empty()).then_some(detail),
                                );
                            }
                            // Re-verify once without re-triggering an auto-upgrade loop.
                            this.check_runtime_consistency_inner(false, cx);
                        }
                        Err(err) => {
                            let summary = err
                                .lines()
                                .rev()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or(&err)
                                .trim()
                                .to_owned();
                            this.store.runtime_consistency_last_error = Some(summary);
                            this.store.runtime_consistency_dismissed_sig = None;
                            if !silent {
                                this.store.push_toast(
                                    ToastLevel::Error,
                                    crate::i18n::tr(
                                        loc,
                                        "Component update failed",
                                        "组件更新失败",
                                    ),
                                    Some(err),
                                );
                            }
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// Initializes the local Gateway Root CA certificate via `qioqio-cli ca init`.
    pub fn init_local_ca(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(crate::infra::service::init_local_ca_blocking());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    this.store.push_toast(
                        if res.ok {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Warning
                        },
                        if res.ok {
                            tr(locale, "Local root CA initialized", "本地根证书已初始化")
                        } else {
                            tr(locale, "Root CA initialization failed", "本地根证书初始化失败")
                        },
                        Some(res.detail),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Restarts the local `qioqiod` Gateway service.
    ///
    /// Tries the managed OS service first (macOS `launchd` / Linux `systemd --user`), and
    /// falls back cleanly to graceful local relaunch (`POST /api/shutdown` + verified-PID
    /// `SIGTERM` + spawning `qioqiod serve --mode unified`) when running unmanaged.
    pub fn restart_local_daemon(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let existing_ep = self.store.http_client.gateway_config();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let managed = crate::infra::service::restart_daemon_blocking();
            let res = if managed.ok {
                managed
            } else if let Some(target_bin) = crate::infra::service::find_qioqiod_bin() {
                match relaunch_local_qioqiod_blocking(&target_bin, existing_ep.as_ref(), None) {
                    Ok(detail) => crate::infra::service::DaemonRestartResult {
                        ok: true,
                        method: "local_relaunch".to_owned(),
                        detail,
                    },
                    Err(err) => crate::infra::service::DaemonRestartResult {
                        ok: false,
                        method: "local_relaunch_failed".to_owned(),
                        detail: err,
                    },
                }
            } else {
                managed
            };
            let discovered = crate::infra::service::discover_local_gateway_endpoint();
            let _ = tx.send((res, discovered));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((res, discovered)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let loc = this.store.active_locale();
                    if let Some(ep) = discovered {
                        this.store.http_client.configure_gateway(Some(ep));
                        this.refresh_gateway_providers(cx);
                        this.refresh_gateway_control(cx);
                        this.refresh_gateway_integrations(cx);
                        this.refresh_schedules_from_daemon(cx);
                    }
                    this.store.refresh_discovered_sessions();
                    this.store.push_toast(
                        if res.ok {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Warning
                        },
                        if res.ok {
                            tr(loc, "Gateway service restarted", "本地网关服务已重启")
                        } else {
                            tr(loc, "Gateway restart failed", "本地网关重启失败")
                        },
                        Some(res.detail),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles a Gateway routing rule's `enabled` state and refreshes the rule list.
    pub fn toggle_gateway_rule(
        &self,
        rule_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let rid = rule_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_rule_enabled(&rid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Could not toggle rule '{rule_id}'"),
                                    Locale::ZhCn => {
                                        format!("无法切换路由规则「{rule_id}」状态")
                                    }
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a Gateway routing rule (`DELETE /api/rules/{id}`) and refreshes control state.
    pub fn delete_gateway_rule(&self, rule_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let rid = rule_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_rule(&rid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Could not delete rule '{rule_id}'"),
                                    Locale::ZhCn => format!("无法删除路由规则「{rule_id}」"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles an LLM endpoint (`PATCH /api/endpoints/{id}`) and refreshes Integrations state.
    pub fn toggle_gateway_endpoint(
        &self,
        endpoint_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let eid = endpoint_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_endpoint_enabled(&eid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not update endpoint '{endpoint_id}'")
                                    }
                                    Locale::ZhCn => format!("无法更新端点「{endpoint_id}」"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a custom LLM endpoint (`DELETE /api/endpoints/{id}`) and refreshes Integrations.
    pub fn delete_gateway_endpoint(&self, endpoint_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let eid = endpoint_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_endpoint(&eid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not delete endpoint '{endpoint_id}'")
                                    }
                                    Locale::ZhCn => format!("无法删除端点「{endpoint_id}」"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a custom bypass rule (`DELETE /api/bypass/{id}`) and refreshes Integrations.
    pub fn delete_gateway_bypass_rule(&self, bypass_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let bid = bypass_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_bypass_rule(&bid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not remove bypass rule '{bypass_id}'")
                                    }
                                    Locale::ZhCn => format!("无法移除旁路规则「{bypass_id}」"),
                                },
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Submits a user decision (`allow_once` / `deny_once`) on a pending Gateway capability approval.
    pub fn decide_gateway_approval(
        &self,
        approval_id: String,
        decision: &'static str,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let aid = approval_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client
                .decide_capability_approval(&aid, decision, Some("decided in qioqio-desktop"))
                .await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            let _ = (&approval_id, decision);
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(
                                    locale,
                                    "Gateway approval action failed",
                                    "网关审批操作失败",
                                ),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Creates a provider on live `qioqiod` Gateway Control API and refreshes the provider list.
    pub fn create_gateway_provider(
        &mut self,
        req: CreateGatewayProviderRequest,
        cx: &mut Context<Self>,
    ) {
        self.create_gateway_provider_with_key(req, None, false, cx);
    }

    /// Ensures `client` points at a live local `qioqiod` Control API endpoint, auto-discovering
    /// or starting `qioqiod` when disconnected or when `force_reconnect` is requested after a
    /// transport/stale-token failure.
    pub(super) async fn ensure_gateway_ready(
        client: &AgentHttpClient,
        force_reconnect: bool,
    ) -> Result<(), String> {
        if !force_reconnect && client.gateway_config().is_some() {
            return Ok(());
        }
        let outcome = tokio::task::spawn_blocking(|| {
            if let Some(ep) = crate::infra::service::discover_local_gateway_endpoint() {
                return Ok(ep);
            }
            let res = crate::infra::service::start_local_qioqiod_blocking();
            if let Some(ep) = crate::infra::service::discover_local_gateway_endpoint() {
                Ok(ep)
            } else {
                Err(format!("Local qioqiod gateway unavailable: {}", res.detail))
            }
        })
        .await
        .map_err(|e| format!("Gateway discovery task failed: {e}"))?;
        match outcome {
            Ok(ep) => {
                client.configure_gateway(Some(ep));
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn should_retry_gateway_transport(err_chain: &str) -> bool {
        !err_chain.contains("returned HTTP 400")
            && !err_chain.contains("returned HTTP 409")
            && !err_chain.contains("returned HTTP 422")
    }

    /// One-step provider creation:
    /// 1. Auto-discovers or launches local `qioqiod` if disconnected (and recovers once if stale).
    /// 2. Creates the provider via `POST /api/providers`.
    /// 3. If `api_key` is provided, immediately stores it in OS Keychain via `PUT /api/providers/{id}/key`.
    /// 4. Automatically runs a connectivity test when a key (or local provider) is present.
    /// 5. Only closes the Add Provider form on success; preserves form inputs and displays inline error on failure.
    pub fn create_gateway_provider_with_key(
        &mut self,
        req: CreateGatewayProviderRequest,
        api_key: Option<String>,
        from_add_form: bool,
        cx: &mut Context<Self>,
    ) {
        if from_add_form {
            self.store.add_provider_submitting = true;
            self.store.add_provider_error = None;
            cx.notify();
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let provider_id = req.id.clone();
        let provider_id_ui = req.id.clone();
        let is_local = req.local;
        let locale = self.store.active_locale();
        let clean_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if let Err(err) = Self::ensure_gateway_ready(&client, false).await {
                let _ = tx.send(Err(err));
                return;
            }

            let mut create_res = client.create_provider(&req).await;
            if let Err(ref first_err) = create_res {
                let first_chain = format!("{first_err:#}");
                if !first_err.is::<crate::infra::http_client::UnconfirmedModelLimits>()
                    && Self::should_retry_gateway_transport(&first_chain)
                    && Self::ensure_gateway_ready(&client, true).await.is_ok()
                {
                    create_res = client.create_provider(&req).await;
                }
            }
            let created_or_exists = match create_res {
                Ok(_) => Ok(()),
                Err(err) => {
                    let msg = format!("{err:#}");
                    // Only explicit credential imports may target an existing entry.
                    // The daemon also returns HTTP 400 for duplicate IDs.
                    let conflict = msg.contains("returned HTTP 409")
                        || msg.to_ascii_lowercase().contains("already exists");
                    if err.is::<crate::infra::http_client::UnconfirmedModelLimits>() {
                        Err(unconfirmed_limits_message(locale))
                    } else if conflict && from_add_form {
                        Err(tr(locale,
                            "This provider ID already exists. Choose another name or edit the existing provider.",
                            "供应商标识已存在。请更换显示名称，或编辑已有供应商。",
                        ).to_owned())
                    } else if conflict && clean_key.is_some() {
                        Ok(())
                    } else {
                        Err(msg)
                    }
                }
            };
            if let Err(err_msg) = created_or_exists {
                let _ = tx.send(Err(err_msg));
                return;
            }

            let mut key_saved = false;
            if let Some(ref key) = clean_key {
                if let Err(err) = client.put_provider_key(&provider_id, key).await {
                    let _ = tx.send(Err(match locale {
                        Locale::EnUs => format!(
                            "Provider created, but saving API key to OS keychain failed: {err:#}"
                        ),
                        Locale::ZhCn => {
                            format!("供应商已创建，但将 API Key 存入系统密钥链失败：{err:#}")
                        }
                    }));
                    return;
                }
                key_saved = true;
            }
            if let Some(ref models) = req.discovered_models
                && !models.is_empty()
            {
                let _ = client
                    .patch_provider_discovered_models(&provider_id, models)
                    .await;
            }

            let test_res = if key_saved || is_local {
                client.test_provider(&provider_id, None).await.ok()
            } else {
                None
            };
            let _ = tx.send(Ok((key_saved, test_res)));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if from_add_form {
                        this.store.add_provider_submitting = false;
                    }
                    if this.store.importing_credential_id.as_deref()
                        == Some(provider_id_ui.as_str())
                    {
                        this.store.importing_credential_id = None;
                    }
                    match result {
                        Ok((_key_saved, test_res)) => {
                            if from_add_form {
                                this.store.add_provider_open = false;
                                this.store.editing_provider_id = None;
                                this.store.provider_modal_test_result = None;
                                this.store.add_provider_error = None;
                            }
                            this.store.selected_provider_id = Some(provider_id_ui.clone());
                            if let Some(tr) = test_res {
                                this.store
                                    .provider_test_results
                                    .insert(provider_id_ui.clone(), tr);
                            }
                            this.refresh_gateway_providers(cx);
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            if from_add_form {
                                this.store.add_provider_error = Some(err.clone());
                            }
                            let loc = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match loc {
                                    Locale::EnUs => {
                                        format!("Could not create provider '{provider_id_ui}'")
                                    }
                                    Locale::ZhCn => format!("无法创建供应商「{provider_id_ui}」"),
                                },
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Updates an existing gateway provider's metadata and optionally replaces its OS Keychain API key.
    pub fn update_gateway_provider_and_key(
        &mut self,
        provider_id: String,
        req: UpdateGatewayProviderRequest,
        api_key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.store.add_provider_submitting = true;
        self.store.add_provider_error = None;
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid_bg = provider_id.clone();
        let pid_ui = provider_id;
        let locale = self.store.active_locale();
        let clean_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if let Err(err) = Self::ensure_gateway_ready(&client, false).await {
                let _ = tx.send(Err(err));
                return;
            }
            let mut update_res = client.update_provider_metadata(&pid_bg, &req).await;
            if let Err(ref first_err) = update_res {
                let first_chain = format!("{first_err:#}");
                if !first_err.is::<crate::infra::http_client::UnconfirmedModelLimits>()
                    && Self::should_retry_gateway_transport(&first_chain)
                    && Self::ensure_gateway_ready(&client, true).await.is_ok()
                {
                    update_res = client.update_provider_metadata(&pid_bg, &req).await;
                }
            }
            if let Err(err) = update_res {
                let message = if err.is::<crate::infra::http_client::UnconfirmedModelLimits>() {
                    unconfirmed_limits_message(locale)
                } else {
                    format!("{err:#}")
                };
                let _ = tx.send(Err(message));
                return;
            }
            if let Some(ref key) = clean_key
                && let Err(err) = client.put_provider_key(&pid_bg, key).await
            {
                let _ = tx.send(Err(match locale {
                    Locale::EnUs => format!("Metadata saved, but keychain update failed: {err:#}"),
                    Locale::ZhCn => format!("供应商配置已保存，但更新密钥链失败：{err:#}"),
                }));
                return;
            }
            let test_res = client.test_provider(&pid_bg, None).await.ok();
            let _ = tx.send(Ok(test_res));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.add_provider_submitting = false;
                    match result {
                        Ok(test_res) => {
                            this.store.add_provider_open = false;
                            this.store.editing_provider_id = None;
                            this.store.provider_modal_test_result = None;
                            this.store.add_provider_error = None;
                            this.store.selected_provider_id = Some(pid_ui.clone());
                            if let Some(tr) = test_res {
                                this.store.provider_test_results.insert(pid_ui.clone(), tr);
                            }
                            this.refresh_gateway_providers(cx);
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.add_provider_error = Some(err.clone());
                            let loc = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match loc {
                                    Locale::EnUs => {
                                        format!("Could not update provider '{pid_ui}'")
                                    }
                                    Locale::ZhCn => format!("无法更新供应商「{pid_ui}」"),
                                },
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

}
