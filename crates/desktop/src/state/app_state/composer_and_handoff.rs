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

use crate::domain::ErrorKind;

/// Classifies a live harness / ACP turn error into a truthful `ErrorKind`, title, and
/// actionable detail string instead of labeling arbitrary runtime failures as sandbox timeouts.
pub(crate) fn classify_live_turn_error(message: &str) -> (ErrorKind, &'static str, String) {
    let lower = message.to_ascii_lowercase();
    let is_auth_err = lower.contains("401")
        || lower.contains("api key")
        || lower.contains("auth")
        || lower.contains("unauthorized")
        || lower.contains("forbidden");
    let cli_provider_hint = lower.contains("'codex-cli'")
        || lower.contains("'claude-code'")
        || lower.contains("'antigravity'");

    let (kind, title) = if is_auth_err {
        (ErrorKind::AuthExpired, "Provider API Key Required")
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
    {
        (ErrorKind::RateLimit429, "Rate Limit Reached")
    } else if lower.contains("context length")
        || lower.contains("context window")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("token limit")
    {
        (ErrorKind::ContextOverflow, "Context Limit Exceeded")
    } else if lower.contains("sandbox")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        (ErrorKind::SandboxTimeout, "Execution Timed Out")
    } else {
        (ErrorKind::ExecutionFailed, "Live Harness Execution Failed")
    };

    let mut detail = if is_auth_err && cli_provider_hint {
        format!(
            "{message}\n\nTip: To run local Codex / Claude Code / Antigravity without an API key, switch the Agent selector (bottom-right) to that ACP agent — or configure an API key under Resources → Providers."
        )
    } else {
        message.to_owned()
    };

    if lower.contains("err_unknown_builtin_module") {
        detail.push_str(
            "\n\nTip: A legacy `node` binary on PATH (for example `~/.local/bin/node` < v22) shadowed your newer Node/nvm runtime. Run `which -a node`, remove or upgrade the stale binary, and retry.",
        );
    }

    (kind, title, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_live_turn_error_distinguishes_acp_failure_from_sandbox_timeout() {
        let msg = "error: invalid state: ACP prompt failed: Internal error (stderr: Error [ERR_UNKNOWN_BUILTIN_MODULE]: No such built-in module: node:sqlite | zcode exited code=1)";
        let (kind, title, detail) = classify_live_turn_error(msg);
        assert_eq!(kind, ErrorKind::ExecutionFailed);
        assert_eq!(title, "Live Harness Execution Failed");
        assert!(detail.contains("which -a node"), "detail={detail}");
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
        assert_eq!(
            classify_live_turn_error("HTTP 401 unauthorized api key").0,
            ErrorKind::AuthExpired
        );
    }
}
