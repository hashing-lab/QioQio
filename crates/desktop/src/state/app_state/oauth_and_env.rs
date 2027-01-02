use super::*;

impl DesktopStore {
    /// A result belongs to the exact form draft that started the probe.
    pub(crate) fn invalidate_provider_probe(&mut self) {
        self.provider_probe_revision = self.provider_probe_revision.wrapping_add(1);
        self.provider_modal_testing = false;
        self.provider_modal_test_result = None;
        self.add_provider_error = None;
    }
}

impl AppState {
    /// Executes a real quota-consuming `ping`/`pong` connectivity & latency test from inside
    /// the Add / Edit Provider modal.
    ///
    /// - Add mode, local servers, or Edit mode with a newly pasted API key: sends the real
    ///   `ping`/`pong` inference request directly against the form's `base_url` + `protocol` +
    ///   `api_key` + `test_model`, measuring exact latency and returning reply/usage/error details.
    /// - Edit mode with a blank API key field: delegates to `qioqiod` (`POST /api/providers/{id}/test`
    ///   with `mode: "ping"`) so the saved OS Keychain secret never leaves the daemon.
    #[allow(clippy::too_many_arguments)]
    pub fn probe_provider_modal_connection(
        &mut self,
        editing_id: Option<String>,
        base_url: String,
        protocol: String,
        api_key: Option<String>,
        test_model: String,
        local: bool,
        cx: &mut Context<Self>,
    ) {
        self.store.invalidate_provider_probe();
        let revision = self.store.provider_probe_revision;
        self.store.provider_modal_testing = true;
        self.store.provider_modal_test_result = None;
        cx.notify();

        let locale = self.store.active_locale();
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let clean_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        let clean_url = base_url.trim().to_owned();
        let clean_proto = protocol.trim().to_owned();
        let clean_model = test_model.trim().to_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res: Result<String, String> =
                if let Some(pid) = editing_id.filter(|_| clean_key.is_none() && !local) {
                    if let Err(err) = Self::ensure_gateway_ready(&client, false).await {
                        Err(err)
                    } else {
                        let model_opt = (!clean_model.is_empty()).then_some(clean_model.as_str());
                        let url_opt = (!clean_url.is_empty()).then_some(clean_url.as_str());
                        let proto_opt = (!clean_proto.is_empty()).then_some(clean_proto.as_str());
                        let mut ping_res = client
                            .ping_provider_via_gateway(&pid, url_opt, proto_opt, model_opt)
                            .await;
                        if let Err(ref first_err) = ping_res {
                            let chain = format!("{first_err:#}");
                            if !chain.contains("returned HTTP 400")
                                && !chain.contains("returned HTTP 404")
                                && Self::ensure_gateway_ready(&client, true).await.is_ok()
                            {
                                ping_res = client
                                    .ping_provider_via_gateway(&pid, url_opt, proto_opt, model_opt)
                                    .await;
                            }
                        }
                        match ping_res {
                            Ok(pr) => pr.format_feedback(locale),
                            Err(e) => Err(format!("{e:#}")),
                        }
                    }
                } else {
                    let ping_res = AgentHttpClient::ping_provider_direct(
                        &clean_url,
                        &clean_proto,
                        clean_key.as_deref(),
                        &clean_model,
                    )
                    .await;
                    ping_res.format_feedback(locale)
                };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if this.store.provider_probe_revision != revision {
                        return;
                    }
                    this.store.provider_modal_testing = false;
                    this.store.provider_modal_test_result = Some(res);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Scans compliant local credential sources (official env vars, `~/.qioqio/credentials.toml`
    /// explicit API keys, and local Ollama / LM Studio servers) on a background thread.
    pub fn scan_local_credentials(&mut self, cx: &mut Context<Self>) {
        if self.store.scanning_local_credentials {
            return;
        }
        self.store.scanning_local_credentials = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let found = scan_local_compliant_credentials();
            let _ = tx.send(found);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(found) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.scanning_local_credentials = false;
                    this.store.detected_local_credentials = found;
                    this.maybe_auto_sync_detected_credentials(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Option A: Silently syncs newly discovered compliant local credentials (ZCode, Claude Code,
    /// Codex, env vars, local Ollama/LM Studio — strictly excluding Antigravity) into `qioqiod`
    /// once both gateway provider state and local scan results are available.
    /// Never overwrites existing/disabled user providers; backfills missing `discovered_models`.
    pub fn maybe_auto_sync_detected_credentials(&mut self, cx: &mut Context<Self>) {
        if self.store.config.use_in_memory_db
            || self.store.auto_sync_in_flight
            || !self.store.live_providers_loaded
            || self.store.http_client.gateway_config().is_none()
            || self.store.detected_local_credentials.is_empty()
        {
            return;
        }

        let existing_prov_map: std::collections::HashMap<String, &GatewayProviderSummary> = self
            .store
            .live_providers
            .iter()
            .map(|p| (p.id.clone(), p))
            .collect();
        let existing_sub_ids: std::collections::HashSet<String> = self
            .store
            .live_subscriptions
            .iter()
            .map(|s| s.id.clone())
            .collect();

        let mut to_create: Vec<DetectedLocalCredential> = Vec::new();
        let mut to_backfill_models: Vec<(String, Vec<String>)> = Vec::new();

        for cred in &self.store.detected_local_credentials {
            if crate::infra::env_check::is_forbidden_abuse_provider_id(&cred.provider_id) {
                continue;
            }
            if self
                .store
                .auto_synced_credential_ids
                .contains(&cred.provider_id)
            {
                continue;
            }
            match cred.kind {
                DetectedCredentialKind::OAuthSubscription => {
                    if !existing_sub_ids.contains(&cred.provider_id)
                        && cred
                            .api_key
                            .as_deref()
                            .is_some_and(|k| !k.trim().is_empty())
                    {
                        to_create.push(cred.clone());
                    }
                }
                DetectedCredentialKind::ApiKey | DetectedCredentialKind::LocalServer => {
                    if let Some(existing) = existing_prov_map.get(&cred.provider_id) {
                        // Never re-enable a user-disabled provider; only backfill missing models on enabled ones.
                        if existing.enabled && !cred.models.is_empty() {
                            let existing_mods = existing.discovered_models.as_deref().unwrap_or(&[]);
                            let has_missing = cred
                                .models
                                .iter()
                                .any(|m| !existing_mods.iter().any(|e| e == m));
                            if has_missing {
                                to_backfill_models
                                    .push((cred.provider_id.clone(), cred.models.clone()));
                            }
                        }
                    } else {
                        to_create.push(cred.clone());
                    }
                }
            }
        }

        if to_create.is_empty() && to_backfill_models.is_empty() {
            return;
        }

        for cred in &to_create {
            self.store
                .auto_synced_credential_ids
                .insert(cred.provider_id.clone());
        }
        for (pid, _) in &to_backfill_models {
            self.store.auto_synced_credential_ids.insert(pid.clone());
        }
        self.store.auto_sync_in_flight = true;

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut changed = false;
            for (pid, models) in to_backfill_models {
                if client
                    .patch_provider_discovered_models(&pid, &models)
                    .await
                    .is_ok()
                {
                    changed = true;
                }
            }
            for cred in to_create {
                if cred.kind == DetectedCredentialKind::OAuthSubscription {
                    let Some(access_token) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let adapter_id = cred
                        .adapter_id
                        .clone()
                        .unwrap_or_else(|| "openai_chatgpt".to_owned());
                    let provider_family = if adapter_id == "claude_oauth" {
                        "anthropic"
                    } else {
                        "openai"
                    };
                    let create_payload = serde_json::json!({
                        "id": cred.provider_id,
                        "providerId": provider_family,
                        "adapterId": adapter_id,
                        "label": cred.display_name,
                        "enabled": true,
                        "authMethod": "oauth_pkce",
                        "availableModels": cred.models,
                    });
                    if let Err(err) = client.create_subscription(create_payload).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            continue;
                        }
                    }
                    let import_payload = serde_json::json!({
                        "directAccessToken": access_token,
                        "directRefreshToken": cred.refresh_token,
                        "accountIdentity": cred.account_identity,
                        "planType": cred.plan_type,
                    });
                    if client
                        .import_subscription_tokens(&cred.provider_id, import_payload)
                        .await
                        .is_ok()
                    {
                        changed = true;
                    }
                } else {
                    let req = CreateGatewayProviderRequest {
                        model_limits: Default::default(),
                        id: cred.provider_id.clone(),
                        name: cred.display_name.clone(),
                        base_url: cred.base_url.clone(),
                        protocol: cred.protocol.clone(),
                        local: cred.local,
                        discovered_models: (!cred.models.is_empty()).then_some(cred.models.clone()),
                    };
                    if let Err(err) = client.create_provider(&req).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            continue;
                        }
                        if !cred.models.is_empty() {
                            let _ = client
                                .patch_provider_discovered_models(&cred.provider_id, &cred.models)
                                .await;
                        }
                    }
                    if let Some(key) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && client.put_provider_key(&cred.provider_id, key).await.is_err()
                    {
                        continue;
                    }
                    if cred.models.is_empty() {
                        let _ = client.test_provider(&cred.provider_id, None).await;
                    }
                    changed = true;
                }
            }
            let _ = tx.send(changed);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(changed) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.auto_sync_in_flight = false;
                    if changed {
                        this.refresh_gateway_providers(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// One-click imports a locally detected credential (API key, Local server, or OAuth subscription)
    /// into `qioqiod` OS Keychain / SubscriptionStore.
    pub fn import_detected_credential(
        &mut self,
        cred: DetectedLocalCredential,
        cx: &mut Context<Self>,
    ) {
        self.store.importing_credential_id = Some(cred.provider_id.clone());
        if cred.kind == DetectedCredentialKind::OAuthSubscription {
            let Some(access_token) = cred
                .api_key
                .clone()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            else {
                self.store.importing_credential_id = None;
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Error,
                    match locale {
                        Locale::EnUs => format!("Could not import '{}'", cred.display_name),
                        Locale::ZhCn => format!("无法导入「{}」", cred.display_name),
                    },
                    Some(
                        tr(
                            locale,
                            "No OAuth access token found in credential file.",
                            "凭据文件中未找到 OAuth 访问令牌。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
                return;
            };
            cx.notify();
            let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
            let sub_id = cred.provider_id.clone();
            let display_name = cred.display_name.clone();
            let adapter_id = cred
                .adapter_id
                .clone()
                .unwrap_or_else(|| "openai_chatgpt".to_owned());
            let provider_family = if adapter_id == "claude_oauth" {
                "anthropic"
            } else {
                "openai"
            };
            let refresh_token = cred.refresh_token.clone();
            let identity = cred.account_identity.clone();
            let plan_type = cred.plan_type.clone();
            let models = cred.models.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            rt.spawn(async move {
                if client.gateway_config().is_none() {
                    let discovered = tokio::task::spawn_blocking(|| {
                        crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                            let res = crate::infra::service::start_local_qioqiod_blocking();
                            if res.ok {
                                crate::infra::service::discover_local_gateway_endpoint()
                            } else {
                                None
                            }
                        })
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(ep) = discovered {
                        client.configure_gateway(Some(ep));
                    }
                }

                let create_payload = serde_json::json!({
                    "id": sub_id,
                    "providerId": provider_family,
                    "adapterId": adapter_id,
                    "label": display_name,
                    "enabled": true,
                    "authMethod": "oauth_pkce",
                    "availableModels": models,
                });
                if let Err(err) = client.create_subscription(create_payload).await {
                    let msg = err.to_string();
                    if !(msg.to_ascii_lowercase().contains("already exists")
                        || msg.contains("409"))
                    {
                        let _ = tx.send(Err(msg));
                        return;
                    }
                }
                let complete_payload = serde_json::json!({
                    "directAccessToken": access_token,
                    "directRefreshToken": refresh_token,
                    "accountIdentity": identity,
                    "planType": plan_type,
                });
                let res = client
                    .import_subscription_tokens(&sub_id, complete_payload)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let weak = cx.entity().downgrade();
            let label_ui = cred.display_name;
            cx.spawn(async move |_, cx| {
                if let Ok(result) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        this.store.importing_credential_id = None;
                        let locale = this.store.active_locale();
                        match result {
                            Ok(()) => {
                                this.store.push_toast(
                                    ToastLevel::Success,
                                    match locale {
                                        Locale::EnUs => {
                                            format!("Imported OAuth subscription '{label_ui}'")
                                        }
                                        Locale::ZhCn => format!("已导入 OAuth 订阅「{label_ui}」"),
                                    },
                                    Some(
                                        tr(
                                            locale,
                                            "Ready on local /v1/chat/completions and /v1/messages proxy.",
                                            "已就绪，可通过本地 /v1/chat/completions 与 /v1/messages 代理调用。",
                                        )
                                        .to_owned(),
                                    ),
                                );
                                this.refresh_gateway_providers(cx);
                            }
                            Err(err) => {
                                this.store.push_toast(
                                    ToastLevel::Error,
                                    match locale {
                                        Locale::EnUs => format!("Could not import '{label_ui}'"),
                                        Locale::ZhCn => format!("导入「{label_ui}」失败"),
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
            return;
        }

        let req = CreateGatewayProviderRequest {
            model_limits: Default::default(),
            id: cred.provider_id,
            name: cred.display_name,
            base_url: cred.base_url,
            protocol: cred.protocol,
            local: cred.local,
            discovered_models: (!cred.models.is_empty()).then_some(cred.models),
        };
        self.create_gateway_provider_with_key(req, cred.api_key, false, cx);
    }

    /// One-click imports all unimported locally detected credentials into `qioqiod` sequentially
    /// in one clean async batch so the UI gets a single summary toast without racing vault writes.
    pub fn import_all_detected_credentials(&mut self, cx: &mut Context<Self>) {
        let existing_ready: std::collections::HashSet<String> = self
            .store
            .live_providers
            .iter()
            .filter(|p| p.key_stored || p.is_local())
            .map(|p| p.id.clone())
            .chain(
                self.store
                    .live_subscriptions
                    .iter()
                    .filter(|s| s.token_stored && s.enabled)
                    .map(|s| s.id.clone()),
            )
            .collect();
        let pending: Vec<DetectedLocalCredential> = self
            .store
            .detected_local_credentials
            .iter()
            .filter(|c| !existing_ready.contains(&c.provider_id))
            .cloned()
            .collect();
        if pending.is_empty() {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Info,
                tr(
                    locale,
                    "All detected credentials are already imported",
                    "检测到的凭据已全部导入",
                ),
                None,
            );
            cx.notify();
            return;
        }
        let total = pending.len();
        self.store.importing_credential_id = Some("__all__".to_owned());
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if client.gateway_config().is_none() {
                let discovered = tokio::task::spawn_blocking(|| {
                    crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                        let res = crate::infra::service::start_local_qioqiod_blocking();
                        if res.ok {
                            crate::infra::service::discover_local_gateway_endpoint()
                        } else {
                            None
                        }
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(ep) = discovered {
                    client.configure_gateway(Some(ep));
                }
            }

            let mut succeeded = 0usize;
            let mut failures: Vec<String> = Vec::new();
            for cred in pending {
                if cred.kind == DetectedCredentialKind::OAuthSubscription {
                    let Some(access_token) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        failures.push(format!("{}: missing access token", cred.display_name));
                        continue;
                    };
                    let adapter_id = cred
                        .adapter_id
                        .clone()
                        .unwrap_or_else(|| "openai_chatgpt".to_owned());
                    let provider_family = if adapter_id == "claude_oauth" {
                        "anthropic"
                    } else {
                        "openai"
                    };
                    let create_payload = serde_json::json!({
                        "id": cred.provider_id,
                        "providerId": provider_family,
                        "adapterId": adapter_id,
                        "label": cred.display_name,
                        "enabled": true,
                        "authMethod": "oauth_pkce",
                        "availableModels": cred.models,
                    });
                    if let Err(err) = client.create_subscription(create_payload).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            failures.push(format!("{}: {msg}", cred.display_name));
                            continue;
                        }
                    }
                    let import_payload = serde_json::json!({
                        "directAccessToken": access_token,
                        "directRefreshToken": cred.refresh_token,
                        "accountIdentity": cred.account_identity,
                        "planType": cred.plan_type,
                    });
                    match client
                        .import_subscription_tokens(&cred.provider_id, import_payload)
                        .await
                    {
                        Ok(_) => succeeded += 1,
                        Err(err) => failures.push(format!("{}: {err}", cred.display_name)),
                    }
                } else {
                    let req = CreateGatewayProviderRequest {
                        model_limits: Default::default(),
                        id: cred.provider_id.clone(),
                        name: cred.display_name.clone(),
                        base_url: cred.base_url.clone(),
                        protocol: cred.protocol.clone(),
                        local: cred.local,
                        discovered_models: (!cred.models.is_empty()).then_some(cred.models.clone()),
                    };
                    if let Err(err) = client.create_provider(&req).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            failures.push(format!("{}: {msg}", cred.display_name));
                            continue;
                        }
                        if !cred.models.is_empty() {
                            let _ = client
                                .patch_provider_discovered_models(&cred.provider_id, &cred.models)
                                .await;
                        }
                    }
                    if let Some(key) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Err(err) = client.put_provider_key(&cred.provider_id, key).await
                    {
                        failures.push(format!("{}: {err}", cred.display_name));
                        continue;
                    }
                    if cred.models.is_empty() {
                        let _ = client.test_provider(&cred.provider_id, None).await;
                    }
                    succeeded += 1;
                }
            }
            let _ = tx.send((succeeded, total, failures));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((succeeded, total, failures)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.importing_credential_id = None;
                    let locale = this.store.active_locale();
                    if failures.is_empty() {
                        this.store.push_toast(
                            ToastLevel::Success,
                            match locale {
                                Locale::EnUs => {
                                    format!("Imported {succeeded}/{total} local credentials")
                                }
                                Locale::ZhCn => {
                                    format!("已导入 {succeeded}/{total} 项本地凭据")
                                }
                            },
                            Some(
                                tr(
                                    locale,
                                    "Ready in OS keychain and local /v1 proxy.",
                                    "已存入系统密钥链并通过本地 /v1 代理生效。",
                                )
                                .to_owned(),
                            ),
                        );
                    } else if succeeded > 0 {
                        let fail_count = failures.len();
                        this.store.push_toast(
                            ToastLevel::Warning,
                            match locale {
                                Locale::EnUs => {
                                    format!("Imported {succeeded}/{total} credentials ({fail_count} failed)")
                                }
                                Locale::ZhCn => {
                                    format!("已导入 {succeeded}/{total} 项凭据（{fail_count} 项失败）")
                                }
                            },
                            Some(failures.into_iter().take(2).collect::<Vec<_>>().join("; ")),
                        );
                    } else {
                        this.store.push_toast(
                            ToastLevel::Error,
                            match locale {
                                Locale::EnUs => {
                                    format!("Could not import credentials ({total} items)")
                                }
                                Locale::ZhCn => format!("批量导入凭据失败（共 {total} 项）"),
                            },
                            Some(failures.into_iter().take(2).collect::<Vec<_>>().join("; ")),
                        );
                    }
                    this.refresh_gateway_providers(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Starts an interactive OAuth PKCE or Device Auth subscription login in `qioqiod`.
    pub fn start_oauth_login(
        &mut self,
        adapter_id: &str,
        label: &str,
        auth_method: &str,
        cx: &mut Context<Self>,
    ) {
        let adapter_id = adapter_id.to_owned();
        let label = label.to_owned();
        let auth_method = auth_method.to_owned();
        let account_id = format!(
            "oauth-{}-{}",
            adapter_id.replace('_', "-"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let provider_id = if adapter_id == "claude_oauth" {
            "anthropic"
        } else {
            "openai"
        };
        self.store.add_provider_open = true;
        self.store.editing_provider_id = None;
        self.store.provider_modal_tab = ProviderModalTab::OAuth;
        self.store.pending_oauth_flow = Some(PendingOAuthFlow {
            account_id: account_id.clone(),
            adapter_id: adapter_id.clone(),
            label: label.clone(),
            auth_method: auth_method.clone(),
            authorize_url: None,
            verification_uri: None,
            user_code: None,
            state: String::new(),
            busy: true,
            error: None,
        });
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let acc_id_bg = account_id.clone();
        let adapter_bg = adapter_id.clone();
        let label_bg = label.clone();
        let method_bg = auth_method.clone();
        rt.spawn(async move {
            if client.gateway_config().is_none() {
                let discovered = tokio::task::spawn_blocking(|| {
                    crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                        let res = crate::infra::service::start_local_qioqiod_blocking();
                        if res.ok {
                            crate::infra::service::discover_local_gateway_endpoint()
                        } else {
                            None
                        }
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(ep) = discovered {
                    client.configure_gateway(Some(ep));
                }
            }
            let create_payload = serde_json::json!({
                "id": acc_id_bg,
                "providerId": provider_id,
                "adapterId": adapter_bg,
                "label": label_bg,
                "enabled": true,
                "authMethod": method_bg,
            });
            if let Err(err) = client.create_subscription(create_payload).await {
                let _ = tx.send(Err(err.to_string()));
                return;
            }
            let res = client
                .start_subscription_auth(&acc_id_bg)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(started) => {
                            let url_to_open = started
                                .authorize_url
                                .clone()
                                .or_else(|| started.verification_uri.clone());
                            if let Some(ref url) = url_to_open {
                                open_url_in_browser_best_effort(url);
                            }
                            this.store.pending_oauth_flow = Some(PendingOAuthFlow {
                                account_id,
                                adapter_id,
                                label,
                                auth_method,
                                authorize_url: started.authorize_url,
                                verification_uri: started.verification_uri,
                                user_code: started.user_code,
                                state: started.state,
                                busy: false,
                                error: None,
                            });
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            if let Some(ref mut flow) = this.store.pending_oauth_flow {
                                flow.busy = false;
                                flow.error = Some(err.clone());
                            }
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(locale, "Could not start OAuth sign-in", "无法启动 OAuth 登录"),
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

    /// Completes an active OAuth PKCE (pasted callback URL or code) or polls Device Auth.
    pub fn complete_oauth_login(&mut self, raw_code_input: String, cx: &mut Context<Self>) {
        let Some(flow) = self.store.pending_oauth_flow.clone() else {
            return;
        };
        let is_device = flow.auth_method == "device_auth";
        let (code_opt, state_opt) = parse_oauth_callback_input(&raw_code_input, &flow.state);
        if !is_device && code_opt.is_none() {
            let locale = self.store.active_locale();
            if let Some(ref mut f) = self.store.pending_oauth_flow {
                f.error = Some(
                    tr(
                        locale,
                        "Paste the authorization code or callback URL first.",
                        "请先粘贴授权码或回调链接。",
                    )
                    .to_owned(),
                );
            }
            cx.notify();
            return;
        }
        if let Some(ref mut f) = self.store.pending_oauth_flow {
            f.busy = true;
            f.error = None;
        }
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let acc_id = flow.account_id.clone();
        let label_ui = flow.label.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let payload = if is_device {
                serde_json::json!({ "state": flow.state })
            } else {
                serde_json::json!({
                    "code": code_opt,
                    "state": state_opt,
                })
            };
            let res = client
                .complete_subscription_auth(&acc_id, payload)
                .await
                .map_err(|e| e.to_string());
            if let Ok(ref val) = res
                && val.get("status").and_then(|v| v.as_str()) == Some("completed")
            {
                let _ = client.discover_subscription_models(&acc_id).await;
            }
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(val) => {
                            let locale = this.store.active_locale();
                            let status = val
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("completed");
                            if status == "pending" || status == "slow_down" {
                                if let Some(ref mut f) = this.store.pending_oauth_flow {
                                    f.busy = false;
                                    f.error = Some(
                                        tr(
                                            locale,
                                            "Still waiting for browser confirmation. Click Poll device status again after approving.",
                                            "仍在等待浏览器确认，请完成授权后再点击「轮询授权状态」。",
                                        )
                                        .to_owned(),
                                    );
                                }
                            } else if status == "expired" || status == "denied" {
                                if let Some(ref mut f) = this.store.pending_oauth_flow {
                                    f.busy = false;
                                    f.error = Some(match locale {
                                        Locale::EnUs => {
                                            format!("OAuth sign-in {status}. Start again.")
                                        }
                                        Locale::ZhCn => {
                                            format!("OAuth 授权状态为 {status}，请重新开始。")
                                        }
                                    });
                                }
                            } else {
                                this.store.pending_oauth_flow = None;
                                if this.store.provider_modal_tab == ProviderModalTab::OAuth {
                                    this.store.add_provider_open = false;
                                }
                                this.store.push_toast(
                                    ToastLevel::Success,
                                    match locale {
                                        Locale::EnUs => {
                                            format!("Connected '{label_ui}' OAuth account")
                                        }
                                        Locale::ZhCn => format!("已连接「{label_ui}」OAuth 账号"),
                                    },
                                    Some(
                                        tr(
                                            locale,
                                            "Available on local /v1/chat/completions and /v1/messages proxy.",
                                            "可通过本地 /v1/chat/completions 与 /v1/messages 代理使用。",
                                        )
                                        .to_owned(),
                                    ),
                                );
                                this.refresh_gateway_providers(cx);
                            }
                        }
                        Err(err) => {
                            if let Some(ref mut f) = this.store.pending_oauth_flow {
                                f.busy = false;
                                f.error = Some(err.clone());
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn refresh_subscription_account(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(client.refresh_subscription(&id_bg).await.map_err(|e| e.to_string()));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(_acc) => {
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Could not refresh '{id}'"),
                                    Locale::ZhCn => format!("刷新「{id}」令牌失败"),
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

    pub fn discover_subscription_models_action(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(
                client
                    .discover_subscription_models(&id_bg)
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(_acc) => {
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not discover models for '{id}'")
                                    }
                                    Locale::ZhCn => format!("发现「{id}」可用模型失败"),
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

    pub fn delete_subscription_account(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(client.delete_subscription(&id_bg).await.map_err(|e| e.to_string()));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(()) => {
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Could not remove '{id}'"),
                                    Locale::ZhCn => format!("移除「{id}」失败"),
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

    /// Deletes a provider from live `qioqiod` Gateway Control API and refreshes the provider list.
    pub fn delete_gateway_provider(
        &self,
        provider_id: String,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_provider(&pid, true).await;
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
                                        format!("Could not delete provider '{provider_id}'")
                                    }
                                    Locale::ZhCn => format!("删除供应商「{provider_id}」失败"),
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

    /// Attaches GPUI Desktop to a live `qioqio-daemon` / `qioqiod` Harness session and streams
    /// incoming frames into `DesktopStore::apply_harness_delta`.
    pub fn connect_harness_session(
        &mut self,
        target: qioqio_daemon::AttachTarget,
        auth_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.store.active_harness_bridge_gen = self.store.active_harness_bridge_gen.wrapping_add(1);
        let bridge_gen = self.store.active_harness_bridge_gen;
        let (rt, thread_id) = (
            self.store.runtime.clone(),
            self.store
                .active_thread_id
                .clone()
                .unwrap_or_else(|| "live-thread".to_owned()),
        );
        let turn_id = format!("live-turn-{}", Uuid::new_v4());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let opts = qioqio_daemon::AttachOptions {
                auth_token,
                ..qioqio_daemon::AttachOptions::default()
            };
            let res = HarnessSessionBridge::connect(target, opts, thread_id, turn_id).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(connect_res) = rx.await else {
                return;
            };
            let mut delta_rx = match connect_res {
                Ok((bridge, delta_rx)) => {
                    let mut installed = false;
                    let ok = weak.update(cx, |this, cx| {
                        if this.store.active_harness_bridge_gen != bridge_gen {
                            return;
                        }
                        this.store.active_harness_bridge = Some(bridge);
                        installed = true;
                        cx.notify();
                    });
                    if ok.is_err() || !installed {
                        return;
                    }
                    delta_rx
                }
                Err(err) => {
                    let _ = weak.update(cx, |this, cx| {
                        if this.store.active_harness_bridge_gen != bridge_gen {
                            return;
                        }
                        let locale = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Error,
                            tr(
                                locale,
                                "Could not attach Harness session",
                                "无法连接 Harness 会话",
                            ),
                            Some(err.to_string()),
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            while let Some(delta) = delta_rx.recv().await {
                let disconnected = matches!(delta, HarnessUiDelta::Disconnected { .. });
                let schedule_updated = matches!(delta, HarnessUiDelta::ScheduleUpdated { .. });
                let compact_settled_tid = match &delta {
                    HarnessUiDelta::CompactionRecorded { thread_id, .. } => Some(thread_id.clone()),
                    _ => None,
                };
                let compact_settled = match &delta {
                    HarnessUiDelta::CompactionRecorded { .. } => true,
                    HarnessUiDelta::Notice { kind, .. } => {
                        kind == "compact_noop" || kind == "error:compact_failed"
                    }
                    _ => false,
                };
                let live_turn_done_info = match &delta {
                    HarnessUiDelta::TurnComplete {
                        thread_id,
                        turn_id,
                        is_historical: false,
                        ..
                    } => Some((thread_id.clone(), turn_id.clone())),
                    _ => None,
                };
                let bridge_error_msg = match &delta {
                    HarnessUiDelta::Notice { kind, message, .. } if kind.starts_with("error:") => {
                        Some(message.clone())
                    }
                    _ => None,
                };
                let live_turn_done_tid = live_turn_done_info.as_ref().map(|(tid, _)| tid.clone());
                let live_turn_done = live_turn_done_tid.is_some();
                let mut stale = false;
                let ok = weak.update(cx, |this, cx| {
                    if this.store.active_harness_bridge_gen != bridge_gen {
                        stale = true;
                        return;
                    }
                    this.store.apply_harness_delta(delta);
                    if schedule_updated {
                        this.refresh_schedules_from_daemon(cx);
                    }
                    if let Some((ref done_tid, ref done_turn_id)) = live_turn_done_info {
                        this.finish_tracked_schedule_turn(done_tid, done_turn_id, Ok(()), cx);
                    } else if let Some(ref err_msg) = bridge_error_msg
                        && let Some(active_tid) = this.store.active_thread_id.clone()
                    {
                        let tracked: Vec<String> =
                            this.store.active_schedule_turns.keys().cloned().collect();
                        for turn_id in tracked {
                            this.finish_tracked_schedule_turn(
                                &active_tid,
                                &turn_id,
                                Err(err_msg.clone()),
                                cx,
                            );
                        }
                    }
                    if disconnected {
                        this.store.active_harness_bridge = None;
                        this.store.active_mission_snapshot = None;
                        this.store.cloud_worker_tasks.clear();
                        this.store.summary_expand.mission_steer_unit_id = None;
                        if let Some(active_tid) = this.store.active_thread_id.clone() {
                            let tracked: Vec<String> =
                                this.store.active_schedule_turns.keys().cloned().collect();
                            for turn_id in tracked {
                                this.finish_tracked_schedule_turn(
                                    &active_tid,
                                    &turn_id,
                                    Err("Harness session disconnected".to_owned()),
                                    cx,
                                );
                            }
                        }
                    } else if (compact_settled || live_turn_done)
                        && let Some(target_tid) = live_turn_done_tid
                            .clone()
                            .or_else(|| compact_settled_tid.clone())
                            .or_else(|| this.store.active_thread_id.clone())
                        && this.drain_next_queued_for_thread(&target_tid, cx)
                    {
                        return;
                    } else if let Some(done_tid) = live_turn_done_tid {
                        this.schedule_next_step_suggestion(&done_tid, cx);
                        this.schedule_auto_thread_title(&done_tid, false, cx);
                    }
                    cx.notify();
                });
                if ok.is_err() || stale || disconnected {
                    break;
                }
            }
        })
        .detach();
    }

    /// Creates a real non-destructive Git checkpoint for the active project (falling back to
    /// an informational timeline marker only when no Git repository is attached).
    pub fn create_checkpoint_live(&mut self, cx: &mut Context<Self>) {
        let Some(workdir) = self.store.active_workdir() else {
            self.store.inject_checkpoint_and_diff();
            cx.notify();
            return;
        };
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(git_create_checkpoint(&workdir));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(cp) if cp.files_changed == 0 && cp.added == 0 && cp.removed == 0 => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Info,
                                tr(
                                    locale,
                                    "Working tree has no file changes",
                                    "当前工作区无文件变更",
                                ),
                                Some(
                                    tr(
                                        locale,
                                        "Skipped empty checkpoint.",
                                        "已跳过空检查点。",
                                    )
                                    .to_owned(),
                                ),
                            );
                        }
                        Ok(cp) => {
                            let turn_index = this
                                .store
                                .timelines
                                .get(&tid)
                                .map(|v| {
                                    v.iter()
                                        .filter(|i| {
                                            matches!(i, TimelineItem::CheckpointMarker { .. })
                                                && !i.is_empty_checkpoint()
                                        })
                                        .count()
                                        + 1
                                })
                                .unwrap_or(1);
                            let items = this.store.timelines.entry(tid.clone()).or_default();
                            turn_projection::insert_before_trailing_streaming_turn(
                                items,
                                TimelineItem::CheckpointMarker {
                                    id: format!("cp-{}", Uuid::new_v4()),
                                    turn_index,
                                    git_ref: cp.git_ref,
                                    files_changed: cp.files_changed,
                                    added: cp.added,
                                    removed: cp.removed,
                                    summary: format!(
                                        "Git checkpoint ({} file(s) tracked)",
                                        cp.files_changed
                                    ),
                                },
                            );
                        }
                        Err(err) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Git checkpoint unavailable", "无法创建 Git 检查点"),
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

    /// Restores tracked files in the active Git workdir back to `git_ref`, automatically saving
    /// a safety backup SHA first when uncommitted edits exist.
    pub fn restore_checkpoint_live(
        &mut self,
        turn_index: usize,
        git_ref: String,
        cx: &mut Context<Self>,
    ) {
        let Some(workdir) = self.store.active_workdir() else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "No local Git project attached", "未关联本地 Git 项目"),
                Some(match locale {
                    Locale::EnUs => format!(
                        "Cannot restore checkpoint #{turn_index} ({git_ref}) without a local workspace."
                    ),
                    Locale::ZhCn => {
                        format!("未关联本地工作区，无法恢复检查点 #{turn_index}（{git_ref}）。")
                    }
                }),
            );
            cx.notify();
            return;
        };
        let rt = self.store.runtime.clone();
        let gref = git_ref.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(git_restore_checkpoint(&workdir, &gref));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let locale = this.store.active_locale();
                    match res {
                        Ok(backup_sha) => {
                            this.store.diff_scope = DiffScope::Checkpoint(turn_index);
                            let detail = match (locale, backup_sha) {
                                (Locale::EnUs, Some(b)) => {
                                    format!("Checked out {git_ref} (pre-restore backup: {b})")
                                }
                                (Locale::EnUs, None) => format!("Checked out {git_ref}"),
                                (Locale::ZhCn, Some(b)) => {
                                    format!("已检出 {git_ref}（恢复前备份：{b}）")
                                }
                                (Locale::ZhCn, None) => format!("已检出 {git_ref}"),
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => format!("Restored checkpoint #{turn_index}"),
                                    Locale::ZhCn => format!("已恢复检查点 #{turn_index}"),
                                },
                                Some(detail),
                            );
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => {
                                        format!("Could not restore checkpoint #{turn_index}")
                                    }
                                    Locale::ZhCn => format!("恢复检查点 #{turn_index} 失败"),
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

    /// Runs a live, honest environment self-check off the UI thread (Core Runtime, Credentials,
    /// ACP Agents, and Workspace CLI Tools) and updates `DesktopStore::env_check_report`.
    pub fn refresh_env_self_check(&mut self, cx: &mut Context<Self>) {
        if !self.store.config.use_in_memory_db {
            self.check_runtime_consistency(cx);
            self.refresh_research_extension_status(cx);
        }
        self.store.env_check_running = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let gw_cfg = self.store.http_client.gateway_config();
        let gw_connected = gw_cfg.is_some();
        let gw_url = gw_cfg.map(|c| c.base_url);
        let gw_ready_providers = self
            .store
            .live_providers
            .iter()
            .filter(|p| p.enabled && (p.key_stored || p.is_local()))
            .count();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let report = run_env_self_check_blocking(gw_connected, gw_url, gw_ready_providers);
            let acp = probe_local_acp_backends();
            let _ = tx.send((report, acp));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((report, acp)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.env_check_running = false;
                    this.store.env_check_report = Some(report);
                    this.store.local_acp_backends = acp;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes one user-triggered repair/install action from the Environment Self-Check page.
    pub fn run_env_fix_action(
        &mut self,
        item_id: String,
        action: EnvFixAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            EnvFixAction::StartDaemon => {
                self.start_or_connect_qioqiod(cx);
                let weak = cx.entity().downgrade();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                    let _ = tx.send(());
                });
                cx.spawn(async move |_, cx| {
                    if rx.await.is_ok() {
                        let _ = weak.update(cx, |this, cx| {
                            this.refresh_env_self_check(cx);
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::OpenProviders => {
                self.store.resources_tab = ResourcesTab::Providers;
                self.store
                    .navigate_to_settings_tab(SettingsTab::ModelProviders, 0.0, false);
                cx.notify();
            }
            EnvFixAction::OpenAgentsTab => {
                self.store.integrations_tab = IntegrationsTab::Agents;
                self.store
                    .navigate_to_settings_tab(SettingsTab::Extensions, 0.0, false);
                cx.notify();
            }
            EnvFixAction::InitLocalCa => {
                self.init_local_ca(cx);
                let weak = cx.entity().downgrade();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    let _ = tx.send(());
                });
                cx.spawn(async move |_, cx| {
                    if rx.await.is_ok() {
                        let _ = weak.update(cx, |this, cx| {
                            this.refresh_env_self_check(cx);
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::CopyInstallCommand { command, .. } => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(command));
                cx.notify();
            }
            EnvFixAction::MigrateLegacyCredentials => {
                self.store.env_fix_busy_id = Some(item_id);
                cx.notify();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn_blocking(move || {
                    let _ = tx.send(run_migrate_legacy_credentials_blocking());
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok(res) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            this.store.env_fix_busy_id = None;
                            let locale = this.store.active_locale();
                            match res {
                                Ok(msg) => {
                                    this.store.push_toast(
                                        ToastLevel::Success,
                                        tr(locale, "Credentials migrated", "凭据已迁移"),
                                        Some(msg),
                                    );
                                    this.refresh_gateway_providers(cx);
                                }
                                Err(err) => {
                                    this.store.push_toast(
                                        ToastLevel::Error,
                                        tr(locale, "Credential migration failed", "凭据迁移失败"),
                                        Some(err),
                                    );
                                }
                            }
                            this.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::InstallNpmPackage { package, binary } => {
                self.store.env_fix_busy_id = Some(item_id);
                let locale = self.store.active_locale();
                self.store.push_toast(
                    ToastLevel::Info,
                    match locale {
                        Locale::EnUs => format!("Installing {package}…"),
                        Locale::ZhCn => format!("正在安装 {package}…"),
                    },
                    Some(
                        tr(
                            locale,
                            "Running `npm install -g` in background.",
                            "正在后台执行 `npm install -g`。",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
                let rt = self.store.runtime.clone();
                let pkg = package.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn_blocking(move || {
                    let _ = tx.send(run_npm_global_install_blocking(&pkg, &binary));
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok(res) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            this.store.env_fix_busy_id = None;
                            let locale = this.store.active_locale();
                            match res {
                                Ok(msg) => {
                                    this.store.push_toast(
                                        ToastLevel::Success,
                                        match locale {
                                            Locale::EnUs => format!("Installed {package}"),
                                            Locale::ZhCn => format!("已安装 {package}"),
                                        },
                                        Some(msg),
                                    );
                                }
                                Err(err) => {
                                    this.store.push_toast(
                                        ToastLevel::Error,
                                        match locale {
                                            Locale::EnUs => format!("Could not install {package}"),
                                            Locale::ZhCn => format!("安装 {package} 失败"),
                                        },
                                        Some(err),
                                    );
                                }
                            }
                            this.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
    }

    /// Runs safe, non-destructive automatic fixes (starting `qioqiod` & migrating legacy credentials).
    pub fn run_safe_env_auto_fixes(&mut self, cx: &mut Context<Self>) {
        let Some(report) = self.store.env_check_report.clone() else {
            self.refresh_env_self_check(cx);
            return;
        };
        let mut ran_any = false;
        for item in report.items {
            match item.fix_action {
                Some(EnvFixAction::StartDaemon) => {
                    ran_any = true;
                    self.run_env_fix_action(item.id, EnvFixAction::StartDaemon, cx);
                }
                Some(EnvFixAction::MigrateLegacyCredentials) => {
                    ran_any = true;
                    self.run_env_fix_action(item.id, EnvFixAction::MigrateLegacyCredentials, cx);
                }
                _ => {}
            }
        }
        if !ran_any {
            self.refresh_env_self_check(cx);
        }
    }

    /// Gracefully detaches any live Harness session bridge and returns to mock mode.
    pub fn disconnect_harness_session(&mut self, cx: &mut Context<Self>) {
        if let Some(bridge) = self.store.active_harness_bridge.take() {
            let _ = bridge.detach();
            self.store.active_mission_snapshot = None;
            self.store.cloud_worker_tasks.clear();
            self.store.summary_expand.mission_steer_unit_id = None;
            if let Some(active_tid) = self.store.active_thread_id.clone() {
                let tracked: Vec<String> =
                    self.store.active_schedule_turns.keys().cloned().collect();
                for turn_id in tracked {
                    self.finish_tracked_schedule_turn(
                        &active_tid,
                        &turn_id,
                        Err("Harness session detached".to_owned()),
                        cx,
                    );
                }
            }
            cx.notify();
        }
    }
}

/// Extracts `(code, state)` from a pasted OAuth callback URL (`http://localhost:1455/auth/callback?code=...&state=...`),
/// Claude Code's `code#state` format, or a bare authorization code.
fn parse_oauth_callback_input(raw: &str, expected_state: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, Some(expected_state.to_owned()));
    }
    if trimmed.contains("code=") {
        let query = trimmed.split_once('?').map_or(trimmed, |(_, q)| q);
        let query = query.split_once('#').map_or(query, |(q, _)| q);
        let mut code = None;
        let mut state = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let decoded = percent_decode_oauth_param(v.trim());
                if k == "code" && !decoded.is_empty() {
                    code = Some(decoded);
                } else if k == "state" && !decoded.is_empty() {
                    state = Some(decoded);
                }
            }
        }
        return (
            code,
            state.or_else(|| (!expected_state.is_empty()).then(|| expected_state.to_owned())),
        );
    }
    if let Some((c, s)) = trimmed.split_once('#') {
        let code = (!c.trim().is_empty()).then(|| c.trim().to_owned());
        let state = (!s.trim().is_empty())
            .then(|| s.trim().to_owned())
            .or_else(|| (!expected_state.is_empty()).then(|| expected_state.to_owned()));
        return (code, state);
    }
    (
        Some(trimmed.to_owned()),
        (!expected_state.is_empty()).then(|| expected_state.to_owned()),
    )
}

fn percent_decode_oauth_param(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn open_url_in_browser_best_effort(url: &str) {
    if cfg!(test) {
        return;
    }
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(trimmed).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", trimmed])
        .spawn();
}
