use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use qioqio_core::{CoreError, CoreResult, ExecRequest, ToolContext};
use tokio::process::Command;

use super::plugin::ExactSearchConfig;

#[derive(Debug)]
pub(super) struct CliOutcome {
    pub(super) exit_code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) timed_out: bool,
}

pub(super) enum CliRunResult {
    NotFound(String),
    Completed(CliOutcome),
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return std::fs::canonicalize(path);
    }
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return Ok(lexical_normalize(path));
        };
        tail.push(name.to_os_string());
        if !current.pop() {
            return Ok(lexical_normalize(path));
        }
    }
    let mut base = std::fs::canonicalize(&current)?;
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

pub(super) fn resolve_contained_target(
    session_id: &qioqio_core::SessionId,
    work_dir: &Path,
    raw_target: &str,
    allow_outside_workdir: bool,
) -> CoreResult<String> {
    let req_path = Path::new(raw_target);
    let candidate = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        work_dir.join(req_path)
    };

    if !allow_outside_workdir {
        let canon_root = canonicalize_with_nonexistent_tail(work_dir).map_err(|e| {
            CoreError::SafetyViolation(format!(
                "cannot canonicalize work_dir '{}': {e}",
                work_dir.display()
            ))
        })?;
        let canon_target = canonicalize_with_nonexistent_tail(&candidate).map_err(|e| {
            CoreError::SafetyViolation(format!(
                "cannot canonicalize target '{}': {e}",
                candidate.display()
            ))
        })?;
        let approved_external =
            qioqio_tools::explicit_read_grants::is_external_read_scope_allowed(
                session_id,
                &canon_target,
            ) || qioqio_tools::explicit_read_grants::is_sensitive_read_approved(
                session_id,
                &canon_target,
            );
        if !approved_external && !canon_target.starts_with(&canon_root) {
            return Err(CoreError::SafetyViolation(format!(
                "path '{}' escapes work_dir '{}'",
                raw_target,
                work_dir.display()
            )));
        }
    }

    Ok(raw_target.to_owned())
}

pub(super) async fn run_cli_in_context(
    ctx: &ToolContext,
    program: &Path,
    args: &[String],
    timeout_ms: u64,
) -> CoreResult<CliRunResult> {
    let prog_str = program.to_string_lossy().into_owned();
    if let (Some(sb), Some(handle)) = (&ctx.sandbox, &ctx.sandbox_handle) {
        let mut req = ExecRequest::new(prog_str.clone(), args.to_vec());
        req.cwd = Some(ctx.work_dir.clone());
        req.env = ctx.env.clone();
        req.timeout_ms = Some(timeout_ms);
        req.max_output_bytes = Some(1_048_576);
        match sb.exec(handle, req).await {
            Ok(out) => {
                return Ok(CliRunResult::Completed(CliOutcome {
                    exit_code: out.exit_code,
                    stdout: out.stdout,
                    stderr: out.stderr,
                    timed_out: out.timed_out,
                }));
            }
            Err(CoreError::NotFound(msg)) => return Ok(CliRunResult::NotFound(msg)),
            Err(err) => return Err(err),
        }
    }

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&ctx.work_dir)
        .env_clear()
        .envs(&ctx.env)
        .kill_on_drop(true);
    // Preserve PATH if caller's ToolContext.env didn't set it explicitly so host binaries resolve
    if !ctx.env.contains_key("PATH")
        && let Ok(path_val) = std::env::var("PATH")
    {
        cmd.env("PATH", path_val);
    }

    let fut = cmd.output();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
        Err(_) => Ok(CliRunResult::Completed(CliOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("command '{prog_str}' timed out after {timeout_ms}ms"),
            timed_out: true,
        })),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(CliRunResult::NotFound(err.to_string()))
        }
        Ok(Err(err)) => Err(CoreError::Io(err)),
        Ok(Ok(output)) => Ok(CliRunResult::Completed(CliOutcome {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            timed_out: false,
        })),
    }
}

async fn verify_ast_grep_binary(ctx: &ToolContext, binary: &Path, timeout_ms: u64) -> bool {
    let args = vec!["--version".to_owned()];
    match run_cli_in_context(ctx, binary, &args, timeout_ms.min(3_000)).await {
        Ok(CliRunResult::Completed(out)) => {
            out.exit_code == 0 && out.stdout.to_lowercase().contains("ast-grep")
        }
        _ => false,
    }
}

pub(super) async fn resolve_ast_grep_binary(
    ctx: &ToolContext,
    config: &ExactSearchConfig,
) -> Option<PathBuf> {
    if let Some(configured) = &config.ast_grep_binary {
        if verify_ast_grep_binary(ctx, configured, config.timeout_ms).await {
            return Some(configured.clone());
        }
        return None;
    }

    for candidate in ["ast-grep", "sg"] {
        let p = PathBuf::from(candidate);
        if verify_ast_grep_binary(ctx, &p, config.timeout_ms).await {
            return Some(p);
        }
    }
    None
}
