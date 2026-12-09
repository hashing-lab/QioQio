use crate::i18n::tr;

use super::*;

/// Parsed arguments for the interactive `/spawn` subagent command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnSlashArgs {
    pub task: String,
    pub strategy: &'static str,
    pub roster_role: Option<String>,
    pub executor: String,
    pub max_steps: Option<u32>,
}

/// Parses `/spawn [--role <role>] [--exec|--readonly] [--executor <target>] [--steps <1..=12>] <task>`.
pub fn parse_spawn_slash_args(raw: &str) -> Result<SpawnSlashArgs, String> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() || matches!(tokens[0], "--help" | "-h") {
        return Err("missing task".to_owned());
    }

    let mut strategy = "static_search";
    let mut roster_role: Option<String> = None;
    let mut executor = "native".to_owned();
    let mut max_steps: Option<u32> = None;
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "--" {
            idx += 1;
            break;
        }
        if !tok.starts_with('-') {
            break;
        }
        if matches!(tok, "--exec" | "--write") {
            strategy = "compile_exec";
            idx += 1;
        } else if matches!(tok, "--readonly" | "--read-only") {
            strategy = "static_search";
            idx += 1;
        } else if matches!(tok, "--role" | "-r") {
            let Some(val) = tokens.get(idx + 1).copied().filter(|s| !s.is_empty()) else {
                return Err("flag --role requires a value".to_owned());
            };
            roster_role = Some(val.to_owned());
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--role=") {
            if val.trim().is_empty() {
                return Err("flag --role requires a non-empty value".to_owned());
            }
            roster_role = Some(val.trim().to_owned());
            idx += 1;
        } else if tok == "--executor" {
            let Some(val) = tokens.get(idx + 1).copied().filter(|s| !s.is_empty()) else {
                return Err("flag --executor requires a value".to_owned());
            };
            validate_spawn_executor(val)?;
            executor = val.to_owned();
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--executor=") {
            validate_spawn_executor(val)?;
            executor = val.trim().to_owned();
            idx += 1;
        } else if matches!(tok, "--steps" | "--max-steps") {
            let Some(val) = tokens.get(idx + 1).copied() else {
                return Err("flag --steps requires an integer in 1..=12".to_owned());
            };
            max_steps = Some(parse_spawn_steps(val)?);
            idx += 2;
        } else if let Some(val) = tok
            .strip_prefix("--steps=")
            .or_else(|| tok.strip_prefix("--max-steps="))
        {
            max_steps = Some(parse_spawn_steps(val)?);
            idx += 1;
        } else {
            return Err(format!("unknown option '{tok}'"));
        }
    }

    let task = tokens[idx..].join(" ").trim().to_owned();
    if task.is_empty() {
        return Err("missing task".to_owned());
    }

    Ok(SpawnSlashArgs {
        task,
        strategy,
        roster_role,
        executor,
        max_steps,
    })
}

fn validate_spawn_executor(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed == "native"
        || trimmed
            .strip_prefix("acp:")
            .is_some_and(|r| !r.trim().is_empty())
        || trimmed
            .strip_prefix("cli:")
            .is_some_and(|r| !r.trim().is_empty())
    {
        Ok(())
    } else {
        Err(format!(
            "invalid executor '{raw}' (expected native, acp:<adapter>, or cli:<adapter>)"
        ))
    }
}

fn parse_spawn_steps(raw: &str) -> Result<u32, String> {
    let parsed = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid --steps '{raw}' (expected integer 1..=12)"))?;
    if !(1..=12).contains(&parsed) {
        return Err(format!("--steps {parsed} out of range (expected 1..=12)"));
    }
    Ok(parsed)
}

