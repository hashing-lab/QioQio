//! Codex-style Next-Turn Ghost Suggestion engine for the Desktop Composer.
//!
//! After a turn completes cleanly (no active stream, no queued follow-ups, no pending
//! Approval/AskUser/ProposedPlan/Error action), asynchronously generates one concise,
//! directly-actionable first-person next prompt via the connected Gateway/provider API
//! (with strict generation/anchor staleness guards and concrete heuristic fallback).

use std::time::Duration;

use super::*;

const SUGGESTION_TIMEOUT_SECS: u64 = 8;
const SUGGESTION_MAX_CHARS: usize = 220;

/// Per-thread cached ghost suggestion displayed in an empty Composer (`Tab` to accept).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerNextSuggestion {
    /// Tail timeline item ID that this suggestion was generated for.
    pub anchor_item_id: String,
    /// Actionable first-person prompt text inserted when the user presses `Tab`.
    pub text: String,
    /// Set when the user explicitly dismisses (`Esc`) so the same turn is not re-suggested.
    pub dismissed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AuxLlmProtocol {
    AnthropicMessages,
    OpenAiChatCompletions,
}

#[derive(Clone, Debug)]
pub(super) struct AuxLlmEndpoint {
    pub url: String,
    pub protocol: AuxLlmProtocol,
    pub api_key: Option<String>,
    pub model: String,
}

struct SuggestionContext {
    thread_id: ThreadId,
    anchor_item_id: String,
    prefer_zh: bool,
    user_payload: String,
    heuristic_fallback: Option<String>,
    endpoint: Option<AuxLlmEndpoint>,
}

impl DesktopStore {
    /// Returns the currently visible ghost suggestion text for the active thread, if eligible.
    #[must_use]
    pub fn active_composer_next_suggestion(&self) -> Option<&str> {
        if !self.config.auto_next_step_suggestion {
            return None;
        }
        let tid = self.active_thread_id.as_deref()?;
        let thread = self.threads.iter().find(|t| t.id == tid)?;
        if thread.archived || thread.status.is_active_work() {
            return None;
        }
        if !self.active_queued().is_empty() {
            return None;
        }
        let timeline = self.timelines.get(tid)?;
        let anchor_id = eligible_suggestion_anchor_id(timeline)?;
        let entry = self.composer_next_suggestions.get(tid)?;
        if entry.dismissed || entry.anchor_item_id != anchor_id || entry.text.trim().is_empty() {
            return None;
        }
        Some(entry.text.as_str())
    }

    /// Accepts the active thread's visible ghost suggestion, returning the text to insert into the Composer.
    pub fn accept_active_composer_suggestion(&mut self) -> Option<String> {
        let text = self.active_composer_next_suggestion()?.to_owned();
        if let Some(tid) = self.active_thread_id.as_deref()
            && let Some(entry) = self.composer_next_suggestions.get_mut(tid)
        {
            entry.dismissed = true;
        }
        Some(text)
    }

    /// Explicitly dismisses (`Esc`) the active thread's ghost suggestion for the current turn.
    pub fn dismiss_active_composer_suggestion(&mut self) -> bool {
        let Some(tid) = self.active_thread_id.as_deref() else {
            return false;
        };
        let Some(entry) = self.composer_next_suggestions.get_mut(tid) else {
            return false;
        };
        if entry.dismissed {
            return false;
        }
        entry.dismissed = true;
        true
    }

    /// Invalidates cached & in-flight suggestions for `thread_id` (e.g. new prompt, stop, rollback, delete).
    pub fn invalidate_composer_suggestion(&mut self, thread_id: &str) {
        self.composer_next_suggestions.remove(thread_id);
        self.composer_suggestion_in_flight.remove(thread_id);
        self.composer_suggestion_generation =
            self.composer_suggestion_generation.wrapping_add(1);
    }

    /// Enables or disables automatic next-step Composer suggestions and persists the preference.
    pub fn set_auto_next_step_suggestion(&mut self, enabled: bool) {
        self.config.auto_next_step_suggestion = enabled;
        if !enabled {
            self.composer_next_suggestions.clear();
            self.composer_suggestion_in_flight.clear();
            self.composer_suggestion_generation =
                self.composer_suggestion_generation.wrapping_add(1);
        }
        self.save_config();
    }
}

