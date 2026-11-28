use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::scanner::{ScannerEnv, clean_secret, dedup_push_path, json_str};
use super::{AuthKind, CredSourceKind, ScanReport, ScannedCredential, canonical_provider_name};

struct PiModelHint {
    base_url: Option<String>,
    api_key: Option<String>,
    first_model: Option<String>,
}

pub(super) fn scan_pi(env: &ScannerEnv, report: &mut ScanReport) {
    let mut dirs = Vec::new();
    let mut seen_dirs = BTreeSet::new();
    if let Some(d) = &env.pi_coding_agent_dir {
        dedup_push_path(&mut dirs, &mut seen_dirs, d.clone());
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut dirs, &mut seen_dirs, h.join(".pi").join("agent"));
        }
    }

    for dir in dirs {
        let mut model_hints: BTreeMap<String, PiModelHint> = BTreeMap::new();
        let models_path = dir.join("models.json");
        if models_path.is_file() {
            match std::fs::read_to_string(&models_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            {
                Some(val) => {
                    if let Some(providers) = val.get("providers").and_then(Value::as_object) {
                        for (prov, pval) in providers {
                            let Some(pobj) = pval.as_object() else { continue };
                            let prov_id = canonical_provider_name(prov);
                            let base_url =
                                clean_secret(json_str(pobj, &["baseUrl", "base_url"]));
                            let api_key =
                                clean_secret(json_str(pobj, &["apiKey", "api_key", "key"]));
                            let first_model = pobj
                                .get("models")
                                .and_then(Value::as_array)
                                .and_then(|arr| arr.first())
                                .and_then(|m| {
                                    m.as_str()
                                        .or_else(|| m.get("id").and_then(Value::as_str))
                                })
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            model_hints.insert(
                                prov_id,
                                PiModelHint {
                                    base_url,
                                    api_key,
                                    first_model,
                                },
                            );
                        }
                    }
                }
                None => report.warnings.push(format!(
                    "Pi models.json unreadable/malformed: {}",
                    models_path.display()
                )),
            }
        }

        let start_len = report.credentials.len();
        for fname in ["auth.json", "auth-profiles.json"] {
            let p = dir.join(fname);
            if p.is_file() {
                parse_pi_auth_file(&p, &mut report.credentials, &mut report.warnings);
            }
        }

        for cred in &mut report.credentials[start_len..] {
            if let Some(hint) = model_hints.get(&cred.provider) {
                if cred.base_url.is_none() {
                    cred.base_url = hint.base_url.clone();
                }
                if cred.model_hint.is_none() {
                    cred.model_hint = hint.first_model.clone();
                }
            }
        }
        for (prov, hint) in model_hints {
            if !report.credentials[start_len..]
                .iter()
                .any(|c| c.provider == prov)
                && (hint.api_key.is_some() || hint.base_url.is_some())
            {
                report.credentials.push(ScannedCredential {
                    provider: prov,
                    source: CredSourceKind::Pi,
                    auth_kind: AuthKind::ApiKey,
                    secret: hint.api_key,
                    base_url: hint.base_url,
                    model_hint: hint.first_model,
                    source_path: Some(models_path.clone()),
                    env_var: None,
                    subscription_label: None,
                });
            }
        }
    }
}

pub(crate) fn parse_pi_auth_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        warnings.push(format!("cannot read Pi auth file: {}", path.display()));
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed Pi auth JSON: {}", path.display()));
        return;
    };
    let Some(root) = val.as_object() else { return };

    let mut parse_map = |map: &serde_json::Map<String, Value>| {
        for (k, v) in map {
            if k == "profiles" {
                continue;
            }
            match v {
                Value::String(s) => {
                    if let Some(sec) = clean_secret(Some(s)) {
                        out.push(ScannedCredential {
                            provider: canonical_provider_name(k),
                            source: CredSourceKind::Pi,
                            auth_kind: AuthKind::ApiKey,
                            secret: Some(sec),
                            base_url: None,
                            model_hint: None,
                            source_path: Some(path.to_path_buf()),
                            env_var: None,
                            subscription_label: None,
                        });
                    }
                }
                Value::Object(obj) => {
                    let prov = json_str(obj, &["provider"])
                        .map(canonical_provider_name)
                        .unwrap_or_else(|| canonical_provider_name(k));
                    let secret = clean_secret(json_str(
                        obj,
                        &["key", "apiKey", "api_key", "token", "access_token", "access"],
                    ));
                    let base_url = clean_secret(json_str(obj, &["baseUrl", "base_url"]));
                    let typ = json_str(obj, &["type"]).unwrap_or("");
                    let auth_kind = if typ.eq_ignore_ascii_case("oauth") {
                        AuthKind::OAuthSubscription
                    } else {
                        AuthKind::ApiKey
                    };
                    if secret.is_some() || auth_kind == AuthKind::OAuthSubscription {
                        out.push(ScannedCredential {
                            provider: prov,
                            source: CredSourceKind::Pi,
                            auth_kind,
                            secret,
                            base_url,
                            model_hint: None,
                            source_path: Some(path.to_path_buf()),
                            env_var: None,
                            subscription_label: (auth_kind == AuthKind::OAuthSubscription)
                                .then(|| "Pi OAuth".to_owned()),
                        });
                    }
                }
                _ => {}
            }
        }
    };

    if let Some(profiles) = root.get("profiles").and_then(Value::as_object) {
        parse_map(profiles);
    }
    parse_map(root);
}

