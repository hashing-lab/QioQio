//! One-way import helper: legacy `$QIOQIO_HOME/credentials.toml` → Gateway
//! `ProviderRegistry` (`providers.json`) + OS `KeychainBackend`
//! (docs/v0.8/CONTRACTS.md §2 D12 migration).
//!
//! Safety contract:
//! - **One-way**: the legacy `credentials.toml` is NEVER deleted, renamed, or
//!   rewritten by the migration. Users retire it manually after verifying the
//!   Gateway-backed resolution works.
//! - **Dry-run first**: [`plan_migration`] produces a preview that contains
//!   zero secret material (booleans + provider ids only) and is safe to log.
//! - **Rollback-safe**: [`apply_migration`] snapshots the previous
//!   `providers.json` bytes; any mid-flight failure auto-rolls-back registry
//!   bytes and newly written keychain entries before returning a scrubbed
//!   error. [`MigrationOutcome::rollback`] performs the same restore on demand.
//! - **Never overwrite authority material**: providers already registered in
//!   Gateway keep their metadata; keychain entries that already exist are
//!   preserved (a stale legacy key never clobbers a newer Gateway-side key).
//! - **Secret hygiene**: plaintext keys never appear in plan output, errors,
//!   or Debug formatting; errors are scrubbed via [`scrub_secret_material`].
//! - **CI safety**: unit tests inject in-memory `FakeKeychain`; the real OS
//!   keychain is never touched by tests.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_contract::{ProviderHealth, ProviderProtocol};
use qioqio_platform::keychain::{KeyRef, KeychainBackend, SecretString};
use qioqio_policy::providers::{ProviderMeta, ProvidersDocument};

use super::gateway::{
    GatewayAuthority, GATEWAY_PROVIDERS_REL_PATH, adapter_kind_to_protocol,
    provider_name_to_protocol,
};
use super::model_discovery::default_base_url_for_provider;
use super::store::load_credentials;
use super::CredentialsFile;

/// What [`apply_migration`] will do for one legacy provider entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MigrationAction {
    /// Provider not yet in `providers.json`: metadata + key will be imported.
    FullImport {
        base_url: String,
        protocol: ProviderProtocol,
        note: Option<String>,
    },
    /// Provider already registered in Gateway: only the key will be written
    /// (existing authoritative metadata is preserved untouched).
    KeyRefresh { note: Option<String> },
}

/// One planned entry. Never holds secret material — only `will_import_key`
/// booleans derived from entry shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationEntryPlan {
    pub provider_id: String,
    pub action: MigrationAction,
    pub has_api_key: bool,
}

/// A skipped legacy entry with the reason (safe to log; no secrets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedEntry {
    pub provider_id: String,
    pub reason: String,
}

/// Dry-run preview of a migration (safe to log in full).
#[derive(Clone, Debug)]
pub struct MigrationPlan {
    pub legacy_home: PathBuf,
    pub gateway_home: PathBuf,
    pub registry_path: PathBuf,
    pub import: Vec<MigrationEntryPlan>,
    pub skip: Vec<SkippedEntry>,
}

impl MigrationPlan {
    pub fn is_empty(&self) -> bool {
        self.import.is_empty()
    }
}

/// Result of a successful [`apply_migration`]. Holds rollback bookkeeping
/// (previous registry bytes) but never secret material.
pub struct MigrationOutcome {
    pub registry_path: PathBuf,
    /// Raw bytes of `providers.json` before the migration (`None` = absent).
    previous_registry_bytes: Option<Vec<u8>>,
    /// Provider ids whose metadata this migration inserted into the registry.
    pub imported_meta: Vec<String>,
    /// Provider ids whose keychain entry this migration wrote.
    pub wrote_keys: Vec<String>,
    /// Provider ids whose pre-existing keychain entry was deliberately preserved.
    pub preserved_keys: Vec<String>,
    /// (provider_id, reason) pairs skipped at apply time (safe to log).
    pub skipped: Vec<SkippedEntry>,
    keychain: Arc<dyn KeychainBackend>,
}

impl std::fmt::Debug for MigrationOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationOutcome")
            .field("registry_path", &self.registry_path)
            .field("imported_meta", &self.imported_meta)
            .field("wrote_keys", &self.wrote_keys)
            .field("preserved_keys", &self.preserved_keys)
            .field("skipped", &self.skipped)
            .finish_non_exhaustive()
    }
}