impl AppState {
    /// Schedules background generation of a Codex-style next-step ghost suggestion after a turn finishes.
    pub fn schedule_next_step_suggestion(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let Some(ctx) = prepare_suggestion_context(&self.store, thread_id) else {
            return;
        };

        self.store.composer_suggestion_generation =
            self.store.composer_suggestion_generation.wrapping_add(1);
        let generation = self.store.composer_suggestion_generation;
        self.store
            .composer_suggestion_in_flight
            .insert(ctx.thread_id.clone(), generation);

        // Offline / dev-mock / unconfigured-provider fast path: apply concrete heuristic directly.
        let use_offline_heuristic = self.store.dev_mock_mode
            || DesktopConfig::dev_mock_enabled()
            || ctx.endpoint.is_none();
        if use_offline_heuristic {
            self.store
                .composer_suggestion_in_flight
                .remove(&ctx.thread_id);
            if let Some(text) = ctx.heuristic_fallback {
                self.store.composer_next_suggestions.insert(
                    ctx.thread_id,
                    ComposerNextSuggestion {
                        anchor_item_id: ctx.anchor_item_id,
                        text,
                        dismissed: false,
                    },
                );
                cx.notify();
            }
            return;
        }

        let endpoint = ctx.endpoint.expect("checked Some above");
        let prefer_zh = ctx.prefer_zh;
        let user_payload = ctx.user_payload;
        let heuristic_fallback = ctx.heuristic_fallback;
        let target_tid = ctx.thread_id;
        let target_anchor = ctx.anchor_item_id;
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let llm_text = request_next_step_via_llm(&endpoint, prefer_zh, &user_payload).await;
            let _ = tx.send(llm_text.or(heuristic_fallback));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(maybe_text) = rx.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                // Reject stale results if another turn, stop, disable, or newer request superseded us.
                let still_current = this
                    .store
                    .composer_suggestion_in_flight
                    .get(&target_tid)
                    .copied()
                    == Some(generation);
                if !still_current {
                    return;
                }
                this.store.composer_suggestion_in_flight.remove(&target_tid);
                if !this.store.config.auto_next_step_suggestion {
                    return;
                }
                let Some(text) = maybe_text.and_then(|raw| sanitize_suggestion_text(&raw)) else {
                    return;
                };
                let still_eligible = this
                    .store
                    .threads
                    .iter()
                    .find(|t| t.id == target_tid)
                    .is_some_and(|t| !t.archived && !t.status.is_active_work())
                    && this
                        .store
                        .queued_messages
                        .get(&target_tid)
                        .is_none_or(Vec::is_empty)
                    && this
                        .store
                        .timelines
                        .get(&target_tid)
                        .and_then(|tl| eligible_suggestion_anchor_id(tl))
                        .is_some_and(|id| id == target_anchor);
                if !still_eligible {
                    return;
                }
                this.store.composer_next_suggestions.insert(
                    target_tid,
                    ComposerNextSuggestion {
                        anchor_item_id: target_anchor,
                        text,
                        dismissed: false,
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }
}

/// Returns the tail completed `AssistantTurn` item ID when a timeline is eligible for a next-step
/// ghost suggestion (no blocking Approval/AskUser/Plan/Error card, no active stream).
fn eligible_suggestion_anchor_id(timeline: &[TimelineItem]) -> Option<&str> {
    if timeline.is_empty() || crate::ui::summary_panel::timeline_has_turn_action(timeline) {
        return None;
    }
    for item in timeline.iter().rev() {
        match item {
            TimelineItem::AssistantTurn {
                id,
                is_streaming: false,
                markdown,
                work_log,
                ..
            } => {
                if markdown.trim().is_empty() && work_log.is_empty() {
                    return None;
                }
                return Some(id.as_str());
            }
            TimelineItem::CheckpointMarker { .. } | TimelineItem::ContextCompaction { .. } => {
                continue;
            }
            _ => return None,
        }
    }
    None
}

fn prepare_suggestion_context(store: &DesktopStore, thread_id: &str) -> Option<SuggestionContext> {
    if !store.config.auto_next_step_suggestion {
        return None;
    }
    let thread = store.threads.iter().find(|t| t.id == thread_id)?;
    if thread.archived || thread.status.is_active_work() {
        return None;
    }
    if store
        .queued_messages
        .get(thread_id)
        .is_some_and(|q| !q.is_empty())
    {
        return None;
    }
    let timeline = store.timelines.get(thread_id)?;
    let anchor_item_id = eligible_suggestion_anchor_id(timeline)?.to_owned();
    if store
        .composer_next_suggestions
        .get(thread_id)
        .is_some_and(|existing| existing.anchor_item_id == anchor_item_id)
    {
        return None;
    }

    let last_user_text = timeline
        .iter()
        .rev()
        .find_map(|item| match item {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        })
        .unwrap_or("");
    let prefer_zh = if !last_user_text.is_empty() {
        contains_cjk(last_user_text)
    } else {
        store.active_locale() == crate::i18n::Locale::ZhCn
    };

    let (last_markdown, failed_steps, recent_tools) = timeline
        .iter()
        .rev()
        .find_map(|item| match item {
            TimelineItem::AssistantTurn {
                id,
                markdown,
                work_log,
                ..
            } if id == &anchor_item_id => {
                let failed: Vec<String> = work_log
                    .iter()
                    .filter(|w| w.status == ToolStatus::Failed)
                    .map(|w| {
                        if w.target.trim().is_empty() {
                            w.summary.clone()
                        } else {
                            format!("{} ({})", w.target, w.summary)
                        }
                    })
                    .take(3)
                    .collect();
                let tools: Vec<String> = work_log
                    .iter()
                    .rev()
                    .take(8)
                    .map(|w| format!("[{:?}] {} {}", w.status, w.title, w.target))
                    .collect();
                Some((markdown.as_str(), failed, tools))
            }
            _ => None,
        })
        .unwrap_or(("", Vec::new(), Vec::new()));

    let mut summary_next_steps: Vec<String> = Vec::new();
    if let Some(snap) = store.active_thread_summary()
        && store.active_thread_id.as_deref() == Some(thread_id)
    {
        summary_next_steps = snap
            .next_steps
            .into_iter()
            .filter(|s| !s.is_queued_message && !s.title.trim().is_empty())
            .map(|s| s.title)
            .take(4)
            .collect();
    }

    let changed_files: Vec<String> = store
        .diffs
        .get(thread_id)
        .map(|files| files.iter().map(|f| f.path.clone()).take(8).collect())
        .unwrap_or_default();

    let recent_users: Vec<String> = timeline
        .iter()
        .rev()
        .filter_map(|item| match item {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                Some(truncate_chars(text.trim(), 360))
            }
            _ => None,
        })
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    let user_payload = build_suggestion_user_payload(
        &recent_users,
        last_markdown,
        &recent_tools,
        &summary_next_steps,
        &changed_files,
    );
    let heuristic_fallback = derive_heuristic_next_step(
        &summary_next_steps,
        &failed_steps,
        last_markdown,
        prefer_zh,
    );
    let endpoint = resolve_suggestion_endpoint(store, thread);

    Some(SuggestionContext {
        thread_id: thread_id.to_owned(),
        anchor_item_id,
        prefer_zh,
        user_payload,
        heuristic_fallback,
        endpoint,
    })
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F | 0xFF00..=0xFFEF
        )
    })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}…")
}