/// Builds the coordinator delegation directive sent to the active turn for `/spawn`.
#[must_use]
pub fn build_spawn_subagent_prompt(args: &SpawnSlashArgs) -> String {
    let mut payload = serde_json::Map::new();
    payload.insert("task".to_owned(), serde_json::Value::String(args.task.clone()));
    payload.insert(
        "strategy".to_owned(),
        serde_json::Value::String(args.strategy.to_owned()),
    );
    payload.insert(
        "executor".to_owned(),
        serde_json::Value::String(args.executor.clone()),
    );
    if let Some(role) = &args.roster_role {
        payload.insert(
            "roster_role".to_owned(),
            serde_json::Value::String(role.clone()),
        );
    }
    if let Some(steps) = args.max_steps {
        payload.insert(
            "max_steps".to_owned(),
            serde_json::Value::Number(serde_json::Number::from(steps)),
        );
    }
    let json_args =
        serde_json::to_string(&serde_json::Value::Object(payload)).unwrap_or_default();
    format!(
        "User invoked `/spawn`. Delegate this subtask immediately by calling the `spawn_subagent` tool with these exact arguments:\n```json\n{json_args}\n```\nAfter `spawn_subagent` completes, report its findings concisely with `file:line` references."
    )
}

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
                if p.protocol.eq_ignore_ascii_case("anthropic") {
                    route_anthropic(model)
                } else {
                    route_openai(model)
                }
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
                AgentBackend::Native | AgentBackend::AcpAntigravity => {}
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

    /// Returns the last user prompt in the active thread (used by the ErrorBanner Retry action).
    #[must_use]
    pub fn last_user_prompt(&self) -> Option<String> {
        self.active_timeline().iter().rev().find_map(|item| match item {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
    }

    pub fn cancel_agent_backend_switch(&mut self) {
        self.pending_agent_switch = None;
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
        if let Some(live) = self
            .live_model_catalog
            .iter()
            .find(|m| m.id == model_id)
            .and_then(|m| parse_ctx_str(&m.context))
        {
            return live;
        }
        catalog_models()
            .into_iter()
            .find(|m| m.id == model_id)
            .map(|m| m.context_limit)
            .unwrap_or(0)
    }

    /// Discovers context compaction capability from the active session's actual owner,
    /// execution path, and lifecycle state (never inferred solely from backend enum).
    #[must_use]
    pub fn active_compaction_capability(&self) -> SessionCompactionCapability {
        let locale = self.active_locale();
        let active_th = self.active_thread();
        let in_flight = self.compaction_in_flight.is_some();
        let is_streaming = self.active_live_turn.is_some()
            || active_th.is_some_and(|t| t.status.is_active_work());

        if let Some(bridge) = &self.active_harness_bridge {
            return match bridge.compaction_capability() {
                qioqio_daemon::SessionCapability::Supported => {
                    let blocked_reason = if is_streaming {
                        Some(
                            tr(
                                locale,
                                "Cannot compact while a turn is running; cancel or wait for idle.",
                                "当前有任务正在执行，请等待完成或停止后再压缩上下文。",
                            )
                            .to_owned(),
                        )
                    } else if in_flight {
                        Some(
                            tr(
                                locale,
                                "Compaction already in progress.",
                                "正在执行上下文压缩。",
                            )
                            .to_owned(),
                        )
                    } else {
                        None
                    };
                    SessionCompactionCapability {
                        support: CompactionSupport::Supported,
                        reason: tr(
                            locale,
                            "Authoritative daemon session supports L2 context compaction.",
                            "权威 Daemon 会话支持 L2 上下文压缩。",
                        )
                        .to_owned(),
                        can_run_now: blocked_reason.is_none(),
                        blocked_reason,
                    }
                }
                qioqio_daemon::SessionCapability::Unsupported => SessionCompactionCapability {
                    support: CompactionSupport::Unsupported,
                    reason: tr(
                        locale,
                        "Attached session owner reports context compaction is unsupported.",
                        "已连接的会话所有者声明当前不支持上下文压缩。",
                    )
                    .to_owned(),
                    can_run_now: false,
                    blocked_reason: None,
                },
                qioqio_daemon::SessionCapability::Unknown => SessionCompactionCapability {
                    support: CompactionSupport::Unknown,
                    reason: tr(
                        locale,
                        "Attached session has not advertised compaction capability.",
                        "已连接的会话尚未上报上下文压缩能力。",
                    )
                    .to_owned(),
                    can_run_now: false,
                    blocked_reason: None,
                },
            };
        }

        if self.active_agent_backend != AgentBackend::Native {
            let discovered = self.acp_config_options.contains_key(&self.active_agent_backend);
            if discovered {
                return SessionCompactionCapability {
                    support: CompactionSupport::Unsupported,
                    reason: match locale {
                        Locale::EnUs => format!(
                            "{} ACP runtime manages its context window remotely and does not expose compaction.",
                            self.active_agent_backend.display_name()
                        ),
                        Locale::ZhCn => format!(
                            "{} ACP 运行时远程管理上下文窗口，未暴露本地压缩命令。",
                            self.active_agent_backend.display_name()
                        ),
                    },
                    can_run_now: false,
                    blocked_reason: None,
                };
            }
            if let Some(probe_err) = self.acp_probe_errors.get(&self.active_agent_backend) {
                return SessionCompactionCapability {
                    support: CompactionSupport::ProbeFailed,
                    reason: match locale {
                        Locale::EnUs => format!(
                            "{} capability probe failed ({probe_err}); compaction support is unverified.",
                            self.active_agent_backend.display_name()
                        ),
                        Locale::ZhCn => format!(
                            "{} 能力探测失败（{probe_err}），暂无法确认是否支持压缩。",
                            self.active_agent_backend.display_name()
                        ),
                    },
                    can_run_now: false,
                    blocked_reason: None,
                };
            }
            return SessionCompactionCapability {
                support: CompactionSupport::Unknown,
                reason: match locale {
                    Locale::EnUs => format!(
                        "{} ACP session capabilities are not yet discovered.",
                        self.active_agent_backend.display_name()
                    ),
                    Locale::ZhCn => format!(
                        "尚未探测 {} ACP 会话能力，暂不可执行本地压缩。",
                        self.active_agent_backend.display_name()
                    ),
                },
                can_run_now: false,
                blocked_reason: None,
            };
        }

        let live_mode_allowed = !self.config.use_in_memory_db
            || std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_ok();
        let has_harness_bin = self
            .live_turn_env_overrides
            .iter()
            .any(|(k, v)| k == "QIOQIO_HARNESS_BIN" && std::path::Path::new(v.trim()).is_file())
            || find_qioqio_harness_bin().is_some();
        if !live_mode_allowed || !has_harness_bin {
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(
                    locale,
                    "No live `qioqio-harness` session owner is active in this preview store.",
                    "当前预览会话未绑定实时 `qioqio-harness` 运行时，不支持本地伪压缩。",
                )
                .to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        }

        let Some(sdir) = self.active_thread_session_dir() else {
            return SessionCompactionCapability {
                support: CompactionSupport::Unsupported,
                reason: tr(locale, "No active thread.", "当前没有活动会话。").to_owned(),
                can_run_now: false,
                blocked_reason: None,
            };
        };

        let blocked_reason = if is_streaming {
            Some(
                tr(
                    locale,
                    "Cannot compact while a turn is running; cancel or wait for idle.",
                    "当前有任务正在运行，请等待完成或停止后再执行上下文压缩。",
                )
                .to_owned(),
            )
        } else if in_flight {
            Some(tr(locale, "Compaction already in progress.", "正在执行上下文压缩。").to_owned())
        } else if !sdir.join("events.jsonl").is_file() {
            Some(
                tr(
                    locale,
                    "No persisted runtime history (`events.jsonl`) recorded yet for this thread.",
                    "当前会话尚未产生持久化运行时事件日志 (`events.jsonl`)。",
                )
                .to_owned(),
            )
        } else {
            None
        };

        SessionCompactionCapability {
            support: CompactionSupport::Supported,
            reason: tr(
                locale,
                "Compacts the active model context via `qioqio-harness compact` while preserving original history.",
                "通过 `qioqio-harness compact` 压缩活动模型上下文，同时完整保留原始历史记录。",
            )
            .to_owned(),
            can_run_now: blocked_reason.is_none(),
            blocked_reason,
        }
    }

    /// Compresses a thread's conversation history and active file changes into a structured
    /// handoff prompt suitable for starting a fresh session with a different agent backend.
    #[must_use]
    pub fn build_session_handoff_prompt(
        &self,
        source_thread_id: &str,
        from: AgentBackend,
        to: AgentBackend,
    ) -> String {
        fn compact_text(raw: &str, max_chars: usize) -> String {
            let single_line: String = raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if single_line.chars().count() <= max_chars {
                single_line
            } else {
                let mut s: String = single_line
                    .chars()
                    .take(max_chars.saturating_sub(1))
                    .collect();
                s.push('…');
                s
            }
        }

        let title = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .map(|t| t.title.as_str())
            .unwrap_or("Previous session");
        let project_name = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .and_then(|t| self.projects.iter().find(|p| p.id == t.project_id))
            .map(|p| p.name.as_str())
            .unwrap_or("workspace");

        let items = self
            .timelines
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut entries: Vec<String> = Vec::new();
        for item in items {
            match item {
                TimelineItem::UserMessage { text, .. } => {
                    let trimmed = compact_text(text, 260);
                    if !trimmed.is_empty() {
                        entries.push(format!("- **User**: {trimmed}"));
                    }
                }
                TimelineItem::SessionHandoff {
                    from_backend,
                    to_backend,
                    source_title,
                    ..
                } => {
                    entries.push(format!(
                        "- **Session Handoff**: {} → {} ({})",
                        from_backend.display_name(),
                        to_backend.display_name(),
                        compact_text(source_title, 80)
                    ));
                }
                TimelineItem::ContextCompaction { summary, .. } => {
                    entries.push(format!(
                        "- **Context Compaction**: {}",
                        compact_text(summary, 240)
                    ));
                }
                TimelineItem::AssistantTurn {
                    markdown, work_log, ..
                } => {
                    let trimmed = compact_text(markdown, 360);
                    let tool_note = if work_log.is_empty() {
                        String::new()
                    } else {
                        let names: Vec<&str> = work_log
                            .iter()
                            .take(4)
                            .map(|w| w.summary.as_str())
                            .collect();
                        format!(" _(tools: {})_", names.join(", "))
                    };
                    if !trimmed.is_empty() || !tool_note.is_empty() {
                        entries.push(format!("- **Assistant**: {trimmed}{tool_note}"));
                    }
                }
                _ => {}
            }
        }

        let condensed_lines = if entries.len() > 10 {
            let omitted = entries.len() - 10;
            let mut out = Vec::with_capacity(11);
            out.extend_from_slice(&entries[..2]);
            out.push(format!("- _(... {omitted} earlier messages compressed ...)_"));
            out.extend_from_slice(&entries[entries.len() - 8..]);
            out
        } else {
            entries
        };

        let diffs = self
            .diffs
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut out = format!(
            "[Session Handoff · Compressed Context: {} → {}]\n\
             Previous Thread: {}\n\
             Workspace: {}\n\n\
             ### Condensed Conversation Summary\n",
            from.display_name(),
            to.display_name(),
            title,
            project_name,
        );
        if condensed_lines.is_empty() {
            out.push_str("- (No text messages captured)\n");
        } else {
            for line in condensed_lines {
                out.push_str(&line);
                out.push('\n');
            }
        }

        if !diffs.is_empty() {
            out.push_str("\n### Modified Files in Previous Session\n");
            for f in diffs.iter().take(10) {
                out.push_str(&format!("- `{}` (+{} -{})\n", f.path, f.added, f.removed));
            }
        }

        out.push_str(&format!(
            "\n---\nContinue seamlessly as {} from this compressed session handoff. Briefly acknowledge the context and proceed with the latest goal.",
            to.display_name()
        ));
        out
    }

    /// Opens the "Confirm Undo" secondary confirmation dialog targeting user message `msg_id`,
    /// inspecting the nearest pre-turn checkpoint and any changed files since that point.
    pub fn request_undo_to_user_message(&mut self, msg_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        let Some(items) = self.timelines.get(&tid) else {
            return;
        };
        let Some(idx) = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
        }) else {
            return;
        };
        let (prompt_preview, attachment_count) = match &items[idx] {
            TimelineItem::UserMessage { text, chips, .. } => {
                (text.chars().take(120).collect::<String>(), chips.len())
            }
            _ => return,
        };
        let (checkpoint_turn, checkpoint_git_ref) = items[..idx]
            .iter()
            .rev()
            .find_map(|item| match item {
                TimelineItem::CheckpointMarker {
                    turn_index,
                    git_ref,
                    ..
                } => Some((Some(*turn_index), Some(git_ref.clone()))),
                _ => None,
            })
            .unwrap_or((None, None));

        let changed_files = if let Some(ref gref) = checkpoint_git_ref {
            let live = self
                .active_workdir()
                .map(|wd| git_changed_files_since_ref(&wd, gref))
                .unwrap_or_default();
            if !live.is_empty() {
                live.into_iter()
                    .map(|(path, added, removed)| UndoChangedFile {
                        path,
                        added,
                        removed,
                    })
                    .collect()
            } else {
                self.diffs
                    .get(&tid)
                    .map(|files| {
                        files
                            .iter()
                            .map(|f| UndoChangedFile {
                                path: f.path.clone(),
                                added: f.added,
                                removed: f.removed,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
        } else {
            Vec::new()
        };

        self.pending_undo_confirm = Some(PendingUndoConfirm {
            thread_id: tid,
            msg_id: msg_id.to_owned(),
            prompt_preview,
            attachment_count,
            checkpoint_turn,
            checkpoint_git_ref,
            changed_files,
            revert_files: false,
        });
    }

    pub fn cancel_pending_undo(&mut self) {
        self.pending_undo_confirm = None;
    }

    /// Reverts the active thread to just before the user message `msg_id`, returning its original
    /// prompt text and attachments (`composer_chips`) so the composer can repopulate both.
    pub fn revert_thread_to_user_message(&mut self, msg_id: &str) -> Option<RevertedPrompt> {
        let tid = self.active_thread_id.clone()?;
        let (original_text, original_chips, idx) = {
            let items = self.timelines.get(&tid)?;
            let idx = items.iter().position(|item| {
                matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
            })?;
            match &items[idx] {
                TimelineItem::UserMessage { text, chips, .. } => {
                    (text.clone(), chips.clone(), idx)
                }
                _ => return None,
            }
        };

        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.sim_generation += 1;
            if let Some(handle) = self.active_live_turn.take() {
                handle.cancel();
            }
            if let Some(bridge) = &self.active_harness_bridge {
                let _ = bridge.cancel_current_turn(None);
            }
        }

        if let Some(items) = self.timelines.get_mut(&tid) {
            items.truncate(idx);
        }
        self.composer_chips = original_chips.clone();
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Idle;
            t.updated_at = local_hhmm_now();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }
        let detail = if original_chips.is_empty() {
            "Prompt restored to input box for editing".to_owned()
        } else {
            format!(
                "Prompt and {} attachment(s) restored to input box",
                original_chips.len()
            )
        };
        self.push_toast(ToastLevel::Info, "Reverted to message", Some(detail));
        Some(RevertedPrompt {
            text: original_text,
            chips: original_chips,
        })
    }

    pub fn dismiss_error_banner(&mut self, banner_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ErrorBanner { id, dismissed, .. } = item
                    && id == banner_id
                {
                    *dismissed = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Idle);
    }

    pub fn restore_checkpoint(&mut self, turn_index: usize, git_ref: &str) {
        self.diff_scope = DiffScope::Checkpoint(turn_index);
        self.push_toast(
            ToastLevel::Info,
            format!("Restored checkpoint #{turn_index}"),
            Some(format!("Mock worktree reset to {git_ref}")),
        );
    }

    pub fn toggle_diff_file_staged(&mut self, file_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    file.staged = !file.staged;
                    for hunk in &mut file.hunks {
                        hunk.staged = file.staged;
                    }
                }
            }
        }
    }

    pub fn toggle_hunk_staged(&mut self, file_id: &str, hunk_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    for hunk in &mut file.hunks {
                        if hunk.id == hunk_id {
                            hunk.staged = !hunk.staged;
                        }
                    }
                    file.staged = file.hunks.iter().all(|h| h.staged);
                }
            }
        }
    }

    /// Closes the inline composer autocomplete popup and resets its query, selection, and token span.
    pub fn dismiss_composer_popup(&mut self) {
        self.composer_popup = None;
        self.composer_popup_query.clear();
        self.composer_popup_selected = 0;
        self.composer_popup_token_range = None;
    }

    pub fn composer_draft_text(&self, thread_id: Option<&str>) -> &str {
        self.composer_draft_text
            .get(&thread_id.map(str::to_owned))
            .map_or("", String::as_str)
    }

    pub fn set_composer_draft_text(&mut self, thread_id: Option<ThreadId>, text: String) {
        if text.is_empty()
            || thread_id.as_ref().is_some_and(|id| !self.threads.iter().any(|t| &t.id == id))
        {
            self.composer_draft_text.remove(&thread_id);
        } else {
            self.composer_draft_text.insert(thread_id, text);
        }
    }

    pub fn clear_active_composer_draft_text(&mut self) {
        self.composer_draft_text.remove(&self.active_thread_id);
    }

    pub(super) fn clear_composer_drafts(&mut self) {
        self.composer_chips.clear();
        self.composer_draft_text.clear();
        self.inactive_composer_chips.clear();
        self.dismiss_composer_popup();
        self.reset_prompt_history_navigation();
    }

    // The OS file picker can finish after navigation; attach to the draft that opened it.
    pub fn add_composer_files_for_draft(
        &mut self,
        thread_id: Option<ThreadId>,
        paths: &[PathBuf],
    ) -> usize {
        if thread_id == self.active_thread_id {
            return self.add_composer_files(paths);
        }
        if thread_id.as_ref().is_some_and(|id| !self.threads.iter().any(|t| &t.id == id)) {
            return 0;
        }
        let mut target_chips = self.inactive_composer_chips.remove(&thread_id).unwrap_or_default();
        std::mem::swap(&mut self.composer_chips, &mut target_chips);
        let added = self.add_composer_files(paths);
        std::mem::swap(&mut self.composer_chips, &mut target_chips);
        if !target_chips.is_empty() {
            self.inactive_composer_chips.insert(thread_id, target_chips);
        }
        added
    }

    pub fn add_composer_chip(&mut self, kind: ContextChipKind, label: &str, detail: &str) {
        let duplicate = self.composer_chips.iter().any(|c| {
            if !detail.is_empty() {
                c.detail == detail
            } else {
                c.label == label
            }
        });
        if duplicate {
            return;
        }
        self.composer_chips.push(ContextChip {
            id: Uuid::new_v4().to_string(),
            kind,
            label: label.to_string(),
            detail: detail.to_string(),
        });
    }

    /// Attaches one or more local file/image/folder paths (from OS drag-and-drop or file picker)
    /// into `composer_chips`, classifying images automatically and deduplicating by full path.
    pub fn add_composer_files(&mut self, paths: &[PathBuf]) -> usize {
        let before = self.composer_chips.len();
        for path in paths {
            let full = path.display().to_string();
            if full.trim().is_empty() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| full.clone());
            let kind = if crate::domain::is_image_path(&full) {
                ContextChipKind::Image
            } else {
                ContextChipKind::File
            };
            self.add_composer_chip(kind, &name, &full);
        }
        self.composer_chips.len().saturating_sub(before)
    }

    pub fn remove_composer_chip(&mut self, chip_id: &str) {
        self.composer_chips.retain(|c| c.id != chip_id);
        if self
            .attachment_preview
            .as_ref()
            .and_then(|t| t.removable_composer_chip_id.as_deref())
            == Some(chip_id)
        {
            self.attachment_preview = None;
        }
    }

    pub fn open_attachment_preview(
        &mut self,
        chip: ContextChip,
        removable_composer_chip_id: Option<String>,
    ) {
        self.attachment_preview = Some(AttachmentPreviewTarget {
            chip,
            removable_composer_chip_id,
        });
    }

    pub fn close_attachment_preview(&mut self) {
        self.attachment_preview = None;
    }

    pub fn stop_thread(&mut self, thread_id: &str) {
        self.stop_thread_inner(thread_id, true);
    }

    /// Cancels an active turn cleanly without emitting a `"Generation paused"` toast
    /// (used when immediately dispatching a queued message via "Send now").
    pub fn stop_thread_quietly(&mut self, thread_id: &str) {
        self.stop_thread_inner(thread_id, false);
    }

    fn stop_thread_inner(&mut self, thread_id: &str, notify_toast: bool) {
        self.sim_generation += 1;
        if let Some(handle) = self.active_live_turn.take() {
            handle.cancel();
        }
        if let Some(bridge) = &self.active_harness_bridge {
            let _ = bridge.cancel_current_turn(None);
        }
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    is_streaming,
                    thinking,
                    work_log,
                    work_log_collapsed,
                    segments,
                    duration_ms,
                    ..
                } = item
                {
                    if *is_streaming
                        && let Some(mut timing) = self.active_turn_timings.remove(id)
                    {
                        if *duration_ms == 0 {
                            *duration_ms = timing.elapsed_ms();
                        }
                        let think_ms = timing.finish_thinking_ms();
                        collapse_active_thinking(thinking, segments, Some(think_ms));
                    }
                    *is_streaming = false;
                    finalize_turn_segments(thinking, work_log, work_log_collapsed, segments);
                }
            }
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Idle;
            let _ = self.db.upsert_thread(t);
        }
        self.refresh_db_stats();
        if notify_toast {
            self.push_toast(ToastLevel::Info, "Generation paused", None);
        }
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(tid) = self.active_thread_id.clone() {
            self.stop_thread(&tid);
        } else {
            self.sim_generation += 1;
        }
    }

    fn ensure_prompt_history_seeded(&mut self) {
        if !self.prompt_history.is_empty() {
            return;
        }
        let Some(tid) = self.active_thread_id.as_ref() else {
            return;
        };
        let Some(items) = self.timelines.get(tid) else {
            return;
        };
        for item in items {
            if let TimelineItem::UserMessage { text, .. } = item {
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && self.prompt_history.last().map(String::as_str) != Some(trimmed)
                {
                    self.prompt_history.push(trimmed.to_owned());
                    if self.prompt_history.len() > 50 {
                        self.prompt_history.remove(0);
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn has_prompt_history(&self) -> bool {
        if !self.prompt_history.is_empty() {
            return true;
        }
        self.active_timeline()
            .iter()
            .any(|item| matches!(item, TimelineItem::UserMessage { text, .. } if !text.trim().is_empty()))
    }

    pub fn reset_prompt_history_navigation(&mut self) {
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;
    }

    pub fn prompt_history_prev_with_draft(&mut self, current_input: &str) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => {
                self.prompt_history_draft = Some(current_input.to_owned());
                self.prompt_history.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_prev(&mut self) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => self.prompt_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_next(&mut self) -> Option<String> {
        let cur = self.prompt_history_cursor?;
        if cur + 1 >= self.prompt_history.len() {
            self.prompt_history_cursor = None;
            return Some(self.prompt_history_draft.take().unwrap_or_default());
        }
        let next_idx = cur + 1;
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    /// Submits composer text; returns `Some((thread_id, turn_id, prompt))` when a
    /// live stream should be started.
    pub fn submit_composer_text(&mut self, raw_text: &str) -> Option<(String, String, String)> {
        self.submit_composer_text_with_prompt_override(raw_text, None)
    }

    /// Submits composer text while optionally supplying an expanded prompt for the agent runtime
    /// (preserving `raw_text` as the clean user message in the timeline and queue).
    pub fn submit_composer_text_with_prompt_override(
        &mut self,
        raw_text: &str,
        agent_prompt_override: Option<&str>,
    ) -> Option<(String, String, String)> {
        let text = raw_text.trim();
        if text.is_empty() && self.composer_chips.is_empty() {
            return None;
        }
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        // Handle slash commands directly
        if let Some(cmd) = text.split_whitespace().next()
            && cmd.starts_with('/')
        {
            match cmd {
                "/plan" => {
                    self.set_active_work_mode(WorkMode::Plan);
                    self.push_toast(ToastLevel::Info, "Switched to Plan mode", None);
                    return None;
                }
                "/act" => {
                    self.set_active_work_mode(WorkMode::Act);
                    self.push_toast(ToastLevel::Info, "Switched to Act mode", None);
                    return None;
                }
                "/auto" => {
                    self.set_active_work_mode(WorkMode::Auto);
                    self.push_toast(ToastLevel::Info, "Switched to Auto mode", None);
                    return None;
                }
                "/diff" => {
                    self.toggle_right_dock(RightDockTab::Diff);
                    return None;
                }
                "/tree" => {
                    self.toggle_right_dock(RightDockTab::SessionTree);
                    return None;
                }
                "/terminal" | "/term" => {
                    self.terminal_open = !self.terminal_open;
                    return None;
                }
                "/checkpoint" => {
                    self.inject_checkpoint_and_diff();
                    return None;
                }
                "/compact" => {
                    self.push_toast(
                        ToastLevel::Warning,
                        tr(
                            self.active_locale(),
                            "Context compaction requires an active runtime session.",
                            "上下文压缩需要由权威运行时会话执行，当前会话暂不可用。",
                        ),
                        None,
                    );
                    return None;
                }
                "/clear" => {
                    if let Some(tid) = self.active_thread_id.clone() {
                        self.timelines.insert(tid, Vec::new());
                    }
                    self.push_toast(ToastLevel::Info, "Cleared active thread timeline", None);
                    return None;
                }
                _ => {}
            }
        }

        if !text.is_empty() && self.prompt_history.last().map(String::as_str) != Some(text) {
            self.prompt_history.push(text.to_string());
            if self.prompt_history.len() > 50 {
                self.prompt_history.remove(0);
            }
        }

        let thread_id = match self.active_thread_id.clone() {
            Some(id) => id,
            None => {
                let fallback_title: String = if !text.is_empty() {
                    text.chars().take(48).collect()
                } else {
                    self.composer_chips
                        .first()
                        .map(|c| c.label.chars().take(48).collect())
                        .unwrap_or_else(|| "Attachments".to_string())
                };
                // Sending the no-session draft deliberately transfers its chips into the new
                // session; ordinary navigation never transfers attachments between drafts.
                let chips = std::mem::take(&mut self.composer_chips);
                let thread_id = self.create_thread(None, Some(fallback_title));
                self.restore_queued_chips(chips);
                thread_id
            }
        };

        // If already streaming OR compacting, queue the follow-up message so a new turn cannot
        // race with an in-flight context compaction on the same session log.
        let compacting_this_thread =
            self.compaction_in_flight.as_deref() == Some(thread_id.as_str());
        if self.active_thread().is_some_and(|t| t.status.is_active_work()) || compacting_this_thread
        {
            let queued_chips = std::mem::take(&mut self.composer_chips);
            self.queued_messages
                .entry(thread_id)
                .or_default()
                .push(QueuedMessage {
                    id: Uuid::new_v4().to_string(),
                    text: text.to_string(),
                    created_at: local_hhmm_now(),
                    chips: queued_chips,
                });
            let locale = self.active_locale();
            let toast_msg = if compacting_this_thread {
                tr(
                    locale,
                    "Queued message until compaction finishes",
                    "上下文压缩进行中，消息已排队等待执行",
                )
            } else {
                tr(
                    locale,
                    "Queued follow-up message",
                    "已将后续消息加入队列",
                )
            };
            self.push_toast(ToastLevel::Info, toast_msg, None);
            return None;
        }

        let chips = std::mem::take(&mut self.composer_chips);
        let context_header = if chips.is_empty() {
            String::new()
        } else {
            let refs: Vec<String> = chips
                .iter()
                .map(|c| match c.kind {
                    ContextChipKind::Image => {
                        let clean = c.label.trim_start_matches('@');
                        if c.detail.is_empty() || c.detail == clean {
                            format!("Image {clean}")
                        } else {
                            format!("Image {clean} ({})", c.detail)
                        }
                    }
                    ContextChipKind::Skill => {
                        let name = c.label.trim_start_matches('$');
                        if c.detail.is_empty() {
                            format!("Skill ${name}")
                        } else {
                            format!("Skill ${name} (read instructions from {})", c.detail)
                        }
                    }
                    _ => {
                        let clean = c.label.trim_start_matches('@');
                        if c.detail.is_empty()
                            || c.detail == clean
                            || c.detail == "Workspace file"
                        {
                            clean.to_string()
                        } else {
                            format!("{clean} ({})", c.detail)
                        }
                    }
                })
                .collect();
            format!("[Attached context: {}]\n\n", refs.join(", "))
        };
        let effective_body = agent_prompt_override.unwrap_or(text);
        let prompt_for_agent = format!("{context_header}{effective_body}");
        let model_id = self.effective_turn_model_id(&thread_id, self.active_agent_backend);
        let backend = self.active_agent_backend;
        self.set_thread_agent_backend(&thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_string(),
            chips,
            timestamp: local_hhmm_now(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(backend),
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        let _ = self.db.replace_thread_timeline(&thread_id, timeline);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            if Self::is_default_draft_title(&t.title) {
                t.title = text.chars().take(54).collect();
            }
            t.status = SessionStatus::Streaming;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }

        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, prompt_for_agent))
    }

    /// Starts an agent-switch handoff turn as a structured `TimelineItem::SessionHandoff`
    /// system event (not a user chat message and not added to composer prompt history).
    pub fn submit_session_handoff(
        &mut self,
        req: &PendingAgentSwitch,
        handoff_prompt: &str,
    ) -> Option<(String, String, String)> {
        let thread_id = self.active_thread_id.clone()?;
        self.set_thread_agent_backend(&thread_id, req.to_backend);
        let model_id = self.effective_turn_model_id(&thread_id, req.to_backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::SessionHandoff {
            id: format!("handoff-{}", &Uuid::new_v4().to_string()[..8]),
            from_backend: req.from_backend,
            to_backend: req.to_backend,
            source_thread_id: req.source_thread_id.clone(),
            source_title: req.source_title.clone(),
            message_count: req.message_count,
            turn_count: req.turn_count,
            payload: handoff_prompt.to_owned(),
            status: HandoffStatus::Pending,
            timestamp: local_hhmm_now(),
            expanded: false,
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(req.to_backend),
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        self.active_turn_timings
            .insert(turn_id.clone(), ActiveTurnTiming::start_now());
        let _ = self.db.replace_thread_timeline(&thread_id, timeline);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Streaming;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }

        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, handoff_prompt.to_owned()))
    }

    pub fn apply_stream_delta(&mut self, delta: MockStreamDelta) {
        match delta {
            MockStreamDelta::ThinkingChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            segments,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let tb = thinking.get_or_insert_with(|| ThinkingBlock {
                                text: String::new(),
                                duration_ms: 0,
                                expanded: true,
                                is_active: true,
                            });
                            tb.text.push_str(&chunk);
                            tb.duration_ms += 450;
                            *duration_ms += 450;
                            upsert_thinking_segment(segments, tb.text.clone(), tb.duration_ms);
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::ToolUpdate {
                generation,
                thread_id,
                turn_id,
                entry,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            collapse_active_thinking(thinking, segments, None);
                            upsert_work_log_and_segment(work_log, segments, entry);
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::MarkdownChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            collapse_active_thinking(thinking, segments, None);
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            markdown.push_str(&chunk);
                            append_markdown_segment(segments, &chunk);
                            *tokens_out += (chunk.len() / 3).max(4) as u64;
                            *duration_ms += 120;
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::TerminalBytes { generation, bytes } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
                    term.feed_bytes(&bytes);
                    self.terminal_output_seq = self.terminal_output_seq.wrapping_add(1);
                }
            }
            MockStreamDelta::TurnComplete {
                generation,
                thread_id,
                turn_id,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments);
                            self.active_turn_timings.remove(&turn_id);
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
        }
    }

    fn merge_deferred_daemon_status(
        target: &mut DeferredDaemonStatus,
        update: &DeferredDaemonStatus,
    ) {
        if update.active_context_tokens_est.is_some() {
            target.active_context_tokens_est = update.active_context_tokens_est;
        }
        if update.last_input_tokens.is_some() {
            target.last_input_tokens = update.last_input_tokens;
        }
        if update.last_turn_input_tokens.is_some() {
            target.last_turn_input_tokens = update.last_turn_input_tokens;
        }
        if update.context_limit_tokens.is_some() {
            target.context_limit_tokens = update.context_limit_tokens;
        }
    }

    fn record_unpersisted_compaction_cards(
        &mut self,
        thread_id: &str,
        cards: impl IntoIterator<Item = TimelineItem>,
    ) {
        let entry = self
            .unpersisted_compaction_projections
            .entry(thread_id.to_owned())
            .or_default();
        for card in cards {
            Self::upsert_compaction_card_in_slice(entry, card);
        }
    }

    /// Commits a staged initial daemon attach sync (`Welcome` status + catch-up historical
    /// `CompactionCheckpoint` cards) in one atomic SQLite transaction so a cold-started client
    /// can never persist `Welcome` usage metrics without its paired compaction projection cards.
    fn commit_initial_daemon_sync(&mut self, thread_id: &str) {
        let Some(sync) = self.pending_initial_daemon_sync.remove(thread_id) else {
            return;
        };

        let mut combined_cards: Vec<TimelineItem> = self
            .unpersisted_compaction_projections
            .get(thread_id)
            .cloned()
            .unwrap_or_default();
        for card in sync.staged_compactions {
            Self::upsert_compaction_card_in_slice(&mut combined_cards, card);
        }

        if combined_cards.is_empty() {
            self.apply_daemon_status_update(thread_id, sync.status);
            if !self.config.use_in_memory_db {
                self.reconcile_thread_projection_from_runtime(thread_id);
            }
            return;
        }

        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return;
        };
        let mut next_thread = prev_thread;
        if let Some(est) = sync.status.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
        }
        if let Some(lin) = sync.status.last_input_tokens {
            next_thread.last_input_tokens = Some(lin);
        }
        if let Some(ltin) = sync.status.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(ltin);
        }
        if let Some(lim) = sync.status.context_limit_tokens {
            next_thread.context_limit_tokens = lim;
        }
        if let Some(ref pending_req) = next_thread.pending_compaction_request_id
            && sync.matched_request_ids.iter().any(|r| r == pending_req)
        {
            next_thread.pending_compaction_request_id = None;
        }

        let mut next_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();
        for card in &combined_cards {
            Self::upsert_compaction_card_in_slice(&mut next_timeline, card.clone());
        }

        match self
            .db
            .commit_thread_and_timeline(&next_thread, &next_timeline)
        {
            Ok(()) => {
                self.unpersisted_compaction_projections.remove(thread_id);
                self.timelines.insert(thread_id.to_owned(), next_timeline);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    *t = next_thread;
                }
                self.refresh_db_stats();
                if !self.config.use_in_memory_db {
                    self.reconcile_thread_projection_from_runtime(thread_id);
                }
            }
            Err(err) => {
                let locale = self.active_locale();
                self.record_unpersisted_compaction_cards(thread_id, combined_cards);
                tracing::warn!(
                    thread_id,
                    error = %err,
                    "initial daemon sync failed atomic SQLite commit; retaining unpersisted compaction projections"
                );
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Failed saving synced daemon compaction view to Desktop DB; will resync once storage recovers",
                        "同步 Daemon 压缩视图至桌面数据库失败；存储恢复后将自动重新同步",
                    ),
                    Some(err.to_string()),
                );
            }
        }
    }

    /// Persists a daemon status update (`Welcome` or `StatusUpdate`) for `thread_id`.
    ///
    /// If one or more paired `ContextCompaction` cards previously failed SQLite persistence for
    /// `thread_id`, this attempts an atomic `commit_thread_and_timeline` containing BOTH all
    /// pending cards and the new usage snapshot — never allowing a standalone `StatusUpdate` to
    /// overwrite `threads` usage in SQLite without its paired compaction cards.
    fn apply_daemon_status_update(&mut self, thread_id: &str, update: DeferredDaemonStatus) {
        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return;
        };
        let mut next_thread = prev_thread;
        if let Some(est) = update.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
        }
        if let Some(lin) = update.last_input_tokens {
            next_thread.last_input_tokens = Some(lin);
        }
        if let Some(ltin) = update.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(ltin);
        }
        if let Some(lim) = update.context_limit_tokens {
            next_thread.context_limit_tokens = lim;
        }

        if let Some(pending_cards) = self
            .unpersisted_compaction_projections
            .get(thread_id)
            .filter(|cards| !cards.is_empty())
            .cloned()
        {
            let mut next_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();
            for card in pending_cards {
                Self::upsert_compaction_card_in_slice(&mut next_timeline, card);
            }
            next_thread.pending_compaction_request_id = None;
            match self
                .db
                .commit_thread_and_timeline(&next_thread, &next_timeline)
            {
                Ok(()) => {
                    self.unpersisted_compaction_projections.remove(thread_id);
                    self.timelines.insert(thread_id.to_owned(), next_timeline);
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                        *t = next_thread;
                    }
                    self.refresh_db_stats();
                }
                Err(err) => {
                    tracing::warn!(
                        thread_id,
                        error = %err,
                        "holding daemon status update because paired compaction projection failed SQLite commit"
                    );
                }
            }
            return;
        }

        if let Err(err) = self.db.upsert_thread(&next_thread) {
            tracing::warn!(
                thread_id,
                error = %err,
                "failed persisting daemon status update to SQLite"
            );
            return;
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            *t = next_thread;
        }
    }

    /// Applies a live [`HarnessUiDelta`] received from a real `qioqio-daemon` / `qioqiod` session.
    pub fn apply_harness_delta(&mut self, delta: HarnessUiDelta) {
        match delta {
            HarnessUiDelta::Connected {
                session_id,
                head_seq,
                awaiting_catchup,
                compaction_capability: _,
                active_context_tokens_est,
                last_input_tokens,
                last_turn_input_tokens,
                context_limit_tokens,
            } => {
                if let Some(tid) = self.active_thread_id.clone() {
                    let welcome_status = DeferredDaemonStatus {
                        active_context_tokens_est,
                        last_input_tokens,
                        last_turn_input_tokens,
                        context_limit_tokens,
                    };
                    if awaiting_catchup {
                        self.pending_initial_daemon_sync.insert(
                            tid,
                            PendingInitialDaemonSync {
                                status: welcome_status,
                                staged_compactions: Vec::new(),
                                matched_request_ids: Vec::new(),
                            },
                        );
                    } else {
                        self.pending_initial_daemon_sync.remove(&tid);
                        self.apply_daemon_status_update(&tid, welcome_status);
                        if !self.config.use_in_memory_db {
                            self.reconcile_thread_projection_from_runtime(&tid);
                        }
                    }
                }
                self.push_toast(
                    ToastLevel::Success,
                    format!("Attached to session {session_id}"),
                    Some(format!("head_seq={head_seq}")),
                );
            }
            HarnessUiDelta::InitialSyncComplete { thread_id } => {
                self.commit_initial_daemon_sync(&thread_id);
            }
            HarnessUiDelta::StatusSynced {
                thread_id,
                compaction_capability: _,
                active_context_tokens_est,
                last_input_tokens,
                last_turn_input_tokens,
                context_limit_tokens,
            } => {
                let update = DeferredDaemonStatus {
                    active_context_tokens_est,
                    last_input_tokens,
                    last_turn_input_tokens,
                    context_limit_tokens,
                };
                if let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id) {
                    Self::merge_deferred_daemon_status(&mut sync.status, &update);
                } else if self.compaction_in_flight.as_deref() == Some(thread_id.as_str()) {
                    let entry = self.deferred_daemon_status.entry(thread_id).or_default();
                    Self::merge_deferred_daemon_status(entry, &update);
                } else {
                    self.apply_daemon_status_update(&thread_id, update);
                }
            }
            HarnessUiDelta::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
                tokens_out,
            } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out: turn_tokens,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            markdown.push_str(&chunk);
                            append_markdown_segment(segments, &chunk);
                            *turn_tokens += tokens_out.max((chunk.len() / 4) as u64);
                            break;
                        }
                    }
                }
            }
            HarnessUiDelta::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            upsert_work_log_and_segment(work_log, segments, entry);
                            break;
                        }
                    }
                }
            }
            HarnessUiDelta::ApprovalRequested {
                thread_id,
                request_id,
                tier,
                tool_name,
                prompt,
                reason,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::PendingApproval;
                }
                let items = self.timelines.entry(thread_id).or_default();
                items.push(TimelineItem::ApprovalCard {
                    id: request_id,
                    tier,
                    tool_name,
                    target: prompt.clone(),
                    preview: prompt,
                    reason,
                    resolution: None,
                });
            }
            HarnessUiDelta::Notice { kind, message } => {
                if (kind == "compact_noop" || kind == "error:compact_failed")
                    && let Some(tid) = self.compaction_in_flight.take()
                {
                    if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                        && t.pending_compaction_request_id.is_some()
                    {
                        t.pending_compaction_request_id = None;
                        let clone = t.clone();
                        let _ = self.db.upsert_thread(&clone);
                    }
                    if let Some(deferred) = self.deferred_daemon_status.remove(&tid) {
                        self.apply_daemon_status_update(&tid, deferred);
                    }
                }
                let level = if kind.starts_with("error") {
                    ToastLevel::Error
                } else {
                    ToastLevel::Warning
                };
                self.push_toast(level, kind, Some(message));
            }
            HarnessUiDelta::AcpCapabilities {
                executor_id,
                options,
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            HarnessUiDelta::TurnComplete {
                thread_id,
                turn_id,
                tokens_in,
                is_historical,
            } => {
                if is_historical
                    && let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id)
                {
                    if tokens_in > 0 && sync.status.last_input_tokens.is_none() {
                        sync.status.last_input_tokens = Some(tokens_in);
                    }
                    return;
                }
                let mut matched_turn = false;
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            tokens_in: t_in,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            matched_turn = true;
                            *is_streaming = false;
                            if let Some(mut timing) = self.active_turn_timings.remove(&turn_id) {
                                if *duration_ms == 0 {
                                    *duration_ms = timing.elapsed_ms();
                                }
                                let think_ms = timing.finish_thinking_ms();
                                collapse_active_thinking(thinking, segments, Some(think_ms));
                            }
                            if tokens_in > 0 {
                                *t_in = tokens_in;
                            }
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments);
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    let mut changed = !is_historical || matched_turn;
                    if !is_historical {
                        t.status = SessionStatus::Completed;
                        t.last_activity_ms = Utc::now().timestamp_millis();
                        if tokens_in > 0 {
                            t.last_input_tokens = Some(tokens_in);
                        }
                    } else if tokens_in > 0 && t.last_input_tokens.is_none() {
                        t.last_input_tokens = Some(tokens_in);
                        changed = true;
                    }
                    if changed {
                        let thread_clone = t.clone();
                        let items_slice = self
                            .timelines
                            .get(&thread_id)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let _ = self.db.commit_thread_and_timeline(&thread_clone, items_slice);
                    }
                } else if !is_historical
                    && let Some(items) = self.timelines.get(&thread_id)
                {
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
            }
            HarnessUiDelta::CompactionRecorded {
                thread_id,
                checkpoint_event_id,
                request_id,
                summary,
                kept_messages_count,
                active_context_tokens_est,
                is_historical,
            } => {
                if is_historical
                    && let Some(sync) = self.pending_initial_daemon_sync.get_mut(&thread_id)
                {
                    let card = TimelineItem::ContextCompaction {
                        id: format!("compact-{checkpoint_event_id}"),
                        checkpoint_event_id,
                        summary,
                        before_messages: 0,
                        after_messages: kept_messages_count + 1,
                        before_estimated_tokens: None,
                        after_estimated_tokens: Some(active_context_tokens_est),
                        timestamp: local_hhmm_now(),
                        expanded: false,
                    };
                    Self::upsert_compaction_card_in_slice(&mut sync.staged_compactions, card);
                    if sync.status.active_context_tokens_est.is_none() {
                        sync.status.active_context_tokens_est = Some(active_context_tokens_est);
                    }
                    if let Some(req) = request_id {
                        sync.matched_request_ids.push(req);
                    }
                    return;
                }
                if !is_historical
                    && self.compaction_in_flight.as_deref() == Some(thread_id.as_str())
                {
                    self.compaction_in_flight = None;
                }
                let locale = self.active_locale();
                let before_est = if is_historical {
                    None
                } else {
                    self.threads
                        .iter()
                        .find(|t| t.id == thread_id)
                        .and_then(|t| t.active_context_tokens_est)
                };
                let prev_thread = self.threads.iter().find(|t| t.id == thread_id).cloned();
                let prev_timeline = self.timelines.get(&thread_id).cloned();
                let card = TimelineItem::ContextCompaction {
                    id: format!("compact-{checkpoint_event_id}"),
                    checkpoint_event_id,
                    summary,
                    before_messages: 0,
                    after_messages: kept_messages_count + 1,
                    before_estimated_tokens: before_est,
                    after_estimated_tokens: Some(active_context_tokens_est),
                    timestamp: local_hhmm_now(),
                    expanded: false,
                };
                let card_for_retry = card.clone();
                let prior_unpersisted = self
                    .unpersisted_compaction_projections
                    .get(&thread_id)
                    .cloned()
                    .unwrap_or_default();
                let items = self.timelines.entry(thread_id.clone()).or_default();
                for prior in prior_unpersisted {
                    Self::upsert_compaction_card_in_slice(items, prior);
                }
                let inserted_new = Self::upsert_compaction_card_in_slice(items, card);
                let persist_res = if let Some(t) =
                    self.threads.iter_mut().find(|t| t.id == thread_id)
                {
                    // Historical replay populates missing timeline cards without rewinding newer
                    // authoritative Welcome / StatusUpdate context token estimates.
                    if !is_historical || t.active_context_tokens_est.is_none() {
                        t.active_context_tokens_est = Some(active_context_tokens_est);
                    }
                    if !is_historical {
                        if request_id.is_none() || t.pending_compaction_request_id == request_id {
                            t.pending_compaction_request_id = None;
                        }
                        t.updated_at = "just now".to_string();
                        t.last_activity_ms = Utc::now().timestamp_millis();
                    } else if request_id.is_some() && t.pending_compaction_request_id == request_id
                    {
                        t.pending_compaction_request_id = None;
                    }
                    let clone = t.clone();
                    let items_slice = self
                        .timelines
                        .get(&thread_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    self.db.commit_thread_and_timeline(&clone, items_slice)
                } else if let Some(items) = self.timelines.get(&thread_id) {
                    self.db.replace_thread_timeline(&thread_id, items)
                } else {
                    Ok(())
                };
                if let Err(err) = persist_res {
                    match prev_timeline {
                        Some(prev) => {
                            self.timelines.insert(thread_id.clone(), prev);
                        }
                        None => {
                            self.timelines.remove(&thread_id);
                        }
                    }
                    if let (Some(prev), Some(t)) = (
                        prev_thread,
                        self.threads.iter_mut().find(|t| t.id == thread_id),
                    ) {
                        *t = prev;
                    }
                    self.record_unpersisted_compaction_cards(&thread_id, [card_for_retry]);
                    self.deferred_daemon_status.remove(&thread_id);
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                            "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                        ),
                        Some(err.to_string()),
                    );
                } else {
                    self.unpersisted_compaction_projections.remove(&thread_id);
                    if let Some(deferred) = self.deferred_daemon_status.remove(&thread_id) {
                        self.apply_daemon_status_update(&thread_id, deferred);
                    }
                    if !is_historical && inserted_new {
                        self.push_toast(
                            ToastLevel::Success,
                            tr(
                                locale,
                                "Session context compacted by daemon owner",
                                "权威会话运行时已完成上下文压缩",
                            ),
                            Some(format!(
                                "est. {:.1}k active tokens",
                                active_context_tokens_est as f64 / 1000.0
                            )),
                        );
                    }
                    self.refresh_db_stats();
                }
            }
            HarnessUiDelta::PlanUpdated {
                thread_id,
                tasks,
                milestones,
            } => {
                self.apply_runtime_plan_update(&thread_id, tasks, milestones);
            }
            HarnessUiDelta::ScheduleUpdated { .. } => {}
            HarnessUiDelta::Disconnected { reason } => {
                // Clear transient transport / partial initial-sync state, but retain
                // `pending_compaction_request_id` (outcome is unconfirmed) and
                // `unpersisted_compaction_projections` (so reconnect commits or blocks atomically).
                self.compaction_in_flight = None;
                self.deferred_daemon_status.clear();
                self.pending_initial_daemon_sync.clear();
                self.push_toast(ToastLevel::Warning, "Harness Disconnected", Some(reason));
            }
        }
    }

    /// Applies a live streaming event from a real local `qioqio-harness` subprocess turn.
    pub fn apply_live_turn_event(&mut self, ev: LiveTurnEvent) {
        match ev {
            LiveTurnEvent::ThinkingDelta {
                thread_id,
                turn_id,
                delta,
            } => {
                let timing = self
                    .active_turn_timings
                    .entry(turn_id.clone())
                    .or_insert_with(ActiveTurnTiming::start_now);
                timing.raw_thinking_buf.push_str(&delta);
                let cleaned = sanitize_thinking_text(&timing.raw_thinking_buf).to_owned();
                if cleaned.is_empty() || is_partial_thinking_heartbeat(&cleaned) {
                    return;
                }
                timing.mark_thinking_started();
                let live_think_ms = timing
                    .thinking_started_at
                    .map_or(0, |s| s.elapsed().as_millis() as u64);
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            let tb = thinking.get_or_insert_with(|| ThinkingBlock {
                                text: String::new(),
                                duration_ms: 0,
                                expanded: true,
                                is_active: true,
                            });
                            tb.text = cleaned.clone();
                            tb.duration_ms = live_think_ms;
                            tb.is_active = true;
                            upsert_thinking_segment(segments, cleaned, live_think_ms);
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
            } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            tokens_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            collapse_finished_tool_groups(work_log, work_log_collapsed, segments);
                            markdown.push_str(&chunk);
                            append_markdown_segment(segments, &chunk);
                            *tokens_out += (chunk.len() / 4).max(1) as u64;
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            work_log,
                            segments,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            let think_ms = self
                                .active_turn_timings
                                .get_mut(&turn_id)
                                .map(ActiveTurnTiming::finish_and_reset_thinking_ms);
                            collapse_active_thinking(thinking, segments, think_ms);
                            upsert_work_log_and_segment(work_log, segments, entry);
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::AcpCapabilities {
                executor_id,
                options,
                ..
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            LiveTurnEvent::TurnComplete {
                thread_id,
                turn_id,
                final_text,
                tokens_in,
                tokens_out,
            } => {
                self.active_live_turn = None;
                let mut timing = self.active_turn_timings.remove(&turn_id);
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            markdown,
                            segments,
                            duration_ms,
                            tokens_in: t_in,
                            tokens_out: t_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(ref mut tm) = timing {
                                if *duration_ms == 0 {
                                    *duration_ms = tm.elapsed_ms();
                                }
                                let think_ms = tm.finish_thinking_ms();
                                collapse_active_thinking(thinking, segments, Some(think_ms));
                            }
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments);
                            if markdown.trim().is_empty()
                                && let Some(txt) = final_text
                            {
                                *markdown = txt.clone();
                                if !segments.is_empty() && !txt.trim().is_empty() {
                                    append_markdown_segment(segments, &txt);
                                }
                            }
                            if tokens_in > 0 {
                                *t_in = tokens_in;
                            }
                            if tokens_out > 0 {
                                *t_out = tokens_out;
                            }
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                }
                let est_dir = self.thread_session_dir(&thread_id);
                let projection = read_session_lineage_projection(&self.runtime, &est_dir);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    if let Some(ref proj) = projection {
                        if let Some(req_in) = proj.last_request_input_tokens {
                            t.last_input_tokens = Some(req_in);
                        }
                        if let Some(turn_in) = proj
                            .last_turn_input_tokens
                            .or((tokens_in > 0).then_some(tokens_in))
                        {
                            t.last_turn_input_tokens = Some(turn_in);
                        }
                        if let Some(est) = proj.active_context_tokens_est {
                            t.active_context_tokens_est = Some(est);
                        }
                    } else if tokens_in > 0 {
                        // `tokens_in` from `qioqio-harness run` is cumulative across the turn;
                        // do not mislabel it as a single HTTP request when no lineage log exists.
                        t.last_turn_input_tokens = Some(tokens_in);
                    }
                    let thread_clone = t.clone();
                    let items_slice = self
                        .timelines
                        .get(&thread_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let _ = self.db.commit_thread_and_timeline(&thread_clone, items_slice);
                } else if let Some(items) = self.timelines.get(&thread_id) {
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if projection.is_some() {
                    self.reconcile_thread_projection_from_runtime(&thread_id);
                }
                self.refresh_db_stats();
            }
            LiveTurnEvent::TurnError {
                thread_id,
                turn_id,
                message,
            } => {
                self.active_live_turn = None;
                let mut timing = self.active_turn_timings.remove(&turn_id);
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            work_log_collapsed,
                            segments,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(ref mut tm) = timing {
                                if *duration_ms == 0 {
                                    *duration_ms = tm.elapsed_ms();
                                }
                                let think_ms = tm.finish_thinking_ms();
                                collapse_active_thinking(thinking, segments, Some(think_ms));
                            }
                            finalize_turn_segments(thinking, work_log, work_log_collapsed, segments);
                            break;
                        }
                    }
                    let (error_kind, title, enriched_detail) =
                        classify_live_turn_error(&message);
                    items.push(TimelineItem::ErrorBanner {
                        id: format!("live-err-{}", &Uuid::new_v4().to_string()[..6]),
                        error_kind,
                        title: title.into(),
                        detail: enriched_detail,
                        recoverable: true,
                        dismissed: false,
                    });
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Failed;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Error;
                    let _ = self.db.upsert_thread(t);
                }
                self.push_toast(ToastLevel::Error, "Live Harness Turn Failed", Some(message));
                self.refresh_db_stats();
            }
            LiveTurnEvent::PlanUpdated {
                thread_id,
                tasks,
                milestones,
                ..
            } => {
                self.apply_runtime_plan_update(&thread_id, tasks, milestones);
            }
            LiveTurnEvent::ScheduleUpdated { .. } => {}
        }
    }

    /// Removes `msg_id` from the active thread's queue and returns it so the caller can restore
    /// its text & attachments back into the composer or dispatch it immediately.
    pub fn take_queued_message(&mut self, msg_id: &str) -> Option<QueuedMessage> {
        let tid = self.active_thread_id.clone()?;
        let list = self.queued_messages.get_mut(&tid)?;
        let pos = list.iter().position(|m| m.id == msg_id)?;
        let item = list.remove(pos);
        if list.is_empty() {
            self.queued_messages.remove(&tid);
        }
        Some(item)
    }

    /// Restores queued attachment chips back into `composer_chips` without creating duplicates.
    pub fn restore_queued_chips(&mut self, chips: Vec<ContextChip>) {
        for chip in chips {
            let exists = self
                .composer_chips
                .iter()
                .any(|c| c.kind == chip.kind && c.label == chip.label && c.detail == chip.detail);
            if !exists {
                self.composer_chips.push(chip);
            }
        }
    }

    pub fn remove_queued_message(&mut self, msg_id: &str) {
        let _ = self.take_queued_message(msg_id);
    }

    /// Pops the next queued follow-up item for `thread_id` once both compaction and active turn
    /// work are idle.
    pub fn pop_next_queued_item(&mut self, thread_id: &str) -> Option<QueuedMessage> {
        if self.compaction_in_flight.as_deref() == Some(thread_id) {
            return None;
        }
        if self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| t.status.is_active_work())
        {
            return None;
        }
        let list = self.queued_messages.get_mut(thread_id)?;
        if list.is_empty() {
            return None;
        }
        let next = list.remove(0);
        if list.is_empty() {
            self.queued_messages.remove(thread_id);
        }
        Some(next)
    }

    /// Pops the next queued follow-up message for `thread_id` once both compaction and active turn
    /// work are idle, restoring any captured attachment chips into `composer_chips` for dispatch.
    pub fn pop_next_queued_message(&mut self, thread_id: &str) -> Option<String> {
        let next = self.pop_next_queued_item(thread_id)?;
        self.restore_queued_chips(next.chips);
        Some(next.text)
    }

    /// Idempotently inserts or updates a `TimelineItem::ContextCompaction` card keyed by full
    /// `checkpoint_event_id`. Returns `true` when a new card was inserted, `false` when updated
    /// in place (preventing duplicates across Daemon replays, retries, and reconciliations).
    fn upsert_compaction_card_in_slice(items: &mut Vec<TimelineItem>, card: TimelineItem) -> bool {
        let TimelineItem::ContextCompaction {
            id: new_id,
            checkpoint_event_id: new_ckpt,
            summary: new_summary,
            before_messages: new_before_msgs,
            after_messages: new_after_msgs,
            before_estimated_tokens: new_before_toks,
            after_estimated_tokens: new_after_toks,
            timestamp: new_ts,
            expanded: new_expanded,
        } = card
        else {
            items.push(card);
            return true;
        };

        for item in items.iter_mut() {
            if let TimelineItem::ContextCompaction {
                id,
                checkpoint_event_id,
                summary,
                before_messages,
                after_messages,
                before_estimated_tokens,
                after_estimated_tokens,
                ..
            } = item
                && *checkpoint_event_id == new_ckpt
            {
                *id = new_id;
                if summary.trim().is_empty() && !new_summary.trim().is_empty() {
                    *summary = new_summary;
                }
                if *before_messages == 0 && new_before_msgs > 0 {
                    *before_messages = new_before_msgs;
                }
                if *after_messages == 0 && new_after_msgs > 0 {
                    *after_messages = new_after_msgs;
                }
                if before_estimated_tokens.is_none() && new_before_toks.is_some() {
                    *before_estimated_tokens = new_before_toks;
                }
                if after_estimated_tokens.is_none() && new_after_toks.is_some() {
                    *after_estimated_tokens = new_after_toks;
                }
                return false;
            }
        }

        items.push(TimelineItem::ContextCompaction {
            id: new_id,
            checkpoint_event_id: new_ckpt,
            summary: new_summary,
            before_messages: new_before_msgs,
            after_messages: new_after_msgs,
            before_estimated_tokens: new_before_toks,
            after_estimated_tokens: new_after_toks,
            timestamp: new_ts,
            expanded: new_expanded,
        });
        true
    }

    /// Reconciles Desktop's SQLite projection for `thread_id` against the authoritative active
    /// lineage in `<session_dir>/events.jsonl` (read-only).
    ///
    /// - Backfills committed `CompactionCheckpoint` cards missed due to prior DB write errors or
    ///   external CLI/daemon compaction.
    /// - Drops off-branch `ContextCompaction` cards if `.head` was rolled back before them.
    /// - NEVER modifies or removes original `UserMessage` / `AssistantTurn` / attachment /
    ///   checkpoint records.
    pub fn reconcile_thread_projection_from_runtime(&mut self, thread_id: &str) -> bool {
        let session_dir = self.thread_session_dir(thread_id);
        self.reconcile_thread_projection_from_session_dir(thread_id, &session_dir)
    }

    pub fn reconcile_thread_projection_from_session_dir(
        &mut self,
        thread_id: &str,
        session_dir: &std::path::Path,
    ) -> bool {
        let Some(proj) = read_session_lineage_projection(&self.runtime, session_dir) else {
            return false;
        };
        let Some(prev_thread) = self.threads.iter().find(|t| t.id == thread_id).cloned() else {
            return false;
        };
        let prev_timeline = self.timelines.get(thread_id).cloned().unwrap_or_default();

        let active_ckpt_ids: std::collections::HashSet<&str> = proj
            .compactions
            .iter()
            .map(|c| c.checkpoint_event_id.as_str())
            .collect();

        let mut next_timeline = Vec::with_capacity(prev_timeline.len() + proj.compactions.len());
        let mut seen_ckpts: std::collections::HashSet<String> = std::collections::HashSet::new();
        for item in &prev_timeline {
            if let TimelineItem::ContextCompaction {
                checkpoint_event_id,
                ..
            } = item
            {
                if !active_ckpt_ids.contains(checkpoint_event_id.as_str()) {
                    continue;
                }
                if !seen_ckpts.insert(checkpoint_event_id.clone()) {
                    continue;
                }
            }
            next_timeline.push(item.clone());
        }

        for rec in &proj.compactions {
            let card = TimelineItem::ContextCompaction {
                id: format!("compact-{}", rec.checkpoint_event_id),
                checkpoint_event_id: rec.checkpoint_event_id.clone(),
                summary: rec.summary.clone(),
                before_messages: rec.before_messages,
                after_messages: rec.after_messages,
                before_estimated_tokens: rec.before_estimated_tokens,
                after_estimated_tokens: rec.after_estimated_tokens,
                timestamp: rec.timestamp.clone(),
                expanded: false,
            };
            Self::upsert_compaction_card_in_slice(&mut next_timeline, card);
        }

        let mut next_thread = prev_thread.clone();
        if let Some(est) = proj.active_context_tokens_est {
            next_thread.active_context_tokens_est = Some(est);
        }
        if let Some(req_in) = proj.last_request_input_tokens {
            next_thread.last_input_tokens = Some(req_in);
        }
        if let Some(turn_in) = proj.last_turn_input_tokens {
            next_thread.last_turn_input_tokens = Some(turn_in);
        }
        if let Some(ref pending_req) = next_thread.pending_compaction_request_id
            && proj
                .compactions
                .iter()
                .any(|c| c.request_id.as_deref() == Some(pending_req.as_str()))
        {
            next_thread.pending_compaction_request_id = None;
        }

        let timeline_changed = next_timeline != prev_timeline;
        let thread_changed = next_thread != prev_thread;
        if !timeline_changed && !thread_changed {
            self.unpersisted_compaction_projections.remove(thread_id);
            return false;
        }

        if let Err(err) = self.db.commit_thread_and_timeline(&next_thread, &next_timeline) {
            tracing::warn!(
                thread_id,
                error = %err,
                "failed committing runtime projection reconciliation to sqlite"
            );
            return false;
        }
        self.unpersisted_compaction_projections.remove(thread_id);
        self.timelines.insert(thread_id.to_owned(), next_timeline);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            *t = next_thread;
        }
        self.refresh_db_stats();
        true
    }

    /// Recomputes known catalog context window limits for persisted threads whose limit was
    /// cleared during legacy schema migration (leaving unknown models at `0` / `Unknown`).
    pub fn refresh_persisted_thread_context_limits(&mut self) {
        let updates: Vec<(usize, u64)> = self
            .threads
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| {
                if t.context_limit_tokens == 0 {
                    let known = self.known_model_context_limit(&t.model_id);
                    (known > 0).then_some((idx, known))
                } else {
                    None
                }
            })
            .collect();
        for (idx, lim) in updates {
            if let Some(t) = self.threads.get_mut(idx) {
                t.context_limit_tokens = lim;
                let clone = t.clone();
                let _ = self.db.upsert_thread(&clone);
            }
        }
    }

    pub fn reconcile_all_persisted_threads_from_runtime(&mut self) {
        let tids: Vec<String> = self.threads.iter().map(|t| t.id.clone()).collect();
        for tid in tids {
            self.reconcile_thread_projection_from_runtime(&tid);
        }
    }

    pub(crate) fn apply_compaction_outcome(
        &mut self,
        tid: &str,
        res: Result<HarnessCompactOutcome, CompactionInvokeError>,
    ) {
        self.compaction_in_flight = None;
        let locale = self.active_locale();
        match res {
            Ok(out) if out.compacted => {
                let ckpt_id = out
                    .checkpoint_event_id
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let summary = out.summary.unwrap_or_else(|| {
                    format!(
                        "Compacted active context from {} to {} messages.",
                        out.before_messages, out.after_messages
                    )
                });
                let card = TimelineItem::ContextCompaction {
                    id: format!("compact-{ckpt_id}"),
                    checkpoint_event_id: ckpt_id,
                    summary,
                    before_messages: out.before_messages,
                    after_messages: out.after_messages,
                    before_estimated_tokens: Some(out.before_estimated_tokens),
                    after_estimated_tokens: Some(out.after_estimated_tokens),
                    timestamp: local_hhmm_now(),
                    expanded: false,
                };
                let prev_thread = self.threads.iter().find(|t| t.id == tid).cloned();
                let prev_timeline = self.timelines.get(tid).cloned();
                let items = self.timelines.entry(tid.to_owned()).or_default();
                let inserted_new = Self::upsert_compaction_card_in_slice(items, card);
                let persist_res = if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
                    t.active_context_tokens_est = Some(out.after_estimated_tokens);
                    t.pending_compaction_request_id = None;
                    t.updated_at = "just now".to_string();
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let clone = t.clone();
                    let items_slice = self.timelines.get(tid).map(Vec::as_slice).unwrap_or(&[]);
                    self.db.commit_thread_and_timeline(&clone, items_slice)
                } else if let Some(items) = self.timelines.get(tid) {
                    self.db.replace_thread_timeline(tid, items)
                } else {
                    Ok(())
                };
                if let Err(err) = persist_res {
                    match prev_timeline {
                        Some(prev) => {
                            self.timelines.insert(tid.to_owned(), prev);
                        }
                        None => {
                            self.timelines.remove(tid);
                        }
                    }
                    if let (Some(prev), Some(t)) =
                        (prev_thread, self.threads.iter_mut().find(|t| t.id == tid))
                    {
                        *t = prev;
                    }
                    self.push_toast(
                        ToastLevel::Error,
                        tr(
                            locale,
                            "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                            "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                        ),
                        Some(err.to_string()),
                    );
                } else {
                    self.unpersisted_compaction_projections.remove(tid);
                    if inserted_new {
                        self.push_toast(
                            ToastLevel::Success,
                            match locale {
                                Locale::EnUs => format!(
                                    "Context compacted: {} → {} msgs (est. {:.1}k → {:.1}k tok)",
                                    out.before_messages,
                                    out.after_messages,
                                    out.before_estimated_tokens as f64 / 1000.0,
                                    out.after_estimated_tokens as f64 / 1000.0
                                ),
                                Locale::ZhCn => format!(
                                    "上下文已压缩：{} → {} 条消息（约 {:.1}k → {:.1}k tok）",
                                    out.before_messages,
                                    out.after_messages,
                                    out.before_estimated_tokens as f64 / 1000.0,
                                    out.after_estimated_tokens as f64 / 1000.0
                                ),
                            },
                            None,
                        );
                    }
                    self.refresh_db_stats();
                }
            }
            Ok(out) => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.pending_compaction_request_id.is_some()
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.db.upsert_thread(&clone);
                }
                self.push_toast(
                    ToastLevel::Warning,
                    out.reason.unwrap_or_else(|| {
                        tr(locale, "Nothing to compact.", "当前无可压缩的上下文。")
                            .to_owned()
                    }),
                    None,
                );
            }
            Err(CompactionInvokeError::DefinitiveRejection(err)) => {
                let pending_req = self
                    .threads
                    .iter()
                    .find(|t| t.id == tid)
                    .and_then(|t| t.pending_compaction_request_id.clone());
                let session_dir = self.thread_session_dir(tid);
                if let Some(ref req) = pending_req
                    && let Some(proj) =
                        read_session_lineage_projection(&self.runtime, &session_dir)
                    && proj
                        .compactions
                        .iter()
                        .any(|c| c.request_id.as_deref() == Some(req.as_str()))
                {
                    self.reconcile_thread_projection_from_session_dir(tid, &session_dir);
                    self.push_toast(
                        ToastLevel::Info,
                        tr(
                            locale,
                            "Recovered committed compaction from runtime log",
                            "已从运行时日志同步此前提交的上下文压缩",
                        ),
                        None,
                    );
                    return;
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.pending_compaction_request_id.is_some()
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.db.upsert_thread(&clone);
                }
                self.push_toast(
                    ToastLevel::Error,
                    tr(locale, "Context compaction failed", "上下文压缩失败"),
                    Some(err),
                );
            }
            Err(CompactionInvokeError::UnknownOutcome(err)) => {
                // Outcome could not be confirmed (e.g. lost stdout, signal kill, channel drop);
                // retain `pending_compaction_request_id` so retry/reopen reconciles idempotently.
                self.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Context compaction outcome unconfirmed; retry /compact to reconcile safely",
                        "上下文压缩结果未确认，重试 /compact 将复用请求 ID 安全对账",
                    ),
                    Some(err),
                );
            }
        }
    }
}

