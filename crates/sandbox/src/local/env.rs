use super::*;

pub(crate) fn allowlist_from_metadata(metadata: &BTreeMap<String, Value>) -> Vec<String> {
    metadata
        .get(META_ENV_ALLOWLIST_KEY)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn validate_env_pair(key: &str, value: &str) -> CoreResult<()> {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return Err(CoreError::SafetyViolation(format!(
            "invalid environment variable key '{key}'"
        )));
    }
    if value.contains('\0') {
        return Err(CoreError::SafetyViolation(format!(
            "environment variable '{key}' contains NUL byte"
        )));
    }
    Ok(())
}

pub(crate) fn build_sanitized_env(
    baseline_allowlist: &[String],
    spec_allowlist: &[String],
    spec_env: &BTreeMap<String, String>,
    req_env: &BTreeMap<String, String>,
) -> CoreResult<BTreeMap<String, String>> {
    let mut env_map = BTreeMap::new();
    let allowed: BTreeSet<&str> = baseline_allowlist
        .iter()
        .chain(spec_allowlist.iter())
        .map(String::as_str)
        .collect();

    for key in allowed {
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            continue;
        }
        if let Some(val) = std::env::var_os(key) {
            let val_str = val.to_string_lossy().into_owned();
            if !val_str.contains('\0') {
                env_map.insert(key.to_owned(), val_str);
            }
        }
    }

    for (k, v) in spec_env {
        validate_env_pair(k, v)?;
        env_map.insert(k.clone(), v.clone());
    }

    for (k, v) in req_env {
        validate_env_pair(k, v)?;
        env_map.insert(k.clone(), v.clone());
    }

    Ok(env_map)
}
