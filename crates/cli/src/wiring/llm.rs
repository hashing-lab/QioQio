use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use qioqio_core::LlmProvider;
use qioqio_llm::{
    AnthropicEffortRelayMode, ContentPolicyFilterProvider, EndpointOverride, FailoverConfig,
    FailoverProviderPool, FailoverTarget, GenaiLlmProvider, GenaiProviderConfig, OutputCeiling,
    OutputCeilingPolicy, PrefixStabilityGuard, RateLimitTracker, RefusalDetectorMode,
    RefusalExhaustedAction, RefusalPolicyConfig,
};
use qioqio_profiles::{
    ProfileConfig, QioqioHome, RefusalDetectorModeConfig, RefusalExhaustedActionConfig,
};

use crate::auth::{ResolvedAuth, canonical_provider_name, is_known_genai_adapter};
use crate::auth::scanner::ScannerEnv;
use crate::auth::store::resolve_provider_auth;
use crate::mock_script::ScriptedMockLlm;
use super::profile::{has_provider_api_key_with, is_offline_env, normalize_v1_base_url};

#[cfg(test)]
pub(super) fn build_genai_provider_config_with(
    profile: &ProfileConfig,
    is_offline: bool,
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<GenaiProviderConfig> {
    build_genai_provider_config_with_auth(profile, is_offline, get_env, None, None)
}

pub(crate) fn build_genai_provider_config_with_auth(
    profile: &ProfileConfig,
    is_offline: bool,
    get_env: impl Fn(&str) -> Option<String>,
    qioqio_home: Option<&Path>,
    scanner_env: Option<&ScannerEnv>,
) -> Result<GenaiProviderConfig> {
    if is_offline {
        bail!(
            "QIOQIO_OFFLINE=1 blocks live LLM network calls; supply --mock-script <path> for deterministic offline execution"
        );
    }

    let provider = &profile.model.provider;
    let stored_auth = scanner_env
        .map(|env| resolve_provider_auth(qioqio_home, provider, env))
        .transpose()?
        .flatten();
    genai_config_for_provider(profile, provider, get_env, stored_auth)
}

fn genai_config_for_provider(
    profile: &ProfileConfig,
    provider: &str,
    get_env: impl Fn(&str) -> Option<String>,
    stored_auth: Option<ResolvedAuth>,
) -> Result<GenaiProviderConfig> {
    let provider_lower = canonical_provider_name(provider);
    if crate::auth::is_forbidden_antigravity_provider(&provider_lower)
        || stored_auth
            .as_ref()
            .and_then(|a| a.base_url.as_deref())
            .is_some_and(crate::auth::is_forbidden_antigravity_provider)
    {
        bail!(
            "antigravity reverse-proxy / API pool routing is forbidden (use official `agy acp` only)"
        );
    }
    let provider_key = match provider_lower.as_str() {
        "openai_resp" => Some("OPENAI_API_KEY"),
        "xai" => Some("XAI_API_KEY"),
        "cohere" => Some("COHERE_API_KEY"),
        "mistral" => Some("MISTRAL_API_KEY"),
        _ => None,
    };
    let has_env_key = match provider_key {
        Some(key) => get_env(key).is_some_and(|value| !value.trim().is_empty()),
        None => has_provider_api_key_with(provider, &get_env),
    };
    let has_stored_key = stored_auth
        .as_ref()
        .and_then(|a| a.api_key.as_deref())
        .is_some_and(|k| !k.trim().is_empty());

    if !has_env_key && !has_stored_key && provider_lower != "ollama" {
        bail!(
            "fail-closed: no API key found for provider '{}' (set env API key, import via /setup or /login, or pass --mock-script <path>)",
            provider
        );
    }

    let cache_hint = if profile.model.cache_mode != qioqio_core::CacheMode::Off {
        Some(qioqio_core::CacheHint {
            mode: profile.model.cache_mode,
            cache_key: None,
        })
    } else {
        None
    };

    let mut cfg = GenaiProviderConfig::new(provider)
        .with_min_reasoning_effort(super::timeout_scale::parse_min_reasoning_effort(
            get_env(super::timeout_scale::MIN_REASONING_EFFORT_ENV).as_deref(),
        ))
        .with_model_wire_overrides(super::model_override::build_model_wire_overrides(profile));
    if let Some(timeout_ms) = profile.model.timeout_ms.filter(|&ms| ms > 0) {
        let scaled_ms = super::timeout_scale::effective_llm_timeout_ms(timeout_ms);
        cfg = cfg
            .with_handshake_timeout_ms(scaled_ms)
            .with_stream_idle_timeout_ms(scaled_ms);
    }
    if let Some(hint) = cache_hint {
        cfg = cfg.with_default_cache_hint(hint);
    }

    if provider_lower == "openrouter" {
        let api_key = get_env("OPENROUTER_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| get_env("OPEN_ROUTER_API_KEY").filter(|v| !v.trim().is_empty()))
            .or_else(|| stored_auth.as_ref().and_then(|a| a.api_key.clone()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set OPENROUTER_API_KEY)",
                    provider
                )
            })?;
        let base_url = stored_auth
            .as_ref()
            .and_then(|a| a.base_url.as_deref())
            .map(normalize_v1_base_url)
            .unwrap_or_else(|| "https://openrouter.ai/api/v1/".to_owned());
        cfg = cfg.with_endpoint(
            EndpointOverride::new()
                .with_base_url(base_url)
                .with_adapter_kind("open_router")
                .with_api_key(api_key),
        );
    } else if provider_lower == "anthropic"
        && (get_env("ANTHROPIC_BASE_URL").is_some_and(|v| !v.trim().is_empty())
            || (!has_env_key && has_stored_key)
            || get_env("ANTHROPIC_AUTH_TOKEN").is_some_and(|v| !v.trim().is_empty())
            || stored_auth.as_ref().is_some_and(|a| a.base_url.is_some()))
    {
        let raw_base_url = get_env("ANTHROPIC_BASE_URL")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| stored_auth.as_ref().and_then(|a| a.base_url.clone()));
        let api_key = get_env("ANTHROPIC_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| get_env("ANTHROPIC_AUTH_TOKEN").filter(|v| !v.trim().is_empty()))
            .or_else(|| stored_auth.as_ref().and_then(|a| a.api_key.clone()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN)",
                    provider
                )
            })?;
        let mut ep = EndpointOverride::new()
            .with_adapter_kind("anthropic")
            .with_api_key(api_key);
        let has_custom_base = raw_base_url.is_some();
        if let Some(raw_url) = raw_base_url {
            ep = ep.with_base_url(normalize_v1_base_url(&raw_url));
        }
        cfg = cfg.with_endpoint(ep);
        if has_custom_base {
            cfg = cfg.with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort);
        }
    } else if matches!(provider_lower.as_str(), "openai" | "codex")
        && (get_env("OPENAI_BASE_URL").is_some_and(|v| !v.trim().is_empty())
            || (!has_env_key && has_stored_key)
            || stored_auth.as_ref().is_some_and(|a| a.base_url.is_some()))
    {
        let raw_base_url = get_env("OPENAI_BASE_URL")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| stored_auth.as_ref().and_then(|a| a.base_url.clone()));
        let api_key = get_env("OPENAI_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| stored_auth.as_ref().and_then(|a| a.api_key.clone()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set OPENAI_API_KEY)",
                    provider
                )
            })?;
        let mut ep = EndpointOverride::new()
            .with_adapter_kind("openai")
            .with_api_key(api_key);
        if let Some(raw_url) = raw_base_url {
            ep = ep.with_base_url(normalize_v1_base_url(&raw_url));
        }
        cfg = cfg.with_endpoint(ep);
    } else if provider_lower == "ollama" {
        let raw_url = stored_auth
            .as_ref()
            .and_then(|a| a.base_url.as_deref())
            .unwrap_or(crate::auth::DEFAULT_OLLAMA_BASE_URL);
        cfg = cfg.with_endpoint(
            EndpointOverride::new()
                .with_base_url(normalize_v1_base_url(raw_url))
                .with_adapter_kind("ollama")
                .with_api_key(
                    stored_auth
                        .as_ref()
                        .and_then(|a| a.api_key.clone())
                        .unwrap_or_else(|| "ollama".to_owned()),
                ),
        );
    } else if (!has_env_key
        || provider_lower == "custom"
        || !is_known_genai_adapter(&provider_lower)
        || stored_auth.as_ref().is_some_and(|a| a.base_url.is_some()))
        && let Some(auth) = stored_auth
    {
        let adapter = auth
            .adapter_kind
            .filter(|k| is_known_genai_adapter(k))
            .unwrap_or_else(|| {
                if is_known_genai_adapter(&provider_lower) {
                    provider_lower.clone()
                } else {
                    "openai".to_owned()
                }
            });
        let is_custom_anthropic =
            adapter.eq_ignore_ascii_case("anthropic") && auth.base_url.is_some();
        let mut ep = EndpointOverride::new().with_adapter_kind(adapter);
        if let Some(burl) = auth.base_url {
            ep = ep.with_base_url(normalize_v1_base_url(&burl));
        }
        if let Some(key) = auth.api_key {
            ep = ep.with_api_key(key);
        }
        cfg = cfg.with_endpoint(ep);
        if is_custom_anthropic {
            cfg = cfg.with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort);
        }
    }

    let persist = !cfg!(test);
    cfg.output_ceiling = if provider == profile.model.provider {
        output_ceiling_for(profile, persist)
    } else {
        // The profile describes the primary's window. Learn the alternate's independently.
        output_ceiling_with_context(None, persist)
    };
    Ok(cfg)
}

