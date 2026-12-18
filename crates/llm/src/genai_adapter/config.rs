use std::collections::BTreeMap;
use std::future::Future;

use genai::adapter::AdapterKind;
use genai::resolver::{AuthData, Endpoint};
use genai::{ModelIden, ServiceTarget};
use serde::{Deserialize, Serialize};

use qioqio_core::{CacheHint, CoreError, CoreResult, ReasoningEffort};

use crate::output_ceiling::OutputCeiling;
use crate::reasoning_guard::ReasoningGuardTier;

tokio::task_local! {
    static ACTIVE_THINKING_BUDGET_TOKENS: u32;
}

/// Runs `fut` with an explicit per-call native `thinking.budget_tokens` hint (`0` disables).
/// Ignored on urgent salvage (`ReasoningEffort::Minimal`) and automatically disabled after a
/// gateway rejects `budget_tokens`.
pub async fn scope_thinking_budget_tokens<F>(budget_tokens: u32, fut: F) -> F::Output
where
    F: Future,
{
    ACTIVE_THINKING_BUDGET_TOKENS.scope(budget_tokens, fut).await
}

pub(super) fn current_thinking_budget_tokens() -> Option<u32> {
    ACTIVE_THINKING_BUDGET_TOKENS.try_with(|v| *v).ok()
}

/// Pure-Rust endpoint/auth/adapter override configuration that shields callers from `genai` types.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointOverride {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    /// Optional `genai` adapter kind string (e.g., `"openai"`, `"openai_resp"`, `"anthropic"`, `"gemini"`, `"ollama"`).
    pub adapter_kind: Option<String>,
    pub model_override: Option<String>,
}

impl EndpointOverride {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_adapter_kind(mut self, adapter_kind: impl Into<String>) -> Self {
        self.adapter_kind = Some(adapter_kind.into());
        self
    }

    pub fn with_model_override(mut self, model_override: impl Into<String>) -> Self {
        self.model_override = Some(model_override.into());
        self
    }

    pub(super) fn validate(&self) -> CoreResult<()> {
        if let Some(kind) = &self.adapter_kind {
            parse_adapter_kind(kind)?;
        }
        if let Some(url) = &self.base_url
            && url.trim().is_empty()
        {
            return Err(CoreError::Model(
                "[permanent:client] endpoint base_url cannot be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Controls how `LlmRequest::reasoning_effort` is relayed on Anthropic-adapter endpoints whose
/// model IDs are not covered by `genai`'s built-in Claude capability whitelist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicEffortRelayMode {
    /// Defer purely to `genai`'s built-in model capability table.
    #[default]
    AdapterDefault,
    /// Always emit standard Anthropic `output_config.effort` via `extra_body` (mapping
    /// `Zero | Minimal | Low` -> `"low"`, `Medium` -> `"medium"`, `High` -> `"high"`,
    /// `Max` -> `"max"`) and never emit `thinking.type = "disabled"` so mandatory-thinking
    /// Anthropic-compatible endpoints never reject with HTTP 400.
    OutputConfigEffort,
}

/// Controls which requests are subject to `min_reasoning_effort` floor clamping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinEffortFloorScope {
    /// Apply `min_reasoning_effort` floor to all normal turns (default, backward-compatible).
    #[default]
    All,
    /// Apply `min_reasoning_effort` floor only when the request exposes at least one effective
    /// tool; tool-less turns (e.g. structured wrap-up synthesis) remain unclamped.
    ToolTurns,
}

/// Optional per-tier native thinking token budgets (`thinking.budget_tokens`).
/// All fields default to `None` and auto-disable for the remainder of the run if a gateway
/// rejects `budget_tokens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleBudgetTokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapup: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesizer: Option<u32>,
}

impl RoleBudgetTokens {
    pub fn for_tier(self, tier: ReasoningGuardTier) -> Option<u32> {
        match tier {
            ReasoningGuardTier::Probe => self.probe,
            ReasoningGuardTier::Focus => self.focus,
            ReasoningGuardTier::WrapUp => self.wrapup,
            ReasoningGuardTier::Synthesizer => self.synthesizer,
        }
    }

    pub fn is_empty(self) -> bool {
        self.probe.is_none()
            && self.focus.is_none()
            && self.wrapup.is_none()
            && self.synthesizer.is_none()
    }
}

/// Resolved per-model wire settings used by [`super::request_map::to_genai_options`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EffectiveWireSettings {
    pub min_reasoning_effort: Option<ReasoningEffort>,
    pub max_reasoning_effort: Option<ReasoningEffort>,
    pub min_effort_floor_scope: MinEffortFloorScope,
    pub anthropic_effort_relay: AnthropicEffortRelayMode,
    pub thinking_budget_tokens: Option<RoleBudgetTokens>,
}

/// Data-driven per-model wire override matched by exact model ID or `*` glob pattern.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelWireOverride {
    pub model_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_effort_floor_scope: Option<MinEffortFloorScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_effort_relay: Option<AnthropicEffortRelayMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budget_tokens: Option<RoleBudgetTokens>,
}

