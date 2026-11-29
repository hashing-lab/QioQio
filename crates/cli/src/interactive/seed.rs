use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardStore,
    EventEnvelope, EventPayload, ExecutorKind,
};
use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::ActorState;
use crate::interactive::seed_parse::{parse_curl_seed, parse_har_seed};
use crate::interactive::slash::SlashOutcome;

/// Canonical blackboard key for imported authentication traffic seeds.
pub const AUTH_SEEDS_BLACKBOARD_KEY: &str = "core:auth_seeds";

/// Source format detected by `/seed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedSourceKind {
    HarFile,
    CurlCommand,
}

/// Sanitized API route sample captured from HAR entries or `curl` invocations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedRoute {
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_keys: Vec<String>,
}

/// Structured, 100%-masked authentication seed persisted in `core:auth_seeds`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSeedBundle {
    pub origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<String>,
    pub auth_headers: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub routes: Vec<CapturedRoute>,
    pub source_kind: SeedSourceKind,
    pub updated_at: u64,
}

/// Parsed `/seed` output containing masked bundle plus raw secret literals for `Redactor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSeed {
    pub bundle: AuthSeedBundle,
    pub raw_secrets: Vec<String>,
    pub total_secret_count: usize,
    pub short_secret_count: usize,
}

/// Result returned after registering secrets and writing `core:auth_seeds`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedApplyReport {
    pub key: String,
    pub version: u64,
    pub bundle: AuthSeedBundle,
    pub registered_secret_count: usize,
    pub masked_secret_count: usize,
    pub summary: String,
}

/// Masks a single sensitive token or cookie value without leaking `< 8` char secrets.
pub fn mask_seed_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let len = chars.len();
    if len == 0 {
        return String::new();
    }
    if len < 8 {
        return "****[REDACTED]".to_owned();
    }
    let head_len = if len <= 11 { 2 } else { 4 };
    let head: String = chars[..head_len].iter().collect();
    format!("{head}...[REDACTED]")
}

/// Defense-in-depth literal redactor covering secrets of any non-empty length.
pub fn redact_all_secrets(text: &str, raw_secrets: &[String]) -> String {
    let mut literals: Vec<&str> = raw_secrets
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    literals.sort_by_key(|s| std::cmp::Reverse(s.len()));
    literals.dedup();
    let mut out = text.to_owned();
    for lit in literals {
        if out.contains(lit) {
            out = out.replace(lit, "[REDACTED]");
        }
    }
    out
}

/// Returns `true` if `input` starts with a `curl` command token (case-insensitive).
pub fn is_curl_command(input: &str) -> bool {
    let trimmed = input.trim_start();
    matches!(
        trimmed.get(..4),
        Some(prefix)
            if prefix.eq_ignore_ascii_case("curl")
                && trimmed[4..].chars().next().is_none_or(char::is_whitespace)
    )
}

/// Parses either a HAR 1.2 file path or a raw `curl` command (single-line or multiline `\`).
pub fn parse_seed_input(input: &str, workdir: &Path, locale: Locale) -> Result<ParsedSeed, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(tr(locale, TextKey::SeedUsage).to_owned());
    }
    if is_curl_command(trimmed) {
        parse_curl_seed(trimmed, locale)
    } else {
        parse_har_seed(trimmed, workdir, locale)
    }
}

/// Convenience wrapper for `parse_seed_input` using the current directory and `Locale::EnUs`.
pub fn parse_seed_input_default(input: &str) -> Result<ParsedSeed, String> {
    let workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    parse_seed_input(input, &workdir, Locale::EnUs)
}