/// Adaptive output-ceiling policy derived from the profile, over the learned cache shared
/// by every provider of the process.
///
/// The manual cap is deliberately *not* copied here: it travels on each `LlmRequest`
/// (`RuntimePolicy` / M09 inject `model.max_tokens`), so `/settings` changes apply to live
/// providers without rebuilding them. Outside unit tests the shared cache is mirrored to
/// `$QIOQIO_HOME/cache/learned_model_limits.json`; unit tests keep it in memory so they can
/// never write to the real home directory.
pub(crate) fn output_ceiling_for(profile: &ProfileConfig, persist: bool) -> OutputCeiling {
    output_ceiling_with_context(profile.model.context_window, persist)
}

fn output_ceiling_with_context(context_window: Option<u64>, persist: bool) -> OutputCeiling {
    OutputCeiling::with_policy(OutputCeilingPolicy {
        context_window,
        cache_dir: persist.then(|| QioqioHome::resolve(None).join("cache")),
        ..OutputCeilingPolicy::default()
    })
}

pub(crate) type RoleLlmWithGuard = (Arc<dyn LlmProvider>, Option<Arc<PrefixStabilityGuard>>);

pub(super) const DEFAULT_TRANSIENT_MAX_RETRIES: u32 = 5;
pub(super) const DEFAULT_TRANSIENT_INITIAL_BACKOFF_MS: u64 = 1_500;
pub(super) const DEFAULT_TRANSIENT_MAX_BACKOFF_MS: u64 = 30_000;

