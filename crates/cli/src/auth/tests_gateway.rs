//! Unit tests for the Gateway read-through adapter and the one-way
//! `credentials.toml` → `ProviderRegistry` + `KeychainBackend` migration.
//!
//! CI safety: every keychain interaction goes through the in-memory
//! `FakeKeychain` (or a failing wrapper around it); the real OS keychain is
//! never touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use qioqio_contract::ProviderProtocol;
use qioqio_platform::keychain::{FakeKeychain, KeyRef, KeychainBackend, SecretString};
use qioqio_policy::providers::ProvidersDocument;

use super::gateway::{
    GatewayAuthority, GATEWAY_PROVIDERS_REL_PATH, adapter_kind_to_protocol, gateway_auth_disabled,
    protocol_to_adapter_kind, provider_name_to_protocol, resolve_gateway_home,
};
use super::migrate_gateway::{
    MigrationAction, apply_migration, plan_migration, rollback_migration, scrub_secret_material,
};
use super::scanner::ScannerEnv;
use super::store::{
    collect_active_secret_literals_with_gateway, resolve_provider_auth_with_gateway, save_credentials,
};
use super::{CredentialsFile, StoredProviderEntry};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_c2_gateway_{prefix}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_legacy_credentials(home: &Path, providers: Vec<(&str, StoredProviderEntry)>) {
    let mut creds = CredentialsFile::default();
    for (name, entry) in providers {
        creds
            .providers
            .insert(name.to_owned(), entry);
    }
    save_credentials(home, &creds).expect("save legacy credentials.toml");
}

fn entry_with_key(key: &str) -> StoredProviderEntry {
    StoredProviderEntry {
        api_key: Some(key.to_owned()),
        ..StoredProviderEntry::default()
    }
}

fn write_gateway_registry(gateway_home: &Path, json: &str) {
    let path = gateway_home.join(GATEWAY_PROVIDERS_REL_PATH);
    fs::create_dir_all(path.parent().unwrap()).expect("mkdir gateway config");
    fs::write(&path, json).expect("write providers.json");
}

fn fake_keychain() -> Arc<FakeKeychain> {
    Arc::new(FakeKeychain::new())
}

fn scan_env(home: &Path) -> ScannerEnv {
    ScannerEnv::with_home(home)
}

/* ------------------------------------------------------------------ */
/* Gateway home resolution & kill-switch                               */
/* ------------------------------------------------------------------ */

#[test]
fn gateway_home_resolution_mirrors_gateway_priority() {
    let qioqio_home = PathBuf::from("/tmp/qh");
    let app_support = PathBuf::from("/tmp/appsupport");
    let home = PathBuf::from("/home/tester");

    // QIOQIO_HOME wins over QIOQIO_APP_SUPPORT.
    assert_eq!(
        resolve_gateway_home(
            Some(qioqio_home.as_os_str()),
            Some(app_support.as_os_str()),
            Some(home.as_os_str())
        ),
        Some(qioqio_home.clone())
    );
    // QIOQIO_APP_SUPPORT wins over the platform default.
    assert_eq!(
        resolve_gateway_home(None, Some(app_support.as_os_str()), Some(home.as_os_str())),
        Some(app_support.clone())
    );
    // Platform default mirrors gateway `Paths::resolve()` on every OS.
    assert_eq!(
        resolve_gateway_home(None, None, Some(home.as_os_str())),
        Some(home.join("Library").join("Application Support").join("QioQio"))
    );
    // No HOME at all -> unresolved (authority disabled).
    assert_eq!(resolve_gateway_home(None, None, None), None);
}

#[test]
fn gateway_auth_kill_switch_recognizes_disabled_values() {
    for off in ["0", "false", "off", "disabled", " OFF "] {
        assert!(gateway_auth_disabled(Some(off)), "{off} should disable");
    }
    for on in ["1", "true", "on", ""] {
        assert!(!gateway_auth_disabled(Some(on)), "{on} should not disable");
    }
    assert!(!gateway_auth_disabled(None));
}

/* ------------------------------------------------------------------ */
/* Read-through resolution precedence                                  */
/* ------------------------------------------------------------------ */

