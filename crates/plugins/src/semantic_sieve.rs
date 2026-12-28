//! Shared fail-open auxiliary-LLM helper (`SemanticSieve`) for plugin-level semantic
//! selection and distillation (`M15` Fact Cloud, `M16` Asset Space, `M17` Radix Control).
//!
//! Strictly opt-in (gated by `[plugins.semantic_sieve].enabled` / `QIOQIO_SEMANTIC_SIEVE`),
//! 100% domain-agnostic, zero vector DBs, and fail-open to deterministic paths on timeout,
//! network error, or invalid JSON output.

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort};
use serde::de::DeserializeOwned;

pub const DEFAULT_SIEVE_TIMEOUT_MS: u64 = 12_000;

/// Lightweight handle to a non-reasoning auxiliary LLM used by `SemanticSieve` plugins.
#[derive(Clone)]
pub struct SemanticSieveHandle {
    pub llm: Arc<dyn LlmProvider>,
    pub model: String,
    pub timeout_ms: u64,
}

impl SemanticSieveHandle {
    pub fn new(llm: Arc<dyn LlmProvider>, model: impl Into<String>, timeout_ms: u64) -> Self {
        Self {
            llm,
            model: model.into(),
            timeout_ms: timeout_ms.max(1_000),
        }
    }

    /// Executes a single short-window, non-reasoning (`ReasoningEffort::Zero`) JSON completion
    /// and parses `T`. Always fails open to `None` on timeout, provider error, or malformed JSON.
    pub async fn complete_json<T: DeserializeOwned>(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        max_tokens: u32,
    ) -> Option<T> {
        let model = self.model.trim();
        if model.is_empty() {
            return None;
        }
        let req = LlmRequest {
            model: model.to_owned(),
            static_system_prefix: system_prompt.to_owned(),
            messages: vec![ChatMessage::user(user_prompt.to_owned())],
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: Some(ReasoningEffort::Zero),
            cache_hint: None,
            temperature: Some(0.0),
            max_tokens: Some(max_tokens),
            timeout_ms: Some(self.timeout_ms),
        };
        let outer_timeout = Duration::from_millis(self.timeout_ms.saturating_add(2_000));
        let resp = match tokio::time::timeout(outer_timeout, self.llm.complete(req)).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "semantic_sieve aux LLM call failed; falling back");
                return None;
            }
            Err(_) => {
                tracing::debug!(
                    timeout_ms = self.timeout_ms,
                    "semantic_sieve aux LLM call timed out; falling back"
                );
                return None;
            }
        };
        parse_json_payload(&resp.content)
    }
}

/// Strips optional markdown code fences and locates the outermost JSON object `{ ... }`.
pub fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let unfenced = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        trimmed
    };
    let start = unfenced.find('{')?;
    let end = unfenced.rfind('}')?;
    (end >= start).then_some(&unfenced[start..=end])
}

pub fn parse_json_payload<T: DeserializeOwned>(raw: &str) -> Option<T> {
    let slice = extract_json_object(raw)?;
    serde_json::from_str::<T>(slice).ok()
}

pub fn clip_text_chars(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let prefix: String = compact
            .chars()
            .take(max_chars.saturating_sub(3))
            .collect();
        format!("{prefix}...")
    } else {
        head
    }
}
