//! Native and ACP routing plus model context-window metadata.

use super::super::*;

impl DesktopStore {
    /// Resolves `(--provider, --model)` and optional `qioqiod` `/v1` proxy env overrides for a
    /// Native (`QioQio`) `qioqio-harness` turn.
    ///
    /// When `qioqiod` is connected with a valid loopback control token and holds ready Keychain
    /// providers or OAuth subscriptions (and no explicit direct API key override was injected via
    /// `live_turn_env_overrides`), routes `qioqio-harness` through `qioqiod`'s CLIProxyAPI-style
    /// `/v1/messages` (for Anthropic-protocol providers / `claude_oauth`) or `/v1/chat/completions`
    /// (for OpenAI-compat providers / Codex OAuth subscriptions). Raw provider secrets never leave
    /// `qioqiod`.
    #[must_use]
    pub fn resolve_native_harness_route(&self, raw_model_id: &str) -> NativeHarnessRoute {
        let has_explicit_direct_key = self.live_turn_env_overrides.iter().any(|(k, v)| {
            !v.trim().is_empty()
                && matches!(
                    k.as_str(),
                    "OPENROUTER_API_KEY"
                        | "OPENAI_API_KEY"
                        | "ANTHROPIC_API_KEY"
                        | "ANTHROPIC_AUTH_TOKEN"
                        | "DEEPSEEK_API_KEY"
                        | "GEMINI_API_KEY"
                        | "ZHIPU_API_KEY"
                )
        });
        if has_explicit_direct_key {
            let (provider, model_id) = self.resolve_native_provider_and_model(raw_model_id);
            return NativeHarnessRoute {
                provider,
                model_id,
                extra_env: Vec::new(),
            };
        }

        if let Some(gw) = self.http_client.gateway_config()
            && let Some(token) = gw
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
        {
            let base = gw.base_url.trim().trim_end_matches('/').to_owned();
            let token_owned = token.to_owned();

            let is_ready_provider = |p: &GatewayProviderSummary| {
                p.enabled
                    && !p.health.eq_ignore_ascii_case("down")
                    && (p.key_stored || p.is_local())
            };
            let is_ready_subscription = |s: &qioqio_contract::api::SubscriptionAccount| {
                s.enabled
                    && s.token_stored
                    && matches!(
                        s.auth_status,
                        qioqio_contract::api::SubscriptionAuthStatus::Active
                            | qioqio_contract::api::SubscriptionAuthStatus::Expiring
                            | qioqio_contract::api::SubscriptionAuthStatus::Expired
                    )
            };

            let route_anthropic = |model: String| NativeHarnessRoute {
                provider: Some("anthropic".to_owned()),
                model_id: Some(model),
                extra_env: vec![
                    ("ANTHROPIC_BASE_URL".to_owned(), base.clone()),
                    ("ANTHROPIC_API_KEY".to_owned(), token_owned.clone()),
                ],
            };
            let route_openai = |model: String| NativeHarnessRoute {
                provider: Some("openai".to_owned()),
                model_id: Some(model),
                extra_env: vec![
                    ("OPENAI_BASE_URL".to_owned(), format!("{base}/v1")),
                    ("OPENAI_API_KEY".to_owned(), token_owned.clone()),
                ],
            };
            let route_for_provider = |p: &GatewayProviderSummary, model: String| {
                let window = p.model_limits.get(&model).and_then(|limits| limits.context_window);
                let mut route = if p.protocol.eq_ignore_ascii_case("anthropic") {
                    route_anthropic(model)
                } else {
                    route_openai(model)
                };
                if let Some(window) = window.filter(|&n| n > 0) {
                    route.extra_env.push(("QIOQIO_CONTEXT_WINDOW".to_owned(), window.to_string()));
                }
                route
            };
            let route_for_subscription =
                |s: &qioqio_contract::api::SubscriptionAccount, model: String| {
                    if s.adapter_id == "claude_oauth" {
                        route_anthropic(model)
                    } else {
                        route_openai(model)
                    }
                };

            let has_ready_gw = self.live_providers.iter().any(is_ready_provider)
                || self.live_subscriptions.iter().any(is_ready_subscription);

            if has_ready_gw {
                // 1. Exact model match in Gateway catalog -> ready provider
                if let Some(cat) = self.live_model_catalog.iter().find(|m| m.id == raw_model_id) {
                    for pid in &cat.providers {
                        if let Some(ready) = self
                            .live_providers
                            .iter()
                            .find(|p| p.id == *pid && is_ready_provider(p))
                        {
                            return route_for_provider(ready, raw_model_id.to_owned());
                        }
                    }
                }

                // 2. Exact model match in ready Gateway provider's discovered_models
                if let Some(ready) = self.live_providers.iter().find(|p| {
                    is_ready_provider(p)
                        && p.discovered_models
                            .as_ref()
                            .is_some_and(|ms| ms.iter().any(|m| m == raw_model_id))
                }) {
                    return route_for_provider(ready, raw_model_id.to_owned());
                }

                // 3. Exact model match in active Gateway OAuth subscription
                if let Some(sub) = self.live_subscriptions.iter().find(|s| {
                    is_ready_subscription(s)
                        && (s.available_models.iter().any(|m| m == raw_model_id)
                            || s.discovered_models
                                .iter()
                                .any(|m| m.available && m.id == raw_model_id))
                }) {
                    return route_for_subscription(sub, raw_model_id.to_owned());
                }

                let m_low = raw_model_id.trim().to_ascii_lowercase();
                let looks_claude = m_low.contains("claude")
                    || m_low.contains("sonnet")
                    || m_low.contains("opus")
                    || m_low.contains("haiku");
                let looks_codex = m_low.contains("gpt")
                    || m_low.contains("codex")
                    || m_low.starts_with("o1")
                    || m_low.starts_with("o3")
                    || m_low.starts_with("o4");
                let is_untouched_default = raw_model_id == self.config.default_model_id
                    && raw_model_id == "claude-sonnet-4-5";

                // 4. Family match against ready subscriptions & providers
                if looks_claude {
                    if let Some(sub) = self
                        .live_subscriptions
                        .iter()
                        .find(|s| is_ready_subscription(s) && s.adapter_id == "claude_oauth")
                    {
                        return route_for_subscription(sub, raw_model_id.to_owned());
                    }
                    if let Some(ready) = self.live_providers.iter().find(|p| {
                        is_ready_provider(p)
                            && (p.protocol.eq_ignore_ascii_case("anthropic")
                                || p.id.to_ascii_lowercase().contains("anthropic")
                                || p.id.to_ascii_lowercase().contains("claude"))
                    }) {
                        return route_for_provider(ready, raw_model_id.to_owned());
                    }
                }
                if looks_codex {
                    if let Some(sub) = self.live_subscriptions.iter().find(|s| {
                        is_ready_subscription(s)
                            && matches!(
                                s.adapter_id.as_str(),
                                "openai_chatgpt" | "openai_siwc" | "copilot"
                            )
                    }) {
                        return route_for_subscription(sub, raw_model_id.to_owned());
                    }
                    if let Some(ready) = self.live_providers.iter().find(|p| {
                        is_ready_provider(p)
                            && (p.id.to_ascii_lowercase().contains("openai")
                                || p.display_name().to_ascii_lowercase().contains("openai"))
                    }) {
                        return route_for_provider(ready, raw_model_id.to_owned());
                    }
                }

                // 5. Fallback to any ready Gateway provider or subscription
                if is_untouched_default {
                    if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
                        let model = ready
                            .discovered_models
                            .as_ref()
                            .and_then(|ms| ms.first().cloned())
                            .unwrap_or_else(|| raw_model_id.to_owned());
                        return route_for_provider(ready, model);
                    }
                    if let Some(sub) = self
                        .live_subscriptions
                        .iter()
                        .find(|s| is_ready_subscription(s))
                    {
                        let model = sub
                            .available_models
                            .first()
                            .cloned()
                            .or_else(|| {
                                sub.discovered_models
                                    .iter()
                                    .find(|m| m.available)
                                    .map(|m| m.id.clone())
                            })
                            .unwrap_or_else(|| raw_model_id.to_owned());
                        return route_for_subscription(sub, model);
                    }
                }

                if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
                    return route_for_provider(ready, raw_model_id.to_owned());
                }
                if let Some(sub) = self
                    .live_subscriptions
                    .iter()
                    .find(|s| is_ready_subscription(s))
                {
                    return route_for_subscription(sub, raw_model_id.to_owned());
                }
            }
        }

        let (provider, model_id) = self.resolve_native_provider_and_model(raw_model_id);
        NativeHarnessRoute {
            provider,
            model_id,
            extra_env: Vec::new(),
        }
    }

    /// Resolves `--model` and optional `qioqiod` `/v1` proxy env overrides for an ACP backend turn.
    ///
    /// - `AcpAntigravity`: strictly official `agy acp` only — NEVER injects proxy env vars.
    /// - If `raw_model_id` is natively owned by `backend`'s own live ACP model list: uses direct
    ///   native ACP with zero proxy overrides.
    /// - Otherwise, if `raw_model_id` belongs to the unified `qioqiod` Gateway pool and `qioqiod`
    ///   is connected with a valid loopback token: routes `Claude Code`, `Codex`, `Pi`, or `ZCode`
    ///   through `qioqiod`'s `/v1` bidirectional proxy so any agent can run any non-Antigravity model.
    #[must_use]
    pub fn resolve_acp_harness_route(
        &self,
        backend: AgentBackend,
        raw_model_id: &str,
    ) -> AcpHarnessRoute {
        let clean = raw_model_id.trim();
        let own_dynamic = self.dynamic_acp_models_for_backend(backend);
        if !clean.is_empty() && own_dynamic.iter().any(|c| c.value == clean) {
            return AcpHarnessRoute {
                model_id: Some(clean.to_owned()),
                extra_env: Vec::new(),
            };
        }

        // Hard anti-abuse redline (AGENTS.md): Antigravity MUST NEVER use reverse-proxy routing.
        if backend == AgentBackend::AcpAntigravity
            || clean.is_empty()
            || crate::infra::env_check::is_forbidden_abuse_provider_id(clean)
        {
            return AcpHarnessRoute::default();
        }

        if self.has_gateway_pool_model(clean)
            && let Some(gw) = self.http_client.gateway_config()
            && let Some(token) = gw
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
        {
            let base = gw.base_url.trim().trim_end_matches('/').to_owned();
            let v1_base = format!("{base}/v1");
            let tok = token.to_owned();
            match backend {
                AgentBackend::AcpClaudeCode => {
                    return AcpHarnessRoute {
                        model_id: Some(clean.to_owned()),
                        extra_env: vec![
                            ("ANTHROPIC_BASE_URL".to_owned(), base),
                            ("ANTHROPIC_AUTH_TOKEN".to_owned(), tok.clone()),
                            ("ANTHROPIC_API_KEY".to_owned(), tok),
                            ("ANTHROPIC_MODEL".to_owned(), clean.to_owned()),
                            ("ANTHROPIC_DEFAULT_SONNET_MODEL".to_owned(), clean.to_owned()),
                            ("ANTHROPIC_DEFAULT_OPUS_MODEL".to_owned(), clean.to_owned()),
                            ("ANTHROPIC_DEFAULT_HAIKU_MODEL".to_owned(), clean.to_owned()),
                        ],
                    };
                }
                AgentBackend::AcpCodex => {
                    return AcpHarnessRoute {
                        model_id: Some(clean.to_owned()),
                        extra_env: vec![
                            ("OPENAI_BASE_URL".to_owned(), v1_base),
                            ("OPENAI_API_KEY".to_owned(), tok),
                        ],
                    };
                }
                AgentBackend::AcpPi => {
                    return AcpHarnessRoute {
                        model_id: Some(format!("qioqio-gateway/{clean}")),
                        extra_env: vec![
                            ("QIOQIO_ACP_GATEWAY_BASE_URL".to_owned(), v1_base),
                            ("QIOQIO_ACP_GATEWAY_TOKEN".to_owned(), tok),
                            ("QIOQIO_ACP_GATEWAY_MODEL".to_owned(), clean.to_owned()),
                        ],
                    };
                }
                AgentBackend::AcpZcode => {
                    return AcpHarnessRoute {
                        model_id: Some(clean.to_owned()),
                        extra_env: vec![
                            ("OPENAI_BASE_URL".to_owned(), v1_base.clone()),
                            ("OPENAI_API_KEY".to_owned(), tok.clone()),
                            ("ANTHROPIC_BASE_URL".to_owned(), base),
                            ("ANTHROPIC_API_KEY".to_owned(), tok.clone()),
                            ("QIOQIO_ACP_GATEWAY_BASE_URL".to_owned(), v1_base),
                            ("QIOQIO_ACP_GATEWAY_TOKEN".to_owned(), tok),
                            ("QIOQIO_ACP_GATEWAY_MODEL".to_owned(), clean.to_owned()),
                        ],
                    };
                }
                AgentBackend::Native
                | AgentBackend::AcpAntigravity
                | AgentBackend::AcpCodeBuddy => {}
            }
        }

        AcpHarnessRoute::default()
    }

    /// Resolves `(--provider, --model)` for a Native (`QioQio`) `qioqio-harness` turn.
    /// Prevents stale non-API CLI providers in `~/.qioqio/config.toml` (such as `codex-cli`)
    /// from blocking turns when the user picked a model or already has a ready Gateway provider.
    #[must_use]
    pub fn resolve_native_provider_and_model(
        &self,
        raw_model_id: &str,
    ) -> (Option<String>, Option<String>) {
        fn infer_canonical_provider(model_id: &str) -> Option<&'static str> {
            let s = model_id.trim().to_ascii_lowercase();
            if s.contains("claude")
                || s.contains("sonnet")
                || s.contains("opus")
                || s.contains("haiku")
            {
                Some("anthropic")
            } else if s.contains("gpt")
                || s.contains("codex")
                || s.starts_with("o1")
                || s.starts_with("o3")
                || s.starts_with("o4")
            {
                Some("openai")
            } else if s.contains("deepseek") {
                Some("deepseek")
            } else if s.contains("gemini") {
                Some("gemini")
            } else if s.contains("glm") || s.contains("zhipu") {
                Some("zhipu")
            } else if s.contains("minimax") {
                Some("minimax")
            } else if s.contains("kimi") || s.contains("moonshot") {
                Some("moonshot")
            } else if s.contains("openrouter") {
                Some("openrouter")
            } else {
                None
            }
        }

        let is_ready_provider = |p: &&GatewayProviderSummary| {
            p.enabled && !p.health.eq_ignore_ascii_case("down") && (p.key_stored || p.is_local())
        };

        // 1. Exact Gateway catalog model -> ready provider match
        if let Some(cat) = self.live_model_catalog.iter().find(|m| m.id == raw_model_id) {
            for pid in &cat.providers {
                if let Some(ready) = self
                    .live_providers
                    .iter()
                    .find(|p| p.id == *pid && is_ready_provider(p))
                {
                    return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
                }
            }
        }

        // 1b. Exact match in ready provider's discovered_models
        if let Some(ready) = self.live_providers.iter().find(|p| {
            is_ready_provider(p)
                && p.discovered_models
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m == raw_model_id))
        }) {
            return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
        }

        let inferred = infer_canonical_provider(raw_model_id);
        let is_untouched_default = raw_model_id == self.config.default_model_id
            && raw_model_id == "claude-sonnet-4-5";

        // 2. Match inferred canonical provider against ready Gateway providers
        if let Some(canon) = inferred
            && let Some(ready) = self.live_providers.iter().find(|p| {
                is_ready_provider(p)
                    && (p.id.eq_ignore_ascii_case(canon)
                        || p.id.to_ascii_lowercase().contains(canon)
                        || p.display_name().to_ascii_lowercase().contains(canon))
            })
        {
            return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
        }

        // 3. Explicit user-selected model: forward both inferred provider and model id
        if !is_untouched_default {
            return (inferred.map(str::to_owned), Some(raw_model_id.to_owned()));
        }

        // 4. Untouched default model: if user has ANY ready Gateway provider, use it rather than
        //    letting a stale CLI provider in `~/.qioqio/config.toml` fail closed.
        if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
            return (Some(ready.id.clone()), None);
        }

        (None, None)
    }

    // Refresh previously cached limits after saving or clearing a model override.
    // Runtime-reported windows for unrelated models and external agents stay intact.
    pub(crate) fn install_provider_list(&mut self, list: Vec<GatewayProviderSummary>) {
        let affected: std::collections::HashSet<_> = self.live_providers.iter().chain(&list)
            .flat_map(|p| p.model_limits.iter())
            .filter(|(_, limits)| limits.context_window.is_some())
            .map(|(id, _)| id.clone())
            .collect();
        self.live_providers = list;
        if affected.is_empty() {
            return;
        }
        for idx in 0..self.threads.len() {
            let thread = &self.threads[idx];
            if thread.agent_backend != AgentBackend::Native || !affected.contains(&thread.model_id) {
                continue;
            }
            let limit = self.known_model_context_limit(&thread.model_id);
            if limit != thread.context_limit_tokens {
                let mut next = thread.clone();
                next.context_limit_tokens = limit;
                match self.db.upsert_thread(&next) {
                    Ok(_) => self.threads[idx] = next,
                    Err(err) => tracing::warn!(error = %err, "failed to store updated context window"),
                }
            }
        }
    }

    pub(crate) fn configured_model_limits(
        &self,
        model_id: &str,
    ) -> Option<qioqio_contract::ModelTokenLimits> {
        if !self.live_providers.iter().any(|p| p.model_limits.contains_key(model_id)) {
            return None;
        }
        let (provider, _) = self.resolve_native_provider_and_model(model_id);
        let provider = provider?;
        self.live_providers.iter().find(|p| p.id == provider)?
            .model_limits.get(model_id).copied()
    }

    /// Resolves a model's known context window capacity in tokens from live gateway metadata
    /// or static catalog definitions, returning `0` when unknown (never fabricated).
    #[must_use]
    pub fn known_model_context_limit(&self, model_id: &str) -> u64 {
        fn parse_ctx_str(raw: &str) -> Option<u64> {
            let trimmed = raw.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(num) = trimmed.strip_suffix('k') {
                return num
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .map(|v| (v * 1_000.0).round() as u64);
            }
            if let Some(num) = trimmed.strip_suffix('m') {
                return num
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .map(|v| (v * 1_000_000.0).round() as u64);
            }
            trimmed.parse::<u64>().ok().filter(|n| *n > 0)
        }
        if let Some(window) = self.configured_model_limits(model_id).and_then(|m| m.context_window) {
            return u64::from(window);
        }
        if let Some(live) = self
            .live_model_catalog
            .iter()
            .find(|m| m.id == model_id)
            .and_then(|m| parse_ctx_str(&m.context))
        {
            return live;
        }
        for opts in self.acp_config_options.values() {
            let model_opt = opts.iter().find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            });
            if let Some(choice) = model_opt.and_then(|opt| {
                opt.choices
                    .iter()
                    .find(|c| c.value.eq_ignore_ascii_case(model_id))
            }) {
                if let Some(limit) = choice
                    .meta
                    .as_ref()
                    .and_then(|m| m.default_context_window.or(m.max_input_tokens))
                {
                    return limit;
                }
                if model_opt
                    .and_then(|o| o.current_value.as_deref())
                    .is_some_and(|cv| cv.eq_ignore_ascii_case(model_id))
                    && let Some(cw_limit) = opts
                        .iter()
                        .find(|o| o.id.eq_ignore_ascii_case("context_window"))
                        .and_then(|o| o.current_value.as_deref())
                        .and_then(parse_ctx_str)
                {
                    return cw_limit;
                }
            }
        }
        catalog_models()
            .into_iter()
            .find(|m| m.id == model_id)
            .map(|m| m.context_limit)
            .unwrap_or(0)
    }

    /// Returns selectable ACP context-window tiers (e.g. CodeBuddy `300K / 600K / 960K`)
    /// and the currently active tier value for the active thread, when supported.
    #[must_use]
    pub fn active_acp_context_window_options(&self) -> (Vec<(String, String)>, Option<String>) {
        let Some(thread) = self.active_thread() else {
            return (Vec::new(), None);
        };
        let backend = self.thread_agent_backend(&thread.id);
        if backend == AgentBackend::Native {
            return (Vec::new(), None);
        }
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return (Vec::new(), None);
        };
        let model_choice = opts
            .iter()
            .find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
            .and_then(|o| {
                o.choices
                    .iter()
                    .find(|c| c.value.eq_ignore_ascii_case(&thread.model_id))
            });
        let cw_opt = opts
            .iter()
            .find(|o| o.id.eq_ignore_ascii_case("context_window"));
        let tiers: Vec<(String, String)> = model_choice
            .and_then(|c| c.meta.as_ref())
            .filter(|m| !m.context_window_options.is_empty())
            .map(|m| m.context_window_options.clone())
            .or_else(|| {
                cw_opt
                    .filter(|o| !o.choices.is_empty())
                    .map(|o| {
                        o.choices
                            .iter()
                            .map(|c| (c.value.clone(), c.label.clone()))
                            .collect()
                    })
            })
            .unwrap_or_default();
        if tiers.len() < 2 {
            return (Vec::new(), None);
        }
        let selected = self
            .thread_acp_context_window
            .get(&thread.id)
            .cloned()
            .or_else(|| {
                (thread.context_limit_tokens > 0)
                    .then(|| thread.context_limit_tokens.to_string())
                    .filter(|v| tiers.iter().any(|(tv, _)| tv == v))
            })
            .or_else(|| {
                cw_opt
                    .and_then(|o| o.current_value.clone())
                    .filter(|v| tiers.iter().any(|(tv, _)| tv == v))
            })
            .or_else(|| {
                model_choice
                    .and_then(|c| c.meta.as_ref())
                    .and_then(|m| m.default_context_window)
                    .map(|n| n.to_string())
                    .filter(|v| tiers.iter().any(|(tv, _)| tv == v))
            })
            .or_else(|| tiers.first().map(|(v, _)| v.clone()));
        (tiers, selected)
    }

    /// Selects a preferred ACP `context_window` tier (e.g. `"300000"`, `"600000"`, `"960000"`)
    /// for the active thread and updates its visible context window capacity immediately.
    pub fn set_active_thread_acp_context_window(&mut self, value: String) {
        let trimmed = value.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        self.thread_acp_context_window
            .insert(tid.clone(), trimmed.clone());
        if let Ok(limit) = trimmed.parse::<u64>()
            && limit > 0
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
        {
            t.context_limit_tokens = limit;
            let clone = t.clone();
            let _ = self.db.upsert_thread(&clone);
        }
    }
}