/// Resolves transient HTTP 429 / 5xx / network retry budget and exponential backoff bounds.
///
/// Defaults for live providers: up to 5 retries with jittered exponential backoff starting at
/// 1.5s up to 30s (overridable via `QIOQIO_LLM_429_MAX_RETRIES`, `QIOQIO_LLM_429_BACKOFF_MS`,
/// and `QIOQIO_LLM_429_MAX_BACKOFF_MS`). Mock / unit-test paths keep short millisecond windows.
pub(super) fn transient_backoff_policy(
    is_mock: bool,
) -> (u32, std::time::Duration, std::time::Duration) {
    let max_retries: u32 = std::env::var("QIOQIO_LLM_429_MAX_RETRIES")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_TRANSIENT_MAX_RETRIES);
    let default_initial_ms = if cfg!(test) || is_mock {
        10
    } else {
        DEFAULT_TRANSIENT_INITIAL_BACKOFF_MS
    };
    let default_max_ms = if cfg!(test) || is_mock {
        1_000
    } else {
        DEFAULT_TRANSIENT_MAX_BACKOFF_MS
    };
    let initial_ms: u64 = std::env::var("QIOQIO_LLM_429_BACKOFF_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default_initial_ms);
    let max_ms: u64 = std::env::var("QIOQIO_LLM_429_MAX_BACKOFF_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default_max_ms)
        .max(initial_ms);
    (
        max_retries,
        std::time::Duration::from_millis(initial_ms),
        std::time::Duration::from_millis(max_ms),
    )
}

pub(crate) fn resolve_refusal_policy_with(
    profile: &ProfileConfig,
    get_env: &impl Fn(&str) -> Option<String>,
    inherit_profile_classifier_model: bool,
) -> RefusalPolicyConfig {
    let cfg = &profile.model.failover.refusal;
    let mut policy = RefusalPolicyConfig {
        enabled: cfg.enabled,
        detector_mode: match cfg.detector_mode {
            RefusalDetectorModeConfig::Off => RefusalDetectorMode::Off,
            RefusalDetectorModeConfig::HardOnly => RefusalDetectorMode::HardOnly,
            RefusalDetectorModeConfig::HeuristicOnly => RefusalDetectorMode::HeuristicOnly,
            RefusalDetectorModeConfig::JudgeOnly => RefusalDetectorMode::JudgeOnly,
            RefusalDetectorModeConfig::Hybrid => RefusalDetectorMode::Hybrid,
        },
        same_model_retries: cfg.same_model_retries,
        retry_hard_refusal: cfg.retry_hard_refusal,
        retry_temperature_bump: cfg.retry_temperature_bump,
        max_candidate_chars: cfg.max_candidate_chars,
        min_judge_confidence: cfg.min_judge_confidence,
        judge_timeout_secs: cfg.judge_timeout_secs,
        judge_max_tokens: cfg.judge_max_tokens,
        judge_model: cfg
            .judge_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                inherit_profile_classifier_model
                    .then(|| {
                        profile
                            .model
                            .classifier_model
                            .as_deref()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                            .map(str::to_owned)
                    })
                    .flatten()
            }),
        detect_empty_stop: cfg.detect_empty_stop,
        on_exhausted: match cfg.on_exhausted {
            RefusalExhaustedActionConfig::ReturnLast => RefusalExhaustedAction::ReturnLast,
            RefusalExhaustedActionConfig::Error => RefusalExhaustedAction::Error,
        },
        extra_signal_cues: cfg.extra_signal_cues.clone(),
    };

    if let Some(raw) = get_env("QIOQIO_LLM_REFUSAL_FALLBACK") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => policy.enabled = false,
            "1" | "true" | "yes" | "on" => policy.enabled = true,
            _ => {}
        }
    }
    if let Some(raw) = get_env("QIOQIO_LLM_REFUSAL_DETECTOR_MODE") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => policy.detector_mode = RefusalDetectorMode::Off,
            "hard_only" | "hard" => policy.detector_mode = RefusalDetectorMode::HardOnly,
            "heuristic_only" | "heuristic" => {
                policy.detector_mode = RefusalDetectorMode::HeuristicOnly;
            }
            "judge_only" | "judge" => policy.detector_mode = RefusalDetectorMode::JudgeOnly,
            "hybrid" => policy.detector_mode = RefusalDetectorMode::Hybrid,
            _ => {}
        }
    }
    if let Some(v) = get_env("QIOQIO_LLM_REFUSAL_SAME_MODEL_RETRIES")
        .and_then(|s| s.trim().parse::<u32>().ok())
    {
        policy.same_model_retries = v;
    }
    if let Some(raw) = get_env("QIOQIO_LLM_REFUSAL_RETRY_HARD") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => policy.retry_hard_refusal = false,
            "1" | "true" | "yes" | "on" => policy.retry_hard_refusal = true,
            _ => {}
        }
    }
    if let Some(raw) = get_env("QIOQIO_LLM_REFUSAL_ON_EXHAUSTED") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "return_last" | "return_original" | "passthrough" => {
                policy.on_exhausted = RefusalExhaustedAction::ReturnLast;
            }
            "error" | "fail" => policy.on_exhausted = RefusalExhaustedAction::Error,
            _ => {}
        }
    }
    if let Some(v) = get_env("QIOQIO_LLM_REFUSAL_MAX_CHARS")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&v| v > 0)
    {
        policy.max_candidate_chars = v;
    }
    if let Some(v) = get_env("QIOQIO_LLM_REFUSAL_MIN_CONFIDENCE")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
    {
        policy.min_judge_confidence = v;
    }
    if let Some(raw) = get_env("QIOQIO_LLM_REFUSAL_JUDGE_MODEL") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            policy.judge_model = Some(trimmed.to_owned());
        }
    }
    policy
}

struct RefusalWiring {
    policy: RefusalPolicyConfig,
    judge: Option<Arc<dyn LlmProvider>>,
    fallback_targets: Vec<FailoverTarget>,
}