pub(super) fn scan_opencode(env: &ScannerEnv, report: &mut ScanReport) {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(oc) = &env.opencode_home {
        dedup_push_path(&mut paths, &mut seen, oc.join("auth.json"));
    }
    if let Some(xdg) = &env.xdg_data_home {
        dedup_push_path(&mut paths, &mut seen, xdg.join("opencode").join("auth.json"));
    }
    for h in env.home_roots() {
        dedup_push_path(
            &mut paths,
            &mut seen,
            h.join(".local").join("share").join("opencode").join("auth.json"),
        );
    }
    for p in paths {
        if p.is_file() {
            parse_opencode_auth_file(&p, &mut report.credentials, &mut report.warnings);
        }
    }
}

pub(crate) fn parse_opencode_auth_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed OpenCode auth JSON: {}", path.display()));
        return;
    };
    for (prov, v) in root {
        let Some(obj) = v.as_object() else { continue };
        let secret = clean_secret(json_str(
            obj,
            &["key", "apiKey", "api_key", "token", "access_token", "access"],
        ));
        let base_url = clean_secret(json_str(obj, &["baseUrl", "base_url"]));
        let typ = json_str(obj, &["type"]).unwrap_or("");
        let auth_kind = if typ.eq_ignore_ascii_case("oauth") {
            AuthKind::OAuthSubscription
        } else {
            AuthKind::ApiKey
        };
        if secret.is_some() || auth_kind == AuthKind::OAuthSubscription {
            out.push(ScannedCredential {
                provider: canonical_provider_name(&prov),
                source: CredSourceKind::OpenCode,
                auth_kind,
                secret,
                base_url,
                model_hint: None,
                source_path: Some(path.to_path_buf()),
                env_var: None,
                subscription_label: (auth_kind == AuthKind::OAuthSubscription)
                    .then(|| "OpenCode OAuth".to_owned()),
            });
        }
    }
}

pub(super) fn scan_codex(env: &ScannerEnv, report: &mut ScanReport) {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(d) = &env.codex_home {
        dedup_push_path(&mut dirs, &mut seen, d.clone());
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut dirs, &mut seen, h.join(".codex"));
        }
    }

    for dir in dirs {
        let mut base_url_hint: Option<String> = None;
        let mut model_hint: Option<String> = None;
        let cfg_path = dir.join("config.toml");
        if cfg_path.is_file() {
            match std::fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|s| toml::from_str::<toml::Table>(&s).ok())
            {
                Some(tbl) => {
                    base_url_hint = tbl
                        .get("base_url")
                        .or_else(|| tbl.get("openai_base_url"))
                        .and_then(toml::Value::as_str)
                        .and_then(|s| clean_secret(Some(s)));
                    model_hint = tbl
                        .get("model")
                        .and_then(toml::Value::as_str)
                        .and_then(|s| clean_secret(Some(s)));
                    if base_url_hint.is_none()
                        && let Some(mp_name) = tbl.get("model_provider").and_then(toml::Value::as_str)
                        && let Some(mp_tbl) = tbl
                            .get("model_providers")
                            .and_then(toml::Value::as_table)
                            .and_then(|m| m.get(mp_name))
                            .and_then(toml::Value::as_table)
                    {
                        base_url_hint = mp_tbl
                            .get("base_url")
                            .and_then(toml::Value::as_str)
                            .and_then(|s| clean_secret(Some(s)));
                    }
                }
                None => report
                    .warnings
                    .push(format!("malformed Codex config.toml: {}", cfg_path.display())),
            }
        }

        let auth_path = dir.join("auth.json");
        if auth_path.is_file() {
            let start = report.credentials.len();
            parse_codex_auth_file(&auth_path, &mut report.credentials, &mut report.warnings);
            for cred in &mut report.credentials[start..] {
                if cred.base_url.is_none() {
                    cred.base_url = base_url_hint.clone();
                }
                if cred.model_hint.is_none() {
                    cred.model_hint = model_hint.clone();
                }
            }
        }
    }
}

