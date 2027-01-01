use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use qioqio_profiles::QioqioHome;

use super::scanner::{
    ScannerEnv, parse_aider_conf_file, parse_claude_creds_file, parse_claude_settings_file,
    parse_codex_auth_file, parse_gemini_env_file, parse_gemini_yaml_file, parse_opencode_auth_file,
    parse_pi_auth_file, parse_pi_models_file, parse_pi_models_store_file, scan_host_credentials,
};
use super::{
    CredentialsFile, DEFAULT_OLLAMA_BASE_URL, ResolvedAuth, ScannedCredential, StoredProviderEntry,
    canonical_provider_name, is_known_genai_adapter,
};

#[derive(Clone)]
pub struct ResolvedSecret {
    pub api_key: String,
    pub base_url: Option<String>,
    pub adapter_kind: Option<String>,
}

/// Ensures `$QIOQIO_HOME` exists (mode `0700` on Unix) and loads `credentials.toml` if present.
pub fn load_credentials(home: &Path) -> Result<CredentialsFile> {
    let path = QioqioHome::credentials_path(home);
    if !path.is_file() {
        return Ok(CredentialsFile::default());
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("failed to read credentials store '{}'", path.display()))?;
    let parsed: CredentialsFile = toml::from_str(&raw)
        .with_context(|| format!("failed to parse credentials store '{}'", path.display()))?;
    Ok(parsed)
}