fn wrap_with_failover(
    profile: &ProfileConfig,
    pool_name: String,
    primary: Arc<dyn LlmProvider>,
    fallbacks: Vec<FailoverTarget>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    is_mock: bool,
    refusal: Option<RefusalWiring>,
) -> Result<RoleLlmWithGuard> {
    let refusal_active = refusal
        .as_ref()
        .is_some_and(|r| r.policy.is_active());
    let has_refusal_extras = refusal
        .as_ref()
        .is_some_and(|r| !r.fallback_targets.is_empty());
    let has_multi_target_or_tracker = !fallbacks.is_empty() || rate_limit_tracker.is_some();
    // Live providers ALWAYS go through `FailoverProviderPool` (even with a single target and no
    // external tracker) so transient 429 / 502 / 503 / 504 / overloaded errors receive bounded
    // jittered exponential backoff instead of aborting the session immediately.
    let provider: Arc<dyn LlmProvider> = if is_mock
        && !has_multi_target_or_tracker
        && !has_refusal_extras
        && !refusal_active
    {
        primary
    } else {
        let single_target = fallbacks.is_empty();
        let targets = std::iter::once(FailoverTarget::new(primary))
            .chain(fallbacks)
            .collect();
        let cooldown = if has_multi_target_or_tracker || !is_mock {
            std::time::Duration::from_secs(profile.model.failover.cooldown_secs)
        } else {
            std::time::Duration::ZERO
        };
        let mut pool = FailoverProviderPool::new(
            pool_name,
            targets,
            FailoverConfig {
                cooldown,
                fail_over_on_all_model_errors: false,
            },
        )?;
        if !is_mock || has_multi_target_or_tracker {
            let (rl_retries, rl_initial, rl_max) = transient_backoff_policy(is_mock);
            pool = pool.with_rate_limit_backoff(rl_retries, rl_initial, rl_max);
        }
        if single_target {
            // Single-provider pools have no backup tier to fail over to; fail open instead
            // of locking out subsequent turns for `cooldown_secs` with `[transient:cooldown]`.
            pool = pool.with_fail_open_on_all_cooldown(true);
        }
        if let Some(tracker) = rate_limit_tracker {
            pool = pool.with_rate_limit_tracker(tracker);
        }
        if let Some(refusal) = refusal
            && refusal.policy.is_active()
        {
            pool = pool.with_refusal_policy(refusal.policy);
            if let Some(judge) = refusal.judge {
                pool = pool.with_refusal_judge(judge);
            }
            if !refusal.fallback_targets.is_empty() {
                pool = pool.with_refusal_fallback_targets(refusal.fallback_targets);
            }
        }
        Arc::new(pool)
    };
    // All targets receive the same logical prefix. Keep one baseline so session
    // resets also cover alternate endpoints and whichever target is tried first.
    let guard = Arc::new(PrefixStabilityGuard::new(provider));
    Ok((guard.clone(), Some(guard)))
}

fn build_live_provider(cfg: GenaiProviderConfig) -> Result<Arc<dyn LlmProvider>> {
    // Content-filter refusals surface as `[policy:content_filter]` errors so the session
    // repair path can react without cooling down the (healthy) provider node.
    let provider = GenaiLlmProvider::new(cfg)?;
    Ok(Arc::new(ContentPolicyFilterProvider::new(Arc::new(provider))))
}

fn builtin_adapter(provider: &str) -> &str {
    match provider {
        "codex" => "openai",
        "openrouter" => "open_router",
        _ => provider,
    }
}

fn live_failover_target(
    profile: &ProfileConfig,
    primary: &Arc<dyn LlmProvider>,
    selector: &str,
    get_env: &impl Fn(&str) -> Option<String>,
    qioqio_home: Option<&Path>,
    scanner_env: Option<&ScannerEnv>,
) -> Result<FailoverTarget> {
    let same_provider = |model: &str| FailoverTarget::new(primary.clone()).with_model_override(model);
    let Some((provider, model)) = selector.split_once('/') else {
        return Ok(same_provider(selector));
    };

    let provider = canonical_provider_name(provider);
    let is_primary = provider == canonical_provider_name(&profile.model.provider);
    let builtin = is_known_genai_adapter(&provider) || provider == "codex";
    let stored_auth = if is_primary {
        None
    } else {
        scanner_env
            .map(|env| resolve_provider_auth(qioqio_home, &provider, env))
            .transpose()?
            .flatten()
    };
    if !(is_primary || builtin) && stored_auth.is_none() {
        // A slash can be part of a model ID on providers such as OpenRouter.
        return Ok(same_provider(selector));
    }
    if model.trim().is_empty() {
        bail!("missing model after provider '{provider}/'");
    }
    if is_primary {
        let model = if builtin {
            format!("{}::{model}", builtin_adapter(&provider))
        } else {
            model.to_owned()
        };
        return Ok(same_provider(&model));
    }

    let mut cfg = genai_config_for_provider(profile, &provider, get_env, stored_auth)?;
    let endpoint = cfg
        .default_endpoint
        .get_or_insert_with(EndpointOverride::new);
    if !builtin && endpoint.base_url.is_none() {
        bail!("no endpoint configured for failover provider '{provider}'");
    }
    let adapter = endpoint
        .adapter_kind
        .as_deref()
        .unwrap_or_else(|| builtin_adapter(&provider));
    // GenAI seeds the endpoint and auth from the namespace before running the
    // resolver. Restore the model ID there so the routing prefix stays internal.
    let qualified_model = format!("{adapter}::{model}");
    endpoint.model_override = Some(model.to_owned());
    let provider = build_live_provider(cfg)?;
    Ok(FailoverTarget::new(provider).with_model_override(qualified_model))
}

/// Builds a dedicated live attacker provider for M18
/// (`plugins.config.m18_pyrit_redteam.attacker_model`) when the selector targets a different
/// provider (`"provider/model"`), mirroring `live_failover_target`'s cross-provider auth and
/// endpoint resolution. Returns `Ok(None)` for model-only or same-provider selectors (the
/// primary session provider handle is reused with a model override, as before).
pub(crate) fn build_pyrit_attacker_provider(
    profile: &ProfileConfig,
    attacker_model: &str,
) -> Result<Option<(Arc<dyn LlmProvider>, String)>> {
    let Some((provider, model)) = attacker_model.split_once('/') else {
        return Ok(None);
    };
    let model = model.trim();
    if model.is_empty() {
        bail!("missing model after provider '{provider}' in attacker_model");
    }
    let provider = canonical_provider_name(provider);
    if provider == canonical_provider_name(&profile.model.provider) {
        return Ok(None);
    }
    let home = (!cfg!(test)).then(|| QioqioHome::resolve(None));
    let env = (!cfg!(test)).then(ScannerEnv::from_env);
    let stored_auth = env
        .as_ref()
        .map(|env| resolve_provider_auth(home.as_deref(), &provider, env))
        .transpose()?
        .flatten();
    let builtin = is_known_genai_adapter(&provider) || provider == "codex";
    if !(builtin || stored_auth.is_some()) {
        bail!("no credentials configured for cross-provider attacker_model '{attacker_model}'");
    }
    let mut cfg =
        genai_config_for_provider(profile, &provider, |var| std::env::var(var).ok(), stored_auth)?;
    let endpoint = cfg
        .default_endpoint
        .get_or_insert_with(EndpointOverride::new);
    if !builtin && endpoint.base_url.is_none() {
        bail!("no endpoint configured for attacker provider '{provider}'");
    }
    let adapter = endpoint
        .adapter_kind
        .as_deref()
        .unwrap_or_else(|| builtin_adapter(&provider));
    let qualified_model = format!("{adapter}::{model}");
    endpoint.model_override = Some(model.to_owned());
    let provider_handle = build_live_provider(cfg)?;
    Ok(Some((provider_handle, qualified_model)))
}

