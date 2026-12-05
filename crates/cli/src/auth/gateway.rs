//! Read-through adapter for the Gateway authoritative provider/credential
//! storage (docs/v0.8/CONTRACTS.md §2 — Data Ownership D12).
//!
//! Authority model (strictly read-only from the Harness side):
//! - Provider metadata (`base_url` / `protocol` / discovered `models`) lives in
//!   Gateway `providers.json` (`qioqio_policy::providers::ProvidersDocument`).
//! - Credential material lives exclusively in the OS keychain behind
//!   `qioqio_platform::keychain::KeychainBackend` (`KeyRef::provider(id)`).
//! - `providers.json` and keychain reads NEVER fall back to fabricated data;
//!   when either side is missing/unreadable the adapter simply yields nothing
//!   and callers fall back to the legacy `$QIOQIO_HOME/credentials.toml` chain
//!   (zero breaking change for existing CLI users).
//!
//! Secret hygiene: resolved plaintext keys never enter logs, error strings, or
//! `events.jsonl` — `ResolvedAuth` masks its `api_key` in `Debug`, and this
//! module returns errors that never embed key material.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_contract::ProviderProtocol;
use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};
use qioqio_policy::providers::ProvidersDocument;

use super::{ResolvedAuth, canonical_provider_name};

/// Relative location of the Gateway provider registry under the gateway home
/// (mirrors `qioqio-gateway-daemon` `Paths::providers_file` layout).
pub const GATEWAY_PROVIDERS_REL_PATH: &str = "config/providers.json";

/// Env kill-switch: when `QIOQIO_GATEWAY_AUTH` is one of these values the
/// read-through adapter is disabled entirely and only legacy resolution runs
/// (useful for isolation on machines that also run a configured Gateway).
const GATEWAY_AUTH_DISABLED_VALUES: &[&str] = &["0", "false", "off", "disabled"];

/// Canonical default Gateway home (mirrors `qioqio-gateway-daemon`
/// `Paths::resolve()`; `QIOQIO_HOME` wins, then `QIOQIO_APP_SUPPORT`, then the
/// platform default `$HOME/Library/Application Support/QioQio` — the gateway
/// daemon itself uses this layout on every platform).
const GATEWAY_DEFAULT_HOME_REL: &[&str] = &["Library", "Application Support", "QioQio"];

/// Read-only handle onto the Gateway authoritative provider storage.
#[derive(Clone)]
pub struct GatewayAuthority {
    home: PathBuf,
    doc: Arc<ProvidersDocument>,
    keychain: Option<Arc<dyn KeychainBackend>>,
    /// Non-fatal load diagnostic (path + serde error class only; never file
    /// content, never secrets).
    load_note: Option<String>,
}

impl std::fmt::Debug for GatewayAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayAuthority")
            .field("home", &self.home)
            .field("providers", &self.doc.providers.len())
            .field("keychain", &self.keychain.as_ref().map(|_| "backend"))
            .field("load_note", &self.load_note)
            .finish()
    }
}

/// Provider metadata resolved from Gateway `providers.json` (no secret
/// material — only a `key_stored` boolean, mirroring `qioqio_contract`
/// `ProviderConfig` discipline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayProviderInfo {
    pub id: String,
    pub name: String,
    pub base_url: Option<String>,
    pub protocol: ProviderProtocol,
    pub models: Vec<String>,
    pub enabled: bool,
    pub local: bool,
    pub key_stored: bool,
}