fn head_and_tail_excerpt(text: &str, head_chars: usize, tail_chars: usize) -> String {
    let trimmed = text.trim();
    let total = trimmed.chars().count();
    if total <= head_chars + tail_chars + 16 {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(head_chars).collect();
    let tail: String = trimmed
        .chars()
        .skip(total.saturating_sub(tail_chars))
        .collect();
    format!("{head}\n…\n{tail}")
}

fn build_suggestion_user_payload(
    recent_users: &[String],
    last_assistant_md: &str,
    recent_tools: &[String],
    summary_next_steps: &[String],
    changed_files: &[String],
) -> String {
    let mut parts = Vec::new();
    if !recent_users.is_empty() {
        parts.push(format!("Recent user requests:\n{}", recent_users.join("\n---\n")));
    }
    if !last_assistant_md.trim().is_empty() {
        parts.push(format!(
            "Latest assistant reply:\n{}",
            head_and_tail_excerpt(last_assistant_md, 600, 1500)
        ));
    }
    if !recent_tools.is_empty() {
        parts.push(format!("Recent tool results:\n{}", recent_tools.join("\n")));
    }
    if !summary_next_steps.is_empty() {
        parts.push(format!(
            "Open tracked next steps:\n- {}",
            summary_next_steps.join("\n- ")
        ));
    }
    if !changed_files.is_empty() {
        parts.push(format!("Changed files: {}", changed_files.join(", ")));
    }
    parts.join("\n\n")
}

fn suggestion_system_prompt(prefer_zh: bool) -> &'static str {
    if prefer_zh {
        "你是代码助手输入框的「下一步提示预测器」。根据刚才完成的对话轮次，预测用户最可能紧接着发送的下一条具体指令。\n\
         严格规则：\n\
         1. 以用户第一人称口吻直接写出 1 条具体、可执行、按 Tab+Enter 就能发出的提示（1-2 句，不超过 160 字）。\n\
         2. 优先承接上轮明确提到的未完待办、遗漏的测试/边界修复、验证命令或收尾动作，带上具体文件名/模块名/约束。\n\
         3. 如果本轮任务已经彻底闭环且没有清晰、有价值的下一步，只输出 NONE，不要硬凑泛泛客套话。\n\
         4. 禁止引号包裹、禁止输出「下一步：」「建议：」等前缀、禁止 Markdown 列表或代码块。"
    } else {
        "You predict the single most likely follow-up prompt the user will send next in a coding assistant composer.\n\
         Strict rules:\n\
         1. Write ONE concrete, directly-sendable first-person prompt (1-2 sentences, <= 180 chars) that the user can accept with Tab and press Enter.\n\
         2. Prioritize explicit remaining TODOs, missing tests/edge cases, failing verification commands, or concrete follow-up constraints mentioned in the latest reply.\n\
         3. If the task is already completely finished with no obvious concrete next step, reply with exactly: NONE.\n\
         4. Output plain text only: no quotes, no prefixes like 'Next step:', no markdown lists or code fences."
    }
}

