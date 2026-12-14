//! Generic environment-driven multi-tier LLM failover chain (`QIOQIO_LLM_*`).
//!
//! Allows any headless or containerized `qioqio-harness` invocation to declare up to three
//! heterogeneous endpoints (primary -> fallback -> last_resort), each with its own base URL,
//! wire protocol (`anthropic` or `openai`), model ID, and API key, with configurable
//! per-tier handshake timeout, stream idle timeout, and consecutive-failure circuit breaker.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Result;
use qioqio_core::LlmProvider;
use qioqio_llm::{
    AnthropicEffortRelayMode, ContentPolicyFilterProvider, EndpointOverride, FailoverConfig,
    FailoverProviderPool, FailoverTarget, GenaiLlmProvider, GenaiProviderConfig,
    PrefixStabilityGuard, RateLimitTracker,
};
use qioqio_profiles::ProfileConfig;

use super::llm::{RoleLlmWithGuard, output_ceiling_for};
use super::profile::normalize_v1_base_url;

pub const DEFAULT_TIER_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_STREAM_IDLE_MS: u64 = 120_000;
pub const DEFAULT_BREAKER_THRESHOLD: u32 = 3;
pub const DEFAULT_BREAKER_COOLDOWN_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvLlmProtocol {
    Anthropic,
    OpenAi,
}

