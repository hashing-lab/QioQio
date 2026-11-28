use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::scanner::{ScannerEnv, scan_all_secret_literals, scan_host_credentials};
use super::store::{
    collect_active_secret_literals, load_credentials, remove_provider_entry, resolve_external_ref,
    resolve_provider_auth, save_credentials, update_user_config, upsert_provider_entry,
};
use super::{
    AuthKind, CredSourceKind, CredentialsFile, StoredProviderEntry, mask_secret, validate_base_url,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m2_auth_{prefix}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir parent");
        }
        fs::write(&p, content).expect("write fixture");
        p
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mask_secret_and_validate_base_url_handle_boundaries() {
    assert_eq!(mask_secret("abc"), "****");
    assert_eq!(mask_secret("12345678"), "****5678");
    assert_eq!(mask_secret("sk-custom-4321"), "sk-cus...4321");
    assert_eq!(mask_secret("中文密钥测试一二三四"), "****一二三四");

    assert!(validate_base_url("http://127.0.0.1:8080/v1").is_ok());
    assert!(validate_base_url("https://api.openai.com/v1").is_ok());
    assert!(validate_base_url("").is_err());
    assert!(validate_base_url("not-a-valid-url").is_err());
    assert!(validate_base_url("ftp://example.com").is_err());
    assert!(validate_base_url("http:///missing-host").is_err());
    assert!(validate_base_url("https://bad url/v1").is_err());
}

