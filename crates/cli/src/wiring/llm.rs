use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use qioqio_core::LlmProvider;
use qioqio_llm::{
    ContentPolicyFilterProvider, EndpointOverride, FailoverConfig, FailoverProviderPool,
    FailoverTarget, GenaiLlmProvider, GenaiProviderConfig, OutputCeiling, OutputCeilingPolicy,
    PrefixStabilityGuard, RateLimitTracker,
};
use qioqio_profiles::{ProfileConfig, QioqioHome};

use crate::auth::is_known_genai_adapter;
use crate::auth::scanner::ScannerEnv;
use crate::auth::store::resolve_provider_auth;
use crate::mock_script::ScriptedMockLlm;
use super::profile::{has_provider_api_key_with, is_offline_env, normalize_v1_base_url};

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

    let provider_lower = profile.model.provider.trim().to_ascii_lowercase();
    let has_env_key = has_provider_api_key_with(&profile.model.provider, &get_env);
    let stored_auth = if let (Some(home), Some(env)) = (qioqio_home, scanner_env) {
        resolve_provider_auth(Some(home), &profile.model.provider, env)?
    } else if let Some(env) = scanner_env {
        resolve_provider_auth(None, &profile.model.provider, env)?
    } else {
        None
    };
    let has_stored_key = stored_auth
        .as_ref()
        .and_then(|a| a.api_key.as_deref())
        .is_some_and(|k| !k.trim().is_empty());

    if !has_env_key && !has_stored_key && provider_lower != "ollama" {
        bail!(
            "fail-closed: no API key found for provider '{}' (set env API key, import via /setup or /login, or pass --mock-script <path>)",
            profile.model.provider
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

    let mut cfg = GenaiProviderConfig::new(profile.model.provider.clone());
    if let Some(hint) = cache_hint {
        cfg = cfg.with_default_cache_hint(hint);
    }

    if matches!(provider_lower.as_str(), "openrouter" | "open_router") {
        let api_key = get_env("OPENROUTER_API_KEY")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| get_env("OPEN_ROUTER_API_KEY").filter(|v| !v.trim().is_empty()))
            .or_else(|| stored_auth.as_ref().and_then(|a| a.api_key.clone()))
            .ok_or_else(|| {
                anyhow!(
                    "fail-closed: no API key environment variable found for provider '{}' (set OPENROUTER_API_KEY)",
                    profile.model.provider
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
                    profile.model.provider
                )
            })?;
        let mut ep = EndpointOverride::new()
            .with_adapter_kind("anthropic")
            .with_api_key(api_key);
        if let Some(raw_url) = raw_base_url {
            ep = ep.with_base_url(normalize_v1_base_url(&raw_url));
        }
        cfg = cfg.with_endpoint(ep);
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
                    profile.model.provider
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
        let mut ep = EndpointOverride::new().with_adapter_kind(adapter);
        if let Some(burl) = auth.base_url {
            ep = ep.with_base_url(normalize_v1_base_url(&burl));
        }
        if let Some(key) = auth.api_key {
            ep = ep.with_api_key(key);
        }
        cfg = cfg.with_endpoint(ep);
    }

    cfg.output_ceiling = output_ceiling_for(profile, !cfg!(test));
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
    OutputCeiling::with_policy(OutputCeilingPolicy {
        context_window: profile.model.context_window,
        cache_dir: persist.then(|| QioqioHome::resolve(None).join("cache")),
        ..OutputCeilingPolicy::default()
    })
}

pub(crate) type RoleLlmWithGuard = (Arc<dyn LlmProvider>, Option<Arc<PrefixStabilityGuard>>);

fn wrap_with_failover(
    profile: &ProfileConfig,
    pool_name: String,
    guard: Arc<PrefixStabilityGuard>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    let primary: Arc<dyn LlmProvider> = Arc::clone(&guard) as Arc<dyn LlmProvider>;
    if profile.model.fallback_models.is_empty() && rate_limit_tracker.is_none() {
        return Ok((primary, Some(guard)));
    }

    let mut targets = vec![FailoverTarget::new(Arc::clone(&primary))];
    for fb_model in &profile.model.fallback_models {
        targets.push(
            FailoverTarget::new(Arc::clone(&primary)).with_model_override(fb_model.clone()),
        );
    }
    let mut pool = FailoverProviderPool::new(
        pool_name,
        targets,
        FailoverConfig {
            cooldown: std::time::Duration::from_secs(profile.model.failover.cooldown_secs),
            fail_over_on_all_model_errors: false,
        },
    )?;
    if let Some(tracker) = rate_limit_tracker {
        pool = pool.with_rate_limit_tracker(tracker);
    }
    Ok((Arc::new(pool), Some(guard)))
}

fn build_live_llm_provider_with_guard(
    profile: &ProfileConfig,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    let cfg = if cfg!(test) {
        build_genai_provider_config_with(profile, is_offline_env(), |var| {
            std::env::var(var).ok()
        })?
    } else {
        let home = QioqioHome::resolve(None);
        let env = ScannerEnv::from_env();
        build_genai_provider_config_with_auth(
            profile,
            is_offline_env(),
            |var| std::env::var(var).ok(),
            Some(&home),
            Some(&env),
        )?
    };
    // Content-filter refusals surface as `[policy:content_filter]` errors so the session
    // repair path can react without cooling down the (healthy) provider node.
    let base: Arc<dyn LlmProvider> = Arc::new(ContentPolicyFilterProvider::new(Arc::new(
        GenaiLlmProvider::new(cfg)?,
    )));
    let guard = Arc::new(PrefixStabilityGuard::new(base));
    wrap_with_failover(
        profile,
        format!("{}-pool", profile.model.provider),
        guard,
        rate_limit_tracker,
    )
}

pub(crate) fn build_llm_for_role_with_guard_and_tracker(
    profile: &ProfileConfig,
    role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    if let Some(script) = mock_script {
        let base = script.provider_for_role(role);
        let guard = Arc::new(PrefixStabilityGuard::new(base));
        return wrap_with_failover(profile, format!("mock-{role}-pool"), guard, rate_limit_tracker);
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