/// Registers extracted raw secrets first, then writes `core:auth_seeds` to `blackboard`.
pub async fn apply_auth_seed<F, Fut>(
    input: &str,
    workdir: &Path,
    locale: Locale,
    blackboard: &dyn BlackboardStore,
    register_secrets: F,
) -> Result<SeedApplyReport, String>
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: Future<Output = ()>,
{
    let parsed = parse_seed_input(input, workdir, locale)?;
    register_secrets(parsed.raw_secrets.clone()).await;

    let value = serde_json::to_value(&parsed.bundle)
        .map_err(|err| format!("failed to serialize AuthSeedBundle: {err}"))?;
    let entry = BlackboardEntry::new(
        AUTH_SEEDS_BLACKBOARD_KEY,
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        value,
        AgentId::from_string("user"),
    );
    let version = blackboard
        .write(entry)
        .await
        .map_err(|err| format!("failed to write {AUTH_SEEDS_BLACKBOARD_KEY}: {err}"))?;

    let registered_secret_count = parsed
        .raw_secrets
        .iter()
        .filter(|s| crate::policy::is_valid_explicit_secret(s))
        .count();
    let masked_secret_count = parsed.total_secret_count;
    let summary = format_seed_summary(
        &parsed.bundle,
        &parsed.raw_secrets,
        version,
        registered_secret_count,
        masked_secret_count,
        locale,
    );

    Ok(SeedApplyReport {
        key: AUTH_SEEDS_BLACKBOARD_KEY.to_owned(),
        version,
        bundle: parsed.bundle,
        registered_secret_count,
        masked_secret_count,
        summary,
    })
}

/// Synchronous-callback convenience wrapper around `apply_auth_seed` for tests and bridges.
pub async fn apply_auth_seed_with_sync_cb(
    input: &str,
    workdir: &Path,
    locale: Locale,
    blackboard: &dyn BlackboardStore,
    register_secrets: &dyn Fn(Vec<String>),
) -> Result<SeedApplyReport, String> {
    apply_auth_seed(input, workdir, locale, blackboard, |secrets| {
        register_secrets(secrets);
        std::future::ready(())
    })
    .await
}