/// Report of a completed rollback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationRollbackReport {
    pub registry_restored: bool,
    pub registry_removed: bool,
    pub deleted_keys: Vec<String>,
}

/// Computes what a migration would do WITHOUT touching any file or keychain.
///
/// Entries skipped by design:
/// - `external_ref` entries: live fail-closed references to other agents'
///   stores; there is no owned material to import (importing a copy would
///   create a stale duplicate).
/// - entries without non-empty `api_key` material.
/// - entries whose `base_url` cannot be determined (Gateway refuses to
///   fabricate unknown endpoints).
pub fn plan_migration(legacy_home: &Path, gateway_home: &Path) -> anyhow::Result<MigrationPlan> {
    let registry_path = gateway_home.join(GATEWAY_PROVIDERS_REL_PATH);
    let mut plan = MigrationPlan {
        legacy_home: legacy_home.to_path_buf(),
        gateway_home: gateway_home.to_path_buf(),
        registry_path,
        import: Vec::new(),
        skip: Vec::new(),
    };

    let creds: CredentialsFile = load_credentials(legacy_home).unwrap_or_default();
    if creds.providers.is_empty() {
        return Ok(plan);
    }
    let existing: BTreeSet<String> = std::fs::read_to_string(&plan.registry_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ProvidersDocument>(&raw).ok())
        .map(|doc| doc.providers.into_iter().map(|p| p.id).collect())
        .unwrap_or_default();

    for (provider, entry) in &creds.providers {
        let id = super::canonical_provider_name(provider);
        if id.is_empty() {
            plan.skip.push(SkippedEntry {
                provider_id: provider.clone(),
                reason: "empty provider id".to_owned(),
            });
            continue;
        }
        if entry.external_ref.is_some() {
            plan.skip.push(SkippedEntry {
                provider_id: id,
                reason: "external_ref stays a live fail-closed reference (no owned material to import)"
                    .to_owned(),
            });
            continue;
        }
        let has_api_key = entry
            .api_key
            .as_deref()
            .map(|k| !k.trim().is_empty())
            .unwrap_or(false);
        if !has_api_key {
            plan.skip.push(SkippedEntry {
                provider_id: id,
                reason: "no api_key material in legacy entry".to_owned(),
            });
            continue;
        }

        let base_url = entry
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| default_base_url_for_provider(&id).map(str::to_owned));
        let protocol = match entry
            .adapter_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(kind) => adapter_kind_to_protocol(kind, base_url.as_deref()),
            None => provider_name_to_protocol(&id),
        };

        if existing.contains(&id) {
            plan.import.push(MigrationEntryPlan {
                provider_id: id,
                action: MigrationAction::KeyRefresh {
                    note: entry.model.clone(),
                },
                has_api_key,
            });
            continue;
        }
        let Some(base_url) = base_url else {
            plan.skip.push(SkippedEntry {
                provider_id: id,
                reason: "unknown base_url (Gateway never fabricates endpoints)".to_owned(),
            });
            continue;
        };
        plan.import.push(MigrationEntryPlan {
            provider_id: id,
            action: MigrationAction::FullImport {
                base_url,
                protocol,
                note: entry.model.clone(),
            },
            has_api_key,
        });
    }
    Ok(plan)
}

