//! Generic environment-driven multi-tier LLM failover chain (`QIOQIO_LLM_*`).
//!
//! Allows any headless or containerized `qioqio-harness` invocation to declare up to three
//! heterogeneous endpoints (primary -> fallback -> last_resort), each with its own base URL,
//! wire protocol (`anthropic` or `openai`), model ID, and API key, with configurable
//! per-tier handshake timeout, stream idle timeout, and consecutive-failure circuit breaker.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Result;
use qioqio_core::LlmProvider;
use qioqio_llm::{
    AnthropicEffortRelayMode, ContentPolicyFilterProvider, EndpointOverride, FailoverConfig,
    FailoverProviderPool, FailoverTarget, GenaiLlmProvider, GenaiProviderConfig, KeyCooldownStore,
    PrefixStabilityGuard, RateLimitTracker, key_cooldown_fingerprint,
};
use qioqio_profiles::ProfileConfig;

use super::llm::{RoleLlmWithGuard, output_ceiling_for};
use super::profile::normalize_v1_base_url;

pub const DEFAULT_TIER_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_STREAM_IDLE_MS: u64 = 120_000;
pub const DEFAULT_BREAKER_THRESHOLD: u32 = 3;
pub const DEFAULT_BREAKER_COOLDOWN_MS: u64 = 30_000;
pub const DEFAULT_COUNCIL_TIMEOUT_MS: u64 = 60_000;
pub const MAX_COUNCIL_MEMBERS: usize = 4;
pub const DEFAULT_MAX_FRONTIER_SLOTS: usize = 2;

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
    pub label: String,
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
    pub key_cooldown_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CouncilMemberSpec {
    pub label: String,
    pub chain: EnvLlmChainSpec,
}

impl EnvLlmChainSpec {
    pub fn primary(&self) -> &EnvLlmTier {
        &self.tiers[0]
    }

