use std::collections::BTreeSet;
use std::path::Path;

use regex::Regex;
use serde_json::Value;
use tokio::sync::RwLock;

pub fn is_sensitive_env_key(key: &str) -> bool {
    let u = key.to_ascii_uppercase();
    ["KEY", "SECRET", "TOKEN", "PASSWORD", "CREDENTIAL", "AUTH"].iter().any(|s| u.ends_with(s))
        || ["AWS_", "GCP_", "AZURE_", "ANTHROPIC_", "OPENAI_", "GEMINI_", "DEEPSEEK_", "GITHUB_"].iter().any(|p| u.starts_with(p))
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
    literals: RwLock<BTreeSet<String>>,
}

impl Redactor {
    pub fn new(extra_literals: &[String]) -> Self {
        let secret_regexes = [
            r"sk-[A-Za-z0-9_-]{16,}", r"sk-ant-[A-Za-z0-9_-]{16,}", r"ghp_[A-Za-z0-9]{20,}",
            r"AKIA[0-9A-Z]{16}", r"AIza[0-9A-Za-z_-]{30,}",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            r"(?i)(?:Authorization:\s*Bearer\s+|api_key=|password=|secret=)\S+",
        ].into_iter().filter_map(|p| Regex::new(p).ok()).collect();
        Self { secret_regexes, literals: RwLock::new(extra_literals.iter().filter(|s| s.len() >= 8).cloned().collect()) }
    }

    pub async fn add_literals(&self, vals: impl IntoIterator<Item = String>) {
        let mut guard = self.literals.write().await;
        for v in vals { if v.len() >= 8 { guard.insert(v); } }
    }

    pub async fn redact_str(&self, raw: &str) -> String {
        let mut out = raw.to_owned();
        let guard = self.literals.read().await;
        for lit in guard.iter() { if lit.len() >= 8 && out.contains(lit.as_str()) { out = out.replace(lit.as_str(), "[REDACTED]"); } }
        drop(guard);
        for re in &self.secret_regexes { out = re.replace_all(&out, "[REDACTED]").into_owned(); }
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