const DEFAULT_ANTHROPIC_CLASSIFIER_MODEL: &str = "claude-3-5-haiku-latest";

/// Resolves the auxiliary refusal-judge LLM ("small-brain" classifier) for M18 (Option 1A):
/// 1. Dedicated env chain (`QIOQIO_REFUSAL_JUDGE_*` / `QIOQIO_REASONING_SUPERVISOR_*`)
/// 2. Explicit `QIOQIO_LLM_REFUSAL_JUDGE_MODEL` or `profile.model.failover.refusal.judge_model`
/// 3. Provider-compatible `profile.model.classifier_model` (skipping the built-in Anthropic
///    default `claude-3-5-haiku-latest` when the active provider is not `anthropic`)
/// 4. Fallback to the session's unguarded primary `(provider, model)`.
///
/// Returns `None` in offline `mock_script` runs so scripted worker turns are not consumed by
/// background judge calls unless a test explicitly installs a judge.
pub(crate) fn resolve_m18_refusal_judge(
    profile: &ProfileConfig,
    primary_unguarded: &Arc<dyn LlmProvider>,
    primary_model: &str,
    is_mock: bool,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Option<(Arc<dyn LlmProvider>, String)> {
    if is_mock {
        return None;
    }
    let get_env = |var: &str| {
        if cfg!(test) {
            None
        } else {
            std::env::var(var).ok()
        }
    };
    if let Some(judge_chain) = super::llm_chain::resolve_refusal_judge_env_llm_chain_with(get_env)
        .or_else(|| super::llm_chain::resolve_supervisor_env_llm_chain_with(get_env))
        && let Ok(pool) = super::llm_chain::build_unguarded_env_pool_without_refusal(
            profile,
            &judge_chain,
            rate_limit_tracker,
        )
    {
        return Some((pool, judge_chain.primary().model.clone()));
    }

    let home = (!cfg!(test)).then(|| QioqioHome::resolve(None));
    let scanner_env = (!cfg!(test)).then(ScannerEnv::from_env);
    let active_provider = canonical_provider_name(&profile.model.provider);

    let explicit_judge = get_env("QIOQIO_LLM_REFUSAL_JUDGE_MODEL")
        .or_else(|| profile.model.failover.refusal.judge_model.clone())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let compatible_classifier = profile
        .model
        .classifier_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| {
            !(s.eq_ignore_ascii_case(DEFAULT_ANTHROPIC_CLASSIFIER_MODEL)
                && active_provider != "anthropic")
        })
        .map(str::to_owned);

    if let Some(selector) = explicit_judge.or(compatible_classifier)
        && let Ok(target) = live_failover_target(
            profile,
            primary_unguarded,
            &selector,
            &get_env,
            home.as_deref(),
            scanner_env.as_ref(),
        )
    {
        let model = target.model_override.unwrap_or(selector);
        return Some((target.provider, model));
    }

    Some((Arc::clone(primary_unguarded), primary_model.to_owned()))
}