/// Persists `credentials.toml` atomically-in-place and enforces Unix `0600` (`0700` parent dir).
pub fn save_credentials(home: &Path, creds: &CredentialsFile) -> Result<PathBuf> {
    fs::create_dir_all(home)
        .with_context(|| format!("failed to create QIOQIO_HOME '{}'", home.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(home, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to chmod 0700 '{}'", home.display()))?;
    }

    let path = QioqioHome::credentials_path(home);
    let serialized = toml::to_string_pretty(creds)
        .map_err(|e| anyhow!("failed to serialize credentials.toml: {e}"))?;

    let tmp_path = path.with_extension(format!(
        "toml.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> Result<()> {
        let mut file = opts
            .open(&tmp_path)
            .with_context(|| format!("failed to open '{}' for writing", tmp_path.display()))?;
        file.write_all(serialized.as_bytes())
            .with_context(|| format!("failed to write '{}'", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync '{}'", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to enforce 0600 on '{}'", tmp_path.display()))?;
        }
        fs::rename(&tmp_path, &path).with_context(|| {
            format!(
                "failed to atomically replace '{}' with '{}'",
                path.display(),
                tmp_path.display()
            )
        })?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res?;
    Ok(path)
}

pub fn upsert_provider_entry(
    home: &Path,
    provider: &str,
    entry: StoredProviderEntry,
) -> Result<PathBuf> {
    let key = canonical_provider_name(provider);
    if key.is_empty() {
        bail!("provider name must not be empty");
    }
    if super::scanner_zcode::is_forbidden_antigravity_provider(&key)
        || entry
            .base_url
            .as_deref()
            .is_some_and(super::scanner_zcode::is_forbidden_antigravity_provider)
    {
        bail!("antigravity reverse-proxy / token import is forbidden (use official `agy acp` only)");
    }
    let mut creds = load_credentials(home).unwrap_or_default();
    creds.providers.insert(key, entry);
    save_credentials(home, &creds)
}

pub fn remove_provider_entry(home: &Path, provider: &str) -> Result<bool> {
    let key = canonical_provider_name(provider);
    let path = QioqioHome::credentials_path(home);
    if !path.is_file() {
        return Ok(false);
    }
    let mut creds = load_credentials(home)?;
    let removed = creds.providers.remove(&key).is_some();
    if removed {
        save_credentials(home, &creds)?;
    }
    Ok(removed)
}

/// Resolves an `external_ref` (`"<agent>:<path>"` or `"<agent>"`) strictly fail-closed.
pub fn resolve_external_ref(
    ref_str: &str,
    provider: &str,
    env: &ScannerEnv,
) -> Result<ResolvedSecret> {
    let trimmed = ref_str.trim();
    if trimmed.is_empty() {
        bail!("empty external_ref for provider '{provider}'");
    }
    let (agent, explicit_path) = match trimmed.split_once(':') {
        Some((a, p)) => (a.trim().to_ascii_lowercase(), Some(PathBuf::from(p.trim()))),
        None => (trimmed.to_ascii_lowercase(), None),
    };
    let canon_prov = canonical_provider_name(provider);

    if let Some(target_path) = explicit_path {
        if !target_path.is_file() {
            bail!(
                "fail-closed: external_ref target '{}' for provider '{}' does not exist",
                target_path.display(),
                provider
            );
        }
        let mut parsed: Vec<ScannedCredential> = Vec::new();
        let mut warnings = Vec::new();
        match agent.as_str() {
            "pi" => {
                let fname = target_path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if fname.contains("models-store") {
                    parse_pi_models_store_file(&target_path, &mut parsed, &mut warnings);
                } else if fname.contains("models") {
                    parse_pi_models_file(&target_path, env, &mut parsed, &mut warnings);
                } else {
                    parse_pi_auth_file(&target_path, &mut parsed, &mut warnings);
                }
                if let Some(dir) = target_path.parent() {
                    let models_sib = dir.join("models.json");
                    if models_sib.is_file() && models_sib != target_path {
                        parse_pi_models_file(&models_sib, env, &mut parsed, &mut warnings);
                    }
                    let store_sib = dir.join("models-store.json");
                    if store_sib.is_file() && store_sib != target_path {
                        parse_pi_models_store_file(&store_sib, &mut parsed, &mut warnings);
                    }
                    for fname in ["auth.json", "auth-profiles.json"] {
                        let sib = dir.join(fname);
                        if sib.is_file() && sib != target_path {
                            parse_pi_auth_file(&sib, &mut parsed, &mut warnings);
                        }
                    }
                }
            }
            "opencode" => parse_opencode_auth_file(&target_path, &mut parsed, &mut warnings),
            "codex" => parse_codex_auth_file(&target_path, &mut parsed, &mut warnings),
            "claude" => {
                if target_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("settings"))
                {
                    parse_claude_settings_file(&target_path, &mut parsed, &mut warnings);
                } else {
                    parse_claude_creds_file(&target_path, &mut parsed, &mut warnings);
                }
            }
            "gemini" => {
                if target_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "yaml" || e == "yml")
                {
                    parse_gemini_yaml_file(&target_path, &mut parsed, &mut warnings);
                } else {
                    parse_gemini_env_file(&target_path, &mut parsed);
                }
            }
            "aider" => parse_aider_conf_file(&target_path, &mut parsed, &mut warnings),
            "zcode" => {
                if target_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("provider_config.json"))
                {
                    super::scanner::parse_zcode_provider_config_file(
                        &target_path,
                        &mut parsed,
                        &mut warnings,
                    );
                } else {
                    super::scanner::parse_zcode_config_file(
                        &target_path,
                        &mut parsed,
                        &mut warnings,
                    );
                }
            }
            other => bail!("unsupported external_ref source '{other}'"),
        }
        let matched = parsed
            .iter()
            .find(|c| c.provider == canon_prov && c.secret.is_some());
        let base_hint = parsed
            .iter()
            .find(|h| h.provider == canon_prov && h.base_url.is_some())
            .and_then(|h| h.base_url.clone());
        let adapter_hint = parsed
            .iter()
            .find(|h| h.provider == canon_prov && h.adapter_kind.is_some())
            .and_then(|h| h.adapter_kind.clone());
        if let Some(cred) = matched
            && let Some(sec) = &cred.secret
        {
            return Ok(ResolvedSecret {
                api_key: sec.clone(),
                base_url: cred.base_url.clone().or(base_hint),
                adapter_kind: cred.adapter_kind.clone().or(adapter_hint),
            });
        }
        bail!(
            "fail-closed: no usable secret found in external_ref '{}' for provider '{}'",
            target_path.display(),
            provider
        );
    }

    let report = scan_host_credentials(env);
    let matched = report.credentials.into_iter().find(|c| {
        c.source.agent_prefix() == agent && c.provider == canon_prov && c.secret.is_some()
    });
    if let Some(cred) = matched
        && let Some(sec) = cred.secret
    {
        return Ok(ResolvedSecret {
            api_key: sec,
            base_url: cred.base_url,
            adapter_kind: cred.adapter_kind,
        });
    }
    bail!(
        "fail-closed: external_ref '{ref_str}' did not resolve to any live secret for '{provider}'"
    )
}