#[test]
fn open_with_missing_or_unparseable_registry_degrades_gracefully() {
    let dir = TempDirGuard::new("open_degrade");

    // Missing providers.json -> None.
    assert!(GatewayAuthority::open_with(Some(dir.path().to_path_buf()), None).is_none());

    // Unparseable providers.json -> empty authority with a diagnostic note,
    // never an error that embeds file content.
    write_gateway_registry(dir.path(), "{ not valid json !");
    let authority =
        GatewayAuthority::open_with(Some(dir.path().to_path_buf()), None).expect("authority");
    assert!(authority.list_providers().is_empty());
    let note = authority.load_note().expect("load note present");
    assert!(note.contains("unparseable"), "unexpected note: {note}");
}

#[test]
fn resolve_auth_prefers_gateway_authority_over_legacy_store() {
    let dir = TempDirGuard::new("prefer_gateway");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("anthropic", entry_with_key("sk-legacy-ant-key-000000"))],
    );

    let gateway_home = dir.path().join("gateway");
    write_gateway_registry(
        &gateway_home,
        r#"{"version":1,"providers":[{"id":"anthropic","name":"Anthropic","baseUrl":"https://api.anthropic.com","protocol":"anthropic"}]}"#,
    );
    let kc = fake_keychain();
    kc.save(
        &KeyRef::provider("anthropic"),
        &SecretString::new("sk-gateway-ant-key-999999"),
    )
    .unwrap();
    let authority =
        GatewayAuthority::open_with(Some(gateway_home), Some(kc)).expect("authority");

    let resolved = resolve_provider_auth_with_gateway(
        Some(&legacy_home),
        "anthropic",
        &scan_env(dir.path()),
        Some(&authority),
    )
    .unwrap()
    .expect("resolved");
    assert_eq!(resolved.api_key.as_deref(), Some("sk-gateway-ant-key-999999"));
    assert_eq!(resolved.base_url.as_deref(), Some("https://api.anthropic.com"));
    assert_eq!(resolved.adapter_kind.as_deref(), Some("anthropic"));
    assert!(resolved.source_label.contains("gateway"));

    // Debug output never contains the plaintext key (only the masked form).
    let dbg = format!("{resolved:?}");
    assert!(!dbg.contains("sk-gateway-ant-key-999999"), "leak: {dbg}");
    assert!(dbg.contains("sk-gat...9999"), "expected masked key in: {dbg}");
}

#[test]
fn resolve_auth_falls_back_to_legacy_on_gateway_miss() {
    let dir = TempDirGuard::new("legacy_fallback");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("deepseek", entry_with_key("sk-legacy-deepseek-1111"))],
    );

    // Gateway registry exists but only knows anthropic; keychain has no
    // deepseek entry -> legacy chain must answer unchanged.
    let gateway_home = dir.path().join("gateway");
    write_gateway_registry(
        &gateway_home,
        r#"{"version":1,"providers":[{"id":"anthropic","name":"Anthropic","baseUrl":"https://api.anthropic.com","protocol":"anthropic"}]}"#,
    );
    let authority = GatewayAuthority::open_with(Some(gateway_home), Some(fake_keychain()))
        .expect("authority");

    let resolved = resolve_provider_auth_with_gateway(
        Some(&legacy_home),
        "deepseek",
        &scan_env(dir.path()),
        Some(&authority),
    )
    .unwrap()
    .expect("resolved via legacy");
    assert_eq!(resolved.api_key.as_deref(), Some("sk-legacy-deepseek-1111"));
    assert!(resolved.source_label.contains("credentials.toml"));

    // And with no gateway authority at all the pure legacy chain is intact.
    let resolved = resolve_provider_auth_with_gateway(
        Some(&legacy_home),
        "deepseek",
        &scan_env(dir.path()),
        None,
    )
    .unwrap()
    .expect("resolved legacy-only");
    assert_eq!(resolved.api_key.as_deref(), Some("sk-legacy-deepseek-1111"));
}

#[test]
fn resolve_auth_skips_disabled_gateway_provider() {
    let dir = TempDirGuard::new("disabled_gateway");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("openai", entry_with_key("sk-legacy-openai-2222"))],
    );

    let gateway_home = dir.path().join("gateway");
    write_gateway_registry(
        &gateway_home,
        r#"{"version":1,"providers":[{"id":"openai","name":"OpenAI","baseUrl":"https://api.openai.com/v1","protocol":"openai-chat","enabled":false}]}"#,
    );
    let kc = fake_keychain();
    kc.save(&KeyRef::provider("openai"), &SecretString::new("sk-gateway-openai-3333"))
        .unwrap();
    let authority =
        GatewayAuthority::open_with(Some(gateway_home), Some(kc)).expect("authority");

    // enabled=false -> gateway skipped, legacy answers.
    let resolved = resolve_provider_auth_with_gateway(
        Some(&legacy_home),
        "openai",
        &scan_env(dir.path()),
        Some(&authority),
    )
    .unwrap()
    .expect("resolved");
    assert_eq!(resolved.api_key.as_deref(), Some("sk-legacy-openai-2222"));
}