impl ModelWireOverride {
    pub fn matches_model(&self, model_id: &str) -> bool {
        model_glob_matches(&self.model_pattern, model_id)
    }

    fn specificity(&self) -> (bool, usize) {
        let trimmed = self.model_pattern.trim();
        (
            !trimmed.contains('*'),
            trimmed.chars().filter(|&c| c != '*').count(),
        )
    }
}

/// Case-insensitive wildcard matcher supporting `*` against full model IDs or `adapter::model` suffixes.
pub(crate) fn model_glob_matches(pattern: &str, model_id: &str) -> bool {
    let pat = pattern.trim().to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    let full = model_id.trim().to_ascii_lowercase();
    if wildcard_match(&pat, &full) {
        return true;
    }
    if let Some((_, stripped)) = full.split_once("::") {
        return wildcard_match(&pat, stripped);
    }
    false
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Configuration for [`GenaiLlmProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenaiProviderConfig {
    pub provider_id: String,
    pub default_endpoint: Option<EndpointOverride>,
    /// Longest-prefix overrides keyed by model prefix (e.g. `"claude-"`, `"gpt-5"`).
    pub per_prefix_overrides: BTreeMap<String, EndpointOverride>,
    pub capture_reasoning_content: bool,
    pub normalize_reasoning_content: bool,
    pub default_cache_hint: Option<CacheHint>,
    pub use_previous_response_id: bool,
    /// Optional timeout for waiting on HTTP response headers + first stream event.
    /// Once streaming begins, the stream body is no longer bound by this timer.
    #[serde(default)]
    pub handshake_timeout_ms: Option<u64>,
    /// Optional idle timeout between consecutive streaming chunks.
    #[serde(default)]
    pub stream_idle_timeout_ms: Option<u64>,
    /// Controls standard `output_config.effort` relaying on custom Anthropic-compatible endpoints.
    #[serde(default)]
    pub anthropic_effort_relay: AnthropicEffortRelayMode,
    /// Optional provider-level floor on `LlmRequest::reasoning_effort` (e.g. `High`) so callers
    /// can raise the minimum wire reasoning tier at runtime without losing logical role tiers.
    #[serde(default)]
    pub min_reasoning_effort: Option<ReasoningEffort>,
    /// Controls which outgoing turns are subject to `min_reasoning_effort` clamping (default: `All`).
    #[serde(default)]
    pub min_effort_floor_scope: MinEffortFloorScope,
    /// Optional data-driven per-model wire overrides (`min_reasoning_effort`,
    /// `min_effort_floor_scope`, `anthropic_effort_relay`, `thinking_budget_tokens`).
    #[serde(default)]
    pub model_wire_overrides: Vec<ModelWireOverride>,
    /// Adaptive output-ceiling manager consulted before every request. Defaults to the
    /// process-wide handle; every provider built from this config shares it.
    #[serde(skip)]
    pub output_ceiling: OutputCeiling,
}

impl Default for GenaiProviderConfig {
    fn default() -> Self {
        Self {
            provider_id: "genai".to_owned(),
            default_endpoint: None,
            per_prefix_overrides: BTreeMap::new(),
            capture_reasoning_content: true,
            normalize_reasoning_content: false,
            default_cache_hint: None,
            use_previous_response_id: false,
            handshake_timeout_ms: None,
            stream_idle_timeout_ms: None,
            anthropic_effort_relay: AnthropicEffortRelayMode::AdapterDefault,
            min_reasoning_effort: None,
            min_effort_floor_scope: MinEffortFloorScope::All,
            model_wire_overrides: Vec::new(),
            output_ceiling: OutputCeiling::default(),
        }
    }
}

impl GenaiProviderConfig {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            ..Self::default()
        }
    }

    pub fn with_endpoint(mut self, endpoint: EndpointOverride) -> Self {
        self.default_endpoint = Some(endpoint);
        self
    }

    pub fn with_prefix_override(
        mut self,
        prefix: impl Into<String>,
        endpoint: EndpointOverride,
    ) -> Self {
        self.per_prefix_overrides.insert(prefix.into(), endpoint);
        self
    }

    pub fn with_capture_reasoning_content(mut self, capture: bool) -> Self {
        self.capture_reasoning_content = capture;
        self
    }

    pub fn with_normalize_reasoning_content(mut self, normalize: bool) -> Self {
        self.normalize_reasoning_content = normalize;
        self
    }

    pub fn with_default_cache_hint(mut self, hint: CacheHint) -> Self {
        self.default_cache_hint = Some(hint);
        self
    }

    pub fn with_previous_response_id(mut self, enabled: bool) -> Self {
        self.use_previous_response_id = enabled;
        self
    }

    pub fn with_output_ceiling(mut self, ceiling: OutputCeiling) -> Self {
        self.output_ceiling = ceiling;
        self
    }

    pub fn with_handshake_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.handshake_timeout_ms = (timeout_ms > 0).then_some(timeout_ms);
        self
    }

    pub fn with_stream_idle_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.stream_idle_timeout_ms = (timeout_ms > 0).then_some(timeout_ms);
        self
    }

    pub fn with_anthropic_effort_relay(mut self, mode: AnthropicEffortRelayMode) -> Self {
        self.anthropic_effort_relay = mode;
        self
    }

    pub fn with_min_reasoning_effort(mut self, effort: Option<ReasoningEffort>) -> Self {
        self.min_reasoning_effort = effort;
        self
    }

    pub fn with_min_effort_floor_scope(mut self, scope: MinEffortFloorScope) -> Self {
        self.min_effort_floor_scope = scope;
        self
    }

    pub fn with_model_wire_overrides(mut self, overrides: Vec<ModelWireOverride>) -> Self {
        self.model_wire_overrides = overrides;
        self
    }

    /// Resolves full wire settings (`min_reasoning_effort`, `min_effort_floor_scope`,
    /// `anthropic_effort_relay`, and optional per-role `thinking_budget_tokens`) for `model`.
    /// All matching [`ModelWireOverride`] rules are layered from least specific (`*`) to most
    /// specific (with equal specificity merged in declaration order); explicit provider-level
    /// `min_reasoning_effort` (e.g. operator env override) wins when set.
    pub fn resolve_wire_settings(&self, model: &str) -> EffectiveWireSettings {
        let mut matched: Vec<((bool, usize), usize, &ModelWireOverride)> = self
            .model_wire_overrides
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.matches_model(model))
            .map(|(idx, rule)| (rule.specificity(), idx, rule))
            .collect();
        matched.sort_by_key(|&(spec, idx, _)| (spec, idx));

        let mut floor_override: Option<ReasoningEffort> = None;
        let mut ceiling_override: Option<ReasoningEffort> = None;
        let mut scope = self.min_effort_floor_scope;
        let mut relay = self.anthropic_effort_relay;
        let mut merged_budgets = RoleBudgetTokens::default();
        for (_, _, rule) in matched {
            if let Some(eff) = rule.min_reasoning_effort {
                floor_override = Some(eff);
            }
            if let Some(eff) = rule.max_reasoning_effort {
                ceiling_override = Some(eff);
            }
            if let Some(sc) = rule.min_effort_floor_scope {
                scope = sc;
            }
            if let Some(r) = rule.anthropic_effort_relay {
                relay = r;
            }
            if let Some(b) = rule.thinking_budget_tokens {
                if b.probe.is_some() {
                    merged_budgets.probe = b.probe;
                }
                if b.focus.is_some() {
                    merged_budgets.focus = b.focus;
                }
                if b.wrapup.is_some() {
                    merged_budgets.wrapup = b.wrapup;
                }
                if b.synthesizer.is_some() {
                    merged_budgets.synthesizer = b.synthesizer;
                }
            }
        }
        let floor = self.min_reasoning_effort.or(floor_override);
        let budgets = (!merged_budgets.is_empty()).then_some(merged_budgets);
        EffectiveWireSettings {
            min_reasoning_effort: floor,
            max_reasoning_effort: ceiling_override,
            min_effort_floor_scope: scope,
            anthropic_effort_relay: relay,
            thinking_budget_tokens: budgets,
        }
    }

    /// Resolves effective `(min_reasoning_effort, anthropic_effort_relay)` for `model`.
    /// Matching [`ModelWireOverride`] values refine provider defaults; explicit provider-level
    /// `min_reasoning_effort` (e.g. operator env override) wins when set.
    pub fn effective_wire_settings(
        &self,
        model: &str,
    ) -> (Option<ReasoningEffort>, AnthropicEffortRelayMode) {
        let resolved = self.resolve_wire_settings(model);
        (resolved.min_reasoning_effort, resolved.anthropic_effort_relay)
    }

    /// Returns `true` when `model` resolves to the Anthropic wire adapter.
    pub(super) fn uses_anthropic_adapter(&self, model: &str) -> bool {
        let ep = longest_prefix_override(
            model,
            self.per_prefix_overrides.iter().map(|(k, v)| (k.as_str(), v)),
        )
        .or(self.default_endpoint.as_ref());
        if let Some(kind) = ep.and_then(|e| e.adapter_kind.as_deref()) {
            return kind.trim().eq_ignore_ascii_case("anthropic");
        }
        if let Some((ns, _)) = model.split_once("::") {
            return ns.trim().eq_ignore_ascii_case("anthropic");
        }
        self.provider_id.trim().eq_ignore_ascii_case("anthropic")
    }

    /// Custom `base_url` that applies to `model` (longest model prefix wins), if any.
    pub(super) fn custom_base_url(&self, model: &str) -> Option<&str> {
        let overriden = longest_prefix_override(
            model,
            self.per_prefix_overrides.iter().map(|(k, v)| (k.as_str(), v)),
        )
        .or(self.default_endpoint.as_ref())?;
        overriden.base_url.as_deref()
    }
}

/// Picks the override whose model prefix matches `model` with the greatest prefix length.
pub(super) fn longest_prefix_override<'a>(
    model: &str,
    overrides: impl Iterator<Item = (&'a str, &'a EndpointOverride)>,
) -> Option<&'a EndpointOverride> {
    overrides
        .filter(|(prefix, _)| model.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, ep)| ep)
}

fn parse_adapter_kind(raw: &str) -> CoreResult<AdapterKind> {
    let normalized = raw.trim().to_ascii_lowercase();
    AdapterKind::from_lower_str(&normalized).ok_or_else(|| {
        CoreError::Model(format!(
            "[permanent:client] unknown genai adapter_kind '{raw}'"
        ))
    })
}

fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

pub(super) fn apply_endpoint_override(target: &mut ServiceTarget, ep: &EndpointOverride) {
    if let Some(base_url) = &ep.base_url {
        target.endpoint = Endpoint::from_owned(ensure_trailing_slash(base_url));
    }
    if let Some(api_key) = &ep.api_key {
        target.auth = AuthData::from_single(api_key.clone());
    }
    let next_kind = ep
        .adapter_kind
        .as_deref()
        .and_then(|s| AdapterKind::from_lower_str(&s.trim().to_ascii_lowercase()))
        .unwrap_or(target.model.adapter_kind);
    let next_model = ep
        .model_override
        .as_deref()
        .unwrap_or(&target.model.model_name)
        .to_owned();
    target.model = ModelIden::new(next_kind, next_model);
}
