use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, ExecRequest, SandboxHandle, SandboxProvider, SessionId};
use qioqio_sandbox::{LocalSandboxConfig, SandboxPolicyInputs, run_sandboxed_exec};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::m10_safety_guard::{ApprovalRequest, HitlApprover};

use super::types::{CommandCheckOutcome, VerificationReport, VerifierCommand};

/// Detects OS-sandbox permission failures (e.g. `sccache: error: Operation not permitted (os error 1)`,
/// Landlock/Seatbelt EACCES/EROFS) so callers can escalate to HITL approval instead of silently failing.
pub fn is_sandbox_permission_denial(diagnostic: &str) -> bool {
    let lower = diagnostic.to_ascii_lowercase();
    lower.contains("operation not permitted")
        || lower.contains("os error 1)")
        || lower.contains("permission denied (os error 13)")
        || lower.contains("read-only file system")
        || lower.contains("os error 30)")
        || lower.contains("sandbox denied")
        || lower.contains("seatbelt")
        || lower.contains("landlock")
}

/// Extracts the most informative line describing an OS-sandbox permission denial.
pub fn first_permission_denial_line(diagnostic: &str) -> String {
    let picked = diagnostic
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && is_sandbox_permission_denial(line))
        .or_else(|| diagnostic.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("Operation not permitted");
    truncate_diagnostic(picked, 160)
}

fn format_verifier_command_display(cmd: &VerifierCommand) -> String {
    if cmd.program == "sh" && cmd.args.len() == 2 && cmd.args[0] == "-c" {
        cmd.args[1].clone()
    } else if cmd.args.is_empty() {
        cmd.program.clone()
    } else {
        format!("{} {}", cmd.program, cmd.args.join(" "))
    }
}

/// Runs a verifier command directly on the host without OS-sandbox confinement.
/// Must ONLY be invoked after explicit HITL approval.
pub async fn run_verifier_command_unsandboxed(
    cmd: &VerifierCommand,
    default_work_dir: &Path,
) -> CommandCheckOutcome {
    let effective_cwd = match &cmd.cwd {
        Some(p) if p.is_absolute() => p.clone(),
        Some(rel) => default_work_dir.join(rel),
        None => default_work_dir.to_path_buf(),
    };
    let started = Instant::now();
    let mut proc = Command::new(&cmd.program);
    proc.args(&cmd.args)
        .current_dir(&effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    proc.process_group(0);
    for (k, v) in &cmd.env {
        proc.env(k, v);
    }

    let child = match proc.spawn() {
        Ok(c) => c,
        Err(err) => {
            return CommandCheckOutcome {
                name: cmd.name.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                diagnostic: truncate_diagnostic(
                    &format!("failed to execute '{}' on host: {err}", cmd.program),
                    cmd.max_diagnostic_chars,
                ),
            };
        }
    };
    #[cfg(unix)]
    let child_pid = child.id();

    let timeout = Duration::from_millis(cmd.timeout_ms.max(1));
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = child_pid {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &format!("-{pid}")])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            CommandCheckOutcome {
                name: cmd.name.clone(),
                passed: false,
                exit_code: None,
                timed_out: true,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                diagnostic: format!("command '{}' timed out after {}ms", cmd.name, cmd.timeout_ms),
            }
        }
        Ok(Err(err)) => CommandCheckOutcome {
            name: cmd.name.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            diagnostic: truncate_diagnostic(
                &format!("failed to execute '{}' on host: {err}", cmd.program),
                cmd.max_diagnostic_chars,
            ),
        },
        Ok(Ok(out)) => {
            let exit_code = out.status.code().unwrap_or(-1);
            let passed = exit_code == 0;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = if stderr.trim().is_empty() {
                stdout.into_owned()
            } else if stdout.trim().is_empty() {
                stderr.into_owned()
            } else {
                format!("{}\n{}", stdout.trim_end(), stderr.trim_start())
            };
            CommandCheckOutcome {
                name: cmd.name.clone(),
                passed,
                exit_code: Some(exit_code),
                timed_out: false,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                diagnostic: truncate_diagnostic(&combined, cmd.max_diagnostic_chars),
            }
        }
    }
}