#[test]
fn gateway_provider_info_exposes_metadata_and_models() {
    let dir = TempDirGuard::new("provider_info");
    write_gateway_registry(
        dir.path(),
        r#"{"version":1,"providers":[{"id":"openrouter","name":"OpenRouter","baseUrl":"https://openrouter.ai/api/v1","protocol":"openai-compat","discoveredModels":["a","b"],"enabled":true}]}"#,
    );
    let kc = fake_keychain();
    kc.save(&KeyRef::provider("openrouter"), &SecretString::new("sk-or-v1-info-key-4444"))
        .unwrap();
    let authority = GatewayAuthority::open_with(Some(dir.path().to_path_buf()), Some(kc))
        .expect("authority");

    let info = authority.provider_info("openrouter").expect("info");
    assert_eq!(info.models, vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(info.protocol, ProviderProtocol::OpenaiCompat);
    assert!(info.key_stored);
    assert!(info.enabled);

    let missing = authority.provider_info("ghost");
    assert!(missing.is_none());
}

#[test]
fn collect_active_secret_literals_includes_gateway_keychain_keys() {
    let dir = TempDirGuard::new("collect_literals");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("anthropic", entry_with_key("sk-legacy-collect-5555"))],
    );
    write_gateway_registry(
        dir.path(),
        r#"{"version":1,"providers":[{"id":"openai","name":"OpenAI","baseUrl":"https://api.openai.com/v1","protocol":"openai-chat"}]}"#,
    );
    let kc = fake_keychain();
    kc.save(&KeyRef::provider("openai"), &SecretString::new("sk-gateway-collect-6666"))
        .unwrap();
    let authority = GatewayAuthority::open_with(Some(dir.path().to_path_buf()), Some(kc))
        .expect("authority");

    let secrets =
        collect_active_secret_literals_with_gateway(Some(&legacy_home), &scan_env(dir.path()), Some(&authority));
    assert!(secrets.iter().any(|s| s == "sk-gateway-collect-6666"));
    assert!(secrets.iter().any(|s| s == "sk-legacy-collect-5555"));
}

#[test]
fn protocol_adapter_mappings_round_trip() {
    assert_eq!(protocol_to_adapter_kind(ProviderProtocol::Anthropic), "anthropic");
    assert_eq!(protocol_to_adapter_kind(ProviderProtocol::Gemini), "gemini");
    assert_eq!(protocol_to_adapter_kind(ProviderProtocol::OpenaiResponses), "openai_resp");
    assert_eq!(protocol_to_adapter_kind(ProviderProtocol::OpenaiChat), "openai");
    assert_eq!(protocol_to_adapter_kind(ProviderProtocol::OpenaiCompat), "openai");

    assert_eq!(
        adapter_kind_to_protocol("anthropic", Some("https://proxy.example/v1")),
        ProviderProtocol::Anthropic
    );
    assert_eq!(
        adapter_kind_to_protocol("openai", Some("https://api.openai.com/v1")),
        ProviderProtocol::OpenaiChat
    );
    assert_eq!(
        adapter_kind_to_protocol("openai", Some("http://127.0.0.1:19999/v1")),
        ProviderProtocol::OpenaiCompat
    );
    assert_eq!(
        adapter_kind_to_protocol("ollama", None),
        ProviderProtocol::OpenaiCompat
    );
    assert_eq!(provider_name_to_protocol("openai"), ProviderProtocol::OpenaiChat);
    assert_eq!(provider_name_to_protocol("gemini"), ProviderProtocol::Gemini);
    assert_eq!(provider_name_to_protocol("myproxy"), ProviderProtocol::OpenaiCompat);
}

/* ------------------------------------------------------------------ */
/* Migration: dry-run plan                                             */
/* ------------------------------------------------------------------ */

