use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Result, bail};
use qioqio_profiles::{ProfileConfig, QioqioHome};
use qioqio_sandbox::{LocalSandboxConfig, ensure_os_sandbox_supported};

use crate::auth::scanner::{ScannerEnv, find_binary_in_path, scan_host_credentials};
use crate::auth::store::{
    load_credentials, remove_provider_entry, resolve_external_ref, update_user_config,
    upsert_provider_entry, set_toml_subtable_value,
};
use crate::auth::{
    AuthKind, BUILTIN_PROVIDERS, DEFAULT_OLLAMA_BASE_URL, StoredProviderEntry,
    canonical_provider_name, mask_secret, validate_base_url,
};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::SessionMetrics;

#[derive(Clone, Debug)]
pub struct LoginExecution {
    pub message: String,
    pub added_secrets: Vec<String>,
    pub configured_provider: Option<String>,
    pub configured_base_url: Option<String>,
}

/// Formats `/status` output showing locale, 5-layer profile, active provider/model/effort, and masked credential sources.
pub fn format_status_text(
    locale: Locale,
    profile: &ProfileConfig,
    metrics: &SessionMetrics,
    qioqio_home: &Path,
    env: &ScannerEnv,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", tr(locale, TextKey::StatusHeader));
    let _ = writeln!(out, "  language:         {}", locale.code());
    let _ = writeln!(out, "  display_name:     {}", locale.display_name());
    let _ = writeln!(out, "  qioqio_home:      {}", qioqio_home.display());
    let _ = writeln!(out, "  scenario_profile: {}", profile.scenario.id);
    let _ = writeln!(out, "  topology:         {:?}", profile.scenario.topology);
    let _ = writeln!(out, "  sandbox:          {:?}", profile.sandbox.kind);
    let _ = writeln!(out, "  network_allowed:  {}", profile.sandbox.network_allowed);
    let _ = writeln!(out, "  provider:         {}", profile.model.provider);
    let _ = writeln!(out, "  default_model:    {}", profile.model.default_model);
    let _ = writeln!(
        out,
        "  active_model:     {}",
        if metrics.model.trim().is_empty() {
            &profile.model.default_model
        } else {
            &metrics.model
        }
    );
    let _ = writeln!(
        out,
        "  reasoning_effort: {:?}",
        profile
            .model
            .reasoning_effort
            .unwrap_or(qioqio_core::ReasoningEffort::Medium)
    );

    let creds = load_credentials(qioqio_home).unwrap_or_default();
    if let Some(entry) = creds.providers.get(&canonical_provider_name(&profile.model.provider))
        && let Some(burl) = &entry.base_url
    {
        let _ = writeln!(out, "  base_url:         {burl}");
    } else if profile.model.provider.eq_ignore_ascii_case("ollama") {
        let _ = writeln!(out, "  base_url:         {DEFAULT_OLLAMA_BASE_URL}");
    }

    let report = scan_host_credentials(env);
    let _ = writeln!(out, "  credentials:");
    if creds.providers.is_empty() && report.credentials.is_empty() {
        let _ = writeln!(out, "    (none)");
    } else {
        for (prov, entry) in &creds.providers {
            let src = entry.source.as_deref().unwrap_or("credentials.toml");
            let url_part = entry
                .base_url
                .as_deref()
                .map(|u| format!(" base_url={u}"))
                .unwrap_or_default();
            if let Some(ext) = &entry.external_ref {
                let status = match resolve_external_ref(ext, prov, env) {
                    Ok(res) => format!("{} [external_ref: {ext}]", mask_secret(&res.api_key)),
                    Err(_) => format!("[external_ref missing/invalid: {ext}]"),
                };
                let _ = writeln!(out, "    - {prov}: {status}{url_part}");
            } else if let Some(key) = &entry.api_key {
                let _ = writeln!(
                    out,
                    "    - {prov}: {} [{src}]{url_part}",
                    mask_secret(key)
                );
            }
        }
        for c in &report.credentials {
            let url_part = c
                .base_url
                .as_deref()
                .map(|u| format!(" base_url={u}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    - {}: {} [{}]{url_part}",
                c.provider,
                c.masked(),
                c.source.display_label()
            );
        }
    }

    out.trim_end().to_owned()
}

/// Formats `/provider` listing built-in & scanned providers, ready markers, masked keys, and sources.
pub fn format_provider_text(
    locale: Locale,
    profile: &ProfileConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", tr(locale, TextKey::ProviderHeader));
    let creds = load_credentials(qioqio_home).unwrap_or_default();
    let report = scan_host_credentials(env);

    let mut all_providers: BTreeSet<String> =
        BUILTIN_PROVIDERS.iter().map(|s| (*s).to_owned()).collect();
    for k in creds.providers.keys() {
        all_providers.insert(k.clone());
    }
    for c in &report.credentials {
        all_providers.insert(c.provider.clone());
    }

    let mut by_provider: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (prov, entry) in &creds.providers {
        let slot = by_provider.entry(prov.clone()).or_default();
        let url_part = entry
            .base_url
            .as_deref()
            .map(|u| format!(" base_url={u}"))
            .unwrap_or_default();
        if let Some(ext) = &entry.external_ref {
            match resolve_external_ref(ext, prov, env) {
                Ok(res) => slot.push(format!(
                    "{} [external_ref -> {}]{url_part}",
                    mask_secret(&res.api_key),
                    ext
                )),
                Err(_) => slot.push(format!("[external_ref broken: {ext}]{url_part}")),
            }
        } else if let Some(key) = entry.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            let src = entry.source.as_deref().unwrap_or("credentials.toml");
            slot.push(format!("{} [{src}]{url_part}", mask_secret(key)));
        } else if prov == "ollama" {
            slot.push(format!("local [{DEFAULT_OLLAMA_BASE_URL}]{url_part}"));
        }
    }

    for c in &report.credentials {
        let slot = by_provider.entry(c.provider.clone()).or_default();
        let url_part = c
            .base_url
            .as_deref()
            .map(|u| format!(" base_url={u}"))
            .unwrap_or_default();
        let mhint = c
            .model_hint
            .as_deref()
            .map(|m| format!(" model={m}"))
            .unwrap_or_default();
        slot.push(format!(
            "{} [{}]{url_part}{mhint}",
            c.masked(),
            c.source.display_label()
        ));
    }

    let active_prov = canonical_provider_name(&profile.model.provider);
    for prov in all_providers {
        let entries = by_provider.get(&prov);
        let has_ready_cred = entries.is_some_and(|list| {
            list.iter()
                .any(|item| !item.starts_with("[external_ref broken"))
        }) || (prov == "ollama" && active_prov == "ollama");

        let badge = if has_ready_cred {
            tr(locale, TextKey::ProviderReadyBadge)
        } else if report
            .credentials
            .iter()
            .any(|c| c.provider == prov && c.auth_kind == AuthKind::OAuthSubscription)
        {
            tr(locale, TextKey::ProviderOAuthBadge)
        } else {
            tr(locale, TextKey::ProviderMissingBadge)
        };
        let active_mark = if prov == active_prov { " *" } else { "" };
        if let Some(items) = entries {
            let _ = writeln!(out, "  {prov} {badge}{active_mark} -> {}", items.join(" | "));
        } else {
            let _ = writeln!(out, "  {prov} {badge}{active_mark}");
        }
    }

    if !report.warnings.is_empty() {
        let _ = writeln!(out, "  warnings: {}", report.warnings.len());
    }
    out.trim_end().to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeCategory {
    Core,
    SmartContractAudit,
    TerminalMux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolProbeSpec {
    pub bin: &'static str,
    pub aliases: &'static [&'static str],
    pub display_name: &'static str,
    pub category: ProbeCategory,
    pub version_args: &'static [&'static str],
    pub optional: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolProbeResult {
    pub found_bin: String,
    pub path: PathBuf,
    pub version: Option<String>,
}

pub trait ToolProbeRunner {
    fn probe(&self, spec: &ToolProbeSpec, env: &ScannerEnv) -> Option<ToolProbeResult>;
}

pub const EXTENDED_TOOL_PROBES: &[ToolProbeSpec] = &[
    ToolProbeSpec {
        bin: "heimdall",
        aliases: &["heimdall-rs"],
        display_name: "heimdall (heimdall-rs)",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "bifrost",
        aliases: &[],
        display_name: "bifrost",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "forge",
        aliases: &[],
        display_name: "forge",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "cast",
        aliases: &[],
        display_name: "cast",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "anvil",
        aliases: &[],
        display_name: "anvil",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "slither",
        aliases: &[],
        display_name: "slither",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "aderyn",
        aliases: &[],
        display_name: "aderyn",
        category: ProbeCategory::SmartContractAudit,
        version_args: &["--version"],
        optional: true,
    },
    ToolProbeSpec {
        bin: "tmux",
        aliases: &[],
        display_name: "tmux",
        category: ProbeCategory::TerminalMux,
        version_args: &["-V"],
        optional: true,
    },
];

#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultToolProbeRunner;

fn extract_first_non_empty_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(80).collect())
}

