//! `qioqio-harness auth` command layer (task C3; docs/v0.8/TASKS.md C3 /
//! CONTRACTS.md §2 D12).
//!
//! Two user-facing subcommands, both secret-free by construction:
//!
//! - `auth status [--json]` — active credential authority (`gateway` vs
//!   `legacy_fallback`), resolved Gateway home, registered provider ids with
//!   `has_key` presence flags. Provider metadata comes from
//!   [`GatewayAuthority`] (`providers.json` + keychain presence probes);
//!   plaintext secrets are never loaded into the report, let alone printed.
//! - `auth migrate-gateway [--dry-run | --apply] [--json]` — safe preview of
//!   the one-way legacy `credentials.toml` -> Gateway import via
//!   [`plan_migration`] (the default, with or without `--dry-run`), or the
//!   explicit `--apply` execution via [`apply_migration`]. Output is the
//!   sanitized plan/outcome (ids, booleans, counts) plus a fixed reminder that
//!   the legacy `credentials.toml` is never deleted by the migration.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use qioqio_contract::ProviderProtocol;
use qioqio_platform::keychain::KeychainBackend;
use qioqio_profiles::QioqioHome;
use serde::Serialize;

use super::gateway::{self, GatewayAuthority, resolve_gateway_home};
use super::migrate_gateway::{
    MigrationAction, MigrationOutcome, MigrationPlan, apply_migration, plan_migration,
};
use super::store::load_credentials;
use crate::commands::{AuthArgs, AuthMigrateGatewayArgs, AuthSubcommand};

/// Entry point for the `Commands::Auth` dispatch arm (kept to a single call in
/// `main.rs` so the diff stays localized).
///
/// # Errors
/// Propagates status/migration failures; all error strings are secret-free.
pub fn exec_auth(args: AuthArgs) -> Result<()> {
    match args.op {
        AuthSubcommand::Status(status_args) => exec_status(status_args.json),
        AuthSubcommand::MigrateGateway(migrate_args) => exec_migrate(migrate_args),
    }
}

fn exec_status(as_json: bool) -> Result<()> {
    let legacy_home = QioqioHome::resolve(None);
    let (keychain, keychain_kind) = gateway::cli_keychain_backend();
    let gateway_home = resolve_gateway_home(
        std::env::var_os("QIOQIO_HOME").as_deref(),
        std::env::var_os("QIOQIO_APP_SUPPORT").as_deref(),
        std::env::var_os("HOME").as_deref(),
    );
    let disabled =
        gateway::gateway_auth_disabled(std::env::var("QIOQIO_GATEWAY_AUTH").ok().as_deref());
    let report = gather_status_at(
        &legacy_home,
        gateway_home.as_deref(),
        keychain,
        keychain_kind,
        disabled,
    );
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render_status_text(&report));
    }
    Ok(())
}

fn exec_migrate(args: AuthMigrateGatewayArgs) -> Result<()> {
    let legacy_home = QioqioHome::resolve(None);
    let Some(gateway_home) = resolve_gateway_home(
        std::env::var_os("QIOQIO_HOME").as_deref(),
        std::env::var_os("QIOQIO_APP_SUPPORT").as_deref(),
        std::env::var_os("HOME").as_deref(),
    ) else {
        bail!(
            "gateway home unresolved: set QIOQIO_HOME (or QIOQIO_APP_SUPPORT / HOME) so the \
             Gateway provider registry location is known"
        );
    };
    exec_migrate_at(&args, &legacy_home, &gateway_home, gateway::cli_keychain_backend().0)
}

/// Injectable core of `auth migrate-gateway` (unit tests pass temp homes and
/// an in-memory [`qioqio_platform::keychain::FakeKeychain`]).
///
/// # Errors
/// `plan_migration` / `apply_migration` failures (scrubbed of secret material
/// by the migration helper), or `--apply` without any keychain backend.
pub(crate) fn exec_migrate_at(
    args: &AuthMigrateGatewayArgs,
    legacy_home: &Path,
    gateway_home: &Path,
    keychain: Option<Arc<dyn KeychainBackend>>,
) -> Result<()> {
    let plan = plan_migration(legacy_home, gateway_home)?;
    if !args.apply {
        let summary = MigrateSummary::from_plan("dry_run", legacy_home, gateway_home, &plan);
        if args.json {
            println!("{}", serde_json::to_string_pretty(&summary)?);
        } else {
            print!("{}", render_migrate_text(&summary));
        }
        return Ok(());
    }

    let Some(keychain) = keychain else {
        bail!(
            "cannot apply migration: no keychain backend available on this platform; set \
             QIOQIO_KEYCHAIN_FILE=<private path> to opt into the insecure file-backed keychain \
             (testing/dev only), or run where the OS keychain backend exists"
        );
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let outcome = apply_migration(&plan, keychain, now_secs)?;
    let mut summary = MigrateSummary::from_plan("apply", legacy_home, gateway_home, &plan);
    summary.outcome = Some(MigrateOutcomeView::from(&outcome));
    if args.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        print!("{}", render_migrate_text(&summary));
    }
    Ok(())
}