/// Resolves authentication for `provider` across env vars, `$QIOQIO_HOME/credentials.toml`,
/// `external_ref` (fail-closed if dangling), `ollama`, and scanned host credentials.
///
/// Gateway-first read-through: when the Gateway authoritative storage
/// (`providers.json` + OS keychain, see [`super::gateway`]) has an enabled
/// provider with a readable key, it wins over the legacy chain (D12: single
/// read authority, no dual-write divergence). Any Gateway miss (missing file,
/// unknown provider, unreadable keychain) transparently falls back to the
/// legacy resolution below.
pub fn resolve_provider_auth(
    home: Option<&Path>,
    provider: &str,
    env: &ScannerEnv,
) -> Result<Option<ResolvedAuth>> {
    let gateway = super::gateway::GatewayAuthority::open();
    resolve_provider_auth_with_gateway(home, provider, env, gateway.as_ref())
}

/// Explicit-injection variant of [`resolve_provider_auth`] for callers (and
/// tests) that manage the [`super::gateway::GatewayAuthority`] lifecycle
/// themselves. `gateway: None` reproduces the pure legacy resolution chain.
pub fn resolve_provider_auth_with_gateway(
    home: Option<&Path>,
    provider: &str,
    env: &ScannerEnv,
    gateway: Option<&super::gateway::GatewayAuthority>,
) -> Result<Option<ResolvedAuth>> {
    if let Some(authority) = gateway
        && let Some(resolved) = authority.resolve_auth(provider)
    {
        return Ok(Some(resolved));
    }

    let canon = canonical_provider_name(provider);

    if let Some(h) = home
        && let Ok(creds) = load_credentials(h)
        && let Some(entry) = creds.providers.get(&canon)
    {
        if let Some(ext_ref) = &entry.external_ref {
            let resolved = resolve_external_ref(ext_ref, &canon, env)?;
            return Ok(Some(ResolvedAuth {
                provider: canon,
                api_key: Some(resolved.api_key),
                base_url: entry.base_url.clone().or(resolved.base_url),
                adapter_kind: entry.adapter_kind.clone().or(resolved.adapter_kind),
                source_label: format!("external_ref ({ext_ref})"),
            }));
        }
        if let Some(key) = entry
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut base_url = entry.base_url.clone();
            let mut adapter_kind = entry.adapter_kind.clone();
            if !is_known_genai_adapter(&canon) && (base_url.is_none() || adapter_kind.is_none()) {
                let scan = scan_host_credentials(env);
                if let Some(matched) = scan.credentials.into_iter().find(|c| c.provider == canon) {
                    if base_url.is_none() {
                        base_url = matched.base_url;
                    }
                    if adapter_kind.is_none() {
                        adapter_kind = matched.adapter_kind;
                    }
                }
                if base_url.is_none() {
                    base_url = super::model_discovery::default_base_url_for_provider(&canon)
                        .map(str::to_owned);
                }
                if adapter_kind.is_none() && base_url.is_some() {
                    adapter_kind = Some("openai".to_owned());
                }
            }
            return Ok(Some(ResolvedAuth {
                provider: canon,
                api_key: Some(key.to_owned()),
                base_url,
                adapter_kind,
                source_label: entry
                    .source
                    .clone()
                    .unwrap_or_else(|| "credentials.toml".to_owned()),
            }));
        }
    }

    let report = scan_host_credentials(env);
    if let Some(env_cred) = report
        .credentials
        .iter()
        .find(|c| c.source == super::CredSourceKind::Env && c.provider == canon && c.secret.is_some())
    {
        return Ok(Some(ResolvedAuth {
            provider: canon,
            api_key: env_cred.secret.clone(),
            base_url: env_cred.base_url.clone(),
            adapter_kind: None,
            source_label: env_cred
                .env_var
                .clone()
                .unwrap_or_else(|| "env".to_owned()),
        }));
    }

    if canon == "ollama" {
        let base_url = env
            .get_var("OLLAMA_HOST")
            .map(str::to_owned)
            .unwrap_or_else(|| DEFAULT_OLLAMA_BASE_URL.to_owned());
        return Ok(Some(ResolvedAuth {
            provider: canon,
            api_key: Some("ollama".to_owned()),
            base_url: Some(base_url),
            adapter_kind: Some("ollama".to_owned()),
            source_label: "ollama (local)".to_owned(),
        }));
    }

    if let Some(scanned) = report
        .credentials
        .into_iter()
        .find(|c| c.provider == canon && c.secret.is_some())
    {
        let label = scanned.source.display_label().to_owned();
        return Ok(Some(ResolvedAuth {
            provider: canon,
            api_key: scanned.secret,
            base_url: scanned.base_url,
            adapter_kind: scanned.adapter_kind,
            source_label: label,
        }));
    }

    Ok(None)
}