#[test]
fn plan_is_secret_free_and_skips_unimportable_entries() {
    let dir = TempDirGuard::new("plan_dry_run");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();

    let mut creds = CredentialsFile::default();
    creds.providers.insert(
        "anthropic".to_owned(),
        entry_with_key("sk-plan-ant-supersecret-7777"),
    );
    creds.providers.insert(
        "openai".to_owned(),
        StoredProviderEntry {
            api_key: Some("sk-plan-openai-supersecret-8888".to_owned()),
            base_url: Some("https://api.openai.com/v1".to_owned()),
            adapter_kind: Some("openai".to_owned()),
            model: Some("gpt-4o".to_owned()),
            ..StoredProviderEntry::default()
        },
    );
    creds.providers.insert(
        "claude-ext".to_owned(),
        StoredProviderEntry {
            external_ref: Some("claude".to_owned()),
            ..StoredProviderEntry::default()
        },
    );
    creds.providers.insert(
        "empty-key".to_owned(),
        StoredProviderEntry {
            api_key: Some("   ".to_owned()),
            ..StoredProviderEntry::default()
        },
    );
    save_credentials(&legacy_home, &creds).unwrap();

    let gateway_home = dir.path().join("gateway");
    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();

    // No file was created by planning (dry-run is side-effect free).
    assert!(!gateway_home.join(GATEWAY_PROVIDERS_REL_PATH).exists());

    // Debug output of the plan never contains any secret material.
    let dbg = format!("{plan:?}");
    assert!(!dbg.contains("supersecret"), "leak in plan: {dbg}");

    let ids: Vec<&str> = plan
        .import
        .iter()
        .map(|e| e.provider_id.as_str())
        .collect();
    assert_eq!(ids, vec!["anthropic", "openai"]);
    assert!(plan.import.iter().all(|e| e.has_api_key));
    assert!(matches!(
        &plan.import[0].action,
        MigrationAction::FullImport { protocol, base_url, .. }
        if *protocol == ProviderProtocol::Anthropic
            && base_url.contains("api.anthropic.com")
    ));
    assert!(matches!(
        &plan.import[1].action,
        MigrationAction::FullImport { protocol, .. }
        if *protocol == ProviderProtocol::OpenaiChat
    ));

    let skip_ids: Vec<&str> = plan.skip.iter().map(|s| s.provider_id.as_str()).collect();
    assert!(skip_ids.contains(&"claude-ext"));
    assert!(skip_ids.contains(&"empty-key"));
    let ext_reason = plan
        .skip
        .iter()
        .find(|s| s.provider_id == "claude-ext")
        .unwrap();
    assert!(ext_reason.reason.contains("external_ref"));
    assert!(!ext_reason.reason.contains("supersecret"));
}

#[test]
fn plan_marks_already_registered_providers_as_key_refresh() {
    let dir = TempDirGuard::new("plan_key_refresh");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("openai", entry_with_key("sk-refresh-openai-1234"))],
    );

    let gateway_home = dir.path().join("gateway");
    write_gateway_registry(
        &gateway_home,
        r#"{"version":1,"providers":[{"id":"openai","name":"Corp OpenAI","baseUrl":"https://corp-proxy.example/v1","protocol":"openai-compat"}]}"#,
    );

    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
    assert_eq!(plan.import.len(), 1);
    assert!(matches!(
        &plan.import[0].action,
        MigrationAction::KeyRefresh { .. }
    ));
}

/* ------------------------------------------------------------------ */
/* Migration: apply / verify / rollback                                */
/* ------------------------------------------------------------------ */

