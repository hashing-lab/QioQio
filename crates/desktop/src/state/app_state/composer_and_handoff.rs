//! Composer and handoff state operations, split by responsibility.

mod context_compaction;
mod daemon_updates;
mod draft;
mod handoff;
mod mock_stream;
mod model_routing;
mod process_updates;
mod submission;
mod turn_controls;

pub(crate) use submission::format_context_chip_header;

use crate::domain::ErrorKind;
use crate::i18n::{Locale, tr};

fn contains_numeric_code(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(code) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let end = abs + code.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + code.len();
    }
    false
}

/// Classifies a live harness / ACP turn error into a truthful `ErrorKind`, localized title, and
/// actionable detail string instead of labeling arbitrary runtime failures as sandbox timeouts.
pub(crate) fn classify_live_turn_error_for(
    message: &str,
    locale: Locale,
) -> (ErrorKind, &'static str, String) {
    let lower = message.to_ascii_lowercase();
    let is_rate_limit = contains_numeric_code(&lower, "429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("频率限制")
        || lower.contains("\"category\":\"quota\"")
        || lower.contains("\"category\": \"quota\"");
    let is_auth_err = !is_rate_limit
        && (contains_numeric_code(&lower, "401")
            || lower.contains("api key")
            || lower.contains("api_key")
            || lower.contains("unauthorized")
            || lower.contains("forbidden")
            || lower.contains("unauthenticated")
            || lower.contains("authentication")
            || lower.contains("auth expired")
            || lower.contains("auth failed")
            || lower.contains("auth error")
            || lower.contains("invalid auth")
            || lower.contains("login required")
            || lower.contains("not logged in"));
    let cli_provider_hint = lower.contains("'codex-cli'")
        || lower.contains("'claude-code'")
        || lower.contains("'antigravity'");

    let (kind, title) = if is_rate_limit {
        (
            ErrorKind::RateLimit429,
            tr(locale, "Rate limit reached", "已达到速率限制"),
        )
    } else if is_auth_err {
        (
            ErrorKind::AuthExpired,
            tr(locale, "Provider API key required", "需要配置供应商 API 密钥"),
        )
    } else if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("token limit")
    {
        (
            ErrorKind::ContextOverflow,
            tr(locale, "Context limit exceeded", "上下文长度超出限制"),
        )
    } else if lower.contains("sandbox")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        (
            ErrorKind::SandboxTimeout,
            tr(locale, "Execution timed out", "执行超时"),
        )
    } else {
        (
            ErrorKind::ExecutionFailed,
            tr(locale, "Live harness execution failed", "执行失败"),
        )
    };

    let mut detail = if is_auth_err && cli_provider_hint {
        match locale {
            Locale::EnUs => format!(
                "{message}\n\nTip: To run local Codex, Claude Code, or Antigravity without an API key, switch the Agent selector (bottom-right) to that ACP agent, or configure an API key under Settings → Models."
            ),
            Locale::ZhCn => format!(
                "{message}\n\n提示：如需在不配置 API 密钥的情况下运行本地 Codex、Claude Code 或 Antigravity，请将右下角 Agent 选择器切换为对应的 ACP Agent，或在「设置 → 模型」中配置 API 密钥。"
            ),
        }
    } else {
        message.to_owned()
    };

    if lower.contains("err_unknown_builtin_module") {
        detail.push_str(tr(
            locale,
            "\n\nTip: A legacy `node` binary on PATH (for example `~/.local/bin/node` < v22) shadowed your newer Node/nvm runtime. Run `which -a node`, remove or upgrade the stale binary, and retry.",
            "\n\n提示：PATH 中的旧版 `node`（例如 `~/.local/bin/node` < v22）覆盖了较新的 Node/nvm 运行时。请运行 `which -a node`，移除或升级旧版二进制文件后重试。",
        ));
    }

    (kind, title, detail)
}

pub(crate) fn classify_live_turn_error(message: &str) -> (ErrorKind, &'static str, String) {
    classify_live_turn_error_for(message, Locale::EnUs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_live_turn_error_distinguishes_acp_failure_from_sandbox_timeout() {
        let msg = "error: invalid state: ACP prompt failed: Internal error (stderr: Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite | zcode exited code=1)";
        let (kind, title, detail) = classify_live_turn_error(msg);
        assert_eq!(kind, ErrorKind::ExecutionFailed);
        assert_eq!(title, "Live harness execution failed");
        assert!(detail.contains("which -a node"), "detail={detail}");
        let (_, zh_title, zh_detail) = classify_live_turn_error_for(msg, Locale::ZhCn);
        assert_eq!(zh_title, "执行失败");
        assert!(zh_detail.contains("which -a node"), "zh_detail={zh_detail}");
    }

    #[test]
    fn classify_live_turn_error_maps_timeout_rate_limit_and_auth() {
        assert_eq!(
            classify_live_turn_error("sandbox command timed out after 30s").0,
            ErrorKind::SandboxTimeout
        );
        assert_eq!(
            classify_live_turn_error("HTTP 429 too many requests").0,
            ErrorKind::RateLimit429
        );
        let (auth_kind, _, auth_detail) =
            classify_live_turn_error("HTTP 401 unauthorized api key for 'claude-code'");
        assert_eq!(auth_kind, ErrorKind::AuthExpired);
        assert!(auth_detail.contains("Settings → Models"), "auth_detail={auth_detail}");
        let (_, zh_auth_title, zh_auth_detail) = classify_live_turn_error_for(
            "HTTP 401 unauthorized api key for 'claude-code'",
            Locale::ZhCn,
        );
        assert_eq!(zh_auth_title, "需要配置供应商 API 密钥");
        assert!(zh_auth_detail.contains("设置 → 模型"), "zh_auth_detail={zh_auth_detail}");
        // CodeBuddy 429 quota payloads include `"displayType": "LIMIT_AUTH..."` and must
        // stay classified as RateLimit429, never AuthExpired.
        let codebuddy_429 = r#"error: invalid state: ACP prompt failed: {"statusCode": 429, "displayType": "LIMIT_AUTH_QUOTA", "details": "429 您的使用量已超出频率限制，将在 2026-12-29 17:52:16 UTC+8 重置", "code": 6004, "category": "quota"}"#;
        let (kind, title, _) = classify_live_turn_error(codebuddy_429);
        assert_eq!(kind, ErrorKind::RateLimit429);
        assert_eq!(title, "Rate limit reached");
    }
}
