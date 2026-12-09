use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use qioqio_profiles::{ProfileConfig, UserAuxConfig};
use serde_json::Value;

use super::scanner::{ScannerEnv, scan_host_credentials};
use super::store::{load_credentials, resolve_provider_auth};
use super::{
    CredSourceKind, DEFAULT_OLLAMA_BASE_URL, canonical_provider_name, is_known_genai_adapter,
};
use crate::wiring::is_offline_env;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelSource {
    Active,
    Recent,
    LiveEndpoint,
    ExternalAgent(CredSourceKind),
    StoredConfig,
    BuiltinCatalog,
}

impl ModelSource {
    pub fn short_badge(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Recent => "recent",
            Self::LiveEndpoint => "live",
            Self::ExternalAgent(kind) => kind.display_label(),
            Self::StoredConfig => "saved",
            Self::BuiltinCatalog => "built-in",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub model_id: String,
    pub provider: String,
    pub source: ModelSource,
    pub base_url: Option<String>,
    pub adapter_kind: Option<String>,
    pub has_credential: bool,
    pub source_label: String,
}

pub fn builtin_models_for_provider(provider: &str) -> &'static [&'static str] {
    match canonical_provider_name(provider).as_str() {
        "anthropic" => &[
            "claude-sonnet-4-5",
            "claude-opus-4-1",
            "claude-3-7-sonnet-latest",
            "claude-3-5-haiku-latest",
        ],
        "openai" | "codex" => &[
            "gpt-5-codex",
            "gpt-5.2-codex",
            "gpt-4o",
            "gpt-4.1",
            "o3",
            "o4-mini",
        ],
        "deepseek" => &["deepseek-chat", "deepseek-reasoner"],
        "gemini" => &["gemini-2.5-pro", "gemini-2.5-flash"],
        "openrouter" => &[
            "anthropic/claude-sonnet-4.5",
            "openai/gpt-5-codex",
            "deepseek/deepseek-reasoner",
            "google/gemini-2.5-pro",
        ],
        "xai" => &["grok-3", "grok-3-mini"],
        "groq" => &["llama-3.3-70b-versatile", "qwen-qwq-32b"],
        "mistral" => &["mistral-large-latest", "codestral-latest"],
        "ollama" => &["llama3.2", "qwen2.5-coder:32b", "deepseek-r1:14b"],
        "zai-coding-cn" | "zai-coding" | "zai" | "zhipu" => &[
            "glm-5.4",
            "glm-5.3",
            "glm-5.3-flash",
            "glm-5.3-highspeed",
            "glm-4.6v",
        ],
        _ => &[],
    }
}

pub fn default_base_url_for_provider(provider: &str) -> Option<&'static str> {
    match canonical_provider_name(provider).as_str() {
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "openai" | "codex" => Some("https://api.openai.com/v1"),
        "deepseek" => Some("https://api.deepseek.com/v1"),
        "gemini" => Some("https://generativelanguage.googleapis.com/v1beta"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "groq" => Some("https://api.groq.com/openai/v1"),
        "xai" => Some("https://api.x.ai/v1"),
        "mistral" => Some("https://api.mistral.ai/v1"),
        "cohere" => Some("https://api.cohere.ai/compatibility/v1"),
        "ollama" => Some(DEFAULT_OLLAMA_BASE_URL),
        "zai-coding-cn" | "zhipu-coding-cn" => {
            Some("https://open.bigmodel.cn/api/coding/paas/v4")
        }
        "zai-coding" => Some("https://api.z.ai/api/coding/paas/v4"),
        "zai" | "zhipu" => Some("https://open.bigmodel.cn/api/paas/v4"),
        _ => None,
    }
}

fn push_unique_model(
    out: &mut Vec<DiscoveredModel>,
    seen: &mut BTreeSet<(String, String)>,
    cand: DiscoveredModel,
) {
    let prov = canonical_provider_name(&cand.provider);
    let model = cand.model_id.trim();
    if model.is_empty() || prov.is_empty() {
        return;
    }
    if seen.insert((prov.clone(), model.to_owned())) {
        out.push(DiscoveredModel {
            provider: prov,
            model_id: model.to_owned(),
            ..cand
        });
    }
}