#[test]
fn scanner_discovers_all_seven_agent_sources_and_acp_binaries_isolated() {
    let dir = TempDirGuard::new("all_sources");
    let pi_key = "sk-or-v1-pi-secret-9f2a";
    let oc_key = "sk-opencode-secret-4411";
    let cx_key = "sk-codex-secret-8822";
    let cl_key = "sk-ant-claude-secret-7733";
    let gm_key = "AIzaSyGeminiSecret6644";
    let ai_key = "sk-aider-secret-5500";
    let env_key = "sk-env-deepseek-1199";

    dir.write(
        ".pi/agent/auth.json",
        &format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#),
    );
    dir.write(
        ".pi/agent/models.json",
        r#"{"providers":{"myproxy":{"baseUrl":"http://127.0.0.1:19999/v1","apiKey":"sk-myproxy-secret-0011","models":[{"id":"custom-m1"}]}}}"#,
    );
    dir.write(
        ".local/share/opencode/auth.json",
        &format!(r#"{{"groq":{{"type":"api","key":"{oc_key}"}}}}"#),
    );
    dir.write(
        ".codex/auth.json",
        &format!(
            r#"{{"OPENAI_API_KEY":"{cx_key}","tokens":{{"access_token":"oauth-codex-tok-1234"}}}}"#
        ),
    );
    dir.write(
        ".codex/config.toml",
        "base_url = \"https://codex-proxy.local/v1\"\nmodel = \"gpt-5-codex\"\n",
    );
    dir.write(
        ".claude/.credentials.json",
        &format!(r#"{{"claudeAiOauth":{{"accessToken":"{cl_key}","subscriptionType":"max"}}}}"#),
    );
    dir.write(".gemini/.env", &format!("GEMINI_API_KEY={gm_key}\n"));
    dir.write(".aider.conf.yml", &format!("openai-api-key: {ai_key}\n"));

    let bin_dir = dir.path().join(".bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let acp_bin = bin_dir.join("claude-agent-acp");
    fs::write(&acp_bin, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&acp_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut env = ScannerEnv::with_home(dir.path());
    env.path = Some(bin_dir.into_os_string());
    env.vars
        .insert("DEEPSEEK_API_KEY".to_owned(), env_key.to_owned());
    env.vars
        .insert("OPENAI_API_KEY".to_owned(), "   ".to_owned());

    let report = scan_host_credentials(&env);
    for expected_src in [
        CredSourceKind::Pi,
        CredSourceKind::OpenCode,
        CredSourceKind::Codex,
        CredSourceKind::Claude,
        CredSourceKind::Gemini,
        CredSourceKind::Aider,
        CredSourceKind::Env,
    ] {
        assert!(
            report.credentials.iter().any(|c| c.source == expected_src),
            "missing source {expected_src:?}"
        );
    }

    assert!(report.credentials.iter().any(|c| {
        c.provider == "myproxy" && c.base_url.as_deref() == Some("http://127.0.0.1:19999/v1")
    }));
    // Blank OPENAI_API_KEY must be ignored
    assert!(!report.credentials.iter().any(|c| {
        c.source == CredSourceKind::Env && c.env_var.as_deref() == Some("OPENAI_API_KEY")
    }));
    // Claude OAuth + ACP binary pairing detected
    assert!(report.acp_adapters.iter().any(|a| {
        a.binary == "claude-agent-acp" && a.found_path.is_some() && a.subscription_detected
    }));
    // Debug formatting must never leak raw secrets
    let dbg = format!("{report:?}");
    for raw in [pi_key, oc_key, cx_key, cl_key, gm_key, ai_key, env_key] {
        assert!(!dbg.contains(raw), "Debug output leaked raw secret!");
    }

    let lits = scan_all_secret_literals(&env);
    assert!(lits.contains(&pi_key.to_owned()));
    assert!(lits.contains(&gm_key.to_owned()));
}

#[test]
fn scanner_handles_malformed_files_without_panicking() {
    let dir = TempDirGuard::new("malformed");
    dir.write(".pi/agent/auth.json", "{bad json");
    dir.write(".codex/auth.json", "not json");
    dir.write(".codex/config.toml", "[broken");
    dir.write(".claude/.credentials.json", "corrupt");
    dir.write(".aider.conf.yml", ":::bad_yaml:::");
    dir.write(".gemini/.env", "GEMINI_API_KEY=AIzaValidFallback123456\n");

    let env = ScannerEnv::with_home(dir.path());
    let report = scan_host_credentials(&env);
    assert!(!report.warnings.is_empty());
    assert!(
        report
            .credentials
            .iter()
            .any(|c| c.provider == "gemini" && c.auth_kind == AuthKind::ApiKey)
    );
}

#[test]
fn store_enforces_0600_tightening_external_ref_fail_closed_and_config_preserve() {
    let dir = TempDirGuard::new("store");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    let creds_path = qhome.join("credentials.toml");
    fs::write(&creds_path, "[providers.openai]\napi_key = \"sk-old-1111\"\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&creds_path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    upsert_provider_entry(
        &qhome,
        "deepseek",
        StoredProviderEntry {
            api_key: Some("sk-new-2222".to_owned()),
            source: Some("manual".to_owned()),
            ..StoredProviderEntry::default()
        },
    )
    .expect("upsert deepseek");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "credentials.toml must be tightened to 0600");
    }

    let pi_auth = dir.write(
        ".pi/agent/auth.json",
        r#"{"openrouter":{"type":"api_key","key":"sk-or-extref-8899"}}"#,
    );
    upsert_provider_entry(
        &qhome,
        "openrouter",
        StoredProviderEntry {
            source: Some("external_ref".to_owned()),
            external_ref: Some(format!("pi:{}", pi_auth.display())),
            ..StoredProviderEntry::default()
        },
    )
    .expect("upsert external_ref");

    let env = ScannerEnv::with_home(dir.path());
    let resolved = resolve_provider_auth(Some(&qhome), "openrouter", &env)
        .expect("resolve openrouter")
        .expect("openrouter auth");
    assert_eq!(resolved.api_key.as_deref(), Some("sk-or-extref-8899"));

    let active_lits = collect_active_secret_literals(Some(&qhome), &env);
    assert!(active_lits.contains(&"sk-new-2222".to_owned()));
    assert!(active_lits.contains(&"sk-or-extref-8899".to_owned()));

    // Dangling external_ref fails closed
    assert!(resolve_external_ref("pi:/nonexistent/auth.json", "openrouter", &env).is_err());

    // Logout removes only target provider
    assert!(remove_provider_entry(&qhome, "deepseek").unwrap());
    assert!(!remove_provider_entry(&qhome, "nonexistent").unwrap());
    let loaded = load_credentials(&qhome).unwrap();
    assert!(!loaded.providers.contains_key("deepseek"));
    assert!(loaded.providers.contains_key("openrouter"));

    // save_credentials preserves 0600
    save_credentials(&qhome, &CredentialsFile::default()).unwrap();

    // update_user_config preserves unrelated keys
    update_user_config(&qhome, |tbl| {
        super::store::set_toml_subtable_value(
            tbl,
            "ui",
            "hud_enabled",
            toml::Value::Boolean(true),
        );
    })
    .unwrap();
    update_user_config(&qhome, |tbl| {
        super::store::set_toml_subtable_value(
            tbl,
            "ui",
            "language",
            toml::Value::String("zh-CN".to_owned()),
        );
    })
    .unwrap();
    let cfg_raw = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(cfg_raw.contains("hud_enabled = true"));
    assert!(cfg_raw.contains("language = \"zh-CN\""));
}