/// Credential authority effective for Harness resolution (D12 read-through).
pub const AUTHORITY_GATEWAY: &str = "gateway";
pub const AUTHORITY_LEGACY_FALLBACK: &str = "legacy_fallback";

/// Sanitized `auth status` report (no secret material anywhere).
#[derive(Clone, Debug, Serialize)]
pub struct AuthStatusReport {
    pub authority: &'static str,
    pub gateway_home: Option<PathBuf>,
    pub gateway_registry_path: Option<PathBuf>,
    pub keychain_backend: &'static str,
    pub gateway_load_note: Option<String>,
    pub fallback_reason: Option<String>,
    pub providers: Vec<AuthProviderStatus>,
    pub legacy: AuthLegacyStatus,
}

/// One registered Gateway provider (metadata + key presence only).
#[derive(Clone, Debug, Serialize)]
pub struct AuthProviderStatus {
    pub id: String,
    pub name: String,
    pub base_url: Option<String>,
    pub protocol: String,
    pub enabled: bool,
    pub local: bool,
    pub has_key: bool,
    pub models_count: usize,
}

/// Legacy `$QIOQIO_HOME/credentials.toml` presence summary.
#[derive(Clone, Debug, Serialize)]
pub struct AuthLegacyStatus {
    pub home: PathBuf,
    pub credentials_path: PathBuf,
    pub present: bool,
    pub provider_count: usize,
}

/// Injectable core of `auth status`.
#[must_use]
pub(crate) fn gather_status_at(
    legacy_home: &Path,
    gateway_home: Option<&Path>,
    keychain: Option<Arc<dyn KeychainBackend>>,
    keychain_kind: &'static str,
    gateway_disabled: bool,
) -> AuthStatusReport {
    let credentials_path = QioqioHome::credentials_path(legacy_home);
    let parsed_legacy = load_credentials(legacy_home).ok();
    let legacy = AuthLegacyStatus {
        home: legacy_home.to_path_buf(),
        present: credentials_path.is_file(),
        provider_count: parsed_legacy.map(|creds| creds.providers.len()).unwrap_or(0),
        credentials_path,
    };
    let mut report = AuthStatusReport {
        authority: AUTHORITY_LEGACY_FALLBACK,
        gateway_home: gateway_home.map(Path::to_path_buf),
        gateway_registry_path: gateway_home
            .map(|home| home.join(gateway::GATEWAY_PROVIDERS_REL_PATH)),
        keychain_backend: keychain_kind,
        gateway_load_note: None,
        fallback_reason: None,
        providers: Vec::new(),
        legacy,
    };

    if gateway_disabled {
        report.fallback_reason =
            Some("gateway read-through disabled via QIOQIO_GATEWAY_AUTH".to_owned());
        return report;
    }
    let Some(home) = gateway_home else {
        report.fallback_reason = Some(
            "gateway home unresolved (set QIOQIO_HOME, QIOQIO_APP_SUPPORT, or HOME)".to_owned(),
        );
        return report;
    };
    let Some(authority) = GatewayAuthority::open_with(Some(home.to_path_buf()), keychain) else {
        report.fallback_reason = Some(format!(
            "providers.json not found at {}",
            home.join(gateway::GATEWAY_PROVIDERS_REL_PATH).display()
        ));
        return report;
    };
    if let Some(note) = authority.load_note() {
        report.gateway_load_note = Some(note.to_owned());
        report.fallback_reason =
            Some("gateway providers.json unparseable; legacy chain answers".to_owned());
    } else {
        report.authority = AUTHORITY_GATEWAY;
    }
    report.providers = authority
        .list_providers()
        .into_iter()
        .map(|info| AuthProviderStatus {
            id: info.id,
            name: info.name,
            base_url: info.base_url,
            protocol: protocol_label(info.protocol),
            enabled: info.enabled,
            local: info.local,
            has_key: info.key_stored,
            models_count: info.models.len(),
        })
        .collect();
    report
}