/// Collects deduplicated offline + cached-live model candidates ordered by relevance:
/// active/recent -> cached live `/models` -> external agent configs -> stored credentials -> built-in vendor catalog.
pub fn collect_local_model_candidates(
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
    live_cache: &[DiscoveredModel],
) -> Vec<DiscoveredModel> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    let active_prov = canonical_provider_name(&profile.model.provider);
    let creds = load_credentials(qioqio_home).unwrap_or_default();
    let report = scan_host_credentials(env);

    let mut ready_providers = BTreeSet::new();
    for (prov, entry) in &creds.providers {
        if entry.api_key.as_deref().is_some_and(|k| !k.trim().is_empty())
            || entry.external_ref.is_some()
        {
            ready_providers.insert(canonical_provider_name(prov));
        }
    }
    for c in &report.credentials {
        if c.secret.is_some() {
            ready_providers.insert(canonical_provider_name(&c.provider));
        }
    }

    let is_ready = |prov: &str| {
        let cp = canonical_provider_name(prov);
        ready_providers.contains(&cp) || (cp == "ollama" && active_prov == "ollama")
    };

    if !profile.model.default_model.trim().is_empty() {
        push_unique_model(
            &mut out,
            &mut seen,
            DiscoveredModel {
                model_id: profile.model.default_model.clone(),
                provider: active_prov.clone(),
                source: ModelSource::Active,
                base_url: None,
                adapter_kind: None,
                has_credential: is_ready(&active_prov),
                source_label: "active".to_owned(),
            },
        );
    }

    for recent in &user_aux.recent_models {
        push_unique_model(
            &mut out,
            &mut seen,
            DiscoveredModel {
                model_id: recent.clone(),
                provider: active_prov.clone(),
                source: ModelSource::Recent,
                base_url: None,
                adapter_kind: None,
                has_credential: is_ready(&active_prov),
                source_label: "recent".to_owned(),
            },
        );
    }

    for m in live_cache {
        push_unique_model(&mut out, &mut seen, m.clone());
    }

    // External agent discovered models (Pi models.json / Codex / Claude / Gemini / Aider)
    for c in &report.credentials {
        if matches!(
            c.source,
            CredSourceKind::Pi
                | CredSourceKind::OpenCode
                | CredSourceKind::Codex
                | CredSourceKind::Claude
                | CredSourceKind::Gemini
                | CredSourceKind::ZCode
                | CredSourceKind::Aider
        ) {
            let mut mlist = c.models.clone();
            if let Some(hint) = &c.model_hint
                && !mlist.contains(hint)
            {
                mlist.insert(0, hint.clone());
            }
            for mid in mlist {
                push_unique_model(
                    &mut out,
                    &mut seen,
                    DiscoveredModel {
                        model_id: mid,
                        provider: c.provider.clone(),
                        source: ModelSource::ExternalAgent(c.source),
                        base_url: c.base_url.clone(),
                        adapter_kind: c.adapter_kind.clone(),
                        has_credential: c.secret.is_some() || is_ready(&c.provider),
                        source_label: c.source.display_label().to_owned(),
                    },
                );
            }
        }
    }

    for (prov, entry) in &creds.providers {
        if let Some(mid) = &entry.model {
            push_unique_model(
                &mut out,
                &mut seen,
                DiscoveredModel {
                    model_id: mid.clone(),
                    provider: prov.clone(),
                    source: ModelSource::StoredConfig,
                    base_url: entry.base_url.clone(),
                    adapter_kind: entry.adapter_kind.clone(),
                    has_credential: is_ready(prov),
                    source_label: "credentials.toml".to_owned(),
                },
            );
        }
    }

    // Active provider built-in models first
    for &mid in builtin_models_for_provider(&active_prov) {
        push_unique_model(
            &mut out,
            &mut seen,
            DiscoveredModel {
                model_id: mid.to_owned(),
                provider: active_prov.clone(),
                source: ModelSource::BuiltinCatalog,
                base_url: None,
                adapter_kind: None,
                has_credential: is_ready(&active_prov),
                source_label: "built-in".to_owned(),
            },
        );
    }

    // Ready external/configured providers' built-in catalogs
    for prov in &ready_providers {
        for &mid in builtin_models_for_provider(prov) {
            push_unique_model(
                &mut out,
                &mut seen,
                DiscoveredModel {
                    model_id: mid.to_owned(),
                    provider: prov.clone(),
                    source: ModelSource::BuiltinCatalog,
                    base_url: None,
                    adapter_kind: None,
                    has_credential: true,
                    source_label: "built-in".to_owned(),
                },
            );
        }
    }

    // Remaining major built-in vendor models
    for prov in [
        "anthropic",
        "openai",
        "deepseek",
        "gemini",
        "openrouter",
        "xai",
        "groq",
        "mistral",
        "ollama",
    ] {
        for &mid in builtin_models_for_provider(prov) {
            push_unique_model(
                &mut out,
                &mut seen,
                DiscoveredModel {
                    model_id: mid.to_owned(),
                    provider: prov.to_owned(),
                    source: ModelSource::BuiltinCatalog,
                    base_url: None,
                    adapter_kind: None,
                    has_credential: is_ready(prov),
                    source_label: "built-in".to_owned(),
                },
            );
        }
    }

    out
}