    pub fn secret_literals(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        for tier in &self.tiers {
            if let Some(raw) = &tier.api_key {
                for key in parse_api_key_list(raw) {
                    if key.len() >= 8 && !secrets.contains(&key) {
                        secrets.push(key);
                    }
                }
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

fn parse_api_key_list(raw: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !keys.iter().any(|existing: &String| existing == trimmed) {
            keys.push(trimmed.to_owned());
        }
    }
    keys
}

fn read_api_keys(get_env: &impl Fn(&str) -> Option<String>, prefix: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for suffix in ["_KEY", "_KEYS"] {
        if let Some(raw) = non_empty(get_env, &format!("{prefix}{suffix}")) {
            for k in parse_api_key_list(&raw) {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
    }
    keys
}

fn expand_tier_keys(
    label: &str,
    protocol: EnvLlmProtocol,
    url: String,
    model: String,
    keys: Vec<String>,
) -> Vec<EnvLlmTier> {
    match keys.len() {
        0 => vec![EnvLlmTier {
            label: label.to_owned(),
            protocol,
            url,
            model,
            api_key: None,
        }],
        1 => vec![EnvLlmTier {
            label: label.to_owned(),
            protocol,
            url,
            model,
            api_key: keys.into_iter().next(),
        }],
        _ => keys
            .into_iter()
            .enumerate()
            .map(|(i, key)| EnvLlmTier {
                label: format!("{label}-k{i}"),
                protocol,
                url: url.clone(),
                model: model.clone(),
                api_key: Some(key),
            })
            .collect(),
    }
}

fn read_tier_group(
    get_env: &impl Fn(&str) -> Option<String>,
    prefix: &str,
    label: &str,
    default_protocol: EnvLlmProtocol,
) -> Vec<EnvLlmTier> {
    let Some(url) = non_empty(get_env, &format!("{prefix}_URL")) else {
        return Vec::new();
    };
    let Some(model) = non_empty(get_env, &format!("{prefix}_MODEL")) else {
        return Vec::new();
    };
    let proto_raw = non_empty(get_env, &format!("{prefix}_PROTOCOL"));
    let protocol = EnvLlmProtocol::parse(proto_raw.as_deref(), default_protocol);
    let keys = read_api_keys(get_env, prefix);
    expand_tier_keys(label, protocol, url, model, keys)
}

/// Resolves an optional multi-tier chain from `QIOQIO_LLM_*` environment variables.
///
/// Returns `None` when none of primary, fallback, or last-resort tiers are configured,
/// leaving standard profile / credential-store resolution untouched.
pub fn resolve_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let primary = read_tier_group(&get_env, "QIOQIO_LLM", "primary", EnvLlmProtocol::Anthropic);
    let default_proto = primary
        .first()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let fallback = read_tier_group_inheriting(
        &get_env,
        "QIOQIO_LLM_FALLBACK",
        "fallback",
        &primary,
        default_proto,
    );
    let last_resort = read_tier_group_inheriting(
        &get_env,
        "QIOQIO_LLM_LAST_RESORT",
        "last-resort",
        &primary,
        default_proto,
    );

    let swap = is_truthy(&get_env, "QIOQIO_LLM_CHAIN_SWAP");
    let mut tiers = Vec::with_capacity(primary.len() + fallback.len() + last_resort.len());
    if swap && !primary.is_empty() && !fallback.is_empty() {
        tiers.extend(fallback);
        tiers.extend(primary);
    } else {
        tiers.extend(primary);
        tiers.extend(fallback);
    }
    tiers.extend(last_resort);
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
        key_cooldown_file: non_empty(&get_env, "QIOQIO_KEY_COOLDOWN_FILE").map(PathBuf::from),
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
    let primary = read_tier_group(
        &get_env,
        "QIOQIO_REFLECT_LLM",
        "reflect-primary",
        EnvLlmProtocol::Anthropic,
    );
    let default_proto = primary
        .first()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let fallback = read_tier_group(
        &get_env,
        "QIOQIO_REFLECT_LLM_FALLBACK",
        "reflect-fallback",
        default_proto,
    );
    let last_resort = read_tier_group(
        &get_env,
        "QIOQIO_REFLECT_LLM_LAST_RESORT",
        "reflect-last-resort",
        default_proto,
    );

    let swap = is_truthy(&get_env, "QIOQIO_REFLECT_LLM_CHAIN_SWAP");
    let mut tiers = Vec::with_capacity(primary.len() + fallback.len() + last_resort.len());
    if swap && !primary.is_empty() && !fallback.is_empty() {
        tiers.extend(fallback);
        tiers.extend(primary);
    } else {
        tiers.extend(primary);
        tiers.extend(fallback);
    }
    tiers.extend(last_resort);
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
        key_cooldown_file: non_empty(&get_env, "QIOQIO_KEY_COOLDOWN_FILE").map(PathBuf::from),
    })
}

pub fn resolve_reflect_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_reflect_env_llm_chain_with(|k| std::env::var(k).ok())
}

fn read_tier_group_inheriting(
    get_env: &impl Fn(&str) -> Option<String>,
    prefix: &str,
    label: &str,
    base_tiers: &[EnvLlmTier],
    default_protocol: EnvLlmProtocol,
) -> Vec<EnvLlmTier> {
    let Some(model) = non_empty(get_env, &format!("{prefix}_MODEL")) else {
        return Vec::new();
    };
    let base_tier = base_tiers.first();
    let explicit_url = non_empty(get_env, &format!("{prefix}_URL"));
    let (url, inherited_url) = match explicit_url {
        Some(u) => (u, false),
        None => match base_tier {
            Some(b) => (b.url.clone(), true),
            None => return Vec::new(),
        },
    };
    let inherited_proto = if inherited_url {
        base_tier.map_or(default_protocol, |t| t.protocol)
    } else {
        default_protocol
    };
    let proto_raw = non_empty(get_env, &format!("{prefix}_PROTOCOL"));
    let protocol = EnvLlmProtocol::parse(proto_raw.as_deref(), inherited_proto);
    let explicit_keys = read_api_keys(get_env, prefix);
    // Never leak a base tier's API key onto a different custom endpoint URL.
    let norm_url = url.trim_end_matches('/');
    let same_endpoint = inherited_url
        || base_tier.is_some_and(|b| b.url.trim_end_matches('/') == norm_url);
    let keys = if !explicit_keys.is_empty() {
        explicit_keys
    } else if same_endpoint {
        let mut inherited = Vec::new();
        for b in base_tiers {
            if b.url.trim_end_matches('/') == norm_url
                && let Some(k) = &b.api_key
                && !inherited.contains(k)
            {
                inherited.push(k.clone());
            }
        }
        inherited
    } else {
        Vec::new()
    };
    expand_tier_keys(label, protocol, url, model, keys)
}

fn push_unique_tier(tiers: &mut Vec<EnvLlmTier>, tier: EnvLlmTier) {
    let norm_url = tier.url.trim_end_matches('/');
    let exists = tiers.iter().any(|existing| {
        existing.protocol == tier.protocol
            && existing.model == tier.model
            && existing.url.trim_end_matches('/') == norm_url
            && existing.api_key == tier.api_key
    });
    if !exists {
        tiers.push(tier);
    }
}

fn resolve_override_env_llm_chain_with(
    get_env: &impl Fn(&str) -> Option<String>,
    prefix: &str,
    primary_label: &'static str,
    fallback_label: &'static str,
    last_resort_label: &'static str,
    base_chain: Option<&EnvLlmChainSpec>,
    cascade_to_base: bool,
) -> Option<EnvLlmChainSpec> {
    let base_tiers: &[EnvLlmTier] = base_chain.map_or(&[], |c| c.tiers.as_slice());
    let base_proto = base_tiers
        .first()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let primary =
        read_tier_group_inheriting(get_env, prefix, primary_label, base_tiers, base_proto);
    let default_proto = primary.first().map_or(base_proto, |t| t.protocol);
    let fallback = read_tier_group_inheriting(
        get_env,
        &format!("{prefix}_FALLBACK"),
        fallback_label,
        &[],
        default_proto,
    );
    let last_resort = read_tier_group_inheriting(
        get_env,
        &format!("{prefix}_LAST_RESORT"),
        last_resort_label,
        &[],
        default_proto,
    );

    if primary.is_empty() && fallback.is_empty() && last_resort.is_empty() {
        return None;
    }

    let swap = is_truthy(get_env, &format!("{prefix}_CHAIN_SWAP"));
    let mut tiers = Vec::with_capacity(primary.len() + fallback.len() + last_resort.len() + 4);
    if swap && !primary.is_empty() && !fallback.is_empty() {
        for t in fallback {
            push_unique_tier(&mut tiers, t);
        }
        for t in primary {
            push_unique_tier(&mut tiers, t);
        }
    } else {
        for t in primary {
            push_unique_tier(&mut tiers, t);
        }
        for t in fallback {
            push_unique_tier(&mut tiers, t);
        }
    }
    for t in last_resort {
        push_unique_tier(&mut tiers, t);
    }
    // Cascade automatically into the base failover chain (e.g. glm-5.4 -> glm-5.3 -> fallback)
    // for critical roles (Synthesizer / DeepReplan) so quota exhaustion never strands planning.
    // Advisory council seats opt out (`cascade_to_base = false`) so an exhausted peer channel is
    // cleanly skipped rather than silently impersonating the base model.
    if cascade_to_base
        && let Some(base) = base_chain
    {
        for tier in &base.tiers {
            push_unique_tier(&mut tiers, tier.clone());
        }
    }
    if tiers.is_empty() {
        return None;
    }

    let default_timeout = base_chain.map_or(DEFAULT_TIER_TIMEOUT_MS, |b| b.tier_timeout_ms);
    let default_idle = base_chain.map_or(DEFAULT_STREAM_IDLE_MS, |b| b.stream_idle_ms);
    let default_threshold = base_chain.map_or(DEFAULT_BREAKER_THRESHOLD, |b| b.breaker_threshold);
    let default_cooldown = base_chain.map_or(DEFAULT_BREAKER_COOLDOWN_MS, |b| b.breaker_cooldown_ms);

    Some(EnvLlmChainSpec {
        tiers,
        tier_timeout_ms: parse_u64_env(
            get_env,
            &format!("{prefix}_TIER_TIMEOUT_MS"),
            default_timeout,
        ),
        stream_idle_ms: parse_u64_env(
            get_env,
            &format!("{prefix}_STREAM_IDLE_MS"),
            default_idle,
        ),
        breaker_threshold: parse_u32_env(
            get_env,
            &format!("{prefix}_BREAKER_THRESHOLD"),
            default_threshold,
        ),
        breaker_cooldown_ms: parse_u64_env(
            get_env,
            &format!("{prefix}_BREAKER_COOLDOWN_MS"),
            default_cooldown,
        ),
        key_cooldown_file: non_empty(get_env, "QIOQIO_KEY_COOLDOWN_FILE")
            .map(PathBuf::from)
            .or_else(|| base_chain.and_then(|b| b.key_cooldown_file.clone())),
    })
}

/// Resolves an optional dedicated Synthesizer LLM chain from `QIOQIO_SYNTH_LLM_*`.
///
/// Supports shorthand same-provider overrides (`QIOQIO_SYNTH_LLM_MODEL=...` inheriting
/// `URL`/`KEY`/`PROTOCOL` from `QIOQIO_LLM_*`) as well as full cross-provider overrides.
/// Always appends deduplicated failover tiers from `QIOQIO_LLM_*`.
/// Returns `None` when no `QIOQIO_SYNTH_LLM_*` tier is configured.
pub fn resolve_synth_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base = resolve_env_llm_chain_with(&get_env);
    resolve_override_env_llm_chain_with(
        &get_env,
        "QIOQIO_SYNTH_LLM",
        "synth-primary",
        "synth-fallback",
        "synth-last-resort",
        base.as_ref(),
        true,
    )
}

pub fn resolve_synth_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_synth_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves an optional dedicated `DeepReplan` Synthesizer LLM chain from
/// `QIOQIO_DEEP_REPLAN_LLM_*`.
///
/// Supports shorthand same-provider overrides (`QIOQIO_DEEP_REPLAN_LLM_MODEL=glm-5.4`
/// inheriting endpoint credentials from `QIOQIO_SYNTH_LLM_*` or `QIOQIO_LLM_*`) as well
/// as full cross-provider overrides, cascading cleanly into the synth/primary failover chain.
/// Returns `None` when no `QIOQIO_DEEP_REPLAN_LLM_*` tier is configured.
pub fn resolve_deep_replan_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let synth_or_primary =
        resolve_synth_env_llm_chain_with(&get_env).or_else(|| resolve_env_llm_chain_with(&get_env));
    resolve_override_env_llm_chain_with(
        &get_env,
        "QIOQIO_DEEP_REPLAN_LLM",
        "deep-replan-primary",
        "deep-replan-fallback",
        "deep-replan-last-resort",
        synth_or_primary.as_ref(),
        true,
    )
}

pub fn resolve_deep_replan_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_deep_replan_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves an optional dedicated Reasoning Supervisor LLM chain from `QIOQIO_SUPERVISOR_LLM_*`.
///
/// Supports shorthand same-provider overrides (`QIOQIO_SUPERVISOR_LLM_MODEL=...` inheriting
/// `URL`/`KEY`/`PROTOCOL` from `QIOQIO_LLM_*`) as well as full cross-provider overrides,
/// cascading cleanly into the primary failover chain.
/// Returns `None` when no `QIOQIO_SUPERVISOR_LLM_*` tier is configured.
/// Resolves a dedicated refusal-judge LLM chain from `QIOQIO_REFUSAL_JUDGE_LLM_*`
/// environment variables (inheriting unspecified fields from `QIOQIO_LLM_*`).
pub fn resolve_refusal_judge_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base = resolve_env_llm_chain_with(&get_env);
    resolve_override_env_llm_chain_with(
        &get_env,
        "QIOQIO_REFUSAL_JUDGE_LLM",
        "refusal-judge-primary",
        "refusal-judge-fallback",
        "refusal-judge-last-resort",
        base.as_ref(),
        true,
    )
}

