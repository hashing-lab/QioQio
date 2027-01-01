use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    AcpAdapterStatus, AuthKind, CredSourceKind, ScanReport, ScannedCredential,
    canonical_provider_name, is_known_genai_adapter, map_pi_api_to_adapter_kind,
};

/// Injectable filesystem/environment snapshot for host credential scanning (never touches real `~/` in unit tests).
#[derive(Clone, Debug, Default)]
pub struct ScannerEnv {
    pub home: Option<PathBuf>,
    pub userprofile: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub pi_coding_agent_dir: Option<PathBuf>,
    pub opencode_home: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub claude_config_dir: Option<PathBuf>,
    pub gemini_cli_home: Option<PathBuf>,
    pub zcode_home: Option<PathBuf>,
    pub aider_conf: Option<PathBuf>,
    pub path: Option<OsString>,
    pub vars: BTreeMap<String, String>,
}

impl ScannerEnv {
    pub fn from_env() -> Self {
        let mut vars = BTreeMap::new();
        for (k, v) in std::env::vars() {
            vars.insert(k, v);
        }
        Self {
            home: non_empty_path_var("HOME"),
            userprofile: non_empty_path_var("USERPROFILE"),
            xdg_config_home: non_empty_path_var("XDG_CONFIG_HOME"),
            xdg_data_home: non_empty_path_var("XDG_DATA_HOME"),
            pi_coding_agent_dir: non_empty_path_var("PI_CODING_AGENT_DIR"),
            opencode_home: non_empty_path_var("OPENCODE_HOME"),
            codex_home: non_empty_path_var("CODEX_HOME"),
            claude_config_dir: non_empty_path_var("CLAUDE_CONFIG_DIR"),
            gemini_cli_home: non_empty_path_var("GEMINI_CLI_HOME"),
            zcode_home: non_empty_path_var("ZCODE_HOME"),
            aider_conf: non_empty_path_var("AIDER_CONF"),
            path: std::env::var_os("PATH"),
            vars,
        }
    }

    pub fn with_home(home: impl Into<PathBuf>) -> Self {
        let h = home.into();
        Self {
            xdg_config_home: Some(h.join(".config")),
            xdg_data_home: Some(h.join(".local/share")),
            home: Some(h),
            ..Self::default()
        }
    }

    pub fn get_var(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub(super) fn home_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for cand in [self.home.as_ref(), self.userprofile.as_ref()]
            .into_iter()
            .flatten()
        {
            if !cand.as_os_str().is_empty() && !out.contains(cand) {
                out.push(cand.clone());
            }
        }
        out
    }
}

fn non_empty_path_var(name: &str) -> Option<PathBuf> {
    let val = std::env::var_os(name)?;
    if val.is_empty() {
        return None;
    }
    if let Some(s) = val.to_str()
        && s.trim().is_empty()
    {
        return None;
    }
    Some(PathBuf::from(val))
}

