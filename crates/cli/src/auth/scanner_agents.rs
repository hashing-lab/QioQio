use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::scanner::{
    ScannerEnv, clean_secret, dedup_push_path, json_str, parse_pi_models_store_file,
    parse_pi_settings_default,
};
use super::{
    AuthKind, CredSourceKind, ScanReport, ScannedCredential, canonical_provider_name,
    is_known_genai_adapter, map_pi_api_to_adapter_kind,
};

struct PiModelHint {
    base_url: Option<String>,
    api_key: Option<String>,
    adapter_kind: Option<String>,
    models: Vec<String>,
}

fn looks_like_env_var_name(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && raw.contains('_')
        && raw == raw.to_ascii_uppercase()
}

fn resolve_pi_api_key(raw: Option<&str>, env: &ScannerEnv) -> Option<String> {
    let cleaned = clean_secret(raw)?;
    if cleaned.starts_with('!') {
        return None;
    }
    if looks_like_env_var_name(&cleaned) {
        return env.get_var(&cleaned).map(str::to_owned);
    }
    Some(cleaned)
}

fn extract_pi_provider_models(pobj: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = pobj.get("models").and_then(Value::as_array) else {
        return out;
    };
    for m in arr {
        let cand = m
            .as_str()
            .or_else(|| m.get("id").and_then(Value::as_str))
            .or_else(|| m.get("name").and_then(Value::as_str));
        if let Some(s) = cand.map(str::trim).filter(|s| !s.is_empty())
            && !out.iter().any(|existing| existing == s)
        {
            out.push(s.to_owned());
        }
    }
    out
}

pub(crate) fn parse_pi_models_file(
    path: &Path,
    env: &ScannerEnv,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        warnings.push(format!("cannot read Pi models.json: {}", path.display()));
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("Pi models.json unreadable/malformed: {}", path.display()));
        return;
    };
    let Some(providers) = val.get("providers").and_then(Value::as_object) else {
        return;
    };
    for (prov, pval) in providers {
        if super::scanner_zcode::is_forbidden_antigravity_provider(prov) {
            continue;
        }
        let Some(pobj) = pval.as_object() else { continue };
        let prov_id = canonical_provider_name(prov);
        let base_url = clean_secret(json_str(pobj, &["baseUrl", "base_url"]));
        if base_url
            .as_deref()
            .is_some_and(super::scanner_zcode::is_forbidden_antigravity_provider)
        {
            continue;
        }
        let api_key = resolve_pi_api_key(json_str(pobj, &["apiKey", "api_key", "key"]), env);
        let adapter_kind = json_str(pobj, &["api", "adapter_kind", "adapterKind"])
            .and_then(map_pi_api_to_adapter_kind)
            .or_else(|| {
                (base_url.is_some() && !is_known_genai_adapter(&prov_id))
                    .then(|| "openai".to_owned())
            });
        let models = extract_pi_provider_models(pobj);
        if api_key.is_some() || base_url.is_some() || !models.is_empty() {
            out.push(ScannedCredential {
                provider: prov_id,
                source: CredSourceKind::Pi,
                auth_kind: AuthKind::ApiKey,
                secret: api_key,
                base_url,
                adapter_kind,
                model_hint: models.first().cloned(),
                models,
                source_path: Some(path.to_path_buf()),
                env_var: None,
                subscription_label: None,
            });
        }
    }
}