/// Resolves optional dedicated refusal-fallback endpoints from `QIOQIO_LLM_REFUSAL_FALLBACK_*`.
pub fn resolve_refusal_fallback_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base = resolve_env_llm_chain_with(&get_env);
    resolve_override_env_llm_chain_with(
        &get_env,
        "QIOQIO_LLM_REFUSAL_FALLBACK",
        "refusal-fallback-primary",
        "refusal-fallback-secondary",
        "refusal-fallback-last-resort",
        base.as_ref(),
        false,
    )
}

pub fn resolve_supervisor_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base = resolve_env_llm_chain_with(&get_env);
    resolve_override_env_llm_chain_with(
        &get_env,
        "QIOQIO_SUPERVISOR_LLM",
        "supervisor-primary",
        "supervisor-fallback",
        "supervisor-last-resort",
        base.as_ref(),
        true,
    )
}

pub fn resolve_supervisor_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_supervisor_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves optional parallel consultation LLM chains for `SynthesizerGear::DeepReplan`.
///
/// Supports two ergonomic configuration forms (combinable, capped at [`MAX_COUNCIL_MEMBERS`]):
/// 1. Indexed heterogeneous endpoints: `QIOQIO_COUNCIL_1_LLM_*` .. `QIOQIO_COUNCIL_4_LLM_*`
///    (each supports `_MODEL`, optional `_URL`, `_KEY`, `_PROTOCOL`, `_FALLBACK_*`, `_LAST_RESORT_*`).
/// 2. Comma-separated same-provider shorthand: `QIOQIO_COUNCIL_MODELS=model-a,model-b`
///    (inherits primary endpoint credentials from `QIOQIO_LLM_*` and cascades failover tiers).
///
/// Returns an empty `Vec` when unset (feature disabled by default).
pub fn resolve_council_env_llm_chains_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Vec<CouncilMemberSpec> {
    let base = resolve_env_llm_chain_with(&get_env);
    let mut members: Vec<CouncilMemberSpec> = Vec::new();
    let mut seen: Vec<(EnvLlmProtocol, String, String)> = Vec::new();

    for idx in 1..=MAX_COUNCIL_MEMBERS {
        let prefix = format!("QIOQIO_COUNCIL_{idx}_LLM");
        if let Some(chain) = resolve_override_env_llm_chain_with(
            &get_env,
            &prefix,
            "council-primary",
            "council-fallback",
            "council-last-resort",
            base.as_ref(),
            false,
        ) {
            let p = chain.primary();
            let sig = (
                p.protocol,
                p.url.trim_end_matches('/').to_owned(),
                p.model.clone(),
            );
            if !seen.contains(&sig) {
                seen.push(sig);
                members.push(CouncilMemberSpec {
                    label: format!("council-{idx}"),
                    chain,
                });
            }
        }
    }

    if let Some(raw_models) = non_empty(&get_env, "QIOQIO_COUNCIL_MODELS")
        && let Some(base_chain) = base.as_ref()
    {
        let base_primary = base_chain.primary();
        for model_raw in raw_models.split(',') {
            if members.len() >= MAX_COUNCIL_MEMBERS {
                break;
            }
            let model = model_raw.trim();
            if model.is_empty() {
                continue;
            }
            let sig = (
                base_primary.protocol,
                base_primary.url.trim_end_matches('/').to_owned(),
                model.to_owned(),
            );
            if seen.contains(&sig) {
                continue;
            }
            seen.push(sig);
            let mut inherited_keys = Vec::new();
            let norm_primary_url = base_primary.url.trim_end_matches('/');
            for bt in &base_chain.tiers {
                if bt.url.trim_end_matches('/') == norm_primary_url
                    && let Some(k) = &bt.api_key
                    && !inherited_keys.contains(k)
                {
                    inherited_keys.push(k.clone());
                }
            }
            let mut tiers = Vec::with_capacity(inherited_keys.len().max(1));
            for t in expand_tier_keys(
                "council-primary",
                base_primary.protocol,
                base_primary.url.clone(),
                model.to_owned(),
                inherited_keys,
            ) {
                push_unique_tier(&mut tiers, t);
            }
            let idx = members.len() + 1;
            members.push(CouncilMemberSpec {
                label: format!("council-{idx}"),
                chain: EnvLlmChainSpec {
                    tiers,
                    tier_timeout_ms: base_chain.tier_timeout_ms,
                    stream_idle_ms: base_chain.stream_idle_ms,
                    breaker_threshold: base_chain.breaker_threshold,
                    breaker_cooldown_ms: base_chain.breaker_cooldown_ms,
                    key_cooldown_file: base_chain.key_cooldown_file.clone(),
                },
            });
        }
    }

    members
}

pub fn resolve_council_env_llm_chains() -> Vec<CouncilMemberSpec> {
    if cfg!(test) {
        return Vec::new();
    }
    resolve_council_env_llm_chains_with(|k| std::env::var(k).ok())
}

pub fn resolve_council_timeout_ms_with(get_env: impl Fn(&str) -> Option<String>) -> u64 {
    parse_u64_env(
        &get_env,
        "QIOQIO_COUNCIL_TIMEOUT_MS",
        DEFAULT_COUNCIL_TIMEOUT_MS,
    )
}

pub fn resolve_council_timeout_ms() -> u64 {
    if cfg!(test) {
        return DEFAULT_COUNCIL_TIMEOUT_MS;
    }
    resolve_council_timeout_ms_with(|k| std::env::var(k).ok())
}

pub fn resolve_max_frontier_slots_with(get_env: impl Fn(&str) -> Option<String>) -> usize {
    let parse_slots = |key: &str| {
        non_empty(&get_env, key)
            .and_then(|v| v.parse::<usize>().ok())
            .map(|v| v.max(1))
    };
    parse_slots("QIOQIO_MAX_FRONTIER_SLOTS")
        .or_else(|| parse_slots("TSEC_MAX_ELITE_SLOTS"))
        .unwrap_or(DEFAULT_MAX_FRONTIER_SLOTS)
}

pub fn resolve_max_frontier_slots() -> usize {
    if cfg!(test) {
        return DEFAULT_MAX_FRONTIER_SLOTS;
    }
    resolve_max_frontier_slots_with(|k| std::env::var(k).ok())
}