/// Concrete rule-based fallback used in offline/mock mode or when no LLM endpoint is reachable.
/// Strictly returns `None` when there is no concrete actionable signal (never emits generic filler).
pub(crate) fn derive_heuristic_next_step(
    summary_next_steps: &[String],
    failed_steps: &[String],
    last_assistant_md: &str,
    prefer_zh: bool,
) -> Option<String> {
    if let Some(first_fail) = failed_steps.first() {
        let target = truncate_chars(first_fail.trim(), 90);
        let prompt = if prefer_zh {
            format!("排查并修复刚才失败的步骤（{target}），然后重新运行验证确保通过。")
        } else {
            format!("Fix the failing step ({target}) and re-run verification until it passes.")
        };
        return sanitize_suggestion_text(&prompt);
    }

    if let Some(step) = summary_next_steps.first() {
        let clean_step = truncate_chars(step.trim(), 130);
        let prompt = if prefer_zh {
            format!("继续完成下一步：{clean_step}，完成后跑一遍相关测试验证。")
        } else {
            format!("Proceed with the next step: {clean_step}, then run relevant tests to verify.")
        };
        return sanitize_suggestion_text(&prompt);
    }

    if let Some(bullet) = extract_trailing_next_step_bullet(last_assistant_md) {
        let clean = truncate_chars(&bullet, 150);
        let prompt = if prefer_zh {
            format!("先处理这个遗留项：{clean}")
        } else {
            format!("Handle this remaining item next: {clean}")
        };
        return sanitize_suggestion_text(&prompt);
    }

    None
}

fn extract_trailing_next_step_bullet(markdown: &str) -> Option<String> {
    let lines: Vec<&str> = markdown.lines().collect();
    let start = lines.len().saturating_sub(28);
    let mut in_next_section = false;
    for line in &lines[start..] {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("next step")
            || lower.contains("remaining")
            || lower.contains("follow-up")
            || lower.contains("todo")
            || trimmed.contains("下一步")
            || trimmed.contains("后续")
            || trimmed.contains("待办")
            || trimmed.contains("遗留")
        {
            in_next_section = true;
            continue;
        }
        if !in_next_section {
            continue;
        }
        let candidate = trimmed
            .strip_prefix("- [ ] ")
            .or_else(|| trimmed.strip_prefix("- "))
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| {
                trimmed
                    .strip_prefix("1. ")
                    .or_else(|| trimmed.strip_prefix("1) "))
            });
        if let Some(body) = candidate {
            let plain = body.replace("**", "").trim().to_owned();
            if plain.chars().count() >= 6 {
                return Some(plain);
            }
        }
    }
    None
}

/// Normalizes and validates raw suggestion text; returns `None` for empty / `NONE` / boilerplate outputs.
pub(crate) fn sanitize_suggestion_text(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_owned();
    // Strip markdown code fences if a model wrapped its output.
    if s.starts_with("```") && s.ends_with("```") {
        s = s
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim()
            .to_owned();
    }
    // Collapse newlines & repeated whitespace into clean flowing text.
    let collapsed = s
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut text = collapsed.trim().to_owned();
    for prefix in [
        "下一步：",
        "下一步:",
        "建议：",
        "建议:",
        "Next step:",
        "Next:",
        "Suggestion:",
        "- ",
        "* ",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_owned();
        }
    }
    for (open, close) in [('"', '"'), ('\'', '\''), ('`', '`'), ('「', '」'), ('“', '”')] {
        if text.starts_with(open) && text.ends_with(close) && text.chars().count() >= 2 {
            text = text
                .strip_prefix(open)
                .and_then(|t| t.strip_suffix(close))
                .unwrap_or(&text)
                .trim()
                .to_owned();
        }
    }
    let upper = text.to_ascii_uppercase();
    if text.chars().count() < 4
        || matches!(
            upper.as_str(),
            "NONE" | "NONE." | "N/A" | "NULL" | "NO" | "无" | "无。" | "无需"
        )
    {
        return None;
    }
    if text.chars().count() > SUGGESTION_MAX_CHARS {
        text = truncate_chars(&text, SUGGESTION_MAX_CHARS);
    }
    Some(text)
}