fn merge_pi_hint(cred: &mut ScannedCredential, hint: &PiModelHint) {
    if cred.secret.is_none() {
        cred.secret = hint.api_key.clone();
    }
    if cred.base_url.is_none() {
        cred.base_url = hint.base_url.clone();
    }
    if cred.adapter_kind.is_none() {
        cred.adapter_kind = hint.adapter_kind.clone();
    }
    if cred.model_hint.is_none() {
        cred.model_hint = hint.models.first().cloned();
    }
    for m in &hint.models {
        if !cred.models.contains(m) {
            cred.models.push(m.clone());
        }
    }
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
            let mut model_entries = Vec::new();
            parse_pi_models_file(&models_path, env, &mut model_entries, &mut report.warnings);
            for entry in model_entries {
                model_hints.insert(
                    entry.provider.clone(),
                    PiModelHint {
                        base_url: entry.base_url,
                        api_key: entry.secret,
                        adapter_kind: entry.adapter_kind,
                        models: entry.models,
                    },
                );
            }
        }

        let mut store_hints: BTreeMap<String, PiModelHint> = BTreeMap::new();
        let store_path = dir.join("models-store.json");
        if store_path.is_file() {
            let mut store_entries = Vec::new();
            parse_pi_models_store_file(&store_path, &mut store_entries, &mut report.warnings);
            for entry in store_entries {
                store_hints.insert(
                    entry.provider.clone(),
                    PiModelHint {
                        base_url: entry.base_url,
                        api_key: None,
                        adapter_kind: entry.adapter_kind,
                        models: entry.models,
                    },
                );
            }
        }
        let default_pref = parse_pi_settings_default(&dir);

        let start_len = report.credentials.len();
        for fname in ["auth.json", "auth-profiles.json"] {
            let p = dir.join(fname);
            if p.is_file() {
                parse_pi_auth_file(&p, &mut report.credentials, &mut report.warnings);
            }
        }

        for cred in &mut report.credentials[start_len..] {
            if let Some(hint) = model_hints.get(&cred.provider) {
                merge_pi_hint(cred, hint);
            }
            if let Some(store_hint) = store_hints.get(&cred.provider) {
                merge_pi_hint(cred, store_hint);
            }
            if let Some((ref def_prov, ref def_model)) = default_pref
                && cred.provider == *def_prov
            {
                cred.model_hint = Some(def_model.clone());
                if let Some(pos) = cred.models.iter().position(|m| m == def_model) {
                    if pos > 0 {
                        let m = cred.models.remove(pos);
                        cred.models.insert(0, m);
                    }
                } else {
                    cred.models.insert(0, def_model.clone());
                }
            }
        }
        for (prov, mut hint) in model_hints {
            if !report.credentials[start_len..]
                .iter()
                .any(|c| c.provider == prov)
                && (hint.api_key.is_some() || (hint.base_url.is_some() && !hint.models.is_empty()))
            {
                if let Some(sh) = store_hints.get(&prov) {
                    if hint.base_url.is_none() {
                        hint.base_url = sh.base_url.clone();
                    }
                    if hint.adapter_kind.is_none() {
                        hint.adapter_kind = sh.adapter_kind.clone();
                    }
                    for m in &sh.models {
                        if !hint.models.contains(m) {
                            hint.models.push(m.clone());
                        }
                    }
                }
                let first_model = hint.models.first().cloned();
                report.credentials.push(ScannedCredential {
                    provider: prov,
                    source: CredSourceKind::Pi,
                    auth_kind: AuthKind::ApiKey,
                    secret: hint.api_key,
                    base_url: hint.base_url,
                    adapter_kind: hint.adapter_kind,
                    model_hint: first_model,
                    models: hint.models,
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
            if k == "profiles" || super::scanner_zcode::is_forbidden_antigravity_provider(k) {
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
                            adapter_kind: None,
                            model_hint: None,
                            models: Vec::new(),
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
                    if super::scanner_zcode::is_forbidden_antigravity_provider(&prov) {
                        continue;
                    }
                    let secret = clean_secret(json_str(
                        obj,
                        &["key", "apiKey", "api_key", "token", "access_token", "access"],
                    ));
                    let base_url = clean_secret(json_str(obj, &["baseUrl", "base_url"]));
                    let adapter_kind = json_str(obj, &["api", "adapter_kind"])
                        .and_then(map_pi_api_to_adapter_kind);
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
                            adapter_kind,
                            model_hint: None,
                            models: Vec::new(),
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
        if super::scanner_zcode::is_forbidden_antigravity_provider(&prov) {
            continue;
        }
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
                adapter_kind: None,
                model_hint: None,
                models: Vec::new(),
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
                if let Some(m) = &model_hint
                    && !cred.models.contains(m)
                {
                    cred.models.push(m.clone());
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
            adapter_kind: None,
            model_hint: None,
            models: Vec::new(),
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
            adapter_kind: None,
            model_hint: None,
            models: Vec::new(),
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
            adapter_kind: None,
            model_hint: None,
            models: Vec::new(),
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
                adapter_kind: None,
                model_hint: None,
                models: Vec::new(),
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
    let model_hint = clean_secret(
        env_obj
            .and_then(|e| json_str(e, &["ANTHROPIC_MODEL"]))
            .or_else(|| json_str(&root, &["model"])),
    );
    let models = model_hint.iter().cloned().collect();

    if let Some(secret) = clean_secret(key) {
        out.push(ScannedCredential {
            provider: "anthropic".to_owned(),
            source: CredSourceKind::Claude,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: clean_secret(base_url),
            adapter_kind: None,
            model_hint,
            models,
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
            adapter_kind: None,
            model_hint: None,
            models: Vec::new(),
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
        let model_hint = yaml_str(&["model"]);
        let models = model_hint.iter().cloned().collect();
        out.push(ScannedCredential {
            provider: "gemini".to_owned(),
            source: CredSourceKind::Gemini,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: yaml_str(&["base_url", "baseUrl"]),
            adapter_kind: None,
            model_hint,
            models,
            source_path: Some(path.to_path_buf()),
            env_var: None,
            subscription_label: None,
        });
    }
}