fn resolve_named_tier_chain_for_prefix(
    get_env: &impl Fn(&str) -> Option<String>,
    tier_norm: &str,
    prefix: &str,
    opt_prefix: &str,
    base_chain: Option<&EnvLlmChainSpec>,
) -> Option<EnvLlmChainSpec> {
    let base_tiers: &[EnvLlmTier] = base_chain.map_or(&[], |c| c.tiers.as_slice());
    let primary_label = format!("tier-{tier_norm}-primary");
    let fallback_label = format!("tier-{tier_norm}-fallback");
    let last_resort_label = format!("tier-{tier_norm}-last-resort");

    let primary = read_tier_group_inheriting(
        get_env,
        prefix,
        &primary_label,
        base_tiers,
        EnvLlmProtocol::Anthropic,
    );
    let fallback_default_proto = primary
        .first()
        .map_or(EnvLlmProtocol::Anthropic, |t| t.protocol);
    let fallback = read_tier_group_inheriting(
        get_env,
        &format!("{prefix}_FALLBACK"),
        &fallback_label,
        &primary,
        fallback_default_proto,
    );
    let last_resort = read_tier_group_inheriting(
        get_env,
        &format!("{prefix}_LAST_RESORT"),
        &last_resort_label,
        &primary,
        fallback_default_proto,
    );

    if primary.is_empty() && fallback.is_empty() && last_resort.is_empty() {
        return None;
    }

    let swap = is_truthy(get_env, &format!("{opt_prefix}_CHAIN_SWAP"))
        || is_truthy(get_env, &format!("{prefix}_CHAIN_SWAP"));
    let mut tiers = Vec::with_capacity(primary.len() + fallback.len() + last_resort.len());
    if swap && !primary.is_empty() && !fallback.is_empty() {
        for t in fallback {
            push_unique_tier(&mut tiers, t);
        }
        for t in primary {
            push_unique_tier(&mut tiers, t);
        }
    } else {
        for t in primary {
            push_unique_tier(&mut tiers, t);
        }
        for t in fallback {
            push_unique_tier(&mut tiers, t);
        }
    }
    for t in last_resort {
        push_unique_tier(&mut tiers, t);
    }
    if tiers.is_empty() {
        return None;
    }

    let default_timeout = base_chain.map_or(DEFAULT_TIER_TIMEOUT_MS, |b| b.tier_timeout_ms);
    let default_idle = base_chain.map_or(DEFAULT_STREAM_IDLE_MS, |b| b.stream_idle_ms);
    let default_threshold = base_chain.map_or(DEFAULT_BREAKER_THRESHOLD, |b| b.breaker_threshold);
    let default_cooldown = base_chain.map_or(DEFAULT_BREAKER_COOLDOWN_MS, |b| b.breaker_cooldown_ms);

    let parse_u64_pair = |suffix: &str, default: u64| {
        let fb = if opt_prefix == prefix {
            default
        } else {
            parse_u64_env(get_env, &format!("{prefix}_{suffix}"), default)
        };
        parse_u64_env(get_env, &format!("{opt_prefix}_{suffix}"), fb)
    };
    let parse_u32_pair = |suffix: &str, default: u32| {
        let fb = if opt_prefix == prefix {
            default
        } else {
            parse_u32_env(get_env, &format!("{prefix}_{suffix}"), default)
        };
        parse_u32_env(get_env, &format!("{opt_prefix}_{suffix}"), fb)
    };

    Some(EnvLlmChainSpec {
        tiers,
        tier_timeout_ms: parse_u64_pair("TIER_TIMEOUT_MS", default_timeout),
        stream_idle_ms: parse_u64_pair("STREAM_IDLE_MS", default_idle),
        breaker_threshold: parse_u32_pair("BREAKER_THRESHOLD", default_threshold),
        breaker_cooldown_ms: parse_u64_pair("BREAKER_COOLDOWN_MS", default_cooldown),
        key_cooldown_file: non_empty(get_env, "QIOQIO_KEY_COOLDOWN_FILE")
            .map(PathBuf::from)
            .or_else(|| base_chain.and_then(|b| b.key_cooldown_file.clone())),
    })
}

/// Resolves an optional named-tier subagent LLM chain from `QIOQIO_TIER_<NAME>_LLM_*`.
///
/// Supports full cross-provider `URL`/`MODEL`/`KEY`/`KEYS`/`PROTOCOL` overrides (plus
/// `_FALLBACK_*`/`_LAST_RESORT_*` and timeout/breaker fields), inheriting primary
/// `QIOQIO_LLM_{URL,KEY,PROTOCOL}` only when `_URL` is omitted or targets the same endpoint.
///
/// Backward-compatible TSec fallbacks:
/// - `tier == "frontier"` when `QIOQIO_TIER_FRONTIER_LLM_MODEL` is unset -> `TSEC_ELITE_LLM_*`
/// - `tier == "fast"` when `QIOQIO_TIER_FAST_LLM_MODEL` is unset -> `TSEC_FAST_LLM_*`
pub fn resolve_named_tier_env_llm_chain_with(
    tier: &str,
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let tier_norm = tier.trim().to_ascii_lowercase();
    if tier_norm.is_empty()
        || !tier_norm
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let upper = tier_norm.to_ascii_uppercase();
    let qioqio_prefix = format!("QIOQIO_TIER_{upper}_LLM");
    let base_chain = resolve_env_llm_chain_with(&get_env);

    let tsec_prefix = match tier_norm.as_str() {
        "frontier" if non_empty(&get_env, "QIOQIO_TIER_FRONTIER_LLM_MODEL").is_none() => {
            Some("TSEC_ELITE_LLM")
        }
        "fast" if non_empty(&get_env, "QIOQIO_TIER_FAST_LLM_MODEL").is_none() => {
            Some("TSEC_FAST_LLM")
        }
        _ => None,
    };

    if let Some(tsec_pfx) = tsec_prefix
        && let Some(spec) = resolve_named_tier_chain_for_prefix(
            &get_env,
            &tier_norm,
            tsec_pfx,
            &qioqio_prefix,
            base_chain.as_ref(),
        )
    {
        return Some(spec);
    }

    resolve_named_tier_chain_for_prefix(
        &get_env,
        &tier_norm,
        &qioqio_prefix,
        &qioqio_prefix,
        base_chain.as_ref(),
    )
}

pub fn resolve_named_tier_env_llm_chain(tier: &str) -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_named_tier_env_llm_chain_with(tier, |k| std::env::var(k).ok())
}

/// Resolves the async strategic advisor LLM chain for `m17_radix_control` from
/// `QIOQIO_RADIX_ADVISOR_*`, falling back to `resolve_named_tier_env_llm_chain_with("frontier", ...)`
/// and finally the primary `QIOQIO_LLM_*` chain so single-model setups still receive Stage-2 advice.
pub fn resolve_radix_advisor_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base_chain = resolve_env_llm_chain_with(&get_env);
    resolve_named_tier_chain_for_prefix(
        &get_env,
        "radix-advisor",
        "QIOQIO_RADIX_ADVISOR_LLM",
        "QIOQIO_RADIX_ADVISOR_LLM",
        base_chain.as_ref(),
    )
    .or_else(|| {
        resolve_named_tier_chain_for_prefix(
            &get_env,
            "radix-advisor",
            "QIOQIO_RADIX_ADVISOR",
            "QIOQIO_RADIX_ADVISOR",
            base_chain.as_ref(),
        )
    })
    .or_else(|| resolve_named_tier_env_llm_chain_with("frontier", get_env))
    .or(base_chain)
}

pub fn resolve_radix_advisor_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_radix_advisor_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves the Layer-2 semantic mapper LLM chain for `m17_radix_control` from
/// `QIOQIO_RADIX_MAPPER_LLM_*` or shorthand `QIOQIO_RADIX_MAPPER_MODEL`, falling
/// back to the primary `QIOQIO_LLM_*` chain.
pub fn resolve_radix_mapper_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base_chain = resolve_env_llm_chain_with(&get_env);
    resolve_named_tier_chain_for_prefix(
        &get_env,
        "radix-mapper",
        "QIOQIO_RADIX_MAPPER_LLM",
        "QIOQIO_RADIX_MAPPER_LLM",
        base_chain.as_ref(),
    )
    .or_else(|| {
        resolve_named_tier_chain_for_prefix(
            &get_env,
            "radix-mapper",
            "QIOQIO_RADIX_MAPPER",
            "QIOQIO_RADIX_MAPPER",
            base_chain.as_ref(),
        )
    })
    .or(base_chain)
}

pub fn resolve_radix_mapper_env_llm_chain() -> Option<EnvLlmChainSpec> {
    if cfg!(test) {
        return None;
    }
    resolve_radix_mapper_env_llm_chain_with(|k| std::env::var(k).ok())
}