impl AppState {
    /// Routes context compaction cleanly through the authoritative session owner:
    /// - Attached daemon session -> `ClientFrame::Compact`
    /// - Local Native runtime session -> `qioqio-harness compact --session-dir ... --json`
    ///
    /// Never deletes or alters original `UserMessage` / `AssistantTurn` / attachment / checkpoint
    /// records; appends an independent `TimelineItem::ContextCompaction` only after runtime and
    /// SQLite persistence succeed.
    pub fn request_context_compaction(
        &mut self,
        target_tokens: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let locale = self.store.active_locale();
        let cap = self.store.active_compaction_capability();
        if cap.support != CompactionSupport::Supported || !cap.can_run_now {
            let msg = cap.blocked_reason.unwrap_or(cap.reason);
            self.store.push_toast(ToastLevel::Warning, msg, None);
            cx.notify();
            return;
        }

        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let existing_pending = self
            .store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .and_then(|t| t.pending_compaction_request_id.clone());

        if let Some(bridge) = self.store.active_harness_bridge.clone() {
            let request_id = existing_pending
                .clone()
                .unwrap_or_else(|| format!("compact-req-{}", Uuid::new_v4()));
            if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
                t.pending_compaction_request_id = Some(request_id.clone());
                let clone = t.clone();
                let _ = self.store.db.upsert_thread(&clone);
            }
            self.store.compaction_in_flight = Some(tid.clone());
            if let Err(err) = bridge.compact(target_tokens, Some(request_id)) {
                self.store.compaction_in_flight = None;
                if existing_pending.is_none()
                    && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
                {
                    t.pending_compaction_request_id = None;
                    let clone = t.clone();
                    let _ = self.store.db.upsert_thread(&clone);
                }
                self.store.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Failed sending compact request",
                        "发送上下文压缩指令失败",
                    ),
                    Some(err.to_string()),
                );
            }
            cx.notify();
            return;
        }

        let Some(session_dir) = self.store.active_thread_session_dir() else {
            return;
        };
        if let Some(ref pending_req) = existing_pending
            && let Some(proj) =
                read_session_lineage_projection(&self.store.runtime, &session_dir)
            && proj
                .compactions
                .iter()
                .any(|c| c.request_id.as_deref() == Some(pending_req.as_str()))
        {
            self.store
                .reconcile_thread_projection_from_session_dir(&tid, &session_dir);
            let cleared = self
                .store
                .threads
                .iter()
                .find(|t| t.id == tid)
                .is_some_and(|t| t.pending_compaction_request_id.is_none());
            if cleared {
                self.store.push_toast(
                    ToastLevel::Success,
                    tr(
                        locale,
                        "Synced previously committed compaction without duplicating checkpoint",
                        "已同步此前提交的上下文压缩，未重复追加检查点",
                    ),
                    None,
                );
            } else {
                self.store.push_toast(
                    ToastLevel::Error,
                    tr(
                        locale,
                        "Runtime compaction committed, but saving Desktop view failed; reopen or retry to resync",
                        "运行时压缩已提交，但保存桌面视图失败；重开会话或重试后将自动同步",
                    ),
                    None,
                );
            }
            cx.notify();
            return;
        }

        let harness_bin = self
            .store
            .live_turn_env_overrides
            .iter()
            .rev()
            .find(|(k, _)| k == "QIOQIO_HARNESS_BIN")
            .map(|(_, v)| std::path::PathBuf::from(v.trim()))
            .filter(|p| p.is_file())
            .or_else(|| {
                self.store
                    .resolved_harness_bin_override
                    .clone()
                    .filter(|p| p.is_file())
            })
            .or_else(find_qioqio_harness_bin);
        let Some(harness_bin) = harness_bin else {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(
                    locale,
                    "`qioqio-harness` binary unavailable",
                    "未找到 `qioqio-harness` 可执行文件",
                ),
                None,
            );
            cx.notify();
            return;
        };
        let workdir = self.store.active_workdir().unwrap_or_else(|| {
            let scratch = DesktopConfig::desktop_home_dir().join("scratch");
            let _ = std::fs::create_dir_all(&scratch);
            scratch
        });

        let request_id =
            existing_pending.unwrap_or_else(|| format!("compact-req-{}", Uuid::new_v4()));
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid) {
            t.pending_compaction_request_id = Some(request_id.clone());
            let clone = t.clone();
            let _ = self.store.db.upsert_thread(&clone);
        }

        let extra_env = self.store.live_turn_env_overrides.clone();
        self.store.compaction_in_flight = Some(tid.clone());
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(run_harness_compact_blocking(
                &harness_bin,
                &session_dir,
                &workdir,
                target_tokens,
                Some(request_id.as_str()),
                &extra_env,
            ));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let res = match rx.await {
                Ok(outcome) => outcome,
                Err(_) => Err(CompactionInvokeError::UnknownOutcome(
                    "compaction worker dropped before reporting result".to_owned(),
                )),
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.apply_compaction_outcome(&tid, res);
                if this.store.active_thread_id.as_deref() == Some(tid.as_str())
                    && let Some(next_prompt) = this.store.pop_next_queued_message(&tid)
                {
                    this.submit_prompt_and_stream(next_prompt, cx);
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Classifies a live harness / ACP turn error into a truthful `ErrorKind`, title, and
/// actionable detail string instead of labeling arbitrary runtime failures as sandbox timeouts.
pub(crate) fn classify_live_turn_error(message: &str) -> (ErrorKind, &'static str, String) {
    let lower = message.to_ascii_lowercase();
    let is_auth_err = lower.contains("401")
        || lower.contains("api key")
        || lower.contains("auth")
        || lower.contains("unauthorized")
        || lower.contains("forbidden");
    let cli_provider_hint = lower.contains("'codex-cli'")
        || lower.contains("'claude-code'")
        || lower.contains("'antigravity'");

    let (kind, title) = if is_auth_err {
        (ErrorKind::AuthExpired, "Provider API Key Required")
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
    {
        (ErrorKind::RateLimit429, "Rate Limit Reached")
    } else if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("token limit")
    {
        (ErrorKind::ContextOverflow, "Context Limit Exceeded")
    } else if lower.contains("sandbox")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        (ErrorKind::SandboxTimeout, "Execution Timed Out")
    } else {
        (ErrorKind::ExecutionFailed, "Live Harness Execution Failed")
    };

    let mut detail = if is_auth_err && cli_provider_hint {
        format!(
            "{message}\n\nTip: To run local Codex / Claude Code / Antigravity without an API key, switch the Agent selector (bottom-right) to that ACP agent — or configure an API key under Resources → Providers."
        )
    } else {
        message.to_owned()
    };

    if lower.contains("err_unknown_builtin_module") {
        detail.push_str(
            "\n\nTip: A legacy `node` binary on PATH (for example `~/.local/bin/node` < v22) shadowed your newer Node/nvm runtime. Run `which -a node`, remove or upgrade the stale binary, and retry.",
        );
    }

    (kind, title, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_live_turn_error_distinguishes_acp_failure_from_sandbox_timeout() {
        let msg = "error: invalid state: ACP prompt failed: Internal error (stderr: Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite | zcode exited code=1)";
        let (kind, title, detail) = classify_live_turn_error(msg);
        assert_eq!(kind, ErrorKind::ExecutionFailed);
        assert_eq!(title, "Live Harness Execution Failed");
        assert!(detail.contains("which -a node"), "detail={detail}");
    }

    #[test]
    fn classify_live_turn_error_maps_timeout_rate_limit_and_auth() {
        assert_eq!(
            classify_live_turn_error("sandbox command timed out after 30s").0,
            ErrorKind::SandboxTimeout
        );
        assert_eq!(
            classify_live_turn_error("HTTP 429 too many requests").0,
            ErrorKind::RateLimit429
        );
        assert_eq!(
            classify_live_turn_error("HTTP 401 unauthorized api key").0,
            ErrorKind::AuthExpired
        );
    }
}
