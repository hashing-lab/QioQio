use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use qioqio_core::{ExecRequest, SandboxHandle, SandboxProvider};
use qioqio_sandbox::{LocalSandboxConfig, SandboxPolicyInputs, run_sandboxed_exec};
use serde_json::Value;

use super::types::{CommandCheckOutcome, VerificationReport, VerifierCommand};

pub(super) fn truncate_diagnostic(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let total = trimmed.chars().count();
    if total <= max_chars {
        return trimmed.to_owned();
    }
    let half = (max_chars / 2).max(16);
    let head: String = trimmed.chars().take(half).collect();
    let tail: String = trimmed.chars().skip(total.saturating_sub(half)).collect();
    format!("{head}\n... [truncated] ...\n{tail}")
}

pub async fn run_verifier_command(
    cmd: &VerifierCommand,
    default_work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
) -> CommandCheckOutcome {
    let effective_cwd = match &cmd.cwd {
        Some(p) if p.is_absolute() => p.clone(),
        Some(rel) => default_work_dir.join(rel),
        None => default_work_dir.to_path_buf(),
    };

    let started = Instant::now();
    if let (Some(sb), Some(handle)) = (sandbox, sandbox_handle) {
        let mut req = ExecRequest::new(cmd.program.clone(), cmd.args.clone());
        req.cwd = Some(effective_cwd);
        req.env = cmd.env.clone();
        req.timeout_ms = Some(cmd.timeout_ms);
        req.max_output_bytes = Some(cmd.max_diagnostic_chars.saturating_mul(4).max(4_096));

        return match sb.exec(handle, req).await {
            Ok(out) => {
                let passed = !out.timed_out && out.exit_code == 0;
                let combined = if out.stderr.trim().is_empty() {
                    out.stdout
                } else if out.stdout.trim().is_empty() {
                    out.stderr
                } else {
                    format!("{}\n{}", out.stdout.trim_end(), out.stderr.trim_start())
                };
                CommandCheckOutcome {
                    name: cmd.name.clone(),
                    passed,
                    exit_code: Some(out.exit_code),
                    timed_out: out.timed_out,
                    duration_ms: out.duration_ms,
                    diagnostic: truncate_diagnostic(&combined, cmd.max_diagnostic_chars),
                }
            }
            Err(err) => CommandCheckOutcome {
                name: cmd.name.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                diagnostic: truncate_diagnostic(&err.to_string(), cmd.max_diagnostic_chars),
            },
        };
    }

    let writable_paths = [default_work_dir.to_path_buf()];
    let cfg = LocalSandboxConfig::default();
    let inputs = SandboxPolicyInputs {
        workspace_root: default_work_dir,
        work_dir: default_work_dir,
        writable_paths: &writable_paths,
        denied_paths: &[],
        extra_read_paths: &[],
        network_allowed: false,
        read_only_rootfs: false,
        tmp_dir: None,
        cfg: &cfg,
    };
    let max_bytes = cmd.max_diagnostic_chars.saturating_mul(4).max(4_096);
    match run_sandboxed_exec(
        &cmd.program,
        &cmd.args,
        &effective_cwd,
        &cmd.env,
        None,
        Some(cmd.timeout_ms),
        Some(max_bytes),
        &inputs,
        None,
    )
    .await
    {
        Err(err) => CommandCheckOutcome {
            name: cmd.name.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            diagnostic: truncate_diagnostic(
                &format!("failed to execute '{}' in sandbox: {err}", cmd.program),
                cmd.max_diagnostic_chars,
            ),
        },
        Ok(out) => {
            let passed = !out.timed_out && out.exit_code == 0;
            let combined = if out.stderr.trim().is_empty() {
                out.stdout
            } else if out.stdout.trim().is_empty() {
                out.stderr
            } else {
                format!("{}\n{}", out.stdout.trim_end(), out.stderr.trim_start())
            };
            let diagnostic = if out.timed_out && combined.trim().is_empty() {
                format!("command '{}' timed out after {}ms", cmd.name, cmd.timeout_ms)
            } else {
                truncate_diagnostic(&combined, cmd.max_diagnostic_chars)
            };
            CommandCheckOutcome {
                name: cmd.name.clone(),
                passed,
                exit_code: (!out.timed_out).then_some(out.exit_code),
                timed_out: out.timed_out,
                duration_ms: out.duration_ms,
                diagnostic,
            }
        }
    }
}