/// Resolves an optional dedicated auxiliary LLM chain for `SemanticSieve` from
/// `QIOQIO_SEMANTIC_SIEVE_LLM_*`, shorthand `QIOQIO_SEMANTIC_SIEVE_*`, or
/// `QIOQIO_TIER_FAST_LLM_*`. Returns `None` when none are explicitly configured so
/// callers fall back cleanly to the session's primary/reviewer `LlmProvider`.
pub fn resolve_semantic_sieve_env_llm_chain_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Option<EnvLlmChainSpec> {
    let base_chain = resolve_env_llm_chain_with(&get_env);
    resolve_named_tier_chain_for_prefix(
        &get_env,
        "semantic-sieve",
        "QIOQIO_SEMANTIC_SIEVE_LLM",
        "QIOQIO_SEMANTIC_SIEVE_LLM",
        base_chain.as_ref(),
    )
    .or_else(|| {
        resolve_named_tier_chain_for_prefix(
            &get_env,
            "semantic-sieve",
            "QIOQIO_SEMANTIC_SIEVE",
            "QIOQIO_SEMANTIC_SIEVE",
            base_chain.as_ref(),
        )
    })
    .or_else(|| resolve_named_tier_env_llm_chain_with("fast", &get_env))
}

pub fn collect_env_llm_chain_secrets_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut secrets = Vec::new();
    let mut push_secret = |s: String| {
        if s.len() >= 8 && !secrets.contains(&s) {
            secrets.push(s);
        }
    };
    let mut specs: Vec<EnvLlmChainSpec> = [
        resolve_env_llm_chain_with(&get_env),
        resolve_synth_env_llm_chain_with(&get_env),
        resolve_deep_replan_env_llm_chain_with(&get_env),
        resolve_supervisor_env_llm_chain_with(&get_env),
        resolve_reflect_env_llm_chain_with(&get_env),
        resolve_named_tier_env_llm_chain_with("fast", &get_env),
        resolve_named_tier_env_llm_chain_with("default", &get_env),
        resolve_named_tier_env_llm_chain_with("frontier", &get_env),
        resolve_radix_advisor_env_llm_chain_with(&get_env),
        resolve_radix_mapper_env_llm_chain_with(&get_env),
        resolve_semantic_sieve_env_llm_chain_with(&get_env),
    ]
    .into_iter()
    .flatten()
    .collect();
    specs.extend(
        resolve_council_env_llm_chains_with(&get_env)
            .into_iter()
            .map(|m| m.chain),
    );
    for spec in specs {
        for s in spec.secret_literals() {
            push_secret(s);
        }
    }
    for base in [
        "QIOQIO_TIER_FAST_LLM",
        "QIOQIO_TIER_DEFAULT_LLM",
        "QIOQIO_TIER_FRONTIER_LLM",
        "QIOQIO_RADIX_ADVISOR_LLM",
        "QIOQIO_RADIX_ADVISOR",
        "QIOQIO_RADIX_MAPPER_LLM",
        "QIOQIO_RADIX_MAPPER",
        "QIOQIO_SEMANTIC_SIEVE_LLM",
        "QIOQIO_SEMANTIC_SIEVE",
        "QIOQIO_REFUSAL_JUDGE_LLM",
        "QIOQIO_LLM_REFUSAL_FALLBACK",
        "TSEC_ELITE_LLM",
        "TSEC_FAST_LLM",
    ] {
        for suffix in ["", "_FALLBACK", "_LAST_RESORT"] {
            let prefix = format!("{base}{suffix}");
            for key in read_api_keys(&get_env, &prefix) {
                push_secret(key);
            }
        }
    }
    secrets
}

pub fn collect_env_llm_chain_secrets() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    collect_env_llm_chain_secrets_with(|k| std::env::var(k).ok())
}

type CachedEnvPool = Mutex<Vec<(EnvLlmChainSpec, Arc<FailoverProviderPool>)>>;

fn shared_pool_cache() -> &'static CachedEnvPool {
    static CACHE: OnceLock<CachedEnvPool> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn build_env_targets(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    persist: bool,
) -> Result<Vec<FailoverTarget>> {
    let cache_hint = (profile.model.cache_mode != qioqio_core::CacheMode::Off).then_some(
        qioqio_core::CacheHint {
            mode: profile.model.cache_mode,
            cache_key: None,
        },
    );

    let mut targets = Vec::with_capacity(spec.tiers.len());
    for (idx, tier) in spec.tiers.iter().enumerate() {
        let adapter = tier.protocol.adapter_kind();
        let normalized_url = normalize_v1_base_url(&tier.url);
        let cooldown_fp =
            key_cooldown_fingerprint(&normalized_url, &tier.model, tier.api_key.as_deref());
        let model_group = format!("{normalized_url}::{adapter}::{}", tier.model);
        let mut ep = EndpointOverride::new()
            .with_base_url(normalized_url)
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
        targets.push(
            FailoverTarget::new(provider)
                .with_model_override(qualified)
                .with_cooldown_key(cooldown_fp)
                .with_model_group_key(model_group),
        );
    }
    Ok(targets)
}