pub(crate) fn parse_codex_auth_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed Codex auth.json: {}", path.display()));
        return;
    };
    if let Some(api_key) = clean_secret(json_str(&root, &["OPENAI_API_KEY", "api_key", "apiKey"])) {
        out.push(ScannedCredential {
            provider: "openai".to_owned(),
            source: CredSourceKind::Codex,
            auth_kind: AuthKind::ApiKey,
            secret: Some(api_key),
            base_url: None,
            model_hint: None,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
    let auth_mode = json_str(&root, &["auth_mode"]).unwrap_or("");
    let oauth_tok = root
        .get("tokens")
        .and_then(Value::as_object)
        .and_then(|t| clean_secret(json_str(t, &["access_token", "id_token"])));
    if oauth_tok.is_some() || auth_mode.eq_ignore_ascii_case("chatgpt_oauth") {
        out.push(ScannedCredential {
            provider: "openai".to_owned(),
            source: CredSourceKind::Codex,
            auth_kind: AuthKind::OAuthSubscription,
            secret: oauth_tok,
            base_url: None,
            model_hint: None,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: Some("ChatGPT OAuth".to_owned()),
        });
    }
}

pub(super) fn scan_claude(env: &ScannerEnv, report: &mut ScanReport) {
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(d) = &env.claude_config_dir {
        dedup_push_path(&mut dirs, &mut seen, d.clone());
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut dirs, &mut seen, h.join(".claude"));
        }
    }

    for dir in dirs {
        let creds_path = dir.join(".credentials.json");
        if creds_path.is_file() {
            parse_claude_creds_file(&creds_path, &mut report.credentials, &mut report.warnings);
        }
        let settings_path = dir.join("settings.json");
        if settings_path.is_file() {
            parse_claude_settings_file(
                &settings_path,
                &mut report.credentials,
                &mut report.warnings,
            );
        }
    }
}

pub(crate) fn parse_claude_creds_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed Claude .credentials.json: {}", path.display()));
        return;
    };
    if let Some(key) = clean_secret(json_str(
        &root,
        &["apiKey", "ANTHROPIC_API_KEY", "anthropicApiKey", "api_key"],
    )) {
        out.push(ScannedCredential {
            provider: "anthropic".to_owned(),
            source: CredSourceKind::Claude,
            auth_kind: AuthKind::ApiKey,
            secret: Some(key),
            base_url: None,
            model_hint: None,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
    if let Some(oauth) = root.get("claudeAiOauth").and_then(Value::as_object) {
        let tok = clean_secret(json_str(oauth, &["accessToken", "access_token"]));
        let sub_type = json_str(oauth, &["subscriptionType", "subscription_type"])
            .unwrap_or("Claude OAuth")
            .to_owned();
        if tok.is_some() || oauth.contains_key("subscriptionType") {
            out.push(ScannedCredential {
                provider: "anthropic".to_owned(),
                source: CredSourceKind::Claude,
                auth_kind: AuthKind::OAuthSubscription,
                secret: tok,
                base_url: None,
                model_hint: None,
                source_path: Some(path.to_path_buf()),
                env_var: None,
                subscription_label: Some(sub_type),
            });
        }
    }
}

pub(crate) fn parse_claude_settings_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("malformed Claude settings.json: {}", path.display()));
        return;
    };
    let env_obj = root.get("env").and_then(Value::as_object);
    let key = env_obj
        .and_then(|e| json_str(e, &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]))
        .or_else(|| json_str(&root, &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "apiKey"]));
    let base_url = env_obj
        .and_then(|e| json_str(e, &["ANTHROPIC_BASE_URL"]))
        .or_else(|| json_str(&root, &["ANTHROPIC_BASE_URL", "baseUrl"]));
    let model_hint = env_obj
        .and_then(|e| json_str(e, &["ANTHROPIC_MODEL"]))
        .or_else(|| json_str(&root, &["model"]));

    if let Some(secret) = clean_secret(key) {
        out.push(ScannedCredential {
            provider: "anthropic".to_owned(),
            source: CredSourceKind::Claude,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: clean_secret(base_url),
            model_hint: clean_secret(model_hint),
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}

pub(super) fn scan_gemini(env: &ScannerEnv, report: &mut ScanReport) {
    let mut env_paths = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(d) = &env.gemini_cli_home {
        dedup_push_path(&mut env_paths, &mut seen, d.join(".env"));
        dedup_push_path(&mut env_paths, &mut seen, d.join(".gemini").join(".env"));
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut env_paths, &mut seen, h.join(".gemini").join(".env"));
        }
    }
    for p in env_paths {
        if p.is_file() {
            parse_gemini_env_file(&p, &mut report.credentials);
        }
    }

    let mut yaml_paths = Vec::new();
    if let Some(xdg) = &env.xdg_config_home {
        dedup_push_path(
            &mut yaml_paths,
            &mut seen,
            xdg.join("gemini-api").join("config.yaml"),
        );
    }
    for h in env.home_roots() {
        dedup_push_path(
            &mut yaml_paths,
            &mut seen,
            h.join(".config").join("gemini-api").join("config.yaml"),
        );
    }
    for p in yaml_paths {
        if p.is_file() {
            parse_gemini_yaml_file(&p, &mut report.credentials, &mut report.warnings);
        }
    }
}

