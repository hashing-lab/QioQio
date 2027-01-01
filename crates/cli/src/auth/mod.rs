pub mod auth_cli;
pub mod file_keychain;
pub mod gateway;
pub mod migrate_gateway;
pub mod model_discovery;
pub mod scanner;
mod scanner_agents;
mod scanner_zcode;
pub(crate) use scanner_zcode::is_forbidden_antigravity_provider;
pub mod store;
#[cfg(test)]
mod tests_auth;
#[cfg(test)]
mod tests_gateway;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub const BUILTIN_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "deepseek",
    "gemini",
    "openrouter",
    "ollama",
    "custom",
];

pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";

/// Normalizes common provider aliases (`open_router` -> `openrouter`, `google` -> `gemini`).
pub fn canonical_provider_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "open_router" => "openrouter".to_owned(),
        "google" => "gemini".to_owned(),
        _ => lower,
    }
}

/// Returns `true` when `name` corresponds to a built-in `genai` adapter kind.
pub fn is_known_genai_adapter(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "anthropic"
            | "openai"
            | "openai_resp"
            | "gemini"
            | "deepseek"
            | "openrouter"
            | "open_router"
            | "groq"
            | "xai"
            | "cohere"
            | "mistral"
            | "ollama"
    )
}

/// Maps Pi Agent `models.json` `"api"` identifiers to `genai` adapter kinds.
pub fn map_pi_api_to_adapter_kind(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("anthropic") {
        Some("anthropic".to_owned())
    } else if lower.contains("google") || lower.contains("gemini") {
        Some("gemini".to_owned())
    } else if lower.contains("responses") || lower == "openai_resp" {
        Some("openai_resp".to_owned())
    } else if lower.contains("ollama") {
        Some("ollama".to_owned())
    } else if lower.contains("openai") {
        Some("openai".to_owned())
    } else if is_known_genai_adapter(&lower) {
        Some(lower)
    } else {
        None
    }
}

/// Returns `true` when `stripped` already ends with a versioned API path segment like `/v1`, `/v1beta`, or `/v4`.
pub(crate) fn has_versioned_api_path(stripped: &str) -> bool {
    let seg = stripped.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut chars = seg.chars();
    matches!(chars.next(), Some('v' | 'V'))
        && chars.next().is_some_and(|c| c.is_ascii_digit())
}

/// Masks a secret string without panicking on multi-byte UTF-8 or short keys.
pub fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let n = chars.len();
    if n < 8 {
        return "****".to_owned();
    }
    let tail: String = chars[n - 4..].iter().collect();
    if n <= 10 {
        format!("****{tail}")
    } else if n <= 13 {
        let head: String = chars[..3].iter().collect();
        format!("{head}...{tail}")
    } else {
        let head: String = chars[..6].iter().collect();
        format!("{head}...{tail}")
    }
}

/// Validates a custom OpenAI-compatible `base_url` (must use `http://` or `https://` with non-empty host).
pub fn validate_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("invalid base_url: must not be empty");
    }
    if trimmed.chars().any(char::is_whitespace) {
        bail!("invalid base_url '{trimmed}': must not contain whitespace");
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        let _ = r;
        &trimmed["https://".len()..]
    } else if let Some(r) = lower.strip_prefix("http://") {
        let _ = r;
        &trimmed["http://".len()..]
    } else {
        bail!("invalid base_url '{trimmed}': must start with http:// or https://");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() || authority.contains('@') {
        bail!("invalid base_url '{trimmed}': missing valid host");
    }
    Ok(trimmed.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthKind {
    ApiKey,
    OAuthSubscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredSourceKind {
    StoreImported,
    StoreManual,
    ExternalRef,
    Pi,
    OpenCode,
    Codex,
    Claude,
    Gemini,
    ZCode,
    Aider,
    Env,
    Ollama,
}

impl CredSourceKind {
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::StoreImported => "credentials.toml (imported)",
            Self::StoreManual => "credentials.toml (manual)",
            Self::ExternalRef => "external_ref",
            Self::Pi => "Pi",
            Self::OpenCode => "OpenCode",
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Gemini => "Gemini",
            Self::ZCode => "ZCode",
            Self::Aider => "Aider",
            Self::Env => "env",
            Self::Ollama => "ollama",
        }
    }

    pub const fn agent_prefix(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::ZCode => "zcode",
            Self::Aider => "aider",
            Self::Env => "env",
            Self::StoreImported => "imported",
            Self::StoreManual => "manual",
            Self::ExternalRef => "external_ref",
            Self::Ollama => "ollama",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ScannedCredential {
    pub provider: String,
    pub source: CredSourceKind,
    pub auth_kind: AuthKind,
    pub secret: Option<String>,
    pub base_url: Option<String>,
    pub adapter_kind: Option<String>,
    pub model_hint: Option<String>,
    pub models: Vec<String>,
    pub source_path: Option<PathBuf>,
    pub env_var: Option<String>,
    pub subscription_label: Option<String>,
}

impl ScannedCredential {
    pub fn masked(&self) -> String {
        match (&self.secret, self.auth_kind) {
            (Some(s), _) => mask_secret(s),
            (None, AuthKind::OAuthSubscription) => {
                self.subscription_label
                    .as_deref()
                    .map(|l| format!("oauth:{l}"))
                    .unwrap_or_else(|| "oauth".to_owned())
            }
            (None, AuthKind::ApiKey) => "****".to_owned(),
        }
    }

    pub fn external_ref_spec(&self) -> Option<String> {
        self.source_path
            .as_ref()
            .map(|p| format!("{}:{}", self.source.agent_prefix(), p.display()))
    }
}

impl fmt::Debug for ScannedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScannedCredential")
            .field("provider", &self.provider)
            .field("source", &self.source)
            .field("auth_kind", &self.auth_kind)
            .field("secret", &self.secret.as_deref().map(mask_secret))
            .field("base_url", &self.base_url)
            .field("adapter_kind", &self.adapter_kind)
            .field("model_hint", &self.model_hint)
            .field("models_count", &self.models.len())
            .field("source_path", &self.source_path)
            .field("env_var", &self.env_var)
            .field("subscription_label", &self.subscription_label)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredProviderEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl fmt::Debug for StoredProviderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredProviderEntry")
            .field("api_key", &self.api_key.as_deref().map(mask_secret))
            .field("base_url", &self.base_url)
            .field("adapter_kind", &self.adapter_kind)
            .field("source", &self.source)
            .field("external_ref", &self.external_ref)
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialsFile {
    #[serde(default)]
    pub providers: BTreeMap<String, StoredProviderEntry>,
}

impl fmt::Debug for CredentialsFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsFile")
            .field("providers", &self.providers)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedAuth {
    pub provider: String,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub adapter_kind: Option<String>,
    pub source_label: String,
}

impl fmt::Debug for ResolvedAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAuth")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_deref().map(mask_secret))
            .field("base_url", &self.base_url)
            .field("adapter_kind", &self.adapter_kind)
            .field("source_label", &self.source_label)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpAdapterStatus {
    pub binary: &'static str,
    pub agent_name: &'static str,
    pub provider_hint: &'static str,
    pub found_path: Option<PathBuf>,
    pub via_npx: bool,
    pub subscription_detected: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub credentials: Vec<ScannedCredential>,
    pub acp_adapters: Vec<AcpAdapterStatus>,
    pub warnings: Vec<String>,
}
