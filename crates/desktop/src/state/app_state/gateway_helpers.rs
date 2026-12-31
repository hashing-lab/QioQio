//! Shared Gateway endpoint discovery and dry-run host resolution helpers for `AppState`.

use gpui_kit::Context;

use super::*;

impl AppState {
    /// Ensures a live `qioqiod` endpoint is configured (auto-discovering if offline outside
    /// in-memory/mock modes) or shows a concise warning toast and returns `false`.
    pub(super) fn ensure_live_gateway_or_warn(
        &mut self,
        en_detail: &'static str,
        zh_detail: &'static str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.store.http_client.gateway_config().is_some()
            || self.store.config.use_in_memory_db
            || self.store.dev_mock_mode
        {
            return true;
        }
        if let Some(ep) = crate::infra::service::discover_local_gateway_endpoint() {
            self.store.http_client.configure_gateway(Some(ep));
            return true;
        }
        let locale = self.store.active_locale();
        self.store.push_toast(
            ToastLevel::Warning,
            tr(locale, "qioqiod is not running", "qioqiod 后台服务未运行"),
            Some(tr(locale, en_detail, zh_detail).to_owned()),
        );
        cx.notify();
        false
    }

    /// Resolves a user-entered dry-run target: accepts a URL, hostname (`api.anthropic.com`),
    /// or model ID (mapped via configured `live_providers` or well-known vendor hosts).
    pub(super) fn resolve_dry_run_host(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return "api.anthropic.com".to_owned();
        }
        if let Ok(parsed) = reqwest::Url::parse(trimmed)
            && let Some(h) = parsed.host_str()
        {
            return h.to_owned();
        }
        if trimmed.contains('.') || trimmed.eq_ignore_ascii_case("localhost") {
            return trimmed.to_owned();
        }
        if let Some(host) = self
            .store
            .live_providers
            .iter()
            .find(|p| {
                p.discovered_models
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m.eq_ignore_ascii_case(trimmed)))
            })
            .and_then(|p| reqwest::Url::parse(&p.base_url).ok())
            .and_then(|u| u.host_str().map(str::to_owned))
        {
            return host;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("claude") {
            "api.anthropic.com".to_owned()
        } else if lower.starts_with("gpt")
            || lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
            || lower.contains("codex")
        {
            "api.openai.com".to_owned()
        } else if lower.starts_with("gemini") {
            "generativelanguage.googleapis.com".to_owned()
        } else if lower.starts_with("deepseek") {
            "api.deepseek.com".to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}