pub(crate) fn parse_gemini_env_file(path: &Path, out: &mut Vec<ScannedCredential>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let mut key: Option<String> = None;
    let mut base_url: Option<String> = None;
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let stripped = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((k, raw_v)) = stripped.split_once('=') else {
            continue;
        };
        let mut v = raw_v.trim();
        if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\'')))
        {
            v = &v[1..v.len() - 1];
        }
        let v_clean = clean_secret(Some(v));
        match k.trim() {
            "GEMINI_API_KEY" | "GOOGLE_API_KEY" if key.is_none() => key = v_clean,
            "GEMINI_BASE_URL" | "GOOGLE_GEMINI_BASE_URL" if base_url.is_none() => {
                base_url = v_clean
            }
            _ => {}
        }
    }
    if let Some(secret) = key {
        out.push(ScannedCredential {
            provider: "gemini".to_owned(),
            source: CredSourceKind::Gemini,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url,
            model_hint: None,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}

pub(crate) fn parse_gemini_yaml_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = yaml_serde::from_str::<yaml_serde::Value>(&raw) else {
        warnings.push(format!("malformed Gemini YAML config: {}", path.display()));
        return;
    };
    let Some(map) = val.as_mapping() else { return };
    let yaml_str = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| {
            map.get(yaml_serde::Value::String((*k).to_owned()))
                .and_then(yaml_serde::Value::as_str)
                .and_then(|s| clean_secret(Some(s)))
        })
    };
    if let Some(secret) = yaml_str(&["api_key", "apiKey", "gemini_api_key", "google_api_key"]) {
        out.push(ScannedCredential {
            provider: "gemini".to_owned(),
            source: CredSourceKind::Gemini,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: yaml_str(&["base_url", "baseUrl"]),
            model_hint: yaml_str(&["model"]),
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}

pub(super) fn scan_aider(env: &ScannerEnv, report: &mut ScanReport) {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(p) = &env.aider_conf {
        dedup_push_path(&mut paths, &mut seen, p.clone());
    } else {
        for h in env.home_roots() {
            dedup_push_path(&mut paths, &mut seen, h.join(".aider.conf.yml"));
        }
    }
    for p in paths {
        if p.is_file() {
            parse_aider_conf_file(&p, &mut report.credentials, &mut report.warnings);
        }
    }
}

pub(crate) fn parse_aider_conf_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = yaml_serde::from_str::<yaml_serde::Value>(&raw) else {
        warnings.push(format!("malformed Aider YAML: {}", path.display()));
        return;
    };
    let Some(map) = val.as_mapping() else { return };
    let get_str = |k: &str| -> Option<String> {
        map.get(yaml_serde::Value::String(k.to_owned()))
            .and_then(yaml_serde::Value::as_str)
            .and_then(|s| clean_secret(Some(s)))
    };
    let base_url = get_str("openai-api-base");
    let model_hint = get_str("model");

    if let Some(secret) = get_str("openai-api-key") {
        out.push(ScannedCredential {
            provider: "openai".to_owned(),
            source: CredSourceKind::Aider,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: base_url.clone(),
            model_hint: model_hint.clone(),
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
    if let Some(secret) = get_str("anthropic-api-key") {
        out.push(ScannedCredential {
            provider: "anthropic".to_owned(),
            source: CredSourceKind::Aider,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: None,
            model_hint: model_hint.clone(),
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
    if let Some(api_key_val) = map.get(yaml_serde::Value::String("api-key".to_owned())) {
        let items: Vec<&str> = match api_key_val {
            yaml_serde::Value::String(s) => vec![s.as_str()],
            yaml_serde::Value::Sequence(seq) => {
                seq.iter().filter_map(yaml_serde::Value::as_str).collect()
            }
            _ => Vec::new(),
        };
        for item in items {
            if let Some((prov, key)) = item.split_once('=')
                && let Some(secret) = clean_secret(Some(key))
            {
                out.push(ScannedCredential {
                    provider: canonical_provider_name(prov),
                    source: CredSourceKind::Aider,
                    auth_kind: AuthKind::ApiKey,
                    secret: Some(secret),
                    base_url: None,
                    model_hint: model_hint.clone(),
                    source_path: Some(path.to_path_buf()),
                    env_var: None,
                    subscription_label: None,
                });
            }
        }
    }
}