/// Applies a [`MigrationPlan`]: writes keychain entries and updates
/// `providers.json` atomically (0600). Legacy `credentials.toml` is only
/// re-read (never modified). On any mid-flight failure everything this call
/// wrote is rolled back automatically and a scrubbed error is returned.
pub fn apply_migration(
    plan: &MigrationPlan,
    keychain: Arc<dyn KeychainBackend>,
    now_secs: f64,
) -> anyhow::Result<MigrationOutcome> {
    let mut outcome = MigrationOutcome {
        registry_path: plan.registry_path.clone(),
        previous_registry_bytes: None,
        imported_meta: Vec::new(),
        wrote_keys: Vec::new(),
        preserved_keys: Vec::new(),
        skipped: plan.skip.clone(),
        keychain: Arc::clone(&keychain),
    };

    // Re-read the legacy store at apply time: plans never carry secret
    // material, so keys are picked up here.
    let creds: CredentialsFile =
        load_credentials(&plan.legacy_home).unwrap_or_default();

    let previous_registry_bytes = std::fs::read(&plan.registry_path).ok();
    let mut doc: ProvidersDocument = previous_registry_bytes
        .as_deref()
        .and_then(|raw| serde_json::from_slice(raw).ok())
        .unwrap_or_default();

    // Secrets seen during this run — used to scrub any error message before
    // it escapes this function.
    let mut seen_secrets: Vec<String> = Vec::new();

    let result = apply_migration_inner(
        plan, &creds, &keychain, now_secs, &mut doc, &mut outcome, &mut seen_secrets,
    );

    if let Err(err) = result {
        // Auto-rollback: best effort; report the original (scrubbed) cause.
        let _ = rollback_inner(
            &outcome.registry_path,
            previous_registry_bytes.as_deref(),
            &outcome.wrote_keys,
            &keychain,
        );
        return Err(anyhow::anyhow!(scrub_secret_material(
            &format!("migration failed and was rolled back: {err}"),
            &seen_secrets
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        )));
    }

    outcome.previous_registry_bytes = previous_registry_bytes;
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn apply_migration_inner(
    plan: &MigrationPlan,
    creds: &CredentialsFile,
    keychain: &Arc<dyn KeychainBackend>,
    now_secs: f64,
    doc: &mut ProvidersDocument,
    outcome: &mut MigrationOutcome,
    seen_secrets: &mut Vec<String>,
) -> Result<(), String> {
    for entry_plan in &plan.import {
        let id = &entry_plan.provider_id;
        if super::scanner_zcode::is_forbidden_antigravity_provider(id) {
            outcome.skipped.push(SkippedEntry {
                provider_id: id.clone(),
                reason: "antigravity reverse-proxy / token import is forbidden".to_owned(),
            });
            continue;
        }
        let legacy_entry = creds.providers.get(id).or_else(|| {
            creds
                .providers
                .iter()
                .find(|(k, _)| crate::auth::canonical_provider_name(k) == *id)
                .map(|(_, v)| v)
        });
        let api_key = legacy_entry
            .and_then(|e| e.api_key.as_deref())
            .map(str::trim)
            .filter(|k| !k.is_empty());
        let Some(api_key) = api_key else {
            outcome.skipped.push(SkippedEntry {
                provider_id: id.clone(),
                reason: "legacy entry no longer carries api_key material at apply time".to_owned(),
            });
            continue;
        };
        seen_secrets.push(api_key.to_owned());

        // 1) keychain entry — never overwrite pre-existing authority material.
        let key_ref = KeyRef::provider(id);
        let already_has_key = keychain
            .exists(&key_ref)
            .map_err(|err| format!("keychain probe for '{id}' failed: {err}"))?;
        if already_has_key {
            outcome.preserved_keys.push(id.clone());
        } else {
            keychain
                .save(&key_ref, &SecretString::new(api_key.to_owned()))
                .map_err(|err| format!("keychain save for '{id}' failed: {err}"))?;
            outcome.wrote_keys.push(id.clone());
        }

        // 2) registry metadata — only for providers not yet registered.
        let registered = doc.providers.iter().any(|p| &p.id == id);
        if registered {
            continue;
        }
        let MigrationAction::FullImport {
            base_url, protocol, ..
        } = &entry_plan.action
        else {
            continue;
        };
        let mut meta = ProviderMeta {
            id: id.clone(),
            name: id.clone(),
            base_url: base_url.clone(),
            protocol: *protocol,
            enabled: true,
            local: is_local_endpoint(id, base_url),
            health: ProviderHealth::Unknown,
            auth_type: Some("api_key".to_owned()),
            config_source: Some("harness-import".to_owned()),
            created_at: Some(now_secs),
            updated_at: Some(now_secs),
            ..ProviderMeta::default()
        };
        if let Some(host) = http_url_host(base_url) {
            meta.hosts.push(host);
        }
        doc.providers.push(meta);
        outcome.imported_meta.push(id.clone());
    }

    if outcome.imported_meta.is_empty() {
        return Ok(());
    }
    doc.providers.sort_by(|a, b| a.id.cmp(&b.id));
    write_providers_document_atomic(&outcome.registry_path, doc)
}

/// Manual rollback: restores the pre-migration `providers.json` (or removes it
/// if it did not exist) and deletes only the keychain entries this migration
/// wrote (pre-existing keys are left untouched).
pub fn rollback_migration(outcome: &MigrationOutcome) -> Result<MigrationRollbackReport, String> {
    rollback_inner(
        &outcome.registry_path,
        outcome.previous_registry_bytes.as_deref(),
        &outcome.wrote_keys,
        &outcome.keychain,
    )
}

impl MigrationOutcome {
    /// See [`rollback_migration`].
    pub fn rollback(&self) -> Result<MigrationRollbackReport, String> {
        rollback_migration(self)
    }
}

fn rollback_inner(
    registry_path: &Path,
    previous_bytes: Option<&[u8]>,
    wrote_keys: &[String],
    keychain: &Arc<dyn KeychainBackend>,
) -> Result<MigrationRollbackReport, String> {
    let mut report = MigrationRollbackReport::default();
    match previous_bytes {
        Some(bytes) => {
            write_private_file_atomic(registry_path, bytes)
                .map_err(|err| format!("restore providers.json failed: {err}"))?;
            report.registry_restored = true;
        }
        None => {
            if registry_path.exists() {
                std::fs::remove_file(registry_path)
                    .map_err(|err| format!("remove providers.json failed: {err}"))?;
                report.registry_removed = true;
            }
        }
    }
    for id in wrote_keys {
        match keychain.delete(&KeyRef::provider(id)) {
            Ok(_) => report.deleted_keys.push(id.clone()),
            Err(err) => {
                return Err(format!(
                    "rollback deleted {} keys but failed on '{id}': {err}",
                    report.deleted_keys.len()
                ));
            }
        }
    }
    Ok(report)
}

/// Atomically writes the providers document with 0600 permissions (best
/// effort on non-Unix). Mirrors the Gateway daemon's private-atomic discipline.
fn write_providers_document_atomic(path: &Path, doc: &ProvidersDocument) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(doc)
        .map_err(|err| format!("serialize providers document failed: {err}"))?;
    write_private_file_atomic(path, &bytes)
}