pub(crate) fn build_unguarded_env_pool_without_refusal(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<Arc<dyn LlmProvider>> {
    let pool = build_fresh_env_pool_inner(profile, spec, rate_limit_tracker, false)?;
    Ok(pool)
}

fn build_fresh_env_pool(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<Arc<FailoverProviderPool>> {
    build_fresh_env_pool_inner(profile, spec, rate_limit_tracker, true)
}

fn build_fresh_env_pool_inner(
    profile: &ProfileConfig,
    spec: &EnvLlmChainSpec,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
    attach_refusal: bool,
) -> Result<Arc<FailoverProviderPool>> {
    let persist = !cfg!(test);
    let targets = build_env_targets(profile, spec, persist)?;

    let single_tier = targets.len() == 1;
    let (rl_retries, rl_initial, rl_max) = super::llm::transient_backoff_policy(false);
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
    .with_rate_limit_backoff(rl_retries, rl_initial, rl_max);
    if single_tier {
        pool = pool.with_fail_open_on_all_cooldown(true);
    }
    if let Some(tracker) = rate_limit_tracker.clone() {
        pool = pool.with_rate_limit_tracker(tracker);
    }
    if let Some(cooldown_file) = &spec.key_cooldown_file {
        pool = pool.with_key_cooldown_store(Arc::new(KeyCooldownStore::new(cooldown_file)));
    }
    if attach_refusal {
        let get_env = |var: &str| {
            if cfg!(test) {
                None
            } else {
                std::env::var(var).ok()
            }
        };
        let refusal_policy =
            super::llm::resolve_refusal_policy_with(profile, &get_env, false);
        if refusal_policy.is_active() {
            pool = pool.with_refusal_policy(refusal_policy);
            if let Some(judge_chain) = resolve_refusal_judge_env_llm_chain_with(get_env)
                .or_else(|| resolve_supervisor_env_llm_chain_with(get_env))
                && let Ok(judge_pool) = build_unguarded_env_pool_without_refusal(
                    profile,
                    &judge_chain,
                    rate_limit_tracker.clone(),
                )
            {
                pool = pool.with_refusal_judge(judge_pool);
            }
            if let Some(extra_chain) = resolve_refusal_fallback_env_llm_chain_with(get_env)
                && let Ok(extra_targets) = build_env_targets(profile, &extra_chain, persist)
                && !extra_targets.is_empty()
            {
                pool = pool.with_refusal_fallback_targets(extra_targets);
            }
        }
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
        if let Some((_, cached_pool)) = guard.iter().find(|(cached_spec, _)| cached_spec == spec) {
            Arc::clone(cached_pool)
        } else {
            let fresh = build_fresh_env_pool(profile, spec, rate_limit_tracker)?;
            if guard.len() >= 8 {
                guard.remove(0);
            }
            guard.push((spec.clone(), Arc::clone(&fresh)));
            fresh
        }
    } else {
        build_fresh_env_pool(profile, spec, rate_limit_tracker)?
    };

    let guard = Arc::new(PrefixStabilityGuard::new(pool));
    Ok((guard.clone(), Some(guard)))
}

/// Resolves an unguarded `LlmProvider` for asynchronous reasoning supervision: uses a dedicated
/// `QIOQIO_SUPERVISOR_LLM_*` failover pool when configured (unwrapped from `PrefixStabilityGuard`),
/// otherwise returns `fallback_unguarded` so supervisor evaluations never collide with a worker's
/// `PrefixStabilityGuard` baseline.
pub(crate) fn build_supervisor_llm_provider(
    profile: &ProfileConfig,
    fallback_unguarded: Arc<dyn LlmProvider>,
    mock_script_present: bool,
    rate_limit_tracker: Option<Arc<RateLimitTracker>>,
) -> Result<Arc<dyn LlmProvider>> {
    if !mock_script_present
        && let Some(sup_chain) = resolve_supervisor_env_llm_chain()
    {
        let (provider, guard) = build_env_llm_pool(profile, &sup_chain, rate_limit_tracker)?;
        return Ok(guard
            .as_ref()
            .map(|g| Arc::clone(g.inner()))
            .unwrap_or(provider));
    }
    Ok(fallback_unguarded)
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

    #[test]
    fn deep_replan_shorthand_model_inherits_endpoint_and_cascades_failover() {
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://glm.local/api/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-glm-primary-1234"),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("QIOQIO_LLM_FALLBACK_URL", "https://ds.local/v1"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "deepseek-4.1-flash"),
            ("QIOQIO_LLM_FALLBACK_KEY", "sk-ds-fallback-5678"),
            ("QIOQIO_LLM_FALLBACK_PROTOCOL", "openai"),
            ("QIOQIO_DEEP_REPLAN_LLM_MODEL", "glm-5.4"),
        ]);
        assert!(resolve_synth_env_llm_chain_with(&env).is_none());
        let deep = resolve_deep_replan_env_llm_chain_with(&env)
            .expect("shorthand deep_replan model resolves");
        let models: Vec<&str> = deep.tiers.iter().map(|t| t.model.as_str()).collect();
        assert_eq!(models, vec!["glm-5.4", "glm-5.3", "deepseek-4.1-flash"]);
        assert_eq!(deep.tiers[0].url, "https://glm.local/api/anthropic");
        assert_eq!(deep.tiers[0].api_key.as_deref(), Some("sk-glm-primary-1234"));
        assert_eq!(deep.tiers[0].protocol, EnvLlmProtocol::Anthropic);
        assert_eq!(deep.tiers[2].protocol, EnvLlmProtocol::OpenAi);
    }

    #[test]
    fn synth_custom_url_does_not_leak_primary_api_key() {
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://glm.local/api/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-glm-secret-1234"),
            ("QIOQIO_SYNTH_LLM_URL", "https://other.local/v1"),
            ("QIOQIO_SYNTH_LLM_MODEL", "custom-synth"),
            ("QIOQIO_SYNTH_LLM_PROTOCOL", "openai"),
        ]);
        let synth = resolve_synth_env_llm_chain_with(&env).expect("custom synth chain");
        assert_eq!(synth.tiers[0].model, "custom-synth");
        assert_eq!(synth.tiers[0].api_key, None);
        assert_eq!(synth.tiers[1].model, "glm-5.3");
        assert_eq!(synth.tiers[1].api_key.as_deref(), Some("sk-glm-secret-1234"));
    }

    #[test]
    fn council_resolves_indexed_heterogeneous_and_shorthand_models_deduplicated() {
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://glm.local/api/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-glm-primary-1234"),
            ("QIOQIO_LLM_FALLBACK_URL", "https://ds.local/v1"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "deepseek-4.1-flash"),
            ("QIOQIO_LLM_FALLBACK_PROTOCOL", "openai"),
            ("QIOQIO_COUNCIL_1_LLM_URL", "https://peer.local/v1"),
            ("QIOQIO_COUNCIL_1_LLM_MODEL", "peer-reasoner"),
            ("QIOQIO_COUNCIL_1_LLM_KEY", "sk-peer-secret-9999"),
            ("QIOQIO_COUNCIL_1_LLM_PROTOCOL", "openai"),
            ("QIOQIO_COUNCIL_MODELS", "glm-5.4, glm-5.4"),
        ]);
        let members = resolve_council_env_llm_chains_with(&env);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].label, "council-1");
        assert_eq!(members[0].chain.primary().model, "peer-reasoner");
        assert_eq!(members[0].chain.primary().protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(
            members[0].chain.primary().api_key.as_deref(),
            Some("sk-peer-secret-9999")
        );
        assert_eq!(members[1].chain.primary().model, "glm-5.4");
        assert_eq!(
            members[1].chain.primary().api_key.as_deref(),
            Some("sk-glm-primary-1234")
        );
        // Advisory council seats stay isolated on their own configured channel (no silent cascade
        // into base tiers) so an out-of-quota peer channel is cleanly skipped without impersonation.
        let seat0_models: Vec<&str> = members[0]
            .chain
            .tiers
            .iter()
            .map(|t| t.model.as_str())
            .collect();
        assert_eq!(seat0_models, vec!["peer-reasoner"]);
        let seat1_models: Vec<&str> = members[1]
            .chain
            .tiers
            .iter()
            .map(|t| t.model.as_str())
            .collect();
        assert_eq!(seat1_models, vec!["glm-5.4"]);
    }

    #[test]
    fn fallback_shorthand_inherits_primary_url_and_key_without_leaking_cross_host() {
        let same_host = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://glm.local/api/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-glm-runtime-key"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "glm-5.4"),
        ]);
        let chain = resolve_env_llm_chain_with(&same_host).expect("same-host fallback chain");
        assert_eq!(chain.tiers.len(), 2);
        assert_eq!(chain.tiers[0].model, "glm-5.3");
        assert_eq!(chain.tiers[1].model, "glm-5.4");
        assert_eq!(chain.tiers[1].url, "https://glm.local/api/anthropic");
        assert_eq!(chain.tiers[1].api_key.as_deref(), Some("sk-glm-runtime-key"));

        let diff_host = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://glm.local/api/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-glm-runtime-key"),
            ("QIOQIO_LLM_FALLBACK_URL", "https://other.local/v1"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "other-model"),
        ]);
        let chain2 = resolve_env_llm_chain_with(&diff_host).expect("diff-host fallback chain");
        assert_eq!(chain2.tiers[1].url, "https://other.local/v1");
        assert_eq!(chain2.tiers[1].api_key, None);
    }

    #[test]
    fn multi_key_comma_expansion_preserves_within_family_order_and_redacts_all_keys() {
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://api.example.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "model-alpha"),
            (
                "QIOQIO_LLM_KEY",
                " sk-alpha-key-0001 , sk-alpha-key-0002, , sk-alpha-key-0001 ",
            ),
            ("QIOQIO_LLM_KEYS", "sk-alpha-key-0002, sk-alpha-key-0003"),
            ("QIOQIO_LLM_FALLBACK_URL", "https://backup.example.local/v1"),
            ("QIOQIO_LLM_FALLBACK_MODEL", "model-beta"),
            ("QIOQIO_LLM_FALLBACK_PROTOCOL", "openai"),
            (
                "QIOQIO_LLM_FALLBACK_KEYS",
                "sk-beta-key-0001,sk-beta-key-0002",
            ),
        ]);
        let spec = resolve_env_llm_chain_with(&env).expect("multi-key chain resolves");
        let labels: Vec<&str> = spec.tiers.iter().map(|t| t.label.as_str()).collect();
        let keys: Vec<Option<&str>> = spec.tiers.iter().map(|t| t.api_key.as_deref()).collect();
        let models: Vec<&str> = spec.tiers.iter().map(|t| t.model.as_str()).collect();

        assert_eq!(
            labels,
            vec![
                "primary-k0",
                "primary-k1",
                "primary-k2",
                "fallback-k0",
                "fallback-k1",
            ]
        );
        assert_eq!(
            models,
            vec![
                "model-alpha",
                "model-alpha",
                "model-alpha",
                "model-beta",
                "model-beta",
            ]
        );
        assert_eq!(
            keys,
            vec![
                Some("sk-alpha-key-0001"),
                Some("sk-alpha-key-0002"),
                Some("sk-alpha-key-0003"),
                Some("sk-beta-key-0001"),
                Some("sk-beta-key-0002"),
            ]
        );

        let secrets = spec.secret_literals();
        assert_eq!(
            secrets,
            vec![
                "sk-alpha-key-0001".to_owned(),
                "sk-alpha-key-0002".to_owned(),
                "sk-alpha-key-0003".to_owned(),
                "sk-beta-key-0001".to_owned(),
                "sk-beta-key-0002".to_owned(),
            ]
        );

        // Single-key backward compatibility keeps exact label without `-k0` suffix.
        let single = resolve_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "https://api.example.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "model-alpha"),
            ("QIOQIO_LLM_KEY", "sk-single-key-9999"),
        ]))
        .expect("single key chain");
        assert_eq!(single.tiers.len(), 1);
        assert_eq!(single.tiers[0].label, "primary");
        assert_eq!(single.tiers[0].api_key.as_deref(), Some("sk-single-key-9999"));
        assert!(
            single.key_cooldown_file.is_none(),
            "key cooldown persistence must be OFF by default when QIOQIO_KEY_COOLDOWN_FILE is unset"
        );
    }

    #[tokio::test]
    async fn opt_in_key_cooldown_file_persists_across_pools_without_leaking_secrets() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-llm-chain-cd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cooldown_path = dir.join("key_cooldown.json");
        let primary_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backup_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_url = format!("http://{}/anthropic", primary_listener.local_addr().unwrap());
        let backup_url = format!("http://{}", backup_listener.local_addr().unwrap());

        let secret_primary = "sk-primary-secret-never-on-disk";
        let secret_backup = "sk-backup-secret-never-on-disk";
        let cooldown_str = cooldown_path.display().to_string();
        let spec = resolve_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", &primary_url),
            ("QIOQIO_LLM_MODEL", "primary-m"),
            ("QIOQIO_LLM_KEY", secret_primary),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("QIOQIO_LLM_FALLBACK_URL", &backup_url),
            ("QIOQIO_LLM_FALLBACK_MODEL", "backup-m"),
            ("QIOQIO_LLM_FALLBACK_KEY", secret_backup),
            ("QIOQIO_LLM_FALLBACK_PROTOCOL", "openai"),
            ("QIOQIO_LLM_BREAKER_THRESHOLD", "1"),
            ("QIOQIO_KEY_COOLDOWN_FILE", &cooldown_str),
        ]))
        .unwrap();
        assert_eq!(spec.key_cooldown_file.as_deref(), Some(cooldown_path.as_path()));

        let p_task = tokio::spawn(serve_once(
            primary_listener,
            "402 Payment Required",
            "application/json",
            r#"{"error":{"type":"billing_error","message":"insufficient balance"}}"#,
        ));
        let b_task = tokio::spawn(async move {
            serve_once(
                backup_listener,
                "200 OK",
                "application/json",
                r#"{"id":"1","model":"backup-m","choices":[{"index":0,"message":{"role":"assistant","content":"ok-1"},"finish_reason":"stop"}]}"#,
            )
            .await
        });

        let profile = ProfileConfig::default();
        let (provider1, _) = build_env_llm_pool(&profile, &spec, None).unwrap();
        let r1 = provider1
            .complete(LlmRequest {
                model: "primary-m".to_owned(),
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
        assert_eq!(r1.content, "ok-1");
        let _ = p_task.await.unwrap();
        let _ = b_task.await.unwrap();

        let disk = std::fs::read_to_string(&cooldown_path).expect("cooldown file created");
        assert!(!disk.contains(secret_primary));
        assert!(!disk.contains(secret_backup));
        let expected_fp = key_cooldown_fingerprint(
            &normalize_v1_base_url(&primary_url),
            "primary-m",
            Some(secret_primary),
        );
        assert!(disk.contains(&expected_fp), "expected fingerprint in {disk}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_supervisor_env_llm_chain_with_shorthand_and_failover_cascade() {
        assert!(resolve_supervisor_env_llm_chain_with(env_lookup(&[])).is_none());

        let spec = resolve_supervisor_env_llm_chain_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "http://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-primary-123456"),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("QIOQIO_SUPERVISOR_LLM_MODEL", "glm-4-flash"),
        ]))
        .expect("shorthand supervisor chain resolves");
        assert_eq!(spec.tiers.len(), 2);
        assert_eq!(spec.tiers[0].model, "glm-4-flash");
        assert_eq!(spec.tiers[0].url, "http://primary.local/anthropic");
        assert_eq!(spec.tiers[0].api_key.as_deref(), Some("sk-primary-123456"));
        assert_eq!(spec.tiers[1].model, "glm-5.3");
    }

    #[test]
    fn resolves_named_tier_chains_with_cross_provider_isolation_and_tsec_fallbacks() {
        // 1. Direct QIOQIO_TIER_* cross-provider override never leaks primary key onto custom URL.
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-primary-secret-0001"),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("QIOQIO_TIER_FAST_LLM_URL", "https://fast.openai.local/v1"),
            ("QIOQIO_TIER_FAST_LLM_MODEL", "gpt-4o-mini"),
            ("QIOQIO_TIER_FAST_LLM_PROTOCOL", "openai"),
            ("QIOQIO_TIER_DEFAULT_LLM_MODEL", "glm-5.3-tuned"),
            ("QIOQIO_TIER_FRONTIER_LLM_URL", "https://frontier.local/v1"),
            ("QIOQIO_TIER_FRONTIER_LLM_MODEL", "frontier-opus"),
            ("QIOQIO_TIER_FRONTIER_LLM_KEY", "sk-frontier-secret-9999"),
            ("QIOQIO_TIER_FRONTIER_LLM_FALLBACK_URL", "https://backup.local/v1"),
            ("QIOQIO_TIER_FRONTIER_LLM_FALLBACK_MODEL", "frontier-backup"),
            ("QIOQIO_TIER_FRONTIER_LLM_FALLBACK_KEY", "sk-frontier-bk-8888"),
            ("QIOQIO_TIER_FRONTIER_LLM_FALLBACK_PROTOCOL", "openai"),
            ("QIOQIO_TIER_FRONTIER_LLM_TIER_TIMEOUT_MS", "45000"),
            ("QIOQIO_TIER_FRONTIER_LLM_BREAKER_THRESHOLD", "5"),
            // Even when TSEC_* are set, explicit QIOQIO_TIER_* takes precedence.
            ("TSEC_ELITE_LLM_MODEL", "tsec-ignored-elite"),
            ("TSEC_FAST_LLM_MODEL", "tsec-ignored-fast"),
        ]);

        let fast = resolve_named_tier_env_llm_chain_with("fast", &env).expect("fast resolves");
        assert_eq!(fast.tiers.len(), 1);
        assert_eq!(fast.primary().model, "gpt-4o-mini");
        assert_eq!(fast.primary().protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(fast.primary().url, "https://fast.openai.local/v1");
        assert_eq!(fast.primary().api_key, None);

        let default_tier =
            resolve_named_tier_env_llm_chain_with("DEFAULT", &env).expect("default resolves");
        assert_eq!(default_tier.primary().model, "glm-5.3-tuned");
        assert_eq!(default_tier.primary().url, "https://primary.local/anthropic");
        assert_eq!(
            default_tier.primary().api_key.as_deref(),
            Some("sk-primary-secret-0001")
        );

        let frontier =
            resolve_named_tier_env_llm_chain_with("frontier", &env).expect("frontier resolves");
        assert_eq!(frontier.tiers.len(), 2);
        assert_eq!(frontier.tiers[0].model, "frontier-opus");
        assert_eq!(
            frontier.tiers[0].api_key.as_deref(),
            Some("sk-frontier-secret-9999")
        );
        assert_eq!(frontier.tiers[1].model, "frontier-backup");
        assert_eq!(frontier.tiers[1].protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(frontier.tier_timeout_ms, 45_000);
        assert_eq!(frontier.breaker_threshold, 5);

        // 2. TSec backward compatibility: TSEC_ELITE_LLM_* -> frontier, TSEC_FAST_LLM_* -> fast.
        let tsec_env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-primary-secret-0001"),
            ("QIOQIO_LLM_PROTOCOL", "anthropic"),
            ("TSEC_ELITE_LLM_MODEL", "claude-opus-4-6"),
            ("TSEC_FAST_LLM_URL", "https://fast.other.local/v1"),
            ("TSEC_FAST_LLM_MODEL", "fast-other"),
            ("TSEC_FAST_LLM_PROTOCOL", "openai"),
        ]);
        let tsec_frontier = resolve_named_tier_env_llm_chain_with("frontier", &tsec_env)
            .expect("TSEC_ELITE_LLM falls back to frontier");
        assert_eq!(tsec_frontier.primary().model, "claude-opus-4-6");
        assert_eq!(
            tsec_frontier.primary().url,
            "https://primary.local/anthropic"
        );
        assert_eq!(
            tsec_frontier.primary().api_key.as_deref(),
            Some("sk-primary-secret-0001")
        );
        assert_eq!(tsec_frontier.primary().protocol, EnvLlmProtocol::Anthropic);

        let tsec_fast = resolve_named_tier_env_llm_chain_with("fast", &tsec_env)
            .expect("TSEC_FAST_LLM falls back to fast");
        assert_eq!(tsec_fast.primary().model, "fast-other");
        assert_eq!(tsec_fast.primary().protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(
            tsec_fast.primary().api_key, None,
            "TSEC_FAST_LLM with distinct URL must never inherit primary key"
        );
        assert!(resolve_named_tier_env_llm_chain_with("default", &tsec_env).is_none());
    }

    #[test]
    fn collect_env_llm_chain_secrets_includes_named_tiers_and_tsec_keys() {
        let secrets = collect_env_llm_chain_secrets_with(env_lookup(&[
            ("QIOQIO_LLM_URL", "https://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-primary-secret-1111"),
            ("QIOQIO_TIER_FAST_LLM_URL", "https://fast.local/v1"),
            ("QIOQIO_TIER_FAST_LLM_MODEL", "fast-m"),
            ("QIOQIO_TIER_FAST_LLM_KEYS", "sk-fast-k1-2222, sk-fast-k2-3333"),
            ("QIOQIO_TIER_DEFAULT_LLM_KEY", "sk-default-k1-4444"),
            ("QIOQIO_TIER_FRONTIER_LLM_URL", "https://frontier.local/v1"),
            ("QIOQIO_TIER_FRONTIER_LLM_MODEL", "frontier-m"),
            ("QIOQIO_TIER_FRONTIER_LLM_KEY", "sk-frontier-k1-5555"),
            ("TSEC_ELITE_LLM_KEY", "sk-tsec-elite-6666"),
            ("TSEC_FAST_LLM_KEYS", "sk-tsec-fast-7777"),
        ]));
        for expected in [
            "sk-primary-secret-1111",
            "sk-fast-k1-2222",
            "sk-fast-k2-3333",
            "sk-default-k1-4444",
            "sk-frontier-k1-5555",
            "sk-tsec-elite-6666",
            "sk-tsec-fast-7777",
        ] {
            assert!(
                secrets.iter().any(|s| s == expected),
                "missing secret '{expected}' from {secrets:?}"
            );
        }
    }

    #[test]
    fn resolves_max_frontier_slots_with_fallback_and_clamping() {
        assert_eq!(
            resolve_max_frontier_slots_with(env_lookup(&[])),
            DEFAULT_MAX_FRONTIER_SLOTS
        );
        assert_eq!(
            resolve_max_frontier_slots_with(env_lookup(&[("TSEC_MAX_ELITE_SLOTS", "4")])),
            4
        );
        assert_eq!(
            resolve_max_frontier_slots_with(env_lookup(&[
                ("TSEC_MAX_ELITE_SLOTS", "4"),
                ("QIOQIO_MAX_FRONTIER_SLOTS", "3"),
            ])),
            3
        );
        assert_eq!(
            resolve_max_frontier_slots_with(env_lookup(&[("QIOQIO_MAX_FRONTIER_SLOTS", "0")])),
            1
        );
        assert_eq!(
            resolve_max_frontier_slots_with(env_lookup(&[
                ("QIOQIO_MAX_FRONTIER_SLOTS", "not-a-number"),
                ("TSEC_MAX_ELITE_SLOTS", "5"),
            ])),
            5
        );
    }

    #[test]
    fn resolves_radix_advisor_and_mapper_chains_and_collects_secrets() {
        let env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://primary.local/anthropic"),
            ("QIOQIO_LLM_MODEL", "glm-5.3"),
            ("QIOQIO_LLM_KEY", "sk-primary-1111"),
            ("QIOQIO_TIER_FRONTIER_LLM_MODEL", "frontier-fallback"),
            ("QIOQIO_RADIX_ADVISOR_URL", "https://advisor.local/v1"),
            ("QIOQIO_RADIX_ADVISOR_MODEL", "glm-5.3-advisor"),
            ("QIOQIO_RADIX_ADVISOR_KEY", "sk-advisor-secret-2222"),
            ("QIOQIO_RADIX_ADVISOR_PROTOCOL", "openai"),
            ("QIOQIO_RADIX_MAPPER_MODEL", "deepseek-flash"),
            ("QIOQIO_RADIX_MAPPER_LLM_KEY", "sk-mapper-secret-3333"),
        ]);

        let advisor = resolve_radix_advisor_env_llm_chain_with(&env).expect("advisor resolves");
        assert_eq!(advisor.primary().model, "glm-5.3-advisor");
        assert_eq!(advisor.primary().protocol, EnvLlmProtocol::OpenAi);
        assert_eq!(
            advisor.primary().api_key.as_deref(),
            Some("sk-advisor-secret-2222")
        );

        let mapper = resolve_radix_mapper_env_llm_chain_with(&env).expect("mapper resolves");
        assert_eq!(mapper.primary().model, "deepseek-flash");
        assert_eq!(mapper.primary().url, "https://primary.local/anthropic");
        assert_eq!(mapper.primary().api_key.as_deref(), Some("sk-primary-1111"));

        let secrets = collect_env_llm_chain_secrets_with(&env);
        assert!(secrets.contains(&"sk-advisor-secret-2222".to_owned()));
        assert!(secrets.contains(&"sk-mapper-secret-3333".to_owned()));

        // Single-model deployment without explicit advisor/frontier tier falls back to base chain.
        let single_env = env_lookup(&[
            ("QIOQIO_LLM_URL", "https://single.local/v1"),
            ("QIOQIO_LLM_MODEL", "qwen4-35b"),
            ("QIOQIO_LLM_KEY", "sk-single-9999"),
            ("QIOQIO_LLM_PROTOCOL", "openai"),
        ]);
        let single_advisor =
            resolve_radix_advisor_env_llm_chain_with(&single_env).expect("single-model advisor fallback");
        assert_eq!(single_advisor.primary().model, "qwen4-35b");
        assert_eq!(single_advisor.primary().url, "https://single.local/v1");
    }
}
