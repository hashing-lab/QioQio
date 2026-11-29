use super::*;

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