/// Runs a verifier command inside the sandbox, escalating to HITL approval to
/// retry unsandboxed on the host if the OS sandbox denies permission.
#[allow(clippy::too_many_arguments)]
pub async fn run_verifier_command_with_hitl(
    cmd: &VerifierCommand,
    default_work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
    hitl: Option<&Arc<dyn HitlApprover>>,
    session_id: &SessionId,
    agent_id: &AgentId,
) -> CommandCheckOutcome {
    let outcome = run_verifier_command(cmd, default_work_dir, sandbox, sandbox_handle).await;
    if outcome.passed || !is_sandbox_permission_denial(&outcome.diagnostic) {
        return outcome;
    }
    let Some(approver) = hitl else {
        return outcome;
    };
    let display_cmd = format_verifier_command_display(cmd);
    let snippet = first_permission_denial_line(&outcome.diagnostic);
    let req = ApprovalRequest {
        session_id: session_id.clone(),
        agent_id: agent_id.clone(),
        tool_name: "sandbox_bypass".to_owned(),
        arguments: json!({
            "command": display_cmd,
            "check": cmd.name,
        }),
        reason: format!(
            "OS sandbox blocked check '{}' ({snippet}). Run unsandboxed on host?",
            cmd.name
        ),
    };
    match approver.request_approval(req).await {
        Ok(resp) if resp.approved => {
            run_verifier_command_unsandboxed(cmd, default_work_dir).await
        }
        _ => outcome,
    }
}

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
    run_commands_report_with_hitl(
        commands,
        require_all,
        work_dir,
        sandbox,
        sandbox_handle,
        None,
    )
    .await
}

pub async fn run_commands_report_with_hitl(
    commands: &[VerifierCommand],
    require_all: bool,
    work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
    hitl_ctx: Option<(&Arc<dyn HitlApprover>, &SessionId, &AgentId)>,
) -> VerificationReport {
    run_commands_report_with_options(
        commands,
        require_all,
        true,
        work_dir,
        sandbox,
        sandbox_handle,
        hitl_ctx,
    )
    .await
}

fn is_missing_default_poc_script(cmd: &VerifierCommand, work_dir: &Path) -> bool {
    const DEFAULT_POC_REL: &str = "tests/poc_verify.py";
    let effective_cwd = match &cmd.cwd {
        Some(p) if p.is_absolute() => p.clone(),
        Some(rel) => work_dir.join(rel),
        None => work_dir.to_path_buf(),
    };
    let references_default_poc = cmd
        .args
        .iter()
        .any(|arg| arg.contains(DEFAULT_POC_REL));
    references_default_poc && !effective_cwd.join(DEFAULT_POC_REL).exists()
}