fn parse_models_json_body(provider: &str, body: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(arr) = body.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                ids.push(id.to_owned());
            }
        }
    } else if let Some(arr) = body.get("models").and_then(Value::as_array) {
        let strip_gemini = canonical_provider_name(provider) == "gemini";
        for item in arr {
            let raw = item
                .as_str()
                .or_else(|| item.get("name").and_then(Value::as_str))
                .or_else(|| item.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(name) = raw {
                let cleaned = if strip_gemini {
                    name.strip_prefix("models/").unwrap_or(name)
                } else {
                    name
                };
                if !cleaned.is_empty() {
                    ids.push(cleaned.to_owned());
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

fn build_models_probe_url(
    provider: &str,
    adapter_kind: Option<&str>,
    base_url: Option<&str>,
    api_key: &str,
) -> Option<(String, String)> {
    let cp = canonical_provider_name(provider);
    let raw_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_base_url_for_provider(&cp))?;
    let trimmed = raw_base.trim_end_matches('/');

    let adapter = adapter_kind
        .map(str::trim)
        .filter(|s| is_known_genai_adapter(s))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if is_known_genai_adapter(&cp) {
                cp.clone()
            } else {
                "openai".to_owned()
            }
        });

    if adapter == "ollama" || cp == "ollama" {
        let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
        return Some((format!("{root}/api/tags"), "ollama".to_owned()));
    }
    if adapter == "gemini" || cp == "gemini" {
        return Some((format!("{trimmed}/models?key={api_key}"), "gemini".to_owned()));
    }
    let url = if trimmed.ends_with("/models") {
        trimmed.to_owned()
    } else if crate::auth::has_versioned_api_path(trimmed) {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    };
    Some((url, adapter))
}

/// Fetches live `/models` list from a single provider endpoint (bounded timeout, non-fatal).
pub async fn fetch_models_from_endpoint(
    client: &reqwest::Client,
    provider: &str,
    adapter_kind: Option<&str>,
    base_url: Option<&str>,
    api_key: &str,
) -> Vec<DiscoveredModel> {
    let Some((url, adapter)) = build_models_probe_url(provider, adapter_kind, base_url, api_key)
    else {
        return Vec::new();
    };

    let mut req = client.get(&url);
    if adapter == "anthropic" {
        req = req
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .bearer_auth(api_key);
    } else if adapter != "gemini" && !api_key.trim().is_empty() && adapter != "ollama" {
        req = req.bearer_auth(api_key);
    }

    let Ok(resp) = req.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(val) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let ids = parse_models_json_body(provider, &val);
    let canon = canonical_provider_name(provider);
    ids.into_iter()
        .map(|model_id| DiscoveredModel {
            model_id,
            provider: canon.clone(),
            source: ModelSource::LiveEndpoint,
            base_url: base_url.map(str::to_owned),
            adapter_kind: Some(adapter.clone()),
            has_credential: true,
            source_label: "live /models".to_owned(),
        })
        .collect()
}

/// Queries live `/models` endpoints in parallel across configured providers (empty when `QIOQIO_OFFLINE=1`).
pub async fn fetch_live_models_for_configured_providers(
    profile: &ProfileConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
) -> Vec<DiscoveredModel> {
    if is_offline_env() {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return Vec::new();
    };

    let mut targets: BTreeSet<String> = BTreeSet::new();
    targets.insert(canonical_provider_name(&profile.model.provider));
    if let Ok(creds) = load_credentials(qioqio_home) {
        for prov in creds.providers.keys() {
            targets.insert(canonical_provider_name(prov));
        }
    }
    let report = scan_host_credentials(env);
    for cred in report.credentials {
        if cred.secret.is_some() {
            targets.insert(canonical_provider_name(&cred.provider));
        }
    }

    let mut handles = Vec::new();
    for prov in targets {
        let Ok(Some(auth)) = resolve_provider_auth(Some(qioqio_home), &prov, env) else {
            continue;
        };
        let key = auth.api_key.unwrap_or_default();
        if key.trim().is_empty() && prov != "ollama" {
            continue;
        }
        let client_c = client.clone();
        handles.push(tokio::spawn(async move {
            fetch_models_from_endpoint(
                &client_c,
                &prov,
                auth.adapter_kind.as_deref(),
                auth.base_url.as_deref(),
                &key,
            )
            .await
        }));
    }

    let mut merged = Vec::new();
    let mut seen = BTreeSet::new();
    for h in handles {
        if let Ok(list) = h.await {
            for item in list {
                push_unique_model(&mut merged, &mut seen, item);
            }
        }
    }
    merged
}