pub(super) fn resolve_aux_llm_endpoint(
    store: &DesktopStore,
    thread: &Thread,
) -> Option<AuxLlmEndpoint> {
    // 1. Prefer existing Gateway/Harness route (reuses OS Keychain / OAuth inside `qioqiod`).
    let candidate_model = if thread.is_multi_agent_room()
        && thread.agent_backend != AgentBackend::Native
    {
        thread
            .room_participants()
            .iter()
            .find(|p| p.backend == AgentBackend::Native)
            .and_then(|p| p.model_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(store.config.default_model_id.as_str())
    } else if !thread.model_id.trim().is_empty() {
        thread.model_id.as_str()
    } else {
        store.config.default_model_id.as_str()
    };
    let route = store.resolve_native_harness_route(candidate_model);
    let model_id = route
        .model_id
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| candidate_model.to_owned());

    let find_env = |name: &str| -> Option<String> {
        route
            .extra_env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .or_else(|| {
                store
                    .live_turn_env_overrides
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            })
            .or_else(|| std::env::var(name).ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };

    if let (Some(base), Some(key)) = (find_env("ANTHROPIC_BASE_URL"), find_env("ANTHROPIC_API_KEY"))
    {
        return Some(AuxLlmEndpoint {
            url: normalize_anthropic_messages_url(&base),
            protocol: AuxLlmProtocol::AnthropicMessages,
            api_key: Some(key),
            model: model_id,
        });
    }
    if let (Some(base), Some(key)) = (find_env("OPENAI_BASE_URL"), find_env("OPENAI_API_KEY")) {
        return Some(AuxLlmEndpoint {
            url: normalize_openai_chat_url(&base),
            protocol: AuxLlmProtocol::OpenAiChatCompletions,
            api_key: Some(key),
            model: model_id,
        });
    }

    // 2. Direct environment provider fallback (no Gateway running).
    let direct_env = match route.provider.as_deref() {
        Some("anthropic") => find_env("ANTHROPIC_API_KEY")
            .or_else(|| find_env("ANTHROPIC_AUTH_TOKEN"))
            .map(|key| AuxLlmEndpoint {
                url: "https://api.anthropic.com/v1/messages".to_owned(),
                protocol: AuxLlmProtocol::AnthropicMessages,
                api_key: Some(key),
                model: model_id.clone(),
            }),
        Some("openai") => find_env("OPENAI_API_KEY").map(|key| AuxLlmEndpoint {
            url: "https://api.openai.com/v1/chat/completions".to_owned(),
            protocol: AuxLlmProtocol::OpenAiChatCompletions,
            api_key: Some(key),
            model: model_id.clone(),
        }),
        Some("openrouter") => find_env("OPENROUTER_API_KEY").map(|key| AuxLlmEndpoint {
            url: "https://openrouter.ai/api/v1/chat/completions".to_owned(),
            protocol: AuxLlmProtocol::OpenAiChatCompletions,
            api_key: Some(key),
            model: model_id.clone(),
        }),
        Some("deepseek") => find_env("DEEPSEEK_API_KEY").map(|key| AuxLlmEndpoint {
            url: "https://api.deepseek.com/v1/chat/completions".to_owned(),
            protocol: AuxLlmProtocol::OpenAiChatCompletions,
            api_key: Some(key),
            model: model_id.clone(),
        }),
        _ => None,
    };
    if direct_env.is_some() {
        return direct_env;
    }

    // 3. Fallback to `$QIOQIO_HOME/credentials.toml` (or `~/.qioqio/credentials.toml`),
    // matching `qioqio-harness` CLI credential resolution when Gateway has no Keychain entries.
    let mut cred_paths = vec![DesktopConfig::qioqio_home_dir().join("credentials.toml")];
    if let Some(home) = std::env::var_os("HOME") {
        let dot_qio = std::path::PathBuf::from(home).join(".qioqio/credentials.toml");
        if !cred_paths.contains(&dot_qio) {
            cred_paths.push(dot_qio);
        }
    }
    for path in cred_paths {
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Some(ep) = resolve_aux_endpoint_from_credentials_toml(
                &raw,
                route.provider.as_deref(),
                &model_id,
            )
        {
            return Some(ep);
        }
    }
    None
}

fn normalize_anthropic_messages_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/messages") {
        base.to_owned()
    } else if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