pub async fn run_commands_report_with_options(
    commands: &[VerifierCommand],
    require_all: bool,
    fail_on_missing_verifier: bool,
    work_dir: &Path,
    sandbox: Option<&Arc<dyn SandboxProvider>>,
    sandbox_handle: Option<&SandboxHandle>,
    hitl_ctx: Option<(&Arc<dyn HitlApprover>, &SessionId, &AgentId)>,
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
        if !fail_on_missing_verifier && is_missing_default_poc_script(cmd, work_dir) {
            any_passed = true;
            outcomes.push(CommandCheckOutcome {
                name: cmd.name.clone(),
                passed: true,
                exit_code: None,
                timed_out: false,
                duration_ms: 0,
                diagnostic: "skipped: default verifier script 'tests/poc_verify.py' not present (fail_on_missing_verifier=false)".to_owned(),
            });
            continue;
        }
        let mut outcome = match hitl_ctx {
            Some((hitl, sid, aid)) => {
                run_verifier_command_with_hitl(
                    cmd,
                    work_dir,
                    sandbox,
                    sandbox_handle,
                    Some(hitl),
                    sid,
                    aid,
                )
                .await
            }
            None => run_verifier_command(cmd, work_dir, sandbox, sandbox_handle).await,
        };
        if !fail_on_missing_verifier
            && !outcome.passed
            && !outcome.timed_out
            && outcome.exit_code == Some(127)
        {
            outcome.passed = true;
            outcome.diagnostic = format!(
                "skipped: verifier executable not found (exit 127; fail_on_missing_verifier=false): {}",
                outcome.diagnostic
            );
        }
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use qioqio_core::{CoreResult, ExecOutput, SandboxKind, SandboxSpec};

    use super::*;
    use crate::m10_safety_guard::{ApprovalResponse, AskUserRequest, AskUserResponse};

    struct EpermSandbox;

    #[async_trait]
    impl SandboxProvider for EpermSandbox {
        fn kind(&self) -> SandboxKind {
            SandboxKind::Local
        }
        async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
            Ok(SandboxHandle {
                id: "sb-eperm".to_owned(),
                kind: SandboxKind::Local,
                workspace_root: spec.workspace_root.clone(),
                work_dir: spec.workspace_root.clone(),
                branch: None,
                container_id: None,
                writable_paths: Vec::new(),
                denied_paths: Vec::new(),
                network_allowed: false,
                metadata: Default::default(),
            })
        }
        async fn exec(&self, _handle: &SandboxHandle, _req: ExecRequest) -> CoreResult<ExecOutput> {
            Ok(ExecOutput {
                exit_code: 101,
                stdout: String::new(),
                stderr: "sccache: error: Operation not permitted (os error 1)".to_owned(),
                timed_out: false,
                truncated: false,
                duration_ms: 5,
            })
        }
        async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
            Ok(())
        }
    }

    struct StubApprover {
        approve: bool,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl HitlApprover for StubApprover {
        async fn request_approval(&self, req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(req.tool_name, "sandbox_bypass");
            assert!(req.reason.contains("Operation not permitted"), "{}", req.reason);
            Ok(ApprovalResponse {
                approved: self.approve,
                note: None,
            })
        }
        async fn ask_user(&self, _req: AskUserRequest) -> CoreResult<AskUserResponse> {
            Ok(AskUserResponse {
                answered: false,
                answer: String::new(),
            })
        }
    }

    #[test]
    fn detects_sccache_eperm_and_extracts_line() {
        let diag = "error: process didn't exit successfully\n--- stderr\nsccache: error: Operation not permitted (os error 1)";
        assert!(is_sandbox_permission_denial(diag));
        assert_eq!(
            first_permission_denial_line(diag),
            "sccache: error: Operation not permitted (os error 1)"
        );
        assert!(!is_sandbox_permission_denial("error[E0308]: mismatched types"));
    }

    #[tokio::test]
    async fn verifier_escalates_eperm_to_hitl_and_retries_unsandboxed_when_approved() {
        let sb: Arc<dyn SandboxProvider> = Arc::new(EpermSandbox);
        let handle = sb.provision(&SandboxSpec::local(".")).await.unwrap();
        let cmd = VerifierCommand::new(
            "stop_check_0",
            "sh",
            vec!["-c".to_owned(), "echo host-ok".to_owned()],
        );
        let cwd = std::env::temp_dir();
        let sid = SessionId::new();
        let aid = AgentId::new();

        // Approved -> retries unsandboxed on host and passes.
        let allow = Arc::new(StubApprover {
            approve: true,
            calls: AtomicUsize::new(0),
        });
        let allow_dyn: Arc<dyn HitlApprover> = allow.clone();
        let out_ok = run_verifier_command_with_hitl(
            &cmd,
            &cwd,
            Some(&sb),
            Some(&handle),
            Some(&allow_dyn),
            &sid,
            &aid,
        )
        .await;
        assert_eq!(allow.calls.load(Ordering::Relaxed), 1);
        assert!(out_ok.passed, "{out_ok:?}");
        assert!(out_ok.diagnostic.contains("host-ok"), "{out_ok:?}");

        // Denied -> remains failed with original sandbox error.
        let deny = Arc::new(StubApprover {
            approve: false,
            calls: AtomicUsize::new(0),
        });
        let deny_dyn: Arc<dyn HitlApprover> = deny.clone();
        let out_err = run_verifier_command_with_hitl(
            &cmd,
            &cwd,
            Some(&sb),
            Some(&handle),
            Some(&deny_dyn),
            &sid,
            &aid,
        )
        .await;
        assert_eq!(deny.calls.load(Ordering::Relaxed), 1);
        assert!(!out_err.passed);
        assert!(out_err.diagnostic.contains("Operation not permitted"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unsandboxed_verifier_timeout_reaps_child_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let mut cmd = VerifierCommand::new(
            "timeout_pgid",
            "sh",
            vec![
                "-c".to_owned(),
                format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
            ],
        );
        cmd.timeout_ms = 200;
        let out = run_verifier_command_unsandboxed(&cmd, dir.path()).await;
        assert!(out.timed_out && !out.passed, "{out:?}");
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .is_ok_and(|s| s.success());
            assert!(!alive, "grandchild pid {pid} survived verifier timeout");
        }
    }
}