impl ToolProbeRunner for DefaultToolProbeRunner {
    fn probe(&self, spec: &ToolProbeSpec, env: &ScannerEnv) -> Option<ToolProbeResult> {
        for candidate in std::iter::once(spec.bin).chain(spec.aliases.iter().copied()) {
            if let Some(path) = find_binary_in_path(env.path.as_ref(), candidate) {
                let version = std::process::Command::new(&path)
                    .args(spec.version_args)
                    .stdin(Stdio::null())
                    .output()
                    .ok()
                    .and_then(|out| {
                        extract_first_non_empty_line(&out.stdout)
                            .or_else(|| extract_first_non_empty_line(&out.stderr))
                    });
                return Some(ToolProbeResult {
                    found_bin: candidate.to_owned(),
                    path,
                    version,
                });
            }
        }
        None
    }
}

/// Formats `/doctor` diagnostics for OS Sandbox, ScopedNetProxy, CLI tools, credentials store, and ACP adapters.
pub fn format_doctor_text(
    locale: Locale,
    profile: &ProfileConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
) -> String {
    format_doctor_text_with_probe(locale, profile, qioqio_home, env, &DefaultToolProbeRunner)
}

/// Formats `/doctor` diagnostics using a custom `ToolProbeRunner` for offline testing.
pub fn format_doctor_text_with_probe(
    locale: Locale,
    profile: &ProfileConfig,
    qioqio_home: &Path,
    env: &ScannerEnv,
    probe_runner: &dyn ToolProbeRunner,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", tr(locale, TextKey::DoctorHeader));

    let os_sb = match ensure_os_sandbox_supported(&LocalSandboxConfig::default()) {
        Ok(()) => "ok (OS sandbox supported)".to_owned(),
        Err(err) => format!("degraded ({err})"),
    };
    let _ = writeln!(out, "  Sandbox ({:?}): {os_sb}", profile.sandbox.kind);

    let net_mode = if profile.sandbox.network_allowed {
        format!(
            "ScopedNetProxy (allowlist_domains={}, offline=false)",
            profile.safety.allowed_domains.len()
        )
    } else {
        "ScopedNetProxy (offline / deny-by-default)".to_owned()
    };
    let _ = writeln!(out, "  ScopedNetProxy: {net_mode}");

    let _ = writeln!(out, "  Tools:");
    for (bin, label) in [
        ("rg", "ripgrep (rg)"),
        ("sg", "ast-grep (sg)"),
        ("git", "git"),
        ("docker", "docker"),
    ] {
        match find_binary_in_path(env.path.as_ref(), bin) {
            Some(p) => {
                let _ = writeln!(out, "    - {label}: found ({})", p.display());
            }
            None => {
                let _ = writeln!(out, "    - {label}: missing (not on PATH)");
            }
        }
    }

    let creds_path = QioqioHome::credentials_path(qioqio_home);
    if creds_path.is_file() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_str = std::fs::metadata(&creds_path)
                .map(|m| format!("{:04o}", m.permissions().mode() & 0o777))
                .unwrap_or_else(|_| "unknown".to_owned());
            let _ = writeln!(out, "  credentials.toml: present (mode {mode_str})");
        }
        #[cfg(not(unix))]
        {
            let _ = writeln!(out, "  credentials.toml: present");
        }
        if let Ok(creds) = load_credentials(qioqio_home) {
            for (prov, entry) in creds.providers {
                if let Some(ext) = entry.external_ref
                    && let Err(err) = resolve_external_ref(&ext, &prov, env)
                {
                    let _ = writeln!(out, "  [warn] {prov} external_ref fail-closed: {err}");
                }
            }
        }
    } else {
        let _ = writeln!(out, "  credentials.toml: not created yet");
    }

    let report = scan_host_credentials(env);
    let _ = writeln!(out, "  ACP Adapters:");
    for acp in &report.acp_adapters {
        let bin_status = match &acp.found_path {
            Some(p) => format!("available ({})", p.display()),
            None if acp.via_npx => "available via npx".to_owned(),
            None => "missing".to_owned(),
        };
        let sub_note = if acp.subscription_detected {
            " [subscription detected: ready to bind acp]"
        } else {
            ""
        };
        let _ = writeln!(out, "    - {}: {bin_status}{sub_note}", acp.binary);
    }

    let _ = writeln!(out, "{}", tr(locale, TextKey::DoctorAuditChainHeader));
    for spec in EXTENDED_TOOL_PROBES
        .iter()
        .filter(|s| s.category == ProbeCategory::SmartContractAudit)
    {
        match probe_runner.probe(spec, env) {
            Some(res) => {
                let ver_part = res
                    .version
                    .as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "    - {}: {}{ver_part} [{}: {}]",
                    spec.display_name,
                    tr(locale, TextKey::DoctorToolFoundLabel),
                    res.found_bin,
                    res.path.display()
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "    - {}: {}",
                    spec.display_name,
                    tr(locale, TextKey::DoctorToolOptionalMissing)
                );
            }
        }
    }

    let _ = writeln!(out, "{}", tr(locale, TextKey::DoctorTerminalMuxHeader));
    for spec in EXTENDED_TOOL_PROBES
        .iter()
        .filter(|s| s.category == ProbeCategory::TerminalMux)
    {
        match probe_runner.probe(spec, env) {
            Some(res) => {
                let ver_part = res
                    .version
                    .as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "    - {}: {}{ver_part} [{}]",
                    spec.display_name,
                    tr(locale, TextKey::DoctorToolFoundLabel),
                    res.path.display()
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "    - {}: {}",
                    spec.display_name,
                    tr(locale, TextKey::DoctorTmuxMissingFallback)
                );
            }
        }
    }

    out.trim_end().to_owned()
}