fn normalize_openai_chat_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_owned()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

pub(super) fn resolve_aux_endpoint_from_credentials_toml(
    raw: &str,
    preferred_provider: Option<&str>,
    preferred_model: &str,
) -> Option<AuxLlmEndpoint> {
    let doc = toml::from_str::<toml::Value>(raw).ok()?;
    let providers = doc.get("providers")?.as_table()?;

    struct CredCandidate {
        id: String,
        api_key: String,
        base_url: Option<String>,
        adapter_kind: Option<String>,
        model: Option<String>,
    }

    let mut candidates: Vec<CredCandidate> = Vec::new();
    for (prov_key, val) in providers {
        let key_low = prov_key.trim().to_ascii_lowercase();
        // Hard compliance redline: never use Antigravity credentials for proxy/direct API calls.
        if key_low.contains("antigravity") || key_low == "agy" {
            continue;
        }
        let Some(tbl) = val.as_table() else {
            continue;
        };
        let Some(api_key) = tbl
            .get("api_key")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let base_url = tbl
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let adapter_kind = tbl
            .get("adapter_kind")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let model = tbl
            .get("model")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        candidates.push(CredCandidate {
            id: key_low,
            api_key,
            base_url,
            adapter_kind,
            model,
        });
    }

    let build_endpoint = |c: &CredCandidate, keep_preferred_model: bool| -> Option<AuxLlmEndpoint> {
        let is_anthropic = c
            .adapter_kind
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case("anthropic"))
            || (c.adapter_kind.is_none() && c.id == "anthropic");
        let (url, protocol) = if is_anthropic {
            let base = c
                .base_url
                .as_deref()
                .unwrap_or("https://api.anthropic.com");
            (
                normalize_anthropic_messages_url(base),
                AuxLlmProtocol::AnthropicMessages,
            )
        } else {
            let base = match c.base_url.as_deref() {
                Some(b) => b,
                None => match c.id.as_str() {
                    "openai" => "https://api.openai.com/v1",
                    "openrouter" => "https://openrouter.ai/api/v1",
                    "deepseek" => "https://api.deepseek.com/v1",
                    _ => return None,
                },
            };
            (
                normalize_openai_chat_url(base),
                AuxLlmProtocol::OpenAiChatCompletions,
            )
        };
        let trimmed_pref = preferred_model.trim();
        let model = if keep_preferred_model && !trimmed_pref.is_empty() {
            trimmed_pref.to_owned()
        } else if let Some(m) = c.model.as_deref() {
            m.to_owned()
        } else if !trimmed_pref.is_empty() {
            trimmed_pref.to_owned()
        } else {
            return None;
        };
        Some(AuxLlmEndpoint {
            url,
            protocol,
            api_key: Some(c.api_key.clone()),
            model,
        })
    };

    // 1. Exact provider match
    if let Some(pref) = preferred_provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        && let Some(c) = candidates.iter().find(|c| c.id == pref)
        && let Some(ep) = build_endpoint(c, true)
    {
        return Some(ep);
    }

    // 2. Model family match
    let m_low = preferred_model.trim().to_ascii_lowercase();
    let family_provider = if m_low.contains("claude")
        || m_low.contains("sonnet")
        || m_low.contains("opus")
        || m_low.contains("haiku")
    {
        Some("anthropic")
    } else if m_low.contains("gpt")
        || m_low.contains("codex")
        || m_low.starts_with("o1")
        || m_low.starts_with("o3")
        || m_low.starts_with("o4")
    {
        Some("openai")
    } else if m_low.contains("deepseek") {
        Some("deepseek")
    } else {
        None
    };
    if let Some(fam) = family_provider
        && let Some(c) = candidates.iter().find(|c| c.id == fam)
        && let Some(ep) = build_endpoint(c, true)
    {
        return Some(ep);
    }

    // 3. First resolvable configured provider (prefers provider's configured model).
    for c in &candidates {
        if let Some(ep) = build_endpoint(c, false) {
            return Some(ep);
        }
    }
    None
}

fn resolve_suggestion_endpoint(
    store: &DesktopStore,
    thread: &Thread,
) -> Option<AuxLlmEndpoint> {
    resolve_aux_llm_endpoint(store, thread)
}