impl EnvLlmProtocol {
    pub fn adapter_kind(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
        }
    }

    fn parse(raw: Option<&str>, fallback: Self) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("openai") => Self::OpenAi,
            Some("anthropic") => Self::Anthropic,
            _ => fallback,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLlmTier {
    pub label: &'static str,
    pub protocol: EnvLlmProtocol,
    pub url: String,
    pub model: String,
    pub api_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLlmChainSpec {
    pub tiers: Vec<EnvLlmTier>,
    pub tier_timeout_ms: u64,
    pub stream_idle_ms: u64,
    pub breaker_threshold: u32,
    pub breaker_cooldown_ms: u64,
}

impl EnvLlmChainSpec {
    pub fn primary(&self) -> &EnvLlmTier {
        &self.tiers[0]
    }

    pub fn secret_literals(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        for tier in &self.tiers {
            if let Some(key) = &tier.api_key
                && key.len() >= 8
                && !secrets.contains(key)
            {
                secrets.push(key.clone());
            }
        }
        secrets
    }
}

fn non_empty(get_env: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    get_env(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_u64_env(get_env: &impl Fn(&str) -> Option<String>, key: &str, default: u64) -> u64 {
    non_empty(get_env, key)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

fn parse_u32_env(get_env: &impl Fn(&str) -> Option<String>, key: &str, default: u32) -> u32 {
    non_empty(get_env, key)
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

fn is_truthy(get_env: &impl Fn(&str) -> Option<String>, key: &str) -> bool {
    non_empty(get_env, key).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn read_tier(
    get_env: &impl Fn(&str) -> Option<String>,
    prefix: &str,
    label: &'static str,
    default_protocol: EnvLlmProtocol,
) -> Option<EnvLlmTier> {
    let url = non_empty(get_env, &format!("{prefix}_URL"))?;
    let model = non_empty(get_env, &format!("{prefix}_MODEL"))?;
    let proto_raw = non_empty(get_env, &format!("{prefix}_PROTOCOL"));
    let protocol = EnvLlmProtocol::parse(proto_raw.as_deref(), default_protocol);
    let api_key = non_empty(get_env, &format!("{prefix}_KEY"));
    Some(EnvLlmTier {
        label,
        protocol,
        url,
        model,
        api_key,
    })
}

/// Resolves an optional multi-tier chain from `QIOQIO_LLM_*` environment variables.
///
/// Returns `None` when none of primary, fallback, or last-resort tiers are configured,
/// leaving standard profile / credential-store resolution untouched.
pub fn resolve_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let primary = read_tier(&get_env, "QIOQIO_LLM", "primary", EnvLlmProtocol::Anthropic);
    let default_proto = primary
        .as_ref()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let fallback = read_tier(&get_env, "QIOQIO_LLM_FALLBACK", "fallback", default_proto);
    let last_resort = read_tier(
        &get_env,
        "QIOQIO_LLM_LAST_RESORT",
        "last-resort",
        default_proto,
    );

    let swap = is_truthy(&get_env, "QIOQIO_LLM_CHAIN_SWAP");
    let mut tiers = Vec::with_capacity(3);
    match (primary, fallback) {
        (Some(p), Some(f)) if swap => {
            tiers.push(f);
            tiers.push(p);
        }
        (Some(p), Some(f)) => {
            tiers.push(p);
            tiers.push(f);
        }
        (Some(p), None) => tiers.push(p),
        (None, Some(f)) => tiers.push(f),
        (None, None) => {}
    }
    if let Some(lr) = last_resort {
        tiers.push(lr);
    }
    if tiers.is_empty() {
        return None;
    }

    Some(EnvLlmChainSpec {
        tiers,
        tier_timeout_ms: parse_u64_env(
            &get_env,
            "QIOQIO_LLM_TIER_TIMEOUT_MS",
            DEFAULT_TIER_TIMEOUT_MS,
        ),
        stream_idle_ms: parse_u64_env(
            &get_env,
            "QIOQIO_LLM_STREAM_IDLE_MS",
            DEFAULT_STREAM_IDLE_MS,
        ),
        breaker_threshold: parse_u32_env(
            &get_env,
            "QIOQIO_LLM_BREAKER_THRESHOLD",
            DEFAULT_BREAKER_THRESHOLD,
        ),
        breaker_cooldown_ms: parse_u64_env(
            &get_env,
            "QIOQIO_LLM_BREAKER_COOLDOWN_MS",
            DEFAULT_BREAKER_COOLDOWN_MS,
        ),
    })
}

pub fn resolve_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves the dedicated out-of-band reflector LLM chain from `QIOQIO_REFLECT_LLM_*`
/// environment variables, falling back automatically to the primary `QIOQIO_LLM_*` chain
/// when no reflector-specific tier is configured.
pub fn resolve_reflect_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let primary = read_tier(
        &get_env,
        "QIOQIO_REFLECT_LLM",
        "reflect-primary",
        EnvLlmProtocol::Anthropic,
    );
    let default_proto = primary
        .as_ref()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let fallback = read_tier(
        &get_env,
        "QIOQIO_REFLECT_LLM_FALLBACK",
        "reflect-fallback",
        default_proto,
    );
    let last_resort = read_tier(
        &get_env,
        "QIOQIO_REFLECT_LLM_LAST_RESORT",
        "reflect-last-resort",
        default_proto,
    );

    let swap = is_truthy(&get_env, "QIOQIO_REFLECT_LLM_CHAIN_SWAP");
    let mut tiers = Vec::with_capacity(3);
    match (primary, fallback) {
        (Some(p), Some(f)) if swap => {
            tiers.push(f);
            tiers.push(p);
        }
        (Some(p), Some(f)) => {
            tiers.push(p);
            tiers.push(f);
        }
        (Some(p), None) => tiers.push(p),
        (None, Some(f)) => tiers.push(f),
        (None, None) => {}
    }
    if let Some(lr) = last_resort {
        tiers.push(lr);
    }
    if tiers.is_empty() {
        return resolve_env_llm_chain_with(get_env);
    }

    Some(EnvLlmChainSpec {
        tiers,
        tier_timeout_ms: parse_u64_env(
            &get_env,
            "QIOQIO_REFLECT_LLM_TIER_TIMEOUT_MS",
            parse_u64_env(
                &get_env,
                "QIOQIO_LLM_TIER_TIMEOUT_MS",
                DEFAULT_TIER_TIMEOUT_MS,
            ),
        ),
        stream_idle_ms: parse_u64_env(
            &get_env,
            "QIOQIO_REFLECT_LLM_STREAM_IDLE_MS",
            parse_u64_env(
                &get_env,
                "QIOQIO_LLM_STREAM_IDLE_MS",
                DEFAULT_STREAM_IDLE_MS,
            ),
        ),
        breaker_threshold: parse_u32_env(
            &get_env,
            "QIOQIO_REFLECT_LLM_BREAKER_THRESHOLD",
            parse_u32_env(
                &get_env,
                "QIOQIO_LLM_BREAKER_THRESHOLD",
                DEFAULT_BREAKER_THRESHOLD,
            ),
        ),
        breaker_cooldown_ms: parse_u64_env(
            &get_env,
            "QIOQIO_REFLECT_LLM_BREAKER_COOLDOWN_MS",
            parse_u64_env(
                &get_env,
                "QIOQIO_LLM_BREAKER_COOLDOWN_MS",
                DEFAULT_BREAKER_COOLDOWN_MS,
            ),
        ),
    })
}

pub fn resolve_reflect_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_reflect_env_llm_chain_with(|k| std::env::var(k).ok())
}

pub fn collect_env_llm_chain_secrets() -> Vec<String> {
    let mut secrets = resolve_env_llm_chain()
        .map(|spec| spec.secret_literals())
        .unwrap_or_default();
    if let Some(reflect_spec) = resolve_reflect_env_llm_chain() {
        for s in reflect_spec.secret_literals() {
            if !secrets.contains(&s) {
                secrets.push(s);
            }
        }
    }
    secrets
}

type CachedEnvPool = Mutex<Option<(EnvLlmChainSpec, Arc<FailoverProviderPool>)>>;

fn shared_pool_cache() -> &'static CachedEnvPool {
    static CACHE: OnceLock<CachedEnvPool> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn build_fresh_env_pool(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<Arc<FailoverProviderPool>> {
    let persist = !cfg!(test);
    let cache_hint = (profile.model.cache_mode != qioqio_core::CacheMode::Off).then_some(
        qioqio_core::CacheHint {
            mode: profile.model.cache_mode,
            cache_key: None,
        },
    );

    let mut targets = Vec::with_capacity(spec.tiers.len());
    for (idx, tier) in spec.tiers.iter().enumerate() {
        let adapter = tier.protocol.adapter_kind();
        let mut ep = EndpointOverride::new()
            .with_base_url(normalize_v1_base_url(&tier.url))
            .with_adapter_kind(adapter)
            .with_model_override(tier.model.clone());
        if let Some(key) = &tier.api_key {
            ep = ep.with_api_key(key.clone());
        }
        let handshake_ms = super::timeout_scale::effective_llm_timeout_ms(spec.tier_timeout_ms);
        let idle_ms = super::timeout_scale::effective_llm_timeout_ms(spec.stream_idle_ms);
        let mut cfg = GenaiProviderConfig::new(format!("env-tier{idx}-{}-{adapter}", tier.label))
            .with_endpoint(ep)
            .with_handshake_timeout_ms(handshake_ms)
            .with_stream_idle_timeout_ms(idle_ms)
            .with_min_reasoning_effort(super::timeout_scale::effective_min_reasoning_effort())
            .with_model_wire_overrides(super::model_override::build_model_wire_overrides(profile))
            .with_output_ceiling(output_ceiling_for(profile, persist));
        if tier.protocol == EnvLlmProtocol::Anthropic {
            cfg = cfg.with_anthropic_effort_relay(AnthropicEffortRelayMode::OutputConfigEffort);
        }
        if let Some(hint) = cache_hint.clone() {
            cfg = cfg.with_default_cache_hint(hint);
        }
        let provider: Arc<dyn LlmProvider> =
            Arc::new(ContentPolicyFilterProvider::new(Arc::new(GenaiLlmProvider::new(cfg)?)));
        let qualified = format!("{adapter}::{}", tier.model);
        targets.push(FailoverTarget::new(provider).with_model_override(qualified));
    }

    let rl_retries: u32 = std::env::var("QIOQIO_LLM_429_MAX_RETRIES")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(3);
    let rl_initial_ms: u64 = std::env::var("QIOQIO_LLM_429_BACKOFF_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(if cfg!(test) { 10 } else { 1_500 });
    let mut pool = FailoverProviderPool::new(
        "qioqio-env-llm-chain",
        targets,
        FailoverConfig {
            cooldown: Duration::from_millis(spec.breaker_cooldown_ms),
            fail_over_on_all_model_errors: false,
        },
    )?
    .with_breaker_threshold(spec.breaker_threshold)
    .with_fail_over_on_tier_rejection(true)
    .with_rate_limit_backoff(
        rl_retries,
        Duration::from_millis(rl_initial_ms),
        Duration::from_secs(if cfg!(test) { 1 } else { 12 }),
    );
    if let Some(tracker) = rate_limit_tracker {
        pool = pool.with_rate_limit_tracker(tracker);
    }
    Ok(Arc::new(pool))
}

pub(crate) fn build_env_llm_pool(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<RoleLlmWithGuard> {
    let pool = if cfg!(test) {
        build_fresh_env_pool(profile, spec, rate_limit_tracker)?
    } else if let Ok(mut guard) = shared_pool_cache().lock() {
        if let Some((cached_spec, cached_pool)) = guard.as_ref()
            && cached_spec == spec
        {
            Arc::clone(cached_pool)
        } else {
            let fresh = build_fresh_env_pool(profile, spec, rate_limit_tracker)?;
            *guard = Some((spec.clone(), Arc::clone(&fresh)));
            fresh
        }
    } else {
        build_fresh_env_pool(profile, spec, rate_limit_tracker)?
    };

    let guard = Arc::new(PrefixStabilityGuard::new(pool));
    Ok((guard.clone(), Some(guard)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use qioqio_core::{ChatMessage, LlmRequest, LlmStreamChunk};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn env_lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn resolves_primary_fallback_last_resort_and_swap() {
        let spec = resolve_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "http://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "key-primary-1234"),
            ("QIOQIO_LLM_FALLBACK_URL", "http://fallback.local/anthropic"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "deepseek-flash"),
            ("QIOQIO_LLM_FALLBACK_KEY", "key-fallback-5678"),
            ("QIOQIO_LLM_LAST_RESORT_URL", "http://last.local/api"),
            ("QIOQIO_LLM_LAST_RESORT_MODEL", "backup-model"),
            ("QIOQIO_LLM_LAST_RESORT_PROTOCOL", "openai"),
            ("QIOQIO_LLM_CHAIN_SWAP", "1"),
            ("QIOQIO_LLM_TIER_TIMEOUT_MS", "30000"),
            ("QIOQIO_LLM_BREAKER_THRESHOLD", "4"),
        ]))
        .expect("chain resolves");

        assert_eq!(spec.tiers.len(), 3);
        assert_eq!(spec.tiers[0].model, "deepseek-flash");
        assert_eq!(spec.tiers[0].protocol, EnvLlmProtocol::Anthropic);
        assert_eq!(spec.tiers[1].model, "glm-5.3");
        assert_eq!(spec.tiers[2].model, "backup-model");
        assert_eq!(spec.tiers[2].protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(spec.tier_timeout_ms, 30_000);
        assert_eq!(spec.breaker_threshold, 4);
        assert_eq!(
            spec.secret_literals(),
            vec!["key-fallback-5678".to_owned(), "key-primary-1234".to_owned()]
        );
    }

    #[test]
    fn promotes_fallback_when_primary_absent() {
        let spec = resolve_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_FALLBACK_URL", "http://fallback.local/anthropic"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "deepseek-flash"),
            ("QIOQIO_LLM_LAST_RESORT_URL", "http://last.local/anthropic"),
            ("QIOQIO_LLM_LAST_RESORT_MODEL", "glm-5.3"),
        ]))
        .expect("fallback promotes");
        assert_eq!(spec.tiers.len(), 2);
        assert_eq!(spec.primary().model, "deepseek-flash");
        assert_eq!(spec.tiers[1].model, "glm-5.3");
    }

    async fn serve_once(listener: TcpListener, status: &str, mime: &str, body: &str) -> String {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut headers = Vec::new();
        let mut content_len = 0usize;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.unwrap();
            if n == 0 || line == "\r\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':')
                && k.eq_ignore_ascii_case("content-length")
            {
                content_len = v.trim().parse().unwrap_or(0);
            }
            headers.push(line);
        }
        if content_len > 0 {
            let mut buf = vec![0u8; content_len];
            reader.read_exact(&mut buf).await.unwrap();
        }
        let mut sock = reader.into_inner();
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.shutdown().await.unwrap();
        headers.concat().to_ascii_lowercase()
    }

    #[tokio::test]
    async fn anthropic_primary_402_fails_over_to_openai_fallback() {
        let primary_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_url = format!("http://{}/anthropic", primary_listener.local_addr().unwrap());
        let backup_url = format!("http://{}", backup_listener.local_addr().unwrap());

        let spec = resolve_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", &primary_url),
            ("QIOQIO_LLM_MODEL", "deepseek-flash"),
            ("QIOQIO_LLM_KEY", "sk-primary-123456"),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("QIOQIO_LLM_FALLBACK_URL", &backup_url),
            ("QIOQIO_LLM_FALLBACK_MODEL", "backup-openai-model"),
            ("QIOQIO_LLM_FALLBACK_KEY", "sk-backup-654321"),
            ("QIOQIO_LLM_FALLBACK_PROTOCOL", "openai"),
        ]))
        .unwrap();

        let p_task = tokio::spawn(serve_once(
            primary_listener,
            "402 Payment Required",
            "application/json",
            r#"{"error":{"type":"billing_error","message":"insufficient balance"}}"#,
        ));
        let b_task = tokio::spawn(serve_once(
            backup_listener,
            "200 OK",
            "text/event-stream",
            concat!(
                "data: {\"id\":\"1\",\"model\":\"backup-openai-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok-from-fallback\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"1\",\"model\":\"backup-openai-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ),
        ));

        let profile = ProfileConfig::default();
        let (provider, _) = build_env_llm_pool(&profile, &spec, None).unwrap();
        let mut rx = provider
            .stream(LlmRequest {
                model: "deepseek-flash".to_owned(),
                static_system_prefix: String::new(),
                messages: vec![ChatMessage::user("ping")],
                tools: Vec::new(),
                visible_tool_mask: None,
                reasoning_effort: None,
                cache_hint: None,
                temperature: None,
                max_tokens: Some(32),
                timeout_ms: Some(5_000),
            })
            .await
            .unwrap();

        let mut content = String::new();
        while let Some(chunk) = rx.recv().await {
            if let LlmStreamChunk::Done(resp) = chunk.unwrap() {
                content = resp.content;
            }
        }
        assert_eq!(content, "ok-from-fallback");

        let p_headers = p_task.await.unwrap();
        let b_headers = b_task.await.unwrap();
        assert!(
            p_headers.starts_with("post /anthropic/v1/messages "),
            "expected Anthropic messages path, got: {p_headers}"
        );
        assert!(p_headers.contains("x-api-key: sk-primary-123456"));
        assert!(b_headers.starts_with("post /v1/chat/completions "));
        assert!(b_headers.contains("authorization: bearer sk-backup-654321"));
    }

    #[test]
    fn reflect_chain_prefers_dedicated_env_and_falls_back_to_primary_chain() {
        let dedicated = resolve_reflect_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "http://worker.local/v1"),
            ("QIOQIO_LLM_MODEL", "worker-model"),
            ("QIOQIO_REFLECT_LLM_URL", "http://reflect.local/v1"),
            ("QIOQIO_REFLECT_LLM_MODEL", "reflect-model"),
            ("QIOQIO_REFLECT_LLM_PROTOCOL", "openai"),
            ("QIOQIO_REFLECT_LLM_KEY", "sk-reflect-secret-99"),
        ]))
        .expect("dedicated reflect chain resolves");
        assert_eq!(dedicated.tiers.len(), 1);
        assert_eq!(dedicated.primary().model, "reflect-model");
        assert_eq!(dedicated.primary().protocol, EnvLlmProtocol::OpenAi);

        let fallback = resolve_reflect_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "http://worker.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "worker-model"),
        ]))
        .expect("falls back to QIOQIO_LLM_*");
        assert_eq!(fallback.primary().model, "worker-model");
    }
}