/// Resolves the Gateway home using the same priority order as
/// `qioqio-gateway-daemon` `Paths::resolve()`:
/// `QIOQIO_HOME` > `QIOQIO_APP_SUPPORT` > platform default.
pub fn resolve_gateway_home(
    qioqio_home_env: Option<&std::ffi::OsStr>,
    app_support_env: Option<&std::ffi::OsStr>,
    home_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let non_empty = |v: Option<&std::ffi::OsStr>| {
        v.filter(|s| !s.is_empty())
            .filter(|s| s.to_str().is_none_or(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
    };
    if let Some(dir) = non_empty(qioqio_home_env) {
        return Some(dir);
    }
    if let Some(dir) = non_empty(app_support_env) {
        return Some(dir);
    }
    non_empty(home_env).map(|home| {
        GATEWAY_DEFAULT_HOME_REL
            .iter()
            .fold(home, |acc, seg| acc.join(seg))
    })
}

fn gateway_home_from_live_env() -> Option<PathBuf> {
    resolve_gateway_home(
        std::env::var_os("QIOQIO_HOME").as_deref(),
        std::env::var_os("QIOQIO_APP_SUPPORT").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Platform keychain backend used for auto-detected reads. Only macOS ships a
/// real backend (`SecurityCliKeychain`); other platforms (and all unit tests)
/// stay keychain-less unless a backend is explicitly injected — the real OS
/// keychain is never touched by CI.
///
/// Explicit `QIOQIO_KEYCHAIN_FILE` opt-in (task C3) overrides the platform
/// backend with a local file-backed store so `auth status` / migration are
/// exercisable on keychain-less platforms (see [`super::file_keychain`]).
#[cfg(target_os = "macos")]
fn platform_keychain() -> Option<Arc<dyn KeychainBackend>> {
    if let Some(path) = super::file_keychain::file_keychain_override_path() {
        return Some(Arc::new(super::file_keychain::FileKeychain::new(path)));
    }
    Some(Arc::new(qioqio_platform::keychain::SecurityCliKeychain::new()))
}

#[cfg(not(target_os = "macos"))]
fn platform_keychain() -> Option<Arc<dyn KeychainBackend>> {
    super::file_keychain::file_keychain_override_path()
        .map(|path| Arc::new(super::file_keychain::FileKeychain::new(path)) as Arc<dyn KeychainBackend>)
}

/// Keychain backend selection shared by the `auth` CLI commands (task C3):
/// explicit `QIOQIO_KEYCHAIN_FILE` > platform OS keychain (macOS) > none.
/// Returns the backend plus a stable label for status output
/// (`"file"` / `"os_keychain"` / `"none"` — never secret material).
pub fn cli_keychain_backend() -> (Option<Arc<dyn KeychainBackend>>, &'static str) {
    if super::file_keychain::file_keychain_override_path().is_some() {
        return (platform_keychain(), "file");
    }
    if cfg!(target_os = "macos") {
        return (platform_keychain(), "os_keychain");
    }
    (None, "none")
}

/// Returns `true` when the `QIOQIO_GATEWAY_AUTH` kill-switch disables the
/// read-through adapter.
pub fn gateway_auth_disabled(env_value: Option<&str>) -> bool {
    env_value
        .map(str::trim)
        .is_some_and(|v| GATEWAY_AUTH_DISABLED_VALUES.contains(&v.to_ascii_lowercase().as_str()))
}

impl GatewayAuthority {
    /// Auto-detects the Gateway home from the live environment and opens the
    /// provider registry. Returns `None` when the kill-switch is active, the
    /// home cannot be resolved, or `providers.json` does not exist / fails to
    /// parse (callers transparently fall back to legacy resolution).
    pub fn open() -> Option<Self> {
        if gateway_auth_disabled(std::env::var("QIOQIO_GATEWAY_AUTH").ok().as_deref()) {
            return None;
        }
        Self::open_with(gateway_home_from_live_env(), platform_keychain())
    }

    /// Opens the registry under an explicit home (tests inject isolated dirs
    /// and in-memory keychains here). Absent/unparseable `providers.json`
    /// yields `None`.
    pub fn open_with(home: Option<PathBuf>, keychain: Option<Arc<dyn KeychainBackend>>) -> Option<Self> {
        let home = home?;
        let path = home.join(GATEWAY_PROVIDERS_REL_PATH);
        if !path.is_file() {
            return None;
        }
        let raw = std::fs::read_to_string(&path).ok()?;
        match serde_json::from_str::<ProvidersDocument>(&raw) {
            Ok(doc) => Some(Self {
                home,
                doc: Arc::new(doc),
                keychain,
                load_note: None,
            }),
            Err(err) => {
                // Never embed file content; only the serde error category.
                Some(Self {
                    home,
                    doc: Arc::new(ProvidersDocument::default()),
                    keychain,
                    load_note: Some(format!(
                        "providers.json unparseable ({:?}); legacy fallback active",
                        err.classify()
                    )),
                })
            }
        }
    }

    /// Gateway home root this authority was opened from.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Non-fatal load diagnostic, if any.
    pub fn load_note(&self) -> Option<&str> {
        self.load_note.as_deref()
    }

    /// Immutable view of the loaded document (for listing/inspection tools).
    pub fn document(&self) -> &ProvidersDocument {
        &self.doc
    }

    /// Metadata lookup (no secrets; `key_stored` reflects keychain presence
    /// when a backend is attached, otherwise `false` — never fabricated).
    pub fn provider_info(&self, provider: &str) -> Option<GatewayProviderInfo> {
        let canon = canonical_provider_name(provider);
        let meta = self.doc.providers.iter().find(|p| p.id == canon)?;
        let key_stored = self
            .keychain
            .as_ref()
            .is_some_and(|kc| kc.exists(&KeyRef::provider(&canon)).unwrap_or(false));
        Some(GatewayProviderInfo {
            id: meta.id.clone(),
            name: meta.name.clone(),
            base_url: (!meta.base_url.trim().is_empty()).then(|| meta.base_url.trim().to_owned()),
            protocol: meta.protocol,
            models: meta.discovered_models.clone().unwrap_or_default(),
            enabled: meta.enabled,
            local: meta.local,
            key_stored,
        })
    }

    /// Lists all registered providers (id-sorted, mirroring the registry).
    pub fn list_providers(&self) -> Vec<GatewayProviderInfo> {
        self.doc
            .providers
            .iter()
            .map(|meta| {
                let key_stored = self.keychain.as_ref().is_some_and(|kc| {
                    kc.exists(&KeyRef::provider(&meta.id)).unwrap_or(false)
                });
                GatewayProviderInfo {
                    id: meta.id.clone(),
                    name: meta.name.clone(),
                    base_url: (!meta.base_url.trim().is_empty())
                        .then(|| meta.base_url.trim().to_owned()),
                    protocol: meta.protocol,
                    models: meta.discovered_models.clone().unwrap_or_default(),
                    enabled: meta.enabled,
                    local: meta.local,
                    key_stored,
                }
            })
            .collect()
    }

    /// Loads the raw key material for `provider` from the keychain.
    /// Returns `None` (never an error) when no backend is attached, the entry
    /// is missing, or the backend read fails — callers fall back to legacy
    /// resolution instead of failing closed on a read-through miss.
    pub fn load_provider_key(&self, provider: &str) -> Option<String> {
        let keychain = self.keychain.as_ref()?;
        let secret: SecretString = keychain.load(&KeyRef::provider(provider)).ok()??;
        let trimmed = secret.expose_secret().trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    /// Full read-through resolution: Gateway metadata + keychain credential.
    ///
    /// Precedence notes (D12 migration-safe):
    /// - Gateway storage is consulted FIRST; on a miss callers fall back to the
    ///   legacy `credentials.toml` chain unchanged.
    /// - A provider registered but disabled (`enabled = false`) in Gateway is
    ///   skipped here so the effective policy stays with the authority that
    ///   still owns a usable credential.
    pub fn resolve_auth(&self, provider: &str) -> Option<ResolvedAuth> {
        let info = self.provider_info(provider)?;
        if !info.enabled {
            return None;
        }
        let api_key = self.load_provider_key(&info.id)?;
        Some(ResolvedAuth {
            provider: info.id.clone(),
            api_key: Some(api_key),
            base_url: info.base_url.clone(),
            adapter_kind: Some(protocol_to_adapter_kind(info.protocol).to_owned()),
            source_label: "gateway (providers.json + keychain)".to_owned(),
        })
    }
}

/// Maps a Gateway `ProviderProtocol` to the closest `genai` adapter kind used
/// by Harness endpoint overrides.
pub const fn protocol_to_adapter_kind(protocol: ProviderProtocol) -> &'static str {
    match protocol {
        ProviderProtocol::Anthropic => "anthropic",
        ProviderProtocol::OpenaiChat => "openai",
        ProviderProtocol::OpenaiResponses => "openai_resp",
        ProviderProtocol::Gemini => "gemini",
        ProviderProtocol::OpenaiCompat => "openai",
    }
}

/// Maps a legacy Harness adapter kind (+ its `base_url`) to a Gateway
/// `ProviderProtocol`. `openai` against a non-OpenAI endpoint is reported as
/// `OpenaiCompat` rather than `OpenaiChat`.
pub fn adapter_kind_to_protocol(adapter_kind: &str, base_url: Option<&str>) -> ProviderProtocol {
    match adapter_kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" => ProviderProtocol::Anthropic,
        "gemini" => ProviderProtocol::Gemini,
        "openai_resp" | "openai_responses" => ProviderProtocol::OpenaiResponses,
        "ollama" => ProviderProtocol::OpenaiCompat,
        "openai" => {
            let official = base_url
                .map(|u| u.contains("api.openai.com"))
                .unwrap_or(false);
            if official {
                ProviderProtocol::OpenaiChat
            } else {
                ProviderProtocol::OpenaiCompat
            }
        }
        _ => ProviderProtocol::OpenaiCompat,
    }
}

/// Infers a Gateway `ProviderProtocol` from the canonical provider name alone
/// (used by the migration helper when a legacy entry carries no
/// `adapter_kind`).
pub fn provider_name_to_protocol(provider: &str) -> ProviderProtocol {
    match canonical_provider_name(provider).as_str() {
        "anthropic" => ProviderProtocol::Anthropic,
        "gemini" => ProviderProtocol::Gemini,
        "openai" => ProviderProtocol::OpenaiChat,
        _ => ProviderProtocol::OpenaiCompat,
    }
}