pub(super) fn clean_secret(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(super) fn json_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn dedup_push_path(
    list: &mut Vec<PathBuf>,
    seen: &mut BTreeSet<PathBuf>,
    p: PathBuf,
) {
    let key = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
    if seen.insert(key) {
        list.push(p);
    }
}

pub(crate) use super::scanner_agents::{
    parse_claude_creds_file, parse_claude_settings_file, parse_codex_auth_file,
    parse_gemini_env_file, parse_gemini_yaml_file, parse_opencode_auth_file, parse_pi_auth_file,
    parse_pi_models_file,
};
use super::scanner_agents::{scan_claude, scan_codex, scan_gemini, scan_opencode, scan_pi};
pub(crate) use super::scanner_zcode::{parse_zcode_config_file, parse_zcode_provider_config_file};
use super::scanner_zcode::scan_zcode;

/// Scans all supported local AI agent configs, host `*_API_KEY` env vars, and ACP adapters on `PATH`.
pub fn scan_host_credentials(env: &ScannerEnv) -> ScanReport {
    let mut report = ScanReport::default();
    scan_pi(env, &mut report);
    scan_opencode(env, &mut report);
    scan_codex(env, &mut report);
    scan_claude(env, &mut report);
    scan_gemini(env, &mut report);
    scan_zcode(env, &mut report);
    scan_aider(env, &mut report);
    scan_host_env(env, &mut report);
    report.acp_adapters = scan_acp_adapters(env, &report.credentials);
    report
}

/// Collects all raw secret strings discovered across host agent files and env vars for redactor seeding.
pub fn scan_all_secret_literals(env: &ScannerEnv) -> Vec<String> {
    let report = scan_host_credentials(env);
    let mut secrets: Vec<String> = report
        .credentials
        .into_iter()
        .filter_map(|c| c.secret)
        .filter(|s| !s.trim().is_empty())
        .collect();
    secrets.sort();
    secrets.dedup();
    secrets
}

fn scan_host_env(env: &ScannerEnv, report: &mut ScanReport) {
    let known: &[(&str, &str, Option<&str>)] = &[
        ("ANTHROPIC_API_KEY", "anthropic", Some("ANTHROPIC_BASE_URL")),
        ("ANTHROPIC_AUTH_TOKEN", "anthropic", Some("ANTHROPIC_BASE_URL")),
        ("OPENAI_API_KEY", "openai", Some("OPENAI_BASE_URL")),
        ("DEEPSEEK_API_KEY", "deepseek", Some("DEEPSEEK_BASE_URL")),
        ("GEMINI_API_KEY", "gemini", Some("GEMINI_BASE_URL")),
        ("GOOGLE_API_KEY", "gemini", Some("GEMINI_BASE_URL")),
        ("OPENROUTER_API_KEY", "openrouter", Some("OPENROUTER_BASE_URL")),
        ("OPEN_ROUTER_API_KEY", "openrouter", Some("OPENROUTER_BASE_URL")),
        ("GROQ_API_KEY", "groq", None),
        ("XAI_API_KEY", "xai", None),
        ("COHERE_API_KEY", "cohere", None),
        ("MISTRAL_API_KEY", "mistral", None),
    ];
    let mut seen_vars = BTreeSet::new();
    for (var, prov, base_var) in known {
        if let Some(secret) = env.get_var(var) {
            seen_vars.insert((*var).to_owned());
            report.credentials.push(ScannedCredential {
                provider: (*prov).to_owned(),
                source: CredSourceKind::Env,
                auth_kind: AuthKind::ApiKey,
                secret: Some(secret.to_owned()),
                base_url: base_var.and_then(|bv| env.get_var(bv)).map(str::to_owned),
                adapter_kind: None,
                model_hint: None,
                models: Vec::new(),
                source_path: None,
                env_var: Some((*var).to_owned()),
                subscription_label: None,
            });
        }
    }
    for (var, raw) in &env.vars {
        if !seen_vars.contains(var)
            && var.ends_with("_API_KEY")
            && let Some(secret) = clean_secret(Some(raw))
        {
            let prefix = var.trim_end_matches("_API_KEY");
            if !prefix.is_empty()
                && !super::scanner_zcode::is_forbidden_antigravity_provider(prefix)
            {
                report.credentials.push(ScannedCredential {
                    provider: canonical_provider_name(prefix),
                    source: CredSourceKind::Env,
                    auth_kind: AuthKind::ApiKey,
                    secret: Some(secret),
                    base_url: None,
                    adapter_kind: None,
                    model_hint: None,
                    models: Vec::new(),
                    source_path: None,
                    env_var: Some(var.clone()),
                    subscription_label: None,
                });
            }
        }
    }
}

pub(crate) fn find_binary_in_path(path_env: Option<&OsString>, bin_name: &str) -> Option<PathBuf> {
    let path_os = path_env?;
    for dir in std::env::split_paths(path_os) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let cand = dir.join(bin_name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{bin_name}.{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn scan_acp_adapters(
    env: &ScannerEnv,
    creds: &[ScannedCredential],
) -> Vec<AcpAdapterStatus> {
    let has_npx = find_binary_in_path(env.path.as_ref(), "npx").is_some();
    let has_claude_oauth = creds.iter().any(|c| {
        c.source == CredSourceKind::Claude && c.auth_kind == AuthKind::OAuthSubscription
    });
    let has_codex_oauth = creds.iter().any(|c| {
        c.source == CredSourceKind::Codex && c.auth_kind == AuthKind::OAuthSubscription
    });
    let has_pi_cred = creds.iter().any(|c| c.source == CredSourceKind::Pi);
    let has_gemini_cred = creds.iter().any(|c| c.source == CredSourceKind::Gemini);
    let has_opencode_cred = creds.iter().any(|c| c.source == CredSourceKind::OpenCode);
    let has_zcode_cred = creds.iter().any(|c| c.source == CredSourceKind::ZCode);

    let specs: &[(&str, &str, &str, bool, bool)] = &[
        ("claude-agent-acp", "Claude Code ACP", "anthropic", true, has_claude_oauth),
        ("codex-acp", "Codex CLI ACP", "openai", true, has_codex_oauth),
        ("pi-acp", "Pi Agent ACP", "openrouter", false, has_pi_cred),
        ("zcode-acp-server", "ZCode ACP", "zhipu", false, has_zcode_cred),
        ("codebuddy", "CodeBuddy ACP", "codebuddy", false, false),
        ("gemini-cli", "Gemini CLI", "gemini", false, has_gemini_cred),
        ("opencode", "OpenCode CLI", "opencode", false, has_opencode_cred),
        ("agy", "Antigravity ACP", "antigravity", false, false),
    ];

    specs
        .iter()
        .map(|&(bin, name, prov, npx_pkg, sub)| {
            let found_path = find_binary_in_path(env.path.as_ref(), bin);
            AcpAdapterStatus {
                binary: bin,
                agent_name: name,
                provider_hint: prov,
                via_npx: found_path.is_none() && npx_pkg && has_npx,
                found_path,
                subscription_detected: sub,
            }
        })
        .collect()
}

fn scan_aider(env: &ScannerEnv, report: &mut ScanReport) {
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
    let aider_models: Vec<String> = model_hint.iter().cloned().collect();

    if let Some(secret) = get_str("openai-api-key") {
        out.push(ScannedCredential {
            provider: "openai".to_owned(),
            source: CredSourceKind::Aider,
            auth_kind: AuthKind::ApiKey,
            secret: Some(secret),
            base_url: base_url.clone(),
            adapter_kind: None,
            model_hint: model_hint.clone(),
            models: aider_models.clone(),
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
            adapter_kind: None,
            model_hint: model_hint.clone(),
            models: aider_models.clone(),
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
                && !super::scanner_zcode::is_forbidden_antigravity_provider(prov)
                && let Some(secret) = clean_secret(Some(key))
            {
                out.push(ScannedCredential {
                    provider: canonical_provider_name(prov),
                    source: CredSourceKind::Aider,
                    auth_kind: AuthKind::ApiKey,
                    secret: Some(secret),
                    base_url: None,
                    adapter_kind: None,
                    model_hint: model_hint.clone(),
                    models: aider_models.clone(),
                    source_path: Some(path.to_path_buf()),
                    env_var: None,
                    subscription_label: None,
                });
            }
        }
    }
}

pub(crate) fn parse_pi_models_store_file(
    path: &Path,
    out: &mut Vec<ScannedCredential>,
    warnings: &mut Vec<String>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        warnings.push(format!("Pi models-store.json unreadable/malformed: {}", path.display()));
        return;
    };
    let Some(root) = val.as_object() else { return };
    for (prov, pval) in root {
        let Some(pobj) = pval.as_object() else { continue };
        let prov_id = canonical_provider_name(prov);
        if super::scanner_zcode::is_forbidden_antigravity_provider(prov)
            || super::scanner_zcode::is_forbidden_antigravity_provider(&prov_id)
        {
            continue;
        }
        let Some(arr) = pobj.get("models").and_then(Value::as_array) else {
            continue;
        };
        let mut models = Vec::new();
        let mut first_base_url: Option<String> = None;
        let mut first_adapter: Option<String> = None;
        let is_builtin = is_known_genai_adapter(&prov_id);
        for m in arr {
            let Some(mobj) = m.as_object() else { continue };
            let Some(mid) = json_str(mobj, &["id", "name"]) else {
                continue;
            };
            if mid.starts_with('~') {
                continue;
            }
            if !is_builtin {
                if first_base_url.is_none() {
                    first_base_url = clean_secret(json_str(mobj, &["baseUrl", "base_url"]));
                }
                if first_adapter.is_none() {
                    first_adapter = json_str(mobj, &["api", "adapter_kind", "adapterKind"])
                        .and_then(map_pi_api_to_adapter_kind);
                }
            }
            if models.len() < 64 && !models.iter().any(|e| e == mid) {
                models.push(mid.to_owned());
            }
        }
        if first_adapter.is_none() && first_base_url.is_some() && !is_builtin {
            first_adapter = Some("openai".to_owned());
        }
        if !models.is_empty() || first_base_url.is_some() {
            out.push(ScannedCredential {
                provider: prov_id,
                source: CredSourceKind::Pi,
                auth_kind: AuthKind::ApiKey,
                secret: None,
                base_url: first_base_url,
                adapter_kind: first_adapter,
                model_hint: models.first().cloned(),
                models,
                source_path: Some(path.to_path_buf()),
                env_var: None,
                subscription_label: None,
            });
        }
    }
}

pub(super) fn parse_pi_settings_default(dir: &Path) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(dir.join("settings.json")).ok()?;
    let val = serde_json::from_str::<Value>(&raw).ok()?;
    let obj = val.as_object()?;
    let prov = json_str(obj, &["defaultProvider", "default_provider"])
        .map(canonical_provider_name)?;
    let model = json_str(obj, &["defaultModel", "default_model"])?.to_owned();
    Some((prov, model))
}