/// Sanitized `auth migrate-gateway` output (dry-run preview or apply result).
#[derive(Clone, Debug, Serialize)]
pub struct MigrateSummary {
    pub mode: &'static str,
    pub legacy_home: PathBuf,
    pub legacy_credentials_path: PathBuf,
    pub gateway_home: PathBuf,
    pub registry_path: PathBuf,
    pub planned_import: Vec<MigratePlanEntryView>,
    pub planned_skip: Vec<MigrateSkipView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<MigrateOutcomeView>,
    /// Always `false`: the migration never deletes the legacy store.
    pub legacy_credentials_deleted: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigratePlanEntryView {
    pub provider_id: String,
    pub action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    pub has_api_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateSkipView {
    pub provider_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct MigrateOutcomeView {
    pub imported_meta: Vec<String>,
    pub wrote_keys: Vec<String>,
    pub preserved_keys: Vec<String>,
    pub skipped: Vec<MigrateSkipView>,
}

impl MigrateSummary {
    fn from_plan(
        mode: &'static str,
        legacy_home: &Path,
        gateway_home: &Path,
        plan: &MigrationPlan,
    ) -> Self {
        Self {
            mode,
            legacy_credentials_path: QioqioHome::credentials_path(legacy_home),
            legacy_home: legacy_home.to_path_buf(),
            gateway_home: gateway_home.to_path_buf(),
            registry_path: plan.registry_path.clone(),
            planned_import: plan
                .import
                .iter()
                .map(|entry| MigratePlanEntryView {
                    provider_id: entry.provider_id.clone(),
                    action: match &entry.action {
                        MigrationAction::FullImport { .. } => "full_import",
                        MigrationAction::KeyRefresh { .. } => "key_refresh",
                    },
                    base_url: match &entry.action {
                        MigrationAction::FullImport { base_url, .. } => Some(base_url.clone()),
                        MigrationAction::KeyRefresh { .. } => None,
                    },
                    protocol: match &entry.action {
                        MigrationAction::FullImport { protocol, .. } => Some(protocol_label(*protocol)),
                        MigrationAction::KeyRefresh { .. } => None,
                    },
                    has_api_key: entry.has_api_key,
                    note: match &entry.action {
                        MigrationAction::FullImport { note, .. }
                        | MigrationAction::KeyRefresh { note } => note.clone(),
                    },
                })
                .collect(),
            planned_skip: plan
                .skip
                .iter()
                .map(|skip| MigrateSkipView {
                    provider_id: skip.provider_id.clone(),
                    reason: skip.reason.clone(),
                })
                .collect(),
            outcome: None,
            legacy_credentials_deleted: false,
        }
    }
}

impl From<&MigrationOutcome> for MigrateOutcomeView {
    fn from(outcome: &MigrationOutcome) -> Self {
        Self {
            imported_meta: outcome.imported_meta.clone(),
            wrote_keys: outcome.wrote_keys.clone(),
            preserved_keys: outcome.preserved_keys.clone(),
            skipped: outcome
                .skipped
                .iter()
                .map(|skip| MigrateSkipView {
                    provider_id: skip.provider_id.clone(),
                    reason: skip.reason.clone(),
                })
                .collect(),
        }
    }
}

fn protocol_label(protocol: ProviderProtocol) -> String {
    serde_json::to_value(protocol)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn render_status_text(report: &AuthStatusReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("credential authority: {}\n", report.authority));
    match (&report.gateway_home, &report.gateway_registry_path) {
        (Some(home), Some(registry)) => {
            out.push_str(&format!("gateway home: {}\n", home.display()));
            out.push_str(&format!("gateway registry: {}\n", registry.display()));
        }
        _ => out.push_str("gateway home: <unresolved>\n"),
    }
    out.push_str(&format!(
        "keychain backend: {}\n",
        match report.keychain_backend {
            "file" => "file (QIOQIO_KEYCHAIN_FILE; insecure opt-in)",
            "os_keychain" => "os_keychain",
            _ => "none (has_key stays false; keys resolve via legacy chain)",
        }
    ));
    if let Some(note) = &report.gateway_load_note {
        out.push_str(&format!("gateway load note: {note}\n"));
    }
    if let Some(reason) = &report.fallback_reason {
        out.push_str(&format!("fallback reason: {reason}\n"));
    }
    out.push_str(&format!(
        "registered providers ({}):\n",
        report.providers.len()
    ));
    for provider in &report.providers {
        out.push_str(&format!(
            "  {}  protocol={}  base_url={}  enabled={}  local={}  has_key={}  models={}\n",
            provider.id,
            provider.protocol,
            provider.base_url.as_deref().unwrap_or("<none>"),
            provider.enabled,
            provider.local,
            provider.has_key,
            provider.models_count,
        ));
    }
    out.push_str(&format!(
        "legacy home: {}\nlegacy credentials.toml: {}",
        report.legacy.home.display(),
        if report.legacy.present {
            format!("present ({} providers)", report.legacy.provider_count)
        } else {
            "absent".to_owned()
        },
    ));
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn render_migrate_text(summary: &MigrateSummary) -> String {
    let mut out = String::new();
    if summary.mode == "apply" {
        out.push_str("migration applied (one-way import into Gateway authority)\n");
    } else {
        out.push_str("migration preview (dry-run — nothing is written)\n");
    }
    out.push_str(&format!(
        "  legacy credentials: {}\n  gateway registry: {}\n",
        summary.legacy_credentials_path.display(),
        summary.registry_path.display(),
    ));
    out.push_str(&format!("  planned import ({}):\n", summary.planned_import.len()));
    for entry in &summary.planned_import {
        match (&entry.base_url, &entry.protocol) {
            (Some(base_url), Some(protocol)) => out.push_str(&format!(
                "    {}  full_import  base_url={base_url}  protocol={protocol}  has_api_key={}\n",
                entry.provider_id, entry.has_api_key,
            )),
            _ => out.push_str(&format!(
                "    {}  key_refresh  (already registered in gateway)  has_api_key={}\n",
                entry.provider_id, entry.has_api_key,
            )),
        }
    }
    out.push_str(&format!("  skipped ({}):\n", summary.planned_skip.len()));
    for skip in &summary.planned_skip {
        out.push_str(&format!("    {}: {}\n", skip.provider_id, skip.reason));
    }
    if let Some(outcome) = &summary.outcome {
        out.push_str(&format!(
            "  imported metadata ({}): {}\n",
            outcome.imported_meta.len(),
            join_or_none(&outcome.imported_meta),
        ));
        out.push_str(&format!(
            "  wrote keys ({}): {}\n",
            outcome.wrote_keys.len(),
            join_or_none(&outcome.wrote_keys),
        ));
        out.push_str(&format!(
            "  preserved existing keys ({}): {}\n",
            outcome.preserved_keys.len(),
            join_or_none(&outcome.preserved_keys),
        ));
        out.push_str(&format!("  skipped at apply time ({}):\n", outcome.skipped.len()));
        for skip in &outcome.skipped {
            out.push_str(&format!("    {}: {}\n", skip.provider_id, skip.reason));
        }
    } else {
        out.push_str(
            "  run `qioqio-harness auth migrate-gateway --apply` to execute the import.\n",
        );
    }
    out.push_str(&format!(
        "reminder: legacy credentials.toml was NOT deleted ({}); verify with \
         `qioqio-harness auth status` and retire it manually once Gateway-backed \
         resolution is confirmed.\n",
        summary.legacy_credentials_path.display(),
    ));
    out
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_platform::keychain::{FakeKeychain, KeyRef, SecretString};
    use qioqio_policy::providers::{ProviderMeta, ProvidersDocument};

    use super::super::{CredentialsFile, StoredProviderEntry};

    const TEST_SECRET: &str = "sk-c3-unit-NEVER-PRINT-3f7a1b9c5d2e8f4a";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-cli-auth-c3-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_gateway_registry(gateway_home: &Path, doc: &ProvidersDocument) {
        let path = gateway_home.join(gateway::GATEWAY_PROVIDERS_REL_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec_pretty(doc).unwrap()).unwrap();
    }

    fn sample_registry() -> ProvidersDocument {
        let mut doc = ProvidersDocument::default();
        doc.providers.push(ProviderMeta {
            id: "anthropic".to_owned(),
            name: "Anthropic".to_owned(),
            base_url: "https://api.anthropic.com".to_owned(),
            protocol: ProviderProtocol::Anthropic,
            enabled: true,
            ..ProviderMeta::default()
        });
        doc
    }

    fn write_legacy_credentials(legacy_home: &Path, api_key: &str) {
        let mut creds = CredentialsFile::default();
        creds.providers.insert(
            "c3-mig".to_owned(),
            StoredProviderEntry {
                api_key: Some(api_key.to_owned()),
                base_url: Some("https://c3-mig.example.test/v1".to_owned()),
                adapter_kind: Some("openai".to_owned()),
                ..StoredProviderEntry::default()
            },
        );
        super::super::store::save_credentials(legacy_home, &creds).unwrap();
    }

    #[test]
    fn status_reports_gateway_authority_with_key_flags_and_zero_secrets() {
        let legacy_home = temp_dir("status-gw-legacy");
        let gateway_home = temp_dir("status-gw-gateway");
        write_gateway_registry(&gateway_home, &sample_registry());
        write_legacy_credentials(&legacy_home, TEST_SECRET);
        let keychain = Arc::new(FakeKeychain::new());
        keychain
            .save(&KeyRef::provider("anthropic"), &SecretString::new(TEST_SECRET))
            .unwrap();

        let report = gather_status_at(
            &legacy_home,
            Some(&gateway_home),
            Some(keychain),
            "file",
            false,
        );
        assert_eq!(report.authority, AUTHORITY_GATEWAY);
        assert_eq!(report.gateway_home.as_deref(), Some(gateway_home.as_path()));
        assert_eq!(report.providers.len(), 1);
        let provider = &report.providers[0];
        assert_eq!(provider.id, "anthropic");
        assert_eq!(provider.protocol, "anthropic");
        assert_eq!(provider.base_url.as_deref(), Some("https://api.anthropic.com"));
        assert!(provider.has_key, "keychain presence must surface as has_key");
        assert!(report.legacy.present);
        assert_eq!(report.legacy.provider_count, 1);

        let json = serde_json::to_string_pretty(&report).unwrap();
        assert!(!json.contains(TEST_SECRET), "status JSON leaked the secret");
        let text = render_status_text(&report);
        assert!(text.contains("credential authority: gateway"));
        assert!(!text.contains(TEST_SECRET), "status text leaked the secret");

        std::fs::remove_dir_all(&legacy_home).ok();
        std::fs::remove_dir_all(&gateway_home).ok();
    }

    #[test]
    fn status_falls_back_to_legacy_when_registry_missing_or_disabled() {
        let legacy_home = temp_dir("status-fb-legacy");
        let gateway_home = temp_dir("status-fb-gateway");

        let missing = gather_status_at(&legacy_home, Some(&gateway_home), None, "none", false);
        assert_eq!(missing.authority, AUTHORITY_LEGACY_FALLBACK);
        assert!(missing
            .fallback_reason
            .as_deref()
            .is_some_and(|r| r.contains("providers.json not found")));
        assert!(missing.providers.is_empty());

        let disabled = gather_status_at(&legacy_home, Some(&gateway_home), None, "none", true);
        assert_eq!(disabled.authority, AUTHORITY_LEGACY_FALLBACK);
        assert!(disabled
            .fallback_reason
            .as_deref()
            .is_some_and(|r| r.contains("QIOQIO_GATEWAY_AUTH")));

        let unresolved = gather_status_at(&legacy_home, None, None, "none", false);
        assert_eq!(unresolved.authority, AUTHORITY_LEGACY_FALLBACK);
        assert!(unresolved
            .fallback_reason
            .as_deref()
            .is_some_and(|r| r.contains("gateway home unresolved")));

        std::fs::remove_dir_all(&legacy_home).ok();
        std::fs::remove_dir_all(&gateway_home).ok();
    }

    #[test]
    fn migrate_dry_run_previews_without_touching_disk_or_leaking_secrets() {
        let legacy_home = temp_dir("mig-dry-legacy");
        let gateway_home = temp_dir("mig-dry-gateway");
        write_legacy_credentials(&legacy_home, TEST_SECRET);

        let args = AuthMigrateGatewayArgs {
            dry_run: true,
            apply: false,
            json: true,
        };
        // Capture the printed JSON via the summary builder the printer uses.
        let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
        let summary = MigrateSummary::from_plan("dry_run", &legacy_home, &gateway_home, &plan);
        let json = serde_json::to_string_pretty(&summary).unwrap();
        assert!(!json.contains(TEST_SECRET), "dry-run JSON leaked the secret");
        assert_eq!(summary.mode, "dry_run");
        assert!(summary.outcome.is_none());
        assert!(summary.planned_import.iter().any(|e| e.provider_id == "c3-mig"
            && e.action == "full_import"
            && e.base_url.as_deref() == Some("https://c3-mig.example.test/v1")
            && e.protocol.as_deref() == Some("openai-compat")
            && e.has_api_key));

        let text = render_migrate_text(&summary);
        assert!(text.contains("dry-run"));
        assert!(text.contains("NOT deleted"));
        assert!(!text.contains(TEST_SECRET), "dry-run text leaked the secret");

        // Dry-run must not create the registry nor need a keychain backend.
        exec_migrate_at(&args, &legacy_home, &gateway_home, None)
            .expect("dry-run works without a keychain backend");
        assert!(
            !gateway_home
                .join(gateway::GATEWAY_PROVIDERS_REL_PATH)
                .exists(),
            "dry-run must not write providers.json"
        );

        std::fs::remove_dir_all(&legacy_home).ok();
        std::fs::remove_dir_all(&gateway_home).ok();
    }

    #[test]
    fn migrate_apply_round_trip_is_sanitized_and_keeps_legacy_file() {
        let legacy_home = temp_dir("mig-apply-legacy");
        let gateway_home = temp_dir("mig-apply-gateway");
        write_legacy_credentials(&legacy_home, TEST_SECRET);
        let legacy_before =
            std::fs::read(QioqioHome::credentials_path(&legacy_home)).unwrap();

        let args = AuthMigrateGatewayArgs {
            dry_run: false,
            apply: true,
            json: true,
        };
        let keychain: Arc<dyn KeychainBackend> = Arc::new(FakeKeychain::new());
        exec_migrate_at(&args, &legacy_home, &gateway_home, Some(keychain.clone()))
            .expect("apply succeeds with a keychain backend");

        // Registry + keychain now hold the entry; legacy file is untouched.
        let authority =
            GatewayAuthority::open_with(Some(gateway_home.clone()), Some(keychain.clone()))
                .expect("authority after migration");
        let info = authority.provider_info("c3-mig").expect("imported provider");
        assert_eq!(info.base_url.as_deref(), Some("https://c3-mig.example.test/v1"));
        assert_eq!(info.protocol, ProviderProtocol::OpenaiCompat);
        assert!(info.key_stored);
        let resolved = authority.resolve_auth("c3-mig").expect("read-through works");
        assert_eq!(resolved.api_key.as_deref(), Some(TEST_SECRET));

        let legacy_after =
            std::fs::read(QioqioHome::credentials_path(&legacy_home)).unwrap();
        assert_eq!(legacy_before, legacy_after, "legacy credentials.toml mutated");

        // Idempotent second apply: nothing new imported, key preserved.
        let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
        let outcome = apply_migration(&plan, keychain, 4_000_000_000.0).unwrap();
        assert!(outcome.imported_meta.is_empty());
        assert!(outcome.wrote_keys.is_empty());
        assert_eq!(outcome.preserved_keys, vec!["c3-mig".to_owned()]);

        let view = MigrateOutcomeView::from(&outcome);
        let mut summary =
            MigrateSummary::from_plan("apply", &legacy_home, &gateway_home, &plan);
        summary.outcome = Some(view);
        let json = serde_json::to_string_pretty(&summary).unwrap();
        assert!(!json.contains(TEST_SECRET), "apply JSON leaked the secret");
        assert!(!summary.legacy_credentials_deleted);
        let text = render_migrate_text(&summary);
        assert!(text.contains("reminder: legacy credentials.toml was NOT deleted"));

        std::fs::remove_dir_all(&legacy_home).ok();
        std::fs::remove_dir_all(&gateway_home).ok();
    }

    #[test]
    fn migrate_apply_without_keychain_backend_fails_closed_with_guidance() {
        let legacy_home = temp_dir("mig-nokey-legacy");
        let gateway_home = temp_dir("mig-nokey-gateway");
        write_legacy_credentials(&legacy_home, TEST_SECRET);

        let args = AuthMigrateGatewayArgs {
            dry_run: false,
            apply: true,
            json: false,
        };
        let err = exec_migrate_at(&args, &legacy_home, &gateway_home, None)
            .expect_err("apply without backend must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("QIOQIO_KEYCHAIN_FILE"), "error must be actionable: {msg}");
        assert!(!msg.contains(TEST_SECRET), "error leaked the secret");
        assert!(
            !gateway_home
                .join(gateway::GATEWAY_PROVIDERS_REL_PATH)
                .exists(),
            "failed apply must not leave a registry behind"
        );

        std::fs::remove_dir_all(&legacy_home).ok();
        std::fs::remove_dir_all(&gateway_home).ok();
    }
}