/// Executes `/login` arguments (`rescan`, `custom <base_url> <key>`, `ollama [base_url]`, `<provider> <key>`).
pub fn execute_login_args(
    args: &[String],
    qioqio_home: &Path,
    locale: Locale,
    env: &ScannerEnv,
) -> Result<LoginExecution> {
    if args.is_empty() {
        bail!("{}", tr(locale, TextKey::LoginUsage));
    }
    let first = canonical_provider_name(&args[0]);
    if first == "rescan" {
        let report = scan_host_credentials(env);
        let secrets: Vec<String> = report
            .credentials
            .iter()
            .filter_map(|c| c.secret.clone())
            .collect();
        return Ok(LoginExecution {
            message: format!(
                "{} ({} item(s))",
                tr(locale, TextKey::LoginRescanDone),
                report.credentials.len()
            ),
            added_secrets: secrets,
            configured_provider: None,
            configured_base_url: None,
        });
    }

    if first == "ollama" {
        let base_url = if let Some(raw_url) = args.get(1) {
            validate_base_url(raw_url)?
        } else {
            DEFAULT_OLLAMA_BASE_URL.to_owned()
        };
        upsert_provider_entry(
            qioqio_home,
            "ollama",
            StoredProviderEntry {
                api_key: Some("ollama".to_owned()),
                base_url: Some(base_url.clone()),
                adapter_kind: Some("ollama".to_owned()),
                source: Some("ollama".to_owned()),
                external_ref: None,
                model: None,
            },
        )?;
        let _ = update_user_config(qioqio_home, |tbl| {
            set_toml_subtable_value(
                tbl,
                "auth",
                "ollama_base_url",
                toml::Value::String(base_url.clone()),
            );
            set_toml_subtable_value(
                tbl,
                "model",
                "provider",
                toml::Value::String("ollama".to_owned()),
            );
        });
        return Ok(LoginExecution {
            message: format!("{} ollama ({base_url})", tr(locale, TextKey::LoginSavedFmt)),
            added_secrets: Vec::new(),
            configured_provider: Some("ollama".to_owned()),
            configured_base_url: Some(base_url),
        });
    }

    if first == "custom" {
        if args.len() < 3 {
            bail!("{}", tr(locale, TextKey::LoginUsage));
        }
        let base_url = validate_base_url(&args[1])
            .map_err(|_| anyhow_msg(tr(locale, TextKey::LoginInvalidUrl)))?;
        let key = args[2..].join(" ");
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            bail!("{}", tr(locale, TextKey::LoginEmptyKeyRejected));
        }
        let secret = trimmed_key.to_owned();
        upsert_provider_entry(
            qioqio_home,
            "custom",
            StoredProviderEntry {
                api_key: Some(secret.clone()),
                base_url: Some(base_url.clone()),
                adapter_kind: Some("openai".to_owned()),
                source: Some("manual".to_owned()),
                external_ref: None,
                model: None,
            },
        )?;
        return Ok(LoginExecution {
            message: format!(
                "{} custom [{}] ({base_url})",
                tr(locale, TextKey::LoginSavedFmt),
                mask_secret(&secret)
            ),
            added_secrets: vec![secret],
            configured_provider: Some("custom".to_owned()),
            configured_base_url: Some(base_url),
        });
    }

    if args.len() < 2 {
        bail!("{}", tr(locale, TextKey::LoginEmptyKeyRejected));
    }
    let key = args[1..].join(" ");
    let trimmed_key = key.trim();
    if trimmed_key.is_empty() {
        bail!("{}", tr(locale, TextKey::LoginEmptyKeyRejected));
    }
    let secret = trimmed_key.to_owned();
    upsert_provider_entry(
        qioqio_home,
        &first,
        StoredProviderEntry {
            api_key: Some(secret.clone()),
            base_url: None,
            adapter_kind: None,
            source: Some("manual".to_owned()),
            external_ref: None,
            model: None,
        },
    )?;
    Ok(LoginExecution {
        message: format!(
            "{} {first} [{}]",
            tr(locale, TextKey::LoginSavedFmt),
            mask_secret(&secret)
        ),
        added_secrets: vec![secret],
        configured_provider: Some(first),
        configured_base_url: None,
    })
}

fn anyhow_msg(s: &str) -> anyhow::Error {
    anyhow::anyhow!("{s}")
}

/// Executes `/logout <provider>` removing only that provider from `credentials.toml`.
pub fn execute_logout_arg(
    provider: Option<&str>,
    qioqio_home: &Path,
    locale: Locale,
) -> Result<String> {
    let Some(raw) = provider.map(str::trim).filter(|s| !s.is_empty()) else {
        bail!("{}", tr(locale, TextKey::LogoutUsage));
    };
    let canon = canonical_provider_name(raw);
    if remove_provider_entry(qioqio_home, &canon)? {
        Ok(format!("{} {canon}", tr(locale, TextKey::LogoutRemoved)))
    } else {
        Ok(format!("{} {canon}", tr(locale, TextKey::LogoutNotFound)))
    }
}