pub(super) async fn request_aux_llm_text(
    endpoint: &AuxLlmEndpoint,
    system_prompt: &str,
    user_payload: &str,
    max_tokens: u32,
    timeout_secs: u64,
) -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .ok()?;

    let (req, is_anthropic) = match endpoint.protocol {
        AuxLlmProtocol::AnthropicMessages => {
            let body = serde_json::json!({
                "model": endpoint.model,
                "max_tokens": max_tokens,
                "temperature": 0.2,
                "system": system_prompt,
                "messages": [{ "role": "user", "content": user_payload }],
            });
            let mut r = client
                .post(&endpoint.url)
                .header("anthropic-version", "2023-06-01")
                .json(&body);
            if let Some(key) = &endpoint.api_key {
                r = r.header("x-api-key", key);
            }
            (r, true)
        }
        AuxLlmProtocol::OpenAiChatCompletions => {
            let body = serde_json::json!({
                "model": endpoint.model,
                "max_tokens": max_tokens,
                "temperature": 0.2,
                "stream": false,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_payload },
                ],
            });
            let mut r = client.post(&endpoint.url).json(&body);
            if let Some(key) = &endpoint.api_key {
                r = r.bearer_auth(key);
            }
            (r, false)
        }
    };

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!(url = %endpoint.url, model = %endpoint.model, %err, "aux llm request failed");
            return None;
        }
    };
    let status = resp.status();
    if !status.is_success() {
        let err_snippet: String = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(160)
            .collect();
        tracing::debug!(
            url = %endpoint.url,
            model = %endpoint.model,
            %status,
            err_snippet = %err_snippet,
            "aux llm returned non-2xx status"
        );
        return None;
    }
    let val: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            tracing::debug!(url = %endpoint.url, model = %endpoint.model, %err, "aux llm response json parse failed");
            return None;
        }
    };
    let raw = if is_anthropic {
        val.get("content")
            .and_then(|c| c.as_array())
            .and_then(|arr| {
                arr.iter()
                    .filter(|blk| blk.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|blk| blk.get("text").and_then(|t| t.as_str()))
                    .find(|t| !t.trim().is_empty())
            })
            .map(str::to_owned)
    } else {
        val.get("choices")
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|first| first.get("message"))
            .and_then(|msg| msg.get("content"))
            .and_then(|c| {
                if let Some(s) = c.as_str() {
                    (!s.trim().is_empty()).then(|| s.to_owned())
                } else {
                    c.as_array().and_then(|parts| {
                        parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                            .find(|t| !t.trim().is_empty())
                            .map(str::to_owned)
                    })
                }
            })
    };
    if raw.is_none() {
        tracing::debug!(url = %endpoint.url, model = %endpoint.model, "aux llm response contained no text block");
    }
    raw
}