pub async fn run_commands_report(
    commands: &[VerifierCommand],
    require_all: bool,
    work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
) -> VerificationReport {
    if commands.is_empty() {
        return VerificationReport {
            passed: true,
            outcomes: Vec::new(),
            summary: "0 checks configured (pass)".to_owned(),
            diagnostics: Vec::new(),
        };
    }

    let mut outcomes = Vec::with_capacity(commands.len());
    let mut diagnostics = Vec::new();
    let mut required_failed = false;
    let mut any_passed = false;

    for cmd in commands {
        let outcome = run_verifier_command(cmd, work_dir, sandbox, sandbox_handle).await;
        if outcome.passed {
            any_passed = true;
        } else {
            if cmd.required {
                required_failed = true;
            }
            let status_desc = if outcome.timed_out {
                "timed out".to_owned()
            } else {
                format!(
                    "exit {}",
                    outcome
                        .exit_code
                        .map_or_else(|| "none".to_owned(), |c| c.to_string())
                )
            };
            let diag = if outcome.diagnostic.is_empty() {
                format!("Check '{}' failed ({status_desc})", outcome.name)
            } else {
                format!(
                    "Check '{}' failed ({status_desc}):\n{}",
                    outcome.name, outcome.diagnostic
                )
            };
            diagnostics.push(diag);
        }
        outcomes.push(outcome);
    }

    let passed = if require_all {
        !required_failed
    } else {
        !required_failed && (outcomes.is_empty() || any_passed)
    };

    let pass_count = outcomes.iter().filter(|o| o.passed).count();
    let summary = format!("{pass_count}/{} deterministic checks passed", outcomes.len());

    VerificationReport {
        passed,
        outcomes,
        summary,
        diagnostics,
    }
}

fn push_resolved_path(raw: &str, work_dir: &Path, out: &mut Vec<PathBuf>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return;
    }
    let p = Path::new(trimmed);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        work_dir.join(p)
    };
    if !out.contains(&resolved) {
        out.push(resolved);
    }
}

fn extract_patch_modified_paths(patch_text: &str, work_dir: &Path, out: &mut Vec<PathBuf>) {
    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    let mut deleted = HashSet::new();
    let mut last_old: Option<String> = None;

    for line in patch_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("*** Update File: ")
            .or_else(|| trimmed.strip_prefix("*** Add File: "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() && path != "/dev/null" {
                primary.push(path.to_owned());
            }
            last_old = None;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("*** Delete File: ") {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() {
                deleted.insert(path.to_owned());
            }
            last_old = None;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("--- a/")
            .or_else(|| trimmed.strip_prefix("--- "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if !path.is_empty() && path != "/dev/null" {
                last_old = Some(path.to_owned());
                fallback.push(path.to_owned());
            } else {
                last_old = None;
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("+++ b/")
            .or_else(|| trimmed.strip_prefix("+++ "))
        {
            let path = rest.split('\t').next().unwrap_or(rest).trim();
            if path == "/dev/null" {
                if let Some(old_path) = last_old.take() {
                    deleted.insert(old_path);
                }
            } else if !path.is_empty() {
                primary.push(path.to_owned());
                last_old = None;
            }
        }
    }

    let chosen = if !primary.is_empty() {
        primary
    } else {
        fallback
    };
    for raw in chosen {
        if !deleted.contains(&raw) {
            push_resolved_path(&raw, work_dir, out);
        }
    }
}

pub(super) fn extract_modified_paths(
    tool_name: &str,
    args: &Value,
    work_dir: &Path,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for key in ["path", "file_path", "target"] {
        if let Some(raw) = args.get(key).and_then(Value::as_str) {
            push_resolved_path(raw, work_dir, &mut out);
        }
    }
    if tool_name == "apply_patch" || args.get("patch").is_some() || args.get("diff").is_some() {
        for patch_key in ["patch", "diff"] {
            if let Some(patch_str) = args.get(patch_key).and_then(Value::as_str) {
                extract_patch_modified_paths(patch_str, work_dir, &mut out);
            }
        }
    }
    out
}

pub(super) fn validate_structured_file(path: &Path, ext: &str) -> Option<CommandCheckOutcome> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            return Some(CommandCheckOutcome {
                name: format!("syntax_{ext}"),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("cannot read '{}': {err}", path.display()),
            });
        }
    };

    match ext {
        "json" => match serde_json::from_str::<Value>(&raw) {
            Ok(_) => None,
            Err(err) => Some(CommandCheckOutcome {
                name: "syntax_json".to_owned(),
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("invalid JSON in '{}': {err}", path.display()),
            }),
        },
        "yaml" | "yml" => match yaml_serde::from_str::<yaml_serde::Value>(&raw) {
            Ok(_) => None,
            Err(err) => Some(CommandCheckOutcome {
                name: format!("syntax_{ext}"),
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                duration_ms: 0,
                diagnostic: format!("invalid YAML in '{}': {err}", path.display()),
            }),
        },
        _ => None,
    }
}
