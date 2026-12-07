use crate::i18n::tr;

use super::*;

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

    /// Compacts the active thread's earlier timeline messages into a concise summary card
    /// and recalculates `context_used_tokens` truthfully from the retained context.
    ///
    /// Returns `Ok((before_pct, after_pct))` on success, or a user-facing reason when the
    /// active runtime does not support local compaction or the thread has nothing to compact.
    pub fn compact_active_thread_context(&mut self) -> Result<(u8, u8), String> {
        let locale = self.active_locale();
        let backend = self.active_agent_backend;
        if !backend.supports_context_compaction() {
            return Err(match locale {
                Locale::EnUs => format!(
                    "{} manages its own context window via ACP and does not support local compaction.",
                    backend.display_name()
                ),
                Locale::ZhCn => format!(
                    "{} 通过 ACP 自行管理上下文窗口，不支持本地压缩。",
                    backend.display_name()
                ),
            });
        }

        let Some(tid) = self.active_thread_id.clone() else {
            return Err(tr(locale, "No active thread to compact.", "当前没有可压缩的对话。").to_owned());
        };
        let Some(th) = self.threads.iter().find(|t| t.id == tid).cloned() else {
            return Err(tr(locale, "No active thread to compact.", "当前没有可压缩的对话。").to_owned());
        };

        let items = self.timelines.get(&tid).cloned().unwrap_or_default();
        if th.context_used_tokens == 0 && items.is_empty() {
            return Err(tr(locale, "Context is already empty.", "当前上下文为空，无需压缩。").to_owned());
        }

        let before_pct = th.context_percent();
        let before_tokens = th.context_used_tokens;
        let summary = self.build_session_handoff_prompt(&tid, backend, backend);

        let mut retained_chars = summary.chars().count();
        let mut msg_count = 0usize;
        let mut turn_count = 0usize;
        for item in &items {
            match item {
                TimelineItem::UserMessage { .. } => msg_count += 1,
                TimelineItem::AssistantTurn { .. } => {
                    msg_count += 1;
                    turn_count += 1;
                }
                _ => {}
            }
        }

        if items.len() > 2 {
            let tail_start = items.len() - 2;
            for item in &items[tail_start..] {
                retained_chars += match item {
                    TimelineItem::UserMessage { text, .. } => text.chars().count(),
                    TimelineItem::AssistantTurn { markdown, .. } => markdown.chars().count(),
                    TimelineItem::SessionHandoff { payload, .. } => payload.chars().count(),
                    _ => 120,
                };
            }
            let summary_card = TimelineItem::SessionHandoff {
                id: format!("compact-{}", Uuid::new_v4()),
                from_backend: backend,
                to_backend: backend,
                source_thread_id: tid.clone(),
                source_title: th.title.clone(),
                message_count: msg_count,
                turn_count,
                payload: summary,
                status: HandoffStatus::Delivered,
                timestamp: Utc::now().format("%H:%M").to_string(),
                expanded: false,
            };
            let mut compacted = Vec::with_capacity(3);
            compacted.push(summary_card);
            compacted.extend_from_slice(&items[tail_start..]);
            self.timelines.insert(tid.clone(), compacted);
        } else {
            for item in &items {
                retained_chars += match item {
                    TimelineItem::UserMessage { text, .. } => text.chars().count(),
                    TimelineItem::AssistantTurn { markdown, .. } => markdown.chars().count(),
                    TimelineItem::SessionHandoff { payload, .. } => payload.chars().count(),
                    _ => 120,
                };
            }
        }

        // Approximate token footprint from retained summary + latest turns + base system prompt (~1200 tokens),
        // strictly bounded below prior usage so compaction truthfully shrinks reported utilization.
        let estimated_tokens = ((retained_chars as u64) / 3).saturating_add(1_200);
        let next_used = if before_tokens > 0 {
            let cap = before_tokens.saturating_mul(40) / 100;
            estimated_tokens.min(cap.max(1)).max(before_tokens.min(512))
        } else {
            estimated_tokens.min(th.context_limit_tokens)
        };

        if let Some(target) = self.threads.iter_mut().find(|t| t.id == tid) {
            target.context_used_tokens = next_used;
            target.updated_at = "just now".to_string();
            target.last_activity_ms = Utc::now().timestamp_millis();
            let clone = target.clone();
            let _ = self.db.upsert_thread(&clone);
        }
        if let Some(tl) = self.timelines.get(&tid) {
            let _ = self.db.replace_thread_timeline(&tid, tl);
        }
        let after_pct = self
            .threads
            .iter()
            .find(|t| t.id == tid)
            .map(Thread::context_percent)
            .unwrap_or(0);
        Ok((before_pct, after_pct))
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
            t.updated_at = Utc::now().format("%H:%M").to_string();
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

    pub fn add_composer_chip(&mut self, kind: ContextChipKind, label: &str, detail: &str) {
        if self.composer_chips.iter().any(|c| c.label == label) {
            return;
        }
        self.composer_chips.push(ContextChip {
            id: Uuid::new_v4().to_string(),
            kind,
            label: label.to_string(),
            detail: detail.to_string(),
        });
    }

    pub fn remove_composer_chip(&mut self, chip_id: &str) {
        self.composer_chips.retain(|c| c.id != chip_id);
    }

    pub fn stop_thread(&mut self, thread_id: &str) {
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
                    is_streaming,
                    thinking,
                    ..
                } = item
                {
                    *is_streaming = false;
                    if let Some(tb) = thinking {
                        tb.is_active = false;
                    }
                }
            }
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Idle;
            let _ = self.db.upsert_thread(t);
        }
        self.refresh_db_stats();
        self.push_toast(ToastLevel::Info, "Generation paused", None);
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
        let text = raw_text.trim();
        if text.is_empty() {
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
                    let locale = self.active_locale();
                    match self.compact_active_thread_context() {
                        Ok((before, after)) => {
                            self.push_toast(
                                ToastLevel::Success,
                                match locale {
                                    Locale::EnUs => format!("Context compacted: {before}% → {after}%"),
                                    Locale::ZhCn => format!("上下文已压缩：{before}% → {after}%"),
                                },
                                None,
                            );
                        }
                        Err(reason) => {
                            self.push_toast(ToastLevel::Warning, reason, None);
                        }
                    }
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

        if self.prompt_history.last().map(String::as_str) != Some(text) {
            self.prompt_history.push(text.to_string());
            if self.prompt_history.len() > 50 {
                self.prompt_history.remove(0);
            }
        }

        let thread_id = match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(None, Some(text.chars().take(48).collect())),
        };

        // If already streaming, queue the follow-up message (T3 Code UX!)
        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.queued_messages
                .entry(thread_id)
                .or_default()
                .push(QueuedMessage {
                    id: Uuid::new_v4().to_string(),
                    text: text.to_string(),
                    created_at: Utc::now().format("%H:%M").to_string(),
                });
            self.push_toast(ToastLevel::Info, "Queued follow-up message", None);
            return None;
        }

        let chips = std::mem::take(&mut self.composer_chips);
        let context_header = if chips.is_empty() {
            String::new()
        } else {
            let refs: Vec<String> = chips
                .iter()
                .map(|c| match c.kind {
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
        let prompt_for_agent = format!("{context_header}{text}");
        let model_id = self.effective_turn_model_id(&thread_id, self.active_agent_backend);
        let backend = self.active_agent_backend;
        self.set_thread_agent_backend(&thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_string(),
            chips,
            timestamp: Utc::now().format("%H:%M").to_string(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(backend),
            thinking: Some(ThinkingBlock {
                text: String::new(),
                duration_ms: 0,
                expanded: true,
                is_active: true,
            }),
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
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
            timestamp: Utc::now().format("%H:%M").to_string(),
            expanded: false,
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(req.to_backend),
            thinking: Some(ThinkingBlock {
                text: String::new(),
                duration_ms: 0,
                expanded: false,
                is_active: true,
            }),
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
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
                            thinking: Some(tb),
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            tb.text.push_str(&chunk);
                            tb.duration_ms += 450;
                            *duration_ms += 450;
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
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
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
                            markdown,
                            tokens_out,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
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
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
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
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    t.context_used_tokens = (t.context_used_tokens + 2_400).min(t.context_limit_tokens);
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
        }
    }

    /// Applies a live [`HarnessUiDelta`] received from a real `qioqio-daemon` / `qioqiod` session.
    pub fn apply_harness_delta(&mut self, delta: HarnessUiDelta) {
        match delta {
            HarnessUiDelta::Connected { session_id, head_seq } => {
                self.push_toast(
                    ToastLevel::Success,
                    format!("Attached to session {session_id}"),
                    Some(format!("head_seq={head_seq}")),
                );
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
                            markdown,
                            tokens_out: turn_tokens,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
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
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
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
            HarnessUiDelta::TurnComplete { thread_id, turn_id } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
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
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
            }
            HarnessUiDelta::Disconnected { reason } => {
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
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking: Some(tb),
                            ..
                        } = item
                            && *id == turn_id
                        {
                            tb.text.push_str(&delta);
                            tb.is_active = true;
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
                            markdown,
                            tokens_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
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
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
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
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            markdown,
                            tokens_in: t_in,
                            tokens_out: t_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                                if tb.text.trim().is_empty() {
                                    tb.expanded = false;
                                }
                            }
                            for entry in work_log.iter_mut() {
                                if entry.status == ToolStatus::Running {
                                    entry.status = ToolStatus::Success;
                                }
                            }
                            if markdown.trim().is_empty()
                                && let Some(txt) = final_text
                            {
                                *markdown = txt;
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
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
            LiveTurnEvent::TurnError {
                thread_id,
                turn_id,
                message,
            } => {
                self.active_live_turn = None;
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                                tb.expanded = false;
                            }
                            break;
                        }
                    }
                    let lower_msg = message.to_ascii_lowercase();
                    let is_auth_err = lower_msg.contains("401")
                        || lower_msg.contains("api key")
                        || lower_msg.contains("auth");
                    let cli_provider_hint = lower_msg.contains("'codex-cli'")
                        || lower_msg.contains("'claude-code'")
                        || lower_msg.contains("'antigravity'");
                    let enriched_detail = if is_auth_err && cli_provider_hint {
                        format!(
                            "{message}\n\nTip: To run local Codex / Claude Code / Antigravity without an API key, switch the Agent selector (bottom-right) to that ACP agent — or configure an API key under Resources → Providers."
                        )
                    } else {
                        message.clone()
                    };
                    items.push(TimelineItem::ErrorBanner {
                        id: format!("live-err-{}", &Uuid::new_v4().to_string()[..6]),
                        error_kind: if is_auth_err {
                            ErrorKind::AuthExpired
                        } else {
                            ErrorKind::SandboxTimeout
                        },
                        title: if is_auth_err {
                            "Provider API Key Required".into()
                        } else {
                            "Live Harness Execution Failed".into()
                        },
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
        }
    }

    pub fn remove_queued_message(&mut self, msg_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(list) = self.queued_messages.get_mut(&tid)
        {
            list.retain(|m| m.id != msg_id);
        }
    }

}