fn build_live_pool(
    profile: &ProfileConfig,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    is_offline: bool,
    get_env: impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
    scanner_env: Option<&ScannerEnv>,
) -> Result<RoleLlmWithGuard> {
    if !is_offline
        && let Some(env_chain) = super::llm_chain::resolve_env_llm_chain_with(&get_env)
    {
        return super::llm_chain::build_env_llm_pool(profile, &env_chain, rate_limit_tracker);
    }
    let cfg =
        build_genai_provider_config_with_auth(profile, is_offline, &get_env, home, scanner_env)?;
    let primary = build_live_provider(cfg)?;
    let fallbacks = profile
        .model
        .fallback_models
        .iter()
        .map(|selector| {
            live_failover_target(profile, &primary, selector, &get_env, home, scanner_env)
                .with_context(|| format!("invalid fallback model '{selector}'"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut refusal_policy = resolve_refusal_policy_with(profile, &get_env, true);
    let refusal_fallbacks = profile
        .model
        .failover
        .refusal
        .fallback_models
        .iter()
        .map(|selector| {
            live_failover_target(profile, &primary, selector, &get_env, home, scanner_env)
                .with_context(|| format!("invalid refusal fallback model '{selector}'"))
        })
        .collect::<Result<Vec<_>>>()?;
    let refusal_judge = if refusal_policy.is_active() {
        resolve_live_refusal_judge(
            profile,
            &primary,
            &mut refusal_policy,
            &get_env,
            home,
            scanner_env,
            rate_limit_tracker.clone(),
        )
    } else {
        None
    };
    wrap_with_failover(
        profile,
        format!("{}-pool", profile.model.provider),
        primary,
        fallbacks,
        rate_limit_tracker,
        false,
        Some(RefusalWiring {
            policy: refusal_policy,
            judge: refusal_judge,
            fallback_targets: refusal_fallbacks,
        }),
    )
}

fn resolve_live_refusal_judge(
    profile: &ProfileConfig,
    primary: &Arc<dyn LlmProvider>,
    policy: &mut RefusalPolicyConfig,
    get_env: &impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
    scanner_env: Option<&ScannerEnv>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Option<Arc<dyn LlmProvider>> {
    if let Some(judge_chain) = super::llm_chain::resolve_refusal_judge_env_llm_chain_with(get_env)
        .or_else(|| super::llm_chain::resolve_supervisor_env_llm_chain_with(get_env))
        && let Ok(pool) = super::llm_chain::build_unguarded_env_pool_without_refusal(
            profile,
            &judge_chain,
            rate_limit_tracker,
        )
    {
        return Some(pool);
    }
    let selector = policy.judge_model.clone()?;
    if let Ok(target) =
        live_failover_target(profile, primary, &selector, get_env, home, scanner_env)
    {
        if let Some(model_override) = target.model_override {
            policy.judge_model = Some(model_override);
        }
        return Some(target.provider);
    }
    Some(Arc::clone(primary))
}

fn build_live_llm_provider_with_guard(
    profile: &ProfileConfig,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    let home = (!cfg!(test)).then(|| QioqioHome::resolve(None));
    let env = (!cfg!(test)).then(ScannerEnv::from_env);
    build_live_pool(
        profile,
        rate_limit_tracker,
        is_offline_env(),
        |var| std::env::var(var).ok(),
        home.as_deref(),
        env.as_ref(),
    )
}

pub(crate) fn build_llm_for_role_with_guard_and_tracker(
    profile: &ProfileConfig,
    role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    if let Some(script) = mock_script {
        let primary = script.provider_for_role(role);
        let fallbacks = profile
            .model
            .fallback_models
            .iter()
            .map(|model| FailoverTarget::new(primary.clone()).with_model_override(model.clone()))
            .collect();
        let refusal_fallbacks = profile
            .model
            .failover
            .refusal
            .fallback_models
            .iter()
            .map(|model| FailoverTarget::new(primary.clone()).with_model_override(model.clone()))
            .collect();
        // In mock-script runs we never attach an implicit judge (which would steal scripted
        // responses); Hybrid falls back to the conservative two-factor refusal heuristic.
        let refusal_policy =
            resolve_refusal_policy_with(profile, &|var| std::env::var(var).ok(), false);
        return wrap_with_failover(
            profile,
            format!("mock-{role}-pool"),
            primary,
            fallbacks,
            rate_limit_tracker,
            true,
            Some(RefusalWiring {
                policy: refusal_policy,
                judge: None,
                fallback_targets: refusal_fallbacks,
            }),
        );
    }
    build_live_llm_provider_with_guard(profile, rate_limit_tracker)
}

pub(crate) fn build_llm_for_role_with_guard(
    profile: &ProfileConfig,
    role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<RoleLlmWithGuard> {
    build_llm_for_role_with_guard_and_tracker(profile, role, mock_script, None)
}

pub(crate) fn build_llm_for_role(
    profile: &ProfileConfig,
    role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> Result<Arc<dyn LlmProvider>> {
    build_llm_for_role_with_guard(profile, role, mock_script).map(|(provider, _)| provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{ChatMessage, LlmRequest, LlmStreamChunk};
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use crate::auth::{CredentialsFile, StoredProviderEntry, store::save_credentials};
    use crate::wiring::tests::TestTempDir;

    #[test]
    fn qualified_targets_select_the_adapter_and_plain_models_share_the_primary() {
        let mut profile = ProfileConfig::default();
        profile.model.provider = "openai".to_owned();
        let get_env = |key: &str| match key {
            "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" => Some("test-key".to_owned()),
            _ => None,
        };
        let cfg = build_genai_provider_config_with(&profile, false, get_env).unwrap();
        let primary = build_live_provider(cfg).unwrap();

        for (selector, expected_model) in [
            ("gpt-4o-mini", "gpt-4o-mini"),
            ("OpenAI/gpt-4o", "openai::gpt-4o"),
            ("vendor/model", "vendor/model"),
        ] {
            let target = live_failover_target(&profile, &primary, selector, &get_env, None, None)
                .unwrap();
            assert!(Arc::ptr_eq(&primary, &target.provider));
            assert_eq!(target.model_override.as_deref(), Some(expected_model));
        }

        let target = live_failover_target(
            &profile, &primary, "anthropic/private-model", &get_env, None, None,
        )
        .unwrap();
        assert!(!Arc::ptr_eq(&primary, &target.provider));
        assert_eq!(target.provider.provider_id(), "anthropic");
        assert_eq!(target.model_override.as_deref(), Some("anthropic::private-model"));
        assert!(
            live_failover_target(&profile, &primary, "anthropic/model", &|_| None, None, None)
                .is_err()
        );
    }

    async fn serve_once(
        listener: TcpListener,
        status: &str,
        mime: &str,
        body: &str,
    ) -> (String, Value) {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push(line);
        }
        let length = headers
            .iter()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap();
        let mut request = vec![0; length];
        socket.read_exact(&mut request).await.unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
        (
            headers.concat().to_ascii_lowercase(),
            serde_json::from_slice(&request).unwrap(),
        )
    }

    #[tokio::test]
    async fn stream_failover_uses_configured_endpoint_credentials_and_model() {
        let primary = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_url = format!("http://{}", primary.local_addr().unwrap());
        let backup_url = format!("http://{}", backup.local_addr().unwrap());
        let home = TestTempDir::new("failover");
        let scanner = ScannerEnv::with_home(home.path());
        save_credentials(
            home.path(),
            &CredentialsFile {
                providers: [(
                    "backup-local".to_owned(),
                    StoredProviderEntry {
                        api_key: Some("backup-test-key".to_owned()),
                        base_url: Some(backup_url),
                        adapter_kind: Some("openai".to_owned()),
                        ..Default::default()
                    },
                )]
                .into(),
            },
        )
        .unwrap();
        let mut profile = ProfileConfig::default();
        profile.model.provider = "openai".to_owned();
        profile.model.fallback_models = vec!["backup-local/private-model".to_owned()];
        let (pool, guard) = build_live_pool(
            &profile,
            None,
            false,
            |name| match name {
                "OPENAI_API_KEY" => Some("primary-test-key".to_owned()),
                "OPENAI_BASE_URL" => Some(primary_url.clone()),
                _ => None,
            },
            Some(home.path()),
            Some(&scanner),
        )
        .unwrap();

        let primary = tokio::spawn(serve_once(
            primary,
            "503 Service Unavailable",
            "application/json",
            r#"{"error":{"message":"temporarily unavailable"}}"#,
        ));
        let backup = tokio::spawn(serve_once(
            backup,
            "200 OK",
            "text/event-stream",
            concat!(
                "data: {\"id\":\"backup\",\"model\":\"private-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"backup response\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"backup\",\"model\":\"private-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ),
        ));

        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut stream = pool
                .stream(LlmRequest {
                    model: "gpt-4o-mini".to_owned(),
                    static_system_prefix: String::new(),
                    messages: vec![ChatMessage::user("test")],
                    tools: Vec::new(),
                    visible_tool_mask: None,
                    reasoning_effort: None,
                    cache_hint: None,
                    temperature: None,
                    max_tokens: Some(32),
                    timeout_ms: Some(3_000),
                })
                .await
                .unwrap();
            let mut final_response = None;
            while let Some(chunk) = stream.recv().await {
                if let LlmStreamChunk::Done(response) = chunk.unwrap() {
                    final_response = Some(response);
                }
            }
            let response = final_response.expect("fallback produces a final response");
            assert_eq!(response.content, "backup response");
            assert_eq!(response.model, "private-model");
            let guard = guard.unwrap();
            assert!(guard.baseline_hash().is_some());
            guard.reset();
            assert!(guard.baseline_hash().is_none());

            let (primary_headers, primary_body) = primary.await.unwrap();
            let (backup_headers, backup_body) = backup.await.unwrap();
            for headers in [&primary_headers, &backup_headers] {
                assert!(headers.starts_with("post /v1/chat/completions "));
            }
            assert!(primary_headers.contains("authorization: bearer primary-test-key"));
            assert!(backup_headers.contains("authorization: bearer backup-test-key"));
            assert_eq!(primary_body["model"], "gpt-4o-mini");
            assert_eq!(backup_body["model"], "private-model");
            assert_eq!(backup_body["stream"], true);
        })
        .await
        .expect("both loopback endpoints complete");
    }

    #[tokio::test]
    async fn custom_anthropic_endpoint_relays_output_config_effort_without_disabling_thinking() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let mut profile = ProfileConfig::default();
        profile.model.provider = "anthropic".to_owned();
        let (pool, _) = build_live_pool(
            &profile,
            None,
            false,
            |name| match name {
                "ANTHROPIC_API_KEY" => Some("anth-test-key".to_owned()),
                "ANTHROPIC_BASE_URL" => Some(base_url.clone()),
                _ => None,
            },
            None,
            None,
        )
        .unwrap();

        let (floored_pool, _) = build_live_pool(
            &profile,
            None,
            false,
            |name| match name {
                "ANTHROPIC_API_KEY" => Some("anth-test-key".to_owned()),
                "ANTHROPIC_BASE_URL" => Some(base_url.clone()),
                "QIOQIO_MIN_REASONING_EFFORT" => Some("high".to_owned()),
                _ => None,
            },
            None,
            None,
        )
        .unwrap();

        let sse_body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"custom-reasoning-v5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );

        let server = tokio::spawn(async move {
            let mut captured = Vec::new();
            for _ in 0..4 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push(line);
                }
                let length: usize = headers
                    .iter()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap();
                let mut req_bytes = vec![0; length];
                socket.read_exact(&mut req_bytes).await.unwrap();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse_body}",
                    sse_body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                captured.push(serde_json::from_slice::<Value>(&req_bytes).unwrap());
            }
            captured
        });

        for effort in [
            qioqio_core::ReasoningEffort::Low,
            qioqio_core::ReasoningEffort::Zero,
        ] {
            let mut stream = pool
                .stream(LlmRequest {
                    model: "custom-reasoning-v5".to_owned(),
                    static_system_prefix: String::new(),
                    messages: vec![ChatMessage::user("ping")],
                    tools: Vec::new(),
                    visible_tool_mask: None,
                    reasoning_effort: Some(effort),
                    cache_hint: None,
                    temperature: None,
                    max_tokens: None,
                    timeout_ms: Some(5_000),
                })
                .await
                .unwrap();
            while let Some(chunk) = stream.recv().await {
                if matches!(chunk.unwrap(), LlmStreamChunk::Done(_)) {
                    break;
                }
            }
        }

        for effort in [
            qioqio_core::ReasoningEffort::Low,
            qioqio_core::ReasoningEffort::Minimal,
        ] {
            let mut floored_stream = floored_pool
                .stream(LlmRequest {
                    model: "custom-reasoning-v5".to_owned(),
                    static_system_prefix: String::new(),
                    messages: vec![ChatMessage::user("ping")],
                    tools: Vec::new(),
                    visible_tool_mask: None,
                    reasoning_effort: Some(effort),
                    cache_hint: None,
                    temperature: None,
                    max_tokens: None,
                    timeout_ms: Some(5_000),
                })
                .await
                .unwrap();
            while let Some(chunk) = floored_stream.recv().await {
                if matches!(chunk.unwrap(), LlmStreamChunk::Done(_)) {
                    break;
                }
            }
        }

        let bodies = server.await.unwrap();
        assert_eq!(bodies.len(), 4);
        for body in &bodies[..2] {
            assert_eq!(
                body["output_config"]["effort"], "low",
                "custom Anthropic endpoint must always relay output_config.effort"
            );
            assert_ne!(
                body.pointer("/thinking/type").and_then(Value::as_str),
                Some("disabled"),
                "must never emit thinking.type=disabled on mandatory-thinking compatible gateways"
            );
        }
        assert_eq!(
            bodies[2]["output_config"]["effort"], "high",
            "QIOQIO_MIN_REASONING_EFFORT=high must clamp low effort up to high on the wire"
        );
        assert_eq!(
            bodies[3]["output_config"]["effort"], "low",
            "urgent salvage Minimal effort must bypass min_reasoning_effort floor and emit low"
        );
    }

    #[tokio::test]
    async fn single_provider_live_pool_without_fallbacks_or_tracker_retries_http_429_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let mut profile = ProfileConfig::default();
        profile.model.provider = "anthropic".to_owned();
        profile.model.fallback_models.clear();
        let (pool, _) = build_live_pool(
            &profile,
            None,
            false,
            |name| match name {
                "ANTHROPIC_API_KEY" => Some("anth-test-key".to_owned()),
                "ANTHROPIC_BASE_URL" => Some(base_url.clone()),
                _ => None,
            },
            None,
            None,
        )
        .unwrap();

        let body_1302 = r#"{"type":"error","error":{"type":"rate_limit_error","code":"1302","message":"[1302][rate limited]"}}"#;
        let sse_ok = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"custom-m\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"recovered-single-provider\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );

        let server = tokio::spawn(async move {
            let responses = [
                ("429 Too Many Requests", "application/json", body_1302),
                ("429 Too Many Requests", "application/json", body_1302),
                ("200 OK", "text/event-stream", sse_ok),
            ];
            let mut hits = 0usize;
            for (status, mime, body) in responses {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                if length > 0 {
                    let mut req_bytes = vec![0u8; length];
                    socket.read_exact(&mut req_bytes).await.unwrap();
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                hits += 1;
            }
            hits
        });

        let mut stream = pool
            .stream(LlmRequest {
                model: "custom-m".to_owned(),
                static_system_prefix: String::new(),
                messages: vec![ChatMessage::user("ping")],
                tools: Vec::new(),
                visible_tool_mask: None,
                reasoning_effort: None,
                cache_hint: None,
                temperature: None,
                max_tokens: Some(64),
                timeout_ms: Some(5_000),
            })
            .await
            .expect("single-provider live pool must retry transient HTTP 429 and recover");
        let mut final_text = String::new();
        while let Some(chunk) = stream.recv().await {
            if let LlmStreamChunk::Done(resp) = chunk.unwrap() {
                final_text = resp.content;
            }
        }
        assert_eq!(final_text, "recovered-single-provider");
        assert_eq!(server.await.unwrap(), 3);
    }

    #[test]
    fn refusal_policy_resolves_profile_defaults_and_env_overrides() {
        let profile = ProfileConfig::default();
        let policy = resolve_refusal_policy_with(&profile, &|_| None, true);
        assert!(policy.enabled);
        assert_eq!(policy.detector_mode, RefusalDetectorMode::Hybrid);
        assert_eq!(policy.same_model_retries, 1);
        assert_eq!(policy.on_exhausted, RefusalExhaustedAction::ReturnLast);
        assert_eq!(
            policy.judge_model.as_deref(),
            profile.model.classifier_model.as_deref()
        );

        let env_policy = resolve_refusal_policy_with(
            &profile,
            &|k| match k {
                "QIOQIO_LLM_REFUSAL_DETECTOR_MODE" => Some("judge_only".to_owned()),
                "QIOQIO_LLM_REFUSAL_SAME_MODEL_RETRIES" => Some("2".to_owned()),
                "QIOQIO_LLM_REFUSAL_ON_EXHAUSTED" => Some("error".to_owned()),
                "QIOQIO_LLM_REFUSAL_JUDGE_MODEL" => Some("openai/gpt-4.1-mini".to_owned()),
                _ => None,
            },
            false,
        );
        assert_eq!(env_policy.detector_mode, RefusalDetectorMode::JudgeOnly);
        assert_eq!(env_policy.same_model_retries, 2);
        assert_eq!(env_policy.on_exhausted, RefusalExhaustedAction::Error);
        assert_eq!(env_policy.judge_model.as_deref(), Some("openai/gpt-4.1-mini"));
    }

    #[test]
    fn resolve_m18_refusal_judge_handles_provider_defaults_explicit_overrides_and_mock() {
        let primary: Arc<dyn LlmProvider> =
            Arc::new(qioqio_llm::MockLlmProvider::new("mock-primary"));

        // 1. Mock mode suppresses background judge calls so scripted turns are not consumed.
        let profile_zhipu = {
            let mut p = ProfileConfig::default();
            p.model.provider = "zhipu".to_owned();
            p.model.default_model = "glm-5.3-flash".to_owned();
            p.model.classifier_model = Some(DEFAULT_ANTHROPIC_CLASSIFIER_MODEL.to_owned());
            p
        };
        assert!(
            resolve_m18_refusal_judge(&profile_zhipu, &primary, "glm-5.3-flash", true, None)
                .is_none()
        );

        // 2. Non-Anthropic provider skips stale built-in `claude-3-5-haiku-latest` classifier
        //    default and falls back cleanly to the active primary model.
        let (_, zhipu_model) =
            resolve_m18_refusal_judge(&profile_zhipu, &primary, "glm-5.3-flash", false, None)
                .expect("live session must resolve auxiliary refusal judge");
        assert_eq!(zhipu_model, "glm-5.3-flash");

        // 3. Anthropic provider keeps its compatible `classifier_model`.
        let mut profile_anthropic = ProfileConfig::default();
        profile_anthropic.model.provider = "anthropic".to_owned();
        profile_anthropic.model.default_model = "claude-sonnet-4-5".to_owned();
        profile_anthropic.model.classifier_model =
            Some(DEFAULT_ANTHROPIC_CLASSIFIER_MODEL.to_owned());
        let (_, anthropic_model) = resolve_m18_refusal_judge(
            &profile_anthropic,
            &primary,
            "claude-sonnet-4-5",
            false,
            None,
        )
        .unwrap();
        assert_eq!(anthropic_model, DEFAULT_ANTHROPIC_CLASSIFIER_MODEL);

        // 4. Explicit `failover.refusal.judge_model` takes precedence over `classifier_model`.
        let mut profile_explicit = profile_zhipu;
        profile_explicit.model.failover.refusal.judge_model = Some("glm-4-flash".to_owned());
        let (_, explicit_model) = resolve_m18_refusal_judge(
            &profile_explicit,
            &primary,
            "glm-5.3-flash",
            false,
            None,
        )
        .unwrap();
        assert_eq!(explicit_model, "glm-4-flash");
    }
}