#[test]
fn apply_imports_registry_and_keys_then_read_through_resolves() {
    let dir = TempDirGuard::new("apply_import");
    let legacy_home = dir.path().join("legacy");
    let legacy_path = legacy_home.join("credentials.toml");
    fs::create_dir_all(&legacy_home).unwrap();

    let mut creds = CredentialsFile::default();
    creds.providers.insert(
        "anthropic".to_owned(),
        entry_with_key("sk-apply-ant-aaaa1111bbbb"),
    );
    creds.providers.insert(
        "myproxy".to_owned(),
        StoredProviderEntry {
            api_key: Some("sk-apply-proxy-cccc2222dddd".to_owned()),
            base_url: Some("http://127.0.0.1:19999/v1".to_owned()),
            ..StoredProviderEntry::default()
        },
    );
    save_credentials(&legacy_home, &creds).unwrap();
    let legacy_bytes_before = fs::read(&legacy_path).unwrap();

    let gateway_home = dir.path().join("gateway");
    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
    assert_eq!(plan.import.len(), 2);

    let kc = fake_keychain();
    let outcome = apply_migration(&plan, kc.clone(), 1_700_000_000.0).unwrap();
    assert_eq!(outcome.imported_meta.len(), 2);
    assert_eq!(outcome.wrote_keys.len(), 2);

    // providers.json written (0600 on Unix) and parseable.
    let reg_path = gateway_home.join(GATEWAY_PROVIDERS_REL_PATH);
    assert!(reg_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&reg_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "providers.json must be 0600");
    }
    let raw = fs::read_to_string(&reg_path).unwrap();
    let doc: ProvidersDocument = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc.providers.len(), 2);
    let proxy = doc
        .providers
        .iter()
        .find(|p| p.id == "myproxy")
        .expect("myproxy imported");
    assert_eq!(proxy.protocol, ProviderProtocol::OpenaiCompat);
    assert_eq!(proxy.base_url, "http://127.0.0.1:19999/v1");
    assert!(proxy.local, "localhost proxy must be local");
    assert_eq!(proxy.hosts, vec!["127.0.0.1".to_owned()]);
    assert_eq!(proxy.config_source.as_deref(), Some("harness-import"));
    assert!(!raw.contains("apiKey"), "providers.json must never carry key material");

    // Secrets never land in providers.json.
    assert!(!raw.contains("sk-apply"), "secret leaked into providers.json");

    // Keychain now holds both keys.
    assert_eq!(
        kc.load(&KeyRef::provider("anthropic"))
            .unwrap()
            .unwrap()
            .expose_secret(),
        "sk-apply-ant-aaaa1111bbbb"
    );

    // Read-through resolution now prefers the migrated authority.
    let authority = GatewayAuthority::open_with(Some(gateway_home), Some(kc)).unwrap();
    let resolved = resolve_provider_auth_with_gateway(
        Some(&legacy_home),
        "anthropic",
        &scan_env(dir.path()),
        Some(&authority),
    )
    .unwrap()
    .unwrap();
    assert_eq!(resolved.api_key.as_deref(), Some("sk-apply-ant-aaaa1111bbbb"));
    assert!(resolved.source_label.contains("gateway"));

    // One-way safety: legacy credentials.toml is byte-identical.
    assert_eq!(fs::read(&legacy_path).unwrap(), legacy_bytes_before);
}

#[test]
fn apply_preserves_existing_gateway_metadata_and_keys() {
    let dir = TempDirGuard::new("apply_preserve");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("openai", entry_with_key("sk-stale-legacy-openai-0000"))],
    );

    let gateway_home = dir.path().join("gateway");
    let original_json = r#"{"version":1,"providers":[{"id":"openai","name":"Corp OpenAI","baseUrl":"https://corp-proxy.example/v1","protocol":"openai-compat","enabled":true}]}"#;
    write_gateway_registry(&gateway_home, original_json);

    // Keychain already holds a NEWER gateway-side key.
    let kc = fake_keychain();
    kc.save(&KeyRef::provider("openai"), &SecretString::new("sk-fresh-gateway-openai-9999"))
        .unwrap();

    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
    let outcome = apply_migration(&plan, kc.clone(), 1_700_000_000.0).unwrap();
    assert!(outcome.imported_meta.is_empty(), "existing meta must not be rewritten");
    assert!(outcome.wrote_keys.is_empty(), "existing key must not be overwritten");
    assert_eq!(outcome.preserved_keys, vec!["openai".to_owned()]);

    // Registry bytes unchanged (metadata authority preserved).
    let raw = fs::read_to_string(gateway_home.join(GATEWAY_PROVIDERS_REL_PATH)).unwrap();
    let doc: ProvidersDocument = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc.providers.len(), 1);
    assert_eq!(doc.providers[0].name, "Corp OpenAI");
    assert_eq!(doc.providers[0].base_url, "https://corp-proxy.example/v1");

    // Fresh gateway key survives, not the stale legacy one.
    assert_eq!(
        kc.load(&KeyRef::provider("openai"))
            .unwrap()
            .unwrap()
            .expose_secret(),
        "sk-fresh-gateway-openai-9999"
    );
}

/// Keychain backend whose Nth `save` fails (simulates a real OS keychain
/// error mid-migration). Probes/loads delegate to the inner fake.
struct FlakyKeychain {
    inner: FakeKeychain,
    fail_saves_from: usize,
    saves: AtomicUsize,
}

