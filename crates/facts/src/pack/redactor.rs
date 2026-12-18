//! Export redaction pipeline: scrubs secrets and local machine paths before sharing.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Audit summary written into `manifest.json` so users can verify redactions before uploading.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionReport {
    pub secrets_redacted: usize,
    pub local_paths_redacted: usize,
    pub fields_touched: usize,
}

impl RedactionReport {
    pub fn merge(&mut self, other: &Self) {
        self.secrets_redacted += other.secrets_redacted;
        self.local_paths_redacted += other.local_paths_redacted;
        self.fields_touched += other.fields_touched;
    }
}

/// Pluggable redactor trait (allows `M15` / CLI to inject `M10` `Redactor` seamlessly).
pub trait PackRedactor: Send + Sync {
    fn redact_text(&self, input: &str, report: &mut RedactionReport) -> String;
}

/// Built-in zero-dependency secret + local-path scrubber used by default on every export.
#[derive(Clone, Debug, Default)]
pub struct DefaultPackRedactor {
    pub scrub_local_paths: bool,
}

impl DefaultPackRedactor {
    pub fn strict() -> Self {
        Self {
            scrub_local_paths: true,
        }
    }
}

fn secret_patterns() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            // PEM / private key blocks
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            // Common API keys & tokens (OpenAI/Anthropic/GitHub/AWS/Slack/Bearer)
            r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}\b",
            r"\bgh[pousr]_[A-Za-z0-9]{20,}\b",
            r"\bAKIA[0-9A-Z]{16}\b",
            r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b",
            r"(?i)\b(bearer|authorization|api[_-]?key|secret[_-]?key|access[_-]?token)\s*[:=]\s*['\x22]?[A-Za-z0-9._/+=-]{12,}['\x22]?",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

fn local_path_patterns() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"/home/[A-Za-z0-9._-]+/",
            r"/Users/[A-Za-z0-9._-]+/",
            r"(?i)[A-Z]:\\Users\\[A-Za-z0-9._-]+\\",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

impl PackRedactor for DefaultPackRedactor {
    fn redact_text(&self, input: &str, report: &mut RedactionReport) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut out = input.to_owned();
        let mut touched = false;

        for re in secret_patterns() {
            let count = re.find_iter(&out).count();
            if count > 0 {
                out = re.replace_all(&out, "[REDACTED_SECRET]").into_owned();
                report.secrets_redacted += count;
                touched = true;
            }
        }

        if self.scrub_local_paths {
            for re in local_path_patterns() {
                let count = re.find_iter(&out).count();
                if count > 0 {
                    out = re.replace_all(&out, "<LOCAL_HOME>/").into_owned();
                    report.local_paths_redacted += count;
                    touched = true;
                }
            }
        }

        if touched {
            report.fields_touched += 1;
        }
        out
    }
}

/// Composes an external redactor (e.g. `M10 Redactor`) with [`DefaultPackRedactor`].
pub struct CompositeRedactor<F>
where
    F: Fn(&str) -> String + Send + Sync,
{
    pub base: DefaultPackRedactor,
    pub extra: F,
}

impl<F> PackRedactor for CompositeRedactor<F>
where
    F: Fn(&str) -> String + Send + Sync,
{
    fn redact_text(&self, input: &str, report: &mut RedactionReport) -> String {
        let first = (self.extra)(input);
        if first != input {
            report.secrets_redacted += 1;
            report.fields_touched += 1;
        }
        self.base.redact_text(&first, report)
    }
}
