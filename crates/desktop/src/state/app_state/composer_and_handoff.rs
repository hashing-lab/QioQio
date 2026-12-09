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

/// Parsed arguments for the interactive `/spawn` subagent command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnSlashArgs {
    pub task: String,
    pub strategy: &'static str,
    pub roster_role: Option<String>,
    pub executor: String,
    pub max_steps: Option<u32>,
}

/// Parses `/spawn [--role <role>] [--exec|--readonly] [--executor <target>] [--steps <1..=12>] <task>`.
pub fn parse_spawn_slash_args(raw: &str) -> Result<SpawnSlashArgs, String> {
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() || matches!(tokens[0], "--help" | "-h") {
        return Err("missing task".to_owned());
    }

    let mut strategy = "static_search";
    let mut roster_role: Option<String> = None;
    let mut executor = "native".to_owned();
    let mut max_steps: Option<u32> = None;
    let mut idx = 0usize;

    while idx < tokens.len() {
        let tok = tokens[idx];
        if tok == "--" {
            idx += 1;
            break;
        }
        if !tok.starts_with('-') {
            break;
        }
        if matches!(tok, "--exec" | "--write") {
            strategy = "compile_exec";
            idx += 1;
        } else if matches!(tok, "--readonly" | "--read-only") {
            strategy = "static_search";
            idx += 1;
        } else if matches!(tok, "--role" | "-r") {
            let Some(val) = tokens.get(idx + 1).copied().filter(|s| !s.is_empty()) else {
                return Err("flag --role requires a value".to_owned());
            };
            roster_role = Some(val.to_owned());
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--role=") {
            if val.trim().is_empty() {
                return Err("flag --role requires a non-empty value".to_owned());
            }
            roster_role = Some(val.trim().to_owned());
            idx += 1;
        } else if tok == "--executor" {
            let Some(val) = tokens.get(idx + 1).copied().filter(|s| !s.is_empty()) else {
                return Err("flag --executor requires a value".to_owned());
            };
            validate_spawn_executor(val)?;
            executor = val.to_owned();
            idx += 2;
        } else if let Some(val) = tok.strip_prefix("--executor=") {
            validate_spawn_executor(val)?;
            executor = val.trim().to_owned();
            idx += 1;
        } else if matches!(tok, "--steps" | "--max-steps") {
            let Some(val) = tokens.get(idx + 1).copied() else {
                return Err("flag --steps requires an integer in 1..=12".to_owned());
            };
            max_steps = Some(parse_spawn_steps(val)?);
            idx += 2;
        } else if let Some(val) = tok
            .strip_prefix("--steps=")
            .or_else(|| tok.strip_prefix("--max-steps="))
        {
            max_steps = Some(parse_spawn_steps(val)?);
            idx += 1;
        } else {
            return Err(format!("unknown option '{tok}'"));
        }
    }

    let task = tokens[idx..].join(" ").trim().to_owned();
    if task.is_empty() {
        return Err("missing task".to_owned());
    }

    Ok(SpawnSlashArgs {
        task,
        strategy,
        roster_role,
        executor,
        max_steps,
    })
}

fn validate_spawn_executor(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed == "native"
        || trimmed
            .strip_prefix("acp:")
            .is_some_and(|r| !r.trim().is_empty())
        || trimmed
            .strip_prefix("cli:")
            .is_some_and(|r| !r.trim().is_empty())
    {
        Ok(())
    } else {
        Err(format!(
            "invalid executor '{raw}' (expected native, acp:<adapter>, or cli:<adapter>)"
        ))
    }
}

fn parse_spawn_steps(raw: &str) -> Result<u32, String> {
    let parsed = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid --steps '{raw}' (expected integer 1..=12)"))?;
    if !(1..=12).contains(&parsed) {
        return Err(format!("--steps {parsed} out of range (expected 1..=12)"));
    }
    Ok(parsed)
}

/// Builds the coordinator delegation directive sent to the active turn for `/spawn`.
#[must_use]
pub fn build_spawn_subagent_prompt(args: &SpawnSlashArgs) -> String {
    let mut payload = serde_json::Map::new();
    payload.insert("task".to_owned(), serde_json::Value::String(args.task.clone()));
    payload.insert(
        "strategy".to_owned(),
        serde_json::Value::String(args.strategy.to_owned()),
    );
    payload.insert(
        "executor".to_owned(),
        serde_json::Value::String(args.executor.clone()),
    );
    if let Some(role) = &args.roster_role {
        payload.insert(
            "roster_role".to_owned(),
            serde_json::Value::String(role.clone()),
        );
    }
    if let Some(steps) = args.max_steps {
        payload.insert(
            "max_steps".to_owned(),
            serde_json::Value::Number(serde_json::Number::from(steps)),
        );
    }
    let json_args =
        serde_json::to_string(&serde_json::Value::Object(payload)).unwrap_or_default();
    format!(
        "User invoked `/spawn`. Delegate this subtask immediately by calling the `spawn_subagent` tool with these exact arguments:\n```json\n{json_args}\n```\nAfter `spawn_subagent` completes, report its findings concisely with `file:line` references."
    )
}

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