fn unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn canonical_sensitive_header(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "cookie" => Some("Cookie".to_owned()),
        "authorization" => Some("Authorization".to_owned()),
        "proxy-authorization" => Some("Proxy-Authorization".to_owned()),
        "x-api-key" => Some("X-API-Key".to_owned()),
        "api-key" => Some("API-Key".to_owned()),
        "x-auth-token" => Some("X-Auth-Token".to_owned()),
        "x-access-token" => Some("X-Access-Token".to_owned()),
        "x-session-token" => Some("X-Session-Token".to_owned()),
        "x-token" => Some("X-Token".to_owned()),
        "x-secret" => Some("X-Secret".to_owned()),
        "x-amz-security-token" => Some("X-Amz-Security-Token".to_owned()),
        _ if lower.starts_with("x-csrf-") || lower.starts_with("x-xsrf-") => {
            let formatted = lower
                .split('-')
                .map(|seg| match seg {
                    "x" => "X".to_owned(),
                    "csrf" => "CSRF".to_owned(),
                    "xsrf" => "XSRF".to_owned(),
                    other => {
                        let mut chars = other.chars();
                        match chars.next() {
                            Some(first) => {
                                format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                            }
                            None => String::new(),
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join("-");
            Some(formatted)
        }
        _ => None,
    }
}

fn is_auth_scheme(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "bearer" | "basic" | "token" | "apikey" | "api-key" | "digest" | "oauth" | "negotiate"
    )
}

fn canonical_auth_scheme(word: &str) -> String {
    match word.to_ascii_lowercase().as_str() {
        "bearer" => "Bearer".to_owned(),
        "basic" => "Basic".to_owned(),
        "token" => "Token".to_owned(),
        "apikey" => "ApiKey".to_owned(),
        "api-key" => "Api-Key".to_owned(),
        "digest" => "Digest".to_owned(),
        "oauth" => "OAuth".to_owned(),
        "negotiate" => "Negotiate".to_owned(),
        _ => word.to_owned(),
    }
}

#[derive(Default)]
pub(super) struct SeedAccumulator {
    origins: Vec<String>,
    auth_headers: BTreeMap<String, String>,
    cookies: BTreeMap<String, String>,
    routes: Vec<CapturedRoute>,
    raw_secrets: Vec<String>,
}

impl SeedAccumulator {
    pub(super) fn is_empty(&self) -> bool {
        self.origins.is_empty()
    }

    pub(super) fn push_secret(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !self.raw_secrets.iter().any(|s| s == trimmed) {
            self.raw_secrets.push(trimmed.to_owned());
        }
    }

    pub(super) fn push_origin(&mut self, origin: &str) {
        if !origin.is_empty() && !self.origins.iter().any(|o| o == origin) {
            self.origins.push(origin.to_owned());
        }
    }

    pub(super) fn push_route(&mut self, method: &str, path: &str, query_keys: Vec<String>) {
        if let Some(existing) = self
            .routes
            .iter_mut()
            .find(|r| r.method == method && r.path == path)
        {
            for k in query_keys {
                if !existing.query_keys.iter().any(|ek| ek == &k) {
                    existing.query_keys.push(k);
                }
            }
        } else {
            self.routes.push(CapturedRoute {
                method: method.to_owned(),
                path: path.to_owned(),
                query_keys,
            });
        }
    }

    fn refresh_cookie_header(&mut self) {
        if self.cookies.is_empty() {
            return;
        }
        let rendered = self
            .cookies
            .iter()
            .map(|(k, v)| {
                if v.is_empty() {
                    format!("{k}=")
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        self.auth_headers.insert("Cookie".to_owned(), rendered);
    }

    pub(super) fn ingest_cookie_pair(&mut self, key: &str, val: &str) {
        let clean_key = key.trim();
        if clean_key.is_empty() {
            return;
        }
        let clean_val = val.trim();
        let unquoted = if clean_val.len() >= 2
            && clean_val.starts_with('"')
            && clean_val.ends_with('"')
        {
            &clean_val[1..clean_val.len() - 1]
        } else {
            clean_val
        };
        if unquoted.is_empty() {
            self.cookies.insert(clean_key.to_owned(), String::new());
        } else {
            self.push_secret(unquoted);
            if clean_val != unquoted {
                self.push_secret(clean_val);
            }
            self.cookies
                .insert(clean_key.to_owned(), mask_seed_secret(unquoted));
        }
        self.refresh_cookie_header();
    }

    pub(super) fn ingest_cookie_header(&mut self, raw_value: &str) {
        for part in raw_value.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                self.ingest_cookie_pair(k, v);
            } else {
                self.push_secret(trimmed);
                self.cookies
                    .insert(trimmed.to_owned(), mask_seed_secret(trimmed));
                self.refresh_cookie_header();
            }
        }
    }

    pub(super) fn ingest_header(&mut self, name: &str, value: &str) {
        let Some(canon) = canonical_sensitive_header(name) else {
            return;
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        if canon == "Cookie" {
            self.ingest_cookie_header(trimmed);
            return;
        }
        if (canon == "Authorization" || canon == "Proxy-Authorization")
            && let Some((scheme, rest)) = trimmed.split_once(char::is_whitespace)
            && is_auth_scheme(scheme)
        {
            let token = rest.trim();
            if token.is_empty() {
                return;
            }
            self.push_secret(token);
            let masked = format!("{} {}", canonical_auth_scheme(scheme), mask_seed_secret(token));
            self.auth_headers.insert(canon, masked);
            return;
        }
        self.push_secret(trimmed);
        self.auth_headers.insert(canon, mask_seed_secret(trimmed));
    }

    pub(super) fn ingest_basic_user(&mut self, userpass: &str) {
        let trimmed = userpass.trim();
        if trimmed.is_empty() {
            return;
        }
        self.push_secret(trimmed);
        if let Some((_, pass)) = trimmed.split_once(':')
            && !pass.is_empty()
        {
            self.push_secret(pass);
        }
        self.auth_headers.insert(
            "Authorization".to_owned(),
            format!("Basic {}", mask_seed_secret(trimmed)),
        );
    }

    pub(super) fn finish(self, source_kind: SeedSourceKind) -> ParsedSeed {
        let origin = self.origins.first().cloned().unwrap_or_default();
        let origin = redact_all_secrets(&origin, &self.raw_secrets);
        let origins = self
            .origins
            .into_iter()
            .map(|o| redact_all_secrets(&o, &self.raw_secrets))
            .collect();
        let routes = self
            .routes
            .into_iter()
            .map(|r| CapturedRoute {
                method: r.method,
                path: redact_all_secrets(&r.path, &self.raw_secrets),
                query_keys: r
                    .query_keys
                    .into_iter()
                    .map(|k| redact_all_secrets(&k, &self.raw_secrets))
                    .collect(),
            })
            .collect();
        let total_secret_count = self.raw_secrets.len();
        let short_secret_count = self
            .raw_secrets
            .iter()
            .filter(|s| s.trim().len() < 8)
            .count();

        let auth_headers = self
            .auth_headers
            .into_iter()
            .map(|(k, v)| (redact_all_secrets(&k, &self.raw_secrets), v))
            .collect();
        let cookies = self
            .cookies
            .into_iter()
            .map(|(k, v)| (redact_all_secrets(&k, &self.raw_secrets), v))
            .collect();

        ParsedSeed {
            bundle: AuthSeedBundle {
                origin,
                origins,
                auth_headers,
                cookies,
                routes,
                source_kind,
                updated_at: unix_epoch_secs(),
            },
            raw_secrets: self.raw_secrets,
            total_secret_count,
            short_secret_count,
        }
    }
}

fn format_seed_summary(
    bundle: &AuthSeedBundle,
    raw_secrets: &[String],
    version: u64,
    registered_secret_count: usize,
    masked_secret_count: usize,
    locale: Locale,
) -> String {
    let source_label = match bundle.source_kind {
        SeedSourceKind::HarFile => tr(locale, TextKey::SeedSourceHarLabel),
        SeedSourceKind::CurlCommand => tr(locale, TextKey::SeedSourceCurlLabel),
    };
    let none_label = tr(locale, TextKey::SeedSummaryNoneLabel);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::SeedSummaryHeaderFmt)
            .replace("{source}", source_label)
            .replace("{version}", &version.to_string())
    );
    let _ = writeln!(
        out,
        "{}",
        tr(locale, TextKey::SeedSummaryOriginFmt).replace("{origin}", &bundle.origin)
    );
    if bundle.origins.len() > 1 {
        let _ = writeln!(
            out,
            "{}",
            tr(locale, TextKey::SeedSummaryOriginsFmt)
                .replace("{origins}", &bundle.origins.join(", "))
        );
    }
    let _ = writeln!(out, "{}", tr(locale, TextKey::SeedSummaryHeadersLabel));
    if bundle.auth_headers.is_empty() {
        let _ = writeln!(out, "    {none_label}");
    } else {
        for (name, val) in &bundle.auth_headers {
            let _ = writeln!(out, "    {name}: {val}");
        }
    }
    let _ = writeln!(out, "{}", tr(locale, TextKey::SeedSummaryCookiesLabel));
    if bundle.cookies.is_empty() {
        let _ = writeln!(out, "    {none_label}");
    } else {
        for (name, val) in &bundle.cookies {
            let _ = writeln!(out, "    {name}={val}");
        }
    }
    let _ = writeln!(out, "{}", tr(locale, TextKey::SeedSummaryRoutesLabel));
    for route in bundle.routes.iter().take(8) {
        if route.query_keys.is_empty() {
            let _ = writeln!(out, "    {} {}", route.method, route.path);
        } else {
            let _ = writeln!(
                out,
                "    {} {} ?[{}]",
                route.method,
                route.path,
                route.query_keys.join(", ")
            );
        }
    }
    if bundle.routes.len() > 8 {
        let _ = writeln!(out, "    ... (+{} more)", bundle.routes.len() - 8);
    }
    let _ = write!(
        out,
        "{}",
        tr(locale, TextKey::SeedSummaryRedactedFmt)
            .replace("{registered}", &registered_secret_count.to_string())
            .replace("{total}", &masked_secret_count.to_string())
    );
    let long_or_medium: Vec<String> = raw_secrets
        .iter()
        .filter(|s| s.trim().len() >= 6)
        .cloned()
        .collect();
    redact_all_secrets(&out, &long_or_medium)
}

impl ActorState {
    pub(super) async fn execute_seed_slash(&mut self, raw: &str) -> anyhow::Result<SlashOutcome> {
        let report = apply_auth_seed(
            raw,
            &self.workdir,
            self.locale,
            self.base_ctx.blackboard.as_ref(),
            |secrets| self.register_secrets(secrets),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let _ = self
            .base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("user"),
                ExecutorKind::Native,
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::Write,
                    key: report.key.clone(),
                    layer: BlackboardLayer::Core,
                    author: AgentId::from_string("user"),
                },
            ))
            .await;
        self.refresh_hud_from_blackboard().await;
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(report.summary))
    }
}