/// Collects all active raw secret literals from `credentials.toml` (including resolved
/// `external_ref` targets), the Gateway keychain (read-through), and host agent scan
/// results for immediate `Redactor` registration.
pub fn collect_active_secret_literals(home: Option<&Path>, env: &ScannerEnv) -> Vec<String> {
    let gateway = super::gateway::GatewayAuthority::open();
    collect_active_secret_literals_with_gateway(home, env, gateway.as_ref())
}

/// Explicit-injection variant of [`collect_active_secret_literals`].
pub fn collect_active_secret_literals_with_gateway(
    home: Option<&Path>,
    env: &ScannerEnv,
    gateway: Option<&super::gateway::GatewayAuthority>,
) -> Vec<String> {
    let mut secrets = super::scanner::scan_all_secret_literals(env);
    if let Some(authority) = gateway {
        for provider in authority.list_providers() {
            if let Some(key) = authority.load_provider_key(&provider.id) {
                secrets.push(key);
            }
        }
    }
    if let Some(h) = home
        && let Ok(creds) = load_credentials(h)
    {
        for (prov, entry) in creds.providers {
            if let Some(k) = entry
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                secrets.push(k.to_owned());
            }
            if let Some(ext) = entry.external_ref
                && let Ok(resolved) = resolve_external_ref(&ext, &prov, env)
            {
                secrets.push(resolved.api_key);
            }
        }
    }
    secrets.sort();
    secrets.dedup();
    secrets
}

/// Reads `path` (or creates a new TOML table), invokes `mutator`, and writes valid TOML back
/// without clobbering unrelated sections.
pub fn update_toml_file(path: &Path, mutator: impl FnOnce(&mut toml::Table)) -> Result<PathBuf> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory '{}'", parent.display()))?;
    }
    let mut table = if path.is_file() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read '{}'", path.display()))?;
        toml::from_str::<toml::Table>(&raw)
            .with_context(|| format!("existing '{}' contains invalid TOML", path.display()))?
    } else {
        toml::Table::new()
    };
    mutator(&mut table);
    let serialized = toml::to_string_pretty(&table)
        .map_err(|e| anyhow!("failed to serialize '{}': {e}", path.display()))?;
    fs::write(path, serialized)
        .with_context(|| format!("failed to write '{}'", path.display()))?;
    Ok(path.to_path_buf())
}

/// Reads `$QIOQIO_HOME/config.toml` (or creates a new TOML table), invokes `mutator`, and writes
/// valid TOML back without clobbering unrelated sections.
pub fn update_user_config(home: &Path, mutator: impl FnOnce(&mut toml::Table)) -> Result<PathBuf> {
    fs::create_dir_all(home)
        .with_context(|| format!("failed to create QIOQIO_HOME '{}'", home.display()))?;
    update_toml_file(&QioqioHome::config_path(home), mutator)
}

/// Helper to insert or update a key inside a named sub-table (`[ui]`, `[model]`, `[auth]`, etc.).
pub fn set_toml_subtable_value(
    root: &mut toml::Table,
    section: &str,
    key: &str,
    value: toml::Value,
) {
    let entry = root
        .entry(section.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if !entry.is_table() {
        *entry = toml::Value::Table(toml::Table::new());
    }
    if let Some(sub) = entry.as_table_mut() {
        sub.insert(key.to_owned(), value);
    }
}
