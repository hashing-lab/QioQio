use std::path::Path;
use std::sync::{Arc, RwLock};

pub use qioqio_plugins::m10_safety_guard::is_valid_explicit_secret;
use qioqio_profiles::ProfileConfig;
use regex::Regex;
use serde_json::Value;

/// Shared, thread-safe secret redactor matching `.env`/scanned/entered secret literals and common credential patterns.
#[derive(Clone)]
pub struct SecretRedactor {
    enabled: bool,
    secret_regexes: Vec<Regex>,
    secret_literals: Arc<RwLock<Vec<String>>>,
}

impl SecretRedactor {
    pub fn from_profile(profile: &ProfileConfig, secret_literals: Vec<String>) -> Self {
        let m10_enabled = profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m10_safety_guard");
        let enabled =
            m10_enabled && profile.plugins.config.m10_safety_guard.redact_secrets_in_output;
        let secret_regexes = [
            r"sk-[A-Za-z0-9_-]{16,}",
            r"sk-ant-[A-Za-z0-9_-]{16,}",
            r"ghp_[A-Za-z0-9]{20,}",
            r"AKIA[0-9A-Z]{16}",
            r"AIza[0-9A-Za-z_-]{30,}",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            r"(?i)(?:Authorization:\s*Bearer\s+|api_key=|password=|secret=)\S+",
        ]
        .into_iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect();
        let redactor = Self {
            enabled,
            secret_regexes,
            secret_literals: Arc::new(RwLock::new(Vec::new())),
        };
        redactor.add_literals(secret_literals);
        redactor
    }

    pub fn add_literals(&self, vals: impl IntoIterator<Item = String>) {
        let Ok(mut guard) = self.secret_literals.write() else {
            return;
        };
        let mut changed = false;
        for raw in vals {
            let trimmed = raw.trim();
            if trimmed.len() >= 8 && !guard.iter().any(|existing| existing == trimmed) {
                guard.push(trimmed.to_owned());
                changed = true;
            }
        }
        if changed {
            guard.sort_by_key(|s| std::cmp::Reverse(s.len()));
            guard.dedup();
        }
    }

    pub fn register_explicit_secret(&self, secret: impl Into<String>) {
        self.register_explicit_secrets(std::iter::once(secret.into()));
    }

    pub fn register_explicit_secrets(&self, vals: impl IntoIterator<Item = String>) {
        let Ok(mut guard) = self.secret_literals.write() else {
            return;
        };
        let mut changed = false;
        for raw in vals {
            let trimmed = raw.trim();
            if is_valid_explicit_secret(trimmed)
                && !guard.iter().any(|existing| existing == trimmed)
            {
                guard.push(trimmed.to_owned());
                changed = true;
            }
        }
        if changed {
            guard.sort_by_key(|s| std::cmp::Reverse(s.len()));
            guard.dedup();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn snapshot_literals(&self) -> Vec<String> {
        self.secret_literals
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn redact_str(&self, raw: &str) -> String {
        if !self.enabled {
            return raw.to_owned();
        }
        let mut out = raw.to_owned();
        if let Ok(guard) = self.secret_literals.read() {
            for lit in guard.iter() {
                if !lit.is_empty() && out.contains(lit.as_str()) {
                    out = out.replace(lit.as_str(), "[REDACTED]");
                }
            }
        }
        for re in &self.secret_regexes {
            out = re.replace_all(&out, "[REDACTED]").into_owned();
        }
        out
    }

    pub fn redact_value(&self, val: Value) -> Value {
        if !self.enabled {
            return val;
        }
        match val {
            Value::String(s) => Value::String(self.redact_str(&s)),
            Value::Array(arr) => {
                Value::Array(arr.into_iter().map(|v| self.redact_value(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, self.redact_value(v)))
                    .collect(),
            ),
            other => other,
        }
    }
}

/// Reads `.env` / `.env.*` files directly under `workspace_root` to extract configured secret
/// literals (`len >= 8`) so M10 SafetyGuard & EventEnrichingSession can redact credential leakage
/// in tool outputs and persisted event logs.
pub fn collect_workspace_env_secrets(workspace_root: &Path) -> Vec<String> {
    let mut secrets = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspace_root) else {
        return secrets;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str != ".env" && !name_str.starts_with(".env.") {
            continue;
        }
        if name_str == ".env.example" || name_str == ".env.template" {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let stripped = line.strip_prefix("export ").unwrap_or(line).trim();
            let Some((_, raw_val)) = stripped.split_once('=') else {
                continue;
            };
            let mut val = raw_val.trim();
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = &val[1..val.len() - 1];
            }
            let lower = val.to_ascii_lowercase();
            if val.len() >= 8
                && !matches!(
                    lower.as_str(),
                    "true" | "false" | "localhost" | "127.0.0.1" | "development" | "production"
                )
            {
                secrets.push(val.to_owned());
            }
        }
    }
    secrets.sort();
    secrets.dedup();
    secrets
}
