use std::path::Path;

use regex::Regex;
use serde_json::Value;
use tokio::sync::RwLock;

/// Returns `true` when an explicitly supplied secret (`/seed`, `/login`, `credentials.toml`)
/// meets the minimum `>= 4` char length and is not a common boolean/null placeholder literal.
pub fn is_valid_explicit_secret(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() < 4 {
        return false;
    }
    !matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "none"
    )
}

pub fn is_sensitive_env_key(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    ["KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL", "CREDENTIALS", "CREDENTIALS_FILE", "AUTH"]
        .iter()
        .any(|s| u.ends_with(s))
        || u == "GOOGLE_APPLICATION_CREDENTIALS"
        || ["AWS_", "GCP_", "AZURE_", "ANTHROPIC_", "OPENAI_", "GEMINI_", "DEEPSEEK_", "GITHUB_"]
            .iter()
            .any(|p| u.starts_with(p))
}

pub fn collect_workspace_env_secrets(workspace_root: &Path) -> Vec<String> {
    let mut secrets = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspace_root) else { return secrets; };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if (name_str != ".env" && !name_str.starts_with(".env.")) || matches!(name_str.as_ref(), ".env.example" | ".env.template") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(entry.path()) else { continue; };
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') { continue; }
            let stripped = line.strip_prefix("export ").unwrap_or(line).trim();
            let Some((_, raw_val)) = stripped.split_once('=') else { continue; };
            let mut val = raw_val.trim();
            if val.len() >= 2 && ((val.starts_with('"') && val.ends_with('"')) || (val.starts_with('\'') && val.ends_with('\''))) {
                val = &val[1..val.len() - 1];
            }
            let lower = val.to_ascii_lowercase();
            if val.len() >= 8 && !matches!(lower.as_str(), "true" | "false" | "localhost" | "127.0.0.1" | "development" | "production") {
                secrets.push(val.to_owned());
            }
        }
    }
    secrets.sort();
    secrets.dedup();
    secrets
}

pub struct Redactor {
    secret_regexes: Vec<Regex>,
    literals: RwLock<Vec<String>>,
}

fn push_sorted_desc(guard: &mut Vec<String>, val: String) {
    if !guard.iter().any(|existing| existing == &val) {
        guard.push(val);
        guard.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    }
}

impl Redactor {
    pub fn new(extra_literals: &[String]) -> Self {
        let secret_regexes = [
            r"sk-[A-Za-z0-9_-]{16,}", r"sk-ant-[A-Za-z0-9_-]{16,}", r"ghp_[A-Za-z0-9]{20,}",
            r"AKIA[0-9A-Z]{16}", r"AIza[0-9A-Za-z_-]{30,}",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            r"(?i)(?:Authorization:\s*(?:Bearer|Basic|Token|Digest)\s+|api_key=|password=|secret=)\S+",
            r#"(?i)\b[a-z][a-z0-9+.-]*://[^/\s:@"']+:[^/\s@"']+@"#,
        ].into_iter().filter_map(|p| Regex::new(p).ok()).collect();
        let mut init = Vec::new();
        for s in extra_literals {
            let trimmed = s.trim();
            if trimmed.len() >= 8 {
                push_sorted_desc(&mut init, trimmed.to_owned());
            }
        }
        Self { secret_regexes, literals: RwLock::new(init) }
    }

    pub async fn add_literals(&self, vals: impl IntoIterator<Item = String>) {
        let mut guard = self.literals.write().await;
        for v in vals {
            let trimmed = v.trim();
            if trimmed.len() >= 8 {
                push_sorted_desc(&mut guard, trimmed.to_owned());
            }
        }
    }

    pub async fn register_explicit_secret(&self, secret: impl Into<String>) {
        self.register_explicit_secrets(std::iter::once(secret.into()))
            .await;
    }

    pub async fn register_explicit_secrets(&self, vals: impl IntoIterator<Item = String>) {
        let mut guard = self.literals.write().await;
        for v in vals {
            let trimmed = v.trim();
            if is_valid_explicit_secret(trimmed) {
                push_sorted_desc(&mut guard, trimmed.to_owned());
            }
        }
    }

    pub async fn redact_str(&self, raw: &str) -> String {
        let mut out = raw.to_owned();
        let guard = self.literals.read().await;
        for lit in guard.iter() { if !lit.is_empty() && out.contains(lit.as_str()) { out = out.replace(lit.as_str(), "[REDACTED]"); } }
        drop(guard);
        for re in &self.secret_regexes { out = re.replace_all(&out, "[REDACTED]").into_owned(); }
        out
    }

    /// Synchronous best-effort redaction (safe on any Tokio runtime flavor, including `current_thread`).
    pub fn redact_str_sync(&self, raw: &str) -> String {
        let mut out = raw.to_owned();
        if let Ok(guard) = self.literals.try_read() {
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

    pub async fn redact_value(&self, val: Value) -> Value {
        match val {
            Value::String(s) => Value::String(self.redact_str(&s).await),
            Value::Array(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr { out.push(Box::pin(self.redact_value(item)).await); }
                Value::Array(out)
            }
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map { out.insert(k, Box::pin(self.redact_value(v)).await); }
                Value::Object(out)
            }
            other => other,
        }
    }
}