impl KeychainBackend for FlakyKeychain {
    fn save(&self, key_ref: &KeyRef, secret: &SecretString) -> qioqio_platform::Result<()> {
        let n = self.saves.fetch_add(1, Ordering::SeqCst);
        if n >= self.fail_saves_from {
            return Err(qioqio_platform::PlatformError::Keychain(
                "simulated keychain outage".into(),
            ));
        }
        self.inner.save(key_ref, secret)
    }
    fn load(&self, key_ref: &KeyRef) -> qioqio_platform::Result<Option<SecretString>> {
        self.inner.load(key_ref)
    }
    fn delete(&self, key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
        self.inner.delete(key_ref)
    }
    fn exists(&self, key_ref: &KeyRef) -> qioqio_platform::Result<bool> {
        self.inner.exists(key_ref)
    }
}

#[test]
fn apply_auto_rolls_back_and_scrubs_secrets_on_keychain_failure() {
    let dir = TempDirGuard::new("auto_rollback");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();

    let mut creds = CredentialsFile::default();
    creds.providers.insert(
        "anthropic".to_owned(),
        entry_with_key("sk-rb-ant-ffff1111eeee"),
    );
    creds.providers.insert(
        "deepseek".to_owned(),
        entry_with_key("sk-rb-deep-ffff2222dddd"),
    );
    save_credentials(&legacy_home, &creds).unwrap();

    let gateway_home = dir.path().join("gateway");
    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
    assert_eq!(plan.import.len(), 2);

    // Fail the 2nd save (after anthropic's key was already written).
    let kc = Arc::new(FlakyKeychain {
        inner: FakeKeychain::new(),
        fail_saves_from: 1,
        saves: AtomicUsize::new(0),
    });
    let err = apply_migration(&plan, kc.clone(), 1_700_000_000.0)
        .expect_err("migration must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("rolled back"), "unexpected error: {msg}");
    assert!(!msg.contains("sk-rb-"), "secret leaked into error: {msg}");

    // Auto-rollback removed the registry file entirely (it did not exist
    // before this migration).
    assert!(!gateway_home.join(GATEWAY_PROVIDERS_REL_PATH).exists());
    // Auto-rollback deleted the one key that had been written.
    assert!(!kc.exists(&KeyRef::provider("anthropic")).unwrap());
    assert!(!kc.exists(&KeyRef::provider("deepseek")).unwrap());
}

#[test]
fn manual_rollback_restores_previous_registry_and_deletes_new_keys() {
    let dir = TempDirGuard::new("manual_rollback");
    let legacy_home = dir.path().join("legacy");
    fs::create_dir_all(&legacy_home).unwrap();
    write_legacy_credentials(
        &legacy_home,
        vec![("anthropic", entry_with_key("sk-mrb-ant-12341234"))],
    );

    let gateway_home = dir.path().join("gateway");
    let original_json = r#"{"version":1,"providers":[{"id":"mock","name":"QioQio Mock Provider","baseUrl":"http://127.0.0.1:8787","protocol":"openai-compat","local":true}]}"#;
    write_gateway_registry(&gateway_home, original_json);

    let plan = plan_migration(&legacy_home, &gateway_home).unwrap();
    let kc = fake_keychain();
    let outcome = apply_migration(&plan, kc.clone(), 1_700_000_000.0).unwrap();
    assert_eq!(outcome.imported_meta, vec!["anthropic".to_owned()]);
    assert!(gateway_home
        .join(GATEWAY_PROVIDERS_REL_PATH)
        .is_file());

    let report = rollback_migration(&outcome).unwrap();
    assert!(report.registry_restored);
    assert_eq!(report.deleted_keys, vec!["anthropic".to_owned()]);

    // Previous bytes restored verbatim; migrated key gone; pre-existing keys
    // (none here) would have been kept.
    let raw = fs::read_to_string(gateway_home.join(GATEWAY_PROVIDERS_REL_PATH)).unwrap();
    assert_eq!(raw, original_json);
    assert!(!kc.exists(&KeyRef::provider("anthropic")).unwrap());
}

#[test]
fn scrub_secret_material_redacts_known_and_prefixed_tokens() {
    let out = scrub_secret_material(
        "save key failed for sk-ant-live-zzzz9999aaaa and MY_SECRET_VALUE",
        &["MY_SECRET_VALUE"],
    );
    assert!(!out.contains("MY_SECRET_VALUE"));
    assert!(!out.contains("sk-ant-live-zzzz9999aaaa"));
    assert!(out.contains("[REDACTED]"));
}