async fn request_next_step_via_llm(
    endpoint: &AuxLlmEndpoint,
    prefer_zh: bool,
    user_payload: &str,
) -> Option<String> {
    let system_prompt = suggestion_system_prompt(prefer_zh);
    let raw = request_aux_llm_text(
        endpoint,
        system_prompt,
        user_payload,
        160,
        SUGGESTION_TIMEOUT_SECS,
    )
    .await?;
    sanitize_suggestion_text(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rejects_none_and_strips_quotes_and_prefixes() {
        assert_eq!(sanitize_suggestion_text("NONE"), None);
        assert_eq!(sanitize_suggestion_text("  none. "), None);
        assert_eq!(sanitize_suggestion_text("无"), None);
        assert_eq!(
            sanitize_suggestion_text("下一步：「补齐边界测试并跑 cargo test」"),
            Some("补齐边界测试并跑 cargo test".to_owned())
        );
        assert_eq!(
            sanitize_suggestion_text("Next step: \"Run clippy across crates/desktop\""),
            Some("Run clippy across crates/desktop".to_owned())
        );
    }

    #[test]
    fn heuristic_extracts_concrete_signals_and_returns_none_when_clean() {
        assert_eq!(
            derive_heuristic_next_step(&[], &[], "全部修改已完成并通过测试。", true),
            None
        );

        let from_fail = derive_heuristic_next_step(
            &[],
            &["cargo test -p qioqio-desktop (exit 101)".to_owned()],
            "done",
            true,
        )
        .expect("failed step should produce concrete prompt");
        assert!(from_fail.contains("cargo test -p qioqio-desktop"));

        let from_bullet = derive_heuristic_next_step(
            &[],
            &[],
            "改动已提交。\n\n下一步：\n- 补齐 M02 和 M07 在 EnvError 耗尽后的离线回归测试\n- 确认 crates/core/ 零 diff",
            true,
        )
        .expect("trailing next-step bullet should produce concrete prompt");
        assert!(from_bullet.contains("M02 和 M07"));
    }

    #[test]
    fn active_suggestion_respects_dismiss_accept_invalidate_and_toggle() {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut store = DesktopStore::bootstrap(
            rt,
            tmp.path().join("desktop.toml"),
            tmp.path().join("desktop.db"),
            true,
            TracingRingBuffer::new(),
        );
        let tid = store.active_thread_id.clone().expect("active thread");
        store.timelines.insert(
            tid.clone(),
            vec![
                TimelineItem::UserMessage {
                    id: "u1".into(),
                    text: "修复停机漏洞".into(),
                    chips: Vec::new(),
                    timestamp: "15:00".into(),
                    target_member_handles: Vec::new(),
                },
                TimelineItem::AssistantTurn {
                    id: "a1".into(),
                    model_id: "claude-sonnet-4-5".into(),
                    agent_backend: Some(AgentBackend::Native),
                    participant: None,
                    task_worktree_id: None,
                    thinking: None,
                    work_log: Vec::new(),
                    work_log_collapsed: true,
                    markdown: "已修完第一部分。".into(),
                    segments: Vec::new(),
                    is_streaming: false,
                    duration_ms: 1200,
                    tokens_in: 100,
                    tokens_out: 50,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                },
            ],
        );
        store.composer_next_suggestions.insert(
            tid.clone(),
            ComposerNextSuggestion {
                anchor_item_id: "a1".into(),
                text: "补齐离线测试并保持 crates/core/ 零 diff。".into(),
                dismissed: false,
            },
        );
        assert_eq!(
            store.active_composer_next_suggestion(),
            Some("补齐离线测试并保持 crates/core/ 零 diff。")
        );

        // Accepting returns the prompt and hides further ghost display for the same turn.
        let accepted = store.accept_active_composer_suggestion();
        assert_eq!(
            accepted.as_deref(),
            Some("补齐离线测试并保持 crates/core/ 零 diff。")
        );
        assert_eq!(store.active_composer_next_suggestion(), None);

        // Re-seed and test disable toggle clears cache.
        store.composer_next_suggestions.insert(
            tid.clone(),
            ComposerNextSuggestion {
                anchor_item_id: "a1".into(),
                text: "再验证一遍。".into(),
                dismissed: false,
            },
        );
        assert!(store.active_composer_next_suggestion().is_some());
        store.set_auto_next_step_suggestion(false);
        assert_eq!(store.active_composer_next_suggestion(), None);
        assert!(store.composer_next_suggestions.is_empty());
    }

    #[test]
    fn resolve_aux_endpoint_from_credentials_toml_handles_custom_base_adapter_and_redline() {
        let sample = r#"
[providers.antigravity]
api_key = "sk-should-never-use"
base_url = "https://forbidden.example/v1"

[providers.anthropic]
api_key = "sk-ant-test"
base_url = "https://open.bigmodel.cn/api/anthropic"
model = "glm-5.3-flash"

[providers.local-llama]
api_key = "local-token"
base_url = "http://127.0.0.1:8081/v1/"
adapter_kind = "openai"
model = "Qwen3-8B"
"#;

        // 1. Exact provider match preserves Anthropic custom base_url & preferred model.
        let ep = resolve_aux_endpoint_from_credentials_toml(
            sample,
            Some("anthropic"),
            "claude-sonnet-4-5",
        )
        .expect("anthropic endpoint");
        assert_eq!(ep.protocol, AuxLlmProtocol::AnthropicMessages);
        assert_eq!(ep.url, "https://open.bigmodel.cn/api/anthropic/v1/messages");
        assert_eq!(ep.api_key.as_deref(), Some("sk-ant-test"));
        assert_eq!(ep.model, "claude-sonnet-4-5");

        // 2. Custom openai-compat provider normalizes `/v1/` to `/v1/chat/completions`.
        let ep2 =
            resolve_aux_endpoint_from_credentials_toml(sample, Some("local-llama"), "Qwen3-8B")
                .expect("local-llama endpoint");
        assert_eq!(ep2.protocol, AuxLlmProtocol::OpenAiChatCompletions);
        assert_eq!(ep2.url, "http://127.0.0.1:8081/v1/chat/completions");
        assert_eq!(ep2.model, "Qwen3-8B");

        // 3. Antigravity-only file must fail closed per compliance redline.
        let agy_only = r#"
[providers.antigravity]
api_key = "sk-forbidden"
base_url = "https://forbidden.example/v1"
"#;
        assert!(
            resolve_aux_endpoint_from_credentials_toml(agy_only, Some("antigravity"), "claude")
                .is_none()
        );
    }
}