/// Atomically writes `bytes` to `path` with 0600 permissions (best effort on
/// non-Unix): tmp file + fsync + rename. Shared by the registry writer and the
/// `auth` CLI's env-gated file keychain (task C3).
pub(super) fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("mkdir failed: {err}"))?;
    }
    let tmp = path.with_extension(format!(
        "json.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|err| format!("open '{}' failed: {err}", tmp.display()))?;
        file.write_all(bytes)
            .map_err(|err| format!("write '{}' failed: {err}", tmp.display()))?;
        file.sync_all()
            .map_err(|err| format!("sync '{}' failed: {err}", tmp.display()))?;
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        // Best-effort cleanup of the orphaned temp file on failure paths.
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename into '{}' failed: {err}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn is_local_endpoint(provider_id: &str, base_url: &str) -> bool {
    provider_id == "ollama"
        || base_url.contains("://127.0.0.1")
        || base_url.contains("://localhost")
        || base_url.contains("://[::1]")
}

fn http_url_host(raw: &str) -> Option<String> {
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    (!host.is_empty()).then(|| host.to_owned())
}

/// Scrubs known secret material and common token shapes out of an error
/// string (mirrors the Gateway daemon's `scrub_secrets` discipline).
pub fn scrub_secret_material(raw: &str, known_secrets: &[&str]) -> String {
    let mut out = raw.to_owned();
    for secret in known_secrets {
        let s = secret.trim();
        if s.len() >= 4 {
            out = out.replace(s, "[REDACTED]");
        }
    }
    scrub_prefixed_tokens(&out, "sk-")
}

fn scrub_prefixed_tokens(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let token_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(after.len());
        if token_len >= 10 {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(&after[..token_len]);
        }
        rest = &after[token_len..];
    }
    out.push_str(rest);
    out
}

/// Convenience: opens the Gateway authority at `gateway_home` after a
/// migration so callers can immediately verify the read-through path (returns
/// `None` until `providers.json` exists there).
pub fn open_authority_after_migration(
    gateway_home: &Path,
    keychain: Arc<dyn KeychainBackend>,
) -> Option<GatewayAuthority> {
    GatewayAuthority::open_with(Some(gateway_home.to_path_buf()), Some(keychain))
}
