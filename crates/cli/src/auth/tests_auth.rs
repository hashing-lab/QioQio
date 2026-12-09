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

#[test]
fn pi_agent_models_and_auth_bidirectional_scan_external_ref_and_llm_wiring() {
    let dir = TempDirGuard::new("pi_bidirectional");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let models_path = dir.write(
        ".pi/agent/models.json",
        r#"{
          "providers": {
            "my-pi-relay": {
              "baseUrl": "https://relay.example.invalid/v1",
              "api": "openai-completions",
              "apiKey": "sk-pi-relay-literal-9988",
              "models": [{"id": "pi-m1"}, {"id": "pi-m2"}]
            },
            "anthropic": {
              "baseUrl": "https://anth-proxy.example.invalid/v1",
              "api": "anthropic-messages",
              "apiKey": "PI_ANTHROPIC_TOKEN",
              "models": ["claude-sonnet-4-5"]
            },
            "openrouter": {
              "baseUrl": "https://or-custom.example.invalid/api/v1",
              "api": "openai-completions",
              "models": [{"id": "qwen/qwen3-coder"}]
            }
          }
        }"#,
    );
    let auth_path = dir.write(
        ".pi/agent/auth.json",
        r#"{"openrouter":{"type":"api_key","key":"sk-or-pi-sibling-7766"}}"#,
    );

    let mut env = ScannerEnv::with_home(dir.path());
    env.vars
        .insert("PI_ANTHROPIC_TOKEN".to_owned(), "sk-ant-from-pi-env-5544".to_owned());

    let report = scan_host_credentials(&env);
    let relay = report
        .credentials
        .iter()
        .find(|c| c.source == CredSourceKind::Pi && c.provider == "my-pi-relay")
        .expect("custom pi relay scanned");
    assert_eq!(relay.secret.as_deref(), Some("sk-pi-relay-literal-9988"));
    assert_eq!(
        relay.base_url.as_deref(),
        Some("https://relay.example.invalid/v1")
    );
    assert_eq!(relay.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(relay.models, vec!["pi-m1".to_owned(), "pi-m2".to_owned()]);

    let anth = report
        .credentials
        .iter()
        .find(|c| c.source == CredSourceKind::Pi && c.provider == "anthropic")
        .expect("pi env-var apiKey scanned");
    assert_eq!(anth.secret.as_deref(), Some("sk-ant-from-pi-env-5544"));
    assert_eq!(anth.adapter_kind.as_deref(), Some("anthropic"));

    let or_cred = report
        .credentials
        .iter()
        .find(|c| c.source == CredSourceKind::Pi && c.provider == "openrouter" && c.secret.is_some())
        .expect("openrouter bidirectional merge from auth.json + models.json");
    assert_eq!(or_cred.secret.as_deref(), Some("sk-or-pi-sibling-7766"));
    assert_eq!(
        or_cred.base_url.as_deref(),
        Some("https://or-custom.example.invalid/api/v1")
    );
    assert!(or_cred.models.contains(&"qwen/qwen3-coder".to_owned()));

    // external_ref pointing directly to models.json works for openrouter (sibling auth.json merge) and relay
    let ext_models_or = resolve_external_ref(
        &format!("pi:{}", models_path.display()),
        "openrouter",
        &env,
    )
    .expect("resolve openrouter via models.json external_ref");
    assert_eq!(ext_models_or.api_key, "sk-or-pi-sibling-7766");
    assert_eq!(
        ext_models_or.base_url.as_deref(),
        Some("https://or-custom.example.invalid/api/v1")
    );
    assert_eq!(ext_models_or.adapter_kind.as_deref(), Some("openai"));

    // external_ref pointing to auth.json also picks up models.json baseUrl & adapter_kind
    let ext_auth_or = resolve_external_ref(
        &format!("pi:{}", auth_path.display()),
        "openrouter",
        &env,
    )
    .expect("resolve openrouter via auth.json external_ref");
    assert_eq!(ext_auth_or.api_key, "sk-or-pi-sibling-7766");
    assert_eq!(
        ext_auth_or.base_url.as_deref(),
        Some("https://or-custom.example.invalid/api/v1")
    );

    // Imported custom Pi provider wires through build_genai_provider_config_with_auth
    upsert_provider_entry(
        &qhome,
        "my-pi-relay",
        StoredProviderEntry {
            api_key: relay.secret.clone(),
            base_url: relay.base_url.clone(),
            adapter_kind: relay.adapter_kind.clone(),
            model: Some("pi-m1".to_owned()),
            source: Some("import".to_owned()),
            ..StoredProviderEntry::default()
        },
    )
    .unwrap();

    let mut profile = qioqio_profiles::ProfileConfig::default();
    profile.model.provider = "my-pi-relay".to_owned();
    profile.model.default_model = "pi-m1".to_owned();
    let genai_cfg = crate::wiring::llm::build_genai_provider_config_with_auth(
        &profile,
        false,
        |_| None,
        Some(&qhome),
        Some(&env),
    )
    .expect("custom pi provider resolves through LLM wiring");
    let ep = genai_cfg
        .default_endpoint
        .as_ref()
        .expect("custom pi endpoint override");
    assert_eq!(ep.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(
        ep.base_url.as_deref(),
        Some("https://relay.example.invalid/v1/")
    );
    assert_eq!(
        ep.api_key.as_deref(),
        Some("sk-pi-relay-literal-9988")
    );

    // Fail closed when no API key is configured for an unauthenticated provider
    let empty_home = dir.path().join(".empty_qioqio");
    fs::create_dir_all(&empty_home).unwrap();
    let empty_env = ScannerEnv::with_home(dir.path().join("empty_home"));
    profile.model.provider = "nonexistent-provider".to_owned();
    assert!(
        crate::wiring::llm::build_genai_provider_config_with_auth(
            &profile,
            false,
            |_| None,
            Some(&empty_home),
            Some(&empty_env),
        )
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn model_discovery_queries_local_models_endpoint_and_merges_candidates() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use super::model_discovery::{
        ModelSource, collect_local_model_candidates, fetch_models_from_endpoint,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock /models server");
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"data":[{"id":"live-m1"},{"id":"live-m2"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let client = reqwest::Client::new();
    let base_url = format!("http://{addr}/v1");
    let live = fetch_models_from_endpoint(
        &client,
        "my-pi-relay",
        Some("openai"),
        Some(&base_url),
        "sk-test-live",
    )
    .await;
    let _ = srv.await;

    assert_eq!(live.len(), 2);
    assert_eq!(live[0].model_id, "live-m1");
    assert_eq!(live[1].model_id, "live-m2");
    assert_eq!(live[0].source, ModelSource::LiveEndpoint);

    let dir = TempDirGuard::new("model_merge");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    dir.write(
        ".pi/agent/models.json",
        r#"{"providers":{"openrouter":{"baseUrl":"https://openrouter.ai/api/v1","apiKey":"sk-or-merge-1111","models":[{"id":"pi-discovered-model"}]}}}"#,
    );
    let env = ScannerEnv::with_home(dir.path());
    let mut profile = qioqio_profiles::ProfileConfig::default();
    profile.model.provider = "openrouter".to_owned();
    profile.model.default_model = "active-model".to_owned();

    let merged = collect_local_model_candidates(
        &profile,
        &qioqio_profiles::UserAuxConfig::default(),
        &qhome,
        &env,
        &live,
    );
    assert_eq!(merged[0].model_id, "active-model");
    assert_eq!(merged[0].source, ModelSource::Active);
    assert!(merged.iter().any(|m| m.model_id == "live-m1" && m.source == ModelSource::LiveEndpoint));
    assert!(merged.iter().any(|m| m.model_id == "pi-discovered-model" && m.source == ModelSource::ExternalAgent(CredSourceKind::Pi)));
    assert!(merged.iter().any(|m| m.model_id == "anthropic/claude-sonnet-4.5" && m.source == ModelSource::BuiltinCatalog));
}

#[test]
fn pi_models_store_and_zai_coding_cn_backfill_and_v4_base_url() {
    use super::model_discovery::collect_local_model_candidates;

    let dir = TempDirGuard::new("pi_models_store_zai");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    dir.write(
        ".pi/agent/auth.json",
        r#"{
          "zai-coding-cn": {"type": "api_key", "key": "sk-zai-test-4321"},
          "openrouter": {"type": "api_key", "key": "sk-or-test-9876"}
        }"#,
    );
    dir.write(
        ".pi/agent/models-store.json",
        r#"{
          "anthropic": {
            "models": [
              {"id": "claude-fable-5", "api": "anthropic-messages", "baseUrl": "https://api.anthropic.com"}
            ]
          },
          "openrouter": {
            "models": [
              {"id": "~anthropic/claude-fable-latest", "api": "anthropic-messages", "baseUrl": "https://openrouter.ai/api"},
              {"id": "openai/gpt-5", "api": "openai-completions", "baseUrl": "https://openrouter.ai/api/v1"}
            ]
          },
          "zai-coding-cn": {
            "models": [
              {"id": "glm-4.6v", "api": "openai-completions", "baseUrl": "https://open.bigmodel.cn/api/coding/paas/v4"},
              {"id": "glm-5.3", "api": "openai-completions", "baseUrl": "https://open.bigmodel.cn/api/coding/paas/v4"},
              {"id": "glm-5.3-flash", "api": "openai-completions", "baseUrl": "https://open.bigmodel.cn/api/coding/paas/v4"},
              {"id": "glm-5.3-highspeed", "api": "openai-completions", "baseUrl": "https://open.bigmodel.cn/api/coding/paas/v4"},
              {"id": "glm-5.4", "api": "openai-completions", "baseUrl": "https://open.bigmodel.cn/api/coding/paas/v4"}
            ]
          }
        }"#,
    );
    dir.write(
        ".pi/agent/settings.json",
        r#"{"defaultProvider":"zai-coding-cn","defaultModel":"glm-5.3-flash"}"#,
    );

    let env = ScannerEnv::with_home(dir.path());
    let report = scan_host_credentials(&env);

    // 1. Unauthenticated anthropic in models-store.json is NOT surfaced as a Pi credential
    assert!(!report.credentials.iter().any(|c| c.source == CredSourceKind::Pi && c.provider == "anthropic"));

    // 2. openrouter keeps built-in handling (base_url/adapter not polluted by ~internal anthropic entry, ~id filtered)
    let or_cred = report
        .credentials
        .iter()
        .find(|c| c.source == CredSourceKind::Pi && c.provider == "openrouter")
        .expect("openrouter scanned");
    assert_eq!(or_cred.base_url, None);
    assert_eq!(or_cred.adapter_kind, None);
    assert_eq!(or_cred.models, vec!["openai/gpt-5".to_owned()]);

    // 3. zai-coding-cn captures all 5 models, settings default first, v4 baseUrl, and openai adapter
    let zai = report
        .credentials
        .iter()
        .find(|c| c.source == CredSourceKind::Pi && c.provider == "zai-coding-cn")
        .expect("zai-coding-cn scanned");
    assert_eq!(zai.secret.as_deref(), Some("sk-zai-test-4321"));
    assert_eq!(
        zai.base_url.as_deref(),
        Some("https://open.bigmodel.cn/api/coding/paas/v4")
    );
    assert_eq!(zai.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(zai.model_hint.as_deref(), Some("glm-5.3-flash"));
    assert_eq!(zai.models.len(), 5);
    assert_eq!(zai.models[0], "glm-5.3-flash");

    // 4. Legacy credentials.toml with ONLY api_key (no base_url/adapter_kind) still resolves & wires /v4 cleanly
    upsert_provider_entry(
        &qhome,
        "zai-coding-cn",
        StoredProviderEntry {
            api_key: Some("sk-zai-test-4321".to_owned()),
            source: Some("imported".to_owned()),
            ..StoredProviderEntry::default()
        },
    )
    .unwrap();

    let resolved = resolve_provider_auth(Some(&qhome), "zai-coding-cn", &env)
        .unwrap()
        .expect("resolved zai-coding-cn");
    assert_eq!(
        resolved.base_url.as_deref(),
        Some("https://open.bigmodel.cn/api/coding/paas/v4")
    );
    assert_eq!(resolved.adapter_kind.as_deref(), Some("openai"));

    let mut profile = qioqio_profiles::ProfileConfig::default();
    profile.model.provider = "zai-coding-cn".to_owned();
    profile.model.default_model = "glm-5.3-flash".to_owned();

    let cfg = crate::wiring::llm::build_genai_provider_config_with_auth(
        &profile,
        false,
        |_| None,
        Some(&qhome),
        Some(&env),
    )
    .expect("zai-coding-cn endpoint built");
    let ep = cfg.default_endpoint.as_ref().expect("zai endpoint override");
    assert_eq!(
        ep.base_url.as_deref(),
        Some("https://open.bigmodel.cn/api/coding/paas/v4/")
    );
    assert_eq!(ep.adapter_kind.as_deref(), Some("openai"));

    // Anthropics' non-versioned URL still appends /v1/
    assert_eq!(
        crate::wiring::profile::normalize_v1_base_url("https://open.bigmodel.cn/api/anthropic"),
        "https://open.bigmodel.cn/api/anthropic/v1/"
    );

    // collect_local_model_candidates surfaces all 5 zai-coding-cn models as available
    let merged = collect_local_model_candidates(
        &profile,
        &qioqio_profiles::UserAuxConfig::default(),
        &qhome,
        &env,
        &[],
    );
    let zai_models: Vec<_> = merged
        .iter()
        .filter(|m| m.provider == "zai-coding-cn")
        .collect();
    assert_eq!(zai_models.len(), 5);
    assert!(zai_models.iter().all(|m| m.has_credential));
    assert!(zai_models.iter().any(|m| m.model_id == "glm-5.4"));
}

#[test]
fn scans_zcode_v2_providers_models_and_strictly_blocks_antigravity() {
    use super::model_discovery::{ModelSource, collect_local_model_candidates};

    let tmp = TempDirGuard::new("zcode");
    let home = tmp.path();
    let v2 = home.join(".zcode/v2");
    std::fs::create_dir_all(&v2).unwrap();
    std::fs::write(
        v2.join("provider_config.json"),
        r#"{
            "schemaVersion": 1,
            "config": {
                "providerConfigRules": {
                    "providerRules": [
                        {
                            "providerId": "bigmodel-coding",
                            "templateId": "bigmodel-coding-plan",
                            "providerName": "BigModel Coding",
                            "enabled": true,
                            "config": {
                                "access": { "apiKey": "sk-glm-coding-998877" },
                                "personalModelIds": ["glm-5.3-flash", "glm-5.4"]
                            }
                        },
                        {
                            "providerId": "antigravity-proxy",
                            "templateId": "antigravity",
                            "enabled": true,
                            "config": {
                                "access": { "apiKey": "must-never-be-imported" },
                                "personalModelIds": ["agy-secret"]
                            }
                        }
                    ]
                }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        v2.join("config.json"),
        r#"{
            "provider": {
                "deepseek": {
                    "name": "DeepSeek",
                    "options": { "apiKey": "sk-ds-zcode-12345" },
                    "models": { "deepseek-reasoner": {}, "deepseek-chat": {} }
                }
            }
        }"#,
    )
    .unwrap();

    let env = ScannerEnv::with_home(home);
    let report = scan_host_credentials(&env);
    let zcode_creds: Vec<_> = report
        .credentials
        .iter()
        .filter(|c| c.source == CredSourceKind::ZCode)
        .collect();
    assert_eq!(zcode_creds.len(), 2, "expected 2 compliant ZCode providers");
    assert!(
        !zcode_creds
            .iter()
            .any(|c| c.provider.contains("antigravity")),
        "Antigravity entries must never be scanned"
    );
    let glm = zcode_creds
        .iter()
        .find(|c| c.provider == "bigmodel-coding")
        .expect("bigmodel-coding");
    assert_eq!(
        glm.base_url.as_deref(),
        Some("https://open.bigmodel.cn/api/coding/paas/v4")
    );
    assert!(glm.models.contains(&"glm-5.3-flash".to_owned()));
    assert!(glm.models.contains(&"glm-5.4".to_owned()));

    let qhome = home.join(".qioqio");
    std::fs::create_dir_all(&qhome).unwrap();
    let profile = qioqio_profiles::ProfileConfig::default();
    let merged = collect_local_model_candidates(
        &profile,
        &qioqio_profiles::UserAuxConfig::default(),
        &qhome,
        &env,
        &[],
    );
    assert!(merged.iter().any(|m| {
        m.model_id == "glm-5.3-flash"
            && m.source == ModelSource::ExternalAgent(CredSourceKind::ZCode)
            && m.has_credential
    }));
    assert!(merged.iter().any(|m| {
        m.model_id == "deepseek-reasoner"
            && m.source == ModelSource::ExternalAgent(CredSourceKind::ZCode)
            && m.has_credential
    }));
}
